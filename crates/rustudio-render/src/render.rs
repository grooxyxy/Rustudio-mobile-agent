//! wgpu viewport renderer. Draws the scene into a float (HDR, MSAA-resolved)
//! target, then a post pass tone-maps it into the texture egui shows as an
//! image, so the 3D view docks like any other panel. The sun's shadow map is
//! drawn first.

#[path = "env_probe_gpu.rs"]
pub mod env_probe_gpu;
#[path = "sky_env_filter.rs"]
mod sky_env_filter;
#[path = "vf_render.rs"]
pub mod vf;

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use bytemuck::{Pod, Zeroable};
use egui_wgpu::wgpu;
use glam::{Mat4, Vec3};
use rbx_dom_weak::types::Ref;
use wgpu::util::DeviceExt;

use rustudio_core::math::Xform;

/// The scene is lit in linear light into this target...
const HDR_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;

/// 32-bit HDR (Rg11b10Ufloat) on Android Vulkan for RGB-only scene/bloom/blur targets
/// (halves tile memory bandwidth vs Rgba16Float); Rgba8Unorm when float RTs are unsupported.
pub(crate) fn scene_hdr_format(caps: &crate::gpu_caps::GpuCaps) -> wgpu::TextureFormat {
    if !caps.hdr_float_rt {
        wgpu::TextureFormat::Rgba8Unorm
    } else if cfg!(target_os = "android")
        && caps.backend != wgpu::Backend::Gl
        && caps.features.contains(wgpu::Features::RG11B10UFLOAT_RENDERABLE)
    {
        wgpu::TextureFormat::Rg11b10Ufloat
    } else {
        HDR_FORMAT
    }
}

/// Alpha-preserving HDR format (`Rgba16Float` when supported) for SeeThrough and ViewportFrame targets.
pub(crate) fn scene_hdr_alpha_format(caps: &crate::gpu_caps::GpuCaps) -> wgpu::TextureFormat {
    if !caps.hdr_float_rt {
        wgpu::TextureFormat::Rgba8Unorm
    } else {
        HDR_FORMAT
    }
}
/// ...and the post pass writes display values (gamma 2.0) here.
const DISPLAY_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
/// EVSM moments of the local light shadow maps (Studio's warps of 5.54 keep
/// e^(2·5.54) under half float's 65504).
const LSHADOW_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
/// One face's uniforms for the light shadow pass, at a dynamic offset.
const LSHADOW_FACE_STRIDE: u64 = 256;

/// The local light shadow atlas for Realistic lighting.
pub struct LightShadows {
    moments_view: wgpu::TextureView,
    depth_view: wgpu::TextureView,
    face_buf: wgpu::Buffer,
    face_bg: wgpu::BindGroup,
    key: Option<u64>,
}

impl LightShadows {
    fn format(caps: &crate::gpu_caps::GpuCaps) -> wgpu::TextureFormat {
        if !caps.hdr_float_rt {
            wgpu::TextureFormat::Rgba8Unorm
        } else {
            LSHADOW_FORMAT
        }
    }

    fn create_face_layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
        device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("light shadow face"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: true,
                    min_binding_size: wgpu::BufferSize::new(96),
                },
                count: None,
            }],
        })
    }

    fn new(
        device: &wgpu::Device,
        caps: &crate::gpu_caps::GpuCaps,
        face_layout: &wgpu::BindGroupLayout,
    ) -> Self {
        let side = if caps.is_powervr() {
            1
        } else {
            rustudio_core::mech::LSHADOW_ATLAS
        };
        let tex = |label: &str, format, usage| {
            device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some(label),
                    size: wgpu::Extent3d { width: side, height: side, depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage,
                    view_formats: &[],
                })
                .create_view(&Default::default())
        };
        let lfmt = Self::format(caps);
        let moments_view = tex(
            "light shadow moments",
            lfmt,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        );
        let depth_view = tex("light shadow depth", DEPTH_FORMAT, wgpu::TextureUsages::RENDER_ATTACHMENT);
        let n = rustudio_core::mech::LSHADOW_MAX_LIGHTS.max(1);
        let face_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("light shadow faces"),
            size: n as u64 * 6 * LSHADOW_FACE_STRIDE,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let face_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("light shadow face"),
            layout: face_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                    buffer: &face_buf,
                    offset: 0,
                    size: wgpu::BufferSize::new(96),
                }),
            }],
        });
        Self { moments_view, depth_view, face_buf, face_bg, key: None }
    }

    /// The six face view-projections of a light: 93° frusta (Studio's
    /// 1/0.94896), near LSHADOW_NEAR, far its Range.
    fn faces(pos: Vec3, range: f32) -> [(Mat4, Vec3); 6] {
        let axes = [Vec3::X, -Vec3::X, Vec3::Y, -Vec3::Y, Vec3::Z, -Vec3::Z];
        let fov = 2.0 * rustudio_core::mech::LSHADOW_TAN_HALF_FOV.atan();
        let proj = Mat4::perspective_rh(fov, 1.0, rustudio_core::mech::LSHADOW_NEAR, range.max(rustudio_core::mech::LSHADOW_NEAR * 2.0));
        axes.map(|a| {
            let up = if a.y.abs() > 0.5 { Vec3::Z } else { Vec3::Y };
            (proj * Mat4::look_to_rh(pos, a, up), a)
        })
    }

    /// A directional SurfaceLight projects from a virtual point behind the
    /// emitting rectangle. The near plane is the rectangle itself.
    fn surface_face(light: &LightRaw, pos: Vec3, range: f32) -> Option<(Mat4, Vec3, Vec3, f32)> {
        let cos_half = light.dir[3];
        let half_extent = light.surface_u[3].max(light.surface_v[3]);
        if light.color[3] < 1.5 || !(0.0 < cos_half && cos_half < 1.0) || half_extent <= 0.0 {
            return None;
        }
        let half_angle = cos_half.acos();
        let near = (half_extent / half_angle.tan()).max(rustudio_core::mech::LSHADOW_NEAR);
        let far = near + range;
        if far <= near {
            return None;
        }
        let axis = Vec3::from_slice(&light.dir[..3]);
        let up = Vec3::from_slice(&light.surface_v[..3]);
        let origin = pos - axis * near;
        let vp = Mat4::perspective_rh(2.0 * half_angle, 1.0, near, far)
            * Mat4::look_to_rh(origin, axis, up);
        Some((vp, axis, origin, far.recip()))
    }
}
const SAMPLES: u32 = 4;
const SHADOW_SIZE: u32 = rustudio_core::mech::SHADOW_MAP_TEXELS;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub struct Globals {
    pub view_proj: [[f32; 4]; 4],
    pub inv_view_proj: [[f32; 4]; 4],
    pub cam_pos: [f32; 4],
    pub sun_dir: [f32; 4],
    pub sun_color: [f32; 4],
    pub ambient: [f32; 4],
    pub outdoor: [f32; 4],
    pub sky_top: [f32; 4],
    pub sky_horizon: [f32; 4],
    pub params: [f32; 4],
    pub fog: [f32; 4],
    pub fog_color: [f32; 4],
    pub cc: [f32; 4],
    pub cc_tint: [f32; 4],
    pub bloom: [f32; 4],
    /// The sun's shadow cascades (sun_shadow.rs): world to each tile's
    /// (u, v, depth), each sphere (centre, radius²), each tile in the atlas.
    pub sun_casc: [[[f32; 4]; 4]; 4],
    pub sun_sphere: [[f32; 4]; 4],
    pub sun_rect: [[f32; 4]; 4],
    pub sky_rot: [f32; 4],
    /// Skybox irradiance facing +X, −X, +Y, −Y, +Z, −Z, times EnvironmentDiffuseScale.
    pub env: [[f32; 4]; 6],
    /// The sky's brightness (and its light's) by time of day.
    pub sky_tint: [f32; 4],
    /// Light grid (lightgrid.rs): xyz its first voxel, w studs out along the normal (0 = none yet).
    pub lightgrid: [f32; 4],
    /// Atmosphere (round 26): rgb the haze band colour (linear), w the
    /// band strength at the horizon (0 = no Atmosphere).
    pub atmos: [f32; 4],
    /// x EnvironmentSpecularScale (0 = no sky reflection), y roughness (round 26).
    pub env_spec: [f32; 4],
    /// Parts blocking local lights (round 26, lightocc.rs): xyz the grid's
    /// first voxel, w studs per voxel (0 = no grid).
    pub lightocc: [f32; 4],
    /// Atmosphere haze toward +X, −X, +Y, −Y, +Z, −Z (AdvSkyFS irradiance × FogColor).
    pub atmos_cube: [[f32; 4]; 6],
    /// x fogOffset.x, y fogOffset.y, z Glare, w Offset.
    pub atmos_sky: [f32; 4],
    /// xyz the glare's exponents per channel (from Decay).
    pub atmos_glare: [f32; 4],
    /// Studio's indoor environment light (AmbientCube[6..11]): the
    /// irradiance of textures/sky/indoor512 × EnvironmentDiffuseScale,
    /// +X, −X, +Y, −Y, +Z, −Z (Studio measurements "Environment light and AO").
    pub env_indoor: [[f32; 4]; 6],
    /// SkyGradientTop / Bottom (CB0[30] / [31]): the time-of-day sky
    /// levels c0², c1²; w EnvironmentDiffuse / SpecularScale.
    pub sky_grad: [[f32; 4]; 2],
    /// Lamp1: the back light (faces turned from Lamp0), rgb.
    pub lamp1: [f32; 4],
    /// Screen-space AO: x, y half the projection diagonal, z near plane, w on.
    pub ssao: [f32; 4],
    pub dof: [f32; 4],
    /// Render tuning: x shading detail (2 high, 1 medium, 0 low), y 1 =
    /// RUSTUDIO_PROBE_FLAT (a flat colour from every part, measuring the
    /// raster's cost without the shading), z the terrain probe, w Automatic.
    pub perf: [f32; 4],
    /// Studio's low-quality ambient terms with the environment cubes
    /// averaged into indoor and skylight contributions. Ambient .w is
    /// the low vertex shader's gloss byte, from our flat-material roughness.
    pub low_ambient: [f32; 4],
    pub low_outdoor: [f32; 4],
}

/// One local light as the shader reads it (see `Light` in shader.wgsl).
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable, Debug, Default)]
pub struct LightRaw {
    pub pos_range: [f32; 4],
    pub color: [f32; 4],
    pub dir: [f32; 4],
    pub extra: [f32; 4],
    pub surface_u: [f32; 4],
    pub surface_v: [f32; 4],
}

pub use rustudio_core::vertex::Vertex;

/// Box-projected UVs for built-in shapes. Each face is seen from outside
/// with its image upright: the front face (−Z) has image-left at +X (the
/// part's right), matching the classic clothing-template layout.
fn box_uv(p: Vec3, n: Vec3) -> [f32; 2] {
    let a = n.abs();
    if a.x >= a.y && a.x >= a.z {
        if n.x > 0.0 {
            [0.5 - p.z, 0.5 - p.y]
        } else {
            [p.z + 0.5, 0.5 - p.y]
        }
    } else if a.y >= a.z {
        if n.y > 0.0 {
            [0.5 - p.x, 0.5 - p.z]
        } else {
            [0.5 - p.x, p.z + 0.5]
        }
    } else if n.z < 0.0 {
        [0.5 - p.x, 0.5 - p.y]
    } else {
        [p.x + 0.5, 0.5 - p.y]
    }
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub struct LineVertex {
    pub pos: [f32; 3],
    pub color: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct InstanceRaw {
    r0: [f32; 4],
    r1: [f32; 4],
    r2: [f32; 4],
    size: [f32; 4],
    color: [f32; 4],
    extra: [f32; 4],
    uvt: [f32; 4],
    /// SurfaceAppearance emission: EmissiveTint² × EmissiveStrength.
    emissive: [f32; 4],
    /// SurfaceAppearance.Color (rgb, clamped 0..1) and w 1 for a part drawn
    /// with a SurfaceAppearance (Studio's per-instance constant beside the
    /// instance colour: a script tinting it only rewrites instance data).
    tint: [f32; 4],
}

/// The mesh detail policy stored on a MeshPart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MeshFidelity {
    Automatic,
    Precise,
    Performance,
}

impl MeshFidelity {
    pub fn from_enum(value: u32) -> Self {
        match value {
            1 => Self::Precise,
            2 => Self::Performance,
            _ => Self::Automatic,
        }
    }
}

/// How a texture combines with the part (shader `extra.w`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TexMode {
    None,
    /// Over the part colour (clothing, SurfaceAppearance AlphaMode Overlay):
    /// transparent texels show Color.
    Over,
    /// A decal: the texture's own alpha, tinted by the colour.
    Decal,
    /// The texture alone, alpha ignored (MeshPart TextureID, SpecialMesh
    /// TextureId: Studio shows neither Color nor alpha through them).
    Opaque,
    /// SpecialMesh TextureId multiplied by its VertexColor.
    OpaqueTinted,
    /// SurfaceAppearance AlphaMode Transparency: blended by texel alpha
    /// (drawn with the see-through parts even at Transparency 0).
    Cutout,
    /// SurfaceAppearance AlphaMode TintMask: texel alpha says where Color
    /// tints the texture; the part stays opaque.
    TintMask,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum MeshKind {
    Block = 0,
    Ball = 1,
    Cylinder = 2,
    Wedge = 3,
    CornerWedge = 4,
}

/// One part as the renderer sees it.
#[derive(Debug, Clone, Copy)]
pub struct PartDraw {
    pub xf: Xform,
    pub size: Vec3,
    /// Linear RGB.
    pub color: [f32; 3],
    pub alpha: f32,
    pub mesh: MeshKind,
    /// 0 plastic, 1 neon, 2 smooth, 3 glass.
    pub material: f32,
    pub placeholder: bool,
    pub hover: bool,
    /// Reflectance (0..1): the sky's reflection mixed into the colour.
    pub reflectance: f32,
    /// A loaded mesh (index from [`Renderer::add_mesh`]) drawn instead of `mesh`.
    pub custom_mesh: Option<u32>,
    /// A texture from [`Renderer::add_texture`].
    pub texture: Option<u32>,
    pub tex_mode: TexMode,
    /// UV scale (x, y) and offset (z, w), e.g. Texture tiling.
    pub uvt: [f32; 4],
    /// Emission (linear): the texture times its emissive mask times this.
    pub emissive: [f32; 3],
    /// The Material's darkening of textures (the part colour already has it).
    pub tex_albedo: f32,
    /// Legacy surfaces, 3 bits per face in Enum.NormalId order (Right, Top,
    /// Back, Left, Bottom, Front): 0 smooth, 1 studs, 2 weld / glue,
    /// 3 inlet, 4 universal (bands of Studio's studs.dds).
    pub surfaces: u32,
    /// Enum.Material value.
    pub material_id: u32,
    /// Material texture array layer (-1: none, draw flat).
    pub mat_layer: i32,
    /// Drawn with a SurfaceAppearance: its Color (sRGB, clamped 0..1), which
    /// multiplies the ColorMap texel before squaring (Studio's
    /// SurfaceAppearanceFS); None for every other part.
    pub surface_tint: Option<[f32; 3]>,
    /// BasePart.CastShadow: false keeps it out of the sun's shadow map.
    pub cast_shadow: bool,
}

impl PartDraw {
    pub const NO_UVT: [f32; 4] = [1.0, 1.0, 0.0, 0.0];
}

pub struct Frame<'a> {
    pub globals: Globals,
    pub postfx: crate::postfx::PostFxParams,
    pub quality: Option<crate::quality::Profile>,
    /// Ordinary (not reverse-Z) view-projection, for culling.
    pub cull_view_proj: Mat4,
    pub fov_y: f32,
    /// Local lights (at most MAX_LIGHTS).
    pub lights: &'a [LightRaw],
    /// Draw the sun's shadow cascades (`sun_cascades`).
    pub shadows: bool,
    pub sun_cascades: [crate::sun_shadow::Cascade; crate::sun_shadow::CASCADES],
    /// Drawn on top of what's already there (hover highlight).
    pub overlay: &'a [PartDraw],
    pub lines: &'a [LineVertex],
    /// Draw the sky (an orthographic game camera has none: Studio leaves
    /// black where nothing is).
    pub sky: bool,
    /// Terrain water's waves, animation and clearness (water.rs).
    pub water: crate::water::WaterLook,
    /// Terrain.Clouds (clouds.rs), drawn with the sky.
    pub clouds: Option<crate::clouds::CloudsLook>,
    /// The scene environment probe's work this frame (env_probe.rs).
    pub probe: Option<env_probe_gpu::ProbeFrame>,
}

/// Studs per side of the cells static parts are grouped into.
const CELL: f32 = rustudio_core::mech::RENDER_CELL;

/// Which pass a draw belongs to; None = blended part, sorted every frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
enum Pass {
    Opaque,
    Cutout,
    Decal,
}

fn pass_of(p: &PartDraw) -> Option<Pass> {
    if p.tex_mode == TexMode::Decal && p.texture.is_some() {
        // Texture batching changes coplanar decal layer order. Keep decals
        // with the sorted translucent draws so their source order survives
        // equal distances, and translucent hosts draw behind their decals.
        None
    } else if p.tex_mode == TexMode::Cutout && p.texture.is_some() {
        // SurfaceAppearance AlphaMode Transparency: opaque parts draw in the
        // opaque pass with alpha-to-coverage (MSAA) and cast alpha-tested
        // shadows (Studio's DefaultUnifiedSurfaceAppearanceDitheredFS / DepthFS);
        // translucent parts (Transparency > 0) blend back-to-front.
        if p.alpha >= 0.999 && p.material_id != 1584 {
            Some(Pass::Cutout)
        } else {
            None
        }
    } else if p.alpha >= 0.999 && p.material_id != 1584 {
        Some(Pass::Opaque)
    } else {
        None
    }
}

fn transparent_order(a_kind: f32, a_distance: f32, b_kind: f32, b_distance: f32) -> std::cmp::Ordering {
    let a_glass = (a_kind as u32 & 7) == 3;
    let b_glass = (b_kind as u32 & 7) == 3;
    b_glass.cmp(&a_glass).then_with(|| b_distance.total_cmp(&a_distance))
}

/// Builds the renderer on an adapter and draws frames through every pass
/// (rustudio-render's GPU tests and tests/dx12.rs): panics with the adapter
/// and wgpu's error when something is refused.
#[doc(hidden)]
pub mod gpu_check {
    use super::*;

    pub fn build_and_draw(instance: &wgpu::Instance, adapter: &wgpu::Adapter, limits: Option<wgpu::Limits>) {
        let info = adapter.get_info();
        let limits = limits.unwrap_or_else(|| crate::gpu_caps::required_limits(&adapter.limits()));
        let desc = wgpu::DeviceDescriptor {
            required_limits: limits,
            required_features: adapter.features() & wgpu::Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES,
            ..Default::default()
        };
        let (device, queue) = crate::gpu_caps::block_on(adapter.request_device(&desc))
            .unwrap_or_else(|e| panic!("{} ({:?}) refused rustudio's limits: {e}", info.name, info.backend));
        let caps = crate::gpu_caps::GpuCaps::of_adapter(adapter, &device);
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let mut r = Renderer::with_caps(&device, &queue, &caps);
        let rs = egui_wgpu::RenderState {
            adapter: adapter.clone(),
            available_adapters: vec![adapter.clone()],
            instance: instance.clone(),
            device: device.clone(),
            queue: queue.clone(),
            target_format: wgpu::TextureFormat::Rgba8Unorm,
            renderer: std::sync::Arc::new(egui::mutex::RwLock::new(egui_wgpu::Renderer::new(
                &device,
                wgpu::TextureFormat::Rgba8Unorm,
                Default::default(),
            ))),
            surface_config: egui_wgpu::SurfaceConfig::LOW_LATENCY,
        };
        let cam = Vec3::new(0.0, 20.0, 40.0);
        let view = Mat4::look_at_rh(cam, Vec3::ZERO, Vec3::Y);
        let proj = Mat4::perspective_rh(1.0, 16.0 / 9.0, 0.1, 1000.0);
        let mut globals: Globals = bytemuck::Zeroable::zeroed();
        globals.view_proj = (proj * view).to_cols_array_2d();
        let sun = Vec3::new(0.3, 0.8, 0.2).normalize();
        let cascades = crate::sun_shadow::cascades(cam, -cam.normalize(), [0.5, 0.9], sun, 0.2);
        // A projected decal can have no triangles on its chosen face.
        let mut doc = rustudio_core::doc::Document::new_place();
        let mut scene = crate::scene::Scene::default();
        scene.sync(&mut doc);
        let empty_mesh = r.add_mesh(&device, &[], &[], &[]);
        let empty_draw = PartDraw {
            xf: Xform { pos: Vec3::ZERO, rot: glam::Mat3::IDENTITY },
            size: Vec3::splat(4.0),
            custom_mesh: Some(empty_mesh),
            ..scene.parts[0].draw
        };
        r.set_item(Ref::new(), vec![empty_draw]);
        for quality in [None, Some(crate::quality::Profile::at(1)), Some(crate::quality::Profile::at(17))] {
            let frame = Frame {
                globals,
                postfx: Default::default(),
                quality,
                cull_view_proj: proj * view,
                fov_y: 1.0,
                lights: &[],
                shadows: true,
                sun_cascades: cascades,
                overlay: &[],
                lines: &[],
                sky: true,
                water: Default::default(),
                clouds: Some(crate::clouds::CloudsLook {
                    cover: 0.5,
                    density: 0.7,
                    color: [1.0; 3],
                    wind: Vec3::X,
                    fog: [0.0; 4],
                }),
                probe: None,
            };
            r.render(&rs, [320, 180], &frame);
        }
        // The env probe's faces and a ViewportFrame: drawn with the startup
        // pipelines into their own targets, so their sample counts must
        // agree (one sample on OpenGL).
        let mut tasks = vec![env_probe_gpu::Task::Face(0), env_probe_gpu::Task::Pyramid];
        tasks.push(env_probe_gpu::Task::Convolve { mip: 1, first: 0, count: 1 });
        let probe = env_probe_gpu::ProbeFrame { centre: Vec3::ZERO, tasks, blend: 0.5, swap: false };
        let frame = Frame {
            globals,
            postfx: Default::default(),
            quality: None,
            cull_view_proj: proj * view,
            fov_y: 1.0,
            lights: &[],
            shadows: true,
            sun_cascades: cascades,
            overlay: &[],
            lines: &[],
            sky: true,
            water: Default::default(),
            clouds: None,
            probe: Some(probe),
        };
        r.render(&rs, [320, 180], &frame);
        let (layer, part) = (Ref::new(), Ref::new());
        r.set_layer(part, Some(layer));
        r.set_item(part, vec![PartDraw { custom_mesh: None, ..scene.parts[0].draw }]);
        let req = vf::Request {
            size: [64, 64],
            cam: Xform { pos: Vec3::new(0.0, 0.0, 10.0), rot: glam::Mat3::IDENTITY },
            fov_y: 1.0,
            ambient: [0.5; 3],
            light: [1.0; 3],
            light_dir: -Vec3::Y,
            background: [0.0, 0.0, 0.0, 1.0],
        };
        r.render_viewport_frames(&rs, &std::collections::HashMap::from([(layer, req)]));
        assert!(r.vf_texture(layer).is_some(), "the ViewportFrame was not drawn");
        // The passes made on first use by a scene that has them.
        // (a device that cannot sample multisampled textures never builds 4x)
        let sample_counts: &[u32] = if caps.sampled_msaa() { &[1, SAMPLES] } else { &[1] };
        for &samples in sample_counts {
            drop(crate::world_gui::WorldGuiPass::new(&device, &queue, DISPLAY_FORMAT, scene_hdr_format(&caps), samples, caps.vertex_storage_buffers(3)));
            drop(crate::highlight::HighlightPass::new(&device, DISPLAY_FORMAT, DEPTH_FORMAT, samples, std::mem::size_of::<Vertex>() as u64));
        }
        let _ = device.poll(wgpu::PollType::wait_indefinitely());
        drop(r);
        let err = crate::gpu_caps::block_on(scope.pop());
        assert!(err.is_none(), "{} ({:?}): {err:?}", info.name, info.backend);
        eprintln!(
            "renderer built and drew on {} ({:?}), {} sampled textures per stage, reduced bindings {}",
            info.name, info.backend, device.limits().max_sampled_textures_per_shader_stage, caps.reduced_bindings()
        );
    }
}

#[cfg(test)]
mod gpu_tests {
    use super::*;

    #[test]
    fn primitive_parity_geometry() {
        let meshes = build_meshes();
        assert_eq!(meshes[MeshKind::Block as usize].len() / 3, 12);
        assert_eq!(meshes[MeshKind::Ball as usize].len() / 3, 432);
        assert_eq!(meshes[MeshKind::Cylinder as usize].len() / 3, 96);
        let points: Vec<_> = ball_outline_points().collect();
        for vertex in &meshes[MeshKind::Ball as usize] {
            assert!(points.iter().any(|p| p.distance(Vec3::from_array(vertex.pos)) < 1e-6));
        }
        for index in [MeshKind::Wedge as usize, MeshKind::CornerWedge as usize] {
            assert!(meshes[index].iter().any(|v| v.projection[0] == -99.0));
        }
        for index in [0usize, MeshKind::Ball as usize, MeshKind::Cylinder as usize] {
            assert!(meshes[index].iter().all(|v| v.projection[0] == 0.0));
        }
    }

    #[test]
    fn frustum_box_inside_distinguishes_interior_straddling_and_outside() {
        let proj = Mat4::perspective_rh(70.0_f32.to_radians(), 16.0 / 9.0, 0.1, 1000.0);
        let view = Mat4::look_to_rh(Vec3::ZERO, -Vec3::Z, Vec3::Y);
        let planes = frustum(proj * view);

        // Strictly inside frustum
        assert!(box_visible(&planes, Vec3::new(-1.0, -1.0, -25.0), Vec3::new(1.0, 1.0, -20.0)));
        assert!(box_inside(&planes, Vec3::new(-1.0, -1.0, -25.0), Vec3::new(1.0, 1.0, -20.0)));

        // Straddling left frustum plane
        assert!(box_visible(&planes, Vec3::new(-100.0, -1.0, -25.0), Vec3::new(0.0, 1.0, -20.0)));
        assert!(!box_inside(&planes, Vec3::new(-100.0, -1.0, -25.0), Vec3::new(0.0, 1.0, -20.0)));

        // Completely behind camera
        assert!(!box_visible(&planes, Vec3::new(-1.0, -1.0, 10.0), Vec3::new(1.0, 1.0, 20.0)));
        assert!(!box_inside(&planes, Vec3::new(-1.0, -1.0, 10.0), Vec3::new(1.0, 1.0, 20.0)));
    }

    #[test]
    fn native_cell_distance_selection_counts() {
        // Actual quality21 native draws, camera (16,20,-20), 128 domains.
        for (lo,hi,near,allocated,expected) in [
            ([-4.,-4.,-4.],[68.,68.,68.],false,1664,1489),
            ([-4.,-68.,-4.],[68.,4.,68.],false,1664,1423),
            ([-4.,-4.,-4.],[68.,68.,68.],true,2048,1830),
            ([-4.,-68.,-4.],[68.,4.,68.],true,2048,1749),
        ] {
            let range = GrassRange {start:0,ordinals:(0..allocated).collect(),allocated,near,lo:Vec3::from_array(lo),hi:Vec3::from_array(hi)};
            assert_eq!(range.count(Vec3::new(16.,20.,-20.))/6,expected);
        }
    }

    #[test]
    fn native_sun_grass_near_mid_selection_counts() {
        // Actual sun writer + receiver GPU ranges, native frames 377 / 8833.
        // Both X regions have identical distance at camera X=2 (margin 4).
        for x in [-64.0, 0.0] {
            for (z, near, allocated, camera_z, vertices) in [
                (-64.0, true, 8192, -34.0, 24570),
                (-64.0, false, 6656, -34.0, 19968),
                (0.0, true, 8192, -34.0, 19962),
                (0.0, false, 6656, -34.0, 16224),
                (-64.0, false, 6656, -150.0, 11163),
                (0.0, false, 6656, -150.0, 6594),
            ] {
                let range = GrassRange { start: 0, ordinals: (0..allocated).collect(), allocated, near,
                    lo: Vec3::new(x-4.0, -4.0, z-4.0),
                    hi: Vec3::new(x+68.0, 68.0, z+68.0) };
                // Rust uploads both sides; native submits one three-vertex triangle.
                assert_eq!(range.count(Vec3::new(2.0,28.0,camera_z)), vertices*2);
            }
        }
    }

    #[test]
    #[ignore = "writes integrated full-domain renderer selection evidence"]
    fn export_integrated_grass_selection() {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())).unwrap();
        let limits = crate::gpu_caps::required_limits(&adapter.limits());
        let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor { required_limits: limits, ..Default::default() })).unwrap();
        let mut renderer = Renderer::new(&device, &queue);
        let mut vox = rustudio_core::terrain::Voxels::empty();
        // Same FillBlock: x,z in [0,32), y in [-16,0), full Grass voxels.
        for x in 0..8 { for y in -4..0 { for z in 0..8 { vox.set([x,y,z],2,1.0); } } }
        let mut rows = Vec::new();
        for length in [0.7,0.1] {
            renderer.clear_terrain();
            for y in -1..=0 { for x in -1..=0 { for z in -1..=0 {
                let key = [x,y,z];
                let geometry = rustudio_core::terrain::grass_geometry_density(&vox,key,length,1.0);
                let positions: Vec<_> = geometry.cells.iter().map(|cell| cell.batch.blades.iter().map(|&(_,first)| geometry.vertices[first..first+3].iter().map(|v|v.pos).collect::<Vec<_>>()).collect::<Vec<_>>()).collect();
                renderer.set_terrain_grass_geometry(&device,key,geometry);
                if let Some(chunk) = renderer.terrain_grass.get(&key) {
                    for (range, blades) in chunk.grass_ranges.iter().zip(positions) {
                        let count = range.count(Vec3::new(16.,20.,-20.)) as usize / 6;
                        rows.push(serde_json::json!({"length":length,"key":key,"near":range.near,"lo":range.lo.to_array(),"hi":range.hi.to_array(),"allocated":range.allocated,"ordinals":range.ordinals,"selected_ordinals":range.ordinals[..count],"selected_triangles":blades[..count],"resident_triangles":blades}));
                    }
                }
            } } }
        }
        std::fs::write(concat!(env!("CARGO_MANIFEST_DIR"), "/../../checks/grass-full-re/integrated-selection/renderer-selection.json"),serde_json::to_vec(&rows).unwrap()).unwrap();
    }

    /// Every pipeline of the 3D view, built on this machine's GPU with the
    /// limits the app asks for (gpu_caps::required_limits): the WGSL through
    /// the platform's shader compiler (Metal on macOS, Vulkan/SPIR-V on
    /// Linux), with wgpu's validation errors caught, then frames drawn at
    /// full quality and at Automatic level 1 (the lazily made passes: HBAO,
    /// clouds, lower sample counts). Skipped with a note where there is no GPU.
    #[test]
    fn renderer_pipelines_build_on_this_gpu() {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let Ok(adapter) = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())) else {
            eprintln!("no GPU adapter here: skipped");
            return;
        };
        build_and_draw(&instance, &adapter, None);
    }

    /// The same at 16 sampled textures per stage and downlevel limits (the
    /// most an OpenGL adapter offers, wgpu-hal gles MAX_TEXTURE_SLOTS): the
    /// reduced binding set.
    #[test]
    fn renderer_builds_with_16_sampled_textures() {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let Ok(adapter) = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())) else {
            eprintln!("no GPU adapter here: skipped");
            return;
        };
        let mut limits = wgpu::Limits::downlevel_defaults().or_better_values_from(&wgpu::Limits {
            max_sampled_textures_per_shader_stage: 16,
            max_samplers_per_shader_stage: 16,
            ..wgpu::Limits::downlevel_defaults()
        });
        limits.max_sampled_textures_per_shader_stage = 16;
        limits.max_samplers_per_shader_stage = 16;
        // (what an HD 4600 offers through OpenGL besides the texture units)
        limits.max_texture_dimension_2d = 8192;
        limits.max_texture_dimension_3d = 2048;
        limits.max_storage_buffers_per_shader_stage = 8;
        limits.max_storage_textures_per_shader_stage = 8;
        limits.max_storage_buffer_binding_size = 128 << 20;
        limits.max_uniform_buffer_binding_size = 64 << 10;
        build_and_draw(&instance, &adapter, Some(limits));
    }

    /// A mesh over max_buffer_size uploads empty instead of panicking in
    /// wgpu (a 3.2M-triangle mesh against 256 MiB, issue #28); one whose
    /// corners are over it but whose indexed form fits is still drawn.
    #[test]
    fn oversized_mesh_uploads_empty() {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let Ok(adapter) = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())) else {
            eprintln!("no GPU adapter: oversized_mesh_uploads_empty skipped");
            return;
        };
        let limits = wgpu::Limits { max_buffer_size: 1 << 16, ..wgpu::Limits::downlevel_defaults() };
        let desc = wgpu::DeviceDescriptor { required_limits: limits, ..Default::default() };
        let (device, _queue) = pollster::block_on(adapter.request_device(&desc)).unwrap();
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        // All distinct, so not indexed: 2048 * 64 bytes is twice the limit.
        let verts: Vec<Vertex> = (0..2048)
            .map(|i| Vertex { pos: [i as f32, 0.0, 0.0], normal: [0.0, 1.0, 0.0], uv: [0.0; 2], projection: [0.0; 4], color: [0.0; 4] })
            .collect();
        let big = Mesh::upload(&device, "loaded mesh", &verts, wgpu::BufferUsages::VERTEX, None);
        let small = Mesh::upload(&device, "loaded mesh", &verts[..96], wgpu::BufferUsages::VERTEX, None);
        // One triangle 1200 times: 76,800 bytes of corners, 3 vertices indexed.
        let repeated: Vec<Vertex> = verts[..3].iter().cycle().take(1200).copied().collect();
        let shared = Mesh::upload(&device, "loaded mesh", &repeated, wgpu::BufferUsages::VERTEX, None);
        // Less than 25% sharing, but both buffers fit if indexed.
        let lightly_shared: Vec<Vertex> = verts[..950].iter().cycle().take(1200).copied().collect();
        let lightly_shared = Mesh::upload(&device, "loaded mesh", &lightly_shared, wgpu::BufferUsages::VERTEX, None);
        // Even perfect vertex sharing cannot make this index buffer fit.
        let too_many_indices: Vec<Vertex> = verts[..3].iter().cycle().take((1 << 14) + 2).copied().collect();
        let too_many_indices = Mesh::upload(&device, "loaded mesh", &too_many_indices, wgpu::BufferUsages::VERTEX, None);
        assert!(pollster::block_on(scope.pop()).is_none());
        assert_eq!((big.count, small.count), (0, 96));
        assert_eq!(shared.count, 1200);
        assert!(shared.ibuf.is_some());
        assert_eq!(lightly_shared.count, 1200);
        assert!(lightly_shared.ibuf.is_some());
        assert_eq!(too_many_indices.count, 0);
    }

    /// A CPU-skinned mesh keeps its slot while oversized and draws again
    /// when its new pose can be indexed within the buffer limit.
    #[test]
    fn oversized_skinned_mesh_keeps_its_slot_and_recovers() {
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let Ok(adapter) = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())) else {
            eprintln!("no GPU adapter: oversized_skinned_mesh_keeps_its_slot_and_recovers skipped");
            return;
        };
        let max = 16u64 << 20;
        let limits = wgpu::Limits { max_buffer_size: max, ..crate::gpu_caps::required_limits(&adapter.limits()) };
        let desc = wgpu::DeviceDescriptor { required_limits: limits, ..Default::default() };
        let (device, queue) = pollster::block_on(adapter.request_device(&desc)).unwrap();
        let caps = crate::gpu_caps::GpuCaps::of_adapter(&adapter, &device);
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let mut r = Renderer::with_caps(&device, &queue, &caps);
        // Distinct corners, so not indexed: just over the limit.
        let corners = (max as usize / std::mem::size_of::<Vertex>() / 3 + 1) * 3;
        let positions: Vec<Vec3> = (0..corners).map(|i| Vec3::new(i as f32, 0.0, 0.0)).collect();
        let normals = vec![Vec3::Y; corners];
        let first = r.set_mesh(&device, &queue, None, &positions, &normals, &[], &[]);
        let meshes = r.meshes.len();
        for _ in 0..3 {
            assert_eq!(r.set_mesh(&device, &queue, Some(first), &positions, &normals, &[], &[]), first);
        }
        assert_eq!(r.meshes.len(), meshes);
        assert_eq!(r.meshes[first as usize + BUILTIN_MESHES].count, 0);
        let shared: Vec<_> = positions[..3].iter().cycle().take(corners).copied().collect();
        assert_eq!(r.set_mesh(&device, &queue, Some(first), &shared, &normals, &[], &[]), first);
        assert_eq!(r.meshes.len(), meshes);
        let recovered = &r.meshes[first as usize + BUILTIN_MESHES];
        assert_eq!(recovered.count as usize, corners);
        assert!(recovered.ibuf.is_some());
        assert!(pollster::block_on(scope.pop()).is_none());
    }

    /// GPU skinning (`skin_mesh` + compute pass) accepts a >64-bone `v4` palette
    /// (split across multiple 26-bone subsets) without truncating bones >= 26 or >= 64.
    #[test]
    fn skin_mesh_supports_over_64_bones_palette() {
        use rustudio_core::mesh::{encode_mesh_v4_skinned, SkinBoneInput, SkinWeightInput};

        const NUM_BONES: usize = 68;
        let bones: Vec<SkinBoneInput> = (0..NUM_BONES)
            .map(|i| SkinBoneInput {
                name: format!("Bone_{i:02}"),
                parent: i.checked_sub(1),
                rot: glam::Mat3::IDENTITY,
                pos: Vec3::new(0.0, i as f32 * 0.1, 0.0),
            })
            .collect();
        let mut positions = Vec::with_capacity(NUM_BONES * 3);
        let mut normals = Vec::with_capacity(NUM_BONES * 3);
        let mut uvs = Vec::with_capacity(NUM_BONES * 3);
        let mut weights = Vec::with_capacity(NUM_BONES * 3);
        for b in 0..NUM_BONES {
            let y = b as f32 * 0.1;
            positions.push(Vec3::new(0.0, y, 0.0));
            positions.push(Vec3::new(1.0, y, 0.0));
            positions.push(Vec3::new(0.0, y + 0.05, 1.0));
            normals.extend_from_slice(&[Vec3::Z; 3]);
            uvs.extend_from_slice(&[glam::Vec2::ZERO; 3]);
            let w = SkinWeightInput {
                bones: [b as u16, 0, 0, 0],
                weights: [1.0, 0.0, 0.0, 0.0],
            };
            weights.extend_from_slice(&[w; 3]);
        }
        let mesh_bytes = encode_mesh_v4_skinned(&positions, &normals, &uvs, None, &bones, &weights);
        let key = "rbxtemp://test/render_v4_skinned_68_bones.mesh";
        let base = crate::skin::base(key, &mesh_bytes).expect("parse 68-bone v4 skinned mesh");

        let mut palette = vec![
            rustudio_core::math::Xform { pos: Vec3::ZERO, rot: glam::Mat3::IDENTITY };
            NUM_BONES
        ];
        palette[67].pos = Vec3::new(0.0, 2.0, 0.0);

        // Verify CPU reference deform first (always runs even without a GPU adapter).
        let (deformed, _) = crate::skin::deform(&base, &palette, Vec3::ONE, Vec3::ZERO);
        let expected_67 = base.positions[67 * 3] + Vec3::new(0.0, 2.0 / base.extent.y, 0.0);
        assert!(deformed[67 * 3].abs_diff_eq(expected_67, 1e-4));

        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let Ok(adapter) = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions::default())) else {
            eprintln!("no GPU adapter: skin_mesh_supports_over_64_bones_palette GPU check skipped");
            return;
        };
        let desc = wgpu::DeviceDescriptor {
            required_limits: crate::gpu_caps::required_limits(&adapter.limits()),
            ..Default::default()
        };
        let (device, queue) = pollster::block_on(adapter.request_device(&desc)).unwrap();
        let caps = crate::gpu_caps::GpuCaps::of_adapter(&adapter, &device);
        let scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let mut r = Renderer::with_caps(&device, &queue, &caps);
        let req = crate::skin_gpu::Request {
            key,
            base: &base,
            palette: &palette,
            scale: Vec3::ONE,
            origin: Vec3::ZERO,
        };
        let slot = r.skin_mesh(&device, &queue, None, &req);
        let m = &r.meshes[slot as usize + BUILTIN_MESHES];
        assert!(m.storage);
        assert_eq!(m.count as usize, base.positions.len());
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("skin_mesh_68_test"),
        });
        r.skin.encode(&mut encoder);
        queue.submit([encoder.finish()]);
        let _ = device.poll(wgpu::PollType::Wait { submission_index: None, timeout: None });
        assert!(pollster::block_on(scope.pop()).is_none());
    }

    use super::gpu_check::build_and_draw;

}

#[cfg(test)]
mod see_bounds_tests {
    use super::SeeBounds;
    use glam::{Mat4, Vec3};

    /// A camera at the origin looking down -Z (90° vertical field, square view).
    fn bounds() -> SeeBounds {
        let vp = Mat4::perspective_rh(std::f32::consts::FRAC_PI_2, 1.0, 0.1, 1000.0);
        SeeBounds::new(vp, [320, 320])
    }

    fn covers(rects: &[[u32; 4]], x: u32, y: u32) -> bool {
        rects.iter().any(|r| x >= r[0] && x < r[0] + r[2] && y >= r[1] && y < r[1] + r[3])
    }

    #[test]
    fn nothing_marks_nothing() {
        assert!(bounds().rects().is_empty());
    }

    #[test]
    fn a_small_part_marks_only_the_tiles_under_it() {
        let mut b = bounds();
        b.add_sphere(Vec3::new(0.0, 0.0, -10.0), 1.0);
        let rects = b.rects();
        // centre covered, merged into one rectangle, far corners not
        assert_eq!(rects.len(), 1, "{rects:?}");
        assert!(covers(&rects, 160, 160));
        assert!(!covers(&rects, 5, 5) && !covers(&rects, 315, 315));
        let area: u32 = rects.iter().map(|r| r[2] * r[3]).sum();
        assert!(area < 320 * 320 / 8, "{rects:?}");
    }

    #[test]
    fn a_part_reaching_behind_the_camera_marks_everything() {
        let mut b = bounds();
        b.add_sphere(Vec3::new(0.0, 0.0, -0.5), 2.0);
        assert_eq!(b.rects(), vec![[0, 0, 320, 320]]);
    }

    #[test]
    fn a_part_outside_the_view_marks_nothing() {
        let mut b = bounds();
        b.add_sphere(Vec3::new(500.0, 0.0, -10.0), 1.0);
        assert!(b.rects().is_empty());
    }

    #[test]
    fn two_parts_mark_two_regions() {
        let mut b = bounds();
        b.add_sphere(Vec3::new(-6.0, 6.0, -10.0), 0.5);
        b.add_sphere(Vec3::new(6.0, -6.0, -10.0), 0.5);
        let rects = b.rects();
        assert!(covers(&rects, 64, 64) && covers(&rects, 256, 256), "{rects:?}");
        assert!(!covers(&rects, 160, 160) && !covers(&rects, 256, 64), "{rects:?}");
    }
}

#[cfg(test)]
mod sky_env_tests {
    use super::*;

    #[test]
    fn prefilter_takes_only_six_faces_of_its_size() {
        let pre = rustudio_core::mech::ENV_PREFILTER_SIZE as usize;
        // A level of another size (a sky whose faces aren't 128 x 2^n) is
        // refused instead of read past its end.
        let wrong = vec![128u8; 6 * (pre + 22) * (pre + 22) * 4];
        assert!(prefilter_env_mips(&wrong, pre as u32, None).is_empty());
        let right = vec![128u8; 6 * pre * pre * 4];
        let mips = prefilter_env_mips(&right, pre as u32, None);
        assert_eq!(mips[0].1.len(), 6 * pre * pre * 4);
    }
}

#[cfg(test)]
mod caster_tests {
    use super::*;

    #[test]
    fn recolouring_keeps_the_casters_and_moving_or_hiding_does_not() {
        let mut a = HIDDEN;
        a.r0 = [1.0, 0.0, 0.0, 5.0];
        a.r1 = [0.0, 1.0, 0.0, 2.0];
        a.r2 = [0.0, 0.0, 1.0, -3.0];
        a.size = [4.0, 1.0, 2.0, 0.001];
        let mut b = a;
        b.color = [1.0, 0.2, 0.1, 1.0];
        b.emissive = [3.0; 4];
        b.tint = [0.5; 4];
        b.uvt = [0.25; 4];
        b.size[3] = 0.002;
        b.extra = [0.0, 16.0, 0.0, 2.0];
        assert!(casts_same(&a, &b));
        let mut moved = a;
        moved.r0[3] = 5.5;
        assert!(!casts_same(&a, &moved));
        let mut grown = a;
        grown.size[1] = 1.5;
        assert!(!casts_same(&a, &grown));
        let mut off = a;
        off.extra[1] = NO_SHADOW_BIT as f32;
        assert!(!casts_same(&a, &off));
        assert!(!casts_same(&a, &HIDDEN));
    }
}

#[cfg(test)]
mod transparent_order_tests {
    use super::transparent_order;
    use std::cmp::Ordering;

    #[test]
    fn glass_precedes_other_transparents_regardless_of_distance() {
        assert_eq!(transparent_order(3.0, 1.0, 0.0, 100.0), Ordering::Less);
        assert_eq!(transparent_order(6.0, 100.0, 3.0, 1.0), Ordering::Greater);
    }

    #[test]
    fn each_group_remains_back_to_front() {
        for kind in [0.0, 3.0, 6.0] {
            assert_eq!(transparent_order(kind, 100.0, kind, 1.0), Ordering::Less);
            assert_eq!(transparent_order(kind, 1.0, kind, 1.0), Ordering::Equal);
        }
    }

    #[test]
    fn glass_transparency_transitions_update_pass_slots_and_raw_consistently() {
        use super::{
            draw_key, pass_of, shows, to_raw, update_item_slots, Batch, Item, ItemState, Pass,
            PartDraw, RefSet, StaticLayout, HIDDEN,
        };
        use glam::{Mat3, Vec3};
        use rbx_dom_weak::types::Ref;
        use rustudio_core::math::Xform;

        let make_glass = |transparency: f32| PartDraw {
            xf: Xform { pos: Vec3::new(0.0, 4.0, 0.0), rot: Mat3::IDENTITY },
            size: Vec3::new(4.0, 4.0, 1.0),
            color: [0.5, 0.7, 0.9],
            alpha: 1.0 - transparency,
            mesh: super::MeshKind::Block,
            material: 3.0,
            placeholder: false,
            hover: false,
            reflectance: 0.0,
            custom_mesh: None,
            texture: None,
            tex_mode: super::TexMode::None,
            uvt: PartDraw::NO_UVT,
            emissive: [0.0; 3],
            tex_albedo: 1.0,
            surfaces: 0,
            material_id: 1568,
            mat_layer: 2,
            surface_tint: None,
            cast_shadow: true,
        };

        // 0.0 transparency -> Opaque pass, kind == 3.
        let d0 = make_glass(0.0);
        assert_eq!(pass_of(&d0), Some(Pass::Opaque));
        assert!(shows(&d0));
        let raw0 = to_raw(&d0, 0.0);
        assert_eq!(raw0.extra[0] as u32 & 7, 3);
        assert!((raw0.color[3] - 1.0).abs() < 1e-5);

        // Start as a settled Static opaque Glass part (as in Edit or Playtest start).
        let r = Ref::new();
        let mut st = StaticLayout::default();
        st.raw.push(raw0);
        st.radii.push(3.0);
        st.batches.push(Batch {
            pass: Pass::Opaque,
            key: draw_key(&d0),
            start: 0,
            count: 1,
            lo: Vec3::new(-2.0, 2.0, -0.5),
            hi: Vec3::new(2.0, 6.0, 0.5),
            has_hidden: false,
            all_low_opaque: super::raw_is_low_opaque(&raw0),
            all_plain_opaque: super::raw_is_plain_opaque(&raw0),
        });
        let mut item = Item {
            draws: vec![d0],
            bias: 0.0,
            state: ItemState::Static(vec![0]),
            moved: std::time::Instant::now(),
        };
        let mut per_frame = RefSet::default();
        let mut pending = 0usize;

        // Change Transparency 0.0 -> 0.5: must move out of Static into per_frame blended Glass pass.
        let d5 = make_glass(0.5);
        assert_eq!(pass_of(&d5), None);
        assert!(shows(&d5));
        let raw5 = to_raw(&d5, 0.0);
        assert_eq!(raw5.extra[0] as u32 & 7, 3);
        assert!((raw5.color[3] - 0.5).abs() < 1e-5);

        let same_place = pass_of(&item.draws[0]) == pass_of(&d5) && shows(&item.draws[0]) == shows(&d5);
        let static_ok = pass_of(&d5).is_some();
        item.draws = vec![d5];
        update_item_slots(r, &mut item, &mut st, &mut per_frame, &mut pending, same_place, static_ok);
        assert!(matches!(item.state, ItemState::Dynamic));
        assert!(per_frame.contains(&r), "transparent Glass must enter per_frame for glass_scene split pass");
        assert_eq!(st.raw[0].size, HIDDEN.size, "old static opaque slot must be hidden");
        assert!(st.batches[0].has_hidden);

        // Change Transparency 0.5 -> 0.8: remains Dynamic in per_frame with alpha 0.2.
        let d8 = make_glass(0.8);
        assert_eq!(pass_of(&d8), None);
        let raw8 = to_raw(&d8, 0.0);
        assert_eq!(raw8.extra[0] as u32 & 7, 3);
        assert!((raw8.color[3] - 0.2).abs() < 1e-5);
        item.draws = vec![d8];
        update_item_slots(r, &mut item, &mut st, &mut per_frame, &mut pending, true, false);
        assert!(per_frame.contains(&r));

        // Change Transparency 0.8 -> 0.0: returns to Opaque pass classification.
        let d_back = make_glass(0.0);
        assert_eq!(pass_of(&d_back), Some(Pass::Opaque));
        item.draws = vec![d_back];
        update_item_slots(r, &mut item, &mut st, &mut per_frame, &mut pending, false, true);
        assert!(per_frame.contains(&r));

        // Verify WGSL shader routes Glass (kind == 3) to the is_glass composite path
        // even at Low/Medium quality detail (g.perf.x < 1.5, used in Playtest quality 1..=14).
        let src = include_str!("shader.wgsl");
        assert!(
            src.contains("spec_pred(2u, g.perf.x < 1.5) && !(SPEC_SPECIAL_KINDS && kind > 2.5 && kind < 3.5)"),
            "shader.wgsl must exclude Glass (kind == 3) from the g.perf.x < 1.5 branch"
        );
    }
}

fn shows(p: &PartDraw) -> bool {
    p.alpha > 0.001
}

fn radius_of(p: &PartDraw) -> f32 {
    p.size.length() * 0.5
}

/// The camera is inside the part's box.
fn camera_inside(p: &PartDraw, cam: Vec3) -> bool {
    let local = p.xf.rot.transpose() * (cam - p.xf.pos);
    local.abs().cmple(p.size * 0.5).all()
}

#[derive(Debug, Clone, PartialEq)]
enum ItemState {
    /// New: drawn per frame until the next static rebuild.
    Pending,
    /// In the static buffer: slot per draw (u32::MAX = not drawn).
    Static(Vec<u32>),
    /// Moves (or is see-through): drawn per frame.
    Dynamic,
}

/// One part's draws (the part itself plus its decals).
struct Item {
    draws: Vec<PartDraw>,
    bias: f32,
    state: ItemState,
    /// Last time the part changed place or look (Dynamic parts quiet for
    /// DYNAMIC_SETTLE_S go back to the static batches).
    moved: Instant,
}

/// Same place within float noise: a CFrame write of the same value comes
/// back through the scene's transform maths with its low bits changed.
fn near_xf(a: &rustudio_core::math::Xform, b: &rustudio_core::math::Xform) -> bool {
    a.pos.abs_diff_eq(b.pos, 1e-4) && a.rot.abs_diff_eq(b.rot, 1e-5)
}

#[inline]
fn raw_is_low_opaque(part: &InstanceRaw) -> bool {
    (part.extra[0] as u32 & 7) < 3
}

#[inline]
fn raw_is_plain_opaque(part: &InstanceRaw) -> bool {
    let kind = part.extra[0] as u32 & 7;
    part.extra[3] == 0.0 && kind != 3 && kind != 5 && kind != 6
}

#[inline]
fn merge_sphere((c1, r1): (Vec3, f32), (c2, r2): (Vec3, f32)) -> (Vec3, f32) {
    let d = c2 - c1;
    let dist = d.length();
    if dist + r2 <= r1 {
        (c1, r1)
    } else if dist + r1 <= r2 {
        (c2, r2)
    } else {
        let r = (dist + r1 + r2) * 0.5;
        let c = if dist > 1e-6 { c1 + d * ((r - r1) / dist) } else { c1 };
        (c, r)
    }
}

struct Batch {
    pass: Pass,
    key: (usize, usize),
    lo: Vec3,
    hi: Vec3,
    start: u32,
    count: u32,
    has_hidden: bool,
    all_low_opaque: bool,
    all_plain_opaque: bool,
}

/// Anchored, opaque parts: uploaded once, sorted by (pass, mesh/texture,
/// cell, size) so each cell is one instanced draw that can be culled and
/// trimmed of its smallest parts with distance.
#[derive(Default)]
struct StaticLayout {
    raw: Vec<InstanceRaw>,
    /// Pass and (mesh, texture) per slot, for the next rebuild's merge.
    keys: Vec<(Pass, (usize, usize))>,
    /// Bounding radius per instance (descending within a batch).
    radii: Vec<f32>,
    batches: Vec<Batch>,
    /// Conservative solid occluder boxes extracted from opaque static parts,
    /// grouped into 128-stud cells sorted by surface area descending.
    occluders: Vec<crate::occlusion::OccluderBox>,
    occluder_cells: Vec<crate::occlusion::OccluderCell>,
    hidden: usize,
    /// Slots changed in place, uploaded next frame.
    writes: Vec<u32>,
    /// One of `writes` changed what the depth-only shadow passes read
    /// (`casts_same`), not just how the part looks.
    caster_writes: bool,
    /// Bounding spheres (before and after) of in-place caster changes since
    /// the last frame: SunCache drops only the cascades they reach.
    caster_dirty: Vec<(Vec3, f32)>,
}

/// A prefix of identical slots already lives on the GPU. Any slots with
/// pending writes are compared only after they have been uploaded, so the
/// prefix ends at the first such slot even when the two CPU copies agree.
fn static_upload_start(current: &StaticLayout, next: &[InstanceRaw]) -> usize {
    const CHUNK: usize = 32;
    let common = current.raw.len().min(next.len());
    let clean = current.writes.iter().min().map_or(common, |&slot| common.min(slot as usize));
    current.raw[..clean].chunks(CHUNK).zip(next[..clean].chunks(CHUNK))
        .take_while(|(old, new)| bytemuck::cast_slice::<_, u8>(old) == bytemuck::cast_slice::<_, u8>(new))
        .map(|(unchanged, _)| unchanged.len())
        .sum()
}

#[cfg(test)]
#[test]
fn static_upload_prefix_respects_unflushed_writes_and_moved_slots() {
    let mut current = StaticLayout { raw: vec![HIDDEN; 128], ..Default::default() };
    let mut next = current.raw.clone();
    assert_eq!(static_upload_start(&current, &next), 128);
    current.writes.push(93);
    assert_eq!(static_upload_start(&current, &next), 93);
    next[65].size[0] = 1.0;
    assert_eq!(static_upload_start(&current, &next), 64);
    assert_eq!(static_upload_start(&current, &next[..31]), 31);
}

/// Whether the shadow passes (vs_shadow: depth only) draw two instances
/// the same: their transform, size and CastShadow bit. A script recolouring
/// a static part every frame (a game's lamps) leaves its shadow alone.
fn casts_same(a: &InstanceRaw, b: &InstanceRaw) -> bool {
    a.r0 == b.r0
        && a.r1 == b.r1
        && a.r2 == b.r2
        && a.size[..3] == b.size[..3]
        && (a.extra[1] as u32 & NO_SHADOW_BIT) == (b.extra[1] as u32 & NO_SHADOW_BIT)
}

/// A stable sort of `v` by `cmp` that moves only indices while comparing,
/// then permutes `v` in place via cycle-chasing using a reusable `order` scratch
/// buffer — zero heap allocations once warmed and preserves `v`'s capacity.
fn sort_stable_by_with_order<T: Copy>(
    v: &mut [T],
    order: &mut Vec<u32>,
    cmp: impl Fn(&T, &T) -> std::cmp::Ordering,
) {
    if v.len() < 2 {
        return;
    }
    order.clear();
    order.extend(0..v.len() as u32);
    order.sort_by(|a, b| cmp(&v[*a as usize], &v[*b as usize]));
    if order.iter().enumerate().all(|(i, o)| *o as usize == i) {
        return;
    }
    for start in 0..order.len() {
        let mut cur = start;
        let mut src = order[cur];
        if src == u32::MAX || src as usize == cur {
            order[cur] = u32::MAX;
            continue;
        }
        let saved = v[cur];
        loop {
            order[cur] = u32::MAX;
            let src_idx = src as usize;
            if src_idx == start {
                v[cur] = saved;
                break;
            }
            v[cur] = v[src_idx];
            cur = src_idx;
            src = order[cur];
        }
    }
}

/// Convenience wrapper for tests.
#[cfg(test)]
fn sort_stable_by<T: Copy>(v: &mut Vec<T>, cmp: impl Fn(&T, &T) -> std::cmp::Ordering) {
    let mut order = Vec::new();
    sort_stable_by_with_order(v, &mut order, cmp);
}

/// An instance's bounding sphere (centre from its transform).
fn raw_sphere(raw: &InstanceRaw, radius: f32) -> (Vec3, f32) {
    (Vec3::new(raw.r0[3], raw.r1[3], raw.r2[3]), radius.max(Vec3::from_slice(&raw.size[..3]).length() * 0.5))
}

/// A hasher for Refs (random 128-bit ids, so a multiply-xor mix spreads
/// them): the renderer looks parts up by Ref every frame, and SipHash was
/// a measurable share of that.
#[derive(Default, Clone, Copy)]
pub struct RefHasher(u64);

impl std::hash::Hasher for RefHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for c in bytes.chunks(8) {
            let mut b = [0u8; 8];
            b[..c.len()].copy_from_slice(c);
            self.write_u64(u64::from_le_bytes(b));
        }
    }
    fn write_u64(&mut self, v: u64) {
        self.0 = (self.0.rotate_left(26) ^ v).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }
    fn write_u128(&mut self, v: u128) {
        self.write_u64(v as u64);
        self.write_u64((v >> 64) as u64);
    }
    fn write_isize(&mut self, v: isize) {
        self.write_u64(v as u64);
    }
    fn write_usize(&mut self, v: usize) {
        self.write_u64(v as u64);
    }
}

pub type RefMap<V> = HashMap<Ref, V, std::hash::BuildHasherDefault<RefHasher>>;
pub type RefSet = HashSet<Ref, std::hash::BuildHasherDefault<RefHasher>>;

/// `f32::total_cmp`'s order as unsigned integers.
fn total_order_bits(r: f32) -> u32 {
    let b = r.to_bits() as i32;
    (b ^ ((((b >> 31) as u32) >> 1) as i32)) as u32 ^ 0x8000_0000
}

#[test]
fn total_order_bits_sort_as_total_cmp() {
    let v = [f32::NAN, -f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.0, -0.0, 1.5, -1.5, 1e-40, -1e-40, 3.0e38, 0.25, 7.0];
    for a in v {
        for b in v {
            assert_eq!(a.total_cmp(&b), total_order_bits(a).cmp(&total_order_bits(b)), "{a} {b}");
        }
    }
}

/// Counters for the last frame (shown in the bench report).
#[derive(Default, Debug, Clone, Copy)]
pub struct RenderStats {
    pub items: usize,
    pub static_instances: usize,
    pub batches: usize,
    pub per_frame_items: usize,
    pub drawn_instances: usize,
    pub draw_calls: usize,
    pub culled_batches: usize,
    pub lod_skipped: usize,
    pub rebuilds: u64,
}

/// A small, stable depth nudge per part so exactly coplanar faces of two
/// parts always resolve the same way instead of flickering. From the part's
/// own size and placement, not its Ref (Refs are random per run: which of
/// two coplanar floors showed changed from run to run).
fn bias_of(draws: &[PartDraw]) -> f32 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    if let Some(d) = draws.first() {
        for v in d.size.to_array().into_iter().chain(d.xf.pos.to_array()) {
            v.to_bits().hash(&mut h);
        }
    }
    (h.finish() % 16) as f32 * rustudio_core::mech::DEPTH_BIAS_STEP
}

fn spread(v: u64) -> u64 {
    let mut x = v & 0x1f_ffff;
    x = (x | x << 32) & 0x1f_0000_0000_ffff;
    x = (x | x << 16) & 0x1f_0000_ff00_00ff;
    x = (x | x << 8) & 0x100f_00f0_0f00_f00f;
    x = (x | x << 4) & 0x10c3_0c30_c30c_30c3;
    (x | x << 2) & 0x1249_2492_4924_9249
}

/// Z-order of a cell, so neighbouring cells sit next to each other.
fn morton(c: [i32; 3]) -> u64 {
    let o = |v: i32| (v + (1 << 20)) as u64;
    spread(o(c[0])) | spread(o(c[1])) << 1 | spread(o(c[2])) << 2
}

/// World-space bounding box of a draw.
fn aabb_of(p: &PartDraw) -> (Vec3, Vec3) {
    let r = p.xf.rot;
    let h = p.size * 0.5;
    let ext = r.x_axis.abs() * h.x + r.y_axis.abs() * h.y + r.z_axis.abs() * h.z;
    (p.xf.pos - ext, p.xf.pos + ext)
}

/// Frustum planes (normal, d) from a view-projection matrix (depth 0..1).
pub fn frustum(m: Mat4) -> [glam::Vec4; 5] {
    let (r0, r1, r2, r3) = (m.row(0), m.row(1), m.row(2), m.row(3));
    let n = |p: glam::Vec4| p / p.truncate().length().max(1e-6);
    [n(r3 + r0), n(r3 - r0), n(r3 + r1), n(r3 - r1), n(r2)]
}

fn box_visible(planes: &[glam::Vec4; 5], lo: Vec3, hi: Vec3) -> bool {
    planes.iter().all(|p| {
        let v = Vec3::new(
            if p.x > 0.0 { hi.x } else { lo.x },
            if p.y > 0.0 { hi.y } else { lo.y },
            if p.z > 0.0 { hi.z } else { lo.z },
        );
        p.truncate().dot(v) + p.w >= 0.0
    })
}

/// True when the entire box `[lo, hi]` lies strictly inside all five frustum planes.
fn box_inside(planes: &[glam::Vec4; 5], lo: Vec3, hi: Vec3) -> bool {
    planes.iter().all(|p| {
        let v = Vec3::new(
            if p.x > 0.0 { lo.x } else { hi.x },
            if p.y > 0.0 { lo.y } else { hi.y },
            if p.z > 0.0 { lo.z } else { hi.z },
        );
        p.truncate().dot(v) + p.w >= 0.0
    })
}

/// World-space AABB of an uploaded `InstanceRaw`.
fn raw_aabb(raw: &InstanceRaw) -> (Vec3, Vec3) {
    let h = Vec3::new(raw.size[0], raw.size[1], raw.size[2]) * 0.5;
    let ext = Vec3::new(raw.r0[0], raw.r0[1], raw.r0[2]).abs() * h.x
        + Vec3::new(raw.r1[0], raw.r1[1], raw.r1[2]).abs() * h.y
        + Vec3::new(raw.r2[0], raw.r2[1], raw.r2[2]).abs() * h.z;
    let pos = Vec3::new(raw.r0[3], raw.r1[3], raw.r2[3]);
    (pos - ext, pos + ext)
}

/// True when an `InstanceRaw` is strictly opaque solid geometry eligible to act
/// as a software occlusion culler occluder (excludes hidden, transparent, Glass,
/// Water, ForceField, Decal, and Cutout draws).
fn raw_is_solid_occluder(raw: &InstanceRaw) -> bool {
    let kind = raw.extra[0] as u32 & 7;
    let tm = raw.extra[3];
    raw.color[3] >= 0.999
        && raw.size[0] > 0.0
        && raw.size[1] > 0.0
        && raw.size[2] > 0.0
        && kind != 3
        && kind != 5
        && kind != 6
        && tm != 2.0
        && tm != 5.0
}

pub fn sphere_visible(planes: &[glam::Vec4; 5], c: Vec3, r: f32) -> bool {
    planes.iter().all(|p| p.truncate().dot(c) + p.w >= -r)
}

/// The pixels a frame's decals and see-through parts can cover: the
/// see-through encode and decode passes (SeeThrough) only run there, since
/// outside every layer they change nothing (encode writes alpha 0, decode
/// keeps alpha-0 samples as they are). Kept as a TILES x TILES mask of the
/// view: each item marks the tiles under its screen rectangle. Conservative:
/// an item's bounding sphere (its box's, as frustum culling uses), plus a
/// margin; a box behind or across the camera plane, or a skinned mesh,
/// marks the whole view.
/// RUSTUDIO_SEE_FULL=1: always the whole view.
struct SeeBounds {
    view_proj: Mat4,
    size: [u32; 2],
    rows: [u32; SeeBounds::TILES],
}

impl SeeBounds {
    const TILES: usize = 32;
    /// Pixels added on each side (MSAA samples and rasterisation at the edge).
    const MARGIN: f32 = 4.0;

    fn new(view_proj: Mat4, size: [u32; 2]) -> Self {
        static FULL: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let mut b = SeeBounds { view_proj, size, rows: [0; Self::TILES] };
        if *FULL.get_or_init(|| std::env::var_os("RUSTUDIO_SEE_FULL").is_some()) {
            b.set_full();
        }
        b
    }

    fn set_full(&mut self) {
        self.rows = [u32::MAX; Self::TILES];
    }

    /// The tile column / row holding pixel coordinate `v` of `extent`.
    fn tile(v: f32, extent: u32) -> usize {
        ((v / extent as f32 * Self::TILES as f32).floor().max(0.0) as usize).min(Self::TILES - 1)
    }

    fn add_box(&mut self, lo: Vec3, hi: Vec3) {
        if self.rows[0] == u32::MAX && self.rows.iter().all(|r| *r == u32::MAX) {
            return;
        }
        if !(lo.is_finite() && hi.is_finite()) {
            self.set_full();
            return;
        }
        let (w, h) = (self.size[0] as f32, self.size[1] as f32);
        let (mut a, mut b) = (glam::Vec2::splat(f32::MAX), glam::Vec2::splat(f32::MIN));
        for i in 0..8 {
            let c = Vec3::new(
                if i & 1 == 0 { lo.x } else { hi.x },
                if i & 2 == 0 { lo.y } else { hi.y },
                if i & 4 == 0 { lo.z } else { hi.z },
            );
            let clip = self.view_proj * c.extend(1.0);
            if !(clip.w > 1e-3) {
                self.set_full();
                return;
            }
            let p = glam::Vec2::new((clip.x / clip.w * 0.5 + 0.5) * w, (0.5 - clip.y / clip.w * 0.5) * h);
            a = a.min(p);
            b = b.max(p);
        }
        a -= glam::Vec2::splat(Self::MARGIN);
        b += glam::Vec2::splat(Self::MARGIN);
        if b.x < 0.0 || b.y < 0.0 || a.x >= w || a.y >= h {
            return;
        }
        let (c0, c1) = (Self::tile(a.x, self.size[0]), Self::tile(b.x, self.size[0]));
        let (r0, r1) = (Self::tile(a.y, self.size[1]), Self::tile(b.y, self.size[1]));
        let mask = ((1u64 << (c1 + 1)) - (1u64 << c0)) as u32;
        for row in &mut self.rows[r0..=r1] {
            *row |= mask;
        }
    }

    fn add_sphere(&mut self, c: Vec3, r: f32) {
        let r = Vec3::splat(r);
        self.add_box(c - r, c + r);
    }

    /// The marked tiles as scissor rectangles (x, y, width, height): runs of
    /// tiles along a row, merged with the same run on the rows below, written
    /// into reusable scratch buffers to avoid per-frame allocations.
    fn fill_rects(&self, dst: &mut Vec<[u32; 4]>, tmp: &mut Vec<([u32; 4], usize)>) {
        dst.clear();
        tmp.clear();
        if self.rows.iter().all(|&b| b == 0) {
            return;
        }
        let edge = |i: usize, extent: u32| (i as u64 * extent as u64 / Self::TILES as u64) as u32;
        for (r, &bits) in self.rows.iter().enumerate() {
            if bits == 0 {
                continue;
            }
            let mut c = 0;
            while c < Self::TILES {
                if bits & (1 << c) == 0 {
                    c += 1;
                    continue;
                }
                let c0 = c;
                while c < Self::TILES && bits & (1 << c) != 0 {
                    c += 1;
                }
                let (x0, x1) = (edge(c0, self.size[0]), edge(c, self.size[0]));
                let (y0, y1) = (edge(r, self.size[1]), edge(r + 1, self.size[1]));
                match tmp.iter_mut().find(|(o, last)| *last + 1 == r && o[0] == x0 && o[2] == x1 - x0) {
                    Some((o, last)) => {
                        o[3] = y1 - o[1];
                        *last = r;
                    }
                    None => tmp.push(([x0, y0, x1 - x0, y1 - y0], r)),
                }
            }
        }
        for &(o, _) in tmp.iter() {
            if o[2] > 0 && o[3] > 0 {
                dst.push(o);
            }
        }
    }

    #[cfg(test)]
    fn rects(&self) -> Vec<[u32; 4]> {
        let mut dst = Vec::new();
        let mut tmp = Vec::new();
        self.fill_rects(&mut dst, &mut tmp);
        dst
    }
}

fn box_distance(p: Vec3, lo: Vec3, hi: Vec3) -> f32 {
    (p.clamp(lo, hi) - p).length()
}

const HIDDEN: InstanceRaw = InstanceRaw {
    r0: [0.0; 4],
    r1: [0.0; 4],
    r2: [0.0; 4],
    size: [0.0; 4],
    color: [0.0; 4],
    extra: [0.0; 4],
    uvt: [0.0; 4],
    emissive: [0.0; 4],
    tint: [0.0; 4],
};

/// Terrain palette entries: 23 SmoothGrid materials × top / side / bottom.
pub const TERRAIN_PALETTE: usize = 69;

/// One terrain chunk's triangles (round 21) and their bounds.
struct GrassRange {
    start: u32,
    ordinals: Vec<usize>,
    allocated: usize,
    near: bool,
    lo: Vec3,
    hi: Vec3,
}
impl GrassRange {
    fn count(&self, camera: Vec3) -> u32 {
        let distance = camera.distance(camera.clamp(self.lo, self.hi));
        let cap = rustudio_core::mech::GRASS_RADIUS;
        let factor = (2.0 / (1.0 + distance.min(cap) / cap) - 1.0).clamp(0.0, 1.0);
        let group = if self.near {3} else {1};
        let limit = ((self.allocated / group) as f32 * factor).trunc() as usize * group;
        (self.ordinals.partition_point(|&o| o < limit) * 6) as u32
    }
}
struct TerrainChunk {
    grass_ranges: Vec<GrassRange>,
    diagnostic_positions: Vec<[f32; 3]>,
    vbuf: wgpu::Buffer,
    capacity: u64,
    count: u32,
    lo: Vec3,
    hi: Vec3,
    wind_pad: f32,
}

impl TerrainChunk {
    #[inline]
    fn byte_len(&self) -> u64 {
        self.count as u64 * std::mem::size_of::<rustudio_core::terrain::TerrainVertex>() as u64
    }
}

const TERRAIN_BUF_POOL_MAX: usize = 32;

fn recycle_terrain_buf(pool: &mut Vec<(wgpu::Buffer, u64)>, vbuf: wgpu::Buffer, capacity: u64) {
    if pool.len() < TERRAIN_BUF_POOL_MAX {
        pool.push((vbuf, capacity));
    }
}

fn acquire_terrain_buf(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    pool: &mut Vec<(wgpu::Buffer, u64)>,
    bytes: &[u8],
    label: &str,
) -> (wgpu::Buffer, u64) {
    let needed = bytes.len() as u64;
    let max_fit = needed.saturating_mul(2).max(64 * 1024);
    if let Some((idx, _)) = pool
        .iter()
        .enumerate()
        .filter(|(_, (_, cap))| *cap >= needed && *cap <= max_fit)
        .min_by_key(|(_, (_, cap))| *cap)
    {
        let (vbuf, cap) = pool.swap_remove(idx);
        queue.write_buffer(&vbuf, 0, bytes);
        return (vbuf, cap);
    }
    let alloc = needed.next_power_of_two().max(4096);
    let vbuf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some(label),
        size: alloc,
        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    queue.write_buffer(&vbuf, 0, bytes);
    (vbuf, alloc)
}

fn upsert_terrain_chunk(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    pool: &mut Vec<(wgpu::Buffer, u64)>,
    map: &mut rustc_hash::FxHashMap<[i32; 3], TerrainChunk>,
    key: [i32; 3],
    verts: &[rustudio_core::terrain::TerrainVertex],
    label: &str,
    compute_wind_pad: bool,
) -> bool {
    if verts.is_empty() {
        if let Some(old) = map.remove(&key) {
            recycle_terrain_buf(pool, old.vbuf, old.capacity);
            return true;
        }
        return false;
    }
    let (mut lo, mut hi) = (Vec3::splat(f32::MAX), Vec3::splat(f32::MIN));
    let mut wind_pad = 0.0_f32;
    for v in verts {
        let p = Vec3::from(v.pos);
        lo = lo.min(p);
        hi = hi.max(p);
        if compute_wind_pad {
            // |noise| <= 1; native default direction=.5, amplitude=1.0275.
            wind_pad = wind_pad.max(0.2 * v.wind_local[2]);
        }
    }
    if wind_pad > 0.0 {
        let pad = Vec3::new(wind_pad, 0.0, wind_pad);
        lo -= pad;
        hi += pad;
    }
    static CULL_EXPORT_ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let want_diag = *CULL_EXPORT_ON.get_or_init(|| std::env::var_os("RUSTUDIO_CULL_EXPORT").is_some());
    let bytes: &[u8] = bytemuck::cast_slice(verts);
    let needed = bytes.len() as u64;
    let max_keep = needed.saturating_mul(4).max(64 * 1024);
    if let Some(chunk) = map.get_mut(&key) {
        if chunk.capacity >= needed && chunk.capacity <= max_keep {
            queue.write_buffer(&chunk.vbuf, 0, bytes);
        } else {
            let (new_buf, new_cap) = acquire_terrain_buf(device, queue, pool, bytes, label);
            let old_buf = std::mem::replace(&mut chunk.vbuf, new_buf);
            let old_cap = std::mem::replace(&mut chunk.capacity, new_cap);
            recycle_terrain_buf(pool, old_buf, old_cap);
        }
        chunk.grass_ranges.clear();
        if want_diag {
            chunk.diagnostic_positions.clear();
            chunk.diagnostic_positions.extend(verts.iter().map(|v| v.pos));
        } else {
            chunk.diagnostic_positions.clear();
        }
        chunk.count = verts.len() as u32;
        chunk.lo = lo;
        chunk.hi = hi;
        chunk.wind_pad = wind_pad;
    } else {
        let (vbuf, capacity) = acquire_terrain_buf(device, queue, pool, bytes, label);
        map.insert(
            key,
            TerrainChunk {
                grass_ranges: Vec::new(),
                diagnostic_positions: if want_diag { verts.iter().map(|v| v.pos).collect() } else { Vec::new() },
                vbuf,
                capacity,
                count: verts.len() as u32,
                lo,
                hi,
                wind_pad,
            },
        );
    }
    true
}

/// Layers with their own Studio material constants in `MaterialArrays::params`.
const MAT_PARAM_LAYERS: usize = 256;
/// Compact material-constants layer count for GPUs with 16 KiB UBO limits (e.g. PowerVR GE8320).
const MAT_PARAM_LAYERS_COMPACT: usize = 128;

/// Two RGBA8 texture arrays of material maps (layer = pack), mipmapped, and
/// the part shader's per-layer material constants (shader `mat_params`):
/// 5 vec4 per layer: detail/tiling, noise/type, far tiling/emissive R,
/// cutoffs/emissive G, cutoff scales/emissive B; then Studio's 32²
/// noise and 128² Wang index, packed as exact integers in f32 lanes.
struct MaterialArrays {
    albedo: wgpu::Texture,
    surface: wgpu::Texture,
    emission: wgpu::Texture,
    albedo_view: wgpu::TextureView,
    surface_view: wgpu::TextureView,
    emission_view: wgpu::TextureView,
    size: u32,
    capacity: u32,
    layers: std::collections::HashMap<u64, u32>,
    cpu: Vec<std::sync::Arc<crate::matpack::Maps>>,
    max_param_layers: usize,
    params: Vec<[f32; 4]>,
    params_buf: wgpu::Buffer,
}

impl MaterialArrays {
    /// The default constants: no detail map, textureTiling 1, tiled; noise.
    fn default_params(compact: bool) -> Vec<[f32; 4]> {
        let layers = if compact { MAT_PARAM_LAYERS_COMPACT } else { MAT_PARAM_LAYERS };
        let extra = if compact { 256 } else { 256 + 1024 };
        let mut p = Vec::with_capacity(layers * 5 + extra);
        for _ in 0..layers {
            p.push([-1.0, 0.0, 0.0, 1.0]);
            p.push([0.0, 0.0, 4.0, 1.0]);
            p.push([1.0, 1.0, 1.0, 0.0]);
            p.push([0.0; 4]);
            p.push([1.0, 1.0, 1.0, 0.0]);
        }
        p.extend(crate::matpack::detile_noise().chunks(4).map(|c| [c[0], c[1], c[2], c[3]]));
        if !compact {
            p.extend(crate::matpack::wang_index());
        }
        p
    }

    fn new(device: &wgpu::Device, queue: &wgpu::Queue, size: u32, capacity: u32, compact: bool) -> Self {
        let max_param_layers = if compact { MAT_PARAM_LAYERS_COMPACT } else { MAT_PARAM_LAYERS };
        Self::with_params(device, queue, size, capacity, max_param_layers, Self::default_params(compact))
    }

    fn with_params(device: &wgpu::Device, queue: &wgpu::Queue, size: u32, capacity: u32, max_param_layers: usize, params: Vec<[f32; 4]>) -> Self {
        // (OpenGL: a one-layer array would be made a plain 2D texture)
        let layers = if crate::gpu_caps::single_layer_arrays_break(device) { capacity.max(2) } else { capacity };
        let make = |label, format| {
            device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: wgpu::Extent3d {
                    width: size,
                    height: size,
                    depth_or_array_layers: layers,
                },
                mip_level_count: mip_levels(size, size),
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                // (COPY_SRC: growing the arrays copies the layers across)
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            })
        };
        let view = |t: &wgpu::Texture| {
            t.create_view(&wgpu::TextureViewDescriptor {
                dimension: Some(wgpu::TextureViewDimension::D2Array),
                ..Default::default()
            })
        };
        let albedo = make("material albedo", wgpu::TextureFormat::Rgba8Unorm);
        let surface = make("material surface", wgpu::TextureFormat::Rgba8Unorm);
        let emission = make("material emission and tint", wgpu::TextureFormat::Rg8Unorm);
        let params_bytes = bytemuck::cast_slice(&params);
        let params_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("material params"),
            size: params_bytes.len() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        queue.write_buffer(&params_buf, 0, params_bytes);
        MaterialArrays {
            albedo_view: view(&albedo),
            surface_view: view(&surface),
            emission_view: view(&emission),
            albedo,
            surface,
            emission,
            size,
            capacity,
            layers: Default::default(),
            cpu: Vec::new(),
            max_param_layers,
            params,
            params_buf,
        }
    }

    /// Copies `from`'s first `layers` layers (every mip) into these arrays.
    fn copy_layers(&self, device: &wgpu::Device, queue: &wgpu::Queue, from: &MaterialArrays, layers: u32) {
        if layers == 0 || from.size != self.size {
            return;
        }
        let mut enc = device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("material arrays grow") });
        for (src, dst) in [(&from.albedo, &self.albedo), (&from.surface, &self.surface), (&from.emission, &self.emission)] {
            for mip in 0..mip_levels(self.size, self.size) {
                let side = (self.size >> mip).max(1);
                let at = |texture| wgpu::TexelCopyTextureInfo {
                    texture,
                    mip_level: mip,
                    origin: wgpu::Origin3d::ZERO,
                    aspect: wgpu::TextureAspect::All,
                };
                enc.copy_texture_to_texture(at(src), at(dst), wgpu::Extent3d { width: side, height: side, depth_or_array_layers: layers });
            }
        }
        queue.submit(Some(enc.finish()));
    }

    fn upload(&self, queue: &wgpu::Queue, layer: u32, maps: &crate::matpack::Pixels) {
        for (tex, data, channels) in [(&self.albedo, &maps.albedo, 4), (&self.surface, &maps.surface, 4), (&self.emission, &maps.emission_tint, 2)] {
            for (mip, (at, size)) in crate::matpack::mip_levels().into_iter().enumerate() {
                let at = at / (4 / channels) as usize;
                let bytes = (size * size * channels) as usize;
                let Some(level) = data.get(at..at + bytes) else {
                    break;
                };
                queue.write_texture(
                    wgpu::TexelCopyTextureInfo {
                        texture: tex,
                        mip_level: mip as u32,
                        origin: wgpu::Origin3d {
                            x: 0,
                            y: 0,
                            z: layer,
                        },
                        aspect: wgpu::TextureAspect::All,
                    },
                    level,
                    wgpu::TexelCopyBufferLayout {
                        offset: 0,
                        bytes_per_row: Some(size * channels),
                        rows_per_image: Some(size),
                    },
                    wgpu::Extent3d {
                        width: size,
                        height: size,
                        depth_or_array_layers: 1,
                    },
                );
            }
        }
    }
}

/// Big shared vertex and index buffers that loaded meshes are placed in
/// (`MeshPool`): one buffer pair for thousands of meshes, so draws of
/// different meshes keep the same bindings and the GPU tracks a few
/// buffers instead of one or two per mesh. Same vertices and indices: a
/// mesh draws with its first index and base vertex.
pub(crate) struct Slab {
    vbuf: wgpu::Buffer,
    ibuf: wgpu::Buffer,
    id: u64,
    /// Free byte ranges (start, length) of the vertex and index buffers.
    free: std::sync::Mutex<[Vec<(u64, u64)>; 2]>,
}

#[cfg(target_os = "android")]
const SLAB_VERTEX_BYTES: u64 = 8 << 20;
#[cfg(not(target_os = "android"))]
const SLAB_VERTEX_BYTES: u64 = 32 << 20;
#[cfg(target_os = "android")]
const SLAB_INDEX_BYTES: u64 = 4 << 20;
#[cfg(not(target_os = "android"))]
const SLAB_INDEX_BYTES: u64 = 16 << 20;

impl Slab {
    fn take(&self, which: usize, len: u64) -> Option<u64> {
        let mut free = self.free.lock().unwrap_or_else(|e| e.into_inner());
        let list = &mut free[which];
        let i = list.iter().position(|r| r.1 >= len)?;
        let (start, have) = list[i];
        if have == len {
            list.remove(i);
        } else {
            list[i] = (start + len, have - len);
        }
        Some(start)
    }
    fn give(&self, which: usize, start: u64, len: u64) {
        let mut free = self.free.lock().unwrap_or_else(|e| e.into_inner());
        let list = &mut free[which];
        let at = list.partition_point(|r| r.0 < start);
        list.insert(at, (start, len));
        // (join neighbours)
        if at + 1 < list.len() && list[at].0 + list[at].1 == list[at + 1].0 {
            list[at].1 += list[at + 1].1;
            list.remove(at + 1);
        }
        if at > 0 && list[at - 1].0 + list[at - 1].1 == list[at].0 {
            list[at - 1].1 += list[at].1;
            list.remove(at);
        }
    }
    fn is_empty(&self) -> bool {
        let free = self.free.lock().unwrap_or_else(|e| e.into_inner());
        free[0].len() == 1
            && free[0][0] == (0, SLAB_VERTEX_BYTES)
            && free[1].len() == 1
            && free[1][0] == (0, SLAB_INDEX_BYTES)
    }
}

/// A mesh's place in a slab, given back when the last copy of the mesh
/// (a culling alias shares it) goes.
pub(crate) struct SlabRange {
    slab: std::sync::Arc<Slab>,
    v: (u64, u64),
    i: Option<(u64, u64)>,
}

impl Drop for SlabRange {
    fn drop(&mut self) {
        self.slab.give(0, self.v.0, self.v.1);
        if let Some((s, l)) = self.i {
            self.slab.give(1, s, l);
        }
    }
}

pub(crate) struct MeshPool {
    queue: wgpu::Queue,
    slabs: Vec<std::sync::Arc<Slab>>,
    next_id: u64,
    /// Uploads not yet written: (slab, 0 vertices / 1 indices, offset,
    /// bytes). Each queue write takes its own staging buffer (one buffer
    /// object each on ANV: thousands of meshes took seconds on the first
    /// frame), so `flush` writes adjacent ones as one.
    pending: Vec<(std::sync::Arc<Slab>, u8, u64, Vec<u8>)>,
}

impl MeshPool {
    fn new(queue: &wgpu::Queue) -> Self {
        MeshPool { queue: queue.clone(), slabs: Vec::new(), next_id: 1, pending: Vec::new() }
    }

    /// Drops trailing 48 MB slabs once all their ranges and pending uploads are freed.
    pub(crate) fn evict_empty_trailing(&mut self) {
        while self
            .slabs
            .last()
            .is_some_and(|s| std::sync::Arc::strong_count(s) == 1 && s.is_empty())
        {
            self.slabs.pop();
        }
    }

    /// Writes the pending uploads, adjacent ones merged into one write.
    /// Before anything draws or writes pooled meshes.
    pub(crate) fn flush(&mut self) {
        if !self.pending.is_empty() {
            let mut pending = std::mem::take(&mut self.pending);
            pending.sort_by_key(|p| (p.0.id, p.1, p.2));
            let mut i = 0;
            while i < pending.len() {
                let (slab, which, start) = (pending[i].0.clone(), pending[i].1, pending[i].2);
                let mut bytes = std::mem::take(&mut pending[i].3);
                let mut end = start + bytes.len() as u64;
                i += 1;
                while i < pending.len() && pending[i].0.id == slab.id && pending[i].1 == which && pending[i].2 == end {
                    end += pending[i].3.len() as u64;
                    bytes.extend_from_slice(&pending[i].3);
                    i += 1;
                }
                let buf = if which == 0 { &slab.vbuf } else { &slab.ibuf };
                self.queue.write_buffer(buf, start, &bytes);
            }
        }
        self.evict_empty_trailing();
    }

    /// Room for `vlen` vertex bytes and `ilen` index bytes in one slab (a
    /// new slab when none has it); None when they exceed a slab.
    fn place(&mut self, device: &wgpu::Device, vlen: u64, ilen: u64) -> Option<SlabRange> {
        if vlen == 0 || vlen > SLAB_VERTEX_BYTES || ilen > SLAB_INDEX_BYTES {
            return None;
        }
        for slab in &self.slabs {
            if let Some(v) = slab.take(0, vlen) {
                if ilen == 0 {
                    return Some(SlabRange { slab: slab.clone(), v: (v, vlen), i: None });
                }
                if let Some(i) = slab.take(1, ilen) {
                    return Some(SlabRange { slab: slab.clone(), v: (v, vlen), i: Some((i, ilen)) });
                }
                slab.give(0, v, vlen);
            }
        }
        let id = self.next_id;
        self.next_id += 1;
        // (mapped at creation: wgpu then counts the whole buffer as zeroed,
        // instead of tracking which ranges were written and clearing the
        // rest when a draw first reads the slab)
        let buf = |label: &str, size: u64, usage: wgpu::BufferUsages| {
            device.create_buffer(&wgpu::BufferDescriptor { label: Some(label), size, usage: usage | wgpu::BufferUsages::COPY_DST, mapped_at_creation: false })
        };
        let slab = std::sync::Arc::new(Slab {
            vbuf: buf("mesh slab vertices", SLAB_VERTEX_BYTES, wgpu::BufferUsages::VERTEX),
            ibuf: buf("mesh slab indices", SLAB_INDEX_BYTES, wgpu::BufferUsages::INDEX),
            id,
            free: std::sync::Mutex::new([vec![(0, SLAB_VERTEX_BYTES)], vec![(0, SLAB_INDEX_BYTES)]]),
        });
        self.slabs.push(slab.clone());
        let v = slab.take(0, vlen)?;
        let i = if ilen > 0 { Some((slab.take(1, ilen)?, ilen)) } else { None };
        Some(SlabRange { slab, v: (v, vlen), i })
    }
}

/// A binding key for a mesh with its own buffers (pooled meshes use their
/// slab's id): what `draw_bound` compares to skip re-binding.
fn fresh_bind_key() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1 << 40);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

/// What a pass has bound in vertex slot 0 and the index buffer
/// (`Mesh::draw_bound`); `UNBOUND` after anything else binds them.
pub(crate) type Bound = std::cell::Cell<[u64; 2]>;
pub(crate) const UNBOUND: [u64; 2] = [u64::MAX; 2];

#[derive(Clone)]
pub(crate) struct Mesh {
    vbuf: wgpu::Buffer,
    /// The first vertex (pooled: its place in the slab) and first index.
    base_vertex: u32,
    first_index: u32,
    /// Binding identity of (vbuf, ibuf): the slab's id when pooled.
    bind_key: u64,
    /// The slab range, kept while any copy of the mesh lives.
    _pool_range: Option<std::sync::Arc<SlabRange>>,
    /// Corners drawn: the index count when indexed, else the vertex count.
    count: u32,
    /// Relative corner offsets for the asset's resident LOD ranges.
    lod_offsets: Option<std::sync::Arc<[u32]>>,
    /// The resident prefix available to Automatic, from the mesh header.
    high_quality_lods: u8,
    fidelity: MeshFidelity,
    /// Indexed meshes (`indexed`): identical corners share one vertex, so
    /// the vertex shader runs once per distinct corner instead of three
    /// times a triangle. Same triangles, same vertex values.
    ibuf: Option<wgpu::Buffer>,
    /// Corner -> vertex, for in-place rewrites of an indexed mesh.
    remap: Option<std::sync::Arc<[u32]>>,
    /// The vertices' box in the unit box (loaded meshes): terrain water is
    /// split into pieces sharing one box, each culled by its own.
    bounds: Option<(Vec3, Vec3)>,
    /// Back faces culled (Some(true)), as Studio draws a MeshPart with
    /// DoubleSided off (an inverted-hull outline shell then shows only as its
    /// rim); Some(false) two-sided by choice (DoubleSided); None two-sided
    /// because the winding isn't known (CSG).
    cull: Option<bool>,
    /// Made for the skinning pass (STORAGE usage).
    storage: bool,
    /// Conservative local-space inscribed solid box for software occlusion culling.
    occluder: Option<(Vec3, Vec3)>,
}

// Studio 0.748 loads this distance table from the served
// settings and compares it with the squared distance to the box.
// The versioned render pipeline has a separate rollout gate.
const MESH_LOD_DISTANCES: [f32; 4] = [250.0, 500.0, 2000.0, 3000.0];

#[derive(Clone, Copy)]
struct MeshLodView {
    camera: Vec3,
    thresholds: [f32; 4],
}

impl MeshLodView {
    fn new(camera: Vec3, tan_half_fov: f32) -> Self {
        let scale = 35.0_f32.to_radians().tan() / tan_half_fov;
        Self {
            camera,
            thresholds: MESH_LOD_DISTANCES.map(|distance| (distance * scale).powi(2)),
        }
    }

    fn distance_squared(self, raw: &InstanceRaw) -> f32 {
        let centre = Vec3::new(raw.r0[3], raw.r1[3], raw.r2[3]);
        let half = Vec3::from_slice(&raw.size) * 0.5;
        let extent = Vec3::from_slice(&raw.r0).abs() * half.x
            + Vec3::from_slice(&raw.r1).abs() * half.y
            + Vec3::from_slice(&raw.r2).abs() * half.z;
        ((self.camera - centre).abs() - extent).max(Vec3::ZERO).length_squared()
    }

    fn level(self, distance_squared: f32, coarsest: usize) -> usize {
        self.thresholds[..coarsest].partition_point(|&threshold| threshold <= distance_squared)
    }
}

#[cfg(test)]
mod mesh_lod_tests {
    use super::*;

    #[test]
    fn studio_legacy_boundaries() {
        let view = MeshLodView::new(Vec3::ZERO, 35.0_f32.to_radians().tan());
        for (level, threshold) in MESH_LOD_DISTANCES.into_iter().enumerate() {
            assert_eq!(view.level((threshold - 0.01).powi(2), 4), level);
            assert_eq!(view.level(threshold.powi(2), 4), level + 1);
        }
        assert_eq!(view.level(750.0_f32.powi(2), 1), 1);
        let narrow = MeshLodView::new(Vec3::ZERO, 17.5_f32.to_radians().tan());
        assert_eq!(narrow.level(500.0_f32.powi(2), 4), 0);
        assert_eq!(narrow.level(560.0_f32.powi(2), 4), 1);
    }

    #[test]
    fn distance_uses_world_aabb_of_rotated_part() {
        let view = MeshLodView::new(Vec3::new(11.0, 7.0, 0.0), 35.0_f32.to_radians().tan());
        let raw = InstanceRaw {
            size: [2.0, 8.0, 4.0, 0.0],
            r0: [0.0, 1.0, 0.0, 2.0],
            r1: [-1.0, 0.0, 0.0, 3.0],
            r2: [0.0, 0.0, 1.0, 0.0],
            ..HIDDEN
        };
        // Half extents in world space: (4, 1, 2).
        assert_eq!(view.distance_squared(&raw), 34.0);
    }
}

impl Mesh {
    fn scene_lod(&self, view: MeshLodView, instances: &[InstanceRaw]) -> usize {
        self.scene_lod_in_box(view, instances, None)
    }

    fn scene_lod_in_box(
        &self,
        view: MeshLodView,
        instances: &[InstanceRaw],
        bounds: Option<(Vec3, Vec3)>,
    ) -> usize {
        let Some(offsets) = &self.lod_offsets else { return 0 };
        let limit = match self.fidelity {
            MeshFidelity::Precise => return 0,
            MeshFidelity::Automatic => usize::from(self.high_quality_lods),
            MeshFidelity::Performance => offsets.len() - 1,
        };
        let mut coarsest = (limit - 1).min(offsets.len() - 2).min(MESH_LOD_DISTANCES.len());
        if coarsest == 0 || instances.is_empty() {
            return coarsest;
        }
        let mut min_lod = 0;
        if let Some((lo, hi)) = bounds {
            let d_min_sq = (view.camera.clamp(lo, hi) - view.camera).length_squared();
            min_lod = view.level(d_min_sq, coarsest);
            if min_lod == coarsest {
                return coarsest;
            }
            let far = (view.camera - lo).abs().max((view.camera - hi).abs());
            let max_lod = view.level(far.length_squared(), coarsest);
            if max_lod == min_lod {
                return min_lod;
            }
            coarsest = max_lod;
        }
        for instance in instances {
            if coarsest <= min_lod {
                break;
            }
            if instance.color[3] > 0.0 {
                coarsest = view.level(view.distance_squared(instance), coarsest);
            }
        }
        coarsest
    }

    fn lod_corners(&self, lod: usize) -> std::ops::Range<u32> {
        if lod == 0 {
            return 0..self.count;
        }
        let offsets = self.lod_offsets.as_ref().expect("selected LOD has offsets");
        offsets[lod]..offsets[lod + 1]
    }

    /// Binds the mesh (slot 0, and its indices) and draws `instances`.
    pub(crate) fn draw(&self, pass: &mut wgpu::RenderPass, instances: std::ops::Range<u32>) {
        // (an empty mesh draws nothing; wgpu refuses a slice of its empty
        // buffer)
        if self.count == 0 || self.vbuf.size() == 0 {
            return;
        }
        pass.set_vertex_buffer(0, self.vbuf.slice(..));
        match &self.ibuf {
            Some(ib) => {
                pass.set_index_buffer(ib.slice(..), wgpu::IndexFormat::Uint32);
                pass.draw_indexed(self.first_index..self.first_index + self.count, self.base_vertex as i32, instances);
            }
            None => pass.draw(self.base_vertex..self.base_vertex + self.count, instances),
        }
    }

    /// [`Mesh::draw`], skipping the vertex and index buffer binds when the
    /// pass already has this mesh (`slot`) bound: `bound` holds the slot last
    /// bound in the pass (usize::MAX = unknown; reset it after binding any
    /// other vertex buffer 0 or index buffer). The draws are the same.
    pub(crate) fn draw_bound(&self, pass: &mut wgpu::RenderPass, instances: std::ops::Range<u32>, bound: &Bound) {
        self.draw_bound_range(pass, instances, 0..self.count, bound);
    }

    fn draw_bound_range(
        &self,
        pass: &mut wgpu::RenderPass,
        instances: std::ops::Range<u32>,
        corners: std::ops::Range<u32>,
        bound: &Bound,
    ) {
        if corners.is_empty() || self.vbuf.size() == 0 {
            return;
        }
        let mut b = bound.get();
        if b[0] != self.bind_key {
            pass.set_vertex_buffer(0, self.vbuf.slice(..));
            b[0] = self.bind_key;
        }
        match &self.ibuf {
            Some(ib) => {
                if b[1] != self.bind_key {
                    pass.set_index_buffer(ib.slice(..), wgpu::IndexFormat::Uint32);
                    b[1] = self.bind_key;
                }
                bound.set(b);
                pass.draw_indexed(self.first_index + corners.start..self.first_index + corners.end, self.base_vertex as i32, instances);
            }
            None => {
                bound.set(b);
                pass.draw(self.base_vertex + corners.start..self.base_vertex + corners.end, instances);
            }
        }
    }

    /// The box (unit space) its vertices stay inside, for screen bounds:
    /// None when it isn't known to hold them (skinned meshes move theirs).
    pub(crate) fn screen_bounds(&self) -> Option<(Vec3, Vec3)> {
        if self.storage {
            return None;
        }
        self.bounds
    }

    /// Shares identical corners, stopping as soon as the vertex budget is exceeded.
    fn indexed(verts: &[Vertex], max_unique: usize) -> Option<(Vec<Vertex>, Vec<u32>)> {
        use std::collections::hash_map::Entry;

        let mut seen = std::collections::HashMap::<&[u8], u32>::with_capacity(verts.len().min(max_unique));
        let mut unique: Vec<Vertex> = Vec::new();
        let mut index = Vec::with_capacity(verts.len());
        for v in verts {
            let at = match seen.entry(bytemuck::bytes_of(v)) {
                Entry::Occupied(entry) => *entry.get(),
                Entry::Vacant(entry) => {
                    if unique.len() == max_unique {
                        return None;
                    }
                    let at = unique.len() as u32;
                    entry.insert(at);
                    unique.push(*v);
                    at
                }
            };
            index.push(at);
        }
        Some((unique, index))
    }

    /// Uploads a triangle list, using indices when they save work or make
    /// the mesh fit. A mesh that exceeds the device limit draws nothing.
    fn upload(device: &wgpu::Device, label: &str, verts: &[Vertex], usage: wgpu::BufferUsages, cull: Option<bool>) -> Mesh {
        Self::try_upload(device, label, verts, usage, cull).unwrap_or_else(|| {
            let max = device.limits().max_buffer_size;
            log::warn!(target: "rustudio::gpu", "{label}: {} corners cannot fit in the GPU's {max}-byte buffer limit; not drawn", verts.len());
            Self::upload(device, label, &[], usage, cull)
        })
    }

    fn try_upload(device: &wgpu::Device, label: &str, verts: &[Vertex], usage: wgpu::BufferUsages, cull: Option<bool>) -> Option<Mesh> {
        Self::try_upload_in(None, device, label, verts, usage, cull)
    }

    /// `upload` into the pool's slabs (own buffers when it doesn't fit one).
    fn upload_pooled(pool: &mut MeshPool, device: &wgpu::Device, label: &str, verts: &[Vertex], usage: wgpu::BufferUsages, cull: Option<bool>) -> Mesh {
        Self::try_upload_in(Some(pool), device, label, verts, usage, cull).unwrap_or_else(|| Self::upload(device, label, verts, usage, cull))
    }

    fn try_upload_in(pool: Option<&mut MeshPool>, device: &wgpu::Device, label: &str, verts: &[Vertex], usage: wgpu::BufferUsages, cull: Option<bool>) -> Option<Mesh> {
        let max = device.limits().max_buffer_size;
        let indexed = if std::mem::size_of_val(verts) as u64 > max {
            let index_bytes = verts.len() as u64 * std::mem::size_of::<u32>() as u64;
            if index_bytes > max {
                return None;
            }
            Some(Self::indexed(verts, (max / std::mem::size_of::<Vertex>() as u64) as usize)?)
        } else if verts.len() >= 48 {
            // Use indices for a mesh that already fits when they save at least 25% of its vertices.
            Self::indexed(verts, verts.len() - verts.len().div_ceil(4))
        } else {
            None
        };
        let bounds = verts.iter().fold(None, |b: Option<(Vec3, Vec3)>, v| {
            let p = Vec3::from(v.pos);
            Some(b.map_or((p, p), |(lo, hi)| (lo.min(p), hi.max(p))))
        });
        let vsize = std::mem::size_of::<Vertex>() as u64;
        // (into a slab: storage meshes, the skinning pass's, keep their own)
        if let Some(pool) = pool.filter(|_| !usage.contains(wgpu::BufferUsages::STORAGE)) {
            let (vdata, index): (&[Vertex], Option<&[u32]>) = match &indexed {
                Some((unique, index)) => (unique, Some(index)),
                None => (verts, None),
            };
            let vlen = vdata.len() as u64 * vsize;
            let ilen = index.map_or(0, |i| i.len() as u64 * 4);
            if let Some(range) = pool.place(device, vlen, ilen) {
                let slab = range.slab.clone();
                pool.pending.push((slab.clone(), 0, range.v.0, bytemuck::cast_slice(vdata).to_vec()));
                if let (Some(i), Some((at, _))) = (index, range.i) {
                    pool.pending.push((slab.clone(), 1, at, bytemuck::cast_slice(i).to_vec()));
                }
                let count = index.map_or(vdata.len(), |i| i.len()) as u32;
                return Some(Mesh {
                    vbuf: slab.vbuf.clone(),
                    base_vertex: (range.v.0 / vsize) as u32,
                    first_index: range.i.map_or(0, |i| (i.0 / 4) as u32),
                    bind_key: slab.id,
                    count,
                    lod_offsets: None,
                    high_quality_lods: 1,
                    fidelity: MeshFidelity::Precise,
                    ibuf: index.map(|_| slab.ibuf.clone()),
                    remap: indexed.map(|(_, index)| std::sync::Arc::from(index)),
                    bounds,
                    cull,
                    storage: false,
                    occluder: None,
                    _pool_range: Some(std::sync::Arc::new(range)),
                });
            }
        }
        let (vdata, ibuf, remap, count) = match indexed {
            Some((unique, index)) => {
                let ibuf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some(label),
                    contents: bytemuck::cast_slice(&index),
                    usage: wgpu::BufferUsages::INDEX,
                });
                let count = index.len() as u32;
                (std::borrow::Cow::Owned(unique), Some(ibuf), Some(std::sync::Arc::from(index)), count)
            }
            None => (std::borrow::Cow::Borrowed(verts), None, None, verts.len() as u32),
        };
        let vbuf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some(label),
            contents: bytemuck::cast_slice(&vdata),
            usage,
        });
        Some(Mesh { vbuf, base_vertex: 0, first_index: 0, bind_key: fresh_bind_key(), _pool_range: None, count, lod_offsets: None, high_quality_lods: 1, fidelity: MeshFidelity::Precise, ibuf, remap, bounds, cull, storage: false, occluder: None })
    }

    /// `corners` (one vertex per corner, as uploaded) as this mesh's
    /// vertex buffer contents: as is for a list, through the corner map
    /// when indexed. None when corners that share a vertex now differ.
    fn contents<'a>(&self, corners: &'a [Vertex]) -> Option<std::borrow::Cow<'a, [Vertex]>> {
        let Some(remap) = &self.remap else {
            return Some(std::borrow::Cow::Borrowed(corners));
        };
        if remap.len() != corners.len() {
            return None;
        }
        let n = remap.iter().copied().max().map_or(0, |m| m as usize + 1);
        let mut out: Vec<Option<Vertex>> = vec![None; n];
        for (c, &at) in corners.iter().zip(remap.iter()) {
            match &out[at as usize] {
                Some(v) if bytemuck::bytes_of(v) != bytemuck::bytes_of(c) => return None,
                Some(_) => {}
                None => out[at as usize] = Some(*c),
            }
        }
        Some(std::borrow::Cow::Owned(out.into_iter().map(|v| v.unwrap_or_else(|| corners[0])).collect()))
    }

    /// Corners the mesh was built from (its triangle list length).
    fn corners(&self) -> u32 {
        self.remap.as_ref().map_or(self.count, |r| r.len() as u32)
    }
}

/// The pipelines that draw decals and see-through parts (linear, or into
/// the see-through encoding).
struct SeePipes {
    transparent: wgpu::RenderPipeline,
    transparent_culled: wgpu::RenderPipeline,
    glass: wgpu::RenderPipeline,
    glass_culled: wgpu::RenderPipeline,
    overlay: wgpu::RenderPipeline,
}

/// Studio blends see-through surfaces in its scene buffer's encoding,
/// e = sqrt(clamp(L x 0.25 x exposure)) (shader.wgsl see_enc), not in linear
/// light. Frames with decals or see-through parts copy the MSAA scene into
/// that encoding (per sample), draw them there, and decode the pixels they
/// covered back (the rest keep their linear value, highlights above the
/// encoding's ceiling too). The copy and the decode run only over the
/// screen tiles those layers can cover (SeeBounds), not the whole view.
/// RUSTUDIO_LINEAR_BLEND=1 blends in linear light as before (for comparisons).
struct SeeThrough {
    layout: wgpu::BindGroupLayout,
    encode: wgpu::RenderPipeline,
    decode: wgpu::RenderPipeline,
    linear: bool,
}

impl SeeThrough {
    fn make_layouts(
        device: &wgpu::Device,
        globals: &wgpu::BindGroupLayout,
        ms: wgpu::MultisampleState,
    ) -> (wgpu::BindGroupLayout, wgpu::PipelineLayout) {
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("see-through scene"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: ms.count > 1,
                },
                count: None,
            }],
        });
        let pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("see-through"),
            bind_group_layouts: &[Some(globals), Some(&layout)],
            immediate_size: 0,
        });
        (layout, pl)
    }

    fn make_pipe(
        device: &wgpu::Device,
        shader: &wgpu::ShaderModule,
        pl: &wgpu::PipelineLayout,
        ms: wgpu::MultisampleState,
        label: &str,
        fs: &str,
        depth: bool,
        fmt: wgpu::TextureFormat,
    ) -> wgpu::RenderPipeline {
        device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some(label),
            layout: Some(pl),
            vertex: wgpu::VertexState { module: shader, entry_point: Some("vs_post"), compilation_options: Default::default(), buffers: &[] },
            primitive: Default::default(),
            depth_stencil: depth.then(|| wgpu::DepthStencilState {
                format: DEPTH_FORMAT,
                depth_write_enabled: Some(false),
                depth_compare: Some(wgpu::CompareFunction::Always),
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: ms,
            fragment: Some(wgpu::FragmentState {
                module: shader,
                entry_point: Some(fs),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState { format: fmt, blend: None, write_mask: wgpu::ColorWrites::ALL })],
            }),
            multiview_mask: None,
            cache: crate::pipeline_cache::current(),
        })
    }

    fn from_parts(layout: wgpu::BindGroupLayout, encode: wgpu::RenderPipeline, decode: wgpu::RenderPipeline) -> Self {
        SeeThrough {
            encode,
            decode,
            layout,
            linear: cfg!(target_os = "android") || std::env::var_os("RUSTUDIO_LINEAR_BLEND").is_some(),
        }
    }

    fn bind(&self, device: &wgpu::Device, view: &wgpu::TextureView) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("see-through scene"),
            layout: &self.layout,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(view) }],
        })
    }
}

struct Target {
    samples: u32,
    size: [u32; 2],
    msaa: wgpu::TextureView,
    /// The MSAA scene in the see-through encoding (SeeThrough), and the bind
    /// groups reading the scene (encode) and it (decode).
    see: wgpu::TextureView,
    see_encode_bg: wgpu::BindGroup,
    see_decode_bg: wgpu::BindGroup,
    depth: wgpu::TextureView,
    /// The resolved scene in linear light.
    hdr: wgpu::Texture,
    hdr_view: wgpu::TextureView,
    /// The opaque scene's colour, copied for the water pass to look through.
    scene_copy: wgpu::Texture,
    water_bg: wgpu::BindGroup,
    water_depth: wgpu::TextureView,
    glass_bg: wgpu::BindGroup,
    glass_depth: wgpu::TextureView,
    /// SSAO at half resolution: the AO depth, then (occlusion, depth) ping-
    /// ponged through the blurs; a bind group per pass (depth + its input).
    ssao_depth_view: wgpu::TextureView,
    ssao_views: [wgpu::TextureView; 2],
    ssao_bgs: [wgpu::BindGroup; 4],
    /// The tone-mapped image egui shows.
    display: wgpu::Texture,
    display_view: wgpu::TextureView,
}

struct VfAlphaPipelines {
    opaque: wgpu::RenderPipeline,
    opaque_two_sided: wgpu::RenderPipeline,
    transparent: wgpu::RenderPipeline,
    transparent_culled: wgpu::RenderPipeline,
}

struct ViewportPipelines {
    water: crate::water::WaterPass,
    glass_resolve: wgpu::RenderPipeline,
    sky: wgpu::RenderPipeline,
    opaque: wgpu::RenderPipeline,
    opaque_two_sided: wgpu::RenderPipeline,
    cutout: wgpu::RenderPipeline,
    cutout_two_sided: wgpu::RenderPipeline,
    opaque_low: Option<[[wgpu::RenderPipeline; 2]; 2]>,
    transparent_low: Option<[[wgpu::RenderPipeline; 2]; 2]>,
    /// fs_part specialised (shader.wgsl SPEC_*) for runs of untextured,
    /// non-glass/water/ForceField parts in a frame without a debug view:
    /// [cull back, two-sided].
    opaque_plain: Option<[wgpu::RenderPipeline; 2]>,
    /// opaque_plain further specialised to a frame's globals (shader.wgsl
    /// SPEC_GLOBALS, render.rs spec_mask), made on a worker the first time a
    /// mask is seen (None while it compiles: opaque_plain draws meanwhile).
    plain_spec: std::sync::Arc<std::sync::Mutex<HashMap<u32, Option<[wgpu::RenderPipeline; 2]>>>>,
    plain_src: (std::sync::Arc<String>, wgpu::PipelineLayout, wgpu::MultisampleState, wgpu::TextureFormat),
    transparent_culled: wgpu::RenderPipeline,
    glass: wgpu::RenderPipeline,
    glass_culled: wgpu::RenderPipeline,
    transparent: wgpu::RenderPipeline,
    decal_depth: wgpu::RenderPipeline,
    decal_depth_culled: wgpu::RenderPipeline,
    lines: wgpu::RenderPipeline,
    ssao_layout: wgpu::BindGroupLayout,
    ssao_down: wgpu::RenderPipeline,
    ssao_main: wgpu::RenderPipeline,
    ssao_blur_x: wgpu::RenderPipeline,
    ssao_blur_y: wgpu::RenderPipeline,
    ssao_apply: wgpu::RenderPipeline,
    terrain: wgpu::RenderPipeline,
    terrain_low: Option<wgpu::RenderPipeline>,
    grass: wgpu::RenderPipeline,
    grass_low: Option<wgpu::RenderPipeline>,
    overlay: wgpu::RenderPipeline,
    see_pipes: SeePipes,
    see: SeeThrough,
    vf_alpha: Option<VfAlphaPipelines>,
}

// Some OpenGL drivers lack the color-buffer-float extension that wgpu
// requires for 32-bit float render targets. These passes only read the
// channels they write, so the half-float equivalents need no shader changes.
fn post_float_formats(caps: &crate::gpu_caps::GpuCaps) -> (wgpu::TextureFormat, wgpu::TextureFormat) {
    use wgpu::TextureFormat::*;
    if !caps.r16_float_rt {
        (Rgba8Unorm, Rgba8Unorm)
    } else if caps.backend == wgpu::Backend::Gl {
        (R16Float, Rg16Float)
    } else if cfg!(target_os = "android") {
        // Keep full 32-bit float depth precision (prevents depth banding / Z-fighting)
        // while using 16-bit float for AO color/visibility buffers on mobile GPUs.
        (R32Float, Rg16Float)
    } else {
        (R32Float, Rg32Float)
    }
}

#[derive(Clone, Copy, Debug)]
enum PipelineStep {
    ShaderAndLayouts,
    Sky,
    Opaque,
    OpaqueTwoSided,
    Cutout,
    CutoutTwoSided,
    OpaquePlainBack,
    OpaquePlainTwoSided,
    OpaqueLow(usize, usize),
    TransparentLow(usize, usize),
    DecalDepth,
    DecalDepthCulled,
    Transparent,
    TransparentCulled,
    Glass,
    GlassCulled,
    SeeTransparent,
    SeeTransparentCulled,
    SeeGlass,
    SeeGlassCulled,
    SeeOverlay,
    VfOpaque,
    VfOpaqueTwoSided,
    VfTransparent,
    VfTransparentCulled,
    SeeEncode,
    SeeDecode,
    Water,
    Overlay,
    Terrain,
    TerrainLow,
    Grass,
    GrassLow,
    GlassResolve,
    SsaoDown,
    SsaoMain,
    SsaoBlurX,
    SsaoBlurY,
    SsaoApply,
    Lines,
}

fn part_vertex_layout() -> wgpu::VertexBufferLayout<'static> {
    const ATTRS: &[wgpu::VertexAttribute] =
        &wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3, 8 => Float32x2, 12 => Float32x4, 11 => Float32x4];
    wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<Vertex>() as u64,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: ATTRS,
    }
}

fn part_instance_layout() -> wgpu::VertexBufferLayout<'static> {
    const ATTRS: &[wgpu::VertexAttribute] = &wgpu::vertex_attr_array![
        2 => Float32x4, 3 => Float32x4, 4 => Float32x4, 5 => Float32x4,
        6 => Float32x4, 7 => Float32x4, 9 => Float32x4, 10 => Float32x4, 13 => Float32x4
    ];
    wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<InstanceRaw>() as u64,
        step_mode: wgpu::VertexStepMode::Instance,
        attributes: ATTRS,
    }
}

fn line_vertex_layout() -> wgpu::VertexBufferLayout<'static> {
    const ATTRS: &[wgpu::VertexAttribute] = &wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x4];
    wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<LineVertex>() as u64,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: ATTRS,
    }
}

fn terrain_vertex_layout() -> wgpu::VertexBufferLayout<'static> {
    const ATTRS: &[wgpu::VertexAttribute] =
        &wgpu::vertex_attr_array![0 => Float32x3, 1 => Snorm8x4, 2 => Uint8x4, 3 => Uint8x4, 4 => Uint8x4, 5 => Float32x4];
    wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<rustudio_core::terrain::TerrainVertex>() as u64,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: ATTRS,
    }
}

/// Incremental state machine that builds `ViewportPipelines` across frames on
/// `wgpu::Backend::Gl` (e.g. PowerVR GE8320) so the Android UI thread never
/// stalls on ~37 synchronous `create_render_pipeline` calls (ANR).
struct GlPipelineBuilder {
    samples: u32,
    reduced: bool,
    caps: crate::gpu_caps::GpuCaps,
    bgl: wgpu::BindGroupLayout,
    tex_layout: wgpu::BindGroupLayout,
    glass_layout: wgpu::BindGroupLayout,
    terrain_bgl: wgpu::BindGroupLayout,
    queue: wgpu::Queue,
    started_at: Instant,
    steps: Vec<PipelineStep>,
    step_idx: usize,
    precompiled_shader: Option<(std::sync::Arc<String>, std::sync::Arc<wgpu::ShaderModule>)>,
    spec_base: Option<std::sync::Arc<String>>,
    shader: Option<std::sync::Arc<wgpu::ShaderModule>>,
    layout: Option<wgpu::PipelineLayout>,
    part_layout: Option<wgpu::PipelineLayout>,
    terrain_layout: Option<wgpu::PipelineLayout>,
    ssao_layout: Option<wgpu::BindGroupLayout>,
    ssao_pl: Option<wgpu::PipelineLayout>,
    see_layout: Option<wgpu::BindGroupLayout>,
    see_pl: Option<wgpu::PipelineLayout>,
    // Incremental pipeline outputs
    sky: Option<wgpu::RenderPipeline>,
    opaque: Option<wgpu::RenderPipeline>,
    opaque_two_sided: Option<wgpu::RenderPipeline>,
    cutout: Option<wgpu::RenderPipeline>,
    cutout_two_sided: Option<wgpu::RenderPipeline>,
    opaque_plain: [Option<wgpu::RenderPipeline>; 2],
    opaque_low: [[Option<wgpu::RenderPipeline>; 2]; 2],
    transparent_low: [[Option<wgpu::RenderPipeline>; 2]; 2],
    decal_depth: Option<wgpu::RenderPipeline>,
    decal_depth_culled: Option<wgpu::RenderPipeline>,
    transparent: Option<wgpu::RenderPipeline>,
    transparent_culled: Option<wgpu::RenderPipeline>,
    glass: Option<wgpu::RenderPipeline>,
    glass_culled: Option<wgpu::RenderPipeline>,
    see_transparent: Option<wgpu::RenderPipeline>,
    see_transparent_culled: Option<wgpu::RenderPipeline>,
    see_glass: Option<wgpu::RenderPipeline>,
    see_glass_culled: Option<wgpu::RenderPipeline>,
    see_overlay: Option<wgpu::RenderPipeline>,
    vf_opaque: Option<wgpu::RenderPipeline>,
    vf_opaque_two_sided: Option<wgpu::RenderPipeline>,
    vf_transparent: Option<wgpu::RenderPipeline>,
    vf_transparent_culled: Option<wgpu::RenderPipeline>,
    see_encode: Option<wgpu::RenderPipeline>,
    see_decode: Option<wgpu::RenderPipeline>,
    water: Option<crate::water::WaterPass>,
    overlay: Option<wgpu::RenderPipeline>,
    terrain: Option<wgpu::RenderPipeline>,
    terrain_low: Option<wgpu::RenderPipeline>,
    grass: Option<wgpu::RenderPipeline>,
    grass_low: Option<wgpu::RenderPipeline>,
    glass_resolve: Option<wgpu::RenderPipeline>,
    ssao_down: Option<wgpu::RenderPipeline>,
    ssao_main: Option<wgpu::RenderPipeline>,
    ssao_blur_x: Option<wgpu::RenderPipeline>,
    ssao_blur_y: Option<wgpu::RenderPipeline>,
    ssao_apply: Option<wgpu::RenderPipeline>,
    lines: Option<wgpu::RenderPipeline>,
}

impl GlPipelineBuilder {
    #[allow(clippy::too_many_arguments)]
    fn new(
        bgl: wgpu::BindGroupLayout,
        tex_layout: wgpu::BindGroupLayout,
        glass_layout: wgpu::BindGroupLayout,
        terrain_bgl: wgpu::BindGroupLayout,
        queue: wgpu::Queue,
        samples: u32,
        reduced: bool,
        caps: crate::gpu_caps::GpuCaps,
        precompiled_shader: Option<(std::sync::Arc<String>, std::sync::Arc<wgpu::ShaderModule>)>,
    ) -> Self {
        use PipelineStep as S;
        let hdr_format = scene_hdr_format(&caps);
        let see_format = scene_hdr_alpha_format(&caps);
        let mut steps = Vec::with_capacity(42);
        steps.extend_from_slice(&[
            S::ShaderAndLayouts,
            S::Sky,
            S::Opaque,
            S::OpaqueTwoSided,
            S::Cutout,
            S::CutoutTwoSided,
        ]);
        if spec_pipelines_on() {
            steps.push(S::OpaquePlainBack);
            steps.push(S::OpaquePlainTwoSided);
        }
        if samples == 1 {
            steps.extend_from_slice(&[
                S::OpaqueLow(0, 0),
                S::OpaqueLow(0, 1),
                S::OpaqueLow(1, 0),
                S::OpaqueLow(1, 1),
                S::TransparentLow(0, 0),
                S::TransparentLow(0, 1),
                S::TransparentLow(1, 0),
                S::TransparentLow(1, 1),
            ]);
        }
        steps.extend_from_slice(&[
            S::DecalDepth,
            S::DecalDepthCulled,
            S::Transparent,
            S::TransparentCulled,
            S::Glass,
            S::GlassCulled,
            S::SeeTransparent,
            S::SeeTransparentCulled,
            S::SeeGlass,
            S::SeeGlassCulled,
            S::SeeOverlay,
        ]);
        if see_format != hdr_format {
            steps.extend_from_slice(&[
                S::VfOpaque,
                S::VfOpaqueTwoSided,
                S::VfTransparent,
                S::VfTransparentCulled,
            ]);
        }
        steps.extend_from_slice(&[
            S::SeeEncode,
            S::SeeDecode,
            S::Water,
            S::Overlay,
            S::Terrain,
            S::Grass,
        ]);
        if samples == 1 {
            steps.push(S::TerrainLow);
            steps.push(S::GrassLow);
        }
        steps.extend_from_slice(&[
            S::GlassResolve,
            S::SsaoDown,
            S::SsaoMain,
            S::SsaoBlurX,
            S::SsaoBlurY,
            S::SsaoApply,
            S::Lines,
        ]);

        Self {
            samples,
            reduced,
            caps,
            bgl,
            tex_layout,
            glass_layout,
            terrain_bgl,
            queue,
            started_at: Instant::now(),
            steps,
            step_idx: 0,
            precompiled_shader,
            spec_base: None,
            shader: None,
            layout: None,
            part_layout: None,
            terrain_layout: None,
            ssao_layout: None,
            ssao_pl: None,
            see_layout: None,
            see_pl: None,
            sky: None,
            opaque: None,
            opaque_two_sided: None,
            cutout: None,
            cutout_two_sided: None,
            opaque_plain: [None, None],
            opaque_low: [[None, None], [None, None]],
            transparent_low: [[None, None], [None, None]],
            decal_depth: None,
            decal_depth_culled: None,
            transparent: None,
            transparent_culled: None,
            glass: None,
            glass_culled: None,
            see_transparent: None,
            see_transparent_culled: None,
            see_glass: None,
            see_glass_culled: None,
            see_overlay: None,
            vf_opaque: None,
            vf_opaque_two_sided: None,
            vf_transparent: None,
            vf_transparent_culled: None,
            see_encode: None,
            see_decode: None,
            water: None,
            overlay: None,
            terrain: None,
            terrain_low: None,
            grass: None,
            grass_low: None,
            glass_resolve: None,
            ssao_down: None,
            ssao_main: None,
            ssao_blur_x: None,
            ssao_blur_y: None,
            ssao_apply: None,
            lines: None,
        }
    }

    fn ms(&self) -> wgpu::MultisampleState {
        wgpu::MultisampleState {
            count: self.samples,
            mask: !0,
            alpha_to_coverage_enabled: false,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn make_fmt(
        &self,
        device: &wgpu::Device,
        label: &str,
        vs: &str,
        fs: &str,
        buffers: &[Option<wgpu::VertexBufferLayout>],
        topology: wgpu::PrimitiveTopology,
        cull: Option<wgpu::Face>,
        depth_write: bool,
        depth_compare: wgpu::CompareFunction,
        blend: Option<wgpu::BlendState>,
        constants: &[(&str, f64)],
        fmt: wgpu::TextureFormat,
    ) -> wgpu::RenderPipeline {
        let shader = self.shader.as_deref().expect("shader built in step 0");
        let pl = if fs.starts_with("fs_part") || fs == "fs_decal_depth" {
            self.part_layout.as_ref().expect("part_layout built in step 0")
        } else {
            self.layout.as_ref().expect("layout built in step 0")
        };
        device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some(label),
            layout: Some(pl),
            vertex: wgpu::VertexState {
                module: shader,
                entry_point: Some(vs),
                compilation_options: wgpu::PipelineCompilationOptions { constants, ..Default::default() },
                buffers,
            },
            primitive: wgpu::PrimitiveState {
                topology,
                cull_mode: cull,
                ..Default::default()
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH_FORMAT,
                depth_write_enabled: Some(depth_write),
                depth_compare: Some(depth_compare),
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: self.ms(),
            fragment: Some(wgpu::FragmentState {
                module: shader,
                entry_point: Some(fs),
                compilation_options: wgpu::PipelineCompilationOptions { constants, ..Default::default() },
                targets: &[Some(wgpu::ColorTargetState {
                    format: fmt,
                    blend,
                    write_mask: if fs == "fs_decal_depth" { wgpu::ColorWrites::empty() } else { wgpu::ColorWrites::ALL },
                })],
            }),
            multiview_mask: None,
            cache: crate::pipeline_cache::current(),
        })
    }

    fn make_cutout(&self, device: &wgpu::Device, label: &str, cull: Option<wgpu::Face>) -> wgpu::RenderPipeline {
        let shader = self.shader.as_deref().expect("shader built in step 0");
        let part_layout = self.part_layout.as_ref().expect("part_layout built in step 0");
        let fs = if self.samples > 1 { "fs_part_cutout" } else { "fs_part_cutout_test" };
        let hdr_format = scene_hdr_format(&self.caps);
        device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some(label),
            layout: Some(part_layout),
            vertex: wgpu::VertexState {
                module: shader,
                entry_point: Some("vs_part"),
                compilation_options: Default::default(),
                buffers: &[Some(part_vertex_layout()), Some(part_instance_layout())],
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                cull_mode: cull,
                ..Default::default()
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH_FORMAT,
                depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::Greater),
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: wgpu::MultisampleState {
                count: self.samples,
                mask: !0,
                alpha_to_coverage_enabled: self.samples > 1,
            },
            fragment: Some(wgpu::FragmentState {
                module: shader,
                entry_point: Some(fs),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: hdr_format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: crate::pipeline_cache::current(),
        })
    }

    fn make_terrain_with(
        &self,
        device: &wgpu::Device,
        label: &str,
        vs: &str,
        fs: &str,
        constants: &[(&str, f64)],
    ) -> wgpu::RenderPipeline {
        let shader = self.shader.as_deref().expect("shader built in step 0");
        let terrain_layout = self.terrain_layout.as_ref().expect("terrain_layout built in step 0");
        let hdr_format = scene_hdr_format(&self.caps);
        device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some(label),
            layout: Some(terrain_layout),
            vertex: wgpu::VertexState {
                module: shader,
                entry_point: Some(vs),
                compilation_options: wgpu::PipelineCompilationOptions { constants, ..Default::default() },
                buffers: &[Some(terrain_vertex_layout())],
            },
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                cull_mode: Some(wgpu::Face::Back),
                ..Default::default()
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH_FORMAT,
                depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::Greater),
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: self.ms(),
            fragment: Some(wgpu::FragmentState {
                module: shader,
                entry_point: Some(fs),
                compilation_options: wgpu::PipelineCompilationOptions { constants, ..Default::default() },
                targets: &[Some(wgpu::ColorTargetState {
                    format: hdr_format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: crate::pipeline_cache::current(),
        })
    }

    fn make_terrain(&self, device: &wgpu::Device, constants: &[(&str, f64)]) -> wgpu::RenderPipeline {
        self.make_terrain_with(device, "terrain", "vs_terrain", "fs_terrain", constants)
    }

    fn make_grass(&self, device: &wgpu::Device, constants: &[(&str, f64)]) -> wgpu::RenderPipeline {
        self.make_terrain_with(device, "terrain grass", "vs_grass", "fs_grass", constants)
    }

    fn make_ssao(
        &self,
        device: &wgpu::Device,
        label: &str,
        fs: &str,
        format: wgpu::TextureFormat,
        blend: Option<wgpu::BlendState>,
    ) -> wgpu::RenderPipeline {
        let shader = self.shader.as_deref().expect("shader built in step 0");
        let ssao_pl = self.ssao_pl.as_ref().expect("ssao_pl built in step 0");
        device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some(label),
            layout: Some(ssao_pl),
            vertex: wgpu::VertexState {
                module: shader,
                entry_point: Some("vs_post"),
                compilation_options: Default::default(),
                buffers: &[],
            },
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: shader,
                entry_point: Some(fs),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: crate::pipeline_cache::current(),
        })
    }

    fn step_one(&mut self, device: &wgpu::Device) -> bool {
        if self.step_idx >= self.steps.len() {
            return true;
        }
        use PipelineStep as S;
        use wgpu::CompareFunction as C;
        use wgpu::PrimitiveTopology as T;
        let step = self.steps[self.step_idx];
        let hdr_format = scene_hdr_format(&self.caps);
        let see_format = scene_hdr_alpha_format(&self.caps);
        let (depth_format, ao_format) = post_float_formats(&self.caps);
        let pm = Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING);
        let parts = [Some(part_vertex_layout()), Some(part_instance_layout())];

        match step {
            S::ShaderAndLayouts => {
                let (spec_base, shader) = if let Some(pair) = self.precompiled_shader.take() {
                    pair
                } else {
                    let spec_base = build_viewport_shader_source(device, self.reduced, &self.caps, self.samples);
                    let shader = std::sync::Arc::new(device.create_shader_module(wgpu::ShaderModuleDescriptor {
                        label: Some("viewport color and depth"),
                        source: wgpu::ShaderSource::Wgsl(spec_base.as_str().into()),
                    }));
                    (spec_base, shader)
                };
                let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                    label: Some("viewport"),
                    bind_group_layouts: &[Some(&self.bgl), Some(&self.tex_layout)],
                    immediate_size: 0,
                });
                let part_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                    label: Some("parts with glass scene"),
                    bind_group_layouts: &[Some(&self.bgl), Some(&self.tex_layout), Some(&self.glass_layout)],
                    immediate_size: 0,
                });
                let terrain_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                    label: Some("terrain"),
                    bind_group_layouts: &[Some(&self.bgl), Some(&self.terrain_bgl)],
                    immediate_size: 0,
                });
                let ssao_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                    label: Some("ssao"),
                    entries: &[
                        wgpu::BindGroupLayoutEntry {
                            binding: 0,
                            visibility: wgpu::ShaderStages::FRAGMENT,
                            ty: wgpu::BindingType::Texture {
                                sample_type: crate::gpu_caps::depth_sample_type(device),
                                view_dimension: wgpu::TextureViewDimension::D2,
                                multisampled: self.samples > 1,
                            },
                            count: None,
                        },
                        wgpu::BindGroupLayoutEntry {
                            binding: 1,
                            visibility: wgpu::ShaderStages::FRAGMENT,
                            ty: wgpu::BindingType::Texture {
                                sample_type: wgpu::TextureSampleType::Float { filterable: false },
                                view_dimension: wgpu::TextureViewDimension::D2,
                                multisampled: false,
                            },
                            count: None,
                        },
                        wgpu::BindGroupLayoutEntry {
                            binding: 2,
                            visibility: wgpu::ShaderStages::FRAGMENT,
                            ty: wgpu::BindingType::Texture {
                                sample_type: wgpu::TextureSampleType::Float { filterable: false },
                                view_dimension: wgpu::TextureViewDimension::D2,
                                multisampled: false,
                            },
                            count: None,
                        },
                    ],
                });
                let ssao_pl = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                    label: Some("ssao"),
                    bind_group_layouts: &[Some(&self.bgl), Some(&ssao_layout)],
                    immediate_size: 0,
                });
                let (see_layout, see_pl) = SeeThrough::make_layouts(device, &self.bgl, self.ms());
                self.spec_base = Some(spec_base);
                self.shader = Some(shader);
                self.layout = Some(layout);
                self.part_layout = Some(part_layout);
                self.terrain_layout = Some(terrain_layout);
                self.ssao_layout = Some(ssao_layout);
                self.ssao_pl = Some(ssao_pl);
                self.see_layout = Some(see_layout);
                self.see_pl = Some(see_pl);
            }
            S::Sky => {
                let sky_cmp = if device.adapter_info().backend == wgpu::Backend::Gl {
                    C::Always
                } else {
                    C::GreaterEqual
                };
                self.sky = Some(self.make_fmt(
                    device, "sky", "vs_sky", "fs_sky", &[], T::TriangleList, None, false, sky_cmp, None, &[], hdr_format,
                ));
            }
            S::Opaque => {
                self.opaque = Some(self.make_fmt(
                    device, "parts", "vs_part", "fs_part", &parts, T::TriangleList, Some(wgpu::Face::Back), true, C::Greater, None, &[], hdr_format,
                ));
            }
            S::OpaqueTwoSided => {
                self.opaque_two_sided = Some(self.make_fmt(
                    device, "parts-two-sided", "vs_part", "fs_part", &parts, T::TriangleList, None, true, C::Greater, None, &[], hdr_format,
                ));
            }
            S::Cutout => {
                self.cutout = Some(self.make_cutout(device, "parts-cutout", Some(wgpu::Face::Back)));
            }
            S::CutoutTwoSided => {
                self.cutout_two_sided = Some(self.make_cutout(device, "parts-cutout-two-sided", None));
            }
            S::OpaquePlainBack | S::OpaquePlainTwoSided => {
                let keep = std::env::var("RUSTUDIO_SPEC_KEEP").unwrap_or_default();
                let spec_base = self.spec_base.as_ref().expect("spec_base built in step 0");
                let part_layout = self.part_layout.as_ref().expect("part_layout built in step 0");
                let src = (
                    std::sync::Arc::new(spec_source(spec_base, keep.contains('t'), keep.contains('k'), None)),
                    part_layout.clone(),
                    self.ms(),
                    hdr_format,
                );
                if matches!(step, S::OpaquePlainBack) {
                    self.opaque_plain[0] = Some(opaque_part_pipeline(device, &src, Some(wgpu::Face::Back)));
                } else {
                    self.opaque_plain[1] = Some(opaque_part_pipeline(device, &src, None));
                }
            }
            S::OpaqueLow(v, c) => {
                let entry = if v == 0 { "fs_part_opaque_low" } else { "fs_part_opaque_shadowed" };
                let cull = if c == 0 { Some(wgpu::Face::Back) } else { None };
                self.opaque_low[v][c] = Some(self.make_fmt(
                    device, entry, "vs_part_opaque_low", entry, &parts, T::TriangleList, cull, true, C::Greater, None, &[], hdr_format,
                ));
            }
            S::TransparentLow(v, c) => {
                let entry = if v == 0 { "fs_part_transparent_low" } else { "fs_part_transparent_shadowed" };
                let cull = if c == 0 { Some(wgpu::Face::Back) } else { None };
                self.transparent_low[v][c] = Some(self.make_fmt(
                    device, entry, "vs_part_opaque_low", entry, &parts, T::TriangleList, cull, false, C::GreaterEqual, pm, &[], hdr_format,
                ));
            }
            S::DecalDepth => {
                self.decal_depth = Some(self.make_fmt(
                    device, "decal opaque texel depth", "vs_part", "fs_decal_depth", &parts, T::TriangleList, None, true, C::Greater, None, &[], hdr_format,
                ));
            }
            S::DecalDepthCulled => {
                self.decal_depth_culled = Some(self.make_fmt(
                    device, "decal opaque texel depth culled", "vs_part", "fs_decal_depth", &parts, T::TriangleList, Some(wgpu::Face::Back), true, C::Greater, None, &[], hdr_format,
                ));
            }
            S::Transparent => {
                self.transparent = Some(self.make_fmt(
                    device, "parts-transparent", "vs_part", "fs_part", &parts, T::TriangleList, None, false, C::GreaterEqual, pm, &[], hdr_format,
                ));
            }
            S::TransparentCulled => {
                self.transparent_culled = Some(self.make_fmt(
                    device, "parts-transparent-culled", "vs_part", "fs_part", &parts, T::TriangleList, Some(wgpu::Face::Back), false, C::GreaterEqual, pm, &[], hdr_format,
                ));
            }
            S::Glass => {
                self.glass = Some(self.make_fmt(
                    device, "glass-composite", "vs_part", "fs_part", &parts, T::TriangleList, None, false, C::Greater, None, &[], hdr_format,
                ));
            }
            S::GlassCulled => {
                self.glass_culled = Some(self.make_fmt(
                    device, "glass-composite-culled", "vs_part", "fs_part", &parts, T::TriangleList, Some(wgpu::Face::Back), false, C::Greater, None, &[], hdr_format,
                ));
            }
            S::SeeTransparent => {
                self.see_transparent = Some(self.make_fmt(
                    device, "parts-transparent-enc", "vs_part", "fs_part_enc", &parts, T::TriangleList, None, false, C::GreaterEqual, pm, &[], see_format,
                ));
            }
            S::SeeTransparentCulled => {
                self.see_transparent_culled = Some(self.make_fmt(
                    device, "parts-transparent-culled-enc", "vs_part", "fs_part_enc", &parts, T::TriangleList, Some(wgpu::Face::Back), false, C::GreaterEqual, pm, &[], see_format,
                ));
            }
            S::SeeGlass => {
                self.see_glass = Some(self.make_fmt(
                    device, "glass-composite-enc", "vs_part", "fs_part_enc", &parts, T::TriangleList, None, false, C::Greater, None, &[], see_format,
                ));
            }
            S::SeeGlassCulled => {
                self.see_glass_culled = Some(self.make_fmt(
                    device, "glass-composite-culled-enc", "vs_part", "fs_part_enc", &parts, T::TriangleList, Some(wgpu::Face::Back), false, C::Greater, None, &[], see_format,
                ));
            }
            S::SeeOverlay => {
                self.see_overlay = Some(self.make_fmt(
                    device, "parts-overlay-enc", "vs_part", "fs_part_enc", &parts, T::TriangleList, None, false, C::GreaterEqual, pm, &[], see_format,
                ));
            }
            S::VfOpaque => {
                self.vf_opaque = Some(self.make_fmt(
                    device, "vf-parts", "vs_part", "fs_part", &parts, T::TriangleList, Some(wgpu::Face::Back), true, C::Greater, None, &[], see_format,
                ));
            }
            S::VfOpaqueTwoSided => {
                self.vf_opaque_two_sided = Some(self.make_fmt(
                    device, "vf-parts-two-sided", "vs_part", "fs_part", &parts, T::TriangleList, None, true, C::Greater, None, &[], see_format,
                ));
            }
            S::VfTransparent => {
                self.vf_transparent = Some(self.make_fmt(
                    device, "vf-parts-transparent", "vs_part", "fs_part", &parts, T::TriangleList, None, false, C::GreaterEqual, pm, &[], see_format,
                ));
            }
            S::VfTransparentCulled => {
                self.vf_transparent_culled = Some(self.make_fmt(
                    device, "vf-parts-transparent-culled", "vs_part", "fs_part", &parts, T::TriangleList, Some(wgpu::Face::Back), false, C::GreaterEqual, pm, &[], see_format,
                ));
            }
            S::SeeEncode => {
                let shader = self.shader.as_deref().expect("shader built in step 0");
                let see_pl = self.see_pl.as_ref().expect("see_pl built in step 0");
                self.see_encode = Some(SeeThrough::make_pipe(
                    device, shader, see_pl, self.ms(), "see-through encode", "fs_see_encode", true, see_format,
                ));
            }
            S::SeeDecode => {
                let shader = self.shader.as_deref().expect("shader built in step 0");
                let see_pl = self.see_pl.as_ref().expect("see_pl built in step 0");
                self.see_decode = Some(SeeThrough::make_pipe(
                    device, shader, see_pl, self.ms(), "see-through decode", "fs_see_decode", true, hdr_format,
                ));
            }
            S::Water => {
                let shader = self.shader.as_deref().expect("shader built in step 0");
                self.water = Some(crate::water::WaterPass::new(
                    device,
                    &self.queue,
                    shader,
                    &self.bgl,
                    &self.tex_layout,
                    &parts,
                    hdr_format,
                    self.samples,
                ));
            }
            S::Overlay => {
                self.overlay = Some(self.make_fmt(
                    device, "parts-overlay", "vs_part", "fs_part", &parts, T::TriangleList, None, false, C::GreaterEqual, pm, &[], hdr_format,
                ));
            }
            S::Terrain => {
                self.terrain = Some(self.make_terrain(device, &[]));
            }
            S::TerrainLow => {
                self.terrain_low = Some(self.make_terrain(device, &[("TERRAIN_LOW", 1.0)]));
            }
            S::Grass => {
                self.grass = Some(self.make_grass(device, &[]));
            }
            S::GrassLow => {
                self.grass_low = Some(self.make_grass(device, &[("TERRAIN_LOW", 1.0)]));
            }
            S::GlassResolve => {
                self.glass_resolve = Some(self.make_ssao(device, "glass depth", "fs_glass_depth", depth_format, None));
            }
            S::SsaoDown => {
                self.ssao_down = Some(self.make_ssao(device, "ssao depth", "fs_ssao_down", depth_format, None));
            }
            S::SsaoMain => {
                self.ssao_main = Some(self.make_ssao(device, "ssao", "fs_ssao", ao_format, None));
            }
            S::SsaoBlurX => {
                self.ssao_blur_x = Some(self.make_ssao(device, "ssao blur across", "fs_ssao_blur_x", ao_format, None));
            }
            S::SsaoBlurY => {
                self.ssao_blur_y = Some(self.make_ssao(device, "ssao blur down", "fs_ssao_blur_y", ao_format, None));
            }
            S::SsaoApply => {
                self.ssao_apply = Some(self.make_ssao(
                    device,
                    "ssao apply",
                    "fs_ssao_apply",
                    hdr_format,
                    Some(wgpu::BlendState {
                        color: wgpu::BlendComponent {
                            src_factor: wgpu::BlendFactor::Zero,
                            dst_factor: wgpu::BlendFactor::Src,
                            operation: wgpu::BlendOperation::Add,
                        },
                        alpha: wgpu::BlendComponent::OVER,
                    }),
                ));
            }
            S::Lines => {
                self.lines = Some(self.make_fmt(
                    device, "lines", "vs_line", "fs_line", &[Some(line_vertex_layout())], T::LineList, None, false, C::GreaterEqual, Some(wgpu::BlendState::ALPHA_BLENDING), &[], hdr_format,
                ));
            }
        }

        self.step_idx += 1;
        self.step_idx >= self.steps.len()
    }

    /// Compiles one frame's chunk: step 0 compiles the shader module and yields;
    /// subsequent calls compile 1-2 pipelines or stop once `budget` has elapsed.
    fn step_chunk(&mut self, device: &wgpu::Device, max_pipelines: usize, budget: std::time::Duration) -> bool {
        if self.step_idx >= self.steps.len() {
            return true;
        }
        if self.step_idx == 0 {
            return self.step_one(device);
        }
        let t0 = Instant::now();
        let mut built = 0usize;
        while built < max_pipelines && self.step_idx < self.steps.len() {
            let done = self.step_one(device);
            built += 1;
            if done {
                return true;
            }
            if t0.elapsed() >= budget {
                break;
            }
        }
        self.step_idx >= self.steps.len()
    }

    fn finish(self) -> ViewportPipelines {
        let hdr_format = scene_hdr_format(&self.caps);
        let see_format = scene_hdr_alpha_format(&self.caps);
        let ms = self.ms();
        let [op0, op1] = self.opaque_plain;
        let opaque_plain = match (op0, op1) {
            (Some(a), Some(b)) => Some([a, b]),
            _ => None,
        };
        let opaque_low = (self.samples == 1).then(|| {
            let [[a0, a1], [b0, b1]] = self.opaque_low;
            [[a0.unwrap(), a1.unwrap()], [b0.unwrap(), b1.unwrap()]]
        });
        let transparent_low = (self.samples == 1).then(|| {
            let [[a0, a1], [b0, b1]] = self.transparent_low;
            [[a0.unwrap(), a1.unwrap()], [b0.unwrap(), b1.unwrap()]]
        });
        let see_pipes = SeePipes {
            transparent: self.see_transparent.unwrap(),
            transparent_culled: self.see_transparent_culled.unwrap(),
            glass: self.see_glass.unwrap(),
            glass_culled: self.see_glass_culled.unwrap(),
            overlay: self.see_overlay.unwrap(),
        };
        let vf_alpha = (see_format != hdr_format).then(|| VfAlphaPipelines {
            opaque: self.vf_opaque.unwrap(),
            opaque_two_sided: self.vf_opaque_two_sided.unwrap(),
            transparent: self.vf_transparent.unwrap(),
            transparent_culled: self.vf_transparent_culled.unwrap(),
        });
        let see = SeeThrough::from_parts(
            self.see_layout.unwrap(),
            self.see_encode.unwrap(),
            self.see_decode.unwrap(),
        );
        ViewportPipelines {
            water: self.water.unwrap(),
            glass_resolve: self.glass_resolve.unwrap(),
            sky: self.sky.unwrap(),
            opaque: self.opaque.unwrap(),
            opaque_two_sided: self.opaque_two_sided.unwrap(),
            cutout: self.cutout.unwrap(),
            cutout_two_sided: self.cutout_two_sided.unwrap(),
            opaque_low,
            transparent_low,
            opaque_plain,
            plain_spec: Default::default(),
            plain_src: (self.spec_base.unwrap(), self.part_layout.unwrap(), ms, hdr_format),
            transparent_culled: self.transparent_culled.unwrap(),
            glass: self.glass.unwrap(),
            glass_culled: self.glass_culled.unwrap(),
            transparent: self.transparent.unwrap(),
            decal_depth: self.decal_depth.unwrap(),
            decal_depth_culled: self.decal_depth_culled.unwrap(),
            lines: self.lines.unwrap(),
            ssao_layout: self.ssao_layout.unwrap(),
            ssao_down: self.ssao_down.unwrap(),
            ssao_main: self.ssao_main.unwrap(),
            ssao_blur_x: self.ssao_blur_x.unwrap(),
            ssao_blur_y: self.ssao_blur_y.unwrap(),
            ssao_apply: self.ssao_apply.unwrap(),
            terrain: self.terrain.unwrap(),
            terrain_low: self.terrain_low,
            grass: self.grass.unwrap(),
            grass_low: self.grass_low,
            overlay: self.overlay.unwrap(),
            see_pipes,
            see,
            vf_alpha,
        }
    }
}

impl ViewportPipelines {
    #[allow(clippy::too_many_arguments)]
    fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        bgl: &wgpu::BindGroupLayout,
        tex_layout: &wgpu::BindGroupLayout,
        glass_layout: &wgpu::BindGroupLayout,
        terrain_bgl: &wgpu::BindGroupLayout,
        samples: u32,
        reduced: bool,
        caps: &crate::gpu_caps::GpuCaps,
    ) -> Self {
        let mut builder = GlPipelineBuilder::new(
            bgl.clone(),
            tex_layout.clone(),
            glass_layout.clone(),
            terrain_bgl.clone(),
            queue.clone(),
            samples,
            reduced,
            caps.clone(),
            None,
        );
        while !builder.step_one(device) {}
        builder.finish()
    }
}

/// RUSTUDIO_SPEC_PIPELINE: draw plain opaque runs with specialised fs_part
/// pipelines (shader.wgsl SPEC_*).
fn spec_pipelines_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RUSTUDIO_SPEC_PIPELINE").is_some())
}

/// The frame-wide conditions fs_part branches on (shader.wgsl SPEC_MASK).
fn spec_mask(g: &Globals) -> u32 {
    u32::from(g.perf[0] < 0.5)
        | u32::from(g.perf[0] < 1.5) << 1
        | u32::from(g.perf[3] > 0.5) << 2
        | u32::from(g.lamp1[3] > 1.5) << 3
        | u32::from(g.sun_color[3] > 0.5) << 4
        | u32::from(g.env_spec[2] > 0.5) << 5
}

/// An opaque part pipeline over fs_part with `constants` (the opaque
/// pipelines' state: depth write, Greater, no blend).
/// The viewport shader with part_shade's specialisation constants set
/// (shader.wgsl SPEC_*; the debug views always kept, see ViewportPipelines).
fn spec_source(base: &str, textured: bool, special_kinds: bool, mask: Option<u32>) -> String {
    let mut s = base
        .replace("const SPEC_TEXTURED: bool = true;", &format!("const SPEC_TEXTURED: bool = {textured};"))
        .replace("const SPEC_SPECIAL_KINDS: bool = true;", &format!("const SPEC_SPECIAL_KINDS: bool = {special_kinds};"))
        .replace("const SPEC_CUTOUT: bool = true;", "const SPEC_CUTOUT: bool = false;")
        .replace("const SPEC_DEBUG_VIEWS: bool = true;", "const SPEC_DEBUG_VIEWS: bool = false;");
    if let Some(m) = mask {
        s = s
            .replace("const SPEC_GLOBALS: bool = false;", "const SPEC_GLOBALS: bool = true;")
            .replace("const SPEC_MASK: u32 = 0u;", &format!("const SPEC_MASK: u32 = {m}u;"));
    }
    s
}

/// An opaque part pipeline (vs_part / fs_part, the opaque pipelines' state:
/// depth write, Greater, no blend) over a module made from `source`.
fn opaque_part_pipeline(
    device: &wgpu::Device,
    (source, layout, ms, hdr_format): &(std::sync::Arc<String>, wgpu::PipelineLayout, wgpu::MultisampleState, wgpu::TextureFormat),
    cull: Option<wgpu::Face>,
) -> wgpu::RenderPipeline {
    let constants: &[(&str, f64)] = &[];
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("parts specialised"),
        source: wgpu::ShaderSource::Wgsl(source.as_str().into()),
    });
    let shader = &module;
    let vertex_layout = wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<Vertex>() as u64,
        step_mode: wgpu::VertexStepMode::Vertex,
        attributes: &wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3, 8 => Float32x2, 12 => Float32x4, 11 => Float32x4],
    };
    let instance_layout = wgpu::VertexBufferLayout {
        array_stride: std::mem::size_of::<InstanceRaw>() as u64,
        step_mode: wgpu::VertexStepMode::Instance,
        attributes: &wgpu::vertex_attr_array![2 => Float32x4, 3 => Float32x4, 4 => Float32x4, 5 => Float32x4, 6 => Float32x4, 7 => Float32x4, 9 => Float32x4, 10 => Float32x4, 13 => Float32x4],
    };
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("parts-plain-spec"),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some("vs_part"),
            compilation_options: wgpu::PipelineCompilationOptions { constants, ..Default::default() },
            buffers: &[Some(vertex_layout), Some(instance_layout)],
        },
        primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleList, cull_mode: cull, ..Default::default() },
        depth_stencil: Some(wgpu::DepthStencilState {
            format: DEPTH_FORMAT,
            depth_write_enabled: Some(true),
            depth_compare: Some(wgpu::CompareFunction::Greater),
            stencil: Default::default(),
            bias: Default::default(),
        }),
        multisample: *ms,
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some("fs_part"),
            compilation_options: wgpu::PipelineCompilationOptions { constants, ..Default::default() },
            targets: &[Some(wgpu::ColorTargetState { format: *hdr_format, blend: None, write_mask: wgpu::ColorWrites::ALL })],
        }),
        multiview_mask: None,
        cache: crate::pipeline_cache::current(),
    })
}

impl ViewportPipelines {
    /// The plain pipelines specialised to `mask`, once made; asks a worker
    /// to make them the first time (opaque_plain draws until then).
    fn plain_for(&self, device: &wgpu::Device, mask: u32) -> Option<[wgpu::RenderPipeline; 2]> {
        // Stock Android Vulkan drivers (especially Adreno 6xx) have internal
        // shader-compiler mutex races under concurrent vkCreateGraphicsPipelines
        // across detached background threads; use the already-built opaque_plain.
        if cfg!(target_os = "android") {
            return None;
        }
        static OFF: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *OFF.get_or_init(|| std::env::var_os("RUSTUDIO_NO_SPEC_PIPELINE").is_some()) {
            return None;
        }
        let mut map = self.plain_spec.lock().unwrap_or_else(|e| e.into_inner());
        match map.get(&mask) {
            Some(p) => p.clone(),
            None => {
                map.insert(mask, None);
                let (device, src, cache) = (device.clone(), self.plain_src.clone(), self.plain_spec.clone());
                std::thread::Builder::new()
                    .name("rustudio-pipeline".into())
                    .spawn(move || {
                        let _build_guard = crate::pipeline_cache::BuildGuard::enter();
                        let src = (std::sync::Arc::new(spec_source(&src.0, false, false, Some(mask))), src.1, src.2, src.3);
                        let pipes = [Some(wgpu::Face::Back), None].map(|cull| opaque_part_pipeline(&device, &src, cull));
                        cache.lock().unwrap_or_else(|e| e.into_inner()).insert(mask, Some(pipes));
                    })
                    .ok();
                None
            }
        }
    }
}

/// The sample count the startup viewport pipelines (and the env probe and
/// ViewportFrame targets drawn with them) are built for. The 4x shader
/// variant reads the MSAA scene with textureSamples (GL 4.5, or
/// ARB_shader_texture_image_samples, which pre-Skylake Intel drivers lack),
/// and an OpenGL device draws one sample anyway (gpu_caps::sampled_msaa).
fn startup_samples(caps: &crate::gpu_caps::GpuCaps) -> u32 {
    if !cfg!(target_os = "android") && caps.sampled_msaa() { SAMPLES } else { 1 }
}

fn sample_slot(samples: u32) -> usize {
    if samples == SAMPLES { 2 } else { samples as usize - 1 }
}

fn supports_two_samples(rs: &egui_wgpu::RenderState, caps: &crate::gpu_caps::GpuCaps) -> bool {
    use wgpu::TextureFormatFeatureFlags as Flags;
    if !rs.device.features().contains(wgpu::Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES) {
        return false;
    }
    [scene_hdr_format(caps), DEPTH_FORMAT, crate::highlight::MASK_FORMAT].into_iter().all(|format| {
        let flags = rs.adapter.get_texture_format_features(format).flags;
        flags.sample_count_supported(2)
            && (format == DEPTH_FORMAT || flags.contains(Flags::MULTISAMPLE_RESOLVE))
    })
}

/// Single-sample textures take a mip level in place of the sample index.
/// Depth readers that already use index zero need only the type change.
pub(crate) fn single_sample_shader(source: String) -> String {
    source
        .replace("texture_depth_multisampled_2d", "texture_depth_2d")
        .replace("texture_multisampled_2d<f32>", "texture_2d<f32>")
        .replace(", @builtin(sample_index) s: u32", "")
        .replace("vec2<i32>(p.xy), i32(s)", "vec2<i32>(p.xy), 0")
        .replace("textureLoad(ssao_depth_ms, pixel, i)", "textureLoad(ssao_depth_ms, pixel, 0)")
        .replace("textureLoad(ssao_depth_ms, p, sample)", "textureLoad(ssao_depth_ms, p, 0)")
}

fn build_viewport_shader_source(
    device: &wgpu::Device,
    reduced: bool,
    caps: &crate::gpu_caps::GpuCaps,
    samples: u32,
) -> std::sync::Arc<String> {
    let mut source = shader_source(reduced, caps.storage_lights(), caps.compact_mat_params())
        .replace(
            "const VIEWPORT_SAMPLES: i32 = 4;",
            &format!("const VIEWPORT_SAMPLES: i32 = {samples};"),
        );
    if cfg!(target_os = "android") {
        source = source
            .replace("const SSAO_DOWN_STEP: i32 = 2;", "const SSAO_DOWN_STEP: i32 = 4;")
            .replace("const SSAO_STEPS: u32 = 7u;", "const SSAO_STEPS: u32 = 3u;")
            .replace("const SSAO_BLUR_RADIUS: i32 = 3;", "const SSAO_BLUR_RADIUS: i32 = 2;");
    }
    let final_src = if samples == 1 || !caps.sampled_msaa() {
        single_sample_shader(source)
    } else {
        source
    };
    std::sync::Arc::new(crate::gpu_caps::shader_for(device, &final_src))
}

/// True when viewport pipelines must be built incrementally on the UI thread
/// (`GlPipelineBuilder`, 1-2 pipelines / 25 ms per frame) instead of on a
/// background `rustudio-pipelines` thread:
/// - OpenGL ES (context is single-threaded)
/// - Stock Qualcomm Adreno Vulkan on Android (e.g. Adreno 610 `09/27/21`),
///   where concurrent `vkCreateGraphicsPipelines` across threads can corrupt
///   internal driver mutexes (`FORTIFY: pthread_mutex_lock called on a destroyed mutex`).
fn use_incremental_pipelines(caps: &crate::gpu_caps::GpuCaps) -> bool {
    if caps.backend == wgpu::Backend::Gl || caps.is_powervr() {
        return true;
    }
    if cfg!(target_os = "android") && caps.backend == wgpu::Backend::Vulkan {
        let name = caps.name.to_ascii_lowercase();
        let driver = caps.driver.to_ascii_lowercase();
        if name.contains("adreno") && !driver.contains("turnip") && !driver.contains("mesa") {
            return true;
        }
    }
    false
}

/// Reusable per-frame scratch buffers owned by `Renderer` so camera orbit
/// and character movement avoid repeated heap allocations on mobile CPUs.
#[derive(Default)]
struct FrameScratch {
    lightgrid_sub: Vec<u8>,
    dyn_occluders: Vec<crate::occlusion::OccluderBox>,
    static_ranges: Vec<(Pass, (usize, usize), u32, u32, usize, bool, bool, u32)>,
    dyn_opaque: Vec<((usize, usize), InstanceRaw)>,
    dyn_cutout: Vec<((usize, usize), InstanceRaw)>,
    dyn_decal: Vec<((usize, usize), InstanceRaw)>,
    blended: Vec<(f32, (usize, usize), InstanceRaw)>,
    surface_decals: Vec<(f32, (usize, usize), InstanceRaw)>,
    water: Vec<((usize, usize), InstanceRaw)>,
    overlay: Vec<((usize, usize), InstanceRaw)>,
    raw: Vec<InstanceRaw>,
    opaque_runs: Vec<((usize, usize), u32, u32)>,
    cutout_runs: Vec<((usize, usize), u32, u32)>,
    dyn_shadow_opaque_runs: Vec<((usize, usize), u32, u32, Vec3, f32)>,
    dyn_shadow_cutout_runs: Vec<((usize, usize), u32, u32, Vec3, f32)>,
    decal_runs: Vec<((usize, usize), u32, u32)>,
    surface_decal_runs: Vec<((usize, usize), u32, u32)>,
    blend_runs: Vec<((usize, usize), u32, u32)>,
    overlay_runs: Vec<((usize, usize), u32, u32)>,
    water_runs: Vec<((usize, usize), u32, u32)>,
    shadow_ranges: Vec<((usize, usize), u32, u32)>,
    shadow_cutout_ranges: Vec<((usize, usize), u32, u32)>,
    sort_order: Vec<u32>,
    see_rects: Vec<[u32; 4]>,
    see_rects_tmp: Vec<([u32; 4], usize)>,
    visible_solid: Vec<([i32; 3], f32)>,
    visible_grass: Vec<([i32; 3], f32)>,
    lshadow_slots: Vec<(usize, usize)>,
    lshadow_near: Vec<usize>,
    lshadow_near_cutout: Vec<usize>,
}

impl FrameScratch {
    fn clear_for_frame(&mut self) {
        self.dyn_occluders.clear();
        self.static_ranges.clear();
        self.dyn_opaque.clear();
        self.dyn_cutout.clear();
        self.dyn_decal.clear();
        self.blended.clear();
        self.surface_decals.clear();
        self.water.clear();
        self.overlay.clear();
        self.raw.clear();
        self.opaque_runs.clear();
        self.cutout_runs.clear();
        self.dyn_shadow_opaque_runs.clear();
        self.dyn_shadow_cutout_runs.clear();
        self.decal_runs.clear();
        self.surface_decal_runs.clear();
        self.blend_runs.clear();
        self.overlay_runs.clear();
        self.water_runs.clear();
        self.shadow_ranges.clear();
        self.shadow_cutout_ranges.clear();
        self.sort_order.clear();
        self.see_rects.clear();
        self.see_rects_tmp.clear();
        self.visible_solid.clear();
        self.visible_grass.clear();
        self.lshadow_slots.clear();
        self.lshadow_near.clear();
        self.lshadow_near_cutout.clear();
    }

    fn shrink(&mut self) {
        self.clear_for_frame();
        self.lightgrid_sub.clear();
        self.lightgrid_sub.shrink_to_fit();
        self.dyn_occluders.shrink_to_fit();
        self.static_ranges.shrink_to_fit();
        self.dyn_opaque.shrink_to_fit();
        self.dyn_cutout.shrink_to_fit();
        self.dyn_decal.shrink_to_fit();
        self.blended.shrink_to_fit();
        self.surface_decals.shrink_to_fit();
        self.water.shrink_to_fit();
        self.overlay.shrink_to_fit();
        self.raw.shrink_to_fit();
        self.opaque_runs.shrink_to_fit();
        self.cutout_runs.shrink_to_fit();
        self.dyn_shadow_opaque_runs.shrink_to_fit();
        self.dyn_shadow_cutout_runs.shrink_to_fit();
        self.decal_runs.shrink_to_fit();
        self.surface_decal_runs.shrink_to_fit();
        self.blend_runs.shrink_to_fit();
        self.overlay_runs.shrink_to_fit();
        self.water_runs.shrink_to_fit();
        self.shadow_ranges.shrink_to_fit();
        self.shadow_cutout_ranges.shrink_to_fit();
        self.sort_order.shrink_to_fit();
        self.see_rects.shrink_to_fit();
        self.see_rects_tmp.shrink_to_fit();
        self.visible_solid.shrink_to_fit();
        self.visible_grass.shrink_to_fit();
        self.lshadow_slots.shrink_to_fit();
        self.lshadow_near.shrink_to_fit();
        self.lshadow_near_cutout.shrink_to_fit();
    }
}

pub struct Renderer {
    /// The viewport's passes per sample count (`sample_slot`), each built
    /// on first use (`ensure_pipelines`): a frame needs the set for its
    /// quality level's samples (quality.rs `samples`: one a pixel up to
    /// level 16, as a weak GPU's levels are) and the probe/ViewportFrame
    /// passes use `probe_samples` (4x when sampled MSAA is supported, 1x on
    /// OpenGL); a set is some thirty pipelines through the driver's compiler.
    pipelines: [Option<ViewportPipelines>; 3],
    /// Sample count used by the env probe faces and ViewportFrame targets
    /// (`startup_samples(&caps)`: 4 with sampled MSAA, 1 on OpenGL).
    probe_samples: u32,
    /// The one-sample pipelines being made on a worker since startup, for
    /// a session that will draw with them (Automatic on a weak GPU, Low):
    /// the first frame takes them instead of compiling them itself (seconds
    /// on Mesa ANV the first time a build's shaders are seen).
    lower_pending: Option<(u32, std::sync::mpsc::Receiver<ViewportPipelines>)>,
    /// Join handle for the `rustudio-pipelines` worker thread so `Drop` waits
    /// for pipeline compilation to finish before `Renderer` / `Device` teardown.
    lower_thread: Option<std::thread::JoinHandle<()>>,
    /// Incremental pipeline builder (prevents main-thread ANR on GLES and
    /// avoids background Vulkan driver mutex races on stock Adreno).
    gl_builder: Option<GlPipelineBuilder>,
    /// Cloned queue handle so `tick_pipeline_warmup` can drive `gl_builder`.
    device: wgpu::Device,
    queue: wgpu::Queue,
    terrain_layout: wgpu::BindGroupLayout,
    /// Skinned parts deformed on the GPU (skin_gpu.rs).
    skin: crate::skin_gpu::SkinGpu,
    /// Highlight instances over the finished image (highlight.rs).
    highlight: [Option<crate::highlight::HighlightPass>; 3],
    /// 3D viewport adornments (collaborator camera gizmos, adorn.rs).
    adorn: [Option<crate::adorn::AdornPass>; 3],
    /// The last frame's view-projection (Highlights draw with it).
    last_view_proj: Mat4,
    /// SurfaceGuis / BillboardGuis tested against the scene's depth (round 23).
    world_gui: [Option<crate::world_gui::WorldGuiPass>; 3],
    /// Terrain water (round 24, water.rs).
    glass_layout: wgpu::BindGroupLayout,
    material_epoch: Instant,
    /// Fog for the world GUI pass (gui_fog).
    gui_fog: ([f32; 4], [f32; 3]),
    /// Scene exposure (2^ExposureCompensation) for the world GUI / effects buffer.
    gui_exposure: f32,
    /// The cascades as the beams read them (matrices, spheres, tiles).
    gui_sun: crate::world_gui::SunCascades,
    gui_lightgrid: [f32; 4],
    gui_sun_params: [f32; 4],
    /// Local lights in lights_buf this frame (the effects read them).
    gui_n_lights: u32,
    postfx: crate::postfx::PostFx,
    last_postfx: crate::postfx::PostFxParams,
    pub defer_postfx: bool,
    pub need_depth_after_render: bool,
    pub batch_frame_submit: bool,
    pending_cmds: Vec<wgpu::CommandBuffer>,
    pending_cloud_slot: Option<usize>,
    shadow: Option<wgpu::RenderPipeline>,
    shadow_cutout: Option<wgpu::RenderPipeline>,
    /// Each sun cascade's static casters, kept between redraws (SunCache).
    sun_cache: SunCache,
    /// Local light shadow maps (Studio's Future path) and their pass.
    lshadow: Option<LightShadows>,
    lshadow_dummy_view: wgpu::TextureView,
    lshadow_sampler: wgpu::Sampler,
    lshadow_slots_buf: wgpu::Buffer,
    base_shader: std::sync::Arc<wgpu::ShaderModule>,
    base_shader_spec: std::sync::Arc<String>,
    base_shader_samples: u32,
    shadow_bgl: wgpu::BindGroupLayout,
    lshadow_face_layout: wgpu::BindGroupLayout,
    lshadow_pipe: Option<wgpu::RenderPipeline>,
    lshadow_cutout_pipe: Option<wgpu::RenderPipeline>,
    /// The reduced binding set (gpu_caps::GpuCaps::reduced_bindings).
    reduced: bool,
    /// What the GPU can do (gpu_caps.rs).
    caps: crate::gpu_caps::GpuCaps,
    /// Bumped whenever the static instances change.
    static_gen: u64,
    /// Bumped when the static scene changes in a way the shadow casters
    /// can see (`casts_same`): the sun cascades' and light shadow maps'
    /// cache key.
    caster_gen: u64,
    /// Bumped whenever any non-static (Dynamic/Pending) shadow-casting item is
    /// added, moved, scaled, or removed, so sun/light shadow cascades flush as
    /// soon as fast 3D editor moves settle instead of staying stale.
    dyn_caster_gen: u64,
    /// Bumped when a mesh's vertices are rewritten in place (SunCache key).
    mesh_gen: u64,
    /// caster_gen bumps that came from in-place static writes (their
    /// spheres are in StaticLayout::caster_dirty).
    caster_flushes: u64,
    /// Smooth terrain (round 21): per-chunk triangle buffers, drawn with
    /// Studio's terrain shading, and their per-palette parameters.
    terrain_shadow: Option<wgpu::RenderPipeline>,
    terrain_shadow_back: Option<wgpu::RenderPipeline>,
    grass_shadow: Option<wgpu::RenderPipeline>,
    terrain_params_buf: wgpu::Buffer,
    terrain_bg: wgpu::BindGroup,
    terrain_chunks: rustc_hash::FxHashMap<[i32; 3], TerrainChunk>,
    /// Decoration grass blades by chunk (color and sun shadow passes).
    terrain_grass: rustc_hash::FxHashMap<[i32; 3], TerrainChunk>,
    /// Camera position when grass shadow casters were last invalidated.
    last_grass_shadow_cam: Option<Vec3>,
    grass_shadow_gen: u64,
    /// Recycled terrain vertex buffers to avoid wgpu::Buffer churn on brush edits.
    terrain_buf_pool: Vec<(wgpu::Buffer, u64)>,
    globals_buf: wgpu::Buffer,
    globals_bg: wgpu::BindGroup,
    /// The globals alone, for the shadow pass (its map can't be bound there).
    shadow_globals_bg: wgpu::BindGroup,
    globals_layout: wgpu::BindGroupLayout,
    /// The reduced binding set's clouds globals: the uniforms and the sky
    /// alone (bindings 0, 2, 3), so the clouds' 8 textures fit in 16.
    sky_globals: Option<(wgpu::BindGroupLayout, wgpu::BindGroup)>,
    lights_buf: wgpu::Buffer,
    /// The depth map the sun's cascades are drawn into, one at a time.
    shadow_view: wgpu::TextureView,
    /// The sun's shadow cascades: the atlas the shaders read (sun_shadow.rs).
    /// Omitted on PowerVR GLES (`is_powervr() && !hdr_float_rt`) where shadows are always off.
    sun: Option<crate::sun_shadow::SunShadows>,
    /// The sun shadow atlas texture view (real atlas or 1x1 dummy when `sun` is None).
    sun_atlas_view: wgpu::TextureView,
    /// Terrain.Clouds' passes (clouds.rs), made on first use.
    clouds: [Option<crate::clouds::CloudsGpu>; 3],
    sky_tex: wgpu::Texture,
    sky_view: wgpu::TextureView,
    /// Raw 128px base mip of the current skybox (for baking Atmosphere into
    /// mips base..levels before GGX prefiltering, matching Studio's
    /// PrefilteredEnvTexture).
    sky_base_raw: Option<Vec<u8>>,
    sky_gen: u64,
    sky_env_key: Option<SkyEnvKey>,
    /// Studio's indoor environment (textures/sky/indoor512); white 1×1 until
    /// loaded. The scene probe's slots start as it (env_probe_gpu).
    indoor_view: wgpu::TextureView,
    /// Studio's scene environment probe (env_probe.rs) and the globals its
    /// faces are drawn with.
    probe: env_probe_gpu::ProbeGpu,
    probe_globals_bg: wgpu::BindGroup,
    /// Studio's split-sum BRDF table (brdfLUT.dds, RG16F).
    brdf_view: wgpu::TextureView,
    sky_sampler: wgpu::Sampler,
    /// Studio's light grid: skylight and sun per 4-stud voxel (lightgrid.rs).
    lightgrid_tex: wgpu::Texture,
    lightgrid_view: wgpu::TextureView,
    localgrid_tex: wgpu::Texture,
    localgrid_view: wgpu::TextureView,
    /// How much of each voxel parts fill, for local lights (lightocc.rs).
    lightocc_tex: wgpu::Texture,
    lightocc_view: wgpu::TextureView,
    /// Studio's legacy surface atlas (studs.dds); grey (no change) until loaded.
    studs_view: wgpu::TextureView,
    studs_sampler: wgpu::Sampler,
    low_material_sampler: wgpu::Sampler,
    /// Material texture packs (matpack.rs): one array layer per pack,
    /// colour + height and normal + roughness + metalness.
    materials: MaterialArrays,
    /// Size of the loaded skybox faces (0 = none, draw the gradient).
    pub sky_size: u32,
    /// 1×1 black: the emissive mask of textures without one.
    black_view: wgpu::TextureView,
    default_surface_view: wgpu::TextureView,
    meshes: Vec<Mesh>,
    /// The slabs loaded meshes are placed in.
    pool: MeshPool,
    /// (mesh, cull back) -> the second slot drawing it the other way.
    cull_alias: HashMap<(u32, bool, MeshFidelity), u32>,
    tex_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    /// Texture bind groups; index 0 is plain white.
    textures: Vec<wgpu::BindGroup>,
    /// Unsubmitted texture upload bytes since the last staging flush.
    pending_upload_bytes: usize,
    /// See-through draws in Studio's encoded blend (SeeThrough).
    /// Per-frame instances: moving and see-through parts, overlay.
    instance_buf: wgpu::Buffer,
    instance_cap: usize,
    static_buf: wgpu::Buffer,
    static_cap: usize,
    items: RefMap<Item>,
    /// Bumped by every change to `items` (set / move / remove / clear):
    /// whether any part's draws may differ from when it was last read.
    items_generation: u64,
    /// Items drawn from the per-frame list (pending and dynamic).
    per_frame: RefSet,
    /// Subset of `per_frame` items containing an opaque solid occluder candidate.
    dyn_occluders: RefSet,
    /// ViewportFrames' parts (vf_render.rs): never in the world's lists;
    /// each frame's items, and a generation bumped whenever one changes.
    vf: vf::Layers,
    /// ViewportFrame layer Refs ever rendered into `vf.targets` (including empty
    /// frames with no parts in `vf.layer_of`) so transient/place cleanup frees all of them.
    vf_tracked: HashSet<Ref>,
    /// Egui texture IDs freed during `reset_place_assets()` (where `&RenderState` is unavailable),
    /// drained via `rs.renderer.write().free_texture(&id)` on the next render or transient release.
    pending_free_textures: Vec<egui::TextureId>,
    st: StaticLayout,
    occlusion: crate::occlusion::OcclusionBuffer,
    occlusion_cache_key: Option<([u32; 16], u64, u32)>,
    pending: usize,
    pending_at: Option<Instant>,
    /// Last static rebuild / quiet-part scan (both rate-limited).
    last_rebuild: Instant,
    last_quiet_scan: Instant,
    pub stats: RenderStats,
    line_buf: wgpu::Buffer,
    line_cap: usize,
    target: Option<Target>,
    pub texture_id: Option<egui::TextureId>,
    scratch: FrameScratch,
    /// Last uploaded byte slices for dynamic GPU buffers to skip redundant
    /// `queue.write_buffer` staging copies when contents are unchanged.
    last_lights_bytes: Vec<u8>,
    last_lines_bytes: Vec<u8>,
    last_instance_bytes: Vec<u8>,
}

impl Drop for Renderer {
    fn drop(&mut self) {
        // Drop the receiver first, then join any in-flight `rustudio-pipelines`
        // worker so it never outlives `Renderer` / `wgpu::Device` teardown.
        self.lower_pending.take();
        if let Some(t) = self.lower_thread.take() {
            let _ = t.join();
        }
    }
}

impl Renderer {
    pub fn new(device: &wgpu::Device, queue: &wgpu::Queue) -> Self {
        Self::with_caps(device, queue, &crate::gpu_caps::GpuCaps::of_device(device))
    }

    /// The renderer for a device whose adapter is `caps`: under 24 sampled
    /// textures per stage (OpenGL) it builds the reduced binding set
    /// (REDUCED_BINDINGS) and skips the passes that only fed those bindings.
    pub fn with_caps(device: &wgpu::Device, queue: &wgpu::Queue, caps: &crate::gpu_caps::GpuCaps) -> Self {
        let reduced = caps.reduced_bindings();
        let caps = caps.clone();
        let base_shader_samples = if use_incremental_pipelines(&caps) || !caps.sampled_msaa() {
            1
        } else {
            4
        };
        let base_shader_spec = build_viewport_shader_source(device, reduced, &caps, base_shader_samples);
        let base_shader = std::sync::Arc::new(device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("rustudio viewport"),
            source: wgpu::ShaderSource::Wgsl(base_shader_spec.as_str().into()),
        }));
        let uniform_entry = wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: false,
                min_binding_size: None,
            },
            count: None,
        };
        let frag = |binding: u32, ty: wgpu::BindingType| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty,
            count: None,
        };
        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("globals"),
            entries: &reduce_bindings(reduced, vec![
                uniform_entry,
                frag(
                    1,
                    wgpu::BindingType::Buffer {
                        ty: if caps.storage_lights() {
                            wgpu::BufferBindingType::Storage { read_only: true }
                        } else {
                            wgpu::BufferBindingType::Uniform
                        },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                ),
                frag(
                    2,
                    wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::Cube,
                        multisampled: false,
                    },
                ),
                frag(
                    3,
                    wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                ),
                // The sun's shadow cascades: EVSM moments (sun_shadow.rs).
                frag(
                    4,
                    wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                ),
                frag(
                    7,
                    wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                ),
                frag(
                    8,
                    wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                ),
                frag(22, wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering)),
                frag(
                    9,
                    wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2Array,
                        multisampled: false,
                    },
                ),
                frag(
                    10,
                    wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2Array,
                        multisampled: false,
                    },
                ),
                frag(
                    11,
                    wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D3,
                        multisampled: false,
                    },
                ),
                frag(
                    12,
                    wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D3,
                        multisampled: false,
                    },
                ),
                // Studio's indoor environment cube (PrefilteredEnvIndoorTexture).
                frag(
                    13,
                    wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::Cube,
                        multisampled: false,
                    },
                ),
                // PrefilteredEnvBlendTargetTexture: the scene probe's next
                // slot (env_probe.rs), blended in by CB0[32].w (env_spec.w).
                frag(
                    21,
                    wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::Cube,
                        multisampled: false,
                    },
                ),
                // PrecomputedBRDFTexture (PlatformContent textures/brdfLUT.dds).
                frag(
                    14,
                    wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                ),
                // Local light shadows: EVSM moment atlas, its sampler, the slots.
                frag(
                    15,
                    wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                ),
                frag(
                    16,
                    wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                ),
                frag(
                    17,
                    wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Storage { read_only: true },
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                ),
                frag(
                    19,
                    wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2Array,
                        multisampled: false,
                    },
                ),
                frag(20, wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D3, multisampled: false,
                }),
                // Studio's per-material constants and detiling noise (MaterialArrays).
                frag(
                    18,
                    wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                ),
            ], |e| e.binding),
        });
        let shadow_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("shadow globals"),
            entries: &[uniform_entry],
        });
        let globals_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("globals"),
            size: std::mem::size_of::<Globals>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let max_lights_buf = if caps.storage_lights() {
            rustudio_core::mech::MAX_LIGHTS.max(1)
        } else {
            64
        };
        let lights_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("lights"),
            size: (max_lights_buf * std::mem::size_of::<LightRaw>()) as u64,
            usage: if caps.storage_lights() {
                wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST
            } else {
                wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST
            },
            mapped_at_creation: false,
        });
        let skip_shadow_atlases = caps.is_powervr();
        let shadow_side = if skip_shadow_atlases { 1 } else { SHADOW_SIZE };
        let shadow_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("sun shadow map"),
            size: wgpu::Extent3d {
                width: shadow_side,
                height: shadow_side,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: DEPTH_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let shadow_view = shadow_tex.create_view(&Default::default());
        let [lg_x, lg_y, lg_z] = crate::lightgrid::dims().map(|n| n as u32);
        let lightgrid_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("light grid"),
            size: wgpu::Extent3d {
                width: lg_x,
                height: lg_z,
                depth_or_array_layers: lg_y,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D3,
            format: wgpu::TextureFormat::Rg8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let lightgrid_view = lightgrid_tex.create_view(&Default::default());
        let localgrid_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("voxel local lights"),
            size: wgpu::Extent3d { width: lg_x, height: lg_z, depth_or_array_layers: lg_y },
            mip_level_count: 1, sample_count: 1, dimension: wgpu::TextureDimension::D3,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let localgrid_view = localgrid_tex.create_view(&Default::default());
        let [lo_x, lo_y, lo_z] = crate::lightocc::dims().map(|n| n as u32);
        let lightocc_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("light occupancy"),
            size: wgpu::Extent3d {
                width: lo_x,
                height: lo_y,
                depth_or_array_layers: lo_z,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D3,
            format: wgpu::TextureFormat::R8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let lightocc_view = lightocc_tex.create_view(&Default::default());
        let (sky_tex, sky_view) = Self::cube_view(
            device,
            queue,
            1,
            &[
                [255u8; 4].to_vec(),
                vec![255; 4],
                vec![255; 4],
                vec![255; 4],
                vec![255; 4],
                vec![255; 4],
            ],
        );
        let (_, indoor_view) = Self::cube_view(
            device,
            queue,
            1,
            &[vec![0u8, 0, 0, 255], vec![0, 0, 0, 255], vec![0, 0, 0, 255], vec![0, 0, 0, 255], vec![0, 0, 0, 255], vec![0, 0, 0, 255]],
        );
        let brdf_view = Self::brdf_lut_view(device, queue);
        let sky_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("sky"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            ..Default::default()
        });
        let studs_view = Self::studs_texture(device, queue, 1, 1, &[128, 128, 128, 255]);
        let materials = MaterialArrays::new(device, queue, 1, 1, caps.compact_mat_params());
        let studs_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("studs"),
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::Repeat,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            // Also the material maps' sampler: 1x on PowerVR Rogue (single TMU
            // pipeline stalls on grazing angles), 2x on mid-range mobile tile GPUs
            // (Mali-G52), and Studio's default 8x on desktop.
            anisotropy_clamp: if caps.is_powervr() {
                1
            } else if cfg!(target_os = "android") {
                2
            } else {
                rustudio_core::mech::TEXTURE_ANISOTROPY
            },
            ..Default::default()
        });
        let low_material_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("low-quality materials"),
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::Repeat,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            anisotropy_clamp: 2,
            ..Default::default()
        });
        let lshadow_format = LightShadows::format(&caps);
        let lshadow_dummy_view = device
            .create_texture(&wgpu::TextureDescriptor {
                label: Some("light shadow dummy"),
                size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: lshadow_format,
                usage: wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            })
            .create_view(&Default::default());
        let lshadow_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("light shadow"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let lshadow_slots_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("light shadow slots"),
            size: (rustudio_core::mech::LSHADOW_MAX_LIGHTS.max(1) * (6 * 64 + 16)) as u64,
            usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let lshadow_face_layout = LightShadows::create_face_layout(device);
        let (sun, sun_atlas_view) = if skip_shadow_atlases {
            let dummy = device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some("sun shadow atlas dummy"),
                    size: wgpu::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                })
                .create_view(&Default::default());
            (None, dummy)
        } else {
            let s = crate::sun_shadow::SunShadows::new(device, &shadow_view, caps.hdr_float_rt);
            let v = s.atlas_view.clone();
            (Some(s), v)
        };
        // Studio's scene environment probe (env_probe.rs): binding 13 is its
        // current slot, 21 the slot it blends to.
        let probe = env_probe_gpu::ProbeGpu::new(device, queue, startup_samples(&caps), scene_hdr_format(&caps), DEPTH_FORMAT, std::mem::size_of::<Globals>() as u64);
        let probe_globals_bg = Self::globals_group(
            device,
            &bgl,
            &probe.globals_buf,
            &lights_buf,
            &sky_view,
            &sky_sampler,
            &sun_atlas_view,
            &lightgrid_view,
            &lightocc_view,
            &localgrid_view,
            &studs_view,
            &studs_sampler,
            &low_material_sampler,
            &materials,
            &probe.slot_views[0],
            &probe.slot_views[1],
            &brdf_view,
            &lshadow_dummy_view,
            &lshadow_sampler,
            &lshadow_slots_buf,
            reduced,
        );
        let globals_bg = Self::globals_group(
            device,
            &bgl,
            &globals_buf,
            &lights_buf,
            &sky_view,
            &sky_sampler,
            &sun_atlas_view,
            &lightgrid_view,
            &lightocc_view,
            &localgrid_view,
            &studs_view,
            &studs_sampler,
            &low_material_sampler,
            &materials,
            &probe.slot_views[0],
            &probe.slot_views[1],
            &brdf_view,
            &lshadow_dummy_view,
            &lshadow_sampler,
            &lshadow_slots_buf,
            reduced,
        );
        let shadow_globals_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("shadow globals"),
            layout: &shadow_bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: globals_buf.as_entire_binding(),
            }],
        });
        let tex_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("texture"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                // SurfaceAppearance emissive mask (black = none).
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 3, visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2, multisampled: false,
                    }, count: None,
                },
            ],
        });
        let black_view = device
            .create_texture_with_data(
                queue,
                &wgpu::TextureDescriptor {
                    label: Some("no emission"),
                    size: wgpu::Extent3d {
                        width: 1,
                        height: 1,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                },
                wgpu::util::TextureDataOrder::LayerMajor,
                &[0, 0, 0, 255],
            )
            .create_view(&Default::default());
        let default_surface_view = device
            .create_texture_with_data(
                queue,
                &wgpu::TextureDescriptor {
                    label: Some("default surface"),
                    size: wgpu::Extent3d {
                        width: 1,
                        height: 1,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                },
                wgpu::util::TextureDataOrder::LayerMajor,
                &[128, 128, 255, 0],
            )
            .create_view(&Default::default());
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("texture"),
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::Repeat,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            // Mipmapped and anisotropic, like Studio: finely tiled textures
            // average out at a distance instead of sparkling.
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            anisotropy_clamp: if cfg!(target_os = "android") { 2 } else { rustudio_core::mech::TEXTURE_ANISOTROPY },
            ..Default::default()
        });
        let glass_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("glass scene"),
            entries: &[
                frag(0, wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: true }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false }),
                frag(1, wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: false }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false }),
            ],
        });
        let sun_cache = SunCache::new(device);
        let terrain_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("terrain params"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let terrain_params_buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("terrain params"),
            size: (TERRAIN_PALETTE * 4 * 16) as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let terrain_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("terrain params"),
            layout: &terrain_bgl,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: terrain_params_buf.as_entire_binding(),
            }],
        });
        let defer_shadow_pipes = use_incremental_pipelines(&caps);
        let (lshadow_pipe, lshadow_cutout_pipe) = if defer_shadow_pipes {
            (None, None)
        } else {
            let (p, pc) = Self::build_light_shadow_pipelines(
                device,
                &base_shader,
                &shadow_bgl,
                &lshadow_face_layout,
                &tex_layout,
                lshadow_format,
            );
            (Some(p), Some(pc))
        };
        let (shadow, shadow_cutout, terrain_shadow, terrain_shadow_back, grass_shadow) =
            if !defer_shadow_pipes {
                if let Some(sun) = sun.as_ref() {
                    let (s, sc, ts, tsb, gs) = Self::build_sun_shadow_pipelines(
                        device,
                        &base_shader,
                        &shadow_bgl,
                        &sun.pass_layout,
                        &tex_layout,
                    );
                    (Some(s), Some(sc), Some(ts), Some(tsb), Some(gs))
                } else {
                    (None, None, None, None, None)
                }
            } else {
                (None, None, None, None, None)
            };
        let sky_globals = reduced.then(|| {
            let layout = Self::sky_globals_layout(device);
            let bg = Self::sky_globals_group(device, &layout, &globals_buf, &sky_view, &sky_sampler);
            (layout, bg)
        });
        let probe_samples = startup_samples(&caps);

        let mut meshes: Vec<Mesh> = build_meshes()
            .into_iter()
            .map(|verts| Mesh::upload(device, "mesh", &verts, wgpu::BufferUsages::VERTEX, Some(true)))
            .collect();
        // Built-in conservative inscribed solid boxes for software occlusion culling.
        meshes[MeshKind::Block as usize].occluder = Some((Vec3::splat(-0.5), Vec3::splat(0.5)));
        meshes[MeshKind::Ball as usize].occluder = Some((Vec3::splat(-0.265), Vec3::splat(0.265)));
        meshes[MeshKind::Cylinder as usize].occluder =
            Some((Vec3::new(-0.5, -0.34, -0.34), Vec3::new(0.5, 0.34, 0.34)));

        let instance_cap = 1024;
        let line_cap = 4096;
        let mut r = Renderer {
            pipelines: [None, None, None],
            probe_samples,
            lower_pending: None,
            lower_thread: None,
            gl_builder: None,
            device: device.clone(),
            queue: queue.clone(),
            terrain_layout: terrain_bgl,
            skin: crate::skin_gpu::SkinGpu::new(device, caps.compute()),
            gui_fog: ([0.0, 1e9, 0.0, 0.0], [0.0; 3]),
            gui_exposure: 1.0,
            gui_sun: Default::default(),
            gui_lightgrid: [0.0; 4],
            gui_sun_params: [0.0, 580.0, 0.05, 0.0],
            gui_n_lights: 0,
            postfx: crate::postfx::PostFx::new(device, queue, scene_hdr_format(&caps), scene_hdr_alpha_format(&caps), DISPLAY_FORMAT, caps.r16_float_rt),
            last_postfx: crate::postfx::PostFxParams::default(),
            defer_postfx: false,
            need_depth_after_render: true,
            batch_frame_submit: false,
            pending_cmds: Vec::new(),
            pending_cloud_slot: None,
            world_gui: [None, None, None],
            highlight: [None, None, None],
            adorn: [None, None, None],
            last_view_proj: Mat4::IDENTITY,
            glass_layout,
            material_epoch: Instant::now(),
            shadow,
            shadow_cutout,
            sun_cache,
            terrain_shadow,
            terrain_shadow_back,
            grass_shadow,
            terrain_params_buf,
            terrain_bg,
            terrain_chunks: rustc_hash::FxHashMap::default(),
            terrain_grass: rustc_hash::FxHashMap::default(),
            last_grass_shadow_cam: None,
            grass_shadow_gen: 0,
            terrain_buf_pool: Vec::new(),
            globals_buf,
            globals_bg,
            shadow_globals_bg,
            lshadow: None,
            lshadow_dummy_view,
            lshadow_sampler,
            lshadow_slots_buf,
            base_shader,
            base_shader_spec,
            base_shader_samples,
            shadow_bgl,
            lshadow_face_layout,
            lshadow_pipe,
            lshadow_cutout_pipe,
            reduced,
            caps,
            static_gen: 0,
            caster_gen: 0,
            dyn_caster_gen: 0,
            mesh_gen: 0,
            caster_flushes: 0,
            sky_globals,
            globals_layout: bgl,
            lights_buf,
            shadow_view,
            sun,
            sun_atlas_view,
            clouds: [None, None, None],
            sky_tex,
            sky_view,
            sky_base_raw: None,
            sky_gen: 0,
            sky_env_key: None,
            indoor_view,
            probe,
            probe_globals_bg,
            brdf_view,
            sky_sampler,
            lightgrid_tex,
            lightgrid_view,
            localgrid_tex,
            localgrid_view,
            lightocc_tex,
            lightocc_view,
            studs_view,
            studs_sampler,
            low_material_sampler,
            materials,
            sky_size: 0,
            meshes,
            pool: MeshPool::new(queue),
            cull_alias: HashMap::new(),
            tex_layout,
            sampler,
            textures: Vec::new(),
            pending_upload_bytes: 0,
            black_view,
            default_surface_view,
            instance_buf: Self::make_buf(
                device,
                "instances",
                instance_cap * std::mem::size_of::<InstanceRaw>(),
            ),
            instance_cap,
            static_buf: Self::make_buf(
                device,
                "static instances",
                instance_cap * std::mem::size_of::<InstanceRaw>(),
            ),
            static_cap: instance_cap,
            items: RefMap::default(),
            items_generation: 0,
            per_frame: RefSet::default(),
            dyn_occluders: RefSet::default(),
            vf: Default::default(),
            vf_tracked: HashSet::new(),
            pending_free_textures: Vec::new(),
            st: StaticLayout::default(),
            occlusion: crate::occlusion::OcclusionBuffer::new(),
            occlusion_cache_key: None,
            pending: 0,
            pending_at: None,
            last_rebuild: Instant::now(),
            last_quiet_scan: Instant::now(),
            stats: RenderStats::default(),
            line_buf: Self::make_buf(
                device,
                "lines",
                line_cap * std::mem::size_of::<LineVertex>(),
            ),
            line_cap,
            target: None,
            texture_id: None,
            scratch: FrameScratch::default(),
            last_lights_bytes: Vec::new(),
            last_lines_bytes: Vec::new(),
            last_instance_bytes: Vec::new(),
        };
        r.add_texture(device, queue, 1, 1, &[255, 255, 255, 255]);
        let one_sample_likely = rustudio_core::rustudio_settings::weak_gpu()
            || rustudio_core::rustudio_settings::performance_value("quality") == "automatic"
            || rustudio_core::rustudio_settings::performance_value("detail") == "low";
        // (not when the probe's set is the one-sample set already: OpenGL,
        // where it would be built twice)
        let prebuild_1x = !use_incremental_pipelines(&r.caps)
            && ((r.probe_samples != 1 && one_sample_likely) || cfg!(target_os = "android"));
        if prebuild_1x && std::env::var_os("RUSTUDIO_NO_PIPELINE_PREBUILD").is_none() {
            let (device, queue) = (device.clone(), queue.clone());
            let (g, t, gl, tr, reduced, caps) = (r.globals_layout.clone(), r.tex_layout.clone(), r.glass_layout.clone(), r.terrain_layout.clone(), r.reduced, r.caps.clone());
            let (tx, rx) = std::sync::mpsc::channel();
            if let Ok(handle) = std::thread::Builder::new().name("rustudio-pipelines".into()).spawn(move || {
                let _guard = crate::pipeline_cache::BuildGuard::enter();
                let _ = tx.send(ViewportPipelines::new(&device, &queue, &g, &t, &gl, &tr, 1, reduced, &caps));
            }) {
                r.lower_pending = Some((1, rx));
                r.lower_thread = Some(handle);
            }
        }
        r
    }

    /// The last frame as shown (RGBA8, top row first): width, height,
    /// pixels. Waits for the GPU; for tests.
    pub fn read_frame(&self, rs: &egui_wgpu::RenderState) -> Option<(u32, u32, Vec<u8>)> {
        let target = self.target.as_ref()?;
        let [w, h] = target.size;
        let row = (w * 4).div_ceil(256) * 256;
        let buf = rs.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("read frame"),
            size: (row * h) as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut enc = rs
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("read frame"),
            });
        enc.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture: &target.display,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &buf,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(row),
                    rows_per_image: Some(h),
                },
            },
            wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );
        rs.queue.submit([enc.finish()]);
        let slice = buf.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        rs.device.poll(wgpu::PollType::wait_indefinitely()).ok()?;
        rx.recv().ok()?.ok()?;
        let data = slice.get_mapped_range().ok()?;
        let mut out = Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            let o = (y * row) as usize;
            out.extend_from_slice(&data[o..o + (w * 4) as usize]);
        }
        drop(data);
        buf.unmap();
        Some((w, h, out))
    }

    /// Bumps whenever the static scene is rebuilt: the scene environment
    /// probe's world revision (env_probe.rs).
    pub fn static_gen(&self) -> u64 {
        self.static_gen
    }

    /// Raw RGBA16Float scene before bloom/tone, for render diagnostics.
    pub fn read_hdr(&self, rs: &egui_wgpu::RenderState) -> Option<(u32, u32, Vec<u8>)> {
        let target = self.target.as_ref()?;
        {
            if let Ok(path) = std::env::var("RUSTUDIO_DUMP_HDR") {
                if let Some((bloom_tex, bright_cap, half)) = self.postfx.bloom_dump_textures() {
                    if let Some(texture) = bright_cap {
                        if let Some((w, h, data)) = self.read_hdr_texture(rs, texture, half) {
                            let _ = std::fs::write(format!("{path}.extract-{w}x{h}"), data);
                        }
                    }
                    if let Some((w, h, data)) = self.read_hdr_texture(rs, bloom_tex, half) {
                        let _ = std::fs::write(format!("{path}.bloom-{w}x{h}"), data);
                    }
                }
                // The scene environment probe's current slot, level 0 (env_probe.rs).
                for f in 0..6 {
                    let size = [env_probe_gpu::SIZE; 2];
                    if let Some((w,h,data)) = self.read_hdr_layer(rs, &self.probe.slots[self.probe.cur], size, f) {
                        let _ = std::fs::write(format!("{path}.probe{f}-{w}x{h}"), data);
                    }
                }
            }
        }
        self.read_hdr_texture(rs, &target.hdr, target.size)
    }

    fn read_hdr_texture(&self, rs: &egui_wgpu::RenderState, texture: &wgpu::Texture, size: [u32; 2]) -> Option<(u32,u32,Vec<u8>)> {
        self.read_hdr_layer(rs, texture, size, 0)
    }

    fn read_hdr_layer(&self, rs: &egui_wgpu::RenderState, texture: &wgpu::Texture, size: [u32; 2], layer: u32) -> Option<(u32,u32,Vec<u8>)> {
        let [w, h] = size;
        let row = (w * 8).div_ceil(256) * 256;
        let buf = rs.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("read HDR"),
            size: (row * h) as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut enc = rs
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("read HDR"),
            });
        enc.copy_texture_to_buffer(
            wgpu::TexelCopyTextureInfo {
                texture,
                mip_level: 0,
                origin: wgpu::Origin3d { x: 0, y: 0, z: layer },
                aspect: wgpu::TextureAspect::All,
            },
            wgpu::TexelCopyBufferInfo {
                buffer: &buf,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(row),
                    rows_per_image: Some(h),
                },
            },
            wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );
        rs.queue.submit([enc.finish()]);
        let slice = buf.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(wgpu::MapMode::Read, move |r| {
            let _ = tx.send(r);
        });
        rs.device.poll(wgpu::PollType::wait_indefinitely()).ok()?;
        rx.recv().ok()?.ok()?;
        let data = slice.get_mapped_range().ok()?;
        let mut out = Vec::with_capacity((w * h * 8) as usize);
        for y in 0..h {
            let o = (y * row) as usize;
            out.extend_from_slice(&data[o..o + (w * 8) as usize]);
        }
        drop(data);
        buf.unmap();
        Some((w, h, out))
    }

    /// Uploads an RGBA8 (sRGB) image; returns its index for [`PartDraw::texture`].
    pub fn add_texture(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        width: u32,
        height: u32,
        rgba: &[u8],
    ) -> u32 {
        self.add_texture_emissive(device, queue, width, height, rgba, None)
    }

    /// A texture with a SurfaceAppearance emissive mask (RGBA8, its own size;
    /// read as data, not sRGB).
    pub fn add_texture_emissive(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        width: u32,
        height: u32,
        rgba: &[u8],
        mask: Option<(u32, u32, &[u8])>,
    ) -> u32 {
        self.add_texture_surface(device, queue, width, height, rgba, mask, None)
    }

    pub fn add_texture_surface(
        &mut self, device: &wgpu::Device, queue: &wgpu::Queue,
        width: u32, height: u32, rgba: &[u8],
        mask: Option<(u32, u32, &[u8])>, surface: Option<(u32, u32, &[u8])>,
    ) -> u32 {
        let (surface_view, surface_uploaded) = match surface {
            Some((sw, sh, sp))
                if sw > 0
                    && sh > 0
                    && (sw as usize)
                        .checked_mul(sh as usize)
                        .and_then(|n| n.checked_mul(4))
                        .is_some_and(|need| sp.len() >= need) =>
            {
                let surface_base_len = (sw as usize) * (sh as usize) * 4;
                let surface_full_levels = mip_levels(sw, sh);
                let surface_mips = if sp.len() == surface_base_len {
                    std::borrow::Cow::Owned(data_mip_chain(sw, sh, sp))
                } else {
                    let full_size: usize = (0..surface_full_levels)
                        .map(|level| ((sw >> level).max(1) * (sh >> level).max(1) * 4) as usize)
                        .sum();
                    if sp.len() == full_size {
                        std::borrow::Cow::Borrowed(sp)
                    } else {
                        std::borrow::Cow::Owned(data_mip_chain(sw, sh, &sp[..surface_base_len]))
                    }
                };
                let len = surface_mips.len();
                let view = device
                    .create_texture_with_data(
                        queue,
                        &wgpu::TextureDescriptor {
                            label: Some("SurfaceAppearance normal roughness metalness"),
                            size: wgpu::Extent3d { width: sw, height: sh, depth_or_array_layers: 1 },
                            mip_level_count: surface_full_levels,
                            sample_count: 1,
                            dimension: wgpu::TextureDimension::D2,
                            format: wgpu::TextureFormat::Rgba8Unorm,
                            usage: wgpu::TextureUsages::TEXTURE_BINDING,
                            view_formats: &[],
                        },
                        wgpu::util::TextureDataOrder::LayerMajor,
                        &surface_mips,
                    )
                    .create_view(&Default::default());
                (Some(view), len)
            }
            _ => (None, 0),
        };
        let mask_view = mask.and_then(|(w, h, px)| {
            let need = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
            if w == 0 || h == 0 || px.len() < need {
                return None;
            }
            Some(
                device
                    .create_texture_with_data(
                        queue,
                        &wgpu::TextureDescriptor {
                            label: Some("emissive mask"),
                            size: wgpu::Extent3d {
                                width: w,
                                height: h,
                                depth_or_array_layers: 1,
                            },
                            mip_level_count: 1,
                            sample_count: 1,
                            dimension: wgpu::TextureDimension::D2,
                            format: wgpu::TextureFormat::Rgba8Unorm,
                            usage: wgpu::TextureUsages::TEXTURE_BINDING,
                            view_formats: &[],
                        },
                        wgpu::util::TextureDataOrder::LayerMajor,
                        &px[..need],
                    )
                    .create_view(&Default::default()),
            )
        });
        let (w, h) = (width.max(1), height.max(1));
        let full_levels = mip_levels(w, h);
        let base_bytes = (w as usize).saturating_mul(h as usize).saturating_mul(4);
        let (w, h, mips, levels) = if rgba.len() == base_bytes {
            let ready = rustudio_core::texture::ready_mips(rgba);
            let mips = ready.unwrap_or_else(|| rustudio_core::texture::mip_chain(w, h, rgba));
            (w, h, std::borrow::Cow::Owned(mips), full_levels)
        } else if rgba.len() < base_bytes {
            (1u32, 1u32, std::borrow::Cow::Owned(vec![255u8, 255, 255, 255]), 1u32)
        } else {
            let full_size: usize = (0..full_levels).map(|level| {
                ((w >> level).max(1) * (h >> level).max(1) * 4) as usize
            }).sum();
            let levels = if rgba.len() == full_size { full_levels } else { 1 };
            (w, h, std::borrow::Cow::Borrowed(rgba), levels)
        };
        let tex = device.create_texture_with_data(
            queue,
            &wgpu::TextureDescriptor {
                label: Some("part texture"),
                size: wgpu::Extent3d {
                    width: w,
                    height: h,
                    depth_or_array_layers: 1,
                },
                mip_level_count: levels,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            },
            wgpu::util::TextureDataOrder::LayerMajor,
            &mips,
        );
        let uploaded = mips.len() + surface_uploaded + mask.map_or(0, |(_, _, px)| px.len());
        self.pending_upload_bytes += uploaded;
        if self.pending_upload_bytes >= 32 * 1024 * 1024 {
            queue.submit(std::iter::empty());
            if cfg!(target_os = "android") || self.caps.is_powervr() {
                let _ = device.poll(wgpu::PollType::Poll);
            } else {
                let _ = device.poll(wgpu::PollType::wait_indefinitely());
            }
            self.pending_upload_bytes = 0;
        }
        let view = tex.create_view(&Default::default());
        let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("part texture"),
            layout: &self.tex_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(
                        mask_view.as_ref().unwrap_or(&self.black_view),
                    ),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::TextureView(
                        surface_view.as_ref().unwrap_or(&self.default_surface_view),
                    ),
                },
            ],
        });
        // An EditableImage texture re-uploaded: into its old slot (the old
        // bind group and its textures are freed), not a new one.
        if let Some(i) = REUSE_TEXTURE_SLOT.with(|c| c.take()) {
            if let Some(slot) = self.textures.get_mut(i as usize) {
                *slot = bg;
                return i;
            }
        }
        self.textures.push(bg);
        (self.textures.len() - 1) as u32
    }

    #[allow(clippy::too_many_arguments)]
    fn globals_group(
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        globals: &wgpu::Buffer,
        lights: &wgpu::Buffer,
        sky: &wgpu::TextureView,
        sky_sampler: &wgpu::Sampler,
        shadow: &wgpu::TextureView,
        lightgrid: &wgpu::TextureView,
        lightocc: &wgpu::TextureView,
        localgrid: &wgpu::TextureView,
        studs: &wgpu::TextureView,
        studs_sampler: &wgpu::Sampler,
        low_material_sampler: &wgpu::Sampler,
        materials: &MaterialArrays,
        indoor: &wgpu::TextureView,
        indoor_next: &wgpu::TextureView,
        brdf: &wgpu::TextureView,
        lshadow_moments: &wgpu::TextureView,
        lshadow_sampler: &wgpu::Sampler,
        lshadow_slots: &wgpu::Buffer,
        reduced: bool,
    ) -> wgpu::BindGroup {
        use wgpu::BindingResource as B;
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("globals"),
            layout,
            entries: &reduce_bindings(reduced, vec![
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: globals.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: lights.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: B::TextureView(sky),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: B::Sampler(sky_sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: B::TextureView(shadow),
                },
                wgpu::BindGroupEntry {
                    binding: 7,
                    resource: B::TextureView(studs),
                },
                wgpu::BindGroupEntry {
                    binding: 8,
                    resource: B::Sampler(studs_sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 22,
                    resource: B::Sampler(low_material_sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 9,
                    resource: B::TextureView(&materials.albedo_view),
                },
                wgpu::BindGroupEntry {
                    binding: 10,
                    resource: B::TextureView(&materials.surface_view),
                },
                wgpu::BindGroupEntry {
                    binding: 11,
                    resource: B::TextureView(lightgrid),
                },
                wgpu::BindGroupEntry {
                    binding: 12,
                    resource: B::TextureView(lightocc),
                },
                wgpu::BindGroupEntry {
                    binding: 13,
                    resource: B::TextureView(indoor),
                },
                wgpu::BindGroupEntry {
                    binding: 21,
                    resource: B::TextureView(indoor_next),
                },
                wgpu::BindGroupEntry {
                    binding: 14,
                    resource: B::TextureView(brdf),
                },
                wgpu::BindGroupEntry {
                    binding: 15,
                    resource: B::TextureView(lshadow_moments),
                },
                wgpu::BindGroupEntry {
                    binding: 16,
                    resource: B::Sampler(lshadow_sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 17,
                    resource: lshadow_slots.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 18,
                    resource: materials.params_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry { binding: 20, resource: B::TextureView(localgrid) },
                wgpu::BindGroupEntry {
                    binding: 19,
                    resource: B::TextureView(&materials.emission_view),
                },
            ], |e| e.binding),
        })
    }

    /// Studio's split-sum environment BRDF table: PlatformContent
    /// textures/brdfLUT.dds, 256 × 256 R16G16_FLOAT (DX10 header), read by the
    /// part shaders at (roughness, N·V) as PrecomputedBRDFTexture. Without the
    /// file a 1×1 (1, 0): Fresnel F0 alone.
    fn brdf_lut_view(device: &wgpu::Device, queue: &wgpu::Queue) -> wgpu::TextureView {
        let file = rustudio_core::assets::resolve("rbxasset://textures/brdfLUT.dds", None)
            .and_then(|p| std::fs::read(p).ok());
        let parsed = file.and_then(|b| {
            if b.len() < 148 || &b[0..4] != b"DDS " || &b[84..88] != b"DX10" {
                return None;
            }
            let h = u32::from_le_bytes(b[12..16].try_into().ok()?);
            let w = u32::from_le_bytes(b[16..20].try_into().ok()?);
            let fmt = u32::from_le_bytes(b[128..132].try_into().ok()?);
            let n = (w * h * 4) as usize;
            // DXGI_FORMAT_R16G16_FLOAT = 34.
            (fmt == 34 && b.len() >= 148 + n).then(|| (w, h, b[148..148 + n].to_vec()))
        });
        // (f16 1.0 = 0x3C00)
        let (w, h, data) = parsed.unwrap_or((1, 1, vec![0x00, 0x3C, 0, 0]));
        device
            .create_texture_with_data(
                queue,
                &wgpu::TextureDescriptor {
                    label: Some("brdf lut"),
                    size: wgpu::Extent3d { width: w, height: h, depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::Rg16Float,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                },
                wgpu::util::TextureDataOrder::LayerMajor,
                &data,
            )
            .create_view(&Default::default())
    }

    /// Sets Studio's indoor environment cube (textures/sky/indoor512, faces
    /// in wgpu's cube order like `set_sky`).
    pub fn set_indoor(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, size: u32, faces: &[Vec<u8>; 6]) {
        let (_, view) = Self::cube_view(device, queue, size, faces);
        self.indoor_view = view;
        // Both probe slots start as this cube (env_probe_gpu fill_default).
        self.probe.fill_default(device, queue, &self.indoor_view, size);
        self.rebind_globals(device);
    }

    /// A cube texture from six square RGBA8 faces in wgpu's order
    /// (+X, −X, +Y, −Y, +Z, −Z). Texels stay gamma-encoded; the shader
    /// squares them as Studio does.
    fn cube_view(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        size: u32,
        faces: &[Vec<u8>; 6],
    ) -> (wgpu::Texture, wgpu::TextureView) {
        // Each face with its mip chain (layer-major): the sky's reflection
        // on rough parts reads a blurred level (shader.wgsl sky_rough).
        let data = cube_mips(size, faces);
        Self::cube_view_mipped(device, queue, size, &data)
    }

    /// A cube texture from faces already with their mip chains (cube_mips).
    fn cube_view_mipped(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        size: u32,
        data: &[u8],
    ) -> (wgpu::Texture, wgpu::TextureView) {
        let tex = device.create_texture_with_data(
            queue,
            &wgpu::TextureDescriptor {
                label: Some("sky"),
                size: wgpu::Extent3d {
                    width: size,
                    height: size,
                    depth_or_array_layers: 6,
                },
                mip_level_count: mip_levels(size, size),
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
                view_formats: &[],
            },
            wgpu::util::TextureDataOrder::LayerMajor,
            data,
        );
        let view = tex.create_view(&wgpu::TextureViewDescriptor {
            dimension: Some(wgpu::TextureViewDimension::Cube),
            ..Default::default()
        });
        (tex, view)
    }

    fn sky_globals_layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
        let frag = |binding: u32, ty: wgpu::BindingType| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty,
            count: None,
        };
        device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("sky globals"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                },
                frag(2, wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::Cube,
                    multisampled: false,
                }),
                frag(3, wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering)),
            ],
        })
    }

    fn sky_globals_group(
        device: &wgpu::Device,
        layout: &wgpu::BindGroupLayout,
        globals: &wgpu::Buffer,
        sky: &wgpu::TextureView,
        sky_sampler: &wgpu::Sampler,
    ) -> wgpu::BindGroup {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("sky globals"),
            layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: globals.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(sky) },
                wgpu::BindGroupEntry { binding: 3, resource: wgpu::BindingResource::Sampler(sky_sampler) },
            ],
        })
    }

    fn rebind_globals(&mut self, device: &wgpu::Device) {
        self.vf.globals_gen = self.vf.globals_gen.wrapping_add(1);
        if let Some((layout, bg)) = &mut self.sky_globals {
            *bg = Self::sky_globals_group(device, layout, &self.globals_buf, &self.sky_view, &self.sky_sampler);
        }
        let lshadow_view = self
            .lshadow
            .as_ref()
            .map_or(&self.lshadow_dummy_view, |ls| &ls.moments_view);
        self.globals_bg = Self::globals_group(
            device,
            &self.globals_layout,
            &self.globals_buf,
            &self.lights_buf,
            &self.sky_view,
            &self.sky_sampler,
            &self.sun_atlas_view,
            &self.lightgrid_view,
            &self.lightocc_view,
            &self.localgrid_view,
            &self.studs_view,
            &self.studs_sampler,
            &self.low_material_sampler,
            &self.materials,
            &self.probe.slot_views[self.probe.cur],
            &self.probe.slot_views[self.probe.next()],
            &self.brdf_view,
            lshadow_view,
            &self.lshadow_sampler,
            &self.lshadow_slots_buf,
            self.reduced,
        );
        self.probe_globals_bg = Self::globals_group(
            device,
            &self.globals_layout,
            &self.probe.globals_buf,
            &self.lights_buf,
            &self.sky_view,
            &self.sky_sampler,
            &self.sun_atlas_view,
            &self.lightgrid_view,
            &self.lightocc_view,
            &self.localgrid_view,
            &self.studs_view,
            &self.studs_sampler,
            &self.low_material_sampler,
            &self.materials,
            &self.probe.slot_views[self.probe.cur],
            &self.probe.slot_views[self.probe.next()],
            &self.brdf_view,
            lshadow_view,
            &self.lshadow_sampler,
            &self.lshadow_slots_buf,
            self.reduced,
        );
    }

    /// The legacy surface atlas (RGBA8, kept as data: the shader reads its
    /// grey 0.5 as "no change"), with mips averaged in linear light.
    fn studs_texture(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        w: u32,
        h: u32,
        rgba: &[u8],
    ) -> wgpu::TextureView {
        device
            .create_texture_with_data(
                queue,
                &wgpu::TextureDescriptor {
                    label: Some("studs"),
                    size: wgpu::Extent3d {
                        width: w,
                        height: h,
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: mip_levels(w, h),
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format: wgpu::TextureFormat::Rgba8Unorm,
                    usage: wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                },
                wgpu::util::TextureDataOrder::LayerMajor,
                &rustudio_core::texture::mip_chain(w, h, rgba),
            )
            .create_view(&Default::default())
    }

    /// Studio's studs.dds (PlatformContent/pc/textures): 128 px wide, four
    /// 512 px bands (studs, weld, inlet, universal), 2 × 8 studs each.
    pub fn set_studs(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        w: u32,
        h: u32,
        rgba: &[u8],
    ) {
        self.studs_view = Self::studs_texture(device, queue, w, h, rgba);
        self.rebind_globals(device);
    }

    /// Replaces one terrain chunk's triangles (none = the chunk goes).
    pub fn set_terrain_chunk(
        &mut self,
        device: &wgpu::Device,
        key: [i32; 3],
        verts: &[rustudio_core::terrain::TerrainVertex],
    ) {
        // (the sun's cascades and the lights' shadow maps hold the terrain)
        if upsert_terrain_chunk(
            device,
            &self.queue,
            &mut self.terrain_buf_pool,
            &mut self.terrain_chunks,
            key,
            verts,
            "terrain chunk",
            false,
        ) {
            self.static_gen += 1;
            self.caster_gen += 1;
        }
    }

    /// Drops every terrain chunk (another place, or no terrain).
    pub fn clear_terrain(&mut self) {
        self.terrain_chunks.clear();
        self.terrain_grass.clear();
        self.last_grass_shadow_cam = None;
        self.terrain_buf_pool.clear();
        self.static_gen += 1;
        self.caster_gen += 1;
    }

    /// Replaces one chunk's decoration grass (none = drop it).
    pub fn set_terrain_grass(
        &mut self,
        device: &wgpu::Device,
        key: [i32; 3],
        verts: &[rustudio_core::terrain::TerrainVertex],
    ) {
        if upsert_terrain_chunk(
            device,
            &self.queue,
            &mut self.terrain_buf_pool,
            &mut self.terrain_grass,
            key,
            verts,
            "terrain grass",
            true,
        ) {
            self.static_gen += 1;
            self.caster_gen += 1;
        }
    }

    pub fn set_terrain_grass_geometry(&mut self, device: &wgpu::Device, key: [i32;3], geometry: rustudio_core::terrain::GrassGeometry) {
        let total_verts: usize = geometry.cells.iter().map(|cell| cell.batch.blades.len() * 6).sum();
        let mut vertices = Vec::with_capacity(total_verts);
        let mut ranges = Vec::with_capacity(geometry.cells.len());
        for cell in geometry.cells {
            let start = vertices.len() as u32;
            let mut ordinals = Vec::with_capacity(cell.batch.blades.len());
            for (ordinal, first) in cell.batch.blades {
                ordinals.push(ordinal);
                vertices.extend_from_slice(&geometry.vertices[first..first+6]);
            }
            ranges.push(GrassRange {start, ordinals, allocated:cell.batch.allocated, near:cell.near, lo:cell.lo, hi:cell.hi});
        }
        if ranges.is_empty() { vertices = geometry.vertices; }
        self.set_terrain_grass(device, key, &vertices);
        if let Some(chunk) = self.terrain_grass.get_mut(&key) {chunk.grass_ranges = ranges;}
    }

    /// Triangles in the drawn terrain chunks.
    pub fn terrain_triangles(&self) -> usize {
        self.terrain_chunks.values().map(|c| c.count as usize / 3).sum()
    }

    /// The terrain shader's per-palette parameters (4 vec4s per entry, see
    /// shader.wgsl TerrainParams).
    pub fn set_terrain_params(&self, queue: &wgpu::Queue, params: &[[f32; 4]]) {
        let n = params.len().min(TERRAIN_PALETTE * 4);
        queue.write_buffer(&self.terrain_params_buf, 0, bytemuck::cast_slice(&params[..n]));
    }

    /// The texture array layer of a material pack, uploading it (and
    /// growing the arrays) the first time. -1 while its maps are not in
    /// memory (released after another renderer's upload): they are asked
    /// for, and `matpack::generation` changes when they are back.
    pub fn material_layer(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        maps: &std::sync::Arc<crate::matpack::Maps>,
    ) -> i32 {
        if let Some(l) = self.materials.layers.get(&maps.pack) {
            return *l as i32;
        }
        let Some(pixels) = maps.pixels() else {
            crate::matpack::request_pixels(maps);
            return -1;
        };
        let layer = self.materials.cpu.len() as u32;
        self.materials.cpu.push(maps.clone());
        self.materials.layers.insert(maps.pack, layer);
        if layer >= self.materials.capacity || self.materials.size != crate::matpack::LAYER_SIZE {
            let needed = (layer + 1).max(4);
            let cap = if needed <= 16 {
                needed.next_power_of_two()
            } else {
                needed.div_ceil(8) * 8
            };
            let params = std::mem::take(&mut self.materials.params);
            let mut grown = MaterialArrays::with_params(device, queue, crate::matpack::LAYER_SIZE, cap, self.materials.max_param_layers, params);
            grown.layers = std::mem::take(&mut self.materials.layers);
            grown.cpu = std::mem::take(&mut self.materials.cpu);
            // The layers already there are copied on the GPU (their maps
            // are no longer in memory).
            grown.copy_layers(device, queue, &self.materials, layer);
            self.materials = grown;
            self.rebind_globals(device);
        }
        self.materials.upload(queue, layer, &pixels);
        // On the GPU now: the 14 MB of maps go (see matpack::Maps).
        maps.release_pixels();
        layer as i32
    }

    /// Studio's material constants for the parts drawn with material layer
    /// `layer` (see `MaterialArrays`): written when they change.
    pub fn set_material_params(&mut self, queue: &wgpu::Queue, layer: i32, p: [[f32; 4]; 2]) {
        let Ok(l) = usize::try_from(layer) else {
            return;
        };
        if l >= self.materials.max_param_layers { return; }
        let mut full = [p[0], p[1], [1.0, 1.0, 1.0, 0.0], [0.0; 4], [1.0, 1.0, 1.0, 0.0]];
        full[1][2] = 4.0;
        full[1][3] = 1.0;
        if let Some(c) = self.materials.cpu.get(l).and_then(|m| crate::matpack::full_consts(m.pack)) {
            full[1][2] = c[0];
            full[1][3] = c[16];
            full[2] = [c[6], c[7], c[8], c[17]];
            full[3] = [c[9], c[10], c[11], c[18]];
            full[4] = [c[13], c[14], c[15], c[19]];
        }
        if self.materials.params[l * 5..l * 5 + 5] == full { return; }
        self.materials.params[l * 5..l * 5 + 5].copy_from_slice(&full);
        queue.write_buffer(&self.materials.params_buf, (l * 5 * 16) as u64, bytemuck::cast_slice(&full));
    }

    /// Sets the skybox: six square RGBA8 faces of `size` in wgpu's cube
    /// order (+X, −X, +Y, −Y, +Z, −Z). `size` 0 = no skybox.
    /// `mipped`: the six faces with their mip chains, layer-major (cube_mips).
    pub fn set_sky(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        size: u32,
        mipped: Option<&[u8]>,
    ) {
        self.sky_gen = self.sky_gen.wrapping_add(1);
        self.sky_env_key = None;
        self.sky_base_raw = None;
        match mipped {
            Some(f) if size > 0 => {
                let (tex, view) = Self::cube_view_mipped(device, queue, size, f);
                self.sky_tex = tex;
                self.sky_view = view;
                self.sky_size = size;
                let pre = rustudio_core::mech::ENV_PREFILTER_SIZE;
                if size >= pre * 2 {
                    let levels = mip_levels(size, size) as usize;
                    let base = (size / pre).trailing_zeros() as usize;
                    let w = (size >> base) as usize;
                    let face_len: usize = (0..levels).map(|l| ((size >> l).max(1) as usize).pow(2) * 4).sum();
                    let base_off: usize = (0..base).map(|l| ((size >> l).max(1) as usize).pow(2) * 4).sum();
                    let bytes = w * w * 4;
                    // (a face size that isn't 128 x a power of two has no
                    // 128px level: no prefiltered environment for it)
                    if w == pre as usize && f.len() >= 6 * face_len {
                        let mut raw = Vec::with_capacity(6 * bytes);
                        for face in 0..6 {
                            let o = face * face_len + base_off;
                            raw.extend_from_slice(&f[o..o + bytes]);
                        }
                        self.sky_base_raw = Some(raw);
                    }
                }
            }
            _ => self.sky_size = 0,
        }
        self.rebind_globals(device);
    }

    /// Keeps mips `base..levels` of `sky_tex` matching Studio's
    /// `PrefilteredEnvTexture` when an Atmosphere is active: evaluates
    /// `AdvSkyLinearEnvFS` (sky + haze + sun glare) at 128px, then builds
    /// the filtered mip levels.
    fn update_sky_env(&mut self, queue: &wgpu::Queue, globals: &mut Globals) {
        let pre = rustudio_core::mech::ENV_PREFILTER_SIZE;
        let active = globals.atmos[3] > 0.5 && globals.params[3] > 0.5 && self.sky_size >= pre * 2;
        if active {
            let Some(base_raw) = self.sky_base_raw.as_deref() else {
                globals.atmos_glare[3] = 0.0;
                return;
            };
            let key = SkyEnvKey::from_globals(self.sky_gen, globals);
            if self.sky_env_key != Some(key) {
                let base = (self.sky_size / pre).trailing_zeros();
                let mips = prefilter_env_mips(base_raw, pre, Some(globals));
                for (i, (w, bytes)) in mips.into_iter().enumerate() {
                    queue.write_texture(
                        wgpu::TexelCopyTextureInfo {
                            texture: &self.sky_tex,
                            mip_level: base + i as u32,
                            origin: wgpu::Origin3d::ZERO,
                            aspect: wgpu::TextureAspect::All,
                        },
                        &bytes,
                        wgpu::TexelCopyBufferLayout {
                            offset: 0,
                            bytes_per_row: Some(w * 4),
                            rows_per_image: Some(w),
                        },
                        wgpu::Extent3d {
                            width: w,
                            height: w,
                            depth_or_array_layers: 6,
                        },
                    );
                }
                self.sky_env_key = Some(key);
            }
            globals.atmos_glare[3] = 1.0;
        } else {
            globals.atmos_glare[3] = 0.0;
            if self.sky_env_key.take().is_some() {
                if let Some(base_raw) = self.sky_base_raw.as_deref() {
                    let base = (self.sky_size / pre).trailing_zeros();
                    let mips = prefilter_env_mips(base_raw, pre, None);
                    for (i, (w, bytes)) in mips.into_iter().enumerate() {
                        queue.write_texture(
                            wgpu::TexelCopyTextureInfo {
                                texture: &self.sky_tex,
                                mip_level: base + i as u32,
                                origin: wgpu::Origin3d::ZERO,
                                aspect: wgpu::TextureAspect::All,
                            },
                            &bytes,
                            wgpu::TexelCopyBufferLayout {
                                offset: 0,
                                bytes_per_row: Some(w * 4),
                                rows_per_image: Some(w),
                            },
                            wgpu::Extent3d {
                                width: w,
                                height: w,
                                depth_or_array_layers: 6,
                            },
                        );
                    }
                }
            }
        }
    }

    /// Uploads the light grid (lightgrid.rs: skylight and sun bytes, X, then Z, then Y).
    pub fn set_lightgrid(&mut self, queue: &wgpu::Queue, data: &[u8]) {
        let [nx, ny, nz] = crate::lightgrid::dims().map(|n| n as u32);
        if data.len() != (2 * nx * ny * nz) as usize {
            return;
        }
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &self.lightgrid_tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            data,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(2 * nx),
                rows_per_image: Some(nz),
            },
            wgpu::Extent3d {
                width: nx,
                height: nz,
                depth_or_array_layers: ny,
            },
        );
    }

    /// Uploads the voxels `lo..=hi` of the light grid from the whole grid's
    /// bytes `data` (as `set_lightgrid` takes them).
    ///
    /// Tightly packs sub-boxes before `queue.write_texture` so small character
    /// updates upload a few KB instead of staging multi-MB strided slices
    /// (which also avoids slow GLES `GL_UNPACK_ROW_LENGTH` CPU repacking on PowerVR).
    pub fn set_lightgrid_region(&mut self, queue: &wgpu::Queue, data: &[u8], lo: [usize; 3], hi: [usize; 3]) {
        let [nx, ny, nz] = crate::lightgrid::dims().map(|n| n as u32);
        if data.len() != (2 * nx * ny * nz) as usize || (0..3).any(|k| lo[k] > hi[k]) {
            return;
        }
        let size = [0, 1, 2].map(|k| (hi[k] - lo[k] + 1) as u32);
        let dst = wgpu::TexelCopyTextureInfo {
            texture: &self.lightgrid_tex,
            mip_level: 0,
            origin: wgpu::Origin3d { x: lo[0] as u32, y: lo[2] as u32, z: lo[1] as u32 },
            aspect: wgpu::TextureAspect::All,
        };
        let extent = wgpu::Extent3d { width: size[0], height: size[2], depth_or_array_layers: size[1] };
        // Full-layer slice: already contiguous in `data`, zero copy needed.
        if size[0] == nx && size[2] == nz {
            let start = 2 * lo[1] * nz as usize * nx as usize;
            let len = 2 * size[1] as usize * nz as usize * nx as usize;
            queue.write_texture(
                dst,
                &data[start..start + len],
                wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(2 * nx), rows_per_image: Some(nz) },
                extent,
            );
            return;
        }
        let row_bytes = 2 * size[0] as usize;
        let total_bytes = row_bytes * size[2] as usize * size[1] as usize;
        let buf = &mut self.scratch.lightgrid_sub;
        buf.clear();
        buf.reserve(total_bytes);
        let nx_u = nx as usize;
        let nz_u = nz as usize;
        for y in lo[1]..=hi[1] {
            for z in lo[2]..=hi[2] {
                let row_start = 2 * ((y * nz_u + z) * nx_u + lo[0]);
                buf.extend_from_slice(&data[row_start..row_start + row_bytes]);
            }
        }
        queue.write_texture(
            dst,
            buf,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(2 * size[0]), rows_per_image: Some(size[2]) },
            extent,
        );
    }

    pub fn set_localgrid(&mut self, queue: &wgpu::Queue, data: &[u8]) {
        let [nx, ny, nz] = crate::lightgrid::dims().map(|n| n as u32);
        if data.len() != (nx * ny * nz * 4) as usize { return; }
        queue.write_texture(wgpu::TexelCopyTextureInfo {
            texture: &self.localgrid_tex, mip_level: 0, origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        }, data, wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(nx * 4), rows_per_image: Some(nz) },
        wgpu::Extent3d { width: nx, height: nz, depth_or_array_layers: ny });
    }

    /// Uploads part of the local light channel (lightgrid::LocalPatch).
    pub fn set_localgrid_region(&mut self, queue: &wgpu::Queue, p: &crate::lightgrid::LocalPatch) {
        let size = [0, 1, 2].map(|k| (p.hi[k] - p.lo[k] + 1) as u32);
        if p.data.len() != (size[0] * size[1] * size[2] * 4) as usize { return; }
        queue.write_texture(wgpu::TexelCopyTextureInfo {
            texture: &self.localgrid_tex, mip_level: 0,
            origin: wgpu::Origin3d { x: p.lo[0] as u32, y: p.lo[2] as u32, z: p.lo[1] as u32 },
            aspect: wgpu::TextureAspect::All,
        }, &p.data, wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(size[0] * 4), rows_per_image: Some(size[2]) },
        wgpu::Extent3d { width: size[0], height: size[2], depth_or_array_layers: size[1] });
    }

    /// Uploads the parts' light occupancy (lightocc.rs: X, then Y, then Z).
    pub fn set_lightocc(&mut self, queue: &wgpu::Queue, data: &[u8]) {
        let [nx, ny, nz] = crate::lightocc::dims().map(|n| n as u32);
        if data.len() != (nx * ny * nz) as usize {
            return;
        }
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &self.lightocc_tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            data,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(nx),
                rows_per_image: Some(ny),
            },
            wgpu::Extent3d {
                width: nx,
                height: ny,
                depth_or_array_layers: nz,
            },
        );
    }

    fn make_buf(device: &wgpu::Device, label: &str, size: usize) -> wgpu::Buffer {
        device.create_buffer(&wgpu::BufferDescriptor {
            label: Some(label),
            size: size.max(64) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        })
    }

    fn pipelines(&self, samples: u32) -> &ViewportPipelines {
        self.pipelines[sample_slot(samples)].as_ref().expect("viewport pipelines made by ensure_pipelines")
    }

    /// Returns `true` while viewport pipelines are compiling (background worker
    /// or incremental GLES chunked builder).
    pub fn pipelines_compiling(&self) -> bool {
        self.lower_pending.is_some() || self.gl_builder.is_some()
    }

    /// Returns `Some((done, total))` while the incremental GLES pipeline builder
    /// is active, or `None` when idle/complete.
    pub fn pipelines_progress(&self) -> Option<(usize, usize)> {
        self.gl_builder.as_ref().map(|b| (b.step_idx, b.steps.len()))
    }

    /// Advances incremental GLES pipeline compilation by one frame budget
    /// (shader module in step 0, then 1-2 pipelines or up to 25 ms per call).
    /// No-op on non-GLES backends or once the startup pipeline set is built.
    pub fn tick_pipeline_warmup(&mut self, device: &wgpu::Device) {
        if !use_incremental_pipelines(&self.caps) {
            return;
        }
        if self.gl_builder.is_none() {
            let samples = self.probe_samples;
            if self.pipelines[sample_slot(samples)].is_some() {
                return;
            }
            let precompiled = (samples == self.base_shader_samples)
                .then(|| (self.base_shader_spec.clone(), self.base_shader.clone()));
            self.gl_builder = Some(GlPipelineBuilder::new(
                self.globals_layout.clone(),
                self.tex_layout.clone(),
                self.glass_layout.clone(),
                self.terrain_layout.clone(),
                self.queue.clone(),
                samples,
                self.reduced,
                self.caps.clone(),
                precompiled,
            ));
        }
        let _ = self.step_gl_builder(device);
    }

    fn step_gl_builder(&mut self, device: &wgpu::Device) -> bool {
        let (max_pipelines_per_frame, frame_budget) = if self.caps.is_powervr() {
            (1usize, std::time::Duration::from_millis(12))
        } else if cfg!(target_os = "android") {
            (4usize, std::time::Duration::from_millis(25))
        } else {
            (2usize, std::time::Duration::from_millis(25))
        };
        let done = match self.gl_builder.as_mut() {
            Some(b) => b.step_chunk(device, max_pipelines_per_frame, frame_budget),
            None => return false,
        };
        if done {
            if let Some(b) = self.gl_builder.take() {
                let samples = b.samples;
                let elapsed_ms = b.started_at.elapsed().as_millis();
                let made = b.finish();
                if rustudio_core::load_trace::startup_trace() {
                    eprintln!("[startup] viewport pipelines for {samples} sample(s) a pixel built incrementally in {elapsed_ms} ms");
                }
                self.pipelines[sample_slot(samples)] = Some(made);
            }
            true
        } else {
            false
        }
    }

    /// The viewport's passes for `samples` a pixel, built on first use.
    /// On Android, never blocks the main UI thread (prevents ANR / SIGKILL during cold shader compile).
    fn ensure_pipelines(&mut self, rs: &egui_wgpu::RenderState, samples: u32) -> bool {
        let slot = sample_slot(samples);
        if self.pipelines[slot].is_some() {
            return true;
        }
        if use_incremental_pipelines(&self.caps) {
            if self.gl_builder.as_ref().map_or(true, |b| b.samples != samples) {
                let precompiled = (samples == self.base_shader_samples)
                    .then(|| (self.base_shader_spec.clone(), self.base_shader.clone()));
                self.gl_builder = Some(GlPipelineBuilder::new(
                    self.globals_layout.clone(),
                    self.tex_layout.clone(),
                    self.glass_layout.clone(),
                    self.terrain_layout.clone(),
                    rs.queue.clone(),
                    samples,
                    self.reduced,
                    self.caps.clone(),
                    precompiled,
                ));
            }
            return self.step_gl_builder(&rs.device);
        }
        if let Some((pending_samples, rx)) = self.lower_pending.as_ref() {
            let pending_samples = *pending_samples;
            if cfg!(target_os = "android") {
                match rx.try_recv() {
                    Ok(p) => {
                        self.lower_pending = None;
                        if let Some(t) = self.lower_thread.take() {
                            let _ = t.join();
                        }
                        self.pipelines[sample_slot(pending_samples)] = Some(p);
                        if pending_samples == samples {
                            return true;
                        }
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => {
                        return false;
                    }
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        self.lower_pending = None;
                        if let Some(t) = self.lower_thread.take() {
                            let _ = t.join();
                        }
                    }
                }
            } else if pending_samples == samples {
                let (_, rx) = self.lower_pending.take().unwrap();
                let _p = rustudio_core::bench::scope("r_pipelines_wait");
                let got = rx.recv().ok();
                if let Some(t) = self.lower_thread.take() {
                    let _ = t.join();
                }
                if let Some(p) = got {
                    self.pipelines[slot] = Some(p);
                    return true;
                }
            }
        }
        if self.pipelines[slot].is_none()
            && self.lower_pending.is_none()
            && cfg!(target_os = "android")
            && !use_incremental_pipelines(&self.caps)
        {
            let (device, queue) = (rs.device.clone(), rs.queue.clone());
            let (g, t, gl, tr, reduced, caps) = (
                self.globals_layout.clone(),
                self.tex_layout.clone(),
                self.glass_layout.clone(),
                self.terrain_layout.clone(),
                self.reduced,
                self.caps.clone(),
            );
            let (tx, rx) = std::sync::mpsc::channel();
            if let Ok(handle) = std::thread::Builder::new()
                .name("rustudio-pipelines".into())
                .spawn(move || {
                    let _guard = crate::pipeline_cache::BuildGuard::enter();
                    let _ = tx.send(ViewportPipelines::new(&device, &queue, &g, &t, &gl, &tr, samples, reduced, &caps));
                })
            {
                self.lower_pending = Some((samples, rx));
                self.lower_thread = Some(handle);
                return false;
            }
        }
        if self.pipelines[slot].is_none() {
            let t0 = Instant::now();
            let made = ViewportPipelines::new(
                &rs.device, &rs.queue, &self.globals_layout, &self.tex_layout, &self.glass_layout,
                &self.terrain_layout, samples, self.reduced, &self.caps,
            );
            if rustudio_core::load_trace::startup_trace() {
                eprintln!("[startup] viewport pipelines for {samples} sample(s) a pixel built in {} ms", t0.elapsed().as_millis());
            }
            self.pipelines[slot] = Some(made);
        }
        true
    }

    fn build_light_shadow_pipelines(
        device: &wgpu::Device,
        shader: &wgpu::ShaderModule,
        shadow_bgl: &wgpu::BindGroupLayout,
        lshadow_face_layout: &wgpu::BindGroupLayout,
        tex_layout: &wgpu::BindGroupLayout,
        lshadow_format: wgpu::TextureFormat,
    ) -> (wgpu::RenderPipeline, wgpu::RenderPipeline) {
        use wgpu::CompareFunction as C;
        use wgpu::PrimitiveTopology as T;
        let vertex_layout = wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<Vertex>() as u64,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3, 8 => Float32x2, 12 => Float32x4, 11 => Float32x4],
        };
        let instance_layout = wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<InstanceRaw>() as u64,
            step_mode: wgpu::VertexStepMode::Instance,
            attributes: &wgpu::vertex_attr_array![2 => Float32x4, 3 => Float32x4, 4 => Float32x4, 5 => Float32x4, 6 => Float32x4, 7 => Float32x4, 9 => Float32x4, 10 => Float32x4, 13 => Float32x4],
        };
        let lshadow_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("light shadow"),
            bind_group_layouts: &[Some(shadow_bgl), Some(lshadow_face_layout)],
            immediate_size: 0,
        });
        let lshadow_pipe = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("light shadow"),
            layout: Some(&lshadow_layout),
            vertex: wgpu::VertexState {
                module: shader,
                entry_point: Some("vs_light_shadow"),
                compilation_options: Default::default(),
                buffers: &[Some(vertex_layout.clone()), Some(instance_layout.clone())],
            },
            primitive: wgpu::PrimitiveState {
                topology: T::TriangleList,
                cull_mode: None,
                ..Default::default()
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH_FORMAT,
                depth_write_enabled: Some(true),
                depth_compare: Some(C::LessEqual),
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: shader,
                entry_point: Some("fs_light_shadow"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: lshadow_format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: crate::pipeline_cache::current(),
        });
        let lshadow_cutout_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("light shadow cutout"),
            bind_group_layouts: &[Some(shadow_bgl), Some(lshadow_face_layout), Some(tex_layout)],
            immediate_size: 0,
        });
        let lshadow_cutout_pipe = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("light shadow cutout"),
            layout: Some(&lshadow_cutout_layout),
            vertex: wgpu::VertexState {
                module: shader,
                entry_point: Some("vs_light_shadow_cutout"),
                compilation_options: Default::default(),
                buffers: &[Some(vertex_layout), Some(instance_layout)],
            },
            primitive: wgpu::PrimitiveState {
                topology: T::TriangleList,
                cull_mode: None,
                ..Default::default()
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH_FORMAT,
                depth_write_enabled: Some(true),
                depth_compare: Some(C::LessEqual),
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: shader,
                entry_point: Some("fs_light_shadow_cutout"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: lshadow_format,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview_mask: None,
            cache: crate::pipeline_cache::current(),
        });
        (lshadow_pipe, lshadow_cutout_pipe)
    }

    fn build_sun_shadow_pipelines(
        device: &wgpu::Device,
        shader: &wgpu::ShaderModule,
        shadow_bgl: &wgpu::BindGroupLayout,
        sun_pass_layout: &wgpu::BindGroupLayout,
        tex_layout: &wgpu::BindGroupLayout,
    ) -> (
        wgpu::RenderPipeline,
        wgpu::RenderPipeline,
        wgpu::RenderPipeline,
        wgpu::RenderPipeline,
        wgpu::RenderPipeline,
    ) {
        use wgpu::CompareFunction as C;
        use wgpu::PrimitiveTopology as T;
        let vertex_layout = wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<Vertex>() as u64,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3, 8 => Float32x2, 12 => Float32x4, 11 => Float32x4],
        };
        let instance_layout = wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<InstanceRaw>() as u64,
            step_mode: wgpu::VertexStepMode::Instance,
            attributes: &wgpu::vertex_attr_array![2 => Float32x4, 3 => Float32x4, 4 => Float32x4, 5 => Float32x4, 6 => Float32x4, 7 => Float32x4, 9 => Float32x4, 10 => Float32x4, 13 => Float32x4],
        };
        let terrain_vertex_layout = wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<rustudio_core::terrain::TerrainVertex>() as u64,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &wgpu::vertex_attr_array![0 => Float32x3, 1 => Snorm8x4, 2 => Uint8x4, 3 => Uint8x4, 4 => Uint8x4, 5 => Float32x4],
        };
        let shadow_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("shadow"),
            bind_group_layouts: &[Some(shadow_bgl), Some(sun_pass_layout)],
            immediate_size: 0,
        });
        let shadow = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("shadow"),
            layout: Some(&shadow_layout),
            vertex: wgpu::VertexState {
                module: shader,
                entry_point: Some("vs_shadow"),
                compilation_options: Default::default(),
                buffers: &[Some(vertex_layout.clone()), Some(instance_layout.clone())],
            },
            primitive: wgpu::PrimitiveState {
                topology: T::TriangleList,
                cull_mode: None,
                ..Default::default()
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH_FORMAT,
                depth_write_enabled: Some(true),
                depth_compare: Some(C::LessEqual),
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: Default::default(),
            fragment: None,
            multiview_mask: None,
            cache: crate::pipeline_cache::current(),
        });
        let shadow_cutout_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("shadow cutout"),
            bind_group_layouts: &[Some(shadow_bgl), Some(sun_pass_layout), Some(tex_layout)],
            immediate_size: 0,
        });
        let shadow_cutout = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("shadow cutout"),
            layout: Some(&shadow_cutout_layout),
            vertex: wgpu::VertexState {
                module: shader,
                entry_point: Some("vs_shadow_cutout"),
                compilation_options: Default::default(),
                buffers: &[Some(vertex_layout), Some(instance_layout)],
            },
            primitive: wgpu::PrimitiveState {
                topology: T::TriangleList,
                cull_mode: None,
                ..Default::default()
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH_FORMAT,
                depth_write_enabled: Some(true),
                depth_compare: Some(C::LessEqual),
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: shader,
                entry_point: Some("fs_shadow_cutout"),
                compilation_options: Default::default(),
                targets: &[],
            }),
            multiview_mask: None,
            cache: crate::pipeline_cache::current(),
        });
        let solid_shadow_layout = wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<rustudio_core::terrain::TerrainVertex>() as u64,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &wgpu::vertex_attr_array![0 => Float32x3],
        };
        let terrain_shadow = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("terrain shadow"),
            layout: Some(&shadow_layout),
            vertex: wgpu::VertexState {
                module: shader,
                entry_point: Some("vs_terrain_solid_shadow"),
                compilation_options: Default::default(),
                buffers: &[Some(solid_shadow_layout.clone())],
            },
            primitive: wgpu::PrimitiveState {
                topology: T::TriangleList,
                cull_mode: None,
                ..Default::default()
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH_FORMAT,
                depth_write_enabled: Some(true),
                depth_compare: Some(C::LessEqual),
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: Default::default(),
            fragment: None,
            multiview_mask: None,
            cache: crate::pipeline_cache::current(),
        });
        let terrain_shadow_back = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("terrain shadow back"),
            layout: Some(&shadow_layout),
            vertex: wgpu::VertexState {
                module: shader,
                entry_point: Some("vs_terrain_solid_shadow"),
                compilation_options: Default::default(),
                buffers: &[Some(solid_shadow_layout)],
            },
            primitive: wgpu::PrimitiveState {
                topology: T::TriangleList,
                cull_mode: Some(wgpu::Face::Back),
                ..Default::default()
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH_FORMAT,
                depth_write_enabled: Some(true),
                depth_compare: Some(C::LessEqual),
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: Default::default(),
            fragment: None,
            multiview_mask: None,
            cache: crate::pipeline_cache::current(),
        });
        let grass_shadow = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("grass shadow"),
            layout: Some(&shadow_layout),
            vertex: wgpu::VertexState {
                module: shader,
                entry_point: Some("vs_terrain_shadow"),
                compilation_options: Default::default(),
                buffers: &[Some(terrain_vertex_layout)],
            },
            primitive: wgpu::PrimitiveState {
                topology: T::TriangleList,
                cull_mode: Some(wgpu::Face::Back),
                ..Default::default()
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH_FORMAT,
                depth_write_enabled: Some(true),
                depth_compare: Some(C::LessEqual),
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: Default::default(),
            fragment: None,
            multiview_mask: None,
            cache: crate::pipeline_cache::current(),
        });
        (shadow, shadow_cutout, terrain_shadow, terrain_shadow_back, grass_shadow)
    }

    fn ensure_sun_shadow_pipelines(&mut self) {
        if self.shadow.is_some() {
            return;
        }
        let Some(sun) = self.sun.as_ref() else {
            return;
        };
        let (s, sc, ts, tsb, gs) = Self::build_sun_shadow_pipelines(
            &self.device,
            &self.base_shader,
            &self.shadow_bgl,
            &sun.pass_layout,
            &self.tex_layout,
        );
        self.shadow = Some(s);
        self.shadow_cutout = Some(sc);
        self.terrain_shadow = Some(ts);
        self.terrain_shadow_back = Some(tsb);
        self.grass_shadow = Some(gs);
    }

    fn ensure_light_shadow_pipelines(&mut self) {
        if self.lshadow_pipe.is_some() {
            return;
        }
        let lshadow_format = LightShadows::format(&self.caps);
        let (p, pc) = Self::build_light_shadow_pipelines(
            &self.device,
            &self.base_shader,
            &self.shadow_bgl,
            &self.lshadow_face_layout,
            &self.tex_layout,
            lshadow_format,
        );
        self.lshadow_pipe = Some(p);
        self.lshadow_cutout_pipe = Some(pc);
    }

    fn ensure_target(&mut self, rs: &egui_wgpu::RenderState, size: [u32; 2], samples: u32) -> bool {
        if self.target.as_ref().is_some_and(|t| t.size == size && t.samples == samples) {
            return self.ensure_pipelines(rs, samples);
        }
        if !self.ensure_pipelines(rs, samples) {
            return false;
        }
        if self.try_make_target(rs, size, samples) {
            return true;
        }
        if samples > 1 {
            self.target = None;
            if self.ensure_pipelines(rs, 1) && self.try_make_target(rs, size, 1) {
                return true;
            }
        }
        self.target.is_some()
    }

    fn try_make_target(&mut self, rs: &egui_wgpu::RenderState, size: [u32; 2], samples: u32) -> bool {
        let device = &rs.device;
        let viewport = self.pipelines(samples);
        let oom_scope = device.push_error_scope(wgpu::ErrorFilter::OutOfMemory);
        let val_scope = device.push_error_scope(wgpu::ErrorFilter::Validation);
        let tex =
            |label: &str, format: wgpu::TextureFormat, samples: u32, usage: wgpu::TextureUsages| {
                device.create_texture(&wgpu::TextureDescriptor {
                    label: Some(label),
                    size: wgpu::Extent3d {
                        width: size[0],
                        height: size[1],
                        depth_or_array_layers: 1,
                    },
                    mip_level_count: 1,
                    sample_count: samples,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage,
                    view_formats: &[],
                })
            };
        let hdr_format = scene_hdr_format(&self.caps);
        let hdr = tex(
            "viewport-hdr",
            hdr_format,
            1,
            wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
        );
        let hdr_view = hdr.create_view(&Default::default());
        let msaa_view = if samples == 1 {
            hdr_view.clone()
        } else {
            tex("viewport-msaa", hdr_format, samples,
                wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING)
                .create_view(&Default::default())
        };
        let see_view = tex("viewport-see-through", scene_hdr_alpha_format(&self.caps), samples,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING).create_view(&Default::default());
        let see_encode_bg = viewport.see.bind(device, &msaa_view);
        let see_decode_bg = viewport.see.bind(device, &see_view);
        let depth = tex(
            "viewport-depth",
            DEPTH_FORMAT,
            samples,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        );
        let scene_copy = tex(
            "viewport-scene-copy",
            hdr_format,
            1,
            wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        );
        let depth_view = depth.create_view(&Default::default());
        let water_depth = tex("water surface depth", DEPTH_FORMAT, samples,
            wgpu::TextureUsages::RENDER_ATTACHMENT).create_view(&Default::default());
        let water_bg = viewport.water.bind(device, &scene_copy.create_view(&Default::default()), &depth_view);
        let (depth_format, ao_format) = post_float_formats(&self.caps);
        let glass_depth = tex("glass depth snapshot", depth_format, 1,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING).create_view(&Default::default());
        let glass_bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("glass scene snapshot"), layout: &self.glass_layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&scene_copy.create_view(&Default::default())) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&glass_depth) },
            ],
        });
        let half = if self.caps.is_powervr() {
            [1, 1]
        } else if cfg!(target_os = "android") {
            [size[0].div_ceil(4).max(1), size[1].div_ceil(4).max(1)]
        } else {
            [size[0].div_ceil(2).max(1), size[1].div_ceil(2).max(1)]
        };
        let half_float = |label: &str, format: wgpu::TextureFormat| {
            device
                .create_texture(&wgpu::TextureDescriptor {
                    label: Some(label),
                    size: wgpu::Extent3d { width: half[0], height: half[1], depth_or_array_layers: 1 },
                    mip_level_count: 1,
                    sample_count: 1,
                    dimension: wgpu::TextureDimension::D2,
                    format,
                    usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                    view_formats: &[],
                })
                .create_view(&Default::default())
        };
        let ssao_depth_view = half_float("ssao depth", depth_format);
        let ssao_views = [
            half_float("ssao a", ao_format),
            half_float("ssao b", ao_format),
        ];
        let ssao_bg = |label: &str, input: &wgpu::TextureView| {
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some(label),
                layout: &viewport.ssao_layout,
                entries: &[
                    wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&depth_view) },
                    wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(input) },
                    wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::TextureView(&scene_copy.create_view(&Default::default())) },
                ],
            })
        };
        let ssao_bgs = [
            ssao_bg("ssao down", &ssao_views[1]),
            ssao_bg("ssao", &ssao_depth_view),
            ssao_bg("ssao blur across", &ssao_views[0]),
            ssao_bg("ssao blur down", &ssao_views[1]),
        ];
        let display = tex(
            "viewport",
            DISPLAY_FORMAT,
            1,
            wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
        );
        let display_view = display.create_view(&Default::default());
        let val_err = crate::gpu_caps::pop_error_scope(val_scope);
        let oom_err = crate::gpu_caps::pop_error_scope(oom_scope);
        if let Some(err) = oom_err {
            crate::gpu_health::record_uncaptured(&err);
            return false;
        }
        if let Some(err) = val_err {
            log::warn!(target: "rustudio::gpu", "viewport target creation failed ({samples}x {}x{}): {err}", size[0], size[1]);
            return false;
        }
        self.postfx.rebuild_targets(device, size, samples, &hdr_view, &depth_view);
        let mut egui_renderer = rs.renderer.write();
        match self.texture_id {
            Some(id) => egui_renderer.update_egui_texture_from_wgpu_texture(
                device,
                &display_view,
                wgpu::FilterMode::Linear,
                id,
            ),
            None => {
                self.texture_id = Some(egui_renderer.register_native_texture(
                    device,
                    &display_view,
                    wgpu::FilterMode::Linear,
                ))
            }
        }
        self.target = Some(Target {
            samples,
            size,
            msaa: msaa_view,
            see: see_view,
            see_encode_bg,
            see_decode_bg,
            depth: depth_view,
            hdr,
            hdr_view,
            scene_copy,
            water_bg,
            water_depth,
            glass_bg,
            glass_depth,
            ssao_depth_view,
            ssao_views,
            ssao_bgs,
            display,
            display_view,
        });
        true
    }

    /// World GUIs and effects enter the HDR scene before bloom, DoF and
    /// colour correction (UILitFogFS / ParticleCustomFS). AlwaysOnTop and
    /// screen GUIs are composed separately by egui.
    pub fn draw_world_gui(
        &mut self,
        rs: &egui_wgpu::RenderState,
        font_texture_update: (u64, Option<[u32; 4]>),
        batches: &[crate::world_gui::GuiBatch],
        fx: Option<&crate::world_gui::FxFrame>,
        tone_curve: Option<[f32; 5]>,
    ) {
        let has_fx = fx.is_some_and(|f| !f.draws.is_empty());
        let has_gui = batches.iter().any(|b| !b.indices.is_empty());
        let deferred = std::mem::take(&mut self.defer_postfx);
        if !has_fx && !has_gui {
            if deferred {
                self.finish_again(rs);
            }
            return;
        }
        let Some(t) = self.target.as_ref() else { return };
        let pass = self.world_gui[sample_slot(t.samples)]
            .get_or_insert_with(|| crate::world_gui::WorldGuiPass::new(&rs.device, &rs.queue, DISPLAY_FORMAT, scene_hdr_format(&self.caps), t.samples, self.caps.vertex_storage_buffers(3)));
        pass.font_texture_update = Some(font_texture_update);
        pass.sun_atlas = self.sun_atlas_view.clone();
        pass.sun_grid = self.lightgrid_view.clone();
        pass.lightgrid = self.gui_lightgrid;
        pass.sun_params = self.gui_sun_params;
        pass.sun_cascades = self.gui_sun;
        // (effects light themselves from the frame's local lights)
        pass.lights = self.lights_buf.clone();
        pass.n_lights = self.gui_n_lights;
        let drew = if self.batch_frame_submit {
            if let Some(cmd) = pass.effects_cmd(rs, &t.hdr_view, t.size, &t.depth, batches, fx, tone_curve, self.gui_fog.0, self.gui_fog.1, self.gui_exposure) {
                self.pending_cmds.push(cmd);
                true
            } else {
                false
            }
        } else {
            pass.effects(rs, &t.hdr_view, t.size, &t.depth, batches, fx, tone_curve, self.gui_fog.0, self.gui_fog.1, self.gui_exposure)
        };
        if drew || deferred {
            self.finish_again(rs);
        }
    }

    /// Highlights over the finished image (highlight.rs): each one's parts
    /// as drawn this frame (their deformed / clothed meshes included).
    pub fn draw_highlights(&mut self, rs: &egui_wgpu::RenderState, list: &[crate::highlight::HighlightDraw]) {
        if list.is_empty() {
            return;
        }
        self.pool.flush();
        let Some(t) = self.target.as_ref() else { return };
        let pass = self.highlight[sample_slot(t.samples)].get_or_insert_with(|| {
            crate::highlight::HighlightPass::new(&rs.device, DISPLAY_FORMAT, DEPTH_FORMAT, t.samples, std::mem::size_of::<Vertex>() as u64)
        });
        let mut work = Vec::with_capacity(list.len().min(crate::highlight::MAX));
        for h in list.iter().take(crate::highlight::MAX) {
            let mut meshes = Vec::with_capacity(h.items.len());
            for r in &h.items {
                let Some(item) = self.items.get(r) else { continue };
                for d in &item.draws {
                    // (an invisible part, and decals: the part's own shape is enough)
                    if d.alpha <= 0.0 || d.tex_mode == TexMode::Decal {
                        continue;
                    }
                    let Some(m) = self.meshes.get(mesh_slot(d)) else { continue };
                    let raw = to_raw(d, 0.0);
                    let bias = item.bias;
                    meshes.push((m, crate::highlight::Inst { r0: raw.r0, r1: raw.r1, r2: raw.r2, size: [raw.size[0], raw.size[1], raw.size[2], bias] }));
                }
            }
            if !meshes.is_empty() {
                work.push((h, meshes));
            }
        }
        if self.batch_frame_submit {
            if let Some(cmd) = pass.draw_cmd(&rs.device, &rs.queue, t.size, t.samples, &t.depth, &t.display_view, self.last_view_proj, &work) {
                self.pending_cmds.push(cmd);
            }
        } else {
            pass.draw(&rs.device, &rs.queue, t.size, t.samples, &t.depth, &t.display_view, self.last_view_proj, &work);
        }
    }

    pub fn draw_adorn(&mut self, rs: &egui_wgpu::RenderState, list: &[crate::adorn::AdornDraw]) {
        if list.is_empty() {
            return;
        }
        let Some(t) = self.target.as_ref() else { return };
        let pass = self.adorn[sample_slot(t.samples)]
            .get_or_insert_with(|| crate::adorn::AdornPass::new(&rs.device, &rs.queue, DISPLAY_FORMAT, t.samples));
        if self.batch_frame_submit {
            if let Some(cmd) = pass.draw_cmd(&rs.device, &rs.queue, &t.depth, &t.display_view, self.last_view_proj, list) {
                self.pending_cmds.push(cmd);
            }
        } else {
            pass.draw(&rs.device, &rs.queue, &t.depth, &t.display_view, self.last_view_proj, list);
        }
    }

    fn finish_again(&mut self, rs: &egui_wgpu::RenderState) {
        let _b = rustudio_core::bench::scope("fx_post_again");
        let Some(target) = self.target.as_ref() else { return };
        let mut encoder = rs.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("effects post") });
        self.postfx.encode(
            &rs.device,
            &rs.queue,
            &mut encoder,
            &target.display_view,
            &self.last_postfx,
            false,
        );
        let cmd = encoder.finish();
        if self.batch_frame_submit {
            self.pending_cmds.push(cmd);
        } else {
            rs.queue.submit([cmd]);
        }
    }

    pub fn flush_frame_submits(&mut self, rs: &egui_wgpu::RenderState) {
        self.batch_frame_submit = false;
        let cmds = std::mem::take(&mut self.pending_cmds);
        if !cmds.is_empty() {
            let _s = rustudio_core::bench::scope("r_submit_batch");
            rs.queue.submit(cmds);
        }
        if let Some(slot) = self.pending_cloud_slot.take() {
            if let Some(c) = self.clouds[slot].as_mut() {
                c.after_submit();
            }
        }
    }

    /// The last frame's fog (`Globals::fog`) and its linear colour, as
    /// shader.wgsl fog_rgb works it out (world GUIs are fogged the same).
    fn gui_fog(g: &Globals) -> ([f32; 4], [f32; 3]) {
        let c = [g.fog_color[0], g.fog_color[1], g.fog_color[2]];
        if g.fog[2] > 1.5 && g.fog[2] < 2.5 {
            let k = |i: usize| g.ambient[i] + g.outdoor[i] + g.sun_color[i] * g.sun_dir[3] * g.sun_dir[1].max(0.0);
            return (g.fog, [c[0] * k(0), c[1] * k(1), c[2] * k(2)]);
        }
        if g.fog[2] > 2.5 {
            // Atmosphere: the haze band at the horizon (the sky behind a
            // world GUI is close to it at the distances fog shows).
            return (g.fog, [g.atmos[0], g.atmos[1], g.atmos[2]]);
        }
        (g.fog, c)
    }

    /// Renders a frame at `size` physical pixels; returns the texture to show.
    pub fn render(
        &mut self,
        rs: &egui_wgpu::RenderState,
        size: [u32; 2],
        frame: &Frame,
    ) -> Option<egui::TextureId> {
        let svc_t0 = Instant::now();
        self.drain_pending_free_textures(rs);
        self.pool.flush();
        let max_dim = self.caps.limits.max_texture_dimension_2d.min(8192).max(1);
        let size = [size[0].clamp(1, max_dim), size[1].clamp(1, max_dim)];
        crate::gpu_timing::set_automatic(frame.quality.is_some());
        // (bench: the Automatic level averaged over the run, and the share of
        // frames per shading tier, as "ms per frame")
        if let Some(q) = frame.quality {
            rustudio_core::bench::add("count: quality level", f64::from(q.level()), 1);
            rustudio_core::bench::add(match q.detail() as u32 { 0 => "count: tier low", 1 => "count: tier medium", _ => "count: tier high" }, 1.0, 1);
        }
        if rustudio_core::profiler::active() {
            rustudio_core::profiler::counter("lights", rustudio_core::profiler::Cat::Render, frame.lights.len() as f64);
        }
        // Shading detail Low draws one sample a pixel, as Studio does at
        // every quality level up to 16 (quality.rs samples(); a weak GPU's
        // levels): 4x MSAA multiplied the raster, the see-through encode
        // and decode (both per sample) and the resolve.
        let low_detail = rustudio_core::rustudio_settings::performance_value("detail") == "low";
        // Respect explicit Anti-Aliasing setting (Off / 2x / 4x). In "auto",
        // tile-based mobile GPUs (Android, e.g. Mali-G52 MC2 with 128-bit
        // on-chip tile memory) use 1x — matching Roblox Mobile and Studio
        // quality levels 1..=16 — to avoid a 3x tile-memory spill on 4x MSAA
        // Rgba16Float + Depth32Float while keeping all visual features intact.
        let aa_choice = rustudio_core::rustudio_settings::anti_aliasing_choice();
        let manual = match aa_choice {
            "off" => 1,
            "2x" => 2,
            "4x" => SAMPLES,
            _ => {
                if low_detail || cfg!(target_os = "android") {
                    1
                } else {
                    SAMPLES
                }
            }
        };
        let mut samples = match aa_choice {
            "off" => 1,
            "2x" => 2,
            "4x" => SAMPLES,
            _ => frame.quality.map_or(manual, |profile| {
                if cfg!(target_os = "android") {
                    1
                } else {
                    profile.samples()
                }
            }),
        };
        if samples == 2 && !supports_two_samples(rs, &self.caps) {
            samples = 1;
        }
        // (no multisampled textures to sample on OpenGL: gpu_caps.rs)
        if !self.caps.sampled_msaa() {
            samples = 1;
        }
        if !self.ensure_target(rs, size, samples) {
            self.defer_postfx = false;
            return None;
        }
        if let Some(t) = self.target.as_ref() {
            samples = t.samples;
        }
        if frame.probe.as_ref().is_some_and(|pf| pf.tasks.iter().any(|t| matches!(t, env_probe_gpu::Task::Face(_)))) {
            if !self.ensure_pipelines(rs, self.probe_samples) {
                self.defer_postfx = false;
                return None;
            }
        }
        let device = &rs.device;
        let queue = &rs.queue;
        // cam_pos.w is unused by the camera math. Keep material animation
        // continuous across scene rebuilds, independently of lighting time.
        let mut globals = frame.globals;
        self.last_view_proj = Mat4::from_cols_array_2d(&frame.globals.view_proj);
        static RENDER_DIAG: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *RENDER_DIAG.get_or_init(|| std::env::var_os("RUSTUDIO_RENDER_DIAGNOSTICS").is_some()) {
            static LAST: std::sync::Mutex<Option<[f32; 4]>> = std::sync::Mutex::new(None);
            let state = [globals.cc_tint[3], globals.bloom[1], globals.bloom[0], globals.params[1]];
            let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
            if *last != Some(state) {
                eprintln!("BLOOM intensity={} size={} threshold={} exposure={} dof={:?} pipeline=bright/down/up/composite-before-tone", state[0],state[1],state[2],state[3],globals.dof);
                *last = Some(state);
            }
        }
        // Scene environment probe (env_probe.rs): swap the slots when the
        // blend completed; CB0[32].w is the blend toward the next slot.
        globals.env_spec[3] = 0.0;
        if let Some(pf) = frame.probe.as_ref() {
            if pf.swap {
                self.probe.cur = self.probe.next();
                self.rebind_globals(device);
            }
            globals.env_spec[3] = pf.blend;
        }
        self.last_postfx = frame.postfx;
        static TERRAIN_CAPTURE_ID: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        self.last_postfx.terrain_capture_id = *TERRAIN_CAPTURE_ID.get_or_init(|| std::env::var_os("RUSTUDIO_TERRAIN_CAPTURE_ID").is_some());
        globals.cam_pos[3] = self.material_epoch.elapsed().as_secs_f32();
        // Deterministic isolated render probes (no effect in ordinary runs).
        static MATERIAL_TIME: std::sync::OnceLock<Option<f32>> = std::sync::OnceLock::new();
        if let Some(t) = *MATERIAL_TIME.get_or_init(|| std::env::var("RUSTUDIO_MATERIAL_TIME").ok().and_then(|s| s.parse::<f32>().ok())) {
            globals.cam_pos[3] = t;
        }
        if let Some(n) = crate::grass_temporal::index() {
            globals.cam_pos[3] = crate::grass_temporal::time(n);
            use std::io::Write;
            let dir=std::env::var("RUSTUDIO_GRASS_TEMPORAL").unwrap();
            let mut f=std::fs::OpenOptions::new().create(true).append(true).open(format!("{dir}/frames.jsonl")).unwrap();
            writeln!(f,"{}",serde_json::json!({"frame":n,"shader_time":globals.cam_pos[3],"camera":globals.cam_pos,"spheres":globals.sun_sphere,"matrices":globals.sun_casc,"rects":globals.sun_rect,"viewport":size,"wall":self.material_epoch.elapsed().as_secs_f64()})).unwrap();
        }
        let shadows_on = frame.shadows && self.caps.hdr_float_rt && !self.caps.is_powervr();
        let max_lights = if self.caps.storage_lights() { rustudio_core::mech::MAX_LIGHTS } else { 64 };
        let n_lights = frame.lights.len().min(max_lights);
        self.update_sky_env(queue, &mut globals);
        let mut globals = globals;
        if !shadows_on {
            globals.bloom[2] = 0.0;
        }
        globals.params[0] = globals.params[0].min(n_lights as f32);
        globals.low_outdoor[3] = self.sky_tex.mip_level_count().saturating_sub(1) as f32;
        globals.fog_color[3] = (env_probe_gpu::LEVELS - 1) as f32;
        queue.write_buffer(&self.globals_buf, 0, bytemuck::bytes_of(&globals));
        self.vf.base = Some(globals);
        self.gui_fog = Self::gui_fog(&frame.globals);
        self.gui_exposure = frame.globals.params[1];
        self.gui_lightgrid = frame.globals.lightgrid;
        self.gui_sun_params = [if frame.globals.sun_color[3] < 0.5 { 1.0 } else { 0.0 }, rustudio_core::mech::SUN_DIST, rustudio_core::mech::HYBRID_LERP_SLOPE, if shadows_on { 1.0 } else { 0.0 }];
        self.gui_sun = crate::world_gui::SunCascades { local: frame.globals.sun_casc, sphere: frame.globals.sun_sphere, rect: frame.globals.sun_rect };
        let mut stats = RenderStats {
            rebuilds: self.stats.rebuilds,
            ..Default::default()
        };

        self.requeue_quiet();
        // New parts join the static batches once they've settled.
        let settled = self
            .pending_at
            .is_none_or(|t| t.elapsed().as_secs_f32() >= rustudio_core::mech::STATIC_SETTLE_S);
        let compact = self.st.hidden > 1024 && self.st.hidden * 4 > self.st.raw.len();
        if (self.pending > 0
            && (self.st.batches.is_empty()
                || ((settled || self.pending > rustudio_core::mech::PENDING_MAX)
                    && self.last_rebuild.elapsed().as_secs_f32() >= rustudio_core::mech::STATIC_REBUILD_MIN_S)))
            || compact
        {
            self.last_rebuild = Instant::now();
            let _p = rustudio_core::bench::scope("render_static_rebuild");
            self.rebuild_static(device, queue);
            stats.rebuilds += 1;
        }
        self.flush_static_writes(queue);
        let dirty = std::mem::take(&mut self.st.caster_dirty);
        self.sun_cache.invalidate(&dirty);

        let cam = Vec3::new(
            frame.globals.cam_pos[0],
            frame.globals.cam_pos[1],
            frame.globals.cam_pos[2],
        );
        let planes = frustum(frame.cull_view_proj);
        let tan_half_fov = (frame.fov_y * 0.5).tan();
        let mesh_lod_view = MeshLodView::new(cam, tan_half_fov);
        let scene_lod_in_box = |key: (usize, usize), instances: &[InstanceRaw], bounds: (Vec3, Vec3)| {
            self.meshes.get(key.0).map_or(0, |mesh| mesh.scene_lod_in_box(mesh_lod_view, instances, Some(bounds)))
        };
        // A part whose bounding radius covers less than LOD_MIN_PX pixels is skipped.
        // On Android high-DPI mobile screens (1x MSAA), clamp the floor to 1.25 px
        // radius (~2.5 px diameter) so sub-pixel specks don't burn mobile vertex/draw budget.
        let focal = size[1] as f32 * 0.5 / tan_half_fov.max(1e-3);
        let base_lod_px = frame.quality.map_or(rustudio_core::mech::LOD_MIN_PX, |p| p.lod_radius_pixels(size[1]));
        let lod_px = if cfg!(target_os = "android") { base_lod_px.max(1.25) } else { base_lod_px };
        let lod_k = lod_px / focal;
        let draw_distance = frame.quality.map_or(f32::INFINITY, |p| p.distance());

        let mut scratch = std::mem::take(&mut self.scratch);
        scratch.clear_for_frame();
        static NO_OCCLUSION: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let occlusion_enabled = !*NO_OCCLUSION.get_or_init(|| std::env::var_os("RUSTUDIO_NO_OCCLUSION").is_some());
        if occlusion_enabled {
            let vp_bits = frame.cull_view_proj.to_cols_array().map(f32::to_bits);
            let occ_key = (vp_bits, self.static_gen, draw_distance.to_bits());
            let skip_occ = self.dyn_occluders.is_empty() && self.occlusion_cache_key == Some(occ_key);
            if !skip_occ {
            let _occ_scope = rustudio_core::bench::scope("r_occlusion");
            let dyn_occluders = &mut scratch.dyn_occluders;
            for r in &self.dyn_occluders {
                let Some(item) = self.items.get(r) else { continue };
                for d in &item.draws {
                    if !shows(d) || pass_of(d) != Some(Pass::Opaque) || d.alpha < 0.999 {
                        continue;
                    }
                    let mslot = mesh_slot(d);
                    let Some(m) = self.meshes.get(mslot) else { continue };
                    if m.storage || m.cull == Some(false) {
                        continue;
                    }
                    let Some((olo, ohi)) = m.occluder else { continue };
                    let raw = to_raw(d, item.bias);
                    if !raw_is_solid_occluder(&raw) {
                        continue;
                    }
                    if let Some(ob) = crate::occlusion::OccluderBox::from_part(
                        u32::MAX,
                        raw.r0,
                        raw.r1,
                        raw.r2,
                        [raw.size[0], raw.size[1], raw.size[2]],
                        olo,
                        ohi,
                    ) {
                        dyn_occluders.push(ob);
                    }
                }
            }
            let st_raw = &self.st.raw;
            self.occlusion.build(
                frame.cull_view_proj,
                cam,
                &planes,
                draw_distance,
                &self.st.occluders,
                &self.st.occluder_cells,
                |slot| st_raw.get(slot as usize).is_some_and(raw_is_solid_occluder),
                dyn_occluders,
            );
            self.occlusion_cache_key = if self.dyn_occluders.is_empty() { Some(occ_key) } else { None };
            }
        } else {
            self.occlusion_cache_key = None;
            self.occlusion.build(frame.cull_view_proj, cam, &planes, draw_distance, &[], &[], |_| false, &[]);
        }

        let r_scope = rustudio_core::bench::scope("r_static_cull");
        // Static batches: frustum + occlusion test per cell, then trim the smallest parts.
        let static_ranges = &mut scratch.static_ranges;
        static_ranges.reserve(self.st.batches.len().saturating_sub(static_ranges.capacity()));
        let mut push_range = |pass, key, start, end, bounds: (Vec3, Vec3), all_low: bool, all_plain: bool| {
            let lod = scene_lod_in_box(key, &self.st.raw[start as usize..end as usize], bounds);
            let near_dist_sq = (cam.clamp(bounds.0, bounds.1) - cam).length_squared();
            let bucket = (near_dist_sq.sqrt() / 32.0) as u32;
            match static_ranges.last_mut() {
                Some(last)
                    if last.0 == pass
                        && last.1 == key
                        && last.3 == start
                        && last.4 == lod
                        && last.5 == all_low
                        && last.6 == all_plain =>
                {
                    last.3 = end;
                    last.7 = last.7.min(bucket);
                }
                _ => static_ranges.push((pass, key, start, end, lod, all_low, all_plain, bucket)),
            }
        };
        let mut see_bounds = SeeBounds::new(Mat4::from_cols_array_2d(&frame.globals.view_proj), size);
        for b in &self.st.batches {
            if !box_visible(&planes, b.lo, b.hi) {
                stats.culled_batches += 1;
                continue;
            }
            let distance = box_distance(cam, b.lo, b.hi);
            if distance > draw_distance {
                stats.culled_batches += 1;
                continue;
            }
            let occ_vis = self.occlusion.test_aabb(b.lo, b.hi);
            if occ_vis == crate::occlusion::Visibility::Occluded {
                stats.culled_batches += 1;
                continue;
            }
            let r_min = lod_k * distance;
            let radii = &self.st.radii[b.start as usize..(b.start + b.count) as usize];
            let n = radii.partition_point(|r| *r >= r_min) as u32;
            stats.lod_skipped += (b.count - n) as usize;
            if n == 0 {
                continue;
            }
            if b.pass == Pass::Decal || b.pass == Pass::Cutout {
                see_bounds.add_box(b.lo, b.hi);
            }
            let straddles_frustum = !box_inside(&planes, b.lo, b.hi);
            let straddles_dist = frame.quality.is_some() && {
                let far = (cam - b.lo).abs().max((cam - b.hi).abs());
                far.length_squared() > draw_distance * draw_distance
            };
            let tris_per_inst = self.meshes.get(b.key.0).map_or(0, |m| m.count / 3);
            let per_inst_occ = occ_vis == crate::occlusion::Visibility::Partial && tris_per_inst >= 2000;
            if straddles_frustum || straddles_dist || per_inst_occ || b.has_hidden {
                let mut run_start = u32::MAX;
                for slot in b.start..b.start + n {
                    let raw = &self.st.raw[slot as usize];
                    let mut keep = raw.size[0] > 0.0;
                    if keep && (straddles_frustum || straddles_dist) {
                        let centre = Vec3::new(raw.r0[3], raw.r1[3], raw.r2[3]);
                        let rad = self.st.radii[slot as usize];
                        if straddles_frustum && !sphere_visible(&planes, centre, rad) {
                            keep = false;
                        } else if straddles_dist {
                            let limit = draw_distance + rad;
                            if (centre - cam).length_squared() > limit * limit {
                                keep = false;
                                stats.lod_skipped += 1;
                            }
                        }
                    }
                    if keep && per_inst_occ {
                        let (ilo, ihi) = raw_aabb(raw);
                        if self.occlusion.is_occluded(ilo, ihi) {
                            keep = false;
                        }
                    }
                    if keep {
                        if run_start == u32::MAX {
                            run_start = slot;
                        }
                    } else if run_start != u32::MAX {
                        let is_opaque = b.pass == Pass::Opaque;
                        push_range(
                            b.pass,
                            b.key,
                            run_start,
                            slot,
                            (b.lo, b.hi),
                            is_opaque && b.all_low_opaque,
                            is_opaque && b.all_plain_opaque,
                        );
                        run_start = u32::MAX;
                    }
                }
                if run_start != u32::MAX {
                    let is_opaque = b.pass == Pass::Opaque;
                    push_range(
                        b.pass,
                        b.key,
                        run_start,
                        b.start + n,
                        (b.lo, b.hi),
                        is_opaque && b.all_low_opaque,
                        is_opaque && b.all_plain_opaque,
                    );
                }
                continue;
            }
            let is_opaque = b.pass == Pass::Opaque;
            push_range(
                b.pass,
                b.key,
                b.start,
                b.start + n,
                (b.lo, b.hi),
                is_opaque && b.all_low_opaque,
                is_opaque && b.all_plain_opaque,
            );
        }
        static_ranges.sort_unstable_by_key(|r| (if r.0 == Pass::Opaque { r.7 } else { 0 }, r.1));

        drop(r_scope);
        let r_scope = rustudio_core::bench::scope("r_per_frame_cull");
        // Per-frame items: moving, new and see-through parts.
        let dyn_hint = self.per_frame.len();
        let dyn_opaque = &mut scratch.dyn_opaque;
        dyn_opaque.reserve(dyn_hint.saturating_sub(dyn_opaque.capacity()));
        let dyn_cutout = &mut scratch.dyn_cutout;
        let dyn_decal = &mut scratch.dyn_decal;
        let blended = &mut scratch.blended;
        blended.reserve((dyn_hint / 4).saturating_sub(blended.capacity()));
        // Decals / Textures on a solid (or invisible) host: part of the
        // surface, so drawn with the opaque scene, before terrain water and
        // glass read it. Studio's water covers a hull's Textures below the
        // waterline (Pirate Island's Cutter); after the water they showed
        // through it. Decals on see-through hosts stay sorted with them.
        let surface_decals = &mut scratch.surface_decals;
        let water = &mut scratch.water;
        // Terrain water's whole box is in view (its pieces may all be culled):
        // the frame still takes the water path, as with the water drawn whole.
        let mut water_seen = false;
        for r in &self.per_frame {
            let Some(item) = self.items.get(r) else {
                continue;
            };
            let solid_host = item.draws.first().is_none_or(|h| {
                h.tex_mode != TexMode::Decal
                    && (!shows(h) || (h.alpha >= 0.999 && h.material_id != 1584))
            });
            for d in &item.draws {
                let rad = radius_of(d);
                if !shows(d) || !sphere_visible(&planes, d.xf.pos, rad) {
                    continue;
                }
                // A piece of terrain water: frustum-culled and occlusion-culled by its own box
                // (every piece has the whole water's box; game_view.rs).
                let piece_hidden = d.material == 5.0
                    && d.custom_mesh.is_some()
                    && self.meshes.get(mesh_slot(d)).and_then(|m| m.bounds).is_some_and(|(lo, hi)| {
                        let c = d.xf.pos + d.xf.rot * ((lo + hi) * 0.5 * d.size);
                        let half = (hi - lo) * 0.5 * d.size;
                        let rad_p = half.length();
                        if !sphere_visible(&planes, c, rad_p) {
                            return true;
                        }
                        if self.occlusion.is_active() {
                            let r = d.xf.rot;
                            let ext = r.x_axis.abs() * half.x + r.y_axis.abs() * half.y + r.z_axis.abs() * half.z;
                            return self.occlusion.is_occluded(c - ext, c + ext);
                        }
                        false
                    });
                let dist = (d.xf.pos - cam).length();
                if dist - rad > draw_distance || rad < lod_k * (dist - rad).max(0.0) {
                    stats.lod_skipped += 1;
                    continue;
                }
                // Give coplanar decals/textures (e.g. 2048-stud Baseplate Texture)
                // a small positive reverse-Z depth bias over their host Part so
                // diagonal float32 interpolation never z-fights into a grey wedge.
                let draw_bias = if d.tex_mode == TexMode::Decal {
                    item.bias + 2.5e-4
                } else {
                    item.bias
                };
                let raw = to_raw(d, draw_bias);
                // (a skinned mesh's vertices can leave its box)
                let see_bound = |b: &mut SeeBounds| {
                    if self.meshes.get(mesh_slot(d)).is_some_and(|m| m.storage) {
                        b.set_full();
                    }
                    b.add_sphere(d.xf.pos, rad);
                };
                match pass_of(d) {
                    Some(Pass::Opaque) => dyn_opaque.push((draw_key(d), raw)),
                    Some(Pass::Cutout) => {
                        see_bound(&mut see_bounds);
                        dyn_cutout.push((draw_key(d), raw))
                    }
                    Some(Pass::Decal) => {
                        see_bound(&mut see_bounds);
                        dyn_decal.push((draw_key(d), raw))
                    }
                    // A see-through union is drawn two-sided (its winding
                    // isn't trusted): from inside its box every face Studio
                    // would draw faces away, so nothing shows (Place B's
                    // camera inside a Neon union). File meshes have known
                    // sides: Studio draws a translucent sheet's front from
                    // inside its box and culls its back (both sides when
                    // DoubleSided; checks/translucent-inside), as the GPU
                    // does here. (Not terrain water, material 5, nor
                    // decals: their boxes span the map / the host.)
                    None if d.custom_mesh.is_some() && !self.culling_known(mesh_slot(d)) && d.material != 5.0 && d.tex_mode != TexMode::Decal && camera_inside(d, cam) => {}
                    // Terrain water: its own pass (water.rs).
                    None if d.custom_mesh.is_some() && d.material == 5.0 => {
                        water_seen = true;
                        if !piece_hidden {
                            water.push((draw_key(d), raw));
                        }
                    }
                    None if solid_host && d.tex_mode == TexMode::Decal && d.texture.is_some() => {
                        see_bound(&mut see_bounds);
                        surface_decals.push((dist, draw_key(d), raw))
                    }
                    None => {
                        see_bound(&mut see_bounds);
                        blended.push((dist, draw_key(d), raw))
                    }
                }
            }
        }
        drop(r_scope);
        let r_scope = rustudio_core::bench::scope("r_sort_upload");
        // Stable index sorts using reusable `scratch.sort_order` (in-place
        // cycle permutation preserves each scratch Vec's allocated capacity).
        let sort_order = &mut scratch.sort_order;
        let dyn_bucket = |r: &InstanceRaw| -> u32 {
            let dx = r.r0[3] - cam.x;
            let dy = r.r1[3] - cam.y;
            let dz = r.r2[3] - cam.z;
            ((dx * dx + dy * dy + dz * dz).min(1.0e12) as u32) >> 10
        };
        sort_stable_by_with_order(dyn_opaque, sort_order, |a, b| {
            (dyn_bucket(&a.1), a.0).cmp(&(dyn_bucket(&b.1), b.0))
        });
        sort_stable_by_with_order(dyn_cutout, sort_order, |a, b| a.0.cmp(&b.0));
        sort_stable_by_with_order(dyn_decal, sort_order, |a, b| a.0.cmp(&b.0));
        // Glass samples the opaque scene and must precede other transparents.
        // Preserve the existing back-to-front distance order within each group.
        sort_stable_by_with_order(blended, sort_order, |a, b| transparent_order(a.2.extra[0], a.0, b.2.extra[0], b.0));
        // Back to front; equal distances keep source order (stable sort).
        sort_stable_by_with_order(surface_decals, sort_order, |a, b| b.0.total_cmp(&a.0));
        for d in frame.overlay.iter().filter(|d| shows(d)) {
            if self.meshes.get(mesh_slot(d)).is_some_and(|m| m.storage) {
                see_bounds.set_full();
            }
            see_bounds.add_sphere(d.xf.pos, radius_of(d));
        }
        see_bounds.fill_rects(&mut scratch.see_rects, &mut scratch.see_rects_tmp);
        let see_rects = scratch.see_rects.as_slice();
        let overlay = &mut scratch.overlay;
        overlay.extend(
            frame
                .overlay
                .iter()
                .filter(|d| shows(d))
                .map(|d| (draw_key(d), to_raw(&PartDraw { hover: true, ..*d }, 0.0))),
        );
        let raw_total = dyn_opaque.len()
            + dyn_cutout.len()
            + dyn_decal.len()
            + surface_decals.len()
            + blended.len()
            + overlay.len()
            + water.len();
        let raw = &mut scratch.raw;
        raw.reserve(raw_total.saturating_sub(raw.capacity()));
        raw.extend(dyn_opaque.iter().map(|e| e.1));
        raw.extend(dyn_cutout.iter().map(|e| e.1));
        raw.extend(dyn_decal.iter().map(|e| e.1));
        raw.extend(surface_decals.iter().map(|e| e.2));
        raw.extend(blended.iter().map(|e| e.2));
        raw.extend(overlay.iter().map(|e| e.1));
        raw.extend(water.iter().map(|e| e.1));
        if raw.len() > self.instance_cap {
            self.instance_cap = raw.len().next_power_of_two();
            self.instance_buf = Self::make_buf(
                device,
                "instances",
                self.instance_cap * std::mem::size_of::<InstanceRaw>(),
            );
            self.last_instance_bytes.clear();
        }
        if !raw.is_empty() {
            let bytes: &[u8] = bytemuck::cast_slice(raw);
            if bytes.len() <= 256 * 1024 {
                if self.last_instance_bytes.as_slice() != bytes {
                    queue.write_buffer(&self.instance_buf, 0, bytes);
                    self.last_instance_bytes.clear();
                    self.last_instance_bytes.extend_from_slice(bytes);
                }
            } else {
                queue.write_buffer(&self.instance_buf, 0, bytes);
                self.last_instance_bytes.clear();
            }
        }
        // Runs of equal keys in a per-frame list → (key, start, end) in `raw`.
        let fill_runs = |out: &mut Vec<((usize, usize), u32, u32)>,
                         keys: &mut dyn Iterator<Item = (usize, usize)>,
                         base: u32| {
            for (i, k) in keys.enumerate() {
                let at = base + i as u32;
                match out.last_mut() {
                    Some(l) if l.0 == k && l.2 == at => l.2 = at + 1,
                    _ => out.push((k, at, at + 1)),
                }
            }
        };
        let fill_shadow_runs = |out: &mut Vec<((usize, usize), u32, u32, Vec3, f32)>,
                                items: &[((usize, usize), InstanceRaw)],
                                base: u32| {
            for (i, &(k, ref raw)) in items.iter().enumerate() {
                if (raw.extra[1] as u32 & NO_SHADOW_BIT) != 0 {
                    continue;
                }
                let at = base + i as u32;
                let pos = Vec3::new(raw.r0[3], raw.r1[3], raw.r2[3]);
                let rad = Vec3::new(raw.size[0], raw.size[1], raw.size[2]).length() * 0.5;
                match out.last_mut() {
                    Some(l) if l.0 == k && l.2 == at => {
                        l.2 = at + 1;
                        let (c, r) = merge_sphere((l.3, l.4), (pos, rad));
                        l.3 = c;
                        l.4 = r;
                    }
                    _ => out.push((k, at, at + 1, pos, rad)),
                }
            }
        };
        let mut base = 0u32;
        fill_runs(&mut scratch.opaque_runs, &mut dyn_opaque.iter().map(|e| e.0), base);
        fill_shadow_runs(&mut scratch.dyn_shadow_opaque_runs, dyn_opaque, base);
        base += dyn_opaque.len() as u32;
        fill_runs(&mut scratch.cutout_runs, &mut dyn_cutout.iter().map(|e| e.0), base);
        fill_shadow_runs(&mut scratch.dyn_shadow_cutout_runs, dyn_cutout, base);
        base += dyn_cutout.len() as u32;
        fill_runs(&mut scratch.decal_runs, &mut dyn_decal.iter().map(|e| e.0), base);
        base += dyn_decal.len() as u32;
        fill_runs(&mut scratch.surface_decal_runs, &mut surface_decals.iter().map(|e| e.1), base);
        base += surface_decals.len() as u32;
        let glass_count = blended.iter().take_while(|e| (e.2.extra[0] as u32 & 7) == 3).count();
        let glass_end = base + glass_count as u32;
        fill_runs(&mut scratch.blend_runs, &mut blended[..glass_count].iter().map(|e| e.1), base);
        fill_runs(&mut scratch.blend_runs, &mut blended[glass_count..].iter().map(|e| e.1), glass_end);
        base += blended.len() as u32;
        fill_runs(&mut scratch.overlay_runs, &mut overlay.iter().map(|e| e.0), base);
        base += overlay.len() as u32;
        fill_runs(&mut scratch.water_runs, &mut water.iter().map(|e| e.0), base);
        let opaque_runs = scratch.opaque_runs.as_slice();
        let cutout_runs = scratch.cutout_runs.as_slice();
        let dyn_shadow_opaque_runs = scratch.dyn_shadow_opaque_runs.as_slice();
        let dyn_shadow_cutout_runs = scratch.dyn_shadow_cutout_runs.as_slice();
        let has_dyn_shadow_casters =
            !dyn_shadow_opaque_runs.is_empty() || !dyn_shadow_cutout_runs.is_empty();
        let decal_runs = scratch.decal_runs.as_slice();
        let surface_decal_runs = scratch.surface_decal_runs.as_slice();
        let blend_runs = scratch.blend_runs.as_slice();
        let overlay_runs = scratch.overlay_runs.as_slice();
        let water_runs = scratch.water_runs.as_slice();
        stats.items = self.items.len();
        stats.static_instances = self.st.raw.len() - self.st.hidden;
        stats.batches = self.st.batches.len();
        stats.per_frame_items = self.per_frame.len();
        stats.drawn_instances = static_ranges
            .iter()
            .map(|r| (r.3 - r.2) as usize)
            .sum::<usize>()
            + raw.len();
        if frame.lines.len() > self.line_cap {
            self.line_cap = frame.lines.len().next_power_of_two();
            self.line_buf = Self::make_buf(
                device,
                "lines",
                self.line_cap * std::mem::size_of::<LineVertex>(),
            );
            self.last_lines_bytes.clear();
        }
        if !frame.lines.is_empty() {
            let bytes: &[u8] = bytemuck::cast_slice(frame.lines);
            if bytes.len() <= 64 * 1024 {
                if self.last_lines_bytes.as_slice() != bytes {
                    queue.write_buffer(&self.line_buf, 0, bytes);
                    self.last_lines_bytes.clear();
                    self.last_lines_bytes.extend_from_slice(bytes);
                }
            } else {
                queue.write_buffer(&self.line_buf, 0, bytes);
                self.last_lines_bytes.clear();
            }
        }

        drop(r_scope);
        self.gui_n_lights = n_lights as u32;
        if n_lights > 0 {
            let bytes: &[u8] = bytemuck::cast_slice(&frame.lights[..n_lights]);
            if self.last_lights_bytes.as_slice() != bytes {
                queue.write_buffer(&self.lights_buf, 0, bytes);
                self.last_lights_bytes.clear();
                self.last_lights_bytes.extend_from_slice(bytes);
            }
        }

        // The sun's shadow cascades (sun_shadow.rs): which to redraw.
        static CULL_BACK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        static CULL_SWITCH: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
        let diagnostic_back = *CULL_BACK.get_or_init(|| std::env::var_os("RUSTUDIO_CULL_BACK").is_some())
            || CULL_SWITCH.get_or_init(|| std::env::var_os("RUSTUDIO_CULL_SWITCH").map(std::path::PathBuf::from)).as_ref().is_some_and(|p| p.exists());
        let scene_gen = self.caster_gen.wrapping_add(if diagnostic_back { 1u64 << 63 } else { 0 });
        static GRASS_SHADOWS: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let grass_shadows = *GRASS_SHADOWS.get_or_init(|| std::env::var_os("RUSTUDIO_NO_GRASS_SHADOW").is_none());
        // Grass shadows do not sway with wind (vs_terrain_shadow uses wind=false
        // and cascade.centre for distance sink). Only treat grass as moving when
        // the camera moves enough to change GrassRange LOD selection, instead of
        // busting all 4 sun shadow cascades on every idle frame.
        let grass_cam_moved = if !self.terrain_grass.is_empty() && grass_shadows {
            let moved = self.last_grass_shadow_cam.is_none_or(|prev| prev.distance_squared(cam) > 4.0);
            if moved {
                self.last_grass_shadow_cam = Some(cam);
                self.grass_shadow_gen = self.grass_shadow_gen.wrapping_add(1);
            }
            moved
        } else {
            false
        };
        let skin_active = self.skin.has_due();
        if skin_active {
            self.dyn_caster_gen = self.dyn_caster_gen.wrapping_add(1);
        }
        let sun_dyn_gen = self.dyn_caster_gen.wrapping_add(self.grass_shadow_gen);
        let sun_due = if let (true, Some(sun)) = (shadows_on, self.sun.as_mut()) {
            let due = sun.plan(&frame.sun_cascades, scene_gen, sun_dyn_gen, has_dyn_shadow_casters || grass_cam_moved || skin_active);
            if due.iter().any(|&d| d) {
                sun.upload_if_changed(queue, &frame.sun_cascades);
            }
            due
        } else {
            if let Some(sun) = self.sun.as_mut() {
                sun.forget();
            }
            [false; crate::sun_shadow::CASCADES]
        };
        if sun_due.iter().any(|&d| d) {
            self.ensure_sun_shadow_pipelines();
        }

        if !self.reduced
            && !self.caps.is_powervr()
            && self.lshadow.is_none()
            && frame.lights[..n_lights]
                .iter()
                .any(|l| l.extra[3] >= 0.0 && (l.extra[3] as usize) < rustudio_core::mech::LSHADOW_MAX_LIGHTS)
        {
            self.lshadow = Some(LightShadows::new(device, &self.caps, &self.lshadow_face_layout));
            self.rebind_globals(device);
        }
        if self.lshadow.is_some() {
            self.ensure_light_shadow_pipelines();
        }
        let scene_lod = |key: (usize, usize), instances: &[InstanceRaw]| {
            self.meshes.get(key.0).map_or(0, |mesh| mesh.scene_lod(mesh_lod_view, instances))
        };

        let Some(target) = self.target.as_ref() else {
            self.scratch = scratch;
            return None;
        };
        let Some(viewport) = self.pipelines[sample_slot(samples)].as_ref() else {
            self.scratch = scratch;
            return None;
        };
        // (the probe's faces draw with the probe_samples set: below)
        let probe_viewport = self.pipelines[sample_slot(self.probe_samples)].as_ref();
        let cloud_slot = sample_slot(samples);
        let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("viewport"),
        });
        crate::gpu_timing::begin(device, queue, &mut encoder);
        // Skinned parts' vertices for this frame, before anything draws them.
        self.skin.encode(&mut encoder);
        crate::gpu_timing::mark(&mut encoder, "gpu: skinning");
        match frame.clouds.as_ref().filter(|_| frame.sky && self.caps.hdr_float_rt) {
            Some(look) => {
                let (globals_layout, globals_bg) = match &self.sky_globals {
                    Some((layout, bg)) => (layout, bg),
                    None => (&self.globals_layout, &self.globals_bg),
                };
                let clouds = self.clouds[cloud_slot].get_or_insert_with(|| {
                    crate::clouds::CloudsGpu::new(device, queue, globals_layout, &shader_source(self.reduced, self.caps.storage_lights(), self.caps.compact_mat_params()), scene_hdr_format(&self.caps), DEPTH_FORMAT, samples)
                });
                clouds.encode(device, queue, &mut encoder, globals_bg, look, -frame.globals.sun_dir[1], target.size);
            }
            None => {
                if let Some(c) = self.clouds[cloud_slot].as_mut() {
                    c.idle();
                }
            }
        }
        crate::gpu_timing::mark(&mut encoder, "gpu: clouds");
        let r_scope = rustudio_core::bench::scope("r_sun_encode");
        for (ci, cascade) in frame.sun_cascades.iter().enumerate() {
            if !sun_due[ci] {
                continue;
            }
            // Casters: static opaque cells that can reach the cascade's box
            // (trimmed like the view), plus this frame's moving opaque parts.
            let sp = frustum(cascade.caster_view_proj());
            let shadow_ranges = &mut scratch.shadow_ranges;
            shadow_ranges.clear();
            let shadow_cutout_ranges = &mut scratch.shadow_cutout_ranges;
            shadow_cutout_ranges.clear();
            // Small casters are trimmed by their distance from the camera. At
            // Shading detail Low (and on Android mobile GPUs), cascades 1..3
            // measure from their snapped centre so SunCache stays warm inside
            // each snap step. On Android, distant cascades also drop casters
            // smaller than the cascade's EVSM-blurred texel footprint (invisible
            // in the shadow map) without popping visible near shadows.
            let trim_from = if ci > 0 && (low_detail || cfg!(target_os = "android")) { cascade.centre } else { cam };
            let shadow_lod_scale = if cfg!(target_os = "android") {
                [rustudio_core::mech::SHADOW_LOD_SCALE, 2.5, 3.5, 4.5][ci]
            } else {
                rustudio_core::mech::SHADOW_LOD_SCALE
            };
            let min_caster_radius = if cfg!(target_os = "android") && ci > 0 {
                let texel_world = (2.0 * cascade.radius) / cascade.tile.max(1) as f32;
                [0.0, 0.75, 1.5, 2.5][ci] * texel_world
            } else {
                0.0
            };
            for b in self.st.batches.iter().filter(|b| b.pass == Pass::Opaque || b.pass == Pass::Cutout) {
                if !box_visible(&sp, b.lo, b.hi) {
                    continue;
                }
                let r_min = (lod_k * box_distance(trim_from, b.lo, b.hi) * shadow_lod_scale).max(min_caster_radius);
                let radii = &self.st.radii[b.start as usize..(b.start + b.count) as usize];
                let n = radii.partition_point(|r| *r >= r_min) as u32;
                if n == 0 {
                    continue;
                }
                let dst = if b.pass == Pass::Cutout { &mut *shadow_cutout_ranges } else { &mut *shadow_ranges };
                match dst.last_mut() {
                    Some(last) if last.0 == b.key && last.2 == b.start => last.2 = b.start + n,
                    _ => dst.push((b.key, b.start, b.start + n)),
                }
            }
            let side = cascade.tile.min(SHADOW_SIZE);
            let depth_pass = |encoder: &mut wgpu::CommandEncoder, view: &wgpu::TextureView, label: &str| {
                let mut pass = encoder
                    .begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: Some(label),
                        color_attachments: &[],
                        depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                            view,
                            depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(1.0), store: wgpu::StoreOp::Store }),
                            stencil_ops: None,
                        }),
                        timestamp_writes: None,
                        occlusion_query_set: None,
                        multiview_mask: None,
                    })
                    .forget_lifetime();
                pass.set_viewport(0.0, 0.0, side as f32, side as f32, 0.0, 1.0);
                pass.set_scissor_rect(0, 0, side, side);
                pass
            };
            // (the mesh bound in the current pass: `cast_bound.set(MAX)` at
            // each pass and after the terrain binds its own vertices)
            let cast_bound: Bound = std::cell::Cell::new(UNBOUND);
            let cast = |pass: &mut wgpu::RenderPass, key: (usize, usize), range: std::ops::Range<u32>| {
                if let Some(mesh) = self.meshes.get(key.0) {
                    rustudio_core::bench::perf::draw(rustudio_core::bench::perf::SHADOW, 1, (mesh.count / 3) as u64 * (range.end - range.start) as u64);
                    draw_top::add(1 + ci as u8, key.0, (mesh.count / 3) as u64, (range.end - range.start) as u64);
                    mesh.draw_bound(pass, range, &cast_bound);
                }
            };
            let (Some(sun), Some(shadow_pipe), Some(shadow_cutout_pipe), Some(terrain_shadow_pipe), Some(terrain_shadow_back_pipe), Some(grass_shadow_pipe)) = (
                self.sun.as_ref(),
                self.shadow.as_ref(),
                self.shadow_cutout.as_ref(),
                self.terrain_shadow.as_ref(),
                self.terrain_shadow_back.as_ref(),
                self.grass_shadow.as_ref(),
            ) else {
                continue;
            };
            let terrain = |pass: &mut wgpu::RenderPass, solid: bool| {
                if !solid && (!grass_shadows || ci >= 3 || (cfg!(target_os = "android") && ci >= 2)) {
                    return;
                }
                let pipe = if !solid {
                    grass_shadow_pipe
                } else if diagnostic_back {
                    terrain_shadow_back_pipe
                } else {
                    terrain_shadow_pipe
                };
                let mut pipe_bound = false;
                if solid {
                    for c in self.terrain_chunks.values() {
                        if !box_visible(&sp, c.lo, c.hi) {
                            continue;
                        }
                        if !pipe_bound {
                            pass.set_pipeline(pipe);
                            pipe_bound = true;
                        }
                        rustudio_core::bench::perf::draw(rustudio_core::bench::perf::SHADOW, 1, (c.count / 3) as u64);
                        draw_top::add(1 + ci as u8, usize::MAX, (c.count / 3) as u64, 1);
                        pass.set_vertex_buffer(0, c.vbuf.slice(..c.byte_len()));
                        pass.draw(0..c.count, 0..1);
                    }
                } else {
                    let camera = Vec3::new(frame.globals.cam_pos[0], frame.globals.cam_pos[1], frame.globals.cam_pos[2]);
                    let sink_eye = cascade.centre;
                    for c in self.terrain_grass.values() {
                        if !box_visible(&sp, c.lo, c.hi) {
                            continue;
                        }
                        if c.grass_ranges.is_empty() {
                            if !pipe_bound {
                                pass.set_pipeline(pipe);
                                pipe_bound = true;
                            }
                            rustudio_core::bench::perf::draw(rustudio_core::bench::perf::SHADOW, 1, (c.count / 3) as u64);
                            draw_top::add(1 + ci as u8, usize::MAX, (c.count / 3) as u64, 1);
                            pass.set_vertex_buffer(0, c.vbuf.slice(..c.byte_len()));
                            pass.draw(0..c.count, 0..1);
                        } else {
                            if box_distance(camera, c.lo, c.hi) >= rustudio_core::mech::GRASS_RADIUS
                                || box_distance(sink_eye, c.lo, c.hi) >= rustudio_core::mech::GRASS_RADIUS
                            {
                                continue;
                            }
                            let straddles = !box_inside(&sp, c.lo, c.hi);
                            let pad = Vec3::new(c.wind_pad, 0.0, c.wind_pad);
                            let mut vbuf_bound = false;
                            let mut drawn_verts = 0u32;
                            let mut run: Option<(u32, u32)> = None;
                            for range in &c.grass_ranges {
                                let count = range.count(camera);
                                if count == 0 {
                                    continue;
                                }
                                let rlo = range.lo - pad;
                                let rhi = range.hi + pad;
                                if range.near
                                    && (box_distance(sink_eye, rlo, rhi) >= rustudio_core::mech::GRASS_NEAR_RADIUS
                                        || box_distance(camera, rlo, rhi) >= rustudio_core::mech::GRASS_NEAR_RADIUS)
                                {
                                    continue;
                                }
                                if straddles && !box_visible(&sp, rlo, rhi) {
                                    continue;
                                }
                                let end = range.start + count;
                                match run {
                                    Some((_, ref mut run_end)) if *run_end == range.start => *run_end = end,
                                    Some((run_start, run_end)) => {
                                        if !pipe_bound {
                                            pass.set_pipeline(pipe);
                                            pipe_bound = true;
                                        }
                                        if !vbuf_bound {
                                            pass.set_vertex_buffer(0, c.vbuf.slice(..c.byte_len()));
                                            vbuf_bound = true;
                                        }
                                        pass.draw(run_start..run_end, 0..1);
                                        run = Some((range.start, end));
                                    }
                                    None => run = Some((range.start, end)),
                                }
                                drawn_verts += count;
                            }
                            if let Some((run_start, run_end)) = run {
                                if !pipe_bound {
                                    pass.set_pipeline(pipe);
                                    pipe_bound = true;
                                }
                                if !vbuf_bound {
                                    pass.set_vertex_buffer(0, c.vbuf.slice(..c.byte_len()));
                                }
                                pass.draw(run_start..run_end, 0..1);
                            }
                            if drawn_verts > 0 {
                                rustudio_core::bench::perf::draw(rustudio_core::bench::perf::SHADOW, 1, (drawn_verts / 3) as u64);
                                draw_top::add(1 + ci as u8, usize::MAX, (drawn_verts / 3) as u64, 1);
                            }
                        }
                    }
                }
            };
            static CULL_EXPORT: std::sync::OnceLock<Option<std::ffi::OsString>> = std::sync::OnceLock::new();
            if let Some(dir) = CULL_EXPORT.get_or_init(|| std::env::var_os("RUSTUDIO_CULL_EXPORT")).as_ref() {
                let dir = std::path::PathBuf::from(dir);
                std::fs::create_dir_all(&dir).unwrap();
                let vp = cascade.view_proj();
                let mut clip = Vec::<[f32;4]>::new();
                let mut chunks = Vec::new();
                for (key,c) in &self.terrain_chunks {
                    if box_visible(&sp,c.lo,c.hi) {
                        chunks.push((*key,c.count));
                        clip.extend(c.diagnostic_positions.iter().map(|p| (vp * Vec3::from(*p).extend(1.0)).to_array()));
                    }
                }
                std::fs::write(dir.join(format!("cascade{ci}-clip.bin")),bytemuck::cast_slice(&clip)).unwrap();
                std::fs::write(dir.join(format!("cascade{ci}.json")),serde_json::to_vec_pretty(&serde_json::json!({"vp":vp.to_cols_array(),"tile":cascade.tile,"chunks":chunks,"vertices":clip.len()})).unwrap()).unwrap();
            }
            // The static casters: cells and solid terrain.
            // (skinned meshes are rewritten by the compute pass in place:
            // they cast with the moving parts)
            let skinned = |key: (usize, usize)| self.meshes.get(key.0).is_some_and(|m| m.storage);
            let cast_cutout_list = |pass: &mut wgpu::RenderPass, ranges: &[((usize, usize), u32, u32)], want_skinned: Option<bool>| {
                let mut bound_t = usize::MAX;
                let mut started = false;
                for r in ranges {
                    if let Some(w) = want_skinned {
                        if skinned(r.0) != w {
                            continue;
                        }
                    }
                    if !started {
                        cast_bound.set(UNBOUND);
                        pass.set_pipeline(shadow_cutout_pipe);
                        pass.set_bind_group(0, &self.shadow_globals_bg, &[]);
                        sun.bind(pass, ci);
                        started = true;
                    }
                    if bound_t != r.0.1 {
                        if let Some(bg) = self.textures.get(r.0.1) {
                            pass.set_bind_group(2, bg, &[]);
                            bound_t = r.0.1;
                        } else {
                            continue;
                        }
                    }
                    cast(pass, r.0, r.1..r.2);
                }
            };
            let draw_static = |pass: &mut wgpu::RenderPass, all: bool| {
                cast_bound.set(UNBOUND);
                pass.set_pipeline(shadow_pipe);
                pass.set_bind_group(0, &self.shadow_globals_bg, &[]);
                sun.bind(pass, ci);
                pass.set_vertex_buffer(1, self.static_buf.slice(..));
                for r in shadow_ranges.iter().filter(|r| all || !skinned(r.0)) {
                    cast(pass, r.0, r.1..r.2);
                }
                if !shadow_cutout_ranges.is_empty() {
                    pass.set_vertex_buffer(1, self.static_buf.slice(..));
                    cast_cutout_list(pass, &shadow_cutout_ranges, if all { None } else { Some(false) });
                }
                terrain(pass, true);
            };
            // This frame's moving parts and the grass (its blades depend on
            // the camera's distance).
            let draw_moving = |pass: &mut wgpu::RenderPass| {
                cast_bound.set(UNBOUND);
                pass.set_pipeline(shadow_pipe);
                pass.set_bind_group(0, &self.shadow_globals_bg, &[]);
                sun.bind(pass, ci);
                if ci > 0 && SunCache::on() {
                    pass.set_vertex_buffer(1, self.static_buf.slice(..));
                    for r in shadow_ranges.iter().filter(|r| skinned(r.0)) {
                        cast(pass, r.0, r.1..r.2);
                    }
                }
                if !dyn_shadow_opaque_runs.is_empty() {
                    let mut bound_dyn = false;
                    for r in dyn_shadow_opaque_runs {
                        if !skinned(r.0) && !sphere_visible(&sp, r.3, r.4) {
                            continue;
                        }
                        if !bound_dyn {
                            pass.set_vertex_buffer(1, self.instance_buf.slice(..));
                            bound_dyn = true;
                        }
                        cast(pass, r.0, r.1..r.2);
                    }
                }
                if ci > 0 && SunCache::on() && !shadow_cutout_ranges.is_empty() {
                    pass.set_vertex_buffer(1, self.static_buf.slice(..));
                    cast_cutout_list(pass, &shadow_cutout_ranges, Some(true));
                }
                if !dyn_shadow_cutout_runs.is_empty() {
                    let mut bound_dyn = false;
                    let mut bound_t = usize::MAX;
                    let mut started = false;
                    for r in dyn_shadow_cutout_runs {
                        if !skinned(r.0) && !sphere_visible(&sp, r.3, r.4) {
                            continue;
                        }
                        if !started {
                            cast_bound.set(UNBOUND);
                            pass.set_pipeline(shadow_cutout_pipe);
                            pass.set_bind_group(0, &self.shadow_globals_bg, &[]);
                            sun.bind(pass, ci);
                            started = true;
                        }
                        if !bound_dyn {
                            pass.set_vertex_buffer(1, self.instance_buf.slice(..));
                            bound_dyn = true;
                        }
                        if bound_t != r.0.1 {
                            if let Some(bg) = self.textures.get(r.0.1) {
                                pass.set_bind_group(2, bg, &[]);
                                bound_t = r.0.1;
                            } else {
                                continue;
                            }
                        }
                        cast(pass, r.0, r.1..r.2);
                    }
                }
                terrain(pass, false);
            };
            // Cascade 0 follows the camera (redrawn every frame anyway, and
            // small); 1..3 snap and hold still.
            if ci > 0 && SunCache::on() {
                let key = {
                    use std::hash::{Hash, Hasher};
                    let mut h = std::collections::hash_map::DefaultHasher::new();
                    // (in-place caster writes are handled by their spheres)
                    let global = scene_gen.wrapping_sub(self.caster_flushes);
                    (global, side, &shadow_ranges, &shadow_cutout_ranges, self.mesh_gen).hash(&mut h);
                    cascade.view_proj().to_cols_array().map(f32::to_bits).hash(&mut h);
                    cascade.caster_view_proj().to_cols_array().map(f32::to_bits).hash(&mut h);
                    cascade.centre.to_array().map(f32::to_bits).hash(&mut h);
                    h.finish()
                };
                let slot = self.sun_cache.slot(device, ci, side);
                if slot.key != Some(key) {
                    slot.key = Some(key);
                    slot.planes = [sp[0], sp[1], sp[2], sp[3]];
                    rustudio_core::bench::add("sun_cache_redraw", 0.0, 1);
                    let mut pass = depth_pass(&mut encoder, &slot.view, "sun cascade static casters");
                    draw_static(&mut pass, false);
                    drop(pass);
                    crate::gpu_timing::mark(&mut encoder, "gpu: sun cache redraw");
                }
                let slot = self.sun_cache.slots[ci].as_ref().expect("sun cache slot");
                let mut pass = depth_pass(&mut encoder, &self.shadow_view, "sun shadow cascade");
                pass.set_pipeline(&self.sun_cache.pipe);
                pass.set_bind_group(0, &slot.bg, &[]);
                pass.draw(0..3, 0..1);
                draw_moving(&mut pass);
            } else {
                let mut pass = depth_pass(&mut encoder, &self.shadow_view, "sun shadow cascade");
                draw_static(&mut pass, true);
                draw_moving(&mut pass);
            }
            crate::gpu_timing::mark(&mut encoder, if ci == 0 { "gpu: sun cascade 0 draw" } else { "gpu: sun cascade 1-3 draw" });
            sun.blur(&mut encoder, cascade, ci);
            crate::gpu_timing::mark(&mut encoder, "gpu: sun blur");
        }
        crate::gpu_timing::mark(&mut encoder, "gpu: sun shadows");
        drop(r_scope);
        let r_scope = rustudio_core::bench::scope("r_scene_encode");
        // Local light shadow maps (Studio's Future path): the lights the
        // light list gave a slot (LightRaw.extra.w), each storing EVSM
        // moments; redrawn only when those lights or the static scene change.
        // (the reduced binding set has no light shadow atlas to read)
        if !self.reduced && !self.caps.is_powervr() {
            let lshadow_slots = &mut scratch.lshadow_slots;
            for (li, light) in frame.lights[..n_lights].iter().enumerate() {
                if light.extra[3] >= 0.0 {
                    let slot = light.extra[3] as usize;
                    if slot < rustudio_core::mech::LSHADOW_MAX_LIGHTS {
                        lshadow_slots.push((slot, li));
                    }
                }
            }
            if !lshadow_slots.is_empty() {
                let key = {
                    use std::hash::{Hash, Hasher};
                    let mut h = std::collections::hash_map::DefaultHasher::new();
                    self.caster_gen.hash(&mut h);
                    for &(slot, li) in lshadow_slots.iter() {
                        let light = &frame.lights[li];
                        slot.hash(&mut h);
                        light.pos_range.map(f32::to_bits).hash(&mut h);
                        light.color[3].to_bits().hash(&mut h);
                        light.dir.map(f32::to_bits).hash(&mut h);
                        light.surface_u[3].to_bits().hash(&mut h);
                        light.surface_v.map(f32::to_bits).hash(&mut h);
                    }
                    h.finish()
                };
                if let (Some(ls), Some(lshadow_pipe), Some(lshadow_cutout_pipe)) = (
                    self.lshadow.as_mut(),
                    self.lshadow_pipe.as_ref(),
                    self.lshadow_cutout_pipe.as_ref(),
                ) {
                    if ls.key != Some(key) {
                    ls.key = Some(key);
                    let n = rustudio_core::mech::LSHADOW_MAX_LIGHTS;
                    let mut slot_data = vec![0f32; n * 100];
                    let mut face_data = vec![0u8; n * 6 * LSHADOW_FACE_STRIDE as usize];
                    let mut slot_faces = Vec::with_capacity(lshadow_slots.len());
                    for &(slot, li) in lshadow_slots.iter() {
                        let light = &frame.lights[li];
                        let pos = Vec3::from_slice(&light.pos_range[..3]);
                        let range = light.pos_range[3];
                        let (faces, origin, inv, count) =
                            if let Some((vp, axis, origin, inv)) = LightShadows::surface_face(light, pos, range) {
                                ([(vp, axis); 6], origin, inv, 1)
                            } else {
                                (LightShadows::faces(pos, range), pos, range.max(1e-3).recip(), 6)
                            };
                        for (f, (vp, axis)) in faces[..count].iter().enumerate() {
                            slot_data[slot * 100 + f * 16..slot * 100 + f * 16 + 16].copy_from_slice(&vp.to_cols_array());
                            let mut u = [0f32; 24];
                            u[..16].copy_from_slice(&vp.to_cols_array());
                            u[16..20].copy_from_slice(&[origin.x, origin.y, origin.z, inv]);
                            u[20..24].copy_from_slice(&[axis.x, axis.y, axis.z, 0.0]);
                            let o = (slot * 6 + f) * LSHADOW_FACE_STRIDE as usize;
                            face_data[o..o + 96].copy_from_slice(bytemuck::cast_slice(&u));
                        }
                        let signed_inv = if count == 1 { -inv } else { inv };
                        slot_data[slot * 100 + 96..slot * 100 + 100]
                            .copy_from_slice(&[origin.x, origin.y, origin.z, signed_inv]);
                        slot_faces.push((faces, count));
                    }
                    queue.write_buffer(&self.lshadow_slots_buf, 0, bytemuck::cast_slice(&slot_data));
                    queue.write_buffer(&ls.face_buf, 0, &face_data);
                    let far_p = rustudio_core::mech::EVSM_POS_EXP.exp() as f64;
                    let far_n = -(-rustudio_core::mech::EVSM_NEG_EXP).exp() as f64;
                    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: Some("light shadows"),
                        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                            view: &ls.moments_view,
                            depth_slice: None,
                            resolve_target: None,
                            ops: wgpu::Operations {
                                load: wgpu::LoadOp::Clear(wgpu::Color { r: far_p, g: far_p * far_p, b: far_n, a: far_n * far_n }),
                                store: wgpu::StoreOp::Store,
                            },
                        })],
                        depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                            view: &ls.depth_view,
                            depth_ops: Some(wgpu::Operations {
                                load: wgpu::LoadOp::Clear(1.0),
                                store: wgpu::StoreOp::Discard,
                            }),
                            stencil_ops: None,
                        }),
                        timestamp_writes: None,
                        occlusion_query_set: None,
                        multiview_mask: None,
                    });
                    pass.set_pipeline(lshadow_pipe);
                    pass.set_bind_group(0, &self.shadow_globals_bg, &[]);
                    pass.set_vertex_buffer(1, self.static_buf.slice(..));
                    // (one pass, only part meshes bind slot 0 in it)
                    let lbound: Bound = std::cell::Cell::new(UNBOUND);
                    let cols = rustudio_core::mech::LSHADOW_ATLAS / rustudio_core::mech::LSHADOW_FACE;
                    let face_px = rustudio_core::mech::LSHADOW_FACE;
                    let near = &mut scratch.lshadow_near;
                    let near_cutout = &mut scratch.lshadow_near_cutout;
                    for (&(slot, li), (faces, count)) in lshadow_slots.iter().zip(slot_faces.iter()) {
                        let light = &frame.lights[li];
                        // Include the range around the whole emitting rectangle.
                        let pos = Vec3::from_slice(&light.pos_range[..3]);
                        let range = light.pos_range[3] + light.extra[0].hypot(light.extra[1]);
                        let range_sq = range * range;
                        // The static cells the light reaches (reusing scratch indices).
                        near.clear();
                        near_cutout.clear();
                        for (bi, b) in self.st.batches.iter().enumerate() {
                            if b.pass != Pass::Opaque && b.pass != Pass::Cutout {
                                continue;
                            }
                            if (pos.clamp(b.lo, b.hi) - pos).length_squared() <= range_sq {
                                if b.pass == Pass::Opaque {
                                    near.push(bi);
                                } else {
                                    near_cutout.push(bi);
                                }
                            }
                        }
                        for f in 0..*count as u32 {
                            let face_planes = frustum(faces[f as usize].0);
                            let k = slot as u32 * 6 + f;
                            let (x, y) = ((k % cols) * face_px, (k / cols) * face_px);
                            pass.set_viewport(x as f32, y as f32, face_px as f32, face_px as f32, 0.0, 1.0);
                            pass.set_scissor_rect(x, y, face_px, face_px);
                            pass.set_pipeline(lshadow_pipe);
                            pass.set_bind_group(1, &ls.face_bg, &[k * LSHADOW_FACE_STRIDE as u32]);
                            for &bi in near.iter() {
                                let b = &self.st.batches[bi];
                                if !box_visible(&face_planes, b.lo, b.hi) {
                                    continue;
                                }
                                let draw_count = if cfg!(target_os = "android") {
                                    let r_min = (box_distance(pos, b.lo, b.hi) / (face_px as f32 * 0.5)) * 1.25;
                                    let radii = &self.st.radii[b.start as usize..(b.start + b.count) as usize];
                                    radii.partition_point(|r| *r >= r_min) as u32
                                } else {
                                    b.count
                                };
                                if draw_count == 0 {
                                    continue;
                                }
                                if let Some(mesh) = self.meshes.get(b.key.0) {
                                    rustudio_core::bench::perf::draw(rustudio_core::bench::perf::SHADOW, 1, (mesh.count / 3) as u64 * draw_count as u64);
                                    mesh.draw_bound(&mut pass, b.start..b.start + draw_count, &lbound);
                                }
                            }
                            if !near_cutout.is_empty() {
                                pass.set_pipeline(lshadow_cutout_pipe);
                                pass.set_bind_group(1, &ls.face_bg, &[k * LSHADOW_FACE_STRIDE as u32]);
                                let mut bound_t = usize::MAX;
                                for &bi in near_cutout.iter() {
                                    let b = &self.st.batches[bi];
                                    if !box_visible(&face_planes, b.lo, b.hi) {
                                        continue;
                                    }
                                    let draw_count = if cfg!(target_os = "android") {
                                        let r_min = (box_distance(pos, b.lo, b.hi) / (face_px as f32 * 0.5)) * 1.25;
                                        let radii = &self.st.radii[b.start as usize..(b.start + b.count) as usize];
                                        radii.partition_point(|r| *r >= r_min) as u32
                                    } else {
                                        b.count
                                    };
                                    if draw_count == 0 {
                                        continue;
                                    }
                                    if bound_t != b.key.1 {
                                        if let Some(bg) = self.textures.get(b.key.1) {
                                            pass.set_bind_group(2, bg, &[]);
                                            bound_t = b.key.1;
                                        } else {
                                            continue;
                                        }
                                    }
                                    if let Some(mesh) = self.meshes.get(b.key.0) {
                                        rustudio_core::bench::perf::draw(rustudio_core::bench::perf::SHADOW, 1, (mesh.count / 3) as u64 * draw_count as u64);
                                        mesh.draw_bound(&mut pass, b.start..b.start + draw_count, &lbound);
                                    }
                                }
                            }
                        }
                    }
                    }
                }
            }
        }
        crate::gpu_timing::mark(&mut encoder, "gpu: light shadows");
        // With terrain water in view the scene is drawn in three passes:
        // the opaque scene; then (after copying its colour) the water,
        // which looks through it; then decals and see-through parts.
        let has_glass = blended.iter().any(|e| (e.2.extra[0] as u32 & 7) == 3);
        // See-through Neon blends against the opaque snapshot too
        // (shader.wgsl neon_over_scene).
        let has_neon = blended.iter().any(|e| (e.2.extra[0] as u32 & 7) == 1);
        let split = water_seen || !water_runs.is_empty() || has_glass || has_neon;
        let mut calls = 0usize;
        // The mesh (slot 0 vertices and indices) and texture (group 1) the
        // current pass has bound, so runs of one mesh across cells bind it
        // once. `unbind` whenever a pass begins or anything else binds those.
        let bound_mesh: Bound = std::cell::Cell::new(UNBOUND);
        let bound_tex = std::cell::Cell::new(usize::MAX);
        let bound_pipe: std::cell::Cell<*const wgpu::RenderPipeline> = std::cell::Cell::new(std::ptr::null());
        let set_pipe = |pass: &mut wgpu::RenderPass, pipe: &wgpu::RenderPipeline| {
            if !std::ptr::eq(bound_pipe.get(), pipe) {
                pass.set_pipeline(pipe);
                bound_pipe.set(pipe);
            }
        };
        let unbind = || {
            bound_mesh.set(UNBOUND);
            bound_tex.set(usize::MAX);
            bound_pipe.set(std::ptr::null());
        };
        // One instanced draw per run of (mesh, texture).
        let draw = |pass: &mut wgpu::RenderPass,
                    key: (usize, usize),
                    range: std::ops::Range<u32>,
                    lod: usize,
                    calls: &mut usize| {
            let Some(mesh) = self.meshes.get(key.0) else {
                return;
            };
            let tex = if key.1 < self.textures.len() { key.1 } else { 0 };
            if bound_tex.get() != tex {
                pass.set_bind_group(1, &self.textures[tex], &[]);
                bound_tex.set(tex);
            }
            let corners = mesh.lod_corners(lod);
            let triangles = u64::from((corners.end - corners.start) / 3);
            let instances = u64::from(range.end - range.start);
            rustudio_core::bench::perf::draw(rustudio_core::bench::perf::SCENE, 1, triangles * instances);
            draw_top::add(0, key.0, triangles, instances);
            mesh.draw_bound_range(pass, range, corners, &bound_mesh);
            *calls += 1;
        };
        // Uncounted draw helper for auxiliary passes (env probe cube faces and
        // decal depth prepass) that do not contribute to Studio's main-view
        // SceneTriangleCount / SceneDrawcallCount.
        let draw_uncounted = |pass: &mut wgpu::RenderPass,
                              key: (usize, usize),
                              range: std::ops::Range<u32>,
                              lod: usize| {
            let Some(mesh) = self.meshes.get(key.0) else {
                return;
            };
            let tex = if key.1 < self.textures.len() { key.1 } else { 0 };
            if bound_tex.get() != tex {
                pass.set_bind_group(1, &self.textures[tex], &[]);
                bound_tex.set(tex);
            }
            let corners = mesh.lod_corners(lod);
            mesh.draw_bound_range(pass, range, corners, &bound_mesh);
        };
        let draw_scene_dynamic = |pass: &mut wgpu::RenderPass, key, range: std::ops::Range<u32>, calls: &mut usize| {
            let lod = scene_lod(key, &raw[range.start as usize..range.end as usize]);
            draw(pass, key, range, lod, calls);
        };
        let draw_dynamic_uncounted = |pass: &mut wgpu::RenderPass, key, range: std::ops::Range<u32>| {
            let lod = scene_lod(key, &raw[range.start as usize..range.end as usize]);
            draw_uncounted(pass, key, range, lod);
        };
        // Scene environment probe work (env_probe.rs): Studio draws one cube
        // face a frame at the probe box's centre (Studio; 90 degrees,
        // far 3000), the opaque scene without the sky, then builds the
        // pyramid and convolves mips 1 and 2.
        if let Some(pf) = frame.probe.as_ref() {
            for task in &pf.tasks {
                if let env_probe_gpu::Task::Face(f) = *task {
                    // (a face draws with the probe_samples set, made above for this frame)
                    let Some(pv) = probe_viewport else {
                        self.probe.store_face(device, &mut encoder, f);
                        continue;
                    };
                    let (fwd, up) = env_probe_gpu::face_basis(f);
                    let centre = pf.centre;
                    let fov = std::f32::consts::FRAC_PI_2;
                    let reverse = Mat4::perspective_rh(fov, 1.0, env_probe_gpu::FAR, rustudio_core::mech::NEAR);
                    let ordinary = Mat4::perspective_rh(fov, 1.0, rustudio_core::mech::NEAR, env_probe_gpu::FAR);
                    let view = Mat4::look_to_rh(centre, fwd, up);
                    let view_rel = Mat4::look_to_rh(Vec3::ZERO, fwd, up);
                    let mut pg = globals;
                    pg.view_proj = (reverse * view).to_cols_array_2d();
                    pg.inv_view_proj = (ordinary.as_dmat4() * view_rel.as_dmat4()).inverse().as_mat4().to_cols_array_2d();
                    pg.cam_pos = [centre.x, centre.y, centre.z, globals.cam_pos[3]];
                    pg.env_spec[3] = 0.0;
                    queue.write_buffer(&self.probe.globals_buf, 0, bytemuck::bytes_of(&pg));
                    let face_planes = frustum(ordinary * view);
                    {
                        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                            label: Some("env probe face"),
                            color_attachments: &[Some(self.probe.face_color())],
                            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                                view: &self.probe.face_depth,
                                depth_ops: Some(wgpu::Operations { load: wgpu::LoadOp::Clear(0.0), store: wgpu::StoreOp::Discard }),
                                stencil_ops: None,
                            }),
                            timestamp_writes: None,
                            occlusion_query_set: None,
                            multiview_mask: None,
                        });
                        pass.set_bind_group(0, &self.probe_globals_bg, &[]);
                        pass.set_bind_group(2, &target.glass_bg, &[]);
                        unbind();
                        let probe_lod_view = MeshLodView::new(centre, 1.0);
                        pass.set_vertex_buffer(1, self.static_buf.slice(..));
                        for b in self.st.batches.iter().filter(|b| b.pass == Pass::Opaque) {
                            if !box_visible(&face_planes, b.lo, b.hi) {
                                continue;
                            }
                            let lod = self.meshes.get(b.key.0).map_or(0, |m| {
                                m.scene_lod_in_box(
                                    probe_lod_view,
                                    &self.st.raw[b.start as usize..(b.start + b.count) as usize],
                                    Some((b.lo, b.hi)),
                                )
                            });
                            set_pipe(&mut pass, if self.culls_back(b.key.0) { &pv.opaque } else { &pv.opaque_two_sided });
                            draw_uncounted(&mut pass, b.key, b.start..b.start + b.count, lod);
                        }
                        for b in self.st.batches.iter().filter(|b| b.pass == Pass::Cutout) {
                            if !box_visible(&face_planes, b.lo, b.hi) {
                                continue;
                            }
                            let lod = self.meshes.get(b.key.0).map_or(0, |m| {
                                m.scene_lod_in_box(
                                    probe_lod_view,
                                    &self.st.raw[b.start as usize..(b.start + b.count) as usize],
                                    Some((b.lo, b.hi)),
                                )
                            });
                            set_pipe(&mut pass, if self.culls_back(b.key.0) { &pv.cutout } else { &pv.cutout_two_sided });
                            draw_uncounted(&mut pass, b.key, b.start..b.start + b.count, lod);
                        }
                        pass.set_vertex_buffer(1, self.instance_buf.slice(..));
                        for r in opaque_runs {
                            let lod = self.meshes.get(r.0.0).map_or(0, |m| {
                                m.scene_lod_in_box(probe_lod_view, &raw[r.1 as usize..r.2 as usize], None)
                            });
                            set_pipe(&mut pass, if self.culls_back(r.0.0) { &pv.opaque } else { &pv.opaque_two_sided });
                            draw_uncounted(&mut pass, r.0, r.1..r.2, lod);
                        }
                        for r in cutout_runs {
                            let lod = self.meshes.get(r.0.0).map_or(0, |m| {
                                m.scene_lod_in_box(probe_lod_view, &raw[r.1 as usize..r.2 as usize], None)
                            });
                            set_pipe(&mut pass, if self.culls_back(r.0.0) { &pv.cutout } else { &pv.cutout_two_sided });
                            draw_uncounted(&mut pass, r.0, r.1..r.2, lod);
                        }
                        if !self.terrain_chunks.is_empty() {
                            let mut bound = false;
                            for c in self.terrain_chunks.values() {
                                if box_visible(&face_planes, c.lo, c.hi) {
                                    if !bound {
                                        pass.set_pipeline(&pv.terrain);
                                        pass.set_bind_group(1, &self.terrain_bg, &[]);
                                        bound = true;
                                    }
                                    pass.set_vertex_buffer(0, c.vbuf.slice(..c.byte_len()));
                                    pass.draw(0..c.count, 0..1);
                                }
                            }
                        }
                    }
                    self.probe.store_face(device, &mut encoder, f);
                } else {
                    self.probe.encode(device, &mut encoder, *task);
                }
            }
        }
        crate::gpu_timing::mark(&mut encoder, "gpu: env probe");
        // Decals, then see-through parts back to front, then the hover overlay.
        // Studio's encoded blend (SeeThrough), when anything blends this frame.
        let has_cutout = !cutout_runs.is_empty()
            || static_ranges.iter().any(|r| r.0 == Pass::Cutout);
        let has_pre_split_see = !surface_decal_runs.is_empty() || has_cutout;
        let encoded = !viewport.see.linear
            && (has_pre_split_see
                || !decal_runs.is_empty()
                || !blend_runs.is_empty()
                || !overlay_runs.is_empty()
                || static_ranges.iter().any(|r| r.0 == Pass::Decal));
        let (pipe_trans, pipe_trans_culled, pipe_glass, pipe_glass_culled, pipe_overlay) = if encoded {
            (
                &viewport.see_pipes.transparent,
                &viewport.see_pipes.transparent_culled,
                &viewport.see_pipes.glass,
                &viewport.see_pipes.glass_culled,
                &viewport.see_pipes.overlay,
            )
        } else {
            let (lt, ltc) = match frame.quality
                .filter(|profile| profile.detail() < 2.0)
                .zip(viewport.transparent_low.as_ref())
            {
                Some((profile, pipes)) => {
                    let shadowed = usize::from(profile.shadow_tile_divisor() != 0);
                    (&pipes[shadowed][1], &pipes[shadowed][0])
                }
                None => (&viewport.transparent, &viewport.transparent_culled),
            };
            (lt, ltc, &viewport.glass, &viewport.glass_culled, &viewport.overlay)
        };
        let surface_decals = |pass: &mut wgpu::RenderPass, calls: &mut usize| {
            if !surface_decal_runs.is_empty() {
                unbind();
                set_pipe(pass, pipe_trans);
                pass.set_vertex_buffer(1, self.instance_buf.slice(..));
                for r in surface_decal_runs {
                    draw_scene_dynamic(pass, r.0, r.1..r.2, calls);
                }
                pass.set_bind_group(1, &self.textures[0], &[]);
                unbind();
            }
            if has_cutout {
                // Opaque SurfaceAppearance AlphaMode=Transparency (Cutout) parts:
                // opaque texels (>= 0.5) wrote scene depth in decal_depth; color
                // blends in Studio's sqrt-encoded pass (before split water/glass
                // copy so foliage shows through glass and water).
                unbind();
                pass.set_bind_group(2, &target.glass_bg, &[]);
                pass.set_vertex_buffer(1, self.static_buf.slice(..));
                for r in static_ranges.iter().filter(|r| r.0 == Pass::Cutout) {
                    set_pipe(pass, if self.culls_back(r.1 .0) {
                        pipe_trans_culled
                    } else {
                        pipe_trans
                    });
                    draw(pass, r.1, r.2..r.3, r.4, calls);
                }
                pass.set_vertex_buffer(1, self.instance_buf.slice(..));
                for r in cutout_runs {
                    set_pipe(pass, if self.culls_back(r.0 .0) {
                        pipe_trans_culled
                    } else {
                        pipe_trans
                    });
                    draw_scene_dynamic(pass, r.0, r.1..r.2, calls);
                }
                pass.set_bind_group(1, &self.textures[0], &[]);
                unbind();
            }
        };
        let see_through = |pass: &mut wgpu::RenderPass, calls: &mut usize| {
            unbind();
            pass.set_bind_group(2, &target.glass_bg, &[]);
            set_pipe(pass, pipe_trans);
            pass.set_vertex_buffer(1, self.static_buf.slice(..));
            for r in static_ranges.iter().filter(|r| r.0 == Pass::Decal) {
                draw(pass, r.1, r.2..r.3, r.4, calls);
            }
            pass.set_vertex_buffer(1, self.instance_buf.slice(..));
            for r in decal_runs {
                draw_scene_dynamic(pass, r.0, r.1..r.2, calls);
            }
            for r in blend_runs {
                set_pipe(pass, if r.1 < glass_end {
                    if self.culls_back(r.0 .0) { pipe_glass_culled } else { pipe_glass }
                } else if self.culls_back(r.0 .0) {
                    pipe_trans_culled
                } else {
                    pipe_trans
                });
                draw_scene_dynamic(pass, r.0, r.1..r.2, calls);
            }
            if !overlay_runs.is_empty() {
                set_pipe(pass, pipe_overlay);
                for r in overlay_runs {
                    draw_scene_dynamic(pass, r.0, r.1..r.2, calls);
                }
            }
        };
        let ssao_on = !self.caps.is_powervr()
            && frame.globals.ssao[3] >= 0.5
            && frame.quality.map_or_else(
                || rustudio_core::rustudio_settings::performance_value("ssao") != "off",
                |profile| profile.ssao(),
            );
        let keep_depth_after_last = ssao_on
            || self.need_depth_after_render
            || self.postfx.needs_depth(&self.last_postfx);
        let scene_pass = |encoder: &mut wgpu::CommandEncoder, label: &str, first: bool, last: bool, resolve: bool| {
            encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some(label),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &target.msaa,
                    depth_slice: None,
                    resolve_target: (resolve && samples > 1).then_some(&target.hdr_view),
                    ops: wgpu::Operations {
                        load: if first { wgpu::LoadOp::Clear(wgpu::Color::BLACK) } else { wgpu::LoadOp::Load },
                        store: if last && samples > 1 { wgpu::StoreOp::Discard } else { wgpu::StoreOp::Store },
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &target.depth,
                    depth_ops: Some(wgpu::Operations {
                        load: if first { wgpu::LoadOp::Clear(0.0) } else { wgpu::LoadOp::Load },
                        store: if last && !keep_depth_after_last { wgpu::StoreOp::Discard } else { wgpu::StoreOp::Store },
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            })
            .forget_lifetime()
        };
        // The see-through encoding: the MSAA scene copied in (per sample),
        // then a pass drawing into it with the scene's depth.
        let see_begin = |encoder: &mut wgpu::CommandEncoder| {
            let mut pass = encoder
                .begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("see-through"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &target.see,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT), store: wgpu::StoreOp::Store },
                    })],
                    depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                        view: &target.depth,
                        depth_ops: None,
                        stencil_ops: None,
                    }),
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                })
                .forget_lifetime();
            pass.set_pipeline(&viewport.see.encode);
            pass.set_bind_group(0, &self.globals_bg, &[]);
            pass.set_bind_group(1, &target.see_encode_bg, &[]);
            for &[x, y, w, h] in see_rects {
                pass.set_scissor_rect(x, y, w, h);
                pass.draw(0..3, 0..1);
            }
            pass.set_scissor_rect(0, 0, target.size[0], target.size[1]);
            pass.set_bind_group(2, &target.glass_bg, &[]);
            pass
        };
        // ... and the covered pixels decoded back into the scene (resolved);
        // the pass stays open for the editor's lines.
        let see_end = |encoder: &mut wgpu::CommandEncoder, last: bool| {
            let mut pass = scene_pass(encoder, "see-through decode", false, last, true);
            pass.set_pipeline(&viewport.see.decode);
            pass.set_bind_group(0, &self.globals_bg, &[]);
            pass.set_bind_group(1, &target.see_decode_bg, &[]);
            for &[x, y, w, h] in see_rects {
                pass.set_scissor_rect(x, y, w, h);
                pass.draw(0..3, 0..1);
            }
            // (the editor's lines follow over the whole view)
            pass.set_scissor_rect(0, 0, target.size[0], target.size[1]);
            pass
        };
        let lines = |pass: &mut wgpu::RenderPass| {
            if !frame.lines.is_empty() {
                pass.set_bind_group(0, &self.globals_bg, &[]);
                pass.set_bind_group(1, &self.textures[0], &[]);
                pass.set_pipeline(&viewport.lines);
                pass.set_vertex_buffer(0, self.line_buf.slice(..));
                pass.draw(0..frame.lines.len() as u32, 0..1);
                unbind();
            }
        };
        {
            // The encoded blends read MSAA directly. Resolve here only
            // when a later pass already needs the single-sample snapshot.
            let resolve = !encoded || (split && !has_pre_split_see);
            let mut pass = scene_pass(&mut encoder, "viewport", true, !split && !encoded, resolve);
            pass.set_bind_group(2, &target.glass_bg, &[]);
            pass.set_bind_group(0, &self.globals_bg, &[]);
            pass.set_bind_group(1, &self.textures[0], &[]);

            // Loaded meshes are two-sided unless mesh_cull_slot culls them
            // (file meshes, unless a MeshPart is DoubleSided: as Studio).
            let low_opaque = frame.quality.filter(|profile| profile.detail() < 2.0)
                .zip(viewport.opaque_low.as_ref());
            static NO_PLAIN: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
            let no_debug_view = viewport.opaque_plain.is_some() && frame.globals.sky_rot[2] <= 0.5 && !*NO_PLAIN.get_or_init(|| std::env::var_os("RUSTUDIO_NO_PLAIN_PIPELINE").is_some());
            let plain_spec = if no_debug_view { viewport.plain_for(device, spec_mask(&globals)) } else { None };
            let opaque_pipe_flags = |key: (usize, usize), all_low: bool, all_plain: bool| {
                let culls_back = self.culls_back(key.0);
                if all_low {
                    if let Some((profile, pipes)) = low_opaque {
                        let shadowed = usize::from(profile.shadow_tile_divisor() != 0);
                        return &pipes[shadowed][usize::from(!culls_back)];
                    }
                }
                // (texture mode 0 and no glass, water or ForceField kind:
                // the paths opaque_plain leaves out)
                if no_debug_view && all_plain {
                    if let Some(p) = &plain_spec {
                        return &p[usize::from(!culls_back)];
                    }
                    if let Some(p) = &viewport.opaque_plain {
                        return &p[usize::from(!culls_back)];
                    }
                }
                if culls_back {
                    &viewport.opaque
                } else {
                    &viewport.opaque_two_sided
                }
            };

            unbind();
            let gl_sky_first = self.caps.backend == wgpu::Backend::Gl;
            if gl_sky_first && frame.sky {
                pass.set_bind_group(0, &self.globals_bg, &[]);
                pass.set_bind_group(1, &self.textures[0], &[]);
                pass.set_bind_group(2, &target.glass_bg, &[]);
                pass.set_pipeline(&viewport.sky);
                pass.draw(0..3, 0..1);
                unbind();
            }
            pass.set_vertex_buffer(1, self.static_buf.slice(..));
            for r in static_ranges.iter().filter(|r| r.0 == Pass::Opaque) {
                set_pipe(&mut pass, opaque_pipe_flags(r.1, r.5, r.6));
                draw(&mut pass, r.1, r.2..r.3, r.4, &mut calls);
            }
            if !opaque_runs.is_empty() {
                pass.set_vertex_buffer(1, self.instance_buf.slice(..));
                for r in opaque_runs {
                    let instances = &raw[r.1 as usize..r.2 as usize];
                    let all_low = low_opaque.is_some() && instances.iter().all(raw_is_low_opaque);
                    let all_plain = !all_low && no_debug_view && instances.iter().all(raw_is_plain_opaque);
                    set_pipe(&mut pass, opaque_pipe_flags(r.0, all_low, all_plain));
                    draw_scene_dynamic(&mut pass, r.0, r.1..r.2, &mut calls);
                }
            }
            // Terrain chunks in view (sorted front-to-back for Early-Z / Mali HSR),
            // reusing FrameScratch buffers to avoid per-frame allocations.
            if !self.terrain_chunks.is_empty() || !self.terrain_grass.is_empty() {
                let visible_solid = &mut scratch.visible_solid;
                for (&key, c) in &self.terrain_chunks {
                    if box_visible(&planes, c.lo, c.hi)
                        && (frame.quality.is_none() || box_distance(cam, c.lo, c.hi) <= draw_distance)
                        && !self.occlusion.is_occluded(c.lo, c.hi)
                    {
                        let center = (c.lo + c.hi) * 0.5;
                        visible_solid.push((key, cam.distance_squared(center)));
                    }
                }
                let camera = Vec3::new(frame.globals.cam_pos[0], frame.globals.cam_pos[1], frame.globals.cam_pos[2]);
                let visible_grass = &mut scratch.visible_grass;
                for (&key, c) in &self.terrain_grass {
                    if !box_visible(&planes, c.lo, c.hi) {
                        continue;
                    }
                    if !c.grass_ranges.is_empty() && box_distance(camera, c.lo, c.hi) >= rustudio_core::mech::GRASS_RADIUS {
                        continue;
                    }
                    if (frame.quality.is_some() && box_distance(cam, c.lo, c.hi) > draw_distance)
                        || self.occlusion.is_occluded(c.lo, c.hi)
                    {
                        continue;
                    }
                    let center = (c.lo + c.hi) * 0.5;
                    visible_grass.push((key, cam.distance_squared(center)));
                }
                if !visible_solid.is_empty() || !visible_grass.is_empty() {
                    visible_solid.sort_unstable_by(|a, b| a.1.total_cmp(&b.1));
                    visible_grass.sort_unstable_by(|a, b| a.1.total_cmp(&b.1));
                    let use_low = globals.perf[3] > 0.5 && globals.perf[0] < 1.5;
                    pass.set_bind_group(1, &self.terrain_bg, &[]);
                    if !visible_solid.is_empty() {
                        let terrain = if use_low {
                            viewport.terrain_low.as_ref().unwrap_or(&viewport.terrain)
                        } else {
                            &viewport.terrain
                        };
                        pass.set_pipeline(terrain);
                        for &(key, _) in visible_solid.iter() {
                            let c = &self.terrain_chunks[&key];
                            rustudio_core::bench::perf::draw(rustudio_core::bench::perf::SCENE, 1, (c.count / 3) as u64);
                            draw_top::add(0, usize::MAX, (c.count / 3) as u64, 1);
                            pass.set_vertex_buffer(0, c.vbuf.slice(..c.byte_len()));
                            pass.draw(0..c.count, 0..1);
                        }
                    }
                    if !visible_grass.is_empty() {
                        let grass = if use_low {
                            viewport.grass_low.as_ref().unwrap_or(&viewport.grass)
                        } else {
                            &viewport.grass
                        };
                        let mut grass_pipe_bound = false;
                        for &(key, _) in visible_grass.iter() {
                            let c = &self.terrain_grass[&key];
                            if c.grass_ranges.is_empty() {
                                if !grass_pipe_bound {
                                    pass.set_pipeline(grass);
                                    grass_pipe_bound = true;
                                }
                                rustudio_core::bench::perf::draw(rustudio_core::bench::perf::SCENE, 1, (c.count / 3) as u64);
                                draw_top::add(0, usize::MAX, (c.count / 3) as u64, 1);
                                pass.set_vertex_buffer(0, c.vbuf.slice(..c.byte_len()));
                                pass.draw(0..c.count, 0..1);
                            } else {
                                let straddles = !box_inside(&planes, c.lo, c.hi);
                                let pad = Vec3::new(c.wind_pad, 0.0, c.wind_pad);
                                let mut vbuf_bound = false;
                                let mut drawn_verts = 0u32;
                                let mut run: Option<(u32, u32)> = None;
                                for range in &c.grass_ranges {
                                    let count = range.count(camera);
                                    if count == 0 {
                                        continue;
                                    }
                                    let rlo = range.lo - pad;
                                    let rhi = range.hi + pad;
                                    // Near-grass blades sink 100% underground at GRASS_NEAR_RADIUS (64 studs).
                                    if range.near && box_distance(camera, rlo, rhi) >= rustudio_core::mech::GRASS_NEAR_RADIUS {
                                        continue;
                                    }
                                    if straddles && !box_visible(&planes, rlo, rhi) {
                                        continue;
                                    }
                                    let end = range.start + count;
                                    match run {
                                        Some((_, ref mut run_end)) if *run_end == range.start => *run_end = end,
                                        Some((run_start, run_end)) => {
                                            if !grass_pipe_bound {
                                                pass.set_pipeline(grass);
                                                grass_pipe_bound = true;
                                            }
                                            if !vbuf_bound {
                                                pass.set_vertex_buffer(0, c.vbuf.slice(..c.byte_len()));
                                                vbuf_bound = true;
                                            }
                                            pass.draw(run_start..run_end, 0..1);
                                            run = Some((range.start, end));
                                        }
                                        None => run = Some((range.start, end)),
                                    }
                                    drawn_verts += count;
                                }
                                if let Some((run_start, run_end)) = run {
                                    if !grass_pipe_bound {
                                        pass.set_pipeline(grass);
                                        grass_pipe_bound = true;
                                    }
                                    if !vbuf_bound {
                                        pass.set_vertex_buffer(0, c.vbuf.slice(..c.byte_len()));
                                    }
                                    pass.draw(run_start..run_end, 0..1);
                                }
                                if drawn_verts > 0 {
                                    rustudio_core::bench::perf::draw(rustudio_core::bench::perf::SCENE, 1, (drawn_verts / 3) as u64);
                                    draw_top::add(0, usize::MAX, (drawn_verts / 3) as u64, 1);
                                }
                            }
                        }
                    }
                    pass.set_bind_group(1, &self.textures[0], &[]);
                    unbind();
                }
            }
            if frame.sky {
                // Depth-test sky and clouds against reversed-Z clear depth (0.0)
                // after opaque and terrain geometry so only uncovered sky samples
                // are shaded (0a108737), while cutout edges blend over sky + clouds.
                // On OpenGL ES, sky was already drawn first with CompareFunction::Always.
                pass.set_bind_group(0, &self.globals_bg, &[]);
                pass.set_bind_group(1, &self.textures[0], &[]);
                pass.set_bind_group(2, &target.glass_bg, &[]);
                let clouds_active = self.clouds[cloud_slot].as_ref().is_some_and(|c| frame.clouds.is_some() && c.is_active());
                if !gl_sky_first && !clouds_active {
                    pass.set_pipeline(&viewport.sky);
                    pass.draw(0..3, 0..1);
                }
                if let Some(c) = self.clouds[cloud_slot].as_ref().filter(|_| frame.clouds.is_some()) {
                    let globals_bg = self.sky_globals.as_ref().map_or(&self.globals_bg, |(_, bg)| bg);
                    c.draw_over_sky(device, &mut pass, globals_bg);
                    pass.set_bind_group(0, &self.globals_bg, &[]);
                    pass.set_bind_group(1, &self.textures[0], &[]);
                    pass.set_bind_group(2, &target.glass_bg, &[]);
                }
                unbind();
            }
            // Opaque authored decal texels and opaque cutout SurfaceAppearance
            // texels (>= 0.5) contribute scene depth while keeping the encoded
            // color pass for Studio-accurate blending on fractional edges.
            if has_cutout {
                pass.set_vertex_buffer(1, self.static_buf.slice(..));
                for r in static_ranges.iter().filter(|r| r.0 == Pass::Cutout) {
                    set_pipe(&mut pass, if self.culls_back(r.1 .0) {
                        &viewport.decal_depth_culled
                    } else {
                        &viewport.decal_depth
                    });
                    draw_uncounted(&mut pass, r.1, r.2..r.3, r.4);
                }
                if !cutout_runs.is_empty() {
                    pass.set_vertex_buffer(1, self.instance_buf.slice(..));
                    for r in cutout_runs {
                        set_pipe(&mut pass, if self.culls_back(r.0 .0) {
                            &viewport.decal_depth_culled
                        } else {
                            &viewport.decal_depth
                        });
                        draw_dynamic_uncounted(&mut pass, r.0, r.1..r.2);
                    }
                }
            }
            let has_blend_decals = blend_runs.iter().any(|r| {
                raw[r.1 as usize..r.2 as usize].iter().any(|part| part.extra[3] == DECAL_TEX_MODE)
            });
            if !surface_decal_runs.is_empty() || has_blend_decals {
                pass.set_vertex_buffer(1, self.instance_buf.slice(..));
                set_pipe(&mut pass, &viewport.decal_depth);
                for r in surface_decal_runs {
                    draw_dynamic_uncounted(&mut pass, r.0, r.1..r.2);
                }
                for r in blend_runs {
                    if raw[r.1 as usize..r.2 as usize].iter().any(|part| part.extra[3] == DECAL_TEX_MODE) {
                        set_pipe(&mut pass, if self.culls_back(r.0.0) {
                            &viewport.decal_depth_culled
                        } else {
                            &viewport.decal_depth
                        });
                        draw_dynamic_uncounted(&mut pass, r.0, r.1..r.2);
                    }
                }
            }
            if !encoded {
                surface_decals(&mut pass, &mut calls);
                lines(&mut pass);
                if !split {
                    see_through(&mut pass, &mut calls);
                }
            }
        }
        crate::gpu_timing::mark(&mut encoder, "gpu: scene (opaque, terrain, unencoded blends)");
        drop(r_scope);
        // Decals on solid hosts and opaque cutout SurfaceAppearances belong to
        // the opaque scene: draw before terrain water and glass read it.
        if encoded && split && has_pre_split_see {
            let mut pass = see_begin(&mut encoder);
            surface_decals(&mut pass, &mut calls);
            drop(pass);
            crate::gpu_timing::mark(&mut encoder, "gpu: see-through draws");
            drop(see_end(&mut encoder, false));
            crate::gpu_timing::mark(&mut encoder, "gpu: see-through decode (bounded)");
        }
        if split {
            encoder.copy_texture_to_texture(
                target.hdr.as_image_copy(),
                target.scene_copy.as_image_copy(),
                wgpu::Extent3d {
                    width: target.size[0],
                    height: target.size[1],
                    depth_or_array_layers: 1,
                },
            );
            crate::gpu_timing::mark(&mut encoder, "gpu: split scene copy");
            if water_seen || !water_runs.is_empty() {
                let u = viewport.water.uniforms(&frame.water, target.size);
                queue.write_buffer(&viewport.water.buf, 0, bytemuck::bytes_of(&u));
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("water"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &target.msaa,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Load,
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                        view: &target.water_depth,
                        depth_ops: Some(wgpu::Operations {
                            load: wgpu::LoadOp::Clear(0.0),
                            // Transient depth buffer: never sampled or loaded after the water pass.
                            store: wgpu::StoreOp::Discard,
                        }),
                        stencil_ops: None,
                    }),
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                pass.set_pipeline(&viewport.water.pipeline);
                pass.set_bind_group(0, &self.globals_bg, &[]);
                pass.set_bind_group(2, &target.water_bg, &[]);
                unbind();
                pass.set_vertex_buffer(1, self.instance_buf.slice(..));
                for r in water_runs {
                    draw_scene_dynamic(&mut pass, r.0, r.1..r.2, &mut calls);
                }
            }
            if water_seen || !water_runs.is_empty() {
                crate::gpu_timing::mark(&mut encoder, "gpu: terrain water");
            }
            // A separate immutable snapshot prevents sampling an active depth attachment.
            if has_glass {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("glass depth snapshot"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment { view: &target.glass_depth,
                        depth_slice: None, resolve_target: None,
                        ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::BLACK), store: wgpu::StoreOp::Store } })],
                    depth_stencil_attachment: None, timestamp_writes: None, occlusion_query_set: None, multiview_mask: None,
                });
                pass.set_pipeline(&viewport.glass_resolve);
                pass.set_bind_group(0, &self.globals_bg, &[]);
                pass.set_bind_group(1, &target.ssao_bgs[0], &[]);
                pass.draw(0..3, 0..1);
            }
            if !encoded {
                let mut pass = scene_pass(&mut encoder, "see-through", false, true, true);
                pass.set_bind_group(0, &self.globals_bg, &[]);
                see_through(&mut pass, &mut calls);
            }
        }
        if encoded {
            let mut pass = see_begin(&mut encoder);
            if !split {
                surface_decals(&mut pass, &mut calls);
            }
            see_through(&mut pass, &mut calls);
            drop(pass);
            crate::gpu_timing::mark(&mut encoder, "gpu: see-through draws");
            let mut pass = see_end(&mut encoder, true);
            lines(&mut pass);
            drop(pass);
            crate::gpu_timing::mark(&mut encoder, "gpu: see-through decode (bounded)");
        }
        // (only when something ran: an empty span would still read a few
        // nanoseconds of "see-through" in frames without any)
        if split || encoded {
            crate::gpu_timing::mark(&mut encoder, "gpu: water, glass, split see-through");
        }
        stats.draw_calls = calls;
        // SSAO, then its multiply into the scene.
        // Performance > Ambient occlusion Off skips both (a full-resolution
        // pass on a weak chip).
        if ssao_on {
            // On Android SSAO_FAST_APPLY uses direct multiplicative blending without
            // sampling scene_copy, eliminating a full-screen HDR copy every frame.
            if !cfg!(target_os = "android") {
                encoder.copy_texture_to_texture(target.hdr.as_image_copy(), target.scene_copy.as_image_copy(),
                    wgpu::Extent3d { width: target.size[0], height: target.size[1], depth_or_array_layers: 1 });
                crate::gpu_timing::mark(&mut encoder, "gpu: scene copy");
            }
            let steps: [(&str, &wgpu::RenderPipeline, usize, &wgpu::TextureView, bool); 5] = [
                ("ssao depth", &viewport.ssao_down, 0, &target.ssao_depth_view, true),
                ("ssao", &viewport.ssao_main, 1, &target.ssao_views[0], true),
                ("ssao blur across", &viewport.ssao_blur_x, 2, &target.ssao_views[1], true),
                ("ssao blur down", &viewport.ssao_blur_y, 3, &target.ssao_views[0], true),
                ("ssao apply", &viewport.ssao_apply, 2, &target.hdr_view, false),
            ];
            for (label, pipeline, bg, view, clear) in steps {
                static SKIP_SSAO_APPLY: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
                if label == "ssao apply" && *SKIP_SSAO_APPLY.get_or_init(|| std::env::var_os("RUSTUDIO_TERRAIN_CAPTURE_NO_AO").is_some() || std::env::var_os("RUSTUDIO_TERRAIN_CAPTURE_ID").is_some()) { continue; }
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some(label),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: if clear { wgpu::LoadOp::Clear(wgpu::Color::WHITE) } else { wgpu::LoadOp::Load },
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                pass.set_pipeline(pipeline);
                pass.set_bind_group(0, &self.globals_bg, &[]);
                pass.set_bind_group(1, &target.ssao_bgs[bg], &[]);
                pass.draw(0..3, 0..1);
            }
        }
        crate::gpu_timing::mark(&mut encoder, "gpu: ssao");
        if !self.defer_postfx {
            self.postfx.encode(
                device,
                queue,
                &mut encoder,
                &target.display_view,
                &self.last_postfx,
                true,
            );
        }
        self.probe.flush(queue);
        let r_scope = rustudio_core::bench::scope("r_finish");
        let commands = encoder.finish();
        drop(r_scope);
        if self.batch_frame_submit {
            self.pending_cmds.push(commands);
            self.pending_cloud_slot = Some(cloud_slot);
        } else {
            let r_scope = rustudio_core::bench::scope("r_submit");
            queue.submit([commands]);
            drop(r_scope);
            if let Some(c) = self.clouds[cloud_slot].as_mut() {
                c.after_submit();
            }
        }
        self.stats = stats;
        self.scratch = scratch;
        rustudio_core::bench::perf::end_frame(svc_t0.elapsed().as_secs_f64(), 0.0);
        draw_top::end_frame();
        self.texture_id
    }
}

const BUILTIN_MESHES: usize = 5;

impl Renderer {
    /// Get a mesh slot for this combination of culling and fidelity.
    /// Aliases share the original GPU allocation. Skinned slots belong to
    /// one part and can change culling in place.
    pub fn mesh_cull_slot(&mut self, index: u32, cull_back: bool, fidelity: MeshFidelity) -> u32 {
        let Some(m) = self.meshes.get_mut(index as usize + BUILTIN_MESHES) else { return index };
        let fidelity = if m.lod_offsets.is_none()
            || (fidelity == MeshFidelity::Automatic && m.high_quality_lods <= 1)
        {
            MeshFidelity::Precise
        } else {
            fidelity
        };
        if m.storage || (fidelity == m.fidelity && m.cull.is_none_or(|c| c == cull_back)) {
            m.cull = Some(cull_back);
            return index;
        }
        let key = (index, cull_back, fidelity);
        if let Some(&a) = self.cull_alias.get(&key) {
            return a;
        }
        let alias = Mesh { cull: Some(cull_back), fidelity, ..m.clone() };
        self.meshes.push(alias);
        let a = (self.meshes.len() - 1 - BUILTIN_MESHES) as u32;
        self.cull_alias.insert(key, a);
        a
    }

    /// Whether the mesh at this slot is drawn with back faces culled:
    /// built-in shapes always, loaded meshes when mesh_cull_slot says so.
    fn culls_back(&self, slot: usize) -> bool {
        slot < BUILTIN_MESHES || self.meshes.get(slot).is_some_and(|m| m.cull == Some(true))
    }

    /// Whether the slot's sides are known (built-in shapes, file meshes)
    /// rather than drawn two-sided for an unknown winding (CSG).
    fn culling_known(&self, slot: usize) -> bool {
        slot < BUILTIN_MESHES || self.meshes.get(slot).is_some_and(|m| m.cull.is_some())
    }
}

/// Index into `Renderer::meshes`: built-in shapes first, then loaded meshes.
/// The depth of each sun cascade's static casters (static cells and solid
/// terrain), kept while they and the cascade stay the same. A due cascade
/// copies it back (a full-tile depth write) and draws only this frame's
/// moving parts and the grass over it. The depth map is the nearest caster
/// per texel, whatever the order, so the result is the full redraw's. Studio
/// keeps its cascades too (tiled depth cache); on a low-end laptop
/// Place B redrew 1.3M static caster triangles a frame, Studio's Play drew
/// 60-68k (stats().ShadowsTriangleCount). RUSTUDIO_SHADOW_CACHE=0: off.
struct SunCache {
    bgl: wgpu::BindGroupLayout,
    pipe: wgpu::RenderPipeline,
    slots: [Option<SunCacheSlot>; crate::sun_shadow::CASCADES],
}

struct SunCacheSlot {
    /// The side planes of the caster box the cached depth was drawn for.
    planes: [glam::Vec4; 4],
    side: u32,
    view: wgpu::TextureView,
    bg: wgpu::BindGroup,
    key: Option<u64>,
}

impl SunCache {
    fn on() -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| std::env::var("RUSTUDIO_SHADOW_CACHE").ok().as_deref() != Some("0"))
    }

    fn new(device: &wgpu::Device) -> Self {
        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("sun cache"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: crate::gpu_caps::depth_sample_type(device),
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            }],
        });
        let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("sun cache"),
            source: wgpu::ShaderSource::Wgsl(
                crate::gpu_caps::shader_for(device, r#"
@group(0) @binding(0) var cached: texture_depth_2d;
@vertex
fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let uv = vec2<f32>(f32((i << 1u) & 2u), f32(i & 2u));
    return vec4<f32>(uv * 2.0 - 1.0, 0.0, 1.0);
}
@fragment
fn fs(@builtin(position) p: vec4<f32>) -> @builtin(frag_depth) f32 {
    return textureLoad(cached, vec2<i32>(p.xy), 0);
}
"#)
                .into(),
            ),
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("sun cache"),
            bind_group_layouts: &[Some(&bgl)],
            immediate_size: 0,
        });
        let pipe = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("sun cache restore"),
            layout: Some(&layout),
            vertex: wgpu::VertexState { module: &module, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
            primitive: Default::default(),
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH_FORMAT,
                depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::Always),
                stencil: Default::default(),
                bias: Default::default(),
            }),
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState { module: &module, entry_point: Some("fs"), compilation_options: Default::default(), targets: &[] }),
            multiview_mask: None,
            cache: crate::pipeline_cache::current(),
        });
        SunCache { bgl, pipe, slots: std::array::from_fn(|_| None) }
    }

    /// Drops the cached cascades that one of these changed casters reaches.
    fn invalidate(&mut self, spheres: &[(Vec3, f32)]) {
        for slot in self.slots.iter_mut().flatten() {
            if slot.key.is_some()
                && spheres.iter().any(|(c, r)| slot.planes.iter().all(|p| p.truncate().dot(*c) + p.w >= -r))
            {
                slot.key = None;
            }
        }
    }

    /// Cascade `ci`'s slot, at least `side` texels square.
    fn slot(&mut self, device: &wgpu::Device, ci: usize, side: u32) -> &mut SunCacheSlot {
        if self.slots[ci].as_ref().is_none_or(|s| s.side < side) {
            let tex = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("sun cascade cache"),
                size: wgpu::Extent3d { width: side, height: side, depth_or_array_layers: 1 },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: DEPTH_FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            });
            let view = tex.create_view(&Default::default());
            let bg = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("sun cache"),
                layout: &self.bgl,
                entries: &[wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::TextureView(&view) }],
            });
            self.slots[ci] = Some(SunCacheSlot { planes: [glam::Vec4::ZERO; 4], side, view, bg, key: None });
        }
        self.slots[ci].as_mut().expect("sun cache slot")
    }
}

/// RUSTUDIO_DRAW_TOP=N: every N frames, print the meshes with the most
/// triangles drawn per frame, per pass (a measurement switch).
mod draw_top {
    use std::cell::RefCell;
    use std::collections::HashMap;
    thread_local! {
        static ACC: RefCell<(u32, HashMap<(u8, usize), (u64, u64, u64)>)> = RefCell::new((0, HashMap::new()));
    }
    pub fn every() -> Option<u32> {
        static N: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
        *N.get_or_init(|| std::env::var("RUSTUDIO_DRAW_TOP").ok().and_then(|v| v.parse().ok()))
    }
    /// pass 0 scene, 1 + i sun cascade i; `tris` per instance.
    pub fn add(pass: u8, slot: usize, tris: u64, instances: u64) {
        if every().is_none() {
            return;
        }
        ACC.with(|a| {
            let mut a = a.borrow_mut();
            let e = a.1.entry((pass, slot)).or_default();
            e.0 += tris * instances;
            e.1 += instances;
            e.2 = tris;
        });
    }
    pub fn end_frame() {
        let Some(n) = every() else { return };
        ACC.with(|a| {
            let mut a = a.borrow_mut();
            a.0 += 1;
            if a.0 < n {
                return;
            }
            let frames = a.0 as f64;
            for pass in [0u8, 1, 2, 3, 4] {
                let mut v: Vec<_> = a.1.iter().filter(|e| e.0 .0 == pass).map(|(k, e)| (k.1, *e)).collect();
                let total: u64 = v.iter().map(|e| e.1 .0).sum();
                v.sort_by_key(|e| std::cmp::Reverse(e.1 .0));
                eprintln!("DRAWTOP pass={} ktris/frame={:.0} meshes={}", ["scene", "cascade0", "cascade1", "cascade2", "cascade3"][pass as usize], total as f64 / frames / 1e3, v.len());
                for (slot, (t, i, per)) in v.iter().take(15) {
                    eprintln!("DRAWTOP   slot {slot:6} tris/inst {per:7} inst/frame {:8.1} ktris/frame {:8.1}", *i as f64 / frames, *t as f64 / frames / 1e3);
                }
            }
            a.0 = 0;
            a.1.clear();
        });
    }
}

fn mesh_slot(p: &PartDraw) -> usize {
    match p.custom_mesh {
        Some(i) => BUILTIN_MESHES + i as usize,
        None => p.mesh as usize,
    }
}

impl Renderer {
    /// Uploads a triangle list (positions in the unit box, normals scaled to
    /// match) and returns its index for [`PartDraw::custom_mesh`].
    pub fn add_mesh(
        &mut self,
        device: &wgpu::Device,
        positions: &[Vec3],
        normals: &[Vec3],
        uvs: &[glam::Vec2],
    ) -> u32 {
        self.add_mesh_colored(device, positions, normals, uvs, &[])
    }

    /// `add_mesh` with per-vertex colours (sRGB 0..1, alpha 1), or none.
    pub fn add_mesh_colored(
        &mut self,
        device: &wgpu::Device,
        positions: &[Vec3],
        normals: &[Vec3],
        uvs: &[glam::Vec2],
        colors: &[glam::Vec4],
    ) -> u32 {
        self.add_mesh_projected(device, positions, normals, uvs, colors, &[])
    }

    pub fn add_mesh_projected(
        &mut self, device: &wgpu::Device, positions: &[Vec3], normals: &[Vec3],
        uvs: &[glam::Vec2], colors: &[glam::Vec4], planes: &[glam::Vec4],
    ) -> u32 {
        self.add_mesh_with(device, positions, normals, uvs, colors, planes, false)
    }

    /// Upload all levels together. The ordinary draw and collision-independent
    /// tools use the first range. Scene batches may choose another range.
    #[allow(clippy::too_many_arguments)]
    pub fn add_mesh_lods(
        &mut self,
        device: &wgpu::Device,
        positions: &[Vec3],
        normals: &[Vec3],
        uvs: &[glam::Vec2],
        colors: &[glam::Vec4],
        planes: &[glam::Vec4],
        lods: &rustudio_core::mesh::MeshLods,
    ) -> u32 {
        let index = self.add_mesh_projected(device, positions, normals, uvs, colors, planes);
        let mesh = &mut self.meshes[index as usize + BUILTIN_MESHES];
        if let [0, first_end, _, ..] = lods.face_offsets.as_slice() {
            if mesh.count as usize == positions.len() {
                mesh.count = first_end * 3;
                mesh.high_quality_lods = lods.high_quality_count.max(1);
                mesh.lod_offsets = Some(lods.face_offsets.iter().map(|offset| offset * 3).collect());
                let lod0 = &positions[..(*first_end as usize * 3)];
                mesh.bounds = Some(lod0.iter().fold(
                    (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)),
                    |(lo, hi), point| (lo.min(*point), hi.max(*point)),
                ));
            } else {
                // The combined geometry may exceed the device buffer limit
                // even when LOD0 fits. Keep the full-detail draw available.
                let end = *first_end as usize * 3;
                let retry = self.add_mesh_projected(
                    device, &positions[..end], &normals[..end], &uvs[..end],
                    colors.get(..end).unwrap_or(&[]), &planes[..end],
                );
                let full = self.meshes.pop().expect("LOD0 upload creates a mesh slot");
                debug_assert_eq!(retry, index + 1);
                self.meshes[index as usize + BUILTIN_MESHES] = full;
            }
        }
        index
    }

    /// `add_mesh_projected`; `storage` also lets the skinning pass write it.
    #[allow(clippy::too_many_arguments)]
    fn add_mesh_with(
        &mut self, device: &wgpu::Device, positions: &[Vec3], normals: &[Vec3],
        uvs: &[glam::Vec2], colors: &[glam::Vec4], planes: &[glam::Vec4], storage: bool,
    ) -> u32 {
        let verts: Vec<Vertex> = positions
            .iter()
            .zip(normals)
            .enumerate()
            .map(|(i, (p, n))| Vertex {
                pos: p.to_array(),
                normal: n.to_array(),
                projection: planes.get(i).map(|p| p.to_array()).unwrap_or([0.0; 4]),
                uv: uvs.get(i).map(|u| u.to_array()).unwrap_or([0.0, 0.0]),
                color: colors.get(i).map(|c| c.to_array()).unwrap_or([0.0; 4]),
            })
            .collect();
        // (a skinning slot stays a list: the compute pass writes corners)
        let max_storage = self.caps.limits.max_storage_buffer_binding_size as usize;
        let storage_bytes = verts.len().saturating_mul(std::mem::size_of::<Vertex>());
        let use_storage = storage && !verts.is_empty() && storage_bytes <= max_storage;
        let mesh = if use_storage {
            let vbuf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("loaded mesh"),
                contents: bytemuck::cast_slice(&verts),
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::STORAGE,
            });
            Mesh { vbuf, base_vertex: 0, first_index: 0, bind_key: fresh_bind_key(), _pool_range: None, count: verts.len() as u32, lod_offsets: None, high_quality_lods: 1, fidelity: MeshFidelity::Precise, ibuf: None, remap: None, bounds: None, cull: None, storage: true, occluder: None }
        } else {
            Mesh::upload_pooled(&mut self.pool, device, "loaded mesh", &verts, wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST, None)
        };
        self.meshes.push(mesh);
        (self.meshes.len() - 1 - BUILTIN_MESHES) as u32
    }

    /// Uploads ready-made vertices (an EditableMesh's live copy,
    /// runtime/editable.rs) and returns the index for `custom_mesh`.
    pub fn add_mesh_vertices(&mut self, device: &wgpu::Device, verts: &[Vertex]) -> u32 {
        let vbuf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("live mesh"),
            contents: bytemuck::cast_slice(verts),
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        });
        self.meshes.push(Mesh { vbuf, base_vertex: 0, first_index: 0, bind_key: fresh_bind_key(), _pool_range: None, count: verts.len() as u32, lod_offsets: None, high_quality_lods: 1, fidelity: MeshFidelity::Precise, ibuf: None, remap: None, bounds: None, cull: None, storage: false, occluder: None });
        (self.meshes.len() - 1 - BUILTIN_MESHES) as u32
    }

    /// Overwrites vertices `first..` of loaded mesh `index` in place (no new
    /// buffer, only these bytes go up). False when they don't fit.
    pub fn write_mesh_vertices(&mut self, queue: &wgpu::Queue, index: u32, first: u32, verts: &[Vertex]) -> bool {
        self.pool.flush();
        self.mesh_gen += 1;
        let Some(m) = self.meshes.get(index as usize + BUILTIN_MESHES) else { return false };
        // (an indexed mesh has no corner layout to patch: the caller reloads
        // it through the live path, which keeps a list)
        if m.storage || m.ibuf.is_some() || first as usize + verts.len() > m.count as usize {
            return false;
        }
        if !verts.is_empty() {
            queue.write_buffer(&m.vbuf, (m.base_vertex as u64 + first as u64) * std::mem::size_of::<Vertex>() as u64, bytemuck::cast_slice(verts));
            rustudio_core::bench::add("live_mesh_bytes", 0.0, (verts.len() * std::mem::size_of::<Vertex>()) as u64);
            // (the box grows to hold the new vertices: it stays a box the
            // mesh is inside, for culling and screen bounds)
            if let Some(m) = self.meshes.get_mut(index as usize + BUILTIN_MESHES) {
                m.bounds = verts.iter().fold(m.bounds, |b, v| {
                    let p = Vec3::from(v.pos);
                    Some(b.map_or((p, p), |(lo, hi)| (lo.min(p), hi.max(p))))
                });
            }
        }
        true
    }

    /// Rewrites loaded mesh `index` whole from these arrays (the same
    /// layout `add_mesh_projected` builds), in place. A skinning slot gets
    /// its rest pose here and is queued for the compute pass again with the
    /// palette it already holds. False when the sizes differ.
    #[allow(clippy::too_many_arguments)]
    pub fn rewrite_mesh(
        &mut self, queue: &wgpu::Queue, index: u32, positions: &[Vec3], normals: &[Vec3],
        uvs: &[glam::Vec2], colors: &[glam::Vec4], projection: [f32; 4],
    ) -> bool {
        self.pool.flush();
        self.mesh_gen += 1;
        let Some(m) = self.meshes.get(index as usize + BUILTIN_MESHES) else { return false };
        if m.corners() as usize != positions.len() || normals.len() != positions.len() {
            return false;
        }
        let projection = if m.storage { [0.0; 4] } else { projection };
        let verts: Vec<Vertex> = positions
            .iter()
            .zip(normals)
            .enumerate()
            .map(|(i, (p, n))| Vertex {
                pos: p.to_array(),
                normal: n.to_array(),
                projection,
                uv: uvs.get(i).map(|u| u.to_array()).unwrap_or([0.0, 0.0]),
                color: colors.get(i).map(|c| c.to_array()).unwrap_or([0.0; 4]),
            })
            .collect();
        let Some(verts) = m.contents(&verts) else { return false };
        queue.write_buffer(&m.vbuf, m.base_vertex as u64 * std::mem::size_of::<Vertex>() as u64, bytemuck::cast_slice(&verts));
        rustudio_core::bench::add("live_mesh_bytes", 0.0, (verts.len() * std::mem::size_of::<Vertex>()) as u64);
        let storage = m.storage;
        // (every vertex is new: the box is theirs)
        let bounds = verts.iter().fold(None, |b: Option<(Vec3, Vec3)>, v| {
            let p = Vec3::from(v.pos);
            Some(b.map_or((p, p), |(lo, hi)| (lo.min(p), hi.max(p))))
        });
        if let Some(m) = self.meshes.get_mut(index as usize + BUILTIN_MESHES) {
            m.bounds = bounds;
        }
        if storage {
            self.skin.again(index);
        }
        true
    }

    /// A skinned part's mesh slot deformed on the GPU (skin_gpu.rs): the
    /// slot `index` when it is one made for skinning with the same corner
    /// count, else a new one holding the mesh at rest (uvs, colours); then
    /// this frame's palette is queued for the compute pass. Returns the
    /// index to draw with.
    pub fn skin_mesh(
        &mut self, device: &wgpu::Device, queue: &wgpu::Queue, index: Option<u32>,
        req: &crate::skin_gpu::Request,
    ) -> u32 {
        let base = req.base;
        let ok = index
            .and_then(|i| self.meshes.get(i as usize + BUILTIN_MESHES))
            .is_some_and(|m| m.storage && m.count as usize == base.positions.len());
        let idx = match index {
            Some(i) if ok => i,
            _ => {
                if let Some(i) = index {
                    self.skin.drop_slot(i);
                }
                let i = self.add_mesh_with(device, &base.positions, &base.normals, &base.uvs, &base.colors, &[], true);
                let b = base.positions.len() as u64 * std::mem::size_of::<Vertex>() as u64;
                self.skin.bytes += b;
                rustudio_core::bench::add("skin_upload_bytes", 0.0, b);
                i
            }
        };
        let m = &self.meshes[idx as usize + BUILTIN_MESHES];
        if m.storage {
            self.skin.queue(device, queue, idx, &m.vbuf, m.bind_key, req);
        }
        idx
    }

    /// GPU bytes written for skinning since the last call (bench).
    pub fn take_skin_bytes(&mut self) -> u64 {
        self.skin.take_bytes()
    }

    /// Rewrites a loaded mesh's vertices in place (skinned parts re-upload
    /// their deformed copy, skin.rs), or adds a new mesh when `index` is
    /// None or its size differs. Returns the index to draw with.
    pub fn set_mesh(
        &mut self, device: &wgpu::Device, queue: &wgpu::Queue, index: Option<u32>,
        positions: &[Vec3], normals: &[Vec3], uvs: &[glam::Vec2], colors: &[glam::Vec4],
    ) -> u32 {
        self.pool.flush();
        self.mesh_gen += 1;
        let slot = index.map(|i| i as usize + BUILTIN_MESHES);
        match (index, slot.and_then(|s| self.meshes.get_mut(s))) {
            (Some(i), Some(m)) if m.count == 0 || m.corners() as usize == positions.len() => {
                let verts: Vec<Vertex> = positions
                    .iter()
                    .zip(normals)
                    .enumerate()
                    .map(|(i, (p, n))| Vertex {
                        pos: p.to_array(),
                        normal: n.to_array(),
                        projection: [0.0; 4],
                        uv: uvs.get(i).map(|u| u.to_array()).unwrap_or([0.0, 0.0]),
                        color: colors.get(i).map(|c| c.to_array()).unwrap_or([0.0; 4]),
                    })
                    .collect();
                if m.count == 0 {
                    // A new pose can share enough corners to fit. Keep the
                    // same slot even when the upload still exceeds the limit.
                    if !verts.is_empty() {
                        let usage = wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST;
                        if let Some(mesh) = Mesh::try_upload(device, "loaded mesh", &verts, usage, m.cull) {
                            *m = mesh;
                        }
                    }
                    return i;
                }
                match m.contents(&verts) {
                    Some(verts) => {
                        queue.write_buffer(&m.vbuf, m.base_vertex as u64 * std::mem::size_of::<Vertex>() as u64, bytemuck::cast_slice(&verts));
                        i
                    }
                    None => self.add_mesh_colored(device, positions, normals, uvs, colors),
                }
            }
            _ => self.add_mesh_colored(device, positions, normals, uvs, colors),
        }
    }
}

/// Sort / batch key: mesh slot, then texture.
fn draw_key(p: &PartDraw) -> (usize, usize) {
    (
        mesh_slot(p),
        if p.tex_mode == TexMode::None {
            0
        } else {
            p.texture.unwrap_or(0) as usize
        },
    )
}

const DECAL_TEX_MODE: f32 = 2.0;
const CUTOUT_TEX_MODE: f32 = 4.0;

fn tex_mode(p: &PartDraw) -> f32 {
    match (p.tex_mode, p.texture) {
        (_, None) | (TexMode::None, _) => 0.0,
        (TexMode::Over, Some(_)) => 1.0,
        (TexMode::Decal, Some(_)) => DECAL_TEX_MODE,
        (TexMode::Opaque, Some(_)) => 3.0,
        (TexMode::Cutout, Some(_)) => CUTOUT_TEX_MODE,
        (TexMode::OpaqueTinted, Some(_)) => 5.0,
        (TexMode::TintMask, Some(_)) => 6.0,
    }
}

impl Renderer {
    /// Adds or updates one part's draws. Parts that keep changing place move
    /// to the per-frame list; colour-only changes update the static slot.
    pub fn set_item(&mut self, r: Ref, mut draws: Vec<PartDraw>) {
        self.items_generation = self.items_generation.wrapping_add(1);
        // Studio seeds material offsets from an allocation address. A DOM
        // referent supplies the equivalent stable per-instance identity here.
        let identity = {
            use std::hash::{Hash, Hasher};
            let mut h = rustc_hash::FxHasher::default();
            r.hash(&mut h);
            h.finish()
        };
        for d in &mut draws {
            if d.mat_layer >= 0 && d.custom_mesh.is_none() && d.tex_mode == TexMode::None {
                // Studio returns no offset for a MaterialVariant.
                let variant = self.materials.cpu.get(d.mat_layer as usize)
                    .is_some_and(|m| rustudio_core::texture_pack::is_variant_pack(m.pack));
                let off = if variant { [0.0; 2] } else { crate::matpack::uv_offset(d.size, d.material_id, identity) };
                d.uvt[2] = off[0];
                d.uvt[3] = off[1];
            }
        }
        if let Some(layer) = self.vf.layer_of.get(&r).copied() {
            // A ViewportFrame's part: drawn by its frame's pass only.
            let bias = bias_of(&draws);
            self.vf.touch(layer);
            self.vf.prepare(layer, r, &draws, bias);
            self.items.insert(r, Item { draws, bias, state: ItemState::Dynamic, moved: Instant::now() });
            return;
        }
        let Renderer {
            items,
            st,
            per_frame,
            dyn_occluders,
            pending,
            pending_at,
            dyn_caster_gen,
            ..
        } = self;
        let has_dyn_occ = draws.iter().any(|d| {
            shows(d)
                && pass_of(d) == Some(Pass::Opaque)
                && d.alpha >= 0.999
                && d.size.max_element() >= 5.0
                && d.size.min_element() >= 0.4
        });
        let static_ok = draws.iter().all(|d| !shows(d) || pass_of(d).is_some());
        let has_caster = draws.iter().any(|d| shows(d) && matches!(pass_of(d), Some(Pass::Opaque | Pass::Cutout)));
        let Some(item) = items.get_mut(&r) else {
            let bias = bias_of(&draws);
            items.insert(
                r,
                Item {
                    draws,
                    bias,
                    state: ItemState::Pending,
                    moved: Instant::now(),
                },
            );
            per_frame.insert(r);
            if has_dyn_occ {
                dyn_occluders.insert(r);
            }
            *pending += 1;
            if has_caster {
                *dyn_caster_gen = dyn_caster_gen.wrapping_add(1);
            }
            // Settle time counts from the first waiting part: a game that
            // spawns something every few frames would otherwise never settle.
            pending_at.get_or_insert_with(Instant::now);
            return;
        };
        let had_caster = item.draws.iter().any(|d| shows(d) && matches!(pass_of(d), Some(Pass::Opaque | Pass::Cutout)));
        let same_place = item.draws.len() == draws.len()
            && item.draws.iter().zip(&draws).all(|(a, b)| {
                near_xf(&a.xf, &b.xf)
                    && a.size == b.size
                    && pass_of(a) == pass_of(b)
                    && draw_key(a) == draw_key(b)
                    && shows(a) == shows(b)
            });
        item.draws = draws;
        update_item_slots(r, item, st, per_frame, pending, same_place, static_ok);
        let is_static = matches!(item.state, ItemState::Static(_));
        if is_static || !has_dyn_occ {
            dyn_occluders.remove(&r);
        } else {
            dyn_occluders.insert(r);
        }
        if !is_static && !same_place && (has_caster || had_caster) {
            *dyn_caster_gen = dyn_caster_gen.wrapping_add(1);
        }
    }

    /// Apply the host transform to draws whose geometry and materials are
    /// already resolved.
    pub fn move_item(&mut self, r: Ref, old: Xform, new: Xform) -> bool {
        self.items_generation = self.items_generation.wrapping_add(1);
        let inv = old.rot.transpose();
        let transform = |xf: Xform| Xform {
            pos: new.pos + new.rot * (inv * (xf.pos - old.pos)),
            rot: new.rot * (inv * xf.rot),
        };
        if self.vf.layer_of.contains_key(&r) {
            let Some(draws) = self.item_draws(r) else {
                return false;
            };
            let draws = draws
                .iter()
                .map(|d| PartDraw { xf: transform(d.xf), ..*d })
                .collect();
            self.set_item(r, draws);
            return true;
        }

        let Some(item) = self.items.get_mut(&r) else {
            return false;
        };
        let mut same_place = true;
        for draw in &mut item.draws {
            let xf = transform(draw.xf);
            same_place &= near_xf(&draw.xf, &xf);
            draw.xf = xf;
        }
        update_item_slots(
            r, item, &mut self.st, &mut self.per_frame, &mut self.pending, same_place, true,
        );
        let is_static = matches!(item.state, ItemState::Static(_));
        let has_caster = item.draws.iter().any(|d| shows(d) && matches!(pass_of(d), Some(Pass::Opaque | Pass::Cutout)));
        if !is_static && !same_place && has_caster {
            self.dyn_caster_gen = self.dyn_caster_gen.wrapping_add(1);
        }
        if !is_static
            && item.draws.iter().any(|d| {
                shows(d)
                    && pass_of(d) == Some(Pass::Opaque)
                    && d.alpha >= 0.999
                    && d.size.max_element() >= 5.0
                    && d.size.min_element() >= 0.4
            })
        {
            self.dyn_occluders.insert(r);
        }
        true
    }

    /// Dynamic parts that stopped changing go back to Pending, so the next
    /// static rebuild batches them again (a part moved once by a script, or
    /// whose mesh finished loading, is not per-frame for the session).
    fn requeue_quiet(&mut self) {
        if self.last_quiet_scan.elapsed().as_secs_f32() < 1.0 {
            return;
        }
        self.last_quiet_scan = Instant::now();
        if std::env::var_os("RUSTUDIO_ITEMS_DIAG").is_some() {
            let (mut dynamic, mut pending, mut recent, mut blend) = (0, 0, 0, 0);
            for r in &self.per_frame {
                let Some(item) = self.items.get(r) else { continue };
                match item.state {
                    ItemState::Dynamic => dynamic += 1,
                    ItemState::Pending => pending += 1,
                    _ => {}
                }
                if item.moved.elapsed().as_secs_f32() < rustudio_core::mech::DYNAMIC_SETTLE_S {
                    recent += 1;
                }
                if !item.draws.iter().all(|d| !shows(d) || pass_of(d).is_some()) {
                    blend += 1;
                }
            }
            eprintln!("ITEMS per_frame={} dynamic={dynamic} pending={pending} moved_recently={recent} not_static_ok={blend} draws={}", self.per_frame.len(),
                self.per_frame.iter().filter_map(|r| self.items.get(r)).map(|i| i.draws.len()).sum::<usize>());
        }
        let mut n = 0;
        for r in &self.per_frame {
            let Some(item) = self.items.get_mut(r) else { continue };
            if item.state == ItemState::Dynamic
                && item.moved.elapsed().as_secs_f32() >= rustudio_core::mech::DYNAMIC_SETTLE_S
                && item.draws.iter().all(|d| !shows(d) || pass_of(d).is_some())
            {
                item.state = ItemState::Pending;
                n += 1;
            }
        }
        if n > 0 {
            self.pending += n;
            self.pending_at.get_or_insert_with(Instant::now);
        }
    }

    pub fn remove_item(&mut self, r: Ref) {
        self.items_generation = self.items_generation.wrapping_add(1);
        if self.vf.layer_of.contains_key(&r) {
            self.set_layer(r, None);
            return;
        }
        let Some(item) = self.items.remove(&r) else {
            return;
        };
        match item.state {
            ItemState::Static(slots) => {
                for s in slots {
                    if s != u32::MAX {
                        let old = raw_sphere(&self.st.raw[s as usize], self.st.radii[s as usize]);
                        self.st.caster_dirty.push(old);
                        self.st.raw[s as usize] = HIDDEN;
                        let bi = self.st.batches.partition_point(|b| b.start + b.count <= s);
                        if let Some(b) = self.st.batches.get_mut(bi) {
                            b.has_hidden = true;
                        }
                        self.st.writes.push(s);
                        self.st.caster_writes = true;
                        self.st.hidden += 1;
                    }
                }
            }
            ItemState::Pending => {
                self.pending = self.pending.saturating_sub(1);
                if item.draws.iter().any(|d| shows(d) && matches!(pass_of(d), Some(Pass::Opaque | Pass::Cutout))) {
                    self.dyn_caster_gen = self.dyn_caster_gen.wrapping_add(1);
                }
            }
            ItemState::Dynamic => {
                if item.draws.iter().any(|d| shows(d) && matches!(pass_of(d), Some(Pass::Opaque | Pass::Cutout))) {
                    self.dyn_caster_gen = self.dyn_caster_gen.wrapping_add(1);
                }
            }
        }
        self.per_frame.remove(&r);
        self.dyn_occluders.remove(&r);
    }

    pub fn clear_items(&mut self) {
        self.items_generation = self.items_generation.wrapping_add(1);
        let layered = &self.vf.layer_of;
        self.items.retain(|r, _| layered.contains_key(r));
        self.per_frame.clear();
        self.dyn_occluders.clear();
        self.st = StaticLayout::default();
        self.static_gen += 1;
        self.caster_gen += 1;
        self.dyn_caster_gen = self.dyn_caster_gen.wrapping_add(1);
        self.pending = 0;
        self.pending_at = None;
    }

    /// Forces all sun shadow cascades and local light shadows to redraw on the
    /// next frame (e.g. immediately after completing a 3D editor drag/rotate/scale).
    pub fn invalidate_shadows(&mut self) {
        self.caster_gen = self.caster_gen.wrapping_add(1);
        self.dyn_caster_gen = self.dyn_caster_gen.wrapping_add(1);
        if let Some(sun) = self.sun.as_mut() {
            sun.forget();
        }
        if let Some(ls) = self.lshadow.as_mut() {
            ls.key = None;
        }
    }

    /// Whether any sun shadow cascade is still behind the latest dynamic-caster
    /// move (used by the 3D editor to request a catch-up repaint before going idle).
    pub fn caps(&self) -> &crate::gpu_caps::GpuCaps {
        &self.caps
    }

    /// Releases transient offscreen viewport/PostFX/shadow-cache GPU targets when backgrounded
    /// so Android's unified memory / LMK keeps the process alive. Rebuilt lazily on resume.
    pub fn release_transient_targets(&mut self, rs: &egui_wgpu::RenderState) {
        self.target = None;
        if let Some(id) = self.texture_id.take() {
            rs.renderer.write().free_texture(&id);
        }
        self.postfx.release_targets();
        self.sun_cache.slots = [None, None, None, None];
        if self.lshadow.take().is_some() {
            self.rebind_globals(&rs.device);
        }
        for h in &mut self.highlight {
            if let Some(hp) = h.as_mut() {
                hp.clear_target();
            }
        }
        for ci in &mut self.clouds {
            if let Some(c) = ci.as_mut() {
                c.idle();
            }
        }
        self.drain_pending_free_textures(rs);
        let mut vf_layers: Vec<Ref> = self.vf_tracked.drain().collect();
        vf_layers.extend(self.vf.layer_of.values().copied());
        let mut freed = HashSet::new();
        for layer in vf_layers {
            if freed.insert(layer) {
                if let Some((id, _)) = self.vf_texture(layer) {
                    rs.renderer.write().free_texture(&id);
                    crate::world_gui::unregister_native(id);
                }
            }
        }
        self.clear_layered_items();
        self.vf = vf::Layers::default();
        self.world_gui = [None, None, None];
        self.pool.evict_empty_trailing();
        self.scratch.shrink();
        self.last_lights_bytes.clear();
        self.last_lights_bytes.shrink_to_fit();
        self.last_lines_bytes.clear();
        self.last_lines_bytes.shrink_to_fit();
        self.last_instance_bytes.clear();
        self.last_instance_bytes.shrink_to_fit();
        let _ = rs.device.poll(wgpu::PollType::Poll);
    }

    /// Records ViewportFrame layer Refs whose targets were rendered so cleanup frees
    /// all `vf.targets` entries (including frames with no parts in `vf.layer_of`).
    pub fn track_vf_layers(&mut self, layers: impl IntoIterator<Item = Ref>) {
        self.vf_tracked.extend(layers);
    }

    /// Frees egui texture IDs deferred during `reset_place_assets()`.
    pub fn drain_pending_free_textures(&mut self, rs: &egui_wgpu::RenderState) {
        if self.pending_free_textures.is_empty() {
            return;
        }
        let mut egui_renderer = rs.renderer.write();
        for id in self.pending_free_textures.drain(..) {
            egui_renderer.free_texture(&id);
        }
    }

    /// Releases per-place GPU textures, meshes, slab pools, skinning buffers,
    /// ViewportFrame targets, world_gui mip caches, and CPU render caches on place switch.
    pub fn reset_place_assets(&mut self) {
        let mut vf_layers: Vec<Ref> = self.vf_tracked.drain().collect();
        vf_layers.extend(self.vf.layer_of.values().copied());
        let mut freed = HashSet::new();
        for layer in vf_layers {
            if freed.insert(layer) {
                if let Some((id, _)) = self.vf_texture(layer) {
                    crate::world_gui::unregister_native(id);
                    self.pending_free_textures.push(id);
                }
            }
        }
        self.clear_layered_items();
        self.clear_items();
        self.clear_terrain();
        self.sky_base_raw = None;
        self.textures.truncate(1);
        self.meshes.truncate(BUILTIN_MESHES);
        self.pool.slabs.clear();
        self.pool.pending.clear();
        self.cull_alias.clear();
        self.skin.clear();
        self.vf = vf::Layers::default();
        self.world_gui = [None, None, None];
        self.sun_cache.slots = [None, None, None, None];
        self.lshadow = None;
        self.last_grass_shadow_cam = None;
        self.materials = MaterialArrays::new(&self.device, &self.queue, 1, 1, self.caps.compact_mat_params());
        if self.static_buf.size() > (2 << 20) {
            self.static_cap = 1024;
            self.static_buf = Self::make_buf(
                &self.device,
                "static instances",
                self.static_cap * std::mem::size_of::<InstanceRaw>(),
            );
        }
        if self.instance_buf.size() > (2 << 20) {
            self.instance_cap = 1024;
            self.instance_buf = Self::make_buf(
                &self.device,
                "instances",
                self.instance_cap * std::mem::size_of::<InstanceRaw>(),
            );
        }
        if self.line_buf.size() > (2 << 20) {
            self.line_cap = 4096;
            self.line_buf = Self::make_buf(
                &self.device,
                "lines",
                self.line_cap * std::mem::size_of::<LineVertex>(),
            );
        }
        let dev = self.device.clone();
        self.rebind_globals(&dev);
        self.mesh_gen = self.mesh_gen.wrapping_add(1);
        self.scratch.shrink();
        self.last_lights_bytes.clear();
        self.last_lights_bytes.shrink_to_fit();
        self.last_lines_bytes.clear();
        self.last_lines_bytes.shrink_to_fit();
        self.last_instance_bytes.clear();
        self.last_instance_bytes.shrink_to_fit();
        crate::skin::clear_caches();
        crate::hsr::clear_caches();
        crate::wrap::clear_caches();
    }

    pub fn has_stale_shadows(&self) -> bool {
        let sun_dyn_gen = self.dyn_caster_gen.wrapping_add(self.grass_shadow_gen);
        self.sun.as_ref().is_some_and(|s| s.has_stale_dyn(sun_dyn_gen))
    }

    /// See `items_generation`.
    pub fn items_generation(&self) -> u64 {
        self.items_generation
    }

    pub fn item_draws(&self, r: Ref) -> Option<&[PartDraw]> {
        self.items.get(&r).map(|i| i.draws.as_slice())
    }

    /// Re-sorts every settled part into the static buffer.
    fn rebuild_static(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) {
        static FULL: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        static CHECK: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *CHECK.get_or_init(|| std::env::var_os("RUSTUDIO_STATIC_CHECK").is_some()) {
            // (a check: the merge's layout against the full rebuild's)
            let merged = self.static_merge();
            self.rebuild_static_full(device, queue);
            if let Some(m) = merged {
                let st = &self.st;
                let same = bytemuck::cast_slice::<_, u8>(&m.raw) == bytemuck::cast_slice::<_, u8>(&st.raw)
                    && m.keys == st.keys
                    && m.radii.iter().map(|r| r.to_bits()).eq(st.radii.iter().map(|r| r.to_bits()))
                    && m.batches.len() == st.batches.len()
                    && m.batches.iter().zip(&st.batches).all(|(a, b)| {
                        a.pass == b.pass && a.key == b.key && a.start == b.start && a.count == b.count
                            && a.lo.to_array().map(f32::to_bits) == b.lo.to_array().map(f32::to_bits)
                            && a.hi.to_array().map(f32::to_bits) == b.hi.to_array().map(f32::to_bits)
                    });
                eprintln!("STATIC_CHECK merged={} instances={} batches={} {}", st.raw.len(), m.raw.len(), st.batches.len(), if same { "SAME" } else { "DIFFERENT" });
            } else {
                eprintln!("STATIC_CHECK merge declined, instances={}", self.st.raw.len());
            }
            return;
        }
        if !*FULL.get_or_init(|| std::env::var_os("RUSTUDIO_STATIC_FULL").is_some()) {
            let scope = rustudio_core::bench::scope("rs_merge");
            let merged = self.static_merge();
            drop(scope);
            if let Some(st) = merged {
                rustudio_core::bench::add("rs_merged", 0.0, 1);
                self.finish_static(device, queue, st);
                return;
            }
        }
        self.rebuild_static_full(device, queue);
    }

    /// The static layout a full rebuild would make, from the last one and
    /// the parts that joined since: the full order is (pass, mesh/texture,
    /// cell, radius descending) with ties in the item map's order, then draw
    /// order. The map keeps its entries' order until it grows, so the last
    /// layout is already in that order (checked; None to sort all instead),
    /// and only the newcomers are sorted and merged in.
    fn static_merge(&mut self) -> Option<StaticLayout> {
        let n_old = self.st.raw.len();
        if n_old == 0 || self.st.keys.len() != n_old || self.st.radii.len() != n_old {
            return None;
        }
        struct New {
            key: (Pass, (usize, usize), u64, u32, u32, u32),
            radius: f32,
            raw: InstanceRaw,
        }
        // Per old slot: (rank, draw index) of its item, rank = the order the
        // map gives the static items in.
        let mut slot_owner: Vec<(u32, u32)> = vec![(u32::MAX, 0); n_old];
        let mut owners: Vec<&mut Item> = Vec::with_capacity(self.items.len());
        let mut fresh: Vec<New> = Vec::new();
        let vf = &self.vf;
        let mut bail = false;
        for (r, item) in self.items.iter_mut() {
            if item.state == ItemState::Dynamic || (!vf.layer_of.is_empty() && vf.layer_of.contains_key(r)) {
                continue;
            }
            let rank = owners.len() as u32;
            match &item.state {
                ItemState::Static(slots) => {
                    for (i, &sl) in slots.iter().enumerate() {
                        if sl == u32::MAX {
                            continue;
                        }
                        if sl as usize >= n_old || slot_owner[sl as usize].0 != u32::MAX {
                            bail = true;
                        } else {
                            slot_owner[sl as usize] = (rank, i as u32);
                        }
                    }
                }
                _ => {
                    // Updates keep an existing static slot only while its
                    // draw is still eligible. Validate draws arriving here
                    // from the pending list before giving them a slot.
                    if !item.draws.iter().all(|d| !shows(d) || pass_of(d).is_some()) {
                        item.state = ItemState::Dynamic;
                        continue;
                    }
                    item.state = ItemState::Static(vec![u32::MAX; item.draws.len()]);
                    for (i, d) in item.draws.iter().enumerate() {
                        let Some(pass) = pass_of(d).filter(|_| shows(d)) else { continue };
                        let c = (d.xf.pos / CELL).floor();
                        let radius = radius_of(d);
                        fresh.push(New {
                            key: (pass, draw_key(d), morton([c.x as i32, c.y as i32, c.z as i32]), !total_order_bits(radius), rank, i as u32),
                            radius,
                            raw: to_raw(d, item.bias),
                        });
                    }
                }
            }
            owners.push(item);
        }
        if bail {
            return None;
        }
        // The old instances still static, in slot order, with their keys
        // from the instance itself (as a full rebuild computes them).
        let key_of = |slot: usize, raw: &InstanceRaw| {
            let c = (Vec3::new(raw.r0[3], raw.r1[3], raw.r2[3]) / CELL).floor();
            let (pass, key) = self.st.keys[slot];
            let (rank, draw) = slot_owner[slot];
            (pass, key, morton([c.x as i32, c.y as i32, c.z as i32]), !total_order_bits(self.st.radii[slot]), rank, draw)
        };
        let mut old = slot_owner.iter().enumerate().filter_map(|(slot, &(rank, _))| {
            (rank != u32::MAX).then(|| (slot, key_of(slot, &self.st.raw[slot])))
        }).peekable();
        fresh.sort_unstable_by(|a, b| a.key.cmp(&b.key));
        rustudio_core::bench::add("rs_merge_new", 0.0, fresh.len() as u64);
        let capacity = n_old.saturating_sub(self.st.hidden) + fresh.len();
        let mut st = StaticLayout {
            raw: Vec::with_capacity(capacity),
            keys: Vec::with_capacity(capacity),
            radii: Vec::with_capacity(capacity),
            ..Default::default()
        };
        let mut fresh = fresh.into_iter().peekable();
        let mut previous = None;
        let mut cell_of_batch = u64::MAX;
        loop {
            let (key, raw, radius) = match (old.peek(), fresh.peek()) {
                (Some((_, key)), next) if next.is_none_or(|entry| *key < entry.key) => {
                    let (slot, key) = old.next().expect("peeked old slot");
                    if previous.is_some_and(|p| p >= key) {
                        // The full rebuild resets every item's slots, including
                        // ones already assigned by this merge.
                        return None;
                    }
                    previous = Some(key);
                    (key, self.st.raw[slot], self.st.radii[slot])
                }
                (_, Some(_)) => {
                    let entry = fresh.next().expect("peeked new slot");
                    (entry.key, entry.raw, entry.radius)
                }
                (None, None) => break,
                (Some(_), None) => unreachable!("the old slot wins when no new slot remains"),
            };
            let slot = st.raw.len() as u32;
            let (lo, hi) = raw_aabb(&raw);
            st.raw.push(raw);
            st.keys.push((key.0, key.1));
            st.radii.push(radius);
            if let ItemState::Static(slots) = &mut owners[key.4 as usize].state {
                slots[key.5 as usize] = slot;
            }
            let is_low = raw_is_low_opaque(&raw);
            let is_plain = raw_is_plain_opaque(&raw);
            match st.batches.last_mut() {
                Some(b) if b.pass == key.0 && b.key == key.1 && cell_of_batch == key.2 => {
                    b.count += 1;
                    b.lo = b.lo.min(lo);
                    b.hi = b.hi.max(hi);
                    b.all_low_opaque &= is_low;
                    b.all_plain_opaque &= is_plain;
                }
                _ => {
                    cell_of_batch = key.2;
                    st.batches.push(Batch {
                        pass: key.0,
                        key: key.1,
                        lo,
                        hi,
                        start: slot,
                        count: 1,
                        has_hidden: false,
                        all_low_opaque: is_low,
                        all_plain_opaque: is_plain,
                    });
                }
            }
        }
        Some(st)
    }

    fn rebuild_static_full(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) {
        // What a draw sorts by (small, so the sort moves little) and, by the
        // same index, what it carries. A stable sort of the keys gives the
        // order a stable sort of whole rows gave.
        struct Key {
            pass: Pass,
            key: (usize, usize),
            cell: u64,
            radius: f32,
            row: u32,
        }
        struct Row {
            raw: InstanceRaw,
            lo: Vec3,
            hi: Vec3,
            /// (index into `owners`, draw index)
            owner: (u32, u32),
        }
        let scope = rustudio_core::bench::scope("rs_collect");
        let mut keys: Vec<Key> = Vec::with_capacity(self.items.len());
        let mut rows: Vec<Row> = Vec::with_capacity(self.items.len());
        let mut owners: Vec<&mut Item> = Vec::with_capacity(self.items.len());
        let vf = &self.vf;
        for (r, item) in self.items.iter_mut() {
            if item.state == ItemState::Dynamic || (!vf.layer_of.is_empty() && vf.layer_of.contains_key(r)) {
                continue;
            }
            if !item.draws.iter().all(|d| !shows(d) || pass_of(d).is_some()) {
                item.state = ItemState::Dynamic;
                continue;
            }
            match &mut item.state {
                ItemState::Static(slots) => {
                    slots.clear();
                    slots.resize(item.draws.len(), u32::MAX);
                }
                state => *state = ItemState::Static(vec![u32::MAX; item.draws.len()]),
            }
            let at = owners.len() as u32;
            for (i, d) in item.draws.iter().enumerate() {
                let Some(pass) = pass_of(d).filter(|_| shows(d)) else {
                    continue;
                };
                let c = (d.xf.pos / CELL).floor();
                let (lo, hi) = aabb_of(d);
                keys.push(Key {
                    pass,
                    key: draw_key(d),
                    cell: morton([c.x as i32, c.y as i32, c.z as i32]),
                    radius: radius_of(d),
                    row: rows.len() as u32,
                });
                rows.push(Row { raw: to_raw(d, item.bias), lo, hi, owner: (at, i as u32) });
            }
            owners.push(item);
        }
        drop(scope);
        let scope = rustudio_core::bench::scope("rs_sort");
        // (pass, mesh, texture, cell, radius descending) as integers in the
        // same order: f32::total_cmp is the order of these bits.
        // The row (the order the draws came in) last makes every key
        // distinct, so an unstable sort of these gives the stable order.
        let packable = keys.iter().all(|k| k.key.0 <= i32::MAX as usize && k.key.1 <= u32::MAX as usize)
            && rows.len() <= u32::MAX as usize;
        if packable {
            let mut packed: Vec<(u64, u64, u64)> = keys
                .iter()
                .map(|k| {
                    (
                        (k.pass as u64) << 63 | (k.key.0 as u64) << 32 | k.key.1 as u64,
                        k.cell,
                        (!total_order_bits(k.radius) as u64) << 32 | k.row as u64,
                    )
                })
                .collect();
            packed.sort_unstable();
            let mut sorted: Vec<Key> = Vec::with_capacity(keys.len());
            for p in &packed {
                let row = p.2 as u32;
                // (keys[i].row == i: pushed in step with rows)
                let k = &keys[row as usize];
                sorted.push(Key { pass: k.pass, key: k.key, cell: k.cell, radius: k.radius, row });
            }
            keys = sorted;
        } else {
            keys.sort_by(|a, b| {
                (a.pass, a.key, a.cell)
                    .cmp(&(b.pass, b.key, b.cell))
                    .then(b.radius.total_cmp(&a.radius))
            });
        }
        drop(scope);
        let scope = rustudio_core::bench::scope("rs_layout");
        let mut st = StaticLayout {
            raw: Vec::with_capacity(keys.len()),
            radii: Vec::with_capacity(keys.len()),
            ..Default::default()
        };
        let mut cell_of_batch = u64::MAX;
        for (slot, k) in keys.iter().enumerate() {
            let slot = slot as u32;
            let row = &rows[k.row as usize];
            st.raw.push(row.raw);
            st.keys.push((k.pass, k.key));
            st.radii.push(k.radius);
            if let ItemState::Static(slots) = &mut owners[row.owner.0 as usize].state {
                slots[row.owner.1 as usize] = slot;
            }
            let is_low = raw_is_low_opaque(&row.raw);
            let is_plain = raw_is_plain_opaque(&row.raw);
            match st.batches.last_mut() {
                Some(b) if b.pass == k.pass && b.key == k.key && cell_of_batch == k.cell => {
                    b.count += 1;
                    b.lo = b.lo.min(row.lo);
                    b.hi = b.hi.max(row.hi);
                    b.all_low_opaque &= is_low;
                    b.all_plain_opaque &= is_plain;
                }
                _ => {
                    cell_of_batch = k.cell;
                    st.batches.push(Batch {
                        pass: k.pass,
                        key: k.key,
                        lo: row.lo,
                        hi: row.hi,
                        start: slot,
                        count: 1,
                        has_hidden: false,
                        all_low_opaque: is_low,
                        all_plain_opaque: is_plain,
                    });
                }
            }
        }
        drop(owners);
        drop(scope);
        self.finish_static(device, queue, st);
    }

    /// Uploads a new static layout and makes it current.
    fn finish_static(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, mut st: StaticLayout) {
        let scope = rustudio_core::bench::scope("rs_upload");
        let resized = st.raw.len() > self.static_cap;
        if resized {
            self.static_cap = st.raw.len().next_power_of_two();
            self.static_buf = Self::make_buf(
                device,
                "static instances",
                self.static_cap * std::mem::size_of::<InstanceRaw>(),
            );
        }
        let start = if resized { 0 } else { static_upload_start(&self.st, &st.raw) };
        if start < st.raw.len() {
            let bytes = bytemuck::cast_slice(&st.raw[start..]);
            rustudio_core::bench::add("rs_upload_bytes", 0.0, bytes.len() as u64);
            queue.write_buffer(&self.static_buf, (start * std::mem::size_of::<InstanceRaw>()) as u64, bytes);
        }
        drop(scope);
        let scope = rustudio_core::bench::scope("rs_swap");
        st.occluders.clear();
        for (slot, (raw, &(pass, key))) in st.raw.iter().zip(&st.keys).enumerate() {
            if pass != Pass::Opaque || !raw_is_solid_occluder(raw) {
                continue;
            }
            let Some(m) = self.meshes.get(key.0) else { continue };
            if m.storage || m.cull == Some(false) {
                continue;
            }
            let Some((olo, ohi)) = m.occluder else { continue };
            if let Some(ob) = crate::occlusion::OccluderBox::from_part(
                slot as u32,
                raw.r0,
                raw.r1,
                raw.r2,
                [raw.size[0], raw.size[1], raw.size[2]],
                olo,
                ohi,
            ) {
                st.occluders.push(ob);
            }
        }
        st.occluder_cells = crate::occlusion::build_occluder_cells(&mut st.occluders, CELL);
        self.st = st;
        self.static_gen += 1;
        self.caster_gen += 1;
        let items = &self.items;
        self.per_frame
            .retain(|r| items.get(r).is_some_and(|i| i.state == ItemState::Dynamic));
        self.dyn_occluders
            .retain(|r| items.get(r).is_some_and(|i| i.state == ItemState::Dynamic));
        self.pending = 0;
        self.pending_at = None;
        drop(scope);
    }

    /// Uploads static slots changed in place (merged into contiguous runs).
    fn flush_static_writes(&mut self, queue: &wgpu::Queue) {
        if self.st.writes.is_empty() {
            return;
        }
        self.static_gen += 1;
        if std::mem::take(&mut self.st.caster_writes) {
            self.caster_gen += 1;
            self.caster_flushes += 1;
        }
        let mut w = std::mem::take(&mut self.st.writes);
        w.sort_unstable();
        w.dedup();
        let size = std::mem::size_of::<InstanceRaw>() as u64;
        let mut i = 0;
        while i < w.len() {
            let start = w[i];
            let mut end = start + 1;
            i += 1;
            while i < w.len() && w[i] == end {
                end += 1;
                i += 1;
            }
            if (end as usize) <= self.st.raw.len() {
                let mut bi = self.st.batches.partition_point(|b| b.start + b.count <= start);
                while let Some(b) = self.st.batches.get_mut(bi) {
                    if b.start >= end {
                        break;
                    }
                    let r_start = start.max(b.start) as usize;
                    let r_end = end.min(b.start + b.count) as usize;
                    for raw in &self.st.raw[r_start..r_end] {
                        b.all_low_opaque &= raw_is_low_opaque(raw);
                        b.all_plain_opaque &= raw_is_plain_opaque(raw);
                    }
                    bi += 1;
                }
                queue.write_buffer(
                    &self.static_buf,
                    start as u64 * size,
                    bytemuck::cast_slice(&self.st.raw[start as usize..end as usize]),
                );
            }
        }
    }
}

/// Keep the static slots and the moving list in step with an item's draws.
fn update_item_slots(
    r: Ref,
    item: &mut Item,
    st: &mut StaticLayout,
    per_frame: &mut RefSet,
    pending: &mut usize,
    same_place: bool,
    static_ok: bool,
) {
    match &item.state {
        ItemState::Static(slots) if same_place && static_ok => {
            for (d, &s) in item.draws.iter().zip(slots) {
                if s != u32::MAX {
                    let raw = to_raw(d, item.bias);
                    if !casts_same(&st.raw[s as usize], &raw) {
                        st.caster_writes = true;
                        st.caster_dirty.push(raw_sphere(&st.raw[s as usize], st.radii[s as usize]));
                        st.caster_dirty.push(raw_sphere(&raw, radius_of(d)));
                    }
                    st.raw[s as usize] = raw;
                    st.writes.push(s);
                }
            }
        }
        ItemState::Static(slots) => {
            for &s in slots {
                if s != u32::MAX {
                    st.caster_dirty.push(raw_sphere(&st.raw[s as usize], st.radii[s as usize]));
                    st.raw[s as usize] = HIDDEN;
                    let bi = st.batches.partition_point(|b| b.start + b.count <= s);
                    if let Some(b) = st.batches.get_mut(bi) {
                        b.has_hidden = true;
                    }
                    st.writes.push(s);
                    st.caster_writes = true;
                    st.hidden += 1;
                }
            }
            item.state = ItemState::Dynamic;
            per_frame.insert(r);
        }
        ItemState::Pending if !same_place => {
            item.state = ItemState::Dynamic;
            *pending = pending.saturating_sub(1);
        }
        _ => {}
    }
    if !same_place {
        item.moved = Instant::now();
    }
}

/// InstanceRaw.extra.y bit for CastShadow false (vs_shadow drops the part).
const NO_SHADOW_BIT: u32 = 1 << 19;

// selects PlasticReflection only for 256/272; tiled
// materials (including Metal) keep their texture-driven metalness/roughness.
pub fn material_reflectance(material: u32, reflectance: f32) -> f32 {
    match material {
        256 | 272 | 1568 => reflectance.clamp(0.0, 1.0),
        _ => 0.0,
    }
}

fn to_raw(p: &PartDraw, bias: f32) -> InstanceRaw {
    let r = p.xf.rot;
    let pos = p.xf.pos;
    InstanceRaw {
        r0: [r.x_axis.x, r.x_axis.y, r.x_axis.z, pos.x],
        r1: [r.y_axis.x, r.y_axis.y, r.y_axis.z, pos.y],
        r2: [r.z_axis.x, r.z_axis.y, r.z_axis.z, pos.z],
        size: [p.size.x, p.size.y, p.size.z, bias],
        color: [
            p.color[0], p.color[1], p.color[2],
            // scene::part_draw currently halves ForceField opacity.
            if p.material_id == 1584 { (p.alpha * 2.0).min(1.0) } else { p.alpha },
        ],
        // y: placeholder (bit 0), the six surfaces (3 bits each above it)
        // and NO_SHADOW_BIT (CastShadow false).
        // x: the shading kind (0..7), 8 = map materials by the mesh UVs,
        // 16 × (material layer + 1).
        extra: [
            (if p.material_id == 1584 { 6.0 } else { p.material })
                + if p.custom_mesh.is_some() { 8.0 } else { 0.0 }
                + 16.0 * (p.mat_layer + 1) as f32,
            (p.placeholder as u32 | p.surfaces << 1 | if p.cast_shadow { 0 } else { NO_SHADOW_BIT })
                as f32,
            // z: Reflectance, + 2 when hovered.
            material_reflectance(p.material_id, p.reflectance) + if p.hover { 2.0 } else { 0.0 },
            tex_mode(p),
        ],
        uvt: p.uvt,
        emissive: [p.emissive[0], p.emissive[1], p.emissive[2], p.tex_albedo],
        tint: match p.surface_tint {
            Some(c) => [c[0], c[1], c[2], 1.0],
            None => [1.0, 1.0, 1.0, 0.0],
        },
    }
}

/// shader.wgsl with the measured constants from mech.rs put in front.
/// Globals bindings the reduced set leaves out: the local light shadow
/// atlas (15), the BRDF table (14) and the scene probe's blend target (21).
/// With them the part pass binds 10 + 3 + 2 textures, post 10 + 3 + 3:
/// OpenGL's 16 texture units per pipeline.
pub const REDUCED_BINDINGS: [u32; 4] = [14, 15, 17, 21];

fn reduce_bindings<T>(reduced: bool, mut entries: Vec<T>, binding: impl Fn(&T) -> u32) -> Vec<T> {
    if reduced {
        entries.retain(|e| !REDUCED_BINDINGS.contains(&binding(e)));
    }
    entries
}

/// shader.wgsl's `//#if FULL_BINDINGS` / `//#else` / `//#endif` blocks:
/// the first branch for the full binding set, the second for the reduced
/// one. The full source is shader.wgsl's code unchanged.
fn select_bindings(src: &str, reduced: bool, storage_lights: bool, compact_mat_params: bool) -> String {
    let mut out = String::with_capacity(src.len());
    let mut active: Option<bool> = None;
    for line in src.split_inclusive('\n') {
        match line.trim() {
            "//#if FULL_BINDINGS" => { assert!(active.is_none(), "nested //#if"); active = Some(!reduced); continue; }
            "//#if STORAGE_LIGHTS" => { assert!(active.is_none(), "nested //#if"); active = Some(storage_lights); continue; }
            "//#if COMPACT_MAT_PARAMS" => { assert!(active.is_none(), "nested //#if"); active = Some(compact_mat_params); continue; }
            "//#else" => { active = active.map(|a| !a); continue; }
            "//#endif" => { active = None; continue; }
            _ => {}
        }
        if active.unwrap_or(true) {
            out.push_str(line);
        }
    }
    assert!(active.is_none(), "unterminated //#if");
    out
}

fn shader_source(reduced: bool, storage_lights: bool, compact_mat_params: bool) -> String {
    select_bindings(&shader_source_all(), reduced, storage_lights, compact_mat_params)
}

fn shader_source_all() -> String {
    let grass = format!("const GRASS_RADIUS: f32 = {:?};\nconst GRASS_FADE_LEN: f32 = {:?};\nconst GRASS_NEAR_RADIUS: f32 = {:?};\nconst GRASS_NEAR_FADE_LEN: f32 = {:?};\n", rustudio_core::mech::GRASS_RADIUS, rustudio_core::mech::GRASS_FADE_LEN, rustudio_core::mech::GRASS_NEAR_RADIUS, rustudio_core::mech::GRASS_NEAR_FADE_LEN);
    use rustudio_core::mech as m;
    let [a, b, c, d, e] = m::TONE_CURVE;
    format!(
        "const SUN_DIST: f32 = {:?};\nconst HYBRID_LERP_SLOPE: f32 = {:?};\nconst TONE_A: f32 = {a:?};\nconst TONE_B: f32 = {b:?};\nconst TONE_C: f32 = {c:?};\nconst TONE_D: f32 = {d:?};\nconst TONE_E: f32 = {e:?};\nconst BLOOM_SIGMA_NARROW: f32 = {:?};\nconst BLOOM_SIGMA_WIDE: f32 = {:?};\nconst BLOOM_WIDE_SHARE: f32 = {:?};\nconst BLOOM_GAIN: f32 = {:?};\nconst BLOOM_MAX_RADIUS: i32 = {};\nconst ATMOS_BAND_DEG: f32 = {:?};\nconst ATMOS_BAND_POW: f32 = {:?};\nconst ATMOS_BAND_FLOOR: f32 = {:?};\nconst ENV_SPEC_LOD_SPAN: f32 = {:?};\nconst LIGHTGRID_BORDER: f32 = {:?};\nconst LIGHTOCC_DENSITY: f32 = {:?};\nconst LIGHTOCC_START_VOXELS: f32 = {:?};\nconst LIGHTOCC_LIGHT_SKIP_VOXELS: f32 = {:?};\nconst LIGHTOCC_MAX_STEPS: f32 = {:?};\nconst ATMOS_T_EPS: f32 = {:?};\nconst ATMOS_FOG_MIP: f32 = {:?};\nconst ATMOS_ENV_CUBE_LEVELS: f32 = {:?};\nconst ENV_SPEC_FADE: f32 = {:?};\nconst ENV_ROUGH_BASE: f32 = {:?};\nconst ENV_ROUGH_SCALE: f32 = {:?};\nconst ENV_SPEC_MIP_PER_ROUGHNESS: f32 = {:?};\nconst ENV_REFLECT_UP_GAIN: f32 = {:?};\nconst SSAO_DEPTH_SCALE: f32 = {:?};\nconst SSAO_DEPTH_MAX: f32 = {:?};\nconst SSAO_RADIUS_K: f32 = {:?};\nconst SSAO_RADIUS_MIN_TEXELS: f32 = {:?};\nconst SSAO_RADIUS_MAX_TEXELS: f32 = {:?};\nconst SSAO_SAMPLES: u32 = {}u;\nconst SSAO_DEPTH_GAIN: f32 = {:?};\nconst SSAO_BLUR_K: f32 = {:?};\nconst SSAO_BLUR_DEPTH: f32 = {:?};\nconst SSAO_BLUR_DEPTH_MIN: f32 = {:?};\nconst SSAO_BLUR_DEPTH_MAX: f32 = {:?};\nconst SSAO_UPSAMPLE_DEPTH: f32 = {:?};\nconst EVSM_POS_EXP: f32 = {:?};\nconst EVSM_NEG_EXP: f32 = {:?};\nconst EVSM_SHADOW_BIAS: f32 = {:?};\nconst EVSM_BLEED_CUT: f32 = {:?};\nconst LSHADOW_COLS: u32 = {}u;\nconst LSHADOW_CELL: f32 = {:?};\n{}",
        m::SUN_DIST,
        m::HYBRID_LERP_SLOPE,
        m::BLOOM_SIGMAS_PX[0],
        m::BLOOM_SIGMAS_PX[1],
        m::BLOOM_WIDE_SHARE,
        m::BLOOM_GAIN,
        m::BLOOM_MAX_RADIUS,
        m::ATMOS_BAND_DEG,
        m::ATMOS_BAND_POW,
        m::ATMOS_BAND_FLOOR,
        m::ENV_SPEC_LOD_SPAN,
        m::LIGHTGRID_BORDER,
        m::LIGHTOCC_DENSITY,
        m::LIGHTOCC_START_VOXELS,
        m::LIGHTOCC_LIGHT_SKIP_VOXELS,
        if cfg!(target_os = "android") { 12.0_f32 } else { m::LIGHTOCC_MAX_STEPS },
        m::ATMOS_T_EPS,
        m::ATMOS_FOG_MIP,
        m::ATMOS_ENV_CUBE_LEVELS,
        m::ENV_SPEC_FADE,
        m::ENV_ROUGH_BASE,
        m::ENV_ROUGH_SCALE,
        m::ENV_SPEC_MIP_PER_ROUGHNESS,
        m::ENV_REFLECT_UP_GAIN,
        m::SSAO_DEPTH_SCALE,
        m::SSAO_DEPTH_MAX,
        m::SSAO_RADIUS_K,
        m::SSAO_RADIUS_MIN_TEXELS,
        m::SSAO_RADIUS_MAX_TEXELS,
        m::SSAO_SAMPLES,
        m::SSAO_DEPTH_GAIN,
        m::SSAO_BLUR_K,
        m::SSAO_BLUR_DEPTH,
        m::SSAO_BLUR_DEPTH_MIN,
        m::SSAO_BLUR_DEPTH_MAX,
        m::SSAO_UPSAMPLE_DEPTH,
        m::EVSM_POS_EXP,
        m::EVSM_NEG_EXP,
        m::EVSM_SHADOW_BIAS,
        m::EVSM_BLEED_CUT,
        m::LSHADOW_ATLAS / m::LSHADOW_FACE,
        m::LSHADOW_FACE as f32 / m::LSHADOW_ATLAS as f32,
        format!("const SSAO_FAST_APPLY: bool = {};\nconst SSAO_DOWN_STEP: i32 = {};\nconst SSAO_STEPS: u32 = {}u;\nconst SSAO_BLUR_RADIUS: i32 = {};\nconst MOBILE_FAST_DETILE: bool = {};\nconst TERRAIN_CAPTURE_ID: bool = {};\nconst TERRAIN_CAPTURE_NO_AO: bool = {};\nconst DETILE_LEVELS: f32 = {:?};\nconst WANG_CELLS: f32 = {:?};\nconst MATERIAL_DIFFUSE_FADE_DEPTH: f32 = {:?};\nconst MATERIAL_LQ_DIFFUSE_CUTOFF: f32 = {:?};\n{}", cfg!(target_os = "android"), if cfg!(target_os = "android") { 4 } else { 2 }, if cfg!(target_os = "android") { 4u32 } else { 7u32 }, if cfg!(target_os = "android") { 2 } else { 3 }, cfg!(target_os = "android"), std::env::var_os("RUSTUDIO_TERRAIN_CAPTURE_ID").is_some(), std::env::var_os("RUSTUDIO_TERRAIN_CAPTURE_NO_AO").is_some(), m::DETILE_LEVELS, m::WANG_CELLS, m::MATERIAL_DIFFUSE_FADE_DEPTH, m::MATERIAL_LQ_DIFFUSE_CUTOFF, format!("{grass}{}", include_str!("shader.wgsl")))
    )
}

fn mip_levels(w: u32, h: u32) -> u32 {
    32 - w.max(h).leading_zeros()
}

/// An RGBA8 sRGB image followed by its mip levels (each half the size,
/// 2×2 texels averaged in linear light; alpha averaged as is).
/// PBR maps contain linear data; gamma-correct colour mips distort normals
/// and roughness. Keep the channels in their encoded data space.
fn data_mip_chain(mut w: u32, mut h: u32, rgba: &[u8]) -> Vec<u8> {
    let mut out = rgba.to_vec();
    let mut prev = rgba.to_vec();
    while w > 1 || h > 1 {
        let (nw, nh) = ((w / 2).max(1), (h / 2).max(1));
        let mut next = vec![0; (nw * nh * 4) as usize];
        for y in 0..nh { for x in 0..nw { for c in 0..4 {
            let mut sum = 0u16;
            for (dx, dy) in [(0,0), (1,0), (0,1), (1,1)] {
                sum += prev[(((y*2+dy).min(h-1)*w + (x*2+dx).min(w-1))*4) as usize + c] as u16;
            }
            next[((y*nw+x)*4) as usize+c] = ((sum+2)/4) as u8;
        }}}
        out.extend_from_slice(&next);
        prev = next;
        w = nw; h = nh;
    }
    out
}

#[test]
fn pbr_mips_preserve_linear_channels() {
    let px = [0,0,0,0, 255,255,255,255, 0,0,0,0, 255,255,255,255];
    assert_eq!(&data_mip_chain(2,2,&px)[16..], &[128;4]);
}

/// Cache key for the Atmosphere-baked `PrefilteredEnvTexture` mips of `sky_tex`.
#[derive(Clone, Copy, PartialEq, Eq)]
struct SkyEnvKey(u64, u64);

impl SkyEnvKey {
    fn from_globals(sky_gen: u64, g: &Globals) -> Self {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        for c in &g.atmos_cube {
            for ch in 0..3 {
                c[ch].to_bits().hash(&mut h);
            }
        }
        for ch in 0..3 {
            g.atmos_sky[ch].to_bits().hash(&mut h);
        }
        for ch in 0..3 {
            g.atmos_glare[ch].to_bits().hash(&mut h);
        }
        for ch in 0..4 {
            g.sun_dir[ch].to_bits().hash(&mut h);
        }
        for ch in 0..3 {
            g.sun_color[ch].to_bits().hash(&mut h);
        }
        for ch in 0..4 {
            g.sky_tint[ch].to_bits().hash(&mut h);
        }
        Self(sky_gen, h.finish())
    }
}

/// Evaluates Studio's `AdvSkyLinearEnvFS` (when `atmos` is `Some`) at `base_size`
/// (128px), filters its environment mips, and
/// encodes each mip level as 6 contiguous RGBA8 cube faces.
fn prefilter_env_mips(base_raw: &[u8], base_size: u32, atmos: Option<&Globals>) -> Vec<(u32, Vec<u8>)> {
    use rustudio_core::mech as m;
    let bw = base_size as usize;
    // Six faces of exactly base_size; anything else would read or write past
    // a level (nothing is uploaded, the sky keeps its plain mips).
    if base_raw.len() != 6 * bw * bw * 4 {
        return Vec::new();
    }
    let levels = mip_levels(base_size, base_size) as usize;
    let to_lin_srgb: [f32; 256] = std::array::from_fn(|i| (i as f32 / 255.0).powf(2.2));
    let th_srgb: [f32; 255] = std::array::from_fn(|i| ((i as f32 + 0.5) / 255.0).powf(2.2));
    let encode_px = |lin: [f32; 3]| -> [u8; 4] {
        [
            th_srgb.partition_point(|&t| t <= lin[0]) as u8,
            th_srgb.partition_point(|&t| t <= lin[1]) as u8,
            th_srgb.partition_point(|&t| t <= lin[2]) as u8,
            255,
        ]
    };
    let mut mip0 = Vec::with_capacity(6 * bw * bw);
    if let Some(g) = atmos {
        let tint = if g.sky_tint[3] > 0.5 {
            [g.sky_tint[0], g.sky_tint[1], g.sky_tint[2]]
        } else {
            [1.0; 3]
        };
        let sun_dir = Vec3::new(g.sun_dir[0], g.sun_dir[1], g.sun_dir[2]).normalize_or_zero();
        let sun_col = [
            g.sun_color[0] * g.sun_dir[3],
            g.sun_color[1] * g.sun_dir[3],
            g.sun_color[2] * g.sun_dir[3],
        ];
        let fog_off_x = g.atmos_sky[0];
        let fog_off_y = g.atmos_sky[1];
        let glare_k = g.atmos_sky[2];
        let glare_exp = [g.atmos_glare[0], g.atmos_glare[1], g.atmos_glare[2]];
        let cube = g.atmos_cube;
        for f in 0..6 {
            for ty in 0..bw {
                for tx in 0..bw {
                    let dir = cube_face_dir(f, (tx as f32 + 0.5) / bw as f32, (ty as f32 + 0.5) / bw as f32);
                    let p = &base_raw[(f * bw * bw + ty * bw + tx) * 4..];
                    let c = [
                        (p[0] as f32 / 255.0).powi(2) * tint[0],
                        (p[1] as f32 / 255.0).powi(2) * tint[1],
                        (p[2] as f32 / 255.0).powi(2) * tint[2],
                    ];
                    let y = dir.y.max(1e-5);
                    let t = (fog_off_x / (m::ATMOS_T_EPS + y.powf(fog_off_y))).exp2().clamp(0.0, 1.0);
                    let px = dir.x.max(0.0);
                    let nx = (-dir.x).max(0.0);
                    let py = dir.y.max(0.0);
                    let ny = (-dir.y).max(0.0);
                    let pz = dir.z.max(0.0);
                    let nz = (-dir.z).max(0.0);
                    let (px2, nx2, py2, ny2, pz2, nz2) = (px * px, nx * nx, py * py, ny * ny, pz * pz, nz * nz);
                    let sun_u = (0.5 + 0.5 * dir.dot(sun_dir)).max(0.0);
                    let mut lin = [0.0f32; 3];
                    for ch in 0..3 {
                        let haze = cube[0][ch] * px2 + cube[1][ch] * nx2
                            + cube[2][ch] * py2 + cube[3][ch] * ny2
                            + cube[4][ch] * pz2 + cube[5][ch] * nz2;
                        let gl = (sun_u.powf(glare_exp[ch]) * (1.0 - t)).clamp(0.0, 1.0) * glare_k;
                        let h = haze + sun_col[ch] * gl;
                        lin[ch] = (h + (c[ch] - h) * t) * (p[3] as f32 / 255.0);
                    }
                    mip0.push(lin);
                }
            }
        }
        return sky_env_filter::filter(mip0, base_size, levels);
    } else {
        for p in base_raw.chunks_exact(4) {
            mip0.push([to_lin_srgb[p[0] as usize], to_lin_srgb[p[1] as usize], to_lin_srgb[p[2] as usize]]);
        }
    }

    let mut src: Vec<(usize, Vec<[f32; 3]>)> = Vec::with_capacity(levels);
    src.push((bw, mip0));
    for l in 1..levels {
        let (pw, prev) = &src[l - 1];
        let pw = *pw;
        let w = (pw >> 1).max(1);
        let mut next = Vec::with_capacity(6 * w * w);
        for f in 0..6 {
            let base = f * pw * pw;
            for ty in 0..w {
                for tx in 0..w {
                    let (x0, y0) = (tx * 2, ty * 2);
                    let (x1, y1) = ((x0 + 1).min(pw - 1), (y0 + 1).min(pw - 1));
                    let s00 = prev[base + y0 * pw + x0];
                    let s10 = prev[base + y0 * pw + x1];
                    let s01 = prev[base + y1 * pw + x0];
                    let s11 = prev[base + y1 * pw + x1];
                    next.push([
                        (s00[0] + s10[0] + s01[0] + s11[0]) * 0.25,
                        (s00[1] + s10[1] + s01[1] + s11[1]) * 0.25,
                        (s00[2] + s10[2] + s01[2] + s11[2]) * 0.25,
                    ]);
                }
            }
        }
        src.push((w, next));
    }
    let fetch = |level: usize, d: Vec3| -> [f32; 3] {
        let (w, px) = &src[level.min(src.len() - 1)];
        let w = *w;
        let (f, sc, tc) = cube_face_st(d);
        let x = ((sc * w as f32 - 0.5).max(0.0)).min(w as f32 - 1.0);
        let y = ((tc * w as f32 - 0.5).max(0.0)).min(w as f32 - 1.0);
        let (x0, y0) = (x.floor() as usize, y.floor() as usize);
        let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(w - 1));
        let (fx, fy) = (x - x0 as f32, y - y0 as f32);
        let at = |xx: usize, yy: usize| px[f * w * w + yy * w + xx];
        let mut c = [0f32; 3];
        for (xx, yy, wt) in [
            (x0, y0, (1.0 - fx) * (1.0 - fy)),
            (x1, y0, fx * (1.0 - fy)),
            (x0, y1, (1.0 - fx) * fy),
            (x1, y1, fx * fy),
        ] {
            let s = at(xx, yy);
            for ch in 0..3 {
                c[ch] += s[ch] * wt;
            }
        }
        c
    };
    let n_samples = m::ENV_PREFILTER_SAMPLES;
    let texel_sa = 4.0 * std::f32::consts::PI / (6.0 * (bw as f32) * (bw as f32));
    let mut out: Vec<(u32, Vec<u8>)> = (0..levels)
        .map(|l| {
            let w = (base_size >> l).max(1);
            (w, vec![255u8; 6 * (w as usize) * (w as usize) * 4])
        })
        .collect();
    // Mip 0: the unfiltered clear sky.
    for (i, lin) in src[0].1.iter().enumerate() {
        out[0].1[i * 4..i * 4 + 4].copy_from_slice(&encode_px(*lin));
    }
    // Mips 1..levels: GGX-prefiltered in parallel across the 6 faces.
    let face_mips: Vec<(usize, Vec<Vec<u8>>)> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..6)
            .map(|f| {
                let fetch = &fetch;
                let encode_px = &encode_px;
                scope.spawn(move || {
                    let mut per_level = Vec::with_capacity(levels - 1);
                    for l in 1..levels {
                        let w = (base_size >> l).max(1) as usize;
                        let rough = (l as f32 / m::ENV_SPEC_MIP_PER_ROUGHNESS).min(1.0);
                        let a = rough * rough;
                        let a2 = a * a;
                        let mut bytes = vec![255u8; w * w * 4];
                        for ty in 0..w {
                            for tx in 0..w {
                                let n = cube_face_dir(f, (tx as f32 + 0.5) / w as f32, (ty as f32 + 0.5) / w as f32);
                                let up = if n.z.abs() < 0.999 { Vec3::Z } else { Vec3::X };
                                let tx_ = up.cross(n).normalize();
                                let ty_ = n.cross(tx_);
                                let mut acc = [0f32; 3];
                                let mut wsum = 0f32;
                                for i in 0..n_samples {
                                    let u = (i as f32 + 0.5) / n_samples as f32;
                                    let v = (i as u32).reverse_bits() as f32 / 4294967296.0;
                                    let phi = 2.0 * std::f32::consts::PI * v;
                                    let cos_t = ((1.0 - u) / (1.0 + (a2 - 1.0) * u)).sqrt();
                                    let sin_t = (1.0 - cos_t * cos_t).max(0.0).sqrt();
                                    let h = tx_ * (sin_t * phi.cos()) + ty_ * (sin_t * phi.sin()) + n * cos_t;
                                    let lv = h * (2.0 * cos_t) - n;
                                    let nl = n.dot(lv);
                                    if nl <= 0.0 {
                                        continue;
                                    }
                                    let dd = cos_t * cos_t * (a2 - 1.0) + 1.0;
                                    let d = a2 / (std::f32::consts::PI * dd * dd);
                                    let sample_sa = 1.0 / (n_samples as f32 * d * 0.25 + 1e-4);
                                    let mip = (0.5 * (sample_sa / texel_sa).log2() + 1.0).max(0.0);
                                    let m0 = mip.floor() as usize;
                                    let t = mip - m0 as f32;
                                    let c0 = fetch(m0, lv);
                                    let c1 = fetch(m0 + 1, lv);
                                    for ch in 0..3 {
                                        acc[ch] += (c0[ch] * (1.0 - t) + c1[ch] * t) * nl;
                                    }
                                    wsum += nl;
                                }
                                let inv = 1.0 / wsum.max(1e-6);
                                let p = (ty * w + tx) * 4;
                                bytes[p..p + 4].copy_from_slice(&encode_px(
                                    [acc[0] * inv, acc[1] * inv, acc[2] * inv],
                                ));
                            }
                        }
                        per_level.push(bytes);
                    }
                    per_level
                })
            })
            .collect();
        handles
            .into_iter()
            .enumerate()
            .filter_map(|(face, h)| match h.join() {
                Ok(v) => Some((face, v)),
                Err(_) => {
                    log::warn!("ggx prefilter worker panicked on cubemap face {face}");
                    None
                }
            })
            .collect()
    });
    for l in 1..levels {
        let w = out[l].0 as usize;
        let face_bytes = w * w * 4;
        for &(f, ref mips) in &face_mips {
            if let Some(src) = mips.get(l - 1) {
                out[l].1[f * face_bytes..(f + 1) * face_bytes].copy_from_slice(src);
            }
        }
    }
    out
}

/// Six square faces, each with its mip chain, layer-major (a cube upload).
pub fn cube_mips(size: u32, faces: &[Vec<u8>; 6]) -> Vec<u8> {
    let mut data: Vec<u8> = faces.iter().flat_map(|f| rustudio_core::texture::mip_chain(size, size, f)).collect();
    ggx_prefilter_cube(size, &mut data);
    data
}

/// Studio's PrefilteredEnvTexture: the sky at ENV_PREFILTER_SIZE px, each
/// mip below it GGX-filtered for roughness mip / ENV_SPEC_MIP_PER_ROUGHNESS
/// (FastConvolutionPS, Manson & Sloan's fast filtering, run per face and
/// level; the part FS reads it at lod roughness × 5). The
/// shader reads those levels of the skybox's own chain (lod offset by the
/// levels above ENV_PREFILTER_SIZE), so they're replaced in place here:
/// box-filtered levels left rough parts with sharp, glossy sky reflections.
/// Importance-sampled GGX (α = roughness², as the FS's sun term), N = V,
/// reading the box chain at the sample's solid angle.
fn ggx_prefilter_cube(size: u32, data: &mut [u8]) {
    use rustudio_core::mech as m;
    let levels = mip_levels(size, size) as usize;
    let base = (size.max(1) / m::ENV_PREFILTER_SIZE.min(size.max(1))).trailing_zeros() as usize;
    if base + 1 >= levels {
        return;
    }
    let to_lin: [f32; 256] = std::array::from_fn(|i| (i as f32 / 255.0).powf(2.2));
    let th: [f32; 255] = std::array::from_fn(|i| ((i as f32 + 0.5) / 255.0).powf(2.2));
    let to_srgb = |v: f32| th.partition_point(|&t| t <= v) as u8;
    let face_len: usize = (0..levels).map(|l| ((size >> l).max(1) as usize).pow(2) * 4).sum();
    let level_off = |l: usize| -> usize { (0..l).map(|k| ((size >> k).max(1) as usize).pow(2) * 4).sum() };
    // The source: the box chain from the base level down, linear RGB.
    let src: Vec<(usize, Vec<[f32; 3]>)> = (base..levels)
        .map(|l| {
            let w = (size >> l).max(1) as usize;
            let mut v = Vec::with_capacity(6 * w * w);
            for f in 0..6 {
                let o = f * face_len + level_off(l);
                for t in 0..w * w {
                    let p = &data[o + t * 4..o + t * 4 + 3];
                    v.push([to_lin[p[0] as usize], to_lin[p[1] as usize], to_lin[p[2] as usize]]);
                }
            }
            (w, v)
        })
        .collect();
    let fetch = |level: usize, d: Vec3| -> [f32; 3] {
        let (w, px) = &src[level.min(src.len() - 1)];
        let w = *w;
        let (f, sc, tc) = cube_face_st(d);
        let x = ((sc * w as f32 - 0.5).max(0.0)).min(w as f32 - 1.0);
        let y = ((tc * w as f32 - 0.5).max(0.0)).min(w as f32 - 1.0);
        let (x0, y0) = (x.floor() as usize, y.floor() as usize);
        let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(w - 1));
        let (fx, fy) = (x - x0 as f32, y - y0 as f32);
        let at = |xx: usize, yy: usize| px[f * w * w + yy * w + xx];
        let mut c = [0f32; 3];
        for (xx, yy, wt) in [(x0, y0, (1.0 - fx) * (1.0 - fy)), (x1, y0, fx * (1.0 - fy)), (x0, y1, (1.0 - fx) * fy), (x1, y1, fx * fy)] {
            let s = at(xx, yy);
            for ch in 0..3 {
                c[ch] += s[ch] * wt;
            }
        }
        c
    };
    let n_samples = m::ENV_PREFILTER_SAMPLES;
    let base_w = src[0].0 as f32;
    let texel_sa = 4.0 * std::f32::consts::PI / (6.0 * base_w * base_w);
    // One thread per face: each writes only its own face's levels.
    std::thread::scope(|scope| {
        for (f, face) in data.chunks_mut(face_len).enumerate() {
            let fetch = &fetch;
            let to_srgb = &to_srgb;
            let level_off = &level_off;
            scope.spawn(move || {
                for l in base + 1..levels {
                    let w = (size >> l).max(1) as usize;
                    let rough = ((l - base) as f32 / m::ENV_SPEC_MIP_PER_ROUGHNESS).min(1.0);
                    let a = rough * rough;
                    let a2 = a * a;
                    let o = level_off(l);
                    for ty in 0..w {
                        for tx in 0..w {
                            let n = cube_face_dir(f, (tx as f32 + 0.5) / w as f32, (ty as f32 + 0.5) / w as f32);
                            let up = if n.z.abs() < 0.999 { Vec3::Z } else { Vec3::X };
                            let tx_ = up.cross(n).normalize();
                            let ty_ = n.cross(tx_);
                            let mut acc = [0f32; 3];
                            let mut wsum = 0f32;
                            for i in 0..n_samples {
                                // Hammersley point → GGX half vector.
                                let u = (i as f32 + 0.5) / n_samples as f32;
                                let v = (i as u32).reverse_bits() as f32 / 4294967296.0;
                                let phi = 2.0 * std::f32::consts::PI * v;
                                let cos_t = ((1.0 - u) / (1.0 + (a2 - 1.0) * u)).sqrt();
                                let sin_t = (1.0 - cos_t * cos_t).max(0.0).sqrt();
                                let h = tx_ * (sin_t * phi.cos()) + ty_ * (sin_t * phi.sin()) + n * cos_t;
                                let lv = h * (2.0 * cos_t) - n;
                                let nl = n.dot(lv);
                                if nl <= 0.0 {
                                    continue;
                                }
                                // pdf (N = V) = D / 4; the source mip whose
                                // texel covers this sample's solid angle.
                                let dd = cos_t * cos_t * (a2 - 1.0) + 1.0;
                                let d = a2 / (std::f32::consts::PI * dd * dd);
                                let sample_sa = 1.0 / (n_samples as f32 * d * 0.25 + 1e-4);
                                let mip = (0.5 * (sample_sa / texel_sa).log2() + 1.0).max(0.0);
                                let m0 = mip.floor() as usize;
                                let t = mip - m0 as f32;
                                let c0 = fetch(m0, lv);
                                let c1 = fetch(m0 + 1, lv);
                                for ch in 0..3 {
                                    acc[ch] += (c0[ch] * (1.0 - t) + c1[ch] * t) * nl;
                                }
                                wsum += nl;
                            }
                            let p = o + (ty * w + tx) * 4;
                            for ch in 0..3 {
                                face[p + ch] = to_srgb(acc[ch] / wsum.max(1e-6));
                            }
                        }
                    }
                }
            });
        }
    });
}

/// A unit direction's cube face (wgpu order +X, −X, +Y, −Y, +Z, −Z) and its
/// texture coordinates (s, t) in 0..1 (the Vulkan cube map selection).
fn cube_face_st(d: Vec3) -> (usize, f32, f32) {
    let a = d.abs();
    let (f, sc, tc, ma) = if a.x >= a.y && a.x >= a.z {
        if d.x > 0.0 { (0, -d.z, -d.y, a.x) } else { (1, d.z, -d.y, a.x) }
    } else if a.y >= a.z {
        if d.y > 0.0 { (2, d.x, d.z, a.y) } else { (3, d.x, -d.z, a.y) }
    } else if d.z > 0.0 {
        (4, d.x, -d.y, a.z)
    } else {
        (5, -d.x, -d.y, a.z)
    };
    (f, (sc / ma + 1.0) * 0.5, (tc / ma + 1.0) * 0.5)
}

/// The direction through (s, t) of cube face `f` (inverse of cube_face_st).
fn cube_face_dir(f: usize, s: f32, t: f32) -> Vec3 {
    let (a, b) = (2.0 * s - 1.0, 2.0 * t - 1.0);
    match f {
        0 => Vec3::new(1.0, -b, -a),
        1 => Vec3::new(-1.0, -b, a),
        2 => Vec3::new(a, 1.0, b),
        3 => Vec3::new(a, -1.0, -b),
        4 => Vec3::new(a, -b, 1.0),
        _ => Vec3::new(-a, -b, -1.0),
    }
    .normalize()
}

#[test]
fn cube_face_mapping_round_trips() {
    for f in 0..6 {
        for (s, t) in [(0.2, 0.7), (0.5, 0.5), (0.9, 0.1)] {
            let (g, s2, t2) = cube_face_st(cube_face_dir(f, s, t));
            assert_eq!(g, f);
            assert!((s - s2).abs() < 1e-5 && (t - t2).abs() < 1e-5);
        }
    }
}

pub fn mat_cols(m: Mat4) -> [[f32; 4]; 4] {
    m.to_cols_array_2d()
}

// ----------------------------------------------------------------- meshes

/// Collects triangles for a convex shape centred on the origin, flipping any
/// triangle whose winding faces inward so back-face culling is correct.
#[derive(Default)]
struct MeshBuilder {
    verts: Vec<Vertex>,
    /// A point strictly inside the shape.
    center: Vec3,
}

impl MeshBuilder {
    fn tri(&mut self, a: (Vec3, Vec3), b: (Vec3, Vec3), c: (Vec3, Vec3)) {
        let face_n = (b.0 - a.0).cross(c.0 - a.0);
        let centroid = (a.0 + b.0 + c.0) / 3.0;
        let (b, c) = if face_n.dot(centroid - self.center) < 0.0 {
            (c, b)
        } else {
            (b, c)
        };
        let fnorm = face_n.normalize_or(Vec3::Y)
            * if face_n.dot(centroid - self.center) < 0.0 {
                -1.0
            } else {
                1.0
            };
        for (p, n) in [a, b, c] {
            self.verts.push(Vertex {
                pos: p.to_array(),
                normal: n.to_array(),
                uv: box_uv(p, fnorm),
                projection: [0.0; 4],
                color: [0.0; 4],
            });
        }
    }

    /// A flat polygon (convex, given in order).
    fn flat(&mut self, pts: &[Vec3]) {
        let n = (pts[1] - pts[0]).cross(pts[2] - pts[0]).normalize();
        let centroid = pts.iter().copied().sum::<Vec3>() / pts.len() as f32;
        let n = if n.dot(centroid - self.center) < 0.0 {
            -n
        } else {
            n
        };
        for i in 1..pts.len() - 1 {
            self.tri((pts[0], n), (pts[i], n), (pts[i + 1], n));
        }
    }
}

/// Selection uses the same tessellation and size transform as the visible ball.
pub(crate) fn ball_outline_points() -> impl Iterator<Item = Vec3> {
    (0..=10).flat_map(|i| (0..24).map(move |j| {
        let th = std::f32::consts::PI * i as f32 / 10.0;
        let ph = std::f32::consts::TAU * j as f32 / 24.0;
        Vec3::new(th.sin() * ph.cos(), th.cos(), th.sin() * ph.sin()) * 0.5
    }))
}

pub fn outline_triangles(kind: MeshKind) -> &'static [[Vec3; 3]] {
    static TRIANGLES: std::sync::OnceLock<Vec<Vec<[Vec3; 3]>>> = std::sync::OnceLock::new();
    &TRIANGLES.get_or_init(|| build_meshes().iter().map(|vertices|
        vertices.chunks_exact(3).map(|t| [Vec3::from(t[0].pos), Vec3::from(t[1].pos), Vec3::from(t[2].pos)]).collect()
    ).collect())[kind as usize]
}

fn build_meshes() -> Vec<Vec<Vertex>> {
    let h = 0.5;
    let v = |x: f32, y: f32, z: f32| Vec3::new(x, y, z);

    // Block
    let mut block = MeshBuilder::default();
    for axis in 0..3 {
        for s in [-h, h] {
            let corner = |a: f32, b: f32| {
                let mut p = Vec3::ZERO;
                p[axis] = s;
                p[(axis + 1) % 3] = a;
                p[(axis + 2) % 3] = b;
                p
            };
            block.flat(&[corner(-h, -h), corner(h, -h), corner(h, h), corner(-h, h)]);
        }
    }

    // Ball: Studio's built-in sphere primitive has 432 triangles (10 rings x 24 segs).
    let mut ball = MeshBuilder::default();
    let (rings, segs) = (10, 24);
    let sp = |i: usize, j: usize| {
        let th = std::f32::consts::PI * i as f32 / rings as f32;
        let ph = std::f32::consts::TAU * j as f32 / segs as f32;
        let n = Vec3::new(th.sin() * ph.cos(), th.cos(), th.sin() * ph.sin());
        (n * h, n)
    };
    for i in 0..rings {
        for j in 0..segs {
            let (a, b, c, d) = (sp(i, j), sp(i + 1, j), sp(i + 1, j + 1), sp(i, j + 1));
            if i != 0 {
                ball.tri(a, b, d);
            }
            if i != rings - 1 {
                ball.tri(b, c, d);
            }
        }
    }

    // Cylinder (axis along X, like Roblox cylinders): Studio's built-in cylinder has 96 triangles (24 segs).
    let mut cyl = MeshBuilder::default();
    let segs = 24;
    let ring = |j: usize| {
        let a = std::f32::consts::TAU * j as f32 / segs as f32;
        Vec3::new(0.0, a.cos(), a.sin())
    };
    for j in 0..segs {
        let (n0, n1) = (ring(j), ring(j + 1));
        let (p0, p1) = (n0 * h, n1 * h);
        cyl.tri(
            (p0 + v(-h, 0.0, 0.0), n0),
            (p0 + v(h, 0.0, 0.0), n0),
            (p1 + v(h, 0.0, 0.0), n1),
        );
        cyl.tri(
            (p0 + v(-h, 0.0, 0.0), n0),
            (p1 + v(h, 0.0, 0.0), n1),
            (p1 + v(-h, 0.0, 0.0), n1),
        );
        for s in [-h, h] {
            let n = v(s.signum(), 0.0, 0.0);
            cyl.tri(
                (v(s, 0.0, 0.0), n),
                (p0 + v(s, 0.0, 0.0), n),
                (p1 + v(s, 0.0, 0.0), n),
            );
        }
    }

    // Wedge: full height at the back (+Z), sloping down to the front (-Z).
    let mut wedge = MeshBuilder {
        center: v(0.0, -0.2, 0.2),
        ..Default::default()
    };
    wedge.flat(&[v(-h, -h, -h), v(h, -h, -h), v(h, -h, h), v(-h, -h, h)]); // bottom
    wedge.flat(&[v(-h, -h, h), v(h, -h, h), v(h, h, h), v(-h, h, h)]); // back
    wedge.flat(&[v(-h, -h, -h), v(h, -h, -h), v(h, h, h), v(-h, h, h)]); // slope
    wedge.flat(&[v(-h, -h, -h), v(-h, -h, h), v(-h, h, h)]); // left
    wedge.flat(&[v(h, -h, -h), v(h, -h, h), v(h, h, h)]); // right

    // Corner wedge: apex above the right-front corner.
    let mut corner = MeshBuilder {
        center: v(0.25, -0.3, -0.25),
        ..Default::default()
    };
    let apex = v(h, h, -h);
    let (b0, b1, b2, b3) = (v(-h, -h, -h), v(h, -h, -h), v(h, -h, h), v(-h, -h, h));
    corner.flat(&[b0, b1, b2, b3]);
    corner.flat(&[apex, b1, b2]);
    corner.flat(&[apex, b0, b1]);
    corner.flat(&[apex, b2, b3]);
    corner.flat(&[apex, b3, b0]);

    // Explicitly mark only flat oblique primitive faces. Curved normals and
    // authored union projection tags retain their existing material mapping.
    for mesh in [&mut wedge, &mut corner] {
        for vertex in &mut mesh.verts {
            let n = Vec3::from_array(vertex.normal).abs();
            if n.y > 0.0001 && (n.x > 0.0001 || n.z > 0.0001) {
                vertex.projection[0] = -99.0;
            }
        }
    }
    vec![
        block.verts,
        ball.verts,
        cyl.verts,
        wedge.verts,
        corner.verts,
    ]
}

/// The triangles of a built-in Wedge / CornerWedge in unit-part space (the
/// same shapes the meshes above draw); None for other kinds. Decals and
/// Textures are projected onto them (viewport.rs), as Studio clips a
/// Texture on a wedge's Front or Top to its slope.
pub fn shape_triangles(kind: MeshKind) -> Option<Vec<[Vec3; 3]>> {
    let h = 0.5;
    let v = Vec3::new;
    let quad = |q: [Vec3; 4]| [[q[0], q[1], q[2]], [q[0], q[2], q[3]]];
    let mut out = Vec::new();
    match kind {
        MeshKind::Wedge => {
            out.extend(quad([v(-h, -h, -h), v(h, -h, -h), v(h, -h, h), v(-h, -h, h)]));
            out.extend(quad([v(-h, -h, h), v(h, -h, h), v(h, h, h), v(-h, h, h)]));
            out.extend(quad([v(-h, -h, -h), v(h, -h, -h), v(h, h, h), v(-h, h, h)]));
            out.push([v(-h, -h, -h), v(-h, -h, h), v(-h, h, h)]);
            out.push([v(h, -h, -h), v(h, -h, h), v(h, h, h)]);
        }
        MeshKind::CornerWedge => {
            let apex = v(h, h, -h);
            let (b0, b1, b2, b3) = (v(-h, -h, -h), v(h, -h, -h), v(h, -h, h), v(-h, -h, h));
            out.extend(quad([b0, b1, b2, b3]));
            out.push([apex, b1, b2]);
            out.push([apex, b0, b1]);
            out.push([apex, b2, b3]);
            out.push([apex, b3, b0]);
        }
        _ => return None,
    }
    // Winding doesn't matter here: the projection keeps triangles by the
    // normal's side, so orient each one away from the shape's centre.
    let centre = if kind == MeshKind::Wedge { v(0.0, -0.2, 0.2) } else { v(0.25, -0.3, -0.25) };
    for tri in &mut out {
        let n = (tri[1] - tri[0]).cross(tri[2] - tri[0]);
        if n.dot((tri[0] + tri[1] + tri[2]) / 3.0 - centre) < 0.0 {
            tri.swap(1, 2);
        }
    }
    Some(out)
}

thread_local! {
    static REUSE_TEXTURE_SLOT: std::cell::Cell<Option<u32>> = const { std::cell::Cell::new(None) };
}

/// The next part texture upload on this thread replaces slot `index`
/// instead of taking a new one (assets.rs, for EditableImage updates; `None`
/// when the image has none to replace).
pub fn reuse_texture_slot(index: Option<u32>) {
    REUSE_TEXTURE_SLOT.with(|c| c.set(index));
}

#[cfg(test)]
mod sort_tests {
    use super::sort_stable_by;

    #[test]
    fn index_sort_matches_a_stable_in_place_sort() {
        let mut seed = 7u32;
        let mut next = || {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            seed >> 24
        };
        for n in [0usize, 1, 2, 7, 64, 1000] {
            let v: Vec<(f32, u32)> = (0..n).map(|i| ((next() % 9) as f32, i as u32)).collect();
            let mut a = v.clone();
            a.sort_by(|x, y| y.0.total_cmp(&x.0));
            let mut b = v.clone();
            sort_stable_by(&mut b, |x, y| y.0.total_cmp(&x.0));
            assert_eq!(a, b);
        }
    }
}

#[cfg(test)]
mod shader_tests {
    use super::{shader_source, wgpu};

    #[test]
    fn wgsl_shader_variants_parse_and_validate() {
        for (reduced, storage_lights, compact_mat) in [
            (false, true, false),
            (true, true, false),
            (true, false, true),
        ] {
            let wgsl = shader_source(reduced, storage_lights, compact_mat);
            let module = wgpu::naga::front::wgsl::parse_str(&wgsl)
                .unwrap_or_else(|e| panic!(
                    "WGSL parse failed (reduced={reduced}, storage={storage_lights}, compact={compact_mat}):\n{}",
                    e.emit_to_string(&wgsl)
                ));
            let mut validator = wgpu::naga::valid::Validator::new(
                wgpu::naga::valid::ValidationFlags::all(),
                wgpu::naga::valid::Capabilities::all(),
            );
            validator.validate(&module).unwrap_or_else(|e| panic!(
                "WGSL validation failed (reduced={reduced}, storage={storage_lights}, compact={compact_mat}):\n{}",
                e.emit_to_string(&wgsl)
            ));
        }
    }
}
