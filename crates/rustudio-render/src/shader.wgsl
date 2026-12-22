const VIEWPORT_SAMPLES: i32 = 4;

// rustudio viewport shader: sky, parts, lines, shadows and the final image.
//
// Lighting follows Roblox Studio's own shaders and measurements (see
// docs/MECHANICS.md, "Lighting"): colours are linearised by squaring (gamma 2.0),
// light = Ambient + max(OutdoorAmbient - Ambient, 0) x sky visibility
// + sun x shadow + local lights, the scene is drawn into a float target,
// and the post pass applies exposure, the tone mapper (Default: Studio's
// measured curve; Retro: sqrt), colour correction and bloom.

struct Globals {
    view_proj: mat4x4<f32>,
    inv_view_proj: mat4x4<f32>, // camera-relative (camera at the origin): world = cam_pos + (inv * ndc).xyz / w
    cam_pos: vec4<f32>,
    sun_dir: vec4<f32>,      // xyz toward the sun, w irradiance (0.5 x Brightness)
    sun_color: vec4<f32>,    // rgb (ColorShift_Top hue, average 1), w LightingStyle (0 Realistic, 1 Soft)
    ambient: vec4<f32>,      // Ambient (squared), w celestial bodies (0 off, +1 on w/ sun_dir=sun, -1 on w/ sun_dir=moon)
    outdoor: vec4<f32>,      // max(OutdoorAmbient - Ambient, 0) (squared)
    sky_top: vec4<f32>,      // rgb gradient top, w Sky.SunAngularSize (radians)
    sky_horizon: vec4<f32>,  // rgb gradient horizon, w Sky.MoonAngularSize (radians)
    params: vec4<f32>,       // x lights, y exposure (2^ExposureCompensation), z tonemapper (0 Default, 1 Retro), w sky (0 gradient, 1 box)
    fog: vec4<f32>,          // x FogStart, y FogEnd, z on, w sky brightness
    fog_color: vec4<f32>,
    cc: vec4<f32>,           // ColorCorrection Brightness, Contrast, Saturation, on
    cc_tint: vec4<f32>,      // TintColor, w Bloom Intensity
    bloom: vec4<f32>,        // x Threshold, y Size (BloomEffect units, 24 = Studio's glow), z shadows on
    sun_casc: array<mat4x4<f32>, 4>, // the sun's shadow cascades: world to the tile's (u, v, depth)
    sun_sphere: array<vec4<f32>, 4>, // each cascade's sphere: centre, radius squared
    sun_rect: array<vec4<f32>, 4>,   // each tile in the atlas: corner, size (UV)
    sky_rot: vec4<f32>,      // x Sky.StarCount (0..5000), y blur size, z debug view, w 1 = the drawn sky takes the time-of-day levels (a custom Sky)
    env: array<vec4<f32>, 6>, // skybox irradiance x EnvironmentDiffuseScale (+X, -X, +Y, -Y, +Z, -Z)
    sky_tint: vec4<f32>,     // the sky (and its light) by time of day: 1 by day, a dim blue at dusk, 0 deep at night
    lightgrid: vec4<f32>,    // xyz Studio's light grid's first voxel, w studs out along the normal (0 = none yet)
    atmos: vec4<f32>,        // Atmosphere: rgb haze band colour, w band strength at the horizon (0 = none)
    env_spec: vec4<f32>,     // x EnvironmentSpecularScale (0 when the Technology has no sky reflection), y roughness
    lightocc: vec4<f32>,     // xyz the light occupancy grid's first voxel, w studs per voxel (0 = no grid)
    atmos_cube: array<vec4<f32>, 6>, // Atmosphere haze toward +X, -X, +Y, -Y, +Z, -Z (irradiance x FogColor)
    atmos_sky: vec4<f32>,    // x fogOffset.x, y fogOffset.y, z Glare, w Offset
    atmos_glare: vec4<f32>,  // xyz glare exponents (from Decay)
    env_indoor: array<vec4<f32>, 6>, // AmbientCube[6..11]: indoor environment irradiance x EnvironmentDiffuseScale
    sky_grad: array<vec4<f32>, 2>,   // SkyGradientTop (c0^2, w EnvDiffuse), SkyGradientBottom (c1^2, w EnvSpecular)
    lamp1: vec4<f32>,        // Lamp1: the back light (faces turned away from the sun / moon), rgb
    ssao: vec4<f32>,         // half projection diagonal, near plane, SSAO on
    dof: vec4<f32>,
    perf: vec4<f32>,         // x shading detail, y 1 = flat probe (see render.rs), z/w spare
    low_ambient: vec4<f32>,
    low_outdoor: vec4<f32>,
};

struct Light {
    pos_range: vec4<f32>,    // position, Range
    color: vec4<f32>,        // rgb colour^2 x Brightness, w kind (0 point, 1 spot, 2 surface)
    dir: vec4<f32>,          // spot / surface direction, w cos(half angle)
    extra: vec4<f32>,        // surface: half width / height of the face, z 1 = Shadows (parts block it), w unused
    surface_u: vec4<f32>,
    surface_v: vec4<f32>,
};

@group(0) @binding(0) var<uniform> g: Globals;
//#if STORAGE_LIGHTS
@group(0) @binding(1) var<storage, read> lights: array<Light>;
//#else
@group(0) @binding(1) var<uniform> lights: array<Light, 64>;
//#endif
@group(0) @binding(2) var sky_tex: texture_cube<f32>;
@group(0) @binding(3) var sky_sampler: sampler;
// The sun's shadow cascades (sun_shadow.rs): EVSM moments, four tiles.
@group(0) @binding(4) var sun_evsm_tex: texture_2d<f32>;
@group(0) @binding(11) var lightgrid_tex: texture_3d<f32>;
// Local light shadows (Studio's Future path, Studio measurements "Local light
// shadows"): EVSM moments per cube face, packed in one atlas.
struct ShadowSlot {
    vp: array<mat4x4<f32>, 6>, // per face (+X, −X, +Y, −Y, +Z, −Z): view-projection
    pos: vec4<f32>,            // light position, w 1 / Range
};
// (Bindings 14, 15 and 21 are left out of the reduced binding set for
// OpenGL's 16 texture units: render.rs REDUCED_BINDINGS.)
//#if FULL_BINDINGS
@group(0) @binding(15) var lshadow_tex: texture_2d<f32>;
//#endif
@group(0) @binding(16) var lshadow_sampler: sampler;
//#if FULL_BINDINGS
@group(0) @binding(17) var<storage, read> lshadow_slots: array<ShadowSlot>;
//#endif
@group(0) @binding(20) var localgrid_tex: texture_3d<f32>;
@group(0) @binding(12) var lightocc_tex: texture_3d<f32>;
// The scene environment probe (env_probe.rs): PrefilteredEnvIndoorTexture
// and PrefilteredEnvBlendTargetTexture, linear RGB, 128 px, 8 levels.
@group(0) @binding(13) var indoor_tex: texture_cube<f32>;
//#if FULL_BINDINGS
@group(0) @binding(21) var indoor_next: texture_cube<f32>;
@group(0) @binding(14) var brdf_lut: texture_2d<f32>;
//#endif

@group(2) @binding(0) var glass_scene: texture_2d<f32>;
@group(2) @binding(1) var glass_depth: texture_2d<f32>;

fn glass_scene_at(world: vec3<f32>, normal: vec3<f32>, alpha: f32) -> vec4<f32> {
    let delta = g.cam_pos.xyz - world;
    let eta = mix(0.66, 1.0, (1.0 - alpha) * (1.0 - alpha));
    let projected = g.view_proj * vec4<f32>(world, 1.0);
    let displaced = g.view_proj * vec4<f32>(g.cam_pos.xyz -
        (delta * (1.0 + 3.0 * eta / max(dot(delta, normal), 0.01)) + normal * (3.0 * (1.0 - eta))), 1.0);
    let uv = projected.xy / projected.w * vec2<f32>(0.5, -0.5) + vec2<f32>(0.5);
    let refracted = displaced.xy / displaced.w * vec2<f32>(0.5, -0.5) + vec2<f32>(0.5);
    let edge = refracted - vec2<f32>(0.5);
    let offset = (refracted - uv) * clamp(vec2<f32>(1.0) - 4.0 * edge * edge, vec2<f32>(0.0), vec2<f32>(1.0));
    let size = vec2<f32>(textureDimensions(glass_scene));
    let bias = offset / max(length(offset), 1e-8) / size;
    var behind = 1e9;
    for (var side = -1; side <= 1; side += 2) {
        let test_uv = clamp(refracted + f32(side) * bias, vec2<f32>(0.0), vec2<f32>(1.0));
        let pixel = clamp(vec2<i32>(test_uv * size), vec2<i32>(0), vec2<i32>(size) - vec2<i32>(1));
        // Reversed-Z depth -> clip w (Studio's depth copy stores viewZ / 500).
        let z = textureLoad(glass_depth, pixel, 0).r;
        let pos = g.inv_view_proj * vec4<f32>(test_uv * vec2<f32>(2.0, -2.0) + vec2<f32>(-1.0, 1.0), z, 1.0);
        let clip = g.view_proj * vec4<f32>(pos.xyz / pos.w + g.cam_pos.xyz, 1.0);
        behind = min(behind, select(clip.w, 1e9, z == 0.0));
    }
    return textureSampleLevel(glass_scene, sky_sampler, uv + offset * clamp(behind - projected.w, 0.0, 1.0), 0.0);
}

fn sq(c: vec3<f32>) -> vec3<f32> {
    return c * c;
}

// DefaultUnifiedNeonFS.0..3: 4 * pow(1.35 * encoded Color3, 4).
// Instance colours are already squared, so square again in linear space.
const NEON_GLOW: f32 = 13.286025; // 4 * 1.35^4

// See-through Neon, as Studio draws it (Laser Tag RenderDoc captures,
// checks/laser-tag-parity/render/findings.md): DefaultUnifiedNeonFS writes
// e = sqrt(clamp(L × Exposure_DoFDistance.y)) (CB0[20].y = 0.25 × exposure)
// with alpha 1 − visibility × Transparency, and the pipeline blends
// SrcAlpha / InvSrcAlpha into the R10G10B10A2_UNORM scene, i.e. in that
// square-root encoding; ImageProcessFXCompositionLinearFS decodes 4 e².
// The scene here is linear float, so the encoded blend is done against the
// opaque snapshot (glass_scene) and returned premultiplied: exact over the
// opaque scene, see-through layers between keep their (1 − alpha) share.
fn neon_over_scene(glow: vec3<f32>, a: f32, frag: vec2<f32>) -> vec4<f32> {
    let k = 0.25 * max(g.params.y, 1e-4);
    let size = vec2<i32>(textureDimensions(glass_scene));
    let behind = max(textureLoad(glass_scene, clamp(vec2<i32>(frag), vec2<i32>(0), size - vec2<i32>(1)), 0).rgb, vec3<f32>(0.0));
    let e = a * sqrt(clamp(glow * k, vec3<f32>(0.0), vec3<f32>(1.0)))
        + (1.0 - a) * sqrt(clamp(behind * k, vec3<f32>(0.0), vec3<f32>(1.0)));
    let blended = e * e / k;
    return vec4<f32>(max(blended - (1.0 - a) * behind, vec3<f32>(0.0)), a);
}
// Terrain water: the share of the sun its colour takes (all of it, shadowed,
// as Studio's LQ water: CB0[15] × skylight shadow), and
// how opaque its surface is seen from below (Studio draws it as the lit
// colour; estimated from an offline Studio's underwater shot).
const WATER_SUN: f32 = 1.0;
const WATER_BELOW_ALPHA: f32 = 0.9;
// With the camera under water, Studio draws the surface over it (terrain
// Place A) but none of the water's walls to air (Place B F4, round 25): only
// faces whose normal is at least this upright are drawn then (fog.z 2 is
// the underwater fog).
const WATER_INSIDE_MIN_UP: f32 = 0.5;
// Local lights (fitted to Studio, RMS ~3 levels): full strength out to
// LIGHT_FADE_START x Range, then x = d - 0.7 Range fades as
// 110 / (110 + x^2) times a smoothstep window to 0 at Range.
const LIGHT_FADE_START: f32 = 0.71; // Studio light record: inner = 0.71 × Range (mech::LIGHT_INNER)
const LIGHT_FALLOFF_K: f32 = 110.0;

// Glass reflection (fitted to Studio's Glass cubes, day and unlit).

/// ImageProcessFXCompositionLinearFS consumes linear scene values and emits
/// the rational curve directly. Its coefficients already map to display colour;
/// applying a second square root lifted highlights and flattened contrast.
fn tonemap(x: vec3<f32>) -> vec3<f32> {
    let y = max(x, vec3<f32>(0.0));
    if (g.params.z >= 0.5) { return sqrt(clamp(y,vec3<f32>(0.0),vec3<f32>(1.0))); }
    let mapped = y * (0.3 * y + vec3<f32>(0.4)) / (y * (0.3 * y + vec3<f32>(0.38)) + vec3<f32>(0.12));
    return clamp(mapped,vec3<f32>(0.0),vec3<f32>(1.0));
}

/// Split-sum environment BRDF terms (A, B) for a roughness and N·V: the
/// analytic fit to the usual lookup table (Karis 2014, mobile). Studio
/// reads PrecomputedBRDFTexture at (roughness, N·V).
fn env_brdf(rough: f32, nv: f32) -> vec2<f32> {
    let q = rough * vec4<f32>(-1.0, -0.0275, -0.572, 0.022) + vec4<f32>(1.0, 0.0425, 1.04, -0.04);
    let a004 = min(q.x * q.x, exp2(-9.28 * nv)) * q.x + q.y;
    return vec2<f32>(-1.04, 1.04) * a004 + q.zw;
}

/// Distance falloff of a local light at distance `d` with range `r`.
fn light_falloff(d: f32, r: f32) -> f32 {
    let start = LIGHT_FADE_START * r;
    let x = clamp(d, start, r) - start;
    let t = x / max(r - start, 1e-4);
    let window = 2.0 * t * t * t - 3.0 * t * t + 1.0;
    return window * LIGHT_FALLOFF_K / (LIGHT_FALLOFF_K + x * x);
}

// Atmosphere: Studio's AdvSkyFS. The
// sky shows through the haze by t = exp2(fogOffset.x / (0.001 +
// max(dir.y, 1e-5)^fogOffset.y)); the haze is the skybox's irradiance cube
// times FogColor, plus the sun's glare; sky = mix(haze, skybox, t).

/// How much of the skybox shows through the haze in this direction (1 = no Atmosphere).
fn atmos_t(dir: vec3<f32>) -> f32 {
    if (g.atmos.w < 0.5) {
        return 1.0;
    }
    let y = max(dir.y, 1e-5);
    return clamp(exp2(g.atmos_sky.x / (ATMOS_T_EPS + pow(y, g.atmos_sky.y))), 0.0, 1.0);
}

/// The haze in this direction: the irradiance cube weighted by dir² (AdvSkyFS).
fn atmos_haze(dir: vec3<f32>) -> vec3<f32> {
    let p = clamp(dir, vec3<f32>(0.0), vec3<f32>(1.0));
    let n = clamp(-dir, vec3<f32>(0.0), vec3<f32>(1.0));
    let p2 = p * p;
    let n2 = n * n;
    return g.atmos_cube[0].rgb * p2.x + g.atmos_cube[1].rgb * n2.x
        + g.atmos_cube[2].rgb * p2.y + g.atmos_cube[3].rgb * n2.y
        + g.atmos_cube[4].rgb * p2.z + g.atmos_cube[5].rgb * n2.z;
}

fn sky_color(dir: vec3<f32>) -> vec3<f32> {
    return sky_color_lod(dir, 0.0);
}

/// The sky as a surface of this roughness reflects it: Studio reads its
/// prefiltered cube at mip roughness × ENV_SPEC_LOD_SPAN; here that span
/// ends at the skybox's coarsest mip.
fn sky_rough(dir: vec3<f32>, rough: f32) -> vec3<f32> {
    let top = g.low_outdoor.w;
    return sky_color_lod(dir, max(top - ENV_SPEC_LOD_SPAN * (1.0 - rough), 0.0));
}

fn sky_color_lod(dir: vec3<f32>, lod: f32) -> vec3<f32> {
    return sky_color_lod_k(dir, lod, vec3<f32>(1.0));
}

/// Studio's PrefilteredEnvTexture at `lod_from_base` (0..5 from the 128px
/// base mip). When Atmosphere is baked into the prefiltered mips of `sky_tex`
/// (`g.atmos_glare.w > 0.5`), those mips already contain AdvSkyEnvFS
/// (sky + haze + sun glare) GGX-prefiltered and sqrt(lin / 4) encoded, so
/// sampling stays smooth across the horizon instead of dropping to haze at
/// dir.y <= 0.
fn env_sky_lod(dir: vec3<f32>, lod_from_base: f32) -> vec3<f32> {
    let top = g.low_outdoor.w;
    let lod = min(max(top - (ATMOS_ENV_CUBE_LEVELS - 1.0), 0.0) + lod_from_base, top);
    if (g.atmos_glare.w > 0.5 && g.params.w > 0.5) {
        let t = textureSampleLevel(sky_tex, sky_sampler, dir, lod).rgb;
        return 4.0 * sq(t);
    }
    return sky_color_lod(dir, lod);
}

/// The drawn sky's time-of-day level in this direction, squared (1 for
/// Studio's default sky, which sky_tint dims instead): Studio's SkyVS /
/// AdvSkyVS multiply the skybox texel by mix(c1, c0, clamp(y / 1700, 0, 1)),
/// y the sky mesh's height there, and the FS squares it (c0, c1 the
/// SkyGradientTop / Bottom levels, unsquared). The mesh's height isn't read
/// from Studio; y / 1700 = SKY_LEVEL_Q0 + dir.y was fitted to a Vinegar
/// Studio (2026-11-15: a game's afternoon sky alone,
/// EnvironmentDiffuseScale 0, 14:00 / 18:00 / 19:00 / 20:30, camera
/// pitched 5° and 40°: mean error under 0.6 of 255 per channel; the level
/// is the same at camera heights 0 to 1400, so the mesh moves with the
/// camera). Below that height the sky takes c1 (rows under the horizon
/// match Studio's to the level).
const SKY_LEVEL_Q0: f32 = 0.27;
fn sky_level(dir: vec3<f32>) -> vec3<f32> {
    if (g.sky_rot.w <= 0.0) {
        return vec3<f32>(1.0);
    }
    let q = clamp(SKY_LEVEL_Q0 + dir.y, 0.0, 1.0);
    let l = mix(sqrt(max(g.sky_grad[1].rgb, vec3<f32>(0.0))), sqrt(max(g.sky_grad[0].rgb, vec3<f32>(0.0))), q);
    return l * l;
}

/// sky_color_lod with the skybox's texels (before any haze) times `k`.
fn sky_color_lod_k(dir: vec3<f32>, lod: f32, k: vec3<f32>) -> vec3<f32> {
    var c: vec3<f32>;
    if (g.params.w > 0.5) {
        // Skybox faces (Sky or Studio's default), dimmed at night.
        let t = textureSampleLevel(sky_tex, sky_sampler, dir, lod).rgb;
        c = sq(t) * k * select(vec3<f32>(1.0), g.sky_tint.rgb, g.sky_tint.w > 0.5);
    } else {
        let h = clamp(dir.y, -1.0, 1.0);
        c = mix(g.sky_horizon.rgb, g.sky_top.rgb, pow(max(clamp(h, 0.0, 1.0), 1e-6), 0.55));
        if (h < 0.0) {
            c = mix(g.sky_horizon.rgb, g.sky_horizon.rgb * 0.55, clamp(-h * 3.0, 0.0, 1.0));
        }
        c = c * g.sky_tint.rgb;
    }
    if (g.atmos.w < 0.5) {
        return c;
    }
    let t = atmos_t(dir);
    // The sun's glare: Lamp0Color x clamp((0.5 + 0.5 dot(dir, toward sun))^exp x (1 - t)) x Glare.
    let gl = clamp(pow(vec3<f32>(max(0.5 + 0.5 * dot(dir, normalize(g.sun_dir.xyz)), 1e-6)), g.atmos_glare.xyz) * (1.0 - t),
        vec3<f32>(0.0), vec3<f32>(1.0)) * g.atmos_sky.z;
    let haze = atmos_haze(dir) + g.sun_color.rgb * g.sun_dir.w * gl;
    return mix(haze, c, t);
}

// ------------------------------------------------------------------ sky

struct SkyOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) ndc: vec2<f32>,
};

@vertex
fn vs_sky(@builtin(vertex_index) i: u32) -> SkyOut {
    let x = f32(i32(i & 1u) * 4 - 1);
    let y = f32(i32(i >> 1u) * 4 - 1);
    var o: SkyOut;
    // Slightly above 0.0 (still < NEAR / FAR) so GLES3's 2*z - w stays strictly
    // inside (-1, 1) and never clips at z == -w; passes GreaterEqual on clear 0.0.
    o.pos = vec4<f32>(x, y, 1e-5, 1.0);
    o.ndc = vec2<f32>(x, y);
    return o;
}

/// The camera is in terrain water (fog.z 2; 3 is Atmosphere).
fn under_water() -> bool {
    return g.fog.z > 1.5 && g.fog.z < 2.5;
}

/// How fogged a point `d` studs away is: Lighting's FogStart / FogEnd fog,
/// or under terrain water (fog.z 2) Studio's exp2 curve, 2^(a − k·d) − 1
/// visible. FogStart / FogEnd use the same form (Windows 0.744 Studio:
/// k = 1 / (FogEnd − FogStart), FogParams = (k·FogEnd, 0, −k, 1)), so
/// 2^((FogEnd − d) / (FogEnd − FogStart)) − 1 is visible: not linear
///.
fn fog_amount(d: f32) -> f32 {
    if (g.fog.z > 2.5) {
        // Atmosphere: e^(−k·d), kept in exp2 form.
        return 1.0 - clamp(exp2(g.fog.x - g.fog.y * d), 0.0, 1.0);
    }
    if (g.fog.z > 1.5) {
        return 1.0 - clamp(exp2(g.fog.x - g.fog.y * d) - 1.0, 0.0, 1.0);
    }
    return 1.0 - clamp(exp2((g.fog.y - d) / max(g.fog.y - g.fog.x, 1e-3)) - 1.0, 0.0, 1.0);
}

/// The fog's colour; under water the WaterColor lit by ambient and sun.
fn fog_rgb() -> vec3<f32> {
    if (under_water()) {
        return g.fog_color.rgb * (g.ambient.rgb + g.outdoor.rgb + g.sun_color.rgb * g.sun_dir.w * max(g.sun_dir.y, 0.0));
    }
    return g.fog_color.rgb;
}

/// The fog's colour for a point: with an Atmosphere, the sky behind it
/// (Studio's FS samples its sky cube along the view ray when FogParams.w
/// is 0); otherwise fog_rgb.
fn fog_rgb_at(world: vec3<f32>) -> vec3<f32> {
    if (g.fog.z > 2.5) {
        // Studio's part FS: PrefilteredEnvTexture along the view ray at
        // mip max(Offset, visibility) x 5.
        let rel = world - g.cam_pos.xyz;
        let vis = 1.0 - fog_amount(length(rel));
        return env_sky_lod(normalize(rel), max(g.atmos_sky.w, vis) * ATMOS_FOG_MIP);
    }
    return fog_rgb();
}

fn hash3(p: vec3<f32>) -> f32 {
    return fract(sin(dot(p, vec3<f32>(12.9898, 78.233, 37.719))) * 43758.5453);
}

@fragment
fn fs_sky(in: SkyOut) -> @location(0) vec4<f32> {
    // inv_view_proj is camera-relative, so the far point is the direction
    // (subtracting a far-out cam_pos here made the sky wobble as it moved).
    let far = g.inv_view_proj * vec4<f32>(in.ndc, 1.0, 1.0);
    let dir = normalize(far.xyz / far.w);
    var c = sky_color_lod_k(dir, 0.0, sky_level(dir));
    if (under_water()) {
        return vec4<f32>(fog_rgb(), 1.0);
    }
    let haze_vis = atmos_t(dir);
    // Stars on a night sky (Sky.StarCount > 0), scaled continuously by StarCount:
    // each its own brightness, most faint (round 26: Studio's stars read 28 on
    // screen at the median, a few up to ~190; they were all 200 here), under the haze band.
    if (g.sky_rot.x > 0.0 && dir.y > 0.0) {
        let star_density = clamp(g.sky_rot.x / 3000.0, 0.0, 2.0);
        let star_thresh = 1.0 - 0.0015 * star_density;
        let cell = floor(dir * 300.0);
        let s = step(star_thresh, hash3(cell)) * pow(hash3(cell + vec3<f32>(7.31, 1.7, 3.9)), 4.0);
        c += vec3<f32>(s * 0.6) * (1.0 - g.fog.w) * haze_vis;
    }
    // Celestial bodies (Sky.CelestialBodiesShown): bright solar disc + soft halo
    // along true sun direction, and crisp moon disc opposite when above horizon.
    if (abs(g.ambient.w) > 0.5) {
        let sun_sign = select(-1.0, 1.0, g.ambient.w > 0.0);
        let sun_dir = normalize(g.sun_dir.xyz) * sun_sign;
        let moon_dir = -sun_dir;
        let above_ground = smoothstep(-0.02, 0.02, dir.y);
        let sun_half = g.sky_top.w * 0.5;
        if (sun_half > 1e-4 && sun_dir.y > -0.1) {
            let sun_elev = smoothstep(-0.08, 0.05, sun_dir.y);
            let sun_ang = acos(clamp(dot(dir, sun_dir), -1.0, 1.0));
            let core_r = sun_half * 0.28;
            let disc = 1.0 - smoothstep(core_r * 0.82, core_r * 1.08, sun_ang);
            let u1 = sun_ang / max(sun_half * 0.65, 1e-4);
            let u2 = sun_ang / max(sun_half * 1.45, 1e-4);
            let halo = exp(-u1 * u1) * 0.55 + exp(-u2 * u2) * 0.18;
            let sun_vis = sun_elev * above_ground * mix(0.35, 1.0, haze_vis);
            let sun_col = vec3<f32>(1.0, 0.96, 0.88);
            c += sun_col * (disc * 4.5 + halo * 0.9) * sun_vis;
        }
        let moon_half = g.sky_horizon.w * 0.5;
        if (moon_half > 1e-4 && moon_dir.y > -0.05) {
            let moon_elev = smoothstep(-0.05, 0.05, moon_dir.y);
            let moon_ang = acos(clamp(dot(dir, moon_dir), -1.0, 1.0));
            let moon_r = moon_half * 0.45;
            let moon_disc = 1.0 - smoothstep(moon_r * 0.92, moon_r * 1.03, moon_ang);
            let um = moon_ang / max(moon_half * 0.9, 1e-4);
            let moon_glow = exp(-um * um) * 0.12;
            let moon_vis = moon_elev * above_ground * haze_vis;
            let moon_col = vec3<f32>(0.84, 0.90, 1.0);
            c = mix(c, moon_col * 1.15, moon_disc * moon_vis);
            c += moon_col * moon_glow * moon_vis;
        }
    }
    return vec4<f32>(c, 1.0);
}

// ---------------------------------------------------------------- parts

struct PartIn {
    @location(0) pos: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) r0: vec4<f32>,   // right axis, pos.x
    @location(3) r1: vec4<f32>,   // up axis, pos.y
    @location(4) r2: vec4<f32>,   // back axis, pos.z
    @location(5) size: vec4<f32>, // size, w depth bias
    @location(6) color: vec4<f32>,
    @location(7) extra: vec4<f32>, // x material (1 neon, 2 smooth, 3 glass, 4 metal), y placeholder, z Reflectance (+ 2 hovered), w texture mode
    @location(8) uv: vec2<f32>,
    @location(12) projection: vec4<f32>,
    @location(9) uvt: vec4<f32>,   // uv scale (xy) and offset (zw)
    @location(10) emissive: vec4<f32>, // SurfaceAppearance EmissiveTint^2 x EmissiveStrength
    @location(11) vcol: vec4<f32>,     // per-vertex colour (sRGB; a 0 = the part's Color): a 1 union child colours, a in [-2, -1] mesh vertex colours (alpha -a - 1)
    @location(13) tint: vec4<f32>,     // SurfaceAppearance.Color (sRGB, 0..1), w 1 = drawn with a SurfaceAppearance
};

struct PartOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) world: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) color: vec4<f32>,
    @location(3) extra: vec4<f32>,
    @location(4) local: vec3<f32>,
    @location(5) uv: vec2<f32>,
    @location(6) emissive: vec3<f32>,
    @location(7) emissive_albedo: f32,
    @location(8) half: vec3<f32>,
    @location(9) objn: vec3<f32>,
    // Material map scale per stud (uvt.xy).
    @location(10) mscale: vec4<f32>,
    @location(11) @interpolate(flat) oblique: u32,
    // Mesh vertex colour (sRGB, squared per fragment) and alpha; (1, 1, 1, 1) without one.
    @location(12) vtint: vec4<f32>,
    @location(13) @interpolate(flat) tint: vec4<f32>,
};

@group(0) @binding(7) var studs_tex: texture_2d<f32>;
@group(0) @binding(8) var studs_sampler: sampler;
@group(0) @binding(22) var low_material_sampler: sampler;
// Material texture packs (matpack.rs), one layer per pack: colour + height,
// and normal X/Y + roughness + metalness.
@group(0) @binding(9) var mat_albedo: texture_2d_array<f32>;
@group(0) @binding(10) var mat_surface: texture_2d_array<f32>;
@group(0) @binding(19) var mat_emission: texture_2d_array<f32>;
// Studio's PartMaterialConsts per material layer (render.rs MaterialArrays,
// mech.rs PART_MATERIAL_FULL_*): five rows per layer; see render.rs.
// Then the 32² detiling noise and packed 128² Wang indices.
//#if COMPACT_MAT_PARAMS
const MAT_PARAM_LAYERS: u32 = 128u;
@group(0) @binding(18) var<uniform> mat_params: array<vec4<f32>, 896>;
//#else
const MAT_PARAM_LAYERS: u32 = 256u;
@group(0) @binding(18) var<uniform> mat_params: array<vec4<f32>, 2560>;
//#endif

/// The detiling noise at `uv`, bilinear and wrapping like Studio's sampler.
fn detile_noise(uv: vec2<f32>) -> f32 {
    let p = uv * 32.0 - vec2<f32>(0.5);
    let f = fract(p);
    let i = vec2<i32>(floor(p));
    var v: array<f32, 4>;
    for (var k = 0; k < 4; k++) {
        let c = (i + vec2<i32>(k & 1, k >> 1)) & vec2<i32>(31);
        let n = u32(c.y * 32 + c.x);
        v[k] = mat_params[5u * MAT_PARAM_LAYERS + n / 4u][n % 4u];
    }
    return mix(mix(v[0], v[1], f.x), mix(v[2], v[3], f.x), f.y);
}

// Point/wrap Wang index, DDS channels L and A exposed as RG by Studio.
fn wang_uv(uv: vec2<f32>) -> vec2<f32> {
//#if COMPACT_MAT_PARAMS
    return uv;
//#else
    let tile = uv * WANG_CELLS;
    let cell = vec2<i32>(floor(tile)) & vec2<i32>(127);
    let n = u32(cell.y * 128 + cell.x);
    let packed = u32(mat_params[5u * MAT_PARAM_LAYERS + 256u + n / 16u][(n / 4u) % 4u]);
    let index = (packed >> ((n % 4u) * 4u)) & 15u;
    return (vec2<f32>(f32(index & 3u), f32(index >> 2u)) + fract(tile)) / WANG_CELLS;
//#endif
}

/// A normal map texel (Roblox maps: X right, Y up the image) as (x, y, z).
fn mat_normal(t: vec4<f32>) -> vec3<f32> {
    let xy = t.rg * 2.0 - vec2<f32>(1.0);
    return vec3<f32>(xy, sqrt(clamp(1.0 - dot(xy, xy), 0.0, 1.0)));
}

@group(1) @binding(0) var tex: texture_2d<f32>;
@group(1) @binding(1) var tex_sampler: sampler;
@group(1) @binding(2) var emissive_tex: texture_2d<f32>;
@group(1) @binding(3) var surface_tex: texture_2d<f32>;

fn part_world(v: PartIn) -> vec3<f32> {
    let l = v.pos * v.size.xyz;
    let origin = vec3<f32>(v.r0.w, v.r1.w, v.r2.w);
    return v.r0.xyz * l.x + v.r1.xyz * l.y + v.r2.xyz * l.z + origin;
}

fn part_out(v: PartIn) -> PartOut {
    let world = part_world(v);
    let s = max(v.size.xyz, vec3<f32>(1e-4));
    let n = v.r0.xyz * (v.normal.x / s.x) + v.r1.xyz * (v.normal.y / s.y) + v.r2.xyz * (v.normal.z / s.z);
    var o: PartOut;
    o.clip = g.view_proj * vec4<f32>(world, 1.0);
    // Reverse-Z: a tiny stable nudge per part (size.w) so coplanar faces of
    // two parts don't flicker.
    o.clip.z = o.clip.z * (1.0 + v.size.w);
    o.world = world;
    o.normal = normalize(n);
    o.color = v.color;
    o.vtint = vec4<f32>(1.0);
    if (v.vcol.a > 0.5) {
        o.color = vec4<f32>(sq(v.vcol.rgb), v.color.a);
    } else if (v.vcol.a < -0.5) {
        // Mesh vertex colours (mesh.rs gpu_colors): Studio's part VS takes
        // VARYING2 = COLOR0 × the instance colour, alpha included; fs_part
        // multiplies it into Color or the texture (texture × VARYING2)².
        // Squared in fs_part, after interpolation, as Studio's FS does: a
        // 0.2 → 0.8 gradient is 0.5² at its midpoint (DefaultUnified*FS).
        o.vtint = vec4<f32>(v.vcol.rgb, -v.vcol.a - 1.0);
    }
    o.extra = v.extra;
    o.local = v.pos * v.size.xyz;
    o.uv = v.uv * v.uvt.xy + select(v.uvt.zw, vec2<f32>(0.0), v.uvt.w < 0.0);
    if (v.uvt.w < 0.0 && v.uvt.w > -2.5) {
        // CSGMDL plane IDs: Studio. Tag zero preserves UVs.
        // MeshParts without TextureID share the normal-selected stud projection below.
        // Loaded positions are centered and divided by decoded extent.
        // o.local restores studs (normalized position * current Size).
        // This branch is for resized unions and MeshParts. Unchanged
        // unions use the -3 sentinel above to preserve authored UVs.
        let p = o.local;
        let modern = v.projection.w >= 9.0;
        let tag = u32(v.projection.w) - select(0u, 8u, modern);
        var uv = v.uv;
        if (tag == 1u) { uv = vec2<f32>(-p.z, -p.y); }
        else if (tag == 2u) { uv = vec2<f32>(-p.x, -p.z); }
        else if (tag == 3u) { uv = vec2<f32>(p.x, -p.y); }
        else if (tag == 4u) { uv = vec2<f32>(p.z, -p.y); }
        else if (tag == 5u) { uv = vec2<f32>(p.x, -p.z); }
        else if (tag == 6u) { uv = vec2<f32>(-p.x, -p.y); }
        if (v.uvt.w < -1.5 || all(v.projection.xyz == vec3<f32>(0.0))) {
            // Uploaded mesh normals include the normalization extent.
            let source_normal = select(v.normal, v.normal / max(v.projection.xyz, vec3<f32>(1e-4)), v.uvt.w < -1.5);
            let a = abs(source_normal);
            uv = vec2<f32>(p.x, -p.y);
            if (a.x >= a.y && a.x >= a.z) {
                uv = vec2<f32>(select(p.z, -p.z, v.normal.x > 0.0), -p.y);
            } else if (a.y >= a.z) {
                uv = vec2<f32>(select(p.x, -p.x, v.normal.y > 0.0), -p.z);
            } else if (v.normal.z < 0.0) { uv = vec2<f32>(-p.x, -p.y); }
        }
        o.uv = uv * v.uvt.xy;
    }

    o.emissive = v.emissive.rgb;
    o.emissive_albedo = v.emissive.w;
    o.tint = v.tint;
    o.half = v.size.xyz * 0.5;
    o.objn = v.normal;
    o.oblique = select(0u, 1u, v.projection.x == -99.0);
    o.mscale = v.uvt;
    return o;
}

@vertex
fn vs_part(v: PartIn) -> PartOut {
    return part_out(v);
}

/// Sun shadow: 1 lit, 0 shadowed. As Studio's part FS
/// (DefaultUnifiedFlatOpaqueFS 8): the cascades' visibility, handed to the voxel sun over
/// SUN_DIST .. SUN_DIST + 1 / HYBRID_LERP_SLOPE studs from the camera.
fn sun_shadow(world: vec3<f32>, n: vec3<f32>) -> f32 {
    return sun_visibility(world, n) * sun_cover();
}

/// Terrain.Clouds' sun cover (clouds.rs; 1 = clear), Studio's SkyAmbient.w:
/// its surface shaders scale direct sunlight by cover and SkyAmbientNoIBL
/// by skylight × (2 − cover). `sun_shadow` carries this first cover factor.
/// The Realistic part and terrain highlights apply two more factors.
fn sun_cover() -> f32 {
    return g.outdoor.w;
}

/// The outdoor ambient's gain under the clouds (2 − cover).
fn sky_gain() -> f32 {
    return 2.0 - g.outdoor.w;
}

fn sun_visibility(world: vec3<f32>, n: vec3<f32>) -> f32 {
    return sun_visibility_at(world, n, world);
}

fn sun_visibility_at(world: vec3<f32>, n: vec3<f32>, receiver: vec3<f32>) -> f32 {
    if (g.bloom.z < 0.5) { return 1.0; }
    let voxel = light_grid_sun(world, n);
    return sun_visibility_with_voxel(receiver, voxel, length(world - g.cam_pos.xyz));
}

/// Sun cascade visibility reusing an already-fetched lightgrid voxel sun channel
/// and camera distance; skips EVSM lookup beyond the hybrid handoff range.
fn sun_visibility_with_voxel(receiver: vec3<f32>, voxel: f32, cam_dist: f32) -> f32 {
    if (g.bloom.z < 0.5) { return 1.0; }
    if (g.sun_color.w > 0.5 && g.env_spec.z <= 0.5) { return voxel; }
    // Captured Soft/ShadowMap grass FS4438 _645..740 uses the same
    // distance hand-off when the map gate is enabled (cb0[53].x > 0).
    let blend = clamp((cam_dist - SUN_DIST) * HYBRID_LERP_SLOPE, 0.0, 1.0);
    if (blend >= 1.0) { return voxel; }
    let mapped = sun_shadow_map(receiver);
    if (mapped < 0.0) { return voxel; }
    return mix(mapped, voxel, blend);
}

/// The cascades alone (sun_shadow.rs): the first whose sphere holds the
/// point, else the last; its EVSM moments at the point. −1 outside its tile.
fn sun_shadow_map(world: vec3<f32>) -> f32 {
    let d0 = world - g.sun_sphere[0].xyz;
    let d1 = world - g.sun_sphere[1].xyz;
    let d2 = world - g.sun_sphere[2].xyz;
    var i = 3;
    if (dot(d0, d0) < g.sun_sphere[0].w) {
        i = 0;
    } else if (dot(d1, d1) < g.sun_sphere[1].w) {
        i = 1;
    } else if (dot(d2, d2) < g.sun_sphere[2].w) {
        i = 2;
    }
    let p = g.sun_casc[i] * vec4<f32>(world, 1.0);
    if (any(p.xy <= vec2<f32>(0.0)) || any(p.xy >= vec2<f32>(1.0))) {
        return -1.0;
    }
    let r = g.sun_rect[i];
    let m = textureSampleLevel(sun_evsm_tex, lshadow_sampler, r.xy + p.xy * r.zw, 0.0);
    return evsm_visibility(m, 2.0 * p.z - 1.0);
}

/// Studio's EVSM test (the sun's cascades and the local lights' cube faces
/// alike): Chebyshev on the positive and the negative warp of depth `z`
/// (−1..1) with the bias as minimum variance, light-bleed cut
/// (p − 0.2) × 1.25, the lesser of the two.
fn evsm_visibility(m: vec4<f32>, z: f32) -> f32 {
    let ep = exp(EVSM_POS_EXP * z);
    let en = -1.0 / ep;
    let mv = vec2<f32>(EVSM_POS_EXP, EVSM_NEG_EXP) * EVSM_SHADOW_BIAS * vec2<f32>(ep, en);
    let mv2 = mv * mv;
    let vp = max(m.y - m.x * m.x, mv2.x);
    let dp = ep - m.x;
    let vn = max(m.w - m.z * m.z, mv2.y);
    let dn = en - m.z;
    let pp = select(clamp((vp / (vp + dp * dp) - EVSM_BLEED_CUT) / (1.0 - EVSM_BLEED_CUT), 0.0, 1.0), 1.0, ep <= m.x);
    let pn = select(clamp((vn / (vn + dn * dn) - EVSM_BLEED_CUT) / (1.0 - EVSM_BLEED_CUT), 0.0, 1.0), 1.0, en <= m.z);
    return min(pp, pn);
}

/// Studio's light grid skylight (lightgrid.rs; Studio measurements "Light grid
/// (skylight)"): LightGridSkylight .x, read trilinearly at the point moved
/// LIGHTGRID_NORMAL_OFFSET studs out along `n` (DefaultUnified*VS,
/// SmoothClusterVS: pos + normal × 6). As Studio's FS, open sky (1) beyond
/// LIGHTGRID_BORDER of the grid's size from its centre on any axis (CB0
/// LightConfig2 / 3). Open air inside the grid reads 252 / 255. The texture
/// is (X, Z, Y).
fn light_grid(world: vec3<f32>, n: vec3<f32>) -> f32 {
    if (g.lightgrid.w <= 0.0) {
        return 1.0;
    }
    let p = (world + n * g.lightgrid.w) * 0.25 - g.lightgrid.xyz;
    let t = vec3<f32>(p.x, p.z, p.y) / vec3<f32>(textureDimensions(lightgrid_tex));
    if (any(abs(t - vec3<f32>(0.5)) >= vec3<f32>(LIGHTGRID_BORDER))) {
        return 1.0;
    }
    return textureSampleLevel(lightgrid_tex, sky_sampler, t, 0.0).r;
}

// Automatic's lower shading tiers read sky ambient and coarse sun
// visibility together from the voxel field.
fn light_grid_channels(world: vec3<f32>, n: vec3<f32>) -> vec2<f32> {
    if (g.lightgrid.w <= 0.0) { return vec2<f32>(1.0); }
    let p = (world + n * g.lightgrid.w) * 0.25 - g.lightgrid.xyz;
    let t = p.xzy / vec3<f32>(textureDimensions(lightgrid_tex));
    if (any(abs(t - vec3<f32>(0.5)) >= vec3<f32>(LIGHTGRID_BORDER))) { return vec2<f32>(1.0); }
    return textureSampleLevel(lightgrid_tex, sky_sampler, t, 0.0).rg;
}

/// The light grid's sun channel (.y), read as the skylight; 1 outside it.
fn light_grid_sun(world: vec3<f32>, n: vec3<f32>) -> f32 {
    if (g.lightgrid.w <= 0.0) {
        return 1.0;
    }
    let p = (world + n * g.lightgrid.w) * 0.25 - g.lightgrid.xyz;
    let t = vec3<f32>(p.x, p.z, p.y) / vec3<f32>(textureDimensions(lightgrid_tex));
    if (any(abs(t - vec3<f32>(0.5)) >= vec3<f32>(LIGHTGRID_BORDER))) {
        return 1.0;
    }
    return textureSampleLevel(lightgrid_tex, sky_sampler, t, 0.0).g;
}

/// Environment diffuse light (EnvironmentDiffuseScale): Studio's two ambient
/// cubes, AmbientCube[0..5] (the sky's irradiance x the time-of-day sky
/// level) blended with AmbientCube[6..11] (the indoor environment) by the
/// skylight, each weighted by the normal's positive / negative parts squared
/// (DefaultUnified*FS HQ, Studio measurements "Environment light and AO").
fn env_cube(n: vec3<f32>, sky: f32) -> vec3<f32> {
    let w = n * n;
    let x = select(1, 0, n.x > 0.0);
    let y = select(3, 2, n.y > 0.0);
    let z = select(5, 4, n.z > 0.0);
    let outside = g.env[x].rgb * w.x + g.env[y].rgb * w.y + g.env[z].rgb * w.z;
    let inside = g.env_indoor[x].rgb * w.x + g.env_indoor[y].rgb * w.y + g.env_indoor[z].rgb * w.z;
    return mix(inside, outside, sky);
}

/// Studio's PrecomputedBRDFTexture (brdfLUT.dds) at (roughness, N·V): the
/// split-sum (A, B).
fn brdf_ab(rough: f32, nv: f32) -> vec2<f32> {
//#if FULL_BINDINGS
    return textureSampleLevel(brdf_lut, sky_sampler, vec2<f32>(rough, max(nv, 1e-4)), 0.0).rg;
//#else
    // Reduced bindings: Karis's analytic fit of the same split-sum table.
    let r = rough * vec4<f32>(-1.0, -0.0275, -0.572, 0.022) + vec4<f32>(1.0, 0.0425, 1.04, -0.04);
    let a004 = min(r.x * r.x, exp2(-9.28 * max(nv, 1e-4))) * r.x + r.y;
    return vec2<f32>(-1.04, 1.04) * a004 + r.zw;
//#endif
}

/// The prefiltered environment a part reflects along `r` at roughness
/// `rough` (mip roughness x 5 of Studio's cube; rustudio's cubes have more
/// mips, so their top levels are skipped): indoors the indoor cube, outdoors
/// the sky tinted by SkyGradientBottom..Top by the ray's height, blended by
/// the skylight (HQ part FS).
fn env_reflect(r: vec3<f32>, rough: f32, sky: f32, sharp: bool) -> vec3<f32> {
    let m = select(rough * ENV_SPEC_MIP_PER_ROUGHNESS, 0.0, sharp);
    let top_i = g.fog_color.w;
    let lod_i = min(max(top_i - (ATMOS_ENV_CUBE_LEVELS - 1.0), 0.0) + m, top_i);
    let tint = mix(g.sky_grad[1].rgb, g.sky_grad[0].rgb, clamp(r.y * ENV_REFLECT_UP_GAIN, 0.0, 1.0));
    let outside = env_sky_lod(r, m) * tint;
    // Captured Future FS (Laser Tag door view, event 562): t14 at the
    // reflection's lod, mixed toward t2 by CB0[32].w when that's non-zero.
    var inside = textureSampleLevel(indoor_tex, sky_sampler, r, lod_i).rgb;
//#if FULL_BINDINGS
    if (g.env_spec.w != 0.0) {
        inside = mix(inside, textureSampleLevel(indoor_next, sky_sampler, r, lod_i).rgb, g.env_spec.w);
    }
//#endif
    return mix(inside, outside, sky);
}

// Studio's clustered light record (Laser Tag RenderDoc capture, door view,
// Future FS event 562 cb6): position m[0], face axes with half extents
// m[3] / m[4] (zero for point and spot lights). Surfaces are lit from the
// closest point of a SurfaceLight's rectangle, not its centre.
fn light_point(l: Light, world: vec3<f32>) -> vec3<f32> {
    var source = l.pos_range.xyz;
    if (l.color.w > 1.5) {
        let rel = world - source;
        source += l.surface_u.xyz * clamp(dot(rel, l.surface_u.xyz), -l.surface_u.w, l.surface_u.w)
            + l.surface_v.xyz * clamp(dot(rel, l.surface_v.xyz), -l.surface_v.w, l.surface_v.w);
    }
    return source;
}

fn local_light(l: Light, world: vec3<f32>, n: vec3<f32>) -> vec3<f32> {
    let range = l.pos_range.w;
    if (range <= 0.0) {
        return vec3<f32>(0.0);
    }
    let to = light_point(l, world) - world;
    let d2 = dot(to, to);
    if (d2 >= range * range) {
        return vec3<f32>(0.0);
    }
    let d = sqrt(d2);
    let dir = to / max(d, 1e-4);
    var k = light_falloff(d, range);
    let kind = l.color.w;
    var ndl = max(dot(n, dir), 0.0);
    if (kind > 0.5) {
        // Spot / surface: inside the cone (Angle is the full cone), fading
        // as the square of the way from its edge to its axis.
        let c = dot(-dir, l.dir.xyz);
        let cone = clamp((c - l.dir.w) / max(1.0 - l.dir.w, 1e-3), 0.0, 1.0);
        k *= cone * cone;
        if (kind > 1.5) {
            // Surface lights shine from the whole face: wrapped by its size.
            k *= step(0.0, c);
            ndl = clamp(dot(n, dir) + sqrt(l.extra.x * l.extra.y) / max(d, 1e-3), 0.0, 1.0);
        }
    }
    return l.color.rgb * k * ndl;
}

/// How much of its voxel in the parts' grid (lightocc.rs) is filled; 0
/// outside it. Nearest, not trilinear: a blurred wall would also block the
/// way along it.
fn occ_at(p: vec3<f32>) -> f32 {
    let v = vec3<i32>(floor(p / g.lightocc.w - g.lightocc.xyz));
    if (any(v < vec3<i32>(0)) || any(v >= vec3<i32>(textureDimensions(lightocc_tex)))) {
        return 0.0;
    }
    return textureLoad(lightocc_tex, v, 0).r;
}

/// The share of light let through on the way from a to b: one sample per
/// voxel (at most LIGHTOCC_MAX_STEPS), exp(-density × studs of solid).
fn occ_transmit(a: vec3<f32>, b: vec3<f32>) -> f32 {
    let d = b - a;
    let len = length(d);
    if (len < 1e-3) {
        return 1.0;
    }
    let steps = clamp(ceil(len / g.lightocc.w), 1.0, LIGHTOCC_MAX_STEPS);
    let step_k = (len / steps) * LIGHTOCC_DENSITY;
    var tau = 0.0;
    for (var i = 0.0; i < steps; i += 1.0) {
        tau += occ_at(a + d * ((i + 0.5) / steps));
        if (tau * step_k > 5.0) {
            return 0.0;
        }
    }
    return exp(-tau * step_k);
}

/// A shadowed local light (Shadows on) blocked by the parts between it and
/// a surface (round 26, docs/MECHANICS.md): marched from a voxel out along the
/// normal (past the surface's own part) to half a voxel short of the light.
fn light_occlusion(world: vec3<f32>, n: vec3<f32>, lpos: vec3<f32>) -> f32 {
    let v = g.lightocc.w;
    if (v <= 0.0) {
        return 1.0;
    }
    let start = world + n * (v * LIGHTOCC_START_VOXELS);
    let to = lpos - start;
    let d = length(to);
    let skip = v * LIGHTOCC_LIGHT_SKIP_VOXELS;
    if (d <= skip) {
        return 1.0;
    }
    return occ_transmit(start, lpos - to / d * skip);
}

// Baked local lights reduce both light and shadow evaluation to one grid
// lookup, as in the Studio shader pack's non-HQ variants.
fn local_grid_light(world: vec3<f32>, n: vec3<f32>) -> vec3<f32> {
    if (g.lightgrid.w <= 0.0) { return vec3<f32>(0.0); }
    let p = (world + n * 6.0) * 0.25 - g.lightgrid.xyz;
    let t = p.xzy / vec3<f32>(textureDimensions(localgrid_tex));
    if (any(abs(t - vec3<f32>(0.5)) >= vec3<f32>(LIGHTGRID_BORDER))) { return vec3<f32>(0.0); }
    let v = textureSampleLevel(localgrid_tex, sky_sampler, t, 0.0);
    return v.rgb * (v.a * 120.0);
}

/// Light from the local lights on a surface, the shadowed ones blocked by parts.
fn local_lights(world: vec3<f32>, n: vec3<f32>) -> vec3<f32> {
    if (g.sun_color.w > 0.5) {
        return local_grid_light(world, n);
    }
    var sum = vec3<f32>(0.0);
    let count = u32(g.params.x);
    for (var i = 0u; i < count; i++) {
        let l = lights[i];
        var c = local_light(l, world, n);
        if (!any(c > vec3<f32>(0.0))) {
            continue;
        }
        if (l.extra.w >= 0.0) {
            // Realistic: the light's own cube shadow map.
            c *= light_shadow(i32(l.extra.w), world);
        } else if (l.extra.z > 0.5) {
            c *= light_occlusion(world, n, light_point(l, world));
        }
        sum += c;
    }
    return sum;
}

// DefaultUnifiedTiledFS.8 clustered local-light BRDF: each light has the
// same GGX and Schlick terms as Lamp0, and removes reflected diffuse energy.
struct LocalPbr { diffuse: vec3<f32>, specular: vec3<f32> };
// SPEC_GLOBALS: the frame-wide conditions part_shade branches on, fixed
// per pipeline (render.rs spec_mask): bit 1 perf.x < 0.5 (low tier), 2
// perf.x < 1.5, 4 perf.w > 0.5 (Automatic), 8 lamp1.w > 1.5 (flat), 16
// sun_color.w > 0.5 (voxel sun), 32 env_spec.z > 0.5. A pipeline is only
// used in frames whose globals give the same mask, so each test answers as
// the uniform would.
const SPEC_GLOBALS: bool = false;
const SPEC_MASK: u32 = 0u;
fn spec_pred(bit: u32, dynamic: bool) -> bool {
    return select(dynamic, (SPEC_MASK & bit) != 0u, SPEC_GLOBALS);
}

fn local_pbr(world: vec3<f32>, n: vec3<f32>, v: vec3<f32>, rough: f32,
             f0: vec3<f32>, kd: f32, ss: f32) -> LocalPbr {
    var result: LocalPbr;
    result.diffuse = vec3<f32>(0.0);
    result.specular = vec3<f32>(0.0);
    if (spec_pred(16u, g.sun_color.w > 0.5) || !spec_pred(32u, g.env_spec.z > 0.5)) {
        result.diffuse = local_lights(world, n);
        return result;
    }
    for (var i = 0u; i < u32(g.params.x); i++) {
        let light = lights[i];
        let range = light.pos_range.w;
        if (range <= 0.0) { continue; }
        let lpos = light_point(light, world);
        let to = lpos - world;
        if (dot(to, to) >= range * range) { continue; }
        var radiance = local_light(light, world, n);
        if (!any(radiance > vec3<f32>(0.0))) { continue; }
        if (light.extra.w >= 0.0) { radiance *= light_shadow(i32(light.extra.w), world); }
        else if (light.extra.z > 0.5) { radiance *= light_occlusion(world, n, lpos); }
        let direction = normalize(to);
        let vh = v + direction;
        let h = vh * inverseSqrt(max(dot(vh, vh), 0.0001));
        let nh = max(dot(n, h), 0.001);
        let lh = dot(direction, h);
        let _et = clamp(1.0 - lh, 0.0, 1.0);
        let _et2 = _et * _et;
        let edge = _et2 * _et2 * _et;
        let fresnel = vec3<f32>(edge) + f0 * (1.0 - edge);
        let _r2 = rough * rough;
        let a = _r2 * _r2;
        let denominator = (nh * a - nh) * nh + 1.0;
        let distribution = (a + a*a) / (denominator*denominator * (lh*3.0+0.5) * (nh*0.75+0.25));
        result.diffuse += (vec3<f32>(kd) - fresnel * ss * kd) * radiance;
        result.specular += fresnel * distribution * radiance;
    }
    return result;
}

/// Studio samples EVSM moments from the projected SurfaceLight shadow or
/// the cube face along the light-to-point direction's largest axis.
fn light_shadow(slot: i32, world: vec3<f32>) -> f32 {
//#if FULL_BINDINGS
    let s = lshadow_slots[slot];
    let v = world - s.pos.xyz;
    let a = abs(v);
    var f = 0u;
    // A negative inverse far distance selects the single projected face.
    if (s.pos.w > 0.0) {
        if (a.x >= a.y && a.x >= a.z) {
            f = select(1u, 0u, v.x > 0.0);
        } else if (a.y >= a.z) {
            f = select(3u, 2u, v.y > 0.0);
        } else {
            f = select(5u, 4u, v.z > 0.0);
        }
    }
    let clip = s.vp[f] * vec4<f32>(world, 1.0);
    let w = max(clip.w, 1e-4);
    let ndc = clamp(clip.xy / w, vec2<f32>(-1.0), vec2<f32>(1.0));
    let k = u32(slot) * 6u + f;
    let cell = vec2<f32>(f32(k % LSHADOW_COLS), f32(k / LSHADOW_COLS));
    let uv = (cell + ndc * vec2<f32>(0.5, -0.5) + vec2<f32>(0.5)) * LSHADOW_CELL;
    let m = textureSampleLevel(lshadow_tex, lshadow_sampler, uv, 0.0);
    return evsm_visibility(m, 2.0 * (w * abs(s.pos.w)) - 1.0);
//#else
    // Reduced bindings: no light shadow atlas (render.rs skips its pass).
    return 1.0;
//#endif
}

// The light shadow pass: one cube face at a time (render.rs), writing EVSM
// moments of the depth along the face axis ÷ Range, warped to [−1, 1].
struct LFace {
    vp: mat4x4<f32>,
    pos: vec4<f32>,  // light position, w 1 / Range
    axis: vec4<f32>, // the face's direction
};
@group(1) @binding(0) var<uniform> lface: LFace;
struct LShadowOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) lin: f32,
};

@group(2) @binding(0) var shadow_tex: texture_2d<f32>;
@group(2) @binding(1) var shadow_tex_sampler: sampler;

struct LShadowCutoutOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) lin: f32,
    @location(1) uv: vec2<f32>,
    @location(2) alpha: f32,
};

@vertex
fn vs_light_shadow(v: PartIn) -> LShadowOut {
    var o: LShadowOut;
    let world = part_world(v);
    o.clip = lface.vp * vec4<f32>(world, 1.0);
    o.lin = dot(world - lface.pos.xyz, lface.axis.xyz) * lface.pos.w;
    if (((u32(v.extra.y + 0.5) >> 19u) & 1u) == 1u) {
        o.clip = vec4<f32>(2.0, 2.0, 2.0, 1.0);
    }
    return o;
}

@vertex
fn vs_light_shadow_cutout(v: PartIn) -> LShadowCutoutOut {
    var o: LShadowCutoutOut;
    let world = part_world(v);
    o.clip = lface.vp * vec4<f32>(world, 1.0);
    o.lin = dot(world - lface.pos.xyz, lface.axis.xyz) * lface.pos.w;
    o.uv = v.uv * v.uvt.xy + select(v.uvt.zw, vec2<f32>(0.0), v.uvt.w < 0.0);
    o.alpha = select(1.0, -v.vcol.a - 1.0, v.vcol.a < -0.5);
    if (((u32(v.extra.y + 0.5) >> 19u) & 1u) == 1u) {
        o.clip = vec4<f32>(2.0, 2.0, 2.0, 1.0);
    }
    return o;
}

@fragment
fn fs_light_shadow(i: LShadowOut) -> @location(0) vec4<f32> {
    let z = 2.0 * clamp(i.lin, 0.0, 1.0) - 1.0;
    let ep = exp(EVSM_POS_EXP * z);
    let en = -1.0 / ep;
    return vec4<f32>(ep, ep * ep, en, en * en);
}

@fragment
fn fs_light_shadow_cutout(i: LShadowCutoutOut) -> @location(0) vec4<f32> {
    if (textureSample(shadow_tex, shadow_tex_sampler, i.uv).a * i.alpha < 0.5) {
        discard;
    }
    let z = 2.0 * clamp(i.lin, 0.0, 1.0) - 1.0;
    let ep = exp(EVSM_POS_EXP * z);
    let en = -1.0 / ep;
    return vec4<f32>(ep, ep * ep, en, en * en);
}

/// Legacy surfaces (Studs, Weld / Glue, Inlet, Universal) from Studio's
/// studs.dds: four 512 px bands of a 128 px wide atlas, each 2 × 8 studs,
/// counted from the face's corner. Its grey 0.5 leaves the colour as it is;
/// lighter and darker texels (the studs' bevels) scale it, squared as Studio
/// squares its inputs. `packed`: 3 bits per face, Enum.NormalId order.
fn surface_shade(packed: u32, objn: vec3<f32>, local: vec3<f32>, half: vec3<f32>, ddx: vec3<f32>, ddy: vec3<f32>) -> vec3<f32> {
    let a = abs(objn);
    var face = 0u;
    var uv = vec2<f32>(0.0);
    var gx = vec2<f32>(0.0);
    var gy = vec2<f32>(0.0);
    let c = local + half;
    if (a.x >= a.y && a.x >= a.z) {
        face = select(3u, 0u, objn.x > 0.0);
        uv = c.zy;
        gx = ddx.zy;
        gy = ddy.zy;
    } else if (a.y >= a.z) {
        face = select(4u, 1u, objn.y > 0.0);
        uv = c.xz;
        gx = ddx.xz;
        gy = ddy.xz;
    } else {
        face = select(5u, 2u, objn.z > 0.0);
        uv = c.xy;
        gx = ddx.xy;
        gy = ddy.xy;
    }
    let band = (packed >> (3u * face)) & 7u;
    if (band == 0u) {
        return vec3<f32>(1.0);
    }
    // Continuous coordinates for the gradients, the band picked by fract.
    let k = vec2<f32>(0.5, 1.0 / 32.0);
    let at = vec2<f32>(uv.x * 0.5, (f32(band - 1u) + fract(uv.y / 8.0)) * 0.25);
    // Studio's part shader: colour × StudsMapTexture.r × 2, then squared.
    let t = textureSampleGrad(studs_tex, studs_sampler, at, gx * k, gy * k).r;
    return sq(vec3<f32>(t * 2.0));
}

/// A box face's material coordinate in studs from the face's corner
/// (Studio's TEXCOORD0 × 8; v runs down the side faces so maps stand
/// upright), the same faces as `surface_shade`.
fn face_studs(objn: vec3<f32>, local: vec3<f32>, half: vec3<f32>, oblique: u32) -> vec2<f32> {
    let a = abs(objn);
    let c = local + half;
    // Oblique primitive faces need distance along the face, not an axis
    // projection. Transform the normal by inverse size before forming an
    // orthonormal basis in object stud space (rotation does not change it).
    if (oblique != 0u) {
        let n = normalize(objn / max(half, vec3<f32>(0.0001)));
        let u = normalize(cross(n, vec3<f32>(0.0, 1.0, 0.0)));
        let v = cross(u, n);
        return vec2<f32>(dot(c, u), dot(c, v));
    }
    if (a.x >= a.y && a.x >= a.z) {
        return vec2<f32>(c.z, 2.0 * half.y - c.y);
    } else if (a.y >= a.z) {
        return c.xz;
    }
    return vec2<f32>(c.x, 2.0 * half.y - c.y);
}

// Scene depth coverage for decals on any host (opaque texels), and for
// opaque parts with SurfaceAppearance AlphaMode=Transparency (Studio's
// DefaultSurfaceAppearanceDitheredDepthFS: writes depth for covered texels
// so coplanar cutout layers and overlapping foliage depth-sort properly while
// fractional edges blend in Studio's encoded see-through pass).
@fragment
fn fs_decal_depth(in: PartOut) -> @location(0) vec4<f32> {
    let mode = u32(in.extra.w + 0.5);
    let decal_clamp = mode == 2u && all(abs(in.mscale - vec4<f32>(1.0, 1.0, 0.0, 0.0)) < vec4<f32>(1e-4));
    let edge_px = 0.5 / vec2<f32>(textureDimensions(tex));
    let suv = select(in.uv, clamp(in.uv, edge_px, vec2<f32>(1.0) - edge_px), decal_clamp);
    let ta = textureSample(tex, tex_sampler, suv).a;
    if (mode == 2u) {
        if (ta * in.color.a < 1.0) { discard; }
    } else if (mode == 4u && in.color.a >= 0.999) {
        if (ta * in.vtint.a < 0.5) { discard; }
    } else {
        discard;
    }
    return vec4<f32>(0.0);
}

// See-through surfaces blend as Studio's do: in its scene buffer, which
// holds e = sqrt(clamp(L x 0.25 x exposure)) (R10G10B10A2; the composite
// decodes 4 e^2 / exposure: neon_over_scene), so a layer mixes into what's behind it by its
// alpha in that encoding, not in linear light (white at Transparency 0.5
// over black shows as 135, not 182; checks/alpha-hosts). Decals and
// see-through parts are drawn into a copy of the scene in that encoding
// (fs_see_encode, then fs_part_enc, then fs_see_decode: render.rs).
var<private> ENC_OUT: bool = false;
// 0 = ordinary premultiplied/encoded output, 1 = alpha-to-coverage opaque cutout
// (MSAA: un-premultiplied RGB + raw alpha), 2 = hard alpha-test (1x MSAA / probe).
var<private> CUTOUT_OUT: u32 = 0u;
// The encoding's exponent on rustudio's linear light: Studio's own is a
// square root, but 0.525 fits its pixels (131 probe cells within 4 levels
// but the alpha-to-coverage ones; 0.5 left them 3 levels dark on average,
// up to 9), i.e. Studio's linear light grows a little faster than colour².
const SEE_Q: f32 = 0.525;

fn see_k() -> f32 {
    return 0.25 * max(g.params.y, 1e-4);
}

/// Linear light -> Studio's scene encoding.
fn see_enc(c: vec3<f32>) -> vec3<f32> {
    return pow(clamp(c * see_k(), vec3<f32>(0.0), vec3<f32>(1.0)), vec3<f32>(SEE_Q));
}

/// Studio's encoded scene -> linear light.
fn see_dec(e: vec3<f32>) -> vec3<f32> {
    return pow(clamp(e, vec3<f32>(0.0), vec3<f32>(1.0)), vec3<f32>(1.0 / SEE_Q)) / see_k();
}

/// A see-through fragment: colour c (linear, not premultiplied) weighted by
/// w, alpha a; premultiplied, linear or (fs_part_enc) encoded. The encoded
/// alpha marks the pixel covered (fs_see_decode), so never quite 0.
fn see_out(c: vec3<f32>, w: f32, a: f32) -> vec4<f32> {
    if (SPEC_CUTOUT && CUTOUT_OUT == 1u) {
        if (a <= 0.004) {
            discard;
        }
        return vec4<f32>(c, a);
    }
    if (SPEC_CUTOUT && CUTOUT_OUT == 2u) {
        if (a < 0.5) {
            discard;
        }
        return vec4<f32>(c, 1.0);
    }
    if (ENC_OUT) {
        return vec4<f32>(see_enc(c) * w, max(a, 1.0 / 1024.0));
    }
    return vec4<f32>(c * w, a);
}

@fragment
fn fs_part(in: PartOut, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    return part_shade(in, front);
}

@fragment
fn fs_part_enc(in: PartOut, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    ENC_OUT = true;
    return part_shade(in, front);
}

@fragment
fn fs_part_cutout(in: PartOut, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    CUTOUT_OUT = 1u;
    return part_shade(in, front);
}

@fragment
fn fs_part_cutout_test(in: PartOut, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    CUTOUT_OUT = 2u;
    return part_shade(in, front);
}

@group(1) @binding(0) var see_scene: texture_multisampled_2d<f32>;

/// The scene (per sample) into the see-through encoding; alpha 0 = no
/// see-through layer over it yet.
@fragment
fn fs_see_encode(@builtin(position) p: vec4<f32>, @builtin(sample_index) s: u32) -> @location(0) vec4<f32> {
    let l = textureLoad(see_scene, vec2<i32>(p.xy), i32(s)).rgb;
    return vec4<f32>(see_enc(max(l, vec3<f32>(0.0))), 0.0);
}

/// Back to linear light where a see-through layer drew; elsewhere the scene
/// keeps its own value (also above the encoding's ceiling).
@fragment
fn fs_see_decode(@builtin(position) p: vec4<f32>, @builtin(sample_index) s: u32) -> @location(0) vec4<f32> {
    let e = textureLoad(see_scene, vec2<i32>(p.xy), i32(s));
    if (e.a <= 0.0) {
        discard;
    }
    return vec4<f32>(see_dec(e.rgb), 1.0);
}

/// Performance > Shading detail "Low": the sun (one shadow-map tap), its
/// ambient and the fog. No material maps, sky reflection, light grid, local
/// lights or specular. Called from part_shade after the box faces' surfaces.
fn part_shade_low(in: PartOut, base: vec3<f32>, alpha: f32, kind: f32) -> vec4<f32> {
    var c: vec3<f32>;
    if (kind > 0.5 && kind < 1.5) {
        // Neon: its own colour, unlit (cheap and the same as the full path).
        c = base * base * NEON_GLOW;
    } else {
        let n = normalize(in.normal);
        let l = normalize(g.sun_dir.xyz);
        let ndl = max(dot(n, l), 0.0);
        var light = g.ambient.rgb + g.outdoor.rgb * sky_gain();
        var coarse_shadow = 1.0;
        if (g.perf.w > 0.5) {
            let grid = light_grid_channels(in.world, n);
            light = g.ambient.rgb + g.outdoor.rgb * grid.x * sky_gain() + local_grid_light(in.world, n);
            coarse_shadow = grid.y;
        }
        if (ndl > 0.0) {
            var shadow = coarse_shadow;
            if (g.bloom.z > 0.5) {
                let m = sun_shadow_map(in.world);
                if (m >= 0.0) { shadow = m; }
            }
            light += g.sun_color.rgb * g.sun_dir.w * ndl * shadow * sun_cover();
        }
        c = base * light;
    }
    c = c + vec3<f32>(0.004, 0.008, 0.014) * step(1.5, in.extra.z);
    let see_through_neon = kind > 0.5 && kind < 1.5 && alpha < 0.999;
    var visibility = 1.0;
    if (g.fog.z > 0.5) {
        let f = fog_amount(length(in.world - g.cam_pos.xyz));
        visibility = 1.0 - f;
        c = mix(c, fog_rgb_at(in.world), f);
    }
    if (see_through_neon) {
        // DefaultUnifiedNeonFS transparent variant (#460): _1033 = vis * alpha.
        let a = visibility * alpha;
        if (ENC_OUT) { return see_out(c, a, a); }
        return neon_over_scene(c, a, in.clip.xy);
    }
    return see_out(c, alpha, alpha);
}

// The low Studio material programs compute their coordinates and lamp
// terms per vertex. Store the projected UV and lamp cosine in the
// varying that the full fragment program uses for emissive properties.
@vertex
fn vs_part_opaque_low(v: PartIn) -> PartOut {
    var o = part_out(v);
    let projected = face_studs(o.objn, o.local, o.half, o.oblique) * o.mscale.xy + o.mscale.zw;
    let mapped = (u32(o.extra.x + 0.5) & 8u) != 0u;
    let nl = dot(o.normal, g.sun_dir.xyz);
    o.emissive = vec3<f32>(select(projected, o.uv, mapped), nl);
    // Studio's low material VS puts a Blinn lobe in VARYING5.w.
    // The flat-material gloss is computed once with the ambient constants.
    let gloss = g.low_ambient.w;
    let h = normalize(g.sun_dir.xyz + normalize(g.cam_pos.xyz - o.world));
    o.mscale.w = max(nl, 0.0) * (gloss * 0.055556) * exp2(gloss * 0.50359976 * (dot(o.normal, h) - 1.0));
    return o;
}

// The lowest solid-part pipeline has no transparent branches, normal maps
// or per-pixel light lists. Opaque fragments can keep early depth testing.
fn shade_opaque_low(in: PartOut, use_shadow_map: bool) -> vec4<f32> {
    if (g.perf.y > 0.5) { return vec4<f32>(0.02, 0.03, 0.02, 1.0); }
    let code = u32(in.extra.x + 0.5);
    let kind = f32(code & 7u);
    let layer = i32(code >> 4u) - 1;
    let mode = u32(in.extra.w + 0.5);
    let uv_dx = dpdx(in.uv);
    let uv_dy = dpdy(in.uv);
    let mat_dx = dpdx(in.emissive.xy);
    let mat_dy = dpdy(in.emissive.xy);
    let local_dx = dpdx(in.local);
    let local_dy = dpdy(in.local);
    let vertex_tint = sq(in.vtint.rgb);
    var base = in.color.rgb * vertex_tint;
    if (mode != 0u) {
        let sample = textureSampleGrad(tex, tex_sampler, in.uv, uv_dx, uv_dy);
        let raw = sample.rgb;
        let squared = raw * raw;
        if (mode == 1u && in.tint.w > 0.5) {
            let under = sqrt(max(in.color.rgb, vec3<f32>(0.0))) * in.vtint.rgb;
            base = sq(mix(under, raw * in.tint.rgb * sqrt(max(in.emissive_albedo, 0.0)), sample.a));
        } else if (mode == 1u) {
            base = mix(base, squared * in.emissive_albedo * vertex_tint, sample.a);
        } else if (mode == 5u) {
            base *= squared;
        } else if (mode == 6u) {
            base = sq(raw * mix(vec3<f32>(1.0), in.tint.rgb, sample.a)) * max(in.emissive_albedo, 0.0);
        } else {
            base = squared * in.emissive_albedo * vertex_tint;
        }
    } else if (layer >= 0 && u32(layer) < MAT_PARAM_LAYERS) {
        let kind_params = mat_params[5u * u32(layer) + 1u];
        let tiling = mat_params[5u * u32(layer)].w;
        let a = textureSampleGrad(mat_albedo, low_material_sampler,
            in.emissive.xy * tiling, layer, mat_dx * tiling, mat_dy * tiling);
        let shader_type = u32(kind_params.z + 0.5);
        let tint = select(1.0, a.a, kind_params.w > 0.5 && shader_type != 10u && shader_type != 11u);
        base = sq(mix(vec3<f32>(1.0), sqrt(max(base, vec3<f32>(0.0))), vec3<f32>(tint)) * a.rgb);
    }
    let packed = u32(in.extra.y + 0.5);
    let faces = (packed >> 1u) & 0x3FFFFu;
    if (faces != 0u) {
        base *= surface_shade(faces, in.objn, in.local, in.half, local_dx, local_dy);
    }
    if ((packed & 1u) != 0u) {
        let k = fract((in.world.x + in.world.y + in.world.z) * 0.25);
        base = mix(base, base * 0.6 + vec3<f32>(0.18, 0.12, 0.3), step(0.5, k) * 0.6);
    }
    let n = normalize(in.normal);
    let grid = light_grid_channels(in.world, n);
    let ndl = max(in.emissive.z, 0.0);
    let back_light = max(-in.emissive.z, 0.0);
    var shadow = grid.y;
    if (use_shadow_map && (ndl > 0.0 || back_light > 0.0) && g.bloom.z > 0.5) {
        let mapped = sun_shadow_map(in.world);
        shadow = select(shadow, mapped, mapped >= 0.0);
    }
    let lamp = g.sun_color.rgb * g.sun_dir.w;
    let direct = lamp * ndl + g.lamp1.rgb * back_light;
    let light = g.low_ambient.rgb + g.low_outdoor.rgb * grid.x * sky_gain()
        + local_grid_light(in.world, n) + direct * shadow * sun_cover();
    let highlight = lamp * (0.1 * in.mscale.w * shadow * sun_cover());
    var color = select(base * light + highlight, base * base * NEON_GLOW, kind > 0.5 && kind < 1.5);
    if (g.fog.z > 0.5) {
        color = mix(color, fog_rgb_at(in.world), fog_amount(length(in.world - g.cam_pos.xyz)));
    }
    return vec4<f32>(color, 1.0);
}

@fragment
fn fs_part_opaque_low(in: PartOut) -> @location(0) vec4<f32> {
    return shade_opaque_low(in, false);
}

@fragment
fn fs_part_opaque_shadowed(in: PartOut) -> @location(0) vec4<f32> {
    return shade_opaque_low(in, true);
}

// Fast low-detail decal / texture / translucent path matching shade_opaque_low
// (Levels 1-14): avoids running the full PBR/IBL/normal-map uber-shader on
// full-screen surface textures (such as the Baseplate grid) and decals.
fn shade_transparent_low(in: PartOut, use_shadow_map: bool) -> vec4<f32> {
    if (g.perf.y > 0.5) { return vec4<f32>(0.02, 0.03, 0.02, 1.0); }
    let code = u32(in.extra.x + 0.5);
    let kind = f32(code & 7u);
    let layer = i32(code >> 4u) - 1;
    let mode = u32(in.extra.w + 0.5);
    let uv_dx = dpdx(in.uv);
    let uv_dy = dpdy(in.uv);
    let mat_dx = dpdx(in.emissive.xy);
    let mat_dy = dpdy(in.emissive.xy);
    let local_dx = dpdx(in.local);
    let local_dy = dpdy(in.local);
    let vertex_tint = sq(in.vtint.rgb);
    var base = in.color.rgb * vertex_tint;
    var alpha = in.color.a;
    let translucent = alpha < 0.999;
    if (translucent) {
        alpha = alpha * in.vtint.a;
    }
    let decal_clamp = mode == 2u && all(abs(in.mscale - vec4<f32>(1.0, 1.0, 0.0, 0.0)) < vec4<f32>(1e-4));
    let edge_px = 0.5 / vec2<f32>(textureDimensions(tex));
    let suv = select(in.uv, clamp(in.uv, edge_px, vec2<f32>(1.0) - edge_px), decal_clamp);
    if (kind == 6.0) {
        var n_ff = normalize(in.normal);
        if (dot(n_ff, g.cam_pos.xyz - in.world) < 0.0) { n_ff = -n_ff; }
        let view = normalize(g.cam_pos.xyz - in.world);
        let rim = 1.0 - clamp(2.0 * abs(dot(n_ff, view)), 0.0, 1.0);
        let phase = abs(cos(0.3 * g.cam_pos.w) * cos(g.cam_pos.w));
        var pulse = 0.0;
        if (mode != 0u) {
            let sample = textureSampleGrad(tex, tex_sampler, suv, uv_dx, uv_dy);
            let red = sample.r;
            pulse = select(0.0, (1.0 - clamp(13.0 * abs(red - phase), 0.0, 1.0)) * sample.a, red > 0.0);
        }
        let edge = max(rim, pulse);
        let cover = alpha * max(mix(pulse, 1.0, edge) * edge, 0.05);
        let fog = fog_amount(length(in.world - g.cam_pos.xyz));
        let fc = mix(base, fog_rgb_at(in.world), fog);
        return vec4<f32>(fc * cover, cover * (1.0 - fog));
    }
    if (mode != 0u) {
        let sample = textureSampleGrad(tex, tex_sampler, suv, uv_dx, uv_dy);
        let raw = sample.rgb;
        let squared = raw * raw;
        let surface = in.tint.w > 0.5;
        let sa_raw = raw * in.tint.rgb * sqrt(max(in.emissive_albedo, 0.0));
        if (mode == 1u && surface) {
            let under = sqrt(max(in.color.rgb, vec3<f32>(0.0))) * in.vtint.rgb;
            let mixed = mix(under, sa_raw, sample.a);
            base = mixed * mixed;
        } else if (mode == 1u) {
            base = mix(base, squared * in.emissive_albedo * vertex_tint, sample.a);
        } else if (mode == 2u) {
            alpha *= sample.a;
            base = squared * base;
        } else if (mode == 3u) {
            if (translucent) { alpha *= sample.a; }
            base = squared * in.emissive_albedo * vertex_tint;
        } else if (mode == 4u) {
            base = select(squared * in.emissive_albedo * vertex_tint, sa_raw * sa_raw, surface);
            alpha = in.color.a * in.vtint.a * sample.a;
        } else if (mode == 5u) {
            if (translucent) { alpha *= sample.a; }
            base *= squared;
        } else if (mode == 6u) {
            let mixed = raw * mix(vec3<f32>(1.0), in.tint.rgb, sample.a) * sqrt(max(in.emissive_albedo, 0.0));
            base = mixed * mixed;
        } else {
            alpha *= sample.a;
            base = squared * in.emissive_albedo * vertex_tint;
        }
    } else if (layer >= 0 && u32(layer) < MAT_PARAM_LAYERS) {
        let kind_params = mat_params[5u * u32(layer) + 1u];
        let tiling = mat_params[5u * u32(layer)].w;
        let a = textureSampleGrad(mat_albedo, low_material_sampler,
            in.emissive.xy * tiling, layer, mat_dx * tiling, mat_dy * tiling);
        let shader_type = u32(kind_params.z + 0.5);
        let tint = select(1.0, a.a, kind_params.w > 0.5 && shader_type != 10u && shader_type != 11u);
        base = sq(mix(vec3<f32>(1.0), sqrt(max(base, vec3<f32>(0.0))), vec3<f32>(tint)) * a.rgb);
    }
    if (alpha < 0.004) { discard; }
    let packed = u32(in.extra.y + 0.5);
    let faces = (packed >> 1u) & 0x3FFFFu;
    if (faces != 0u) {
        base *= surface_shade(faces, in.objn, in.local, in.half, local_dx, local_dy);
    }
    let n = normalize(in.normal);
    let grid = light_grid_channels(in.world, n);
    let ndl = max(in.emissive.z, 0.0);
    let back_light = max(-in.emissive.z, 0.0);
    var shadow = grid.y;
    if (use_shadow_map && (ndl > 0.0 || back_light > 0.0) && g.bloom.z > 0.5) {
        let mapped = sun_shadow_map(in.world);
        shadow = select(shadow, mapped, mapped >= 0.0);
    }
    let lamp = g.sun_color.rgb * g.sun_dir.w;
    let direct = lamp * ndl + g.lamp1.rgb * back_light;
    let light = g.low_ambient.rgb + g.low_outdoor.rgb * grid.x * sky_gain()
        + local_grid_light(in.world, n) + direct * shadow * sun_cover();
    let highlight = lamp * (0.1 * in.mscale.w * shadow * sun_cover());
    var color = select(base * light + highlight, base * base * NEON_GLOW, kind > 0.5 && kind < 1.5);
    if (g.fog.z > 0.5) {
        color = mix(color, fog_rgb_at(in.world), fog_amount(length(in.world - g.cam_pos.xyz)));
    }
    return vec4<f32>(color * alpha, alpha);
}

@fragment
fn fs_part_transparent_low(in: PartOut) -> @location(0) vec4<f32> {
    return shade_transparent_low(in, false);
}

@fragment
fn fs_part_transparent_shadowed(in: PartOut) -> @location(0) vec4<f32> {
    return shade_transparent_low(in, true);
}

// Specialisations of part_shade (render.rs spec_source substitutes these
// constants in a separate module; plain consts here, not overrides: a module
// with overrides is translated again for every pipeline made from it): each
// is true by default (the paths taken at run time, as always); a pipeline that
// sets one false is only used for draws the CPU has checked never take that
// path, so the paths left compile to the same maths with fewer registers.
// SPEC_TEXTURED false: every instance has texture mode 0 (extra.w).
const SPEC_TEXTURED: bool = true;
// SPEC_SPECIAL_KINDS false: no glass (3), water (5) or ForceField (6) kind.
const SPEC_SPECIAL_KINDS: bool = true;
// SPEC_DEBUG_VIEWS false: the frame has no debug view (sky_rot.z <= 0.5).
const SPEC_DEBUG_VIEWS: bool = true;
const SPEC_CUTOUT: bool = true;

fn part_shade(in: PartOut, front: bool) -> vec4<f32> {
    // RUSTUDIO_PROBE_FLAT: the raster alone (overdraw, depth, MSAA), with no
    // shading: a measurement switch, not a quality level.
    if (g.perf.y > 0.5) { return vec4<f32>(0.02, 0.03, 0.02, 1.0); }
    // extra.x: shading kind (0..7), + 8 mesh-UV mapping, + 16 × (layer + 1).
    let code = u32(in.extra.x + 0.5);
    let kind = f32(code & 7u);
    let layer = i32(code >> 4u) - 1;
    // Modern Realistic lighting uses the HQ material variant even when
    // an old Technology property is absent (env_spec.z is legacy state).
    let material_lq = layer >= 0 && !spec_pred(32u, g.env_spec.z > 0.5) && spec_pred(16u, g.sun_color.w > 0.5);
    // Material map coordinate and its screen gradients (taken here, in
    // uniform control flow): the mesh's UVs, or the box face in studs.
    var muv = face_studs(in.objn, in.local, in.half, in.oblique) * in.mscale.xy + in.mscale.zw;
    if ((code & 8u) != 0u) {
        muv = in.uv;
    }
    let mdx = dpdx(muv);
    let mdy = dpdy(muv);
    let wdx = dpdx(in.world);
    let wdy = dpdy(in.world);
    let geom_n_raw = normalize(in.normal);
    var n = geom_n_raw;
    // Two-sided meshes: light the side that faces the camera, whatever the
    // triangle winding (imported meshes wind either way).
    if (dot(n, g.cam_pos.xyz - in.world) < 0.0) { n = -n; }
    let vtint = sq(in.vtint.rgb);
    var base = in.color.rgb * vtint;
    var alpha = in.color.a;
    // Studio's opaque pass ignores VARYING2.w and texel alpha (MeshPart
    // TextureID, SpecialMesh TextureId: transparent texels draw their RGB);
    // once the part is translucent (Transparency > 0) both multiply alpha
    // (2026-11-13 Studio quads, docs/MECHANICS.md "Lighting model").
    let translucent = alpha < 0.999;
    if (translucent) {
        alpha = alpha * in.vtint.a;
    }
    // Textures: 1 = over the part colour (mesh textures, clothing), 2 =
    // decal (its own alpha, tinted by Color3). Studio squares the raw texel
    // (× Color3) like every colour (DefaultUnifiedFlatOpaqueFS,
    // SurfaceAppearanceFS: (texture × VARYING2)²); the texture is stored
    // sRGB here (shared with GUI pipelines), so the sample is re-encoded to
    // its byte value, then squared. The part colour is squared already.
    // An untiled Decal clamps at the image's edges (a skinned mesh's
    // projection reaches past them: skin.rs decal_base); tiled Textures repeat.
    let mode = select(0u, u32(in.extra.w + 0.5), SPEC_TEXTURED);
    var t_raw = vec3<f32>(0.0);
    var t = vec4<f32>(0.0, 0.0, 0.0, 1.0);
    var emask = 0.0;
    if (SPEC_TEXTURED) {
        let decal_clamp = mode == 2u && all(abs(in.mscale - vec4<f32>(1.0, 1.0, 0.0, 0.0)) < vec4<f32>(1e-4));
        let edge_px = 0.5 / vec2<f32>(textureDimensions(tex));
        let suv = select(in.uv, clamp(in.uv, edge_px, vec2<f32>(1.0) - edge_px), decal_clamp);
        let t_s = textureSample(tex, tex_sampler, suv);
        t_raw = t_s.rgb;
        t = vec4<f32>(t_raw * t_raw, t_s.a);
        emask = textureSample(emissive_tex, tex_sampler, in.uv).r;
    }
    if (SPEC_SPECIAL_KINDS && kind == 6.0) {
        // DefaultUnifiedForcefieldFS: the texture encodes pulse phase in
        // red (not albedo), with a minimum 5% rim coverage. No lighting.
        let view = normalize(g.cam_pos.xyz - in.world);
        let rim = 1.0 - clamp(2.0 * abs(dot(n, view)), 0.0, 1.0);
        let phase = abs(cos(0.3 * g.cam_pos.w) * cos(g.cam_pos.w));
        // Texture samplers decode sRGB; the pulse uses the original byte.
        let red = t_raw.r;
        let pulse = select(0.0, (1.0 - clamp(13.0 * abs(red - phase), 0.0, 1.0)) * t.a, mode != 0u && red > 0.0);
        let edge = max(rim, pulse);
        let cover = alpha * max(mix(pulse, 1.0, edge) * edge, 0.05);
        let fog = fog_amount(length(in.world - g.cam_pos.xyz));
        return see_out(mix(base, fog_rgb_at(in.world), fog), cover, cover * (1.0 - fog));
    }
    // A SurfaceAppearance (Studio's SurfaceAppearanceFS): its Color
    // multiplies the raw texel (VARYING7, a per-instance constant), the
    // vertex colour only the part colour (VARYING2); every AlphaMode mixes
    // before squaring. Overlay: mix(VARYING2, texel x Color, a); Transparency:
    // texel x Color, alpha x a; TintMask: mix(texel, texel x Color, a).
    if (SPEC_TEXTURED) {
        let surface = in.tint.w > 0.5;
        let sa_raw = t_raw * in.tint.rgb * sqrt(max(in.emissive_albedo, 0.0));
        if (mode == 1u && surface) {
            let under = sqrt(max(in.color.rgb, vec3<f32>(0.0))) * in.vtint.rgb;
            let raw = mix(under, sa_raw, t.a);
            base = raw * raw;
        } else if (mode == 1u) {
            base = mix(base, t.rgb * in.emissive_albedo * vtint, t.a);
        } else if (mode == 6u) {
            let raw = t_raw * mix(vec3<f32>(1.0), in.tint.rgb, t.a) * sqrt(max(in.emissive_albedo, 0.0));
            base = raw * raw;
        } else if (mode == 2u) {
            base = t.rgb * base;
            alpha = alpha * t.a;
        } else if (mode == 3u) {
            base = t.rgb * in.emissive_albedo * vtint;
            if (translucent) { alpha = alpha * t.a; }
        } else if (mode == 5u) {
            base = t.rgb * in.color.rgb * vtint;
            if (translucent) { alpha = alpha * t.a; }
        } else if (mode == 4u) {
            // SurfaceAppearance AlphaMode Transparency: texel x Color, blended
            // by VARYING2.w x texel alpha at any Transparency (render.rs pass_of).
            base = select(t.rgb * in.emissive_albedo * vtint, sa_raw * sa_raw, surface);
            alpha = in.color.a * in.vtint.a * t.a;
        }
    }
    // Performance > Shading detail: Low skips the material atlas below and
    // takes part_shade_low after the box faces' surfaces. Glass, water and
    // ViewportFrames keep their own paths.
    let low_part = spec_pred(1u, g.perf.x < 0.5) && kind < 2.5 && !spec_pred(8u, g.lamp1.w > 1.5);
    let cheap_material = low_part || (spec_pred(4u, g.perf.w > 0.5) && spec_pred(2u, g.perf.x < 1.5) && kind < 2.5 && !spec_pred(8u, g.lamp1.w > 1.5));
    // extra.y: placeholder (bit 0) and the six surfaces above it.
    // Material maps (Studio's part shader): colour × part colour, squared;
    // the normal map (OpenGL convention, X right, Y up the image) bends the
    // normal in the face's tangent frame.
    // The material's roughness / metalness (SpecularMap .y / .x in Studio's
    // Tiled FS); -1 = the flat parts' per-material value (env_spec.y).
    var mat_rough = -1.0;
    var mat_metal = 0.0;
    if (SPEC_TEXTURED) {
        let sa = textureSample(surface_tex, tex_sampler, in.uv);
        let udx = dpdx(in.uv);
        let udy = dpdy(in.uv);
        if (!(spec_pred(4u, g.perf.w > 0.5) && cheap_material) && (mode == 1u || mode >= 3u) && textureDimensions(surface_tex).x > 1u) {
            mat_rough = sa.b;
            mat_metal = sa.a;
            let det = udx.x * udy.y - udx.y * udy.x;
            if (abs(det) > 1e-10) {
                let tangent = (wdx * udy.y - wdy * udx.y) / det;
                let bitangent = (wdy * udx.x - wdx * udy.x) / det;
                // The HQ SurfaceAppearance pass fades the tangent-space normal
                // toward the geometric normal with the environment specular distance.
                let distance = length(g.cam_pos.xyz - in.world);
                let normal_weight = clamp(1.0 - distance * ENV_SPEC_FADE, 0.0, 1.0);
                let tn = mix(vec3<f32>(0.0, 0.0, 1.0), mat_normal(sa), normal_weight);
                let tt = normalize(tangent - n * dot(n, tangent));
                let bb = normalize(bitangent - n * dot(n, bitangent));
                n = normalize(tt * tn.x - bb * tn.y + n * tn.z);
            }
        }
    }
    var material_emission = vec3<f32>(0.0);
    var glass_alpha = alpha;
    var glass_scene_alpha = -1.0;
    if (mode == 0u && layer >= 0) {
        // Studio's part shaders (Studio measurements "Part materials").
        var mp0 = vec4<f32>(-1.0, 0.0, 0.0, 1.0);
        var mp1 = vec4<f32>(0.0);
        var mf = vec4<f32>(1.0, 1.0, 1.0, 0.0);
        var mc = vec4<f32>(0.0);
        var ms = vec4<f32>(1.0, 1.0, 1.0, 0.0);
        if (u32(layer) < MAT_PARAM_LAYERS) {
            mp0 = mat_params[5u * u32(layer)];
            mp1 = mat_params[5u * u32(layer) + 1u];
            mf = mat_params[5u * u32(layer) + 2u];
            mc = mat_params[5u * u32(layer) + 3u];
            ms = mat_params[5u * u32(layer) + 4u];
        }
        if (cheap_material) {
            // Cheaper material tiers read the colour map only (the pattern
            // that makes a wall read as brick or wood). No normal map, surface
            // map, emission or detail layer: those are the extra taps and the
            // tangent-frame maths the full path pays for.
            let a = textureSampleGrad(mat_albedo, studs_sampler, muv * mp0.w, layer, mdx, mdy);
            let st = u32(mp1.z + 0.5);
            let tint = select(1.0, a.a, mp1.w > 0.5 && st != 10u && st != 11u);
            base = sq(mix(vec3<f32>(1.0), sqrt(max(base, vec3<f32>(0.0))), vec3<f32>(tint)) * a.rgb);
        } else {
        let shader_type = u32(mp1.z + 0.5);
        let lq = material_lq;
        let depth = 1.0 / in.clip.w;
        let fades = clamp(vec2<f32>(1.0) - depth * vec2<f32>(1.0 / MATERIAL_DIFFUSE_FADE_DEPTH, ENV_SPEC_FADE), vec2<f32>(0.0), vec2<f32>(1.0));
        var a: vec4<f32>;
        var su: vec4<f32>;
        var nm: vec3<f32>;
        var duv = muv;
        var dk = 1.0;
        if (mp1.y > 0.5) {
            // DefaultUnifiedDetiledFS: two copies of the maps, moved by
            // sin((3, 7) × i) for the noise level i and i + 1, mixed by its
            // fraction (the uv's own gradients for both). On mobile GPUs at low
            // quality or beyond near range (>36 studs), collapse to a single
            // rounded-level fetch to halve texture bandwidth.
            let k = detile_noise(muv * mp1.x) * DETILE_LEVELS;
            if (MOBILE_FAST_DETILE && (lq || depth > 36.0)) {
                let ua = muv + sin(vec2<f32>(3.0, 7.0) * round(k));
                a = textureSampleGrad(mat_albedo, studs_sampler, ua, layer, mdx, mdy);
                su = textureSampleGrad(mat_surface, studs_sampler, ua, layer, mdx, mdy);
                nm = mat_normal(su);
            } else {
                let f = fract(k);
                let i = floor(k);
                let ua = muv + sin(vec2<f32>(3.0, 7.0) * i);
                let ub = muv + sin(vec2<f32>(3.0, 7.0) * (i + 1.0));
                a = mix(textureSampleGrad(mat_albedo, studs_sampler, ua, layer, mdx, mdy),
                    textureSampleGrad(mat_albedo, studs_sampler, ub, layer, mdx, mdy), f);
                let sa = textureSampleGrad(mat_surface, studs_sampler, ua, layer, mdx, mdy);
                let sb = textureSampleGrad(mat_surface, studs_sampler, ub, layer, mdx, mdy);
                su = mix(sa, sb, f);
                nm = mix(mat_normal(sa), mat_normal(sb), f);
            }
        } else if (shader_type == 6u) {
            // DefaultUnifiedWangFS: atlas coordinates, gradients of the
            // unsplit uv. Detail normal still uses the original tiled uv.
            duv = muv * mp0.w;
            dk = mp0.w;
            let atlas = wang_uv(duv);
            a = textureSampleGrad(mat_albedo, studs_sampler, atlas, layer, mdx * dk, mdy * dk);
            su = textureSampleGrad(mat_surface, studs_sampler, atlas, layer, mdx * dk, mdy * dk);
            nm = mat_normal(su);
        } else {
            // DefaultUnifiedTiledFS: uv × textureTiling.
            duv = muv * mp0.w;
            dk = mp0.w;
            a = textureSampleGrad(mat_albedo, studs_sampler, duv, layer, mdx * dk, mdy * dk);
            su = textureSampleGrad(mat_surface, studs_sampler, duv, layer, mdx * dk, mdy * dk);
            // LQ's diffuse switch uses unscaled VARYING0 and fixed cutoff
            // 0.6. HQ HideDiffuse/HideAll use the material's cutoff.
            if (lq || shader_type == 7u || shader_type == 8u) {
                let cutoff = select(mc.x, MATERIAL_LQ_DIFFUSE_CUTOFF, lq);
                let uv = select(duv, muv, lq);
                let dx = select(mdx * dk, mdx, lq);
                let dy = select(mdy * dk, mdy, lq);
                let far = textureSampleGrad(mat_albedo, studs_sampler, uv * mf.x, layer, dx * mf.x, dy * mf.x);
                let near = textureSampleGrad(mat_albedo, studs_sampler, uv, layer, dx, dy);
                a = mix(far, near, clamp((fades.x - cutoff) * ms.x, 0.0, 1.0));
            }
            if ((!lq && shader_type == 8u) || shader_type == 10u || shader_type == 11u) {
                let sn = textureSampleGrad(mat_surface, studs_sampler, duv * mf.y, layer, mdx * dk * mf.y, mdy * dk * mf.y);
                let ss = textureSampleGrad(mat_surface, studs_sampler, duv * mf.z, layer, mdx * dk * mf.z, mdy * dk * mf.z);
                su = vec4<f32>(mix(sn.rg, su.rg, clamp((fades.y - mc.y) * ms.y, 0.0, 1.0)), mix(ss.ba, su.ba, clamp((fades.y - mc.z) * ms.z, 0.0, 1.0)));
            }
            nm = mat_normal(su);
        }
        mat_rough = su.b;
        mat_metal = su.a;
        if (shader_type == 10u || shader_type == 11u) {
            glass_alpha = clamp(2.0 * alpha - 1.0 + a.a, 0.0, 1.0);
        }
        // Built-in repetition-suppression shaders use diffuse alpha as a
        // Color3 mask, in Studio's pre-square colour space.
        // GlassFS multiplies Color3 directly; diffuse alpha only controls coverage.
        let tint = select(1.0, a.a, mp1.w > 0.5 && shader_type != 10u && shader_type != 11u);
        base = sq(mix(vec3<f32>(1.0), sqrt(max(base, vec3<f32>(0.0))), vec3<f32>(tint)) * a.rgb);
        if (shader_type == 9u) {
            let mask = textureSampleGrad(mat_emission, studs_sampler, duv, layer, mdx * dk, mdy * dk).r;
            material_emission = vec3<f32>(mf.w, mc.w, ms.w) * mask;
        }
        var xy = nm.xy;
        let z = nm.z * select(1.0, 10.0, shader_type == 10u || shader_type == 11u);
        // The detail normal (the material's second pack) at normalDetailTiling
        // × the main repeat: its xy × normalDetailScale added (z kept).
        if (mp0.x >= 0.0 && mp0.z != 0.0) {
            let t = mp0.y * dk;
            let dn = textureSampleGrad(mat_surface, studs_sampler, duv * mp0.y, i32(mp0.x), mdx * t, mdy * t);
            xy += (dn.rg * 2.0 - vec2<f32>(1.0)) * mp0.z;
        }
        // Relief fades out with distance (CB0[28].y, as the reflections).
        xy *= fades.y;
        // Invert the UV derivatives to recover the authored tangent frame.
        // The cross-product cotangent shortcut changes handedness with the
        // screen-space derivatives (WebGPU Y points down), reversing relief.
        // Studio WangVS supplies a rotated object tangent; WangFS uses
        // T * normal.x + cross(N, T) * normal.y + N * normal.z.
        let det = mdx.x * mdy.y - mdx.y * mdy.x;
        if (!lq && abs(det) > 1e-20) {
            let t = (wdx * mdy.y - wdy * mdx.y) / det;
            let b = (wdy * mdx.x - wdx * mdy.x) / det;
            let tt = normalize(t - n * dot(n, t));
            let bb = normalize(b - n * dot(n, b));
            n = normalize(tt * xy.x - bb * xy.y + n * z);
        }
        }
    }
    let packed = u32(in.extra.y + 0.5);
    let ddx = dpdx(in.local);
    let ddy = dpdy(in.local);
    // The six faces' surfaces (18 bits; bit 19 is CastShadow, vs_shadow's).
    let faces = (packed >> 1u) & 0x3FFFFu;
    if (faces != 0u) {
        base *= surface_shade(faces, in.objn, in.local, in.half, ddx, ddy);
    }
    // Mesh placeholder: diagonal stripes so unloaded meshes stand out.
    if ((packed & 1u) == 1u) {
        let k = fract((in.world.x + in.world.y + in.world.z) * 0.25);
        base = mix(base, base * 0.6 + vec3<f32>(0.18, 0.12, 0.3), step(0.5, k) * 0.6);
    }
    // Performance > Shading detail Low: the box faces' surfaces above still
    // draw (one texel); the lighting below is what costs.
    if (low_part) {
        return part_shade_low(in, base, alpha, kind);
    }
    if (spec_pred(8u, g.lamp1.w > 1.5)) {
        // A ViewportFrame (vf_render.rs): Ambient² + LightColor² × N·L
        // toward -LightDirection (ambient, sun_color, sun_dir here, squared
        // already), clamped to 1, times the surface colour² (Studio 0.747,
        // checks/viewport-frame-render/studio); no shadows, sky, fog or
        // local lights. The blit takes the square root.
        let lit = min(g.ambient.rgb + g.sun_color.rgb * max(dot(n, normalize(g.sun_dir.xyz)), 0.0), vec3<f32>(1.0));
        return see_out(lit * base, alpha, alpha);
    }
    var c: vec3<f32>;
    if (SPEC_SPECIAL_KINDS && kind > 4.5 && kind < 5.5) {
        // Terrain water (round 21, Studio's SmoothWater FS LQ): WaterColor
        // lit by ambient and the shadowed sun (no N·L), mixed with the sky's
        // reflection by (clamp(0.78 − 2.5|N·V|) + 0.3) × WaterReflectance;
        // WaterTransparency is how much of what's behind shows (the HQ
        // shader's depth blend). From below, the surface is the lit colour.
        // emissive.x = WaterReflectance, emissive.y = WaterTransparency.
        let up = normalize(in.normal);
        let below = dot(up, g.cam_pos.xyz - in.world) < 0.0;
        if (under_water() && (!below || up.y < WATER_INSIDE_MIN_UP)) {
            discard;
        }
        let to_w = in.world - g.cam_pos.xyz;
        let dist_w = length(to_w);
        let vd = to_w / max(dist_w, 1e-6);
        let grid_w = light_grid_channels(in.world, up);
        let shadow = sun_visibility_with_voxel(in.world, grid_w.y, dist_w);
        let lit = base * (g.ambient.rgb + g.outdoor.rgb * grid_w.x * sky_gain()
            + g.sun_color.rgb * g.sun_dir.w * shadow * WATER_SUN);
        let fres = clamp((clamp(0.78 - 2.5 * abs(dot(n, vd)), 0.0, 1.0) + 0.3) * in.emissive.x, 0.0, 1.0);
        if (below) {
            c = lit;
            alpha = WATER_BELOW_ALPHA;
        } else {
            c = mix(lit, sky_color(reflect(vd, n)), fres);
            alpha = clamp(1.0 - in.emissive.y * (1.0 - fres), 0.0, 1.0);
        }
        if (g.fog.z > 0.5) {
            let d = length(in.world - g.cam_pos.xyz);
            let f = fog_amount(d);
            c = mix(c, fog_rgb_at(in.world), f);
        }
        return see_out(c, alpha, alpha);
    } else if (kind > 0.5 && kind < 1.5) {
        // Neon glows at its own colour, unlit (and blooms). See-through
        // Neon blends the same radiance (neon_over_scene below).
        c = base * base * NEON_GLOW;
    } else if (spec_pred(2u, g.perf.x < 1.5) && !(SPEC_SPECIAL_KINDS && kind > 2.5 && kind < 3.5)) {
        // Performance > Shading detail "Medium": the same diffuse light as
        // High (sun shadow, sky light grid, ambient), without the
        // environment BRDF, sky reflections, sun highlight or local lights.
        // Glass (kind == 3) keeps its own composite path below (pipe_glass has
        // no hardware alpha blend, so skipping is_glass would overwrite pixels
        // with opaque darkened diffuse at quality levels 1..=14).
        let l = normalize(g.sun_dir.xyz);
        let ndl = max(dot(n, l), 0.0);
        let geom_n = geom_n_raw;
        let grid_m = light_grid_channels(in.world, geom_n);
        let sv = grid_m.x;
        var shadow = 1.0;
        if (ndl > 0.0) {
            shadow = sun_visibility_with_voxel(in.world, grid_m.y, length(g.cam_pos.xyz - in.world));
        }
        c = base * (g.ambient.rgb + g.outdoor.rgb * sv * sky_gain()
            + g.sun_color.rgb * g.sun_dir.w * ndl * shadow * sun_cover());
        if (spec_pred(4u, g.perf.w > 0.5)) {
            c += base * local_grid_light(in.world, geom_n);
        }
    } else {
        let l = normalize(g.sun_dir.xyz);
        let ndl = max(dot(n, l), 0.0);
        let geom_n = geom_n_raw;
        let to_cam = g.cam_pos.xyz - in.world;
        let cam_dist2 = max(dot(to_cam, to_cam), 1e-12);
        let inv_cam_dist = inverseSqrt(cam_dist2);
        let cam_dist = cam_dist2 * inv_cam_dist;
        let v = to_cam * inv_cam_dist;
        let grid_h = light_grid_channels(in.world, geom_n);
        let sv = grid_h.x;
        var shadow = 1.0;
        if (ndl > 0.0) {
            shadow = sun_visibility_with_voxel(in.world, grid_h.y, cam_dist);
        }
        let is_glass = SPEC_SPECIAL_KINDS && kind > 2.5 && kind < 3.5;
        let nv = max(dot(n, v), 1e-4);
        let fade = clamp(1.0 - cam_dist * ENV_SPEC_FADE, 0.0, 1.0);
        let sS = select(0.0, g.sky_grad[1].w * fade, spec_pred(32u, g.env_spec.z > 0.5));
        // DefaultUnifiedFlatOpaqueVS decodes the flat material's gloss
        // byte to perceptual roughness. SmoothPlastic's highlight matches
        // byte 36 in the controlled panel captures.
        let smooth_plastic_rough = ENV_ROUGH_BASE + ENV_ROUGH_SCALE * inverseSqrt(36.0 * 0.17453);
        let flat_rough = select(g.env_spec.y, smooth_plastic_rough, kind == 2.0);
        let rough = select(flat_rough, ENV_ROUGH_BASE + ENV_ROUGH_SCALE * mat_rough, mat_rough >= 0.0);
        // Reflectance: Studio draws such parts with PlasticReflectionFS: the
        // albedo becomes the sharp sky reflection by Reflectance, no metal.
        let refl = in.extra.z - 2.0 * step(1.5, in.extra.z);
        let reflective = refl > 0.0 && !is_glass;
        let metal = select(mat_metal * sS, 0.0, reflective || is_glass);
        let f0 = mix(vec3<f32>(0.04), base, metal);
        var fe = vec3<f32>(0.0);
        if (sS > 0.0) {
            let ab = brdf_ab(rough, nv);
            fe = (f0 * ab.x + vec3<f32>(ab.y)) / max(ab.x + ab.y, 1e-4);
        }
        let kd = 1.0 - metal;
        // The sun: GGX (a = roughness⁴), Schlick Fresnel at L·H.
        var sun_spec = vec3<f32>(0.0);
        var fs = vec3<f32>(0.0);
        // Q21's SmoothPlastic panels use GGX in Soft lighting even
        // when the selected shadow technique is the voxel grid.
        if (spec_pred(32u, g.env_spec.z > 0.5) || kind == 2.0) {
            let h = normalize(v + l);
            let nh = max(dot(n, h), 0.001);
            let lh = dot(l, h);
            let _e1 = clamp(1.0 - lh, 0.0, 1.0);
            let _e2 = _e1 * _e1;
            let e = _e2 * _e2 * _e1;
            fs = vec3<f32>(e) + f0 * (1.0 - e);
            let _r2 = rough * rough;
        let a = _r2 * _r2;
            let d = (nh * a - nh) * nh + 1.0;
            let dterm = (a + a * a) / (d * d * (lh * 3.0 + 0.5) * (nh * 0.75 + 0.25));
            // The Realistic pass applies cover² to the highlight after
            // N·L has already been scaled by cover.
            let cover = sun_cover();
            let spec_cover = cover * select(cover, 1.0, spec_pred(16u, g.sun_color.w > 0.5));
            sun_spec = fs * dterm * ndl * shadow * g.sun_color.rgb * g.sun_dir.w * spec_cover;
        }
        let sun_light = g.sun_color.rgb * g.sun_dir.w * ndl * shadow;
        // Lamp1 lights what faces away from Lamp0, through the same shadow
        // term (HQ part FS: CB0[17] × (1 − metal) × clamp(−N·L × shadow)):
        // with the sun's shadow map on, a face turned from the light is in
        // its own object's shadow, so only without it does Lamp1 show.
        let nl = dot(n, l);
        // Voxel / Soft-LQ (DefaultUnifiedFlatOpaqueVS 0: VARYING5 = Lamp0 ×
        // sat(N·L) + Lamp1 × sat(−N·L), all × the grid's sun channel).
        let voxel_sun = spec_pred(16u, g.sun_color.w > 0.5) && !spec_pred(32u, g.env_spec.z > 0.5);
        var back = select(0.0, -nl, nl < 0.0 && g.bloom.z < 0.5);
        if (voxel_sun && nl < 0.0) {
            back = -nl * sun_shadow(in.world, geom_n);
        }
        // LQ TiledFS.0 uses AmbientColorNoIBL / SkyAmbientNoIBL and
        // geometric (vertex) normals, with no environment BRDF contribution.
        var light = select((kd - fe * sS * kd) * env_cube(n, sv), vec3<f32>(0.0), material_lq)
            + g.ambient.rgb + g.outdoor.rgb * sv * sky_gain()
            + (kd - fs * sS * kd) * sun_light
            + g.lamp1.rgb * kd * back;
        let local = local_pbr(in.world, select(n, geom_n, spec_pred(16u, g.sun_color.w > 0.5)), v, rough, f0, kd, sS);
        light += local.diffuse;
        sun_spec += local.specular;
        // RUSTUDIO_SHADE_DEBUG light / local / sun / ambient: that light alone, no albedo.
        if (SPEC_DEBUG_VIEWS && g.sky_rot.z > 4.5) {
            let dm = g.sky_rot.z;
            var dl = light;
            if (dm > 5.5 && dm < 6.5) { dl = local.diffuse; }
            else if (dm > 6.5 && dm < 7.5) { dl = (kd - fs * sS * kd) * sun_light; }
            else if (dm > 10.5) { dl = vec3<f32>(sv); }
            else if (dm > 9.5) { dl = vec3<f32>(light_grid_sun(in.world, n)); }
            else if (dm > 8.5) { dl = vec3<f32>(max(sun_shadow_map(in.world), 0.0)); }
            else if (dm > 7.5) { dl = light - local.diffuse - (kd - fs * sS * kd) * sun_light; }
            return vec4<f32>(dl * 0.25, 1.0);
        }
        var albedo = base;
        if (reflective) {
            // PlasticReflectionFS.3 _2293: outdoor cube, independent of skylight.
            albedo = mix(base, env_reflect(reflect(-v, n), rough, 1.0, true), refl);
        }
        c = light * albedo;
        if (!is_glass) {
            if (sS > 0.0) {
                c += env_reflect(reflect(-v, n), rough, sv, reflective) * fe * sS;
            }
            c += sun_spec;
        } else {
            // GlassFS.3: premultiplied base plus tinted outdoor reflection
            // at grazing angles. Environment BRDF and sun are additive;
            // Reflectance mixes the base with that same tinted reflection.
            let a = glass_alpha;
            let reflection = env_reflect(reflect(-v, n), rough, sv, false)
                * mix(vec3<f32>(1.0), base, 0.5);
            let grazing = 0.8 * (1.0 - nv) * (1.0 - nv) * clamp(2.0 * alpha, 0.0, 1.0);
            var scene = vec4<f32>(0.0);
            if (alpha < 0.999) { scene = glass_scene_at(in.world, n, alpha); }
            let tinted = scene.rgb * mix(vec3<f32>(1.0), sqrt(max(in.color.rgb, vec3<f32>(0.0))), clamp(2.0 * alpha, 0.0, 1.0));
            // GlassTransparentFS.8 _1111 includes alpha once here and
            // once in the scene composite below (the shader's intentional a²).
            let lit = mix(light * base * a, reflection, refl);
            c = mix(mix(tinted, lit, a), reflection, grazing)
                + env_reflect(reflect(-v, n), rough, sv, false) * fe * sS * a + sun_spec;
            // GlassTransparentFS.8 _1094/_1128: preserve scene alpha by
            // the ratio of tinted to untinted scene energy (linear HDR here).
            let energy = dot(tinted, vec3<f32>(1.0)) / (dot(scene.rgb, vec3<f32>(1.0)) + 0.01);
            glass_scene_alpha = mix(mix(mix(1.0, scene.a, energy), 1.0, a), 1.0, grazing);
            // Scene is already composited; replace the pixel before applying fog.
            alpha = 1.0;
        }
    }
    c += material_emission * base;
    // SurfaceAppearance emission: ColorMap x EmissiveMask x EmissiveTint x
    // EmissiveStrength, unlit.
    if (SPEC_TEXTURED && (mode == 1u || mode >= 3u) && any(in.emissive > vec3<f32>(0.0))) {
        c += t.rgb * emask * in.emissive;
    }
    // Debug views (RUSTUDIO_SHADE_DEBUG): world normal, or surface colour.
    if (!SPEC_DEBUG_VIEWS) {
    } else if (g.sky_rot.z > 0.5 && g.sky_rot.z < 1.5) {
        c = sq(n * 0.5 + vec3<f32>(0.5));
    } else if (g.sky_rot.z > 1.5 && g.sky_rot.z < 2.5) {
        c = base;
    } else if (g.sky_rot.z > 2.5 && g.sky_rot.z < 3.5) {
        c = sq(vec3<f32>(fract(in.uv), 0.0));
    } else if (g.sky_rot.z > 3.5 && g.sky_rot.z < 4.5) {
        c = vec3<f32>(light_grid(in.world, n));
    }
    // Hover highlight.
    c = c + vec3<f32>(0.004, 0.008, 0.014) * step(1.5, in.extra.z);
    // Premultiplied (see-through parts blend One, OneMinusSrcAlpha).
    let see_through_neon = kind > 0.5 && kind < 1.5 && alpha < 0.999;
    // Fog (FogStart..FogEnd, FogColor); DefaultUnifiedNeonFS mixes Neon
    // toward the fog colour by the same visibility.
    var visibility = 1.0;
    if (g.fog.z > 0.5) {
        let d = length(in.world - g.cam_pos.xyz);
        let f = fog_amount(d);
        visibility = 1.0 - f;
        c = mix(c, fog_rgb_at(in.world), f);
    }
    if (see_through_neon) {
        // DefaultUnifiedNeonFS transparent variant (#460): _1033 = vis * alpha.
        let a = visibility * alpha;
        // Drawn into the encoded scene: Studio's blend itself.
        if (ENC_OUT) { return see_out(c, a, a); }
        return neon_over_scene(c, a, in.clip.xy);
    }
    if (glass_scene_alpha >= 0.0) {
        let visibility = select(1.0, 1.0 - fog_amount(length(in.world - g.cam_pos.xyz)), g.fog.z > 0.5);
        // (No blending: the composite replaces the pixel.)
        return see_out(c, 1.0, glass_scene_alpha * visibility);
    }
    return see_out(c, alpha, alpha);
}

// --------------------------------------------------------------- water
// Terrain water after Studio's SmoothWater FS / VS (the HQ variant with
// GBufferColor / GBufferDepth; water.rs): the opaque
// scene shows through, bent by the ripples and fading to the lit
// WaterColor with depth; the sky reflects by the same Fresnel term as the
// LQ shader; GGX sun glint (F0 0.02) off the animated normal maps.

struct WaterParams {
    wave: vec4<f32>,   // x wave number, y phase, z amplitude, w frame blend
    frames: vec4<f32>, // x frame a, y frame b, z depth scale, w depth offset
    view: vec4<f32>,   // xy target size, z wave fade, w near plane
};

@group(2) @binding(0) var<uniform> wp: WaterParams;
@group(2) @binding(1) var water_normals: texture_2d_array<f32>;
@group(2) @binding(2) var water_sampler: sampler;
@group(2) @binding(3) var scene_color: texture_2d<f32>;
@group(2) @binding(4) var scene_depth: texture_depth_multisampled_2d;

@vertex
fn vs_water(v: PartIn) -> PartOut {
    var o = part_out(v);
    let p = o.world;
    // Two crossing sine waves (SmoothWater VS), fading with view depth.
    let fade = clamp(1.0 - length(p - g.cam_pos.xyz) * wp.view.z, 0.0, 1.0);
    let k = wp.wave.x;
    let dy = (sin((p.z - p.x) * k - wp.wave.y) + sin((p.z + p.x) * k + wp.wave.y)) * wp.wave.z * fade;
    o.world = vec3<f32>(p.x, p.y + dy, p.z);
    o.clip = g.view_proj * vec4<f32>(o.world, 1.0);
    return o;
}

/// The opaque scene's linear view depth (clip.w) behind pixel `px`: infinite
/// reverse-Z stores NEAR / view_depth (wp.view.w = NEAR), avoiding matrix
/// reconstruction in SSR loops.
fn scene_view_depth(px: vec2<f32>) -> f32 {
    let size = vec2<i32>(textureDimensions(scene_depth));
    let c = clamp(vec2<i32>(px), vec2<i32>(0), size - vec2<i32>(1));
    let d = textureLoad(scene_depth, c, 0);
    if (d <= 1e-7) {
        return 1e6;
    }
    return wp.view.w / d;
}

fn scene_rgb(px: vec2<f32>) -> vec3<f32> {
    let size = vec2<i32>(textureDimensions(scene_color));
    let c = clamp(vec2<i32>(px), vec2<i32>(0), size - vec2<i32>(1));
    return textureLoad(scene_color, c, 0).rgb;
}

// SmoothWaterFSUnified.7: eight bounded screen-space reflection steps.
// Depth and ray travel use clip W (view depth), matching GBufferDepth.
fn water_reflection(world: vec3<f32>, ray: vec3<f32>, env: vec3<f32>) -> vec3<f32> {
    let origin = g.view_proj * vec4<f32>(world, 1.0);
    let direction = g.view_proj * vec4<f32>(ray, 0.0);
    let bound = origin.w * 0.2;
    var travel = 1.0;
    for (var i = 0u; i < 8u; i++) {
        let probe = origin + direction * travel;
        let uv = probe.xy / probe.w * vec2<f32>(0.5, -0.5) + vec2<f32>(0.5);
        let depth = min(scene_view_depth(uv * wp.view.xy), 500.0);
        travel += clamp(depth - probe.w, -bound, bound);
    }
    let probe = origin + direction * travel;
    let uv = probe.xy / probe.w * vec2<f32>(0.5, -0.5) + vec2<f32>(0.5);
    let depth = min(scene_view_depth(uv * wp.view.xy), 500.0);
    let valid = abs(uv.x - 0.5) < 0.55 && abs(uv.y - 0.5) < 0.5
        && abs(depth - probe.w) < 10.0 && direction.w > 0.0;
    let weight = select(0.0, clamp(3.9 - max(origin.w, probe.w) * 0.008, 0.0, 1.0), valid);
    if (weight <= 0.0) {
        return env;
    }
    return mix(env, scene_rgb(uv * wp.view.xy), weight);
}

fn water_normal_tap(uv: vec2<f32>, fa: i32, fb: i32, ddx_uv: vec2<f32>, ddy_uv: vec2<f32>, blend: f32) -> vec4<f32> {
    let a = textureSampleGrad(water_normals, water_sampler, uv, fa, ddx_uv, ddy_uv);
    let b = textureSampleGrad(water_normals, water_sampler, uv, fb, ddx_uv, ddy_uv);
    return mix(a, b, blend);
}

@fragment
fn fs_water(in: PartOut) -> @location(0) vec4<f32> {
    let cam = g.cam_pos.xyz;
    let px = in.clip.xy;
    let to_cam = cam - in.world;
    let water_d = length(to_cam);
    // Compute derivatives in uniform control flow before depth discard.
    let up = normalize(in.normal);
    let a = abs(up);
    var uv = in.world.xz;
    var s = 1.0;
    if (a.x > a.y && a.x >= a.z) {
        uv = in.world.zy;
        s = 0.0;
    } else if (a.z > a.y && a.z > a.x) {
        uv = in.world.xy;
        s = 0.0;
    }
    uv = uv * 0.05;
    let ddx_uv = dpdx(uv);
    let ddy_uv = dpdy(uv);
    // Its own depth test against the opaque scene (no depth attachment).
    let scene_d0 = scene_view_depth(px);
    let view_d = 1.0 / max(in.clip.w, 1e-7);
    if (scene_d0 < view_d - 0.05) {
        discard;
    }
    // Native captured water uses cull-none and shades every interface.
    // Keep exit walls/bottoms; reverse-Z and scene depth resolve coverage.
    let v = to_cam / max(water_d, 1e-6);
    // SmoothWaterVS / FS: each triangle corner shifts the map by its cell's
    // random byte r, (r, floor(r × 2.6651442)) × 0.1, and the three corner
    // samples are blended by barycentric weight, so the 20-stud tile never
    // repeats visibly. The bytes and weights come packed in the UVs (water
    // mesh, viewport.rs).
    let packed_x = floor(in.uv.x * 0.25 + 1e-3);
    let packed_y = floor(in.uv.y * 0.25 + 1e-3);
    let r0 = packed_x - floor(packed_x / 256.0) * 256.0;
    let r1 = floor(packed_x / 256.0);
    let r2 = packed_y;
    let b0 = clamp(in.uv.x - packed_x * 4.0, 0.0, 1.0);
    let b1 = clamp(in.uv.y - packed_y * 4.0, 0.0, 1.0);
    let b2 = max(1.0 - b0 - b1, 0.0);
    var bw = vec3<f32>(b0, b1, b2) / max(b0 + b1 + b2, 1e-4);
    let fa = i32(wp.frames.x);
    let fb = i32(wp.frames.y);
    let fblend = wp.wave.w;
    let same10 = r1 == r0;
    let same20 = r2 == r0;
    let same21 = r2 == r1;
    var t = vec4<f32>(0.0);
    var wsum = 0.0;
    var t0 = vec4<f32>(0.0);
    var has0 = false;
    var t1 = vec4<f32>(0.0);
    var has1 = false;
    if (bw.x > 0.004 || (same10 && bw.y > 0.004) || (same20 && bw.z > 0.004)) {
        let o0 = vec2<f32>(r0, floor(r0 * 2.6651442)) * 0.1;
        t0 = water_normal_tap(uv + o0, fa, fb, ddx_uv, ddy_uv, fblend);
        has0 = true;
    }
    if (bw.x > 0.004) {
        t += t0 * bw.x;
        wsum += bw.x;
    }
    if (bw.y > 0.004) {
        if (same10 && has0) {
            t1 = t0;
        } else {
            let o1 = vec2<f32>(r1, floor(r1 * 2.6651442)) * 0.1;
            t1 = water_normal_tap(uv + o1, fa, fb, ddx_uv, ddy_uv, fblend);
        }
        has1 = true;
        t += t1 * bw.y;
        wsum += bw.y;
    }
    if (bw.z > 0.004) {
        var t2: vec4<f32>;
        if (same20 && has0) {
            t2 = t0;
        } else if (same21 && has1) {
            t2 = t1;
        } else {
            let o2 = vec2<f32>(r2, floor(r2 * 2.6651442)) * 0.1;
            t2 = water_normal_tap(uv + o2, fa, fb, ddx_uv, ddy_uv, fblend);
        }
        t += t2 * bw.z;
        wsum += bw.z;
    }
    t = t / max(wsum, 1e-4);
    let xy = t.wy * 2.0 - vec2<f32>(1.0);
    let tz = sqrt(clamp(1.0 - dot(xy, xy), 0.0, 1.0));
    let tan_ = mix(vec3<f32>(up.z, 0.0, -up.x), vec3<f32>(-up.y, up.x, 0.0), s);
    let bit = mix(vec3<f32>(0.0, 1.0, 0.0), vec3<f32>(0.0, -up.z, up.y), s);
    var nm = normalize(tan_ * xy.x + bit * xy.y + up * tz);
    if (dot(nm, nm) < 0.5) { nm = up; }
    // SmoothWaterFSUnified: the reflection blend deliberately stays unnormalized.
    let nr = mix(up, nm, 0.25);
    // Single 3D lightgrid fetch supplies both skylight (.x) and voxel sun (.y).
    let wgrid = light_grid_channels(in.world, up);
    let shadow = sun_visibility_with_voxel(in.world, wgrid.y, water_d) * sun_cover();
    let lit = in.color.rgb * (g.ambient.rgb + g.outdoor.rgb * wgrid.x * sky_gain()
        + env_cube(nm, wgrid.x)
        + g.sun_color.rgb * g.sun_dir.w * shadow * WATER_SUN);
    // Refraction: the scene behind, offset by the ripples (0.05 of the
    // view), unless what's there is in front of the water.
    let size = wp.view.xy;
    let px1 = px + nm.xz * 0.05 * size;
    let scene_d1 = scene_view_depth(px1);
    let k1 = clamp(scene_d1 - view_d, 0.0, 1.0);
    // Studio's GBufferDepth holds view depth to 500 studs (× 500).
    let depth = min(mix(scene_d0, scene_d1, k1), 500.0) - view_d;
    // How much water colour covers it: by the depth of water looked
    // through, and all of it far away (view depth × 0.004 − 1).
    let cover = clamp(clamp(depth * wp.frames.z + wp.frames.w, 0.0, 1.0)
        + clamp(view_d * 0.004 - 1.0, 0.0, 1.0), 0.0, 1.0);
    var under = lit;
    if (cover < 1.0) {
        var refr: vec3<f32>;
        if (k1 <= 0.0) {
            refr = scene_rgb(px);
        } else if (k1 >= 1.0) {
            refr = scene_rgb(px1);
        } else {
            refr = mix(scene_rgb(px), scene_rgb(px1), k1);
        }
        under = mix(refr, lit, cover);
    }
    // Captured native underwater draw459 (FS_8e27f425): the same depth
    // blend and Fresnel run on both sides. No exit-interface transmission
    // specialization was present in the executed shader.
    var c = under;
    {
        let fres = clamp((clamp(0.78 - 2.5 * abs(dot(nr, v)), 0.0, 1.0) + 0.3) * in.emissive.x, 0.0, 1.0);
        if (fres > 0.0) {
            let reflected = reflect(-v, nr);
            let tint = mix(g.sky_grad[1].rgb, g.sky_grad[0].rgb, clamp(reflected.y * 1.5882353, 0.0, 1.0));
            let env = sky_color(reflected) * tint * wgrid.x;
            c = mix(under, water_reflection(in.world, reflected, env), fres);
        }
        // Sun glint: GGX, roughness 0.089 + 0.911 × the map's .x, F0 0.02.
        let spec_fade = clamp(1.0 - view_d * wp.view.z, 0.0, 1.0);
        let l = normalize(g.sun_dir.xyz);
        let ndl_w = clamp(dot(nm, l) * shadow, 0.0, 1.0);
        if (ndl_w > 0.0 && spec_fade > 0.0) {
            let hv = normalize(v + l);
            let r = 0.089 + 0.911 * t.x;
            let r2 = r * r;
            let a2 = r2 * r2;
            let ndh = max(0.001, dot(nm, hv));
            let ldh = dot(l, hv);
            let _f1 = clamp(1.0 - ldh, 0.0, 1.0);
            let _f2 = _f1 * _f1;
            let f5 = _f2 * _f2 * _f1;
            let fr = f5 + 0.02 * (1.0 - f5);
            let den = (ndh * a2 - ndh) * ndh + 1.0;
            let dterm = (a2 + a2 * a2) / ((den * den) * (ldh * 3.0 + 0.5) * (ndh * 0.75 + 0.25));
            c += fr * dterm * ndl_w * g.sun_color.rgb * g.sun_dir.w * spec_fade * sun_cover();
        }
    }
    if (g.fog.z > 0.5) {
        c = mix(c, fog_rgb_at(in.world), fog_amount(water_d));
    }
    return vec4<f32>(c, 1.0);
}

// ------------------------------------------------------------- terrain
// Studio's smooth terrain shader (SmoothCluster VS / FS HQ;
// terrain.rs TerrainVertex, terrain_mat.rs): three corner
// materials per triangle, each projected on its own axis with its own random
// turn and offset, blended by barycentric weight sharpened by the textures'
// heights, recoloured in luma / chroma, lit with GGX (F0 0.04).

struct TerrainIn {
    @location(0) pos: vec3<f32>,
    @location(1) normal: vec4<f32>,  // snorm8: xyz, w = corner / 127
    @location(2) palette: vec4<u32>, // the corners' palette entries
    @location(3) axis: vec4<u32>,    // the corners' projection axes
    @location(5) wind_local: vec4<f32>,
    @location(4) rnd: vec4<u32>,     // the corners' random bytes
};

// MSAA can cover a blade sliver without covering the pixel center. Use a
// covered interpolation point so thin triangles cannot extrapolate root/tip
// lighting and world positions far outside their vertex ranges.
struct TerrainOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) @interpolate(perspective, centroid) world: vec3<f32>,
    @location(1) @interpolate(perspective, centroid) normal: vec3<f32>,
    @location(2) @interpolate(perspective, centroid) bary: vec3<f32>,
    @location(3) @interpolate(perspective, centroid) uv01: vec4<f32>,
    @location(4) @interpolate(perspective, centroid) uv2: vec2<f32>,
    @location(5) @interpolate(flat) palette: vec4<u32>,
    @location(6) @interpolate(flat) axis: vec4<u32>,
    @location(7) @interpolate(flat) rnd: vec4<u32>,
};

struct GrassOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) @interpolate(perspective, centroid) world: vec3<f32>,
    @location(1) @interpolate(perspective, centroid) normal: vec3<f32>,
    @location(2) @interpolate(perspective, centroid) grass_direct: vec3<f32>,
    @location(3) @interpolate(perspective, centroid) grass_view: vec4<f32>,
    @location(4) @interpolate(flat) base: vec3<f32>,
    @location(5) @interpolate(flat) grass_ambient: vec3<f32>,
    @location(6) @interpolate(flat) grass_outdoor: vec3<f32>,
};

// Per palette entry (material × 3 + face), four vec4s:
// [tiling, detiling, rotation, layer (−1 = none)], [height remap scale,
// offset, sharpness, 0], [luma scale, chroma cos, chroma sin, 0],
// [colour (linear) when the pack isn't loaded, 0].
struct TerrainParams {
    p: array<vec4<f32>, 276>,
};
@group(1) @binding(0) var<uniform> tp: TerrainParams;

// Studio's 18 projection axes (terrain.rs AXIS_U / AXIS_V: its CB2 axisU /
// axisV, 0.7 on the diagonals): 0–7 the XZ plane, 8–12 up, 13–17 down.
const TERRAIN_U = array<vec3<f32>, 18>(
    vec3<f32>(0.0, 0.0, -1.0), vec3<f32>(0.0, 0.0, 1.0), vec3<f32>(1.0, 0.0, 0.0), vec3<f32>(-1.0, 0.0, 0.0),
    vec3<f32>(0.7, 0.0, -0.7), vec3<f32>(-0.7, 0.0, -0.7), vec3<f32>(0.7, 0.0, 0.7), vec3<f32>(-0.7, 0.0, 0.7),
    vec3<f32>(-1.0, 0.0, 0.0), vec3<f32>(-0.7, 0.7, 0.0), vec3<f32>(-0.7, -0.7, 0.0), vec3<f32>(-1.0, 0.0, 0.0), vec3<f32>(-1.0, 0.0, 0.0),
    vec3<f32>(-1.0, 0.0, 0.0), vec3<f32>(-0.7, -0.7, 0.0), vec3<f32>(-0.7, 0.7, 0.0), vec3<f32>(-1.0, 0.0, 0.0), vec3<f32>(-1.0, 0.0, 0.0),
);
const TERRAIN_V = array<vec3<f32>, 18>(
    vec3<f32>(0.0, -1.0, 0.0), vec3<f32>(0.0, -1.0, 0.0), vec3<f32>(0.0, -1.0, 0.0), vec3<f32>(0.0, -1.0, 0.0),
    vec3<f32>(0.0, -1.0, 0.0), vec3<f32>(0.0, -1.0, 0.0), vec3<f32>(0.0, -1.0, 0.0), vec3<f32>(0.0, -1.0, 0.0),
    vec3<f32>(0.0, 0.0, -1.0), vec3<f32>(0.0, 0.0, -1.0), vec3<f32>(0.0, 0.0, -1.0), vec3<f32>(0.0, 0.7, -0.7), vec3<f32>(0.0, -0.7, -0.7),
    vec3<f32>(0.0, 0.0, 1.0), vec3<f32>(0.0, 0.0, 1.0), vec3<f32>(0.0, 0.0, 1.0), vec3<f32>(0.0, 0.7, 0.7), vec3<f32>(0.0, -0.7, 0.7),
);

/// A corner's texture coordinate at `p` (SmoothCluster VS): (P·U, P·V) ×
/// tiling, turned by (r/128 − 1) × rotation and moved by
/// (r, ⌊2.6651442 r⌋) × 1/detiling, r the corner's cell byte.
fn terrain_uv(p: vec3<f32>, pal: u32, axis: u32, rnd: u32) -> vec2<f32> {
    let a = tp.p[pal * 4u];
    let i = min(axis, 17u);
    let uv = vec2<f32>(dot(p, TERRAIN_U[i]), dot(p, TERRAIN_V[i])) * a.x;
    let r = (f32(rnd) / 128.0 - 1.0) * a.z;
    let turned = uv * sqrt(max(1.0 - r * r, 0.0)) + uv.yx * vec2<f32>(r, -r);
    let k = f32(rnd);
    let offset = vec2<f32>(k, floor(k * 2.6651442)) * a.y;
    return turned + offset;
}

// Decoration grass (terrain.rs grass_blades): a blade's tip sinks into the
// ground with distance (Studio's Grass VS: smoothstep over the fade range
// times the blade's height), so far grass shrinks instead of popping.
// Grass bounds are supplied by the shared Rust configuration.
// Studio blades have an untextured olive albedo, independent of ground texels.
const GRASS_BLADE_COLOR: vec3<f32> = vec3<f32>(106.0, 127.0, 63.0) / 255.0;

// Native Grass VS value noise, validated against retained post-VS capture.
fn grass_hash(cell: vec2<f32>) -> f32 {
    // Clamp preserves the finite coordinate range and prevents multiply-add
    // contraction across the native hash rounding boundary.
    let scaled = clamp(cell * 0.3183099031448364, vec2<f32>(-1e20), vec2<f32>(1e20));
    let a = fract(scaled + vec2<f32>(0.7099999785423279, 0.11299999803304672)) * 50.0;
    return -1.0 + 2.0 * fract((a.x * a.y) * (a.x + a.y));
}
fn grass_noise(q: vec2<f32>) -> f32 {
    let cell = floor(q);
    let f = fract(q);
    let u = (f * f) * (vec2<f32>(3.0) - 2.0 * f);
    let a = grass_hash(cell) * (1.0-u.x) + grass_hash(cell+vec2<f32>(1.0,0.0)) * u.x;
    let b = grass_hash(cell+vec2<f32>(0.0,1.0)) * (1.0-u.x) + grass_hash(cell+vec2<f32>(1.0,1.0)) * u.x;
    return a * (1.0-u.y) + b * u.y;
}
fn grass_wind(local: vec2<f32>, phase: f32, direction: vec2<f32>, offset: vec2<f32>, bias: f32, amplitude: f32) -> vec2<f32> {
    return (direction * 0.4 * amplitude) * (grass_noise(local + vec2<f32>(phase) + 2.0 * offset) + bias);
}
// Color pass: wind, then sinking (Studio GrassVSUnified).
fn terrain_position(v: TerrainIn) -> vec3<f32> {
    return grass_position(v, true);
}
// Sun caster pass: Studio's GrassShadowVS_ (the sun cascades' grass caster,
// VS4426 in checks/grass-full-re/sweep) has no wind term, only the distance
// sink, so blade shadows hold still while the blades sway. Drawing swaying
// blades into the 0.07-stud cascade-0 texels made every frame's shadow
// differ (checks/grass-shadow-stability).
fn grass_position(v: TerrainIn, wind: bool) -> vec3<f32> {
    return grass_position_from(v, wind, g.cam_pos.xyz);
}
// `eye`: where the distance sink is measured from. The colour pass uses the
// camera; Studio's sun caster pass has its Globals CameraPosition set to the
// cascade's sphere centre, so blades far from that centre are cast sunk.
fn grass_position_from(v: TerrainIn, wind: bool, eye: vec3<f32>) -> vec3<f32> {
    var p = v.pos;
    if (v.palette.w > 0u) {
        // cam_pos.w is elapsed seconds. Phase is in noise-cell units;
        // one cell/second is the explicit compatibility rate (epoch is local).
        let phase = g.cam_pos.w * 1.0;
        if (wind && v.palette.w == 2u) {
            let w = grass_wind(v.wind_local.xy, phase, vec2<f32>(0.5), vec2<f32>(0.0), 0.0, v.wind_local.z);
            p.x += w.x;
            p.z += w.y;
        }
        let d = length(eye - p);
        let height = v.wind_local.w;
        let fade_end = select(GRASS_RADIUS, GRASS_NEAR_RADIUS, v.axis.w == 1u);
        let fade_len = select(GRASS_FADE_LEN, GRASS_NEAR_FADE_LEN, v.axis.w == 1u);
        let visibility = 1.0 - smoothstep(fade_end - fade_len, fade_end, d);
        p.y -= (1.0 - visibility) * height;
    }
    return p;
}

@vertex
fn vs_terrain(v: TerrainIn) -> TerrainOut {
    var o: TerrainOut;
    let p = v.pos;
    o.clip = g.view_proj * vec4<f32>(p, 1.0);
    o.world = p;
    o.normal = v.normal.xyz;
    let corner = u32(round(v.normal.w * 127.0));
    o.bary = vec3<f32>(f32(corner == 0u), f32(corner == 1u), f32(corner == 2u));
    let uv0 = terrain_uv(p, v.palette.x, v.axis.x, v.rnd.x);
    let same10 = v.palette.y == v.palette.x && v.axis.y == v.axis.x && v.rnd.y == v.rnd.x;
    var uv1 = uv0;
    if (!same10) {
        uv1 = terrain_uv(p, v.palette.y, v.axis.y, v.rnd.y);
    }
    let same20 = v.palette.z == v.palette.x && v.axis.z == v.axis.x && v.rnd.z == v.rnd.x;
    var uv2 = uv0;
    if (!same20) {
        let same21 = v.palette.z == v.palette.y && v.axis.z == v.axis.y && v.rnd.z == v.rnd.y;
        if (same21) {
            uv2 = uv1;
        } else {
            uv2 = terrain_uv(p, v.palette.z, v.axis.z, v.rnd.z);
        }
    }
    o.uv01 = vec4<f32>(uv0, uv1);
    o.uv2 = uv2;
    o.palette = v.palette;
    o.axis = v.axis;
    o.rnd = v.rnd;
    return o;
}

@vertex
fn vs_grass(v: TerrainIn) -> GrassOut {
    var o: GrassOut;
    let p = terrain_position(v);
    o.clip = g.view_proj * vec4<f32>(p, 1.0);
    o.world = p;
    o.normal = v.normal.xyz;
    let albedo = grass_blade_albedo(v.palette.x);
    o.base = albedo * albedo;
    if (!TERRAIN_LOW) {
        // Grass frame data.x = 2.2 + 1.7 * Lamp0Dir.y. Lamp0Dir points
        // away from the sun; our sun_dir points toward it.
        // Actual capture draw248 cb2[3]=(1.2,.6) on the tint path.
        // Legacy recolor uses (1,0); attenuation is interpolated after VS.
        let grass_tint = tp.p[v.palette.x * 4u + 2u].w > 0.5;
        let grass_height = select(vec2<f32>(1.0, 0.0), vec2<f32>(1.2, 0.6), grass_tint);
        let grass_ao = exp2((-select(1.0, 0.0, v.palette.w == 2u) * grass_height.x + grass_height.y) * (2.2 - 1.7 * g.sun_dir.y));
        let grass_l = normalize(g.sun_dir.xyz);
        let to_cam = g.cam_pos.xyz - p;
        let cam_dist = length(to_cam);
        let grass_v = to_cam / max(cam_dist, 1e-6);
        let grass_h = normalize(grass_l + grass_v);
        let grass_nl = abs(dot(v.normal.xyz, grass_l));
        let grass_fade = 1.0 - clamp((cam_dist - (GRASS_RADIUS) + 40.0) * 0.025, 0.0, 1.0);
        let hy = clamp(grass_h.y, 0.0, 1.0);
        let hy2 = hy * hy;
        let hy4 = hy2 * hy2;
        o.grass_direct = g.sun_color.rgb * g.sun_dir.w * clamp((grass_nl + 0.9) / 1.9, 0.0, 1.0) * grass_ao;
        o.grass_view = vec4<f32>(grass_nl * 0.5 + 0.5, abs(dot(grass_h, v.normal.xyz)),
            dot(grass_v, -grass_l) * grass_fade * grass_ao,
            (hy4 * hy4) * grass_fade * grass_ao);
        // Compute averaged IBL ambient/outdoor once per blade (flat varying) instead of per fragment.
        let grass_indoor = (g.env_indoor[0].rgb + g.env_indoor[1].rgb + g.env_indoor[2].rgb
            + g.env_indoor[3].rgb + g.env_indoor[4].rgb + g.env_indoor[5].rgb) * (1.0 / 6.0);
        let grass_sky = (g.env[0].rgb + g.env[1].rgb + g.env[2].rgb
            + g.env[3].rgb + g.env[4].rgb + g.env[5].rgb) * (1.0 / 6.0);
        o.grass_ambient = g.ambient.rgb + grass_indoor;
        o.grass_outdoor = g.outdoor.rgb + grass_sky - grass_indoor;
    } else {
        o.grass_direct = vec3<f32>(0.0);
        o.grass_view = vec4<f32>(0.0);
        o.grass_ambient = vec3<f32>(0.0);
        o.grass_outdoor = vec3<f32>(0.0);
    }
    return o;
}

fn ycocg(c: vec3<f32>) -> vec3<f32> {
    return vec3<f32>((c.r + 2.0 * c.g + c.b) * 0.25, (c.r - c.b) * 0.5, (2.0 * c.g - c.r - c.b) * 0.25);
}

/// One corner's texels (SmoothCluster FS HQ reads three arrays at the
/// corner's coordinate): recoloured albedo as YCoCg, height, the normal
/// map's X / Y, roughness, metalness and the emissive mask.
struct TerrainSample {
    ycocg: vec3<f32>,
    height: f32,
    nxy: vec2<f32>,
    rough: f32,
    metal: f32,
    glow: f32,
};

fn terrain_grad_scale_fp2(fp2: f32) -> f32 {
    // Studio's terrain arrays are 512² (a 1024² pack drops its top
    // level), which is level 1 of the 1024² layer: never finer than that
    // (magnified, Studio filters its 512² level).
    // fp = sqrt(fp2) * 1024.0 < 2.0 <=> fp2 < (2.0 / 1024.0)^2 = 3.814697265625e-6.
    return select(1.0, (2.0 / 1024.0) * inverseSqrt(max(fp2, 1e-12)), fp2 < 3.814697265625e-6);
}

fn terrain_albedo_sample(uv: vec2<f32>, sdx: vec2<f32>, sdy: vec2<f32>, pal: u32, cheap: bool) -> vec4<f32> {
    let layer = i32(tp.p[pal * 4u].w);
    if (layer < 0) {
        // Without its pack (not loaded, or packs off) a material shows its
        // average albedo (the colour table's avgAlbedo), recoloured like a texel.
        return vec4<f32>(tp.p[pal * 4u + 3u].rgb, 0.5);
    }
    if (cheap) {
        return textureSampleGrad(mat_albedo, low_material_sampler, uv, layer, sdx, sdy);
    }
    return textureSampleGrad(mat_albedo, studs_sampler, uv, layer, sdx, sdy);
}

fn terrain_finish_sample(
    t: vec4<f32>,
    uv: vec2<f32>,
    sdx: vec2<f32>,
    sdy: vec2<f32>,
    pal: u32,
    cheap: bool,
    need_glow: bool,
) -> TerrainSample {
    var s: TerrainSample;
    let layer = i32(tp.p[pal * 4u].w);
    let rc = tp.p[pal * 4u + 2u];
    var su = vec4<f32>(0.5, 0.5, 1.0, 0.0);
    var aux = vec2<f32>(0.0);
    if (layer >= 0) {
        if (cheap) {
            if (rc.w > 0.5) {
                aux = textureSampleGrad(mat_emission, low_material_sampler, uv, layer, sdx, sdy).rg;
            }
        } else {
            su = textureSampleGrad(mat_surface, studs_sampler, uv, layer, sdx, sdy);
            if (rc.w > 0.5 || need_glow) {
                aux = textureSampleGrad(mat_emission, studs_sampler, uv, layer, sdx, sdy).rg;
            }
        }
    }
    // MaterialColors recolour (luma scale, chroma turn) or 2022 tint mask.
    if (rc.w > 0.5) {
        s.ycocg = ycocg(t.rgb * mix(vec3<f32>(1.0), rc.rgb, aux.y));
    } else {
        let y = ycocg(t.rgb);
        s.ycocg = vec3<f32>(y.x * rc.x, rc.y * y.y - rc.z * y.z, rc.z * y.y + rc.y * y.z);
    }
    s.height = t.a;
    s.nxy = su.rg;
    s.rough = su.b;
    s.metal = su.a;
    s.glow = aux.x;
    return s;
}

/// Decoration grass blade albedo (untextured, all 3 corners share palette.x).
fn grass_blade_albedo(pal: u32) -> vec3<f32> {
    let rc = tp.p[pal * 4u + 2u];
    if (rc.w > 0.5) {
        // Captured cb3 = square(base blade RGB * MaterialColor).
        // The blade base is the grass layer's mean albedo: built-in 2022
        // Grass's captured bytes, or a loaded MaterialService override's
        // ColorMap mean (row 3 .w = 1, viewport sync_terrain_params).
        let mean = tp.p[pal * 4u + 3u];
        let blade_base = select(vec3<f32>(194.0, 196.0, 188.0) / 255.0, mean.rgb, mean.w > 0.5);
        return blade_base * rc.rgb;
    }
    let y = ycocg(GRASS_BLADE_COLOR);
    let yc = vec3<f32>(y.x * rc.x, rc.y * y.y - rc.z * y.z, rc.z * y.y + rc.y * y.z);
    return vec3<f32>(yc.x - yc.z + yc.y, yc.x + yc.z, yc.x - yc.z - yc.y);
}

override TERRAIN_LOW: bool = false;

/// Dedicated lean fragment shader for decoration grass blades: zero dpdx/dpdy,
/// zero triplanar samplers, zero PBR register footprint for high Mali-G52 occupancy.
@fragment
fn fs_grass(in: GrassOut) -> @location(0) vec4<f32> {
    if (TERRAIN_CAPTURE_ID) {
        return vec4<f32>(0.0, 1.0, 0.0, 1.0);
    }
    if (g.perf.z > 0.5) { return vec4<f32>(0.02, 0.03, 0.02, 1.0); }
    let cheap = TERRAIN_LOW || (g.perf.w > 0.5 && g.perf.x < 1.5);
    let base = in.base;
    let cover = sun_cover();
    if (cheap) {
        let n0 = normalize(in.normal);
        let grid = light_grid_channels(in.world, n0);
        let direct = max(dot(n0, normalize(g.sun_dir.xyz)), 0.0);
        var shadow = grid.y;
        if (g.bloom.z > 0.5 && direct > 0.0) {
            let visibility = sun_shadow_map(in.world);
            shadow = select(shadow, visibility, visibility >= 0.0);
        }
        let sun = g.sun_color.rgb * g.sun_dir.w * direct * shadow;
        let light = g.ambient.rgb + g.outdoor.rgb * grid.x * sky_gain()
            + local_grid_light(in.world, n0) + sun * cover;
        var c = base * light;
        if (g.fog.z > 0.5) {
            c = mix(c, fog_rgb_at(in.world), fog_amount(length(in.world - g.cam_pos.xyz)));
        }
        return vec4<f32>(c, 1.0);
    }
    // Captured Grass VS samples at world + (0,6,0), independent of blade normal.
    let grid = light_grid_channels(in.world, vec3<f32>(0.0, 1.0, 0.0));
    let cam_dist = length(g.cam_pos.xyz - in.world);
    var grass_shadow = 1.0;
    if (g.env_spec.z > 0.5) {
        grass_shadow = sun_visibility_with_voxel(in.world, grid.y, cam_dist) * cover;
    }
    var grass_c = base * (in.grass_ambient + in.grass_outdoor * grid.x + in.grass_direct * grass_shadow);
    if (g.env_spec.z > 0.5) {
        let gx = in.grass_view.x;
        let transmission = clamp(in.grass_view.z * (gx * gx * gx), 0.0, 1.0);
        let gy = clamp(in.grass_view.y, 0.0, 1.0);
        let gy2 = gy * gy;
        let gy4 = gy2 * gy2;
        let highlight = (gy4 * gy4 * gy4) * in.grass_view.w;
        grass_c += (base * transmission + vec3<f32>(highlight * cover)) * g.sun_color.rgb * g.sun_dir.w * grass_shadow;
    }
    if (g.fog.z > 0.5) {
        grass_c = mix(grass_c, fog_rgb_at(in.world), fog_amount(cam_dist));
    }
    return vec4<f32>(grass_c, 1.0);
}

@fragment
fn fs_terrain(in: TerrainOut) -> @location(0) vec4<f32> {
    // Opt-in capture: same animated geometry, rasterizer and depth writes.
    // Red = exposed terrain, green = decoration blade (fs_grass).
    if (TERRAIN_CAPTURE_ID) {
        return vec4<f32>(1.0, 0.0, 0.0, 1.0);
    }
    // RUSTUDIO_PROBE_FLAT (see part_shade).
    if (g.perf.z > 0.5) { return vec4<f32>(0.02, 0.03, 0.02, 1.0); }
    // Compute derivatives in uniform control flow before per-triangle branches.
    let d0x = dpdx(in.uv01.xy);
    let d0y = dpdy(in.uv01.xy);
    let d1x = dpdx(in.uv01.zw);
    let d1y = dpdy(in.uv01.zw);
    let d2x = dpdx(in.uv2);
    let d2y = dpdy(in.uv2);
    let cheap = TERRAIN_LOW || (g.perf.w > 0.5 && g.perf.x < 1.5);

    let n0 = normalize(in.normal);
    // Flat per-triangle deduplication: identical (palette, axis, rnd) corners
    // share identical UVs and texels across the entire triangle.
    let same10 = in.palette.y == in.palette.x && in.axis.y == in.axis.x && in.rnd.y == in.rnd.x;
    let same20 = in.palette.z == in.palette.x && in.axis.z == in.axis.x && in.rnd.z == in.rnd.x;
    let same21 = in.palette.z == in.palette.y && in.axis.z == in.axis.y && in.rnd.z == in.rnd.y;

    // Precompute scaled derivatives once per unique corner (avoids duplicate sqrt+div).
    let fp2_0 = max(dot(d0x, d0x), dot(d0y, d0y));
    let k0 = terrain_grad_scale_fp2(fp2_0);
    let sd0x = d0x * k0;
    let sd0y = d0y * k0;
    var sd1x = sd0x;
    var sd1y = sd0y;
    if (!same10) {
        let k1 = terrain_grad_scale_fp2(max(dot(d1x, d1x), dot(d1y, d1y)));
        sd1x = d1x * k1;
        sd1y = d1y * k1;
    }
    var sd2x = sd0x;
    var sd2y = sd0y;
    if (!same20) {
        if (same21) {
            sd2x = sd1x;
            sd2y = sd1y;
        } else {
            let k2 = terrain_grad_scale_fp2(max(dot(d2x, d2x), dot(d2y, d2y)));
            sd2x = d2x * k2;
            sd2y = d2y * k2;
        }
    }

    // The low terrain variant blends authored albedo using the triangulated
    // weights, and lights the geometric normal with the same grids as parts.
    if (cheap) {
        var yc = vec3<f32>(0.0);
        if (same10 && same20) {
            let t0 = terrain_albedo_sample(in.uv01.xy, sd0x, sd0y, in.palette.x, true);
            yc = terrain_finish_sample(t0, in.uv01.xy, sd0x, sd0y, in.palette.x, true, false).ycocg;
        } else {
            var wsum = 0.0;
            var s0_yc = vec3<f32>(0.0);
            var has0 = false;
            var s1_yc = vec3<f32>(0.0);
            var has1 = false;
            if (in.bary.x > 0.004 || (same10 && in.bary.y > 0.004) || (same20 && in.bary.z > 0.004)) {
                let t0 = terrain_albedo_sample(in.uv01.xy, sd0x, sd0y, in.palette.x, true);
                s0_yc = terrain_finish_sample(t0, in.uv01.xy, sd0x, sd0y, in.palette.x, true, false).ycocg;
                has0 = true;
            }
            if (in.bary.x > 0.004) {
                yc += s0_yc * in.bary.x;
                wsum += in.bary.x;
            }
            if (in.bary.y > 0.004) {
                if (same10 && has0) {
                    s1_yc = s0_yc;
                } else {
                    let t1 = terrain_albedo_sample(in.uv01.zw, sd1x, sd1y, in.palette.y, true);
                    s1_yc = terrain_finish_sample(t1, in.uv01.zw, sd1x, sd1y, in.palette.y, true, false).ycocg;
                }
                has1 = true;
                yc += s1_yc * in.bary.y;
                wsum += in.bary.y;
            }
            if (in.bary.z > 0.004) {
                var s2_yc: vec3<f32>;
                if (same20 && has0) {
                    s2_yc = s0_yc;
                } else if (same21 && has1) {
                    s2_yc = s1_yc;
                } else {
                    let t2 = terrain_albedo_sample(in.uv2, sd2x, sd2y, in.palette.z, true);
                    s2_yc = terrain_finish_sample(t2, in.uv2, sd2x, sd2y, in.palette.z, true, false).ycocg;
                }
                yc += s2_yc * in.bary.z;
                wsum += in.bary.z;
            }
            yc = yc / max(wsum, 1e-4);
        }
        let albedo = vec3<f32>(yc.x - yc.z + yc.y, yc.x + yc.z, yc.x - yc.z - yc.y);
        let grid = light_grid_channels(in.world, n0);
        let direct = max(dot(n0, normalize(g.sun_dir.xyz)), 0.0);
        var shadow = grid.y;
        if (g.bloom.z > 0.5 && direct > 0.0) {
            let visibility = sun_shadow_map(in.world);
            shadow = select(shadow, visibility, visibility >= 0.0);
        }
        let sun = g.sun_color.rgb * g.sun_dir.w * direct * shadow;
        let light = g.ambient.rgb + g.outdoor.rgb * grid.x * sky_gain()
            + local_grid_light(in.world, n0) + sun * sun_cover();
        var c = albedo * albedo * light;
        if (g.fog.z > 0.5) {
            c = mix(c, fog_rgb_at(in.world), fog_amount(length(in.world - g.cam_pos.xyz)));
        }
        return vec4<f32>(c, 1.0);
    }

    // Phase 1 (FS HQ): fetch only albedo+height for unique corners to compute
    // height-sharpened blend weights before sampling surface/emission maps.
    let t0 = terrain_albedo_sample(in.uv01.xy, sd0x, sd0y, in.palette.x, false);
    var t1 = t0;
    if (!same10) {
        t1 = terrain_albedo_sample(in.uv01.zw, sd1x, sd1y, in.palette.y, false);
    }
    var t2 = t0;
    if (!same20) {
        if (same21) {
            t2 = t1;
        } else {
            t2 = terrain_albedo_sample(in.uv2, sd2x, sd2y, in.palette.z, false);
        }
    }
    // Height blend (FS HQ): each corner's height remapped and weighted by its
    // barycentric; the highest wins over a softness of bary · sharpness; back
    // to plain barycentrics as the texture gets small on screen.
    let b0 = tp.p[in.palette.x * 4u + 1u];
    let b1 = tp.p[in.palette.y * 4u + 1u];
    let b2 = tp.p[in.palette.z * 4u + 1u];
    let h = in.bary * vec3<f32>(
        clamp(t0.a * b0.x + b0.y, 0.0, 1.0),
        clamp(t1.a * b1.x + b1.y, 0.0, 1.0),
        clamp(t2.a * b2.x + b2.y, 0.0, 1.0),
    );
    let soft = max(dot(in.bary, vec3<f32>(b0.z, b1.z, b2.z)), 1e-4);
    var w = clamp((h - vec3<f32>(max(h.y, h.z), max(h.x, h.z), max(h.x, h.y)) + 0.5 * soft) / soft,
        vec3<f32>(0.0), vec3<f32>(1.0));
    w = w / max(w.x + w.y + w.z, 1e-4);
    let far = clamp(sqrt(fp2_0) * 7.0, 0.0, 1.0);
    w = mix(w, in.bary, far);

    // Emission (FS HQ: Σ bary × the material's emissive strength (tint
    // white), × the blended mask).
    let glow_k = dot(in.bary, vec3<f32>(b0.w, b1.w, b2.w));
    let need_glow = glow_k > 0.0;

    // Phase 2: fetch surface + emission only for unique active corners (w > 0.004).
    var yc = vec3<f32>(0.0);
    var nxy_acc = vec2<f32>(0.0);
    var rough_acc = 0.0;
    var metal = 0.0;
    var glow_acc = 0.0;
    if (same10 && same20) {
        let s0 = terrain_finish_sample(t0, in.uv01.xy, sd0x, sd0y, in.palette.x, false, need_glow);
        yc = s0.ycocg;
        nxy_acc = s0.nxy;
        rough_acc = s0.rough;
        metal = s0.metal;
        glow_acc = s0.glow;
    } else {
        var w_eff = vec3<f32>(
            select(0.0, w.x, w.x > 0.004),
            select(0.0, w.y, w.y > 0.004),
            select(0.0, w.z, w.z > 0.004),
        );
        w_eff = w_eff / max(w_eff.x + w_eff.y + w_eff.z, 1e-4);
        var s0: TerrainSample;
        var has0 = false;
        var s1: TerrainSample;
        var has1 = false;
        if (w_eff.x > 0.0 || (same10 && w_eff.y > 0.0) || (same20 && w_eff.z > 0.0)) {
            s0 = terrain_finish_sample(t0, in.uv01.xy, sd0x, sd0y, in.palette.x, false, need_glow);
            has0 = true;
        }
        if (w_eff.x > 0.0) {
            yc += s0.ycocg * w_eff.x;
            nxy_acc += s0.nxy * w_eff.x;
            rough_acc += s0.rough * w_eff.x;
            metal += s0.metal * w_eff.x;
            glow_acc += s0.glow * w_eff.x;
        }
        if (w_eff.y > 0.0 || (same21 && w_eff.z > 0.0)) {
            if (same10 && has0) {
                s1 = s0;
            } else {
                s1 = terrain_finish_sample(t1, in.uv01.zw, sd1x, sd1y, in.palette.y, false, need_glow);
            }
            has1 = true;
        }
        if (w_eff.y > 0.0) {
            yc += s1.ycocg * w_eff.y;
            nxy_acc += s1.nxy * w_eff.y;
            rough_acc += s1.rough * w_eff.y;
            metal += s1.metal * w_eff.y;
            glow_acc += s1.glow * w_eff.y;
        }
        if (w_eff.z > 0.0) {
            var s2: TerrainSample;
            if (same20 && has0) {
                s2 = s0;
            } else if (same21 && has1) {
                s2 = s1;
            } else {
                s2 = terrain_finish_sample(t2, in.uv2, sd2x, sd2y, in.palette.z, false, need_glow);
            }
            yc += s2.ycocg * w_eff.z;
            nxy_acc += s2.nxy * w_eff.z;
            rough_acc += s2.rough * w_eff.z;
            metal += s2.metal * w_eff.z;
            glow_acc += s2.glow * w_eff.z;
        }
    }

    // Albedo: the corners' YCoCg texels blended, then R = Y − Cg + Co,
    // G = Y + Cg, B = Y − Cg − Co, unclamped (squared below).
    let albedo = vec3<f32>(yc.x - yc.z + yc.y, yc.x + yc.z, yc.x - yc.z - yc.y);
    // Normal (FS HQ): the corners' normal texels blended, the bump
    // strengthened by 1/|w| (blending flattens it), in Studio's fixed frame:
    // tangent (N.z, 0, −N.x) and bitangent (0, 1, 0) for corners on axes
    // 0–7 (the XZ plane), (−N.y, N.x, 0) and (0, −N.z, N.y) for axes 8–17
    // (up and down), blended by the weights.
    let nt = nxy_acc * 2.0 - vec2<f32>(1.0);
    let nz = sqrt(clamp(1.0 - dot(nt, nt), 0.0, 1.0));
    let nb = normalize((vec3<f32>(nt, nz) - vec3<f32>(0.0, 0.0, 1.0)) * inverseSqrt(max(dot(w, w), 1e-4)) + vec3<f32>(0.0, 0.0, 1.0));
    let edge = select(
        dot(vec3<f32>(vec3<u32>(in.axis.x, in.axis.y, in.axis.z) > vec3<u32>(7u)), w),
        select(0.0, 1.0, in.axis.x > 7u),
        same10 && same20,
    );
    let tan = mix(vec3<f32>(n0.z, 0.0, -n0.x), vec3<f32>(-n0.y, n0.x, 0.0), edge);
    let bit = mix(vec3<f32>(0.0, 1.0, 0.0), vec3<f32>(0.0, -n0.z, n0.y), edge);
    let n = normalize(tan * nb.x + bit * nb.y + n0 * nb.z);
    let rough = 0.089 + 0.911 * rough_acc;
    let glow = vec3<f32>(glow_k * glow_acc);
    let base = albedo * albedo;

    let l = normalize(g.sun_dir.xyz);
    let ndl = max(dot(n, l), 0.0);
    let to_cam = g.cam_pos.xyz - in.world;
    let cam_dist = length(to_cam);
    let v = to_cam / max(cam_dist, 1e-6);
    // Single 3D lightgrid fetch gives both skylight (.x) and voxel sun (.y).
    let grid = light_grid_channels(in.world, n0);
    let sv = grid.x;
    let cover = sun_cover();
    // Bound terrain FS event271 _1136: world - Lamp0Dir * bits981668463
    // before both cascade selection and matrix lookup.
    var shadow = 1.0;
    if (ndl > 0.0) {
        shadow = sun_visibility_with_voxel(
            in.world + g.sun_dir.xyz * bitcast<f32>(981668463u),
            grid.y,
            cam_dist,
        ) * cover;
    }
    // FS HQ blends dielectric F0 with the squared albedo by metalness.
    // Apply the environment BRDF (PrecomputedBRDF at roughness,
    // N·V), the sun's Schlick Fresnel at L·H; both take their share from the
    // diffuse light, scaled by EnvironmentSpecularScale (fading with distance).
    let fade = clamp(1.0 - cam_dist * ENV_SPEC_FADE, 0.0, 1.0);
    let sS = select(0.0, g.sky_grad[1].w * fade, g.env_spec.z > 0.5);
    let f0 = mix(vec3<f32>(0.04), base, metal);
    var fe = vec3<f32>(0.0);
    if (sS > 0.0) {
        let nv = max(dot(n, v), 1e-4);
        let ab = brdf_ab(rough, nv);
        fe = (f0 * ab.x + ab.y) / max(ab.x + ab.y, 1e-4);
    }
    let hv = normalize(v + l);
    let vh = dot(l, hv);
    let omvh = 1.0 - clamp(vh, 0.0, 1.0);
    let omvh2 = omvh * omvh;
    let e5 = omvh2 * omvh2 * omvh;
    let fr = e5 + f0 * (1.0 - e5);
    let sky_diffuse = (1.0 - fe * sS) * env_cube(n, sv);
    let sun_diffuse = (1.0 - fr * sS) * g.sun_color.rgb * g.sun_dir.w * ndl * shadow;
    var light = (sky_diffuse + sun_diffuse) * (1.0 - metal)
        + g.ambient.rgb + g.outdoor.rgb * sv * sky_gain() + glow;
    // The legacy terrain path lights back faces with Lamp1. The
    // Realistic SmoothCluster fragment pass only reads Lamp0.
    if (g.sun_color.w > 0.5) {
        light += g.lamp1.rgb * max(-dot(n, l), 0.0);
    }
    light += local_lights(in.world, select(n, n0, g.sun_color.w > 0.5));
    var c = base * light;
    // Sun highlight: GGX (a = roughness⁴), and the prefiltered environment
    // along the reflection at mip roughness × 5.
    if (ndl > 0.0 && fade > 0.0) {
        let r2 = rough * rough;
        let a2 = r2 * r2;
        let nh = max(dot(n, hv), 0.001);
        let dd = nh * nh * (a2 - 1.0) + 1.0;
        let spec = fr * (a2 + a2 * a2) / (dd * dd * (vh * 3.0 + 0.5) * (nh * 0.75 + 0.25));
        let spec_cover = cover * select(cover, 1.0, g.sun_color.w > 0.5);
        c += g.sun_color.rgb * g.sun_dir.w * spec * ndl * shadow * fade * spec_cover;
    }
    if (sS > 0.0) {
        c += env_reflect(reflect(-v, n), rough, sv, false) * fe * sS;
    }
    if (g.fog.z > 0.5) {
        let f = fog_amount(cam_dist);
        c = mix(c, fog_rgb_at(in.world), f);
    }
    if (g.sky_rot.z > 3.5) {
        // RUSTUDIO_SHADE_DEBUG=skylight: the sky a point sees.
        c = vec3<f32>(sv);
    }
    return vec4<f32>(c, 1.0);
}

struct SunPass {
    vp: mat4x4<f32>,
    rect: vec4<f32>,
    hw: array<vec4<f32>, 3>,
    vw: array<vec4<f32>, 2>,
    vo: vec4<f32>,
    // The cascade's sphere centre (sun_shadow.rs PassRaw.centre).
    centre: vec4<f32>,
};
@group(1) @binding(0) var<uniform> sunp: SunPass;

struct TerrainShadowOut {
    @builtin(position) clip: vec4<f32>,
};

struct TerrainSolidShadowIn {
    @location(0) pos: vec3<f32>,
};

@vertex
fn vs_terrain_solid_shadow(v: TerrainSolidShadowIn) -> TerrainShadowOut {
    var o: TerrainShadowOut;
    o.clip = sunp.vp * vec4<f32>(v.pos, 1.0);
    o.clip.z = max(o.clip.z, 0.0);
    return o;
}

@vertex
fn vs_terrain_shadow(v: TerrainIn) -> TerrainShadowOut {
    var o: TerrainShadowOut;
    o.clip = sunp.vp * vec4<f32>(grass_position_from(v, false, sunp.centre.xyz), 1.0);
    o.clip.z = max(o.clip.z, 0.0);
    return o;
}

// ------------------------------------------------------------- shadows

// One cascade of the sun's shadow (sun_shadow.rs): depth along the light,
// casters nearer the sun than the cascade's box flattened onto its near
// plane (Studio's Pass_CastShadowsPancaked).

struct ShadowOut {
    @builtin(position) clip: vec4<f32>,
};

struct ShadowCutoutOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) alpha: f32,
};

@vertex
fn vs_shadow(v: PartIn) -> ShadowOut {
    var o: ShadowOut;
    o.clip = sunp.vp * vec4<f32>(part_world(v), 1.0);
    o.clip.z = max(o.clip.z, 0.0);
    // CastShadow false (render.rs NO_SHADOW_BIT): outside the clip box,
    // so the part casts nothing.
    if (((u32(v.extra.y + 0.5) >> 19u) & 1u) == 1u) {
        o.clip = vec4<f32>(2.0, 2.0, 2.0, 1.0);
    }
    return o;
}

@vertex
fn vs_shadow_cutout(v: PartIn) -> ShadowCutoutOut {
    var o: ShadowCutoutOut;
    o.clip = sunp.vp * vec4<f32>(part_world(v), 1.0);
    o.clip.z = max(o.clip.z, 0.0);
    o.uv = v.uv * v.uvt.xy + select(v.uvt.zw, vec2<f32>(0.0), v.uvt.w < 0.0);
    o.alpha = select(1.0, -v.vcol.a - 1.0, v.vcol.a < -0.5);
    if (((u32(v.extra.y + 0.5) >> 19u) & 1u) == 1u) {
        o.clip = vec4<f32>(2.0, 2.0, 2.0, 1.0);
    }
    return o;
}

@fragment
fn fs_shadow_cutout(i: ShadowCutoutOut) {
    // Studio DefaultSurfaceAppearanceDitheredDepthFS: discard below 0.5 alpha.
    if (textureSample(shadow_tex, shadow_tex_sampler, i.uv).a * i.alpha < 0.5) {
        discard;
    }
}

// ---------------------------------------------------------------- lines

struct LineIn {
    @location(0) pos: vec3<f32>,
    @location(1) color: vec4<f32>,
};

struct LineOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) color: vec4<f32>,
    @location(1) world: vec3<f32>,
};

@vertex
fn vs_line(v: LineIn) -> LineOut {
    var o: LineOut;
    o.clip = g.view_proj * vec4<f32>(v.pos, 1.0);
    o.color = v.color;
    o.world = v.pos;
    return o;
}

struct LineFrag {
    @location(0) color: vec4<f32>,
    @builtin(frag_depth) depth: f32,
};

// Flags in the vertex alpha (viewport.rs): a ≥ 2 = no distance fade (a
// WireframeHandleAdornment), a ≥ 4 = always on top (drawn at the nearest
// depth, reverse-Z 1.0).
@fragment
fn fs_line(in: LineOut) -> LineFrag {
    var o: LineFrag;
    var a = in.color.a;
    o.depth = in.clip.z;
    var fade = 1.0;
    if (a >= 3.5) {
        a = a - 4.0;
        o.depth = 1.0;
    } else if (a >= 1.5) {
        a = a - 2.0;
    } else {
        let d = length(in.world - g.cam_pos.xyz);
        fade = 1.0 - clamp((d - 80.0) / 260.0, 0.0, 1.0);
    }
    o.color = vec4<f32>(sq(in.color.rgb), a * fade);
    return o;
}

// ------------------------------------------------------- final image

@group(1) @binding(0) var hdr_tex: texture_2d<f32>;
@group(1) @binding(1) var hdr_sampler: sampler;

struct PostOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_post(@builtin(vertex_index) i: u32) -> PostOut {
    let x = f32(i32(i & 1u) * 4 - 1);
    let y = f32(i32(i >> 1u) * 4 - 1);
    var o: PostOut;
    o.pos = vec4<f32>(x, y, 0.5, 1.0);
    o.uv = vec2<f32>(x * 0.5 + 0.5, 0.5 - y * 0.5);
    return o;
}

// Studio DownSampleGjoelLinearFS -> DownSampleGjoelMipFS -> UpSampleTentFS.
// CPU size/resolution level selection: Studio.
@group(1) @binding(2) var bloom_tex: texture_2d<f32>;

fn bloom_source(hdr: vec3<f32>) -> vec3<f32> {
    // Studio's encoded scene target clamps sqrt(linear * 0.25) to
    // [0, 1] (DefaultUnifiedNeonFS.1); bloom decodes it as 4 * rgb².
    // Our floating-point scene target needs the equivalent range limit.
    let c = clamp(hdr, vec3<f32>(0.0), vec3<f32>(4.0));
    let m = max(c.r, max(c.g, c.b));
    if (m <= g.bloom.x) {
        return vec3<f32>(0.0);
    }
    // DownSampleGjoelLinearFS retains the linear channel ratios when
    // extracting the amount over threshold; taking another square root
    // here washed the recovered Neon emission toward white.
    return (c / (m + 0.001)) * (m - g.bloom.x);
}

// Filter the encoded scene, then decode, as Studio's UNORM scene target does.
fn bloom_scene_sample(uv: vec2<f32>) -> vec3<f32> {
    let dim = vec2<i32>(textureDimensions(hdr_tex));
    let p = uv * vec2<f32>(dim) - vec2<f32>(0.5);
    let base = vec2<i32>(floor(p));
    let f = fract(p);
    var taps: array<vec3<f32>,4>;
    for(var i=0;i<4;i++) {
        let q = clamp(base+vec2<i32>(i&1,i>>1),vec2<i32>(0),dim-vec2<i32>(1));
        taps[i] = sqrt(clamp(textureLoad(hdr_tex,q,0).rgb*g.params.y*0.25,vec3<f32>(0.0),vec3<f32>(1.0)));
    }
    let encoded = mix(mix(taps[0],taps[1],f.x),mix(taps[2],taps[3],f.x),f.y);
    return 4.0*encoded*encoded;
}

// DownSampleGjoel8UVVS + DownSampleGjoelLinearFS: nine bilinear
// samples are decoded and averaged BEFORE thresholding. The source is the
// encoded pre-tone scene (4 * rgb²), represented here directly as linear HDR.
@fragment
fn fs_bloom_bright(in: PostOut) -> @location(0) vec4<f32> {
    let texel = 1.0 / vec2<f32>(textureDimensions(hdr_tex));
    let offsets = array<vec2<f32>, 9>(
        vec2<f32>(0.0), vec2<f32>(0.75, 0.0), vec2<f32>(-0.75, 0.0),
        vec2<f32>(0.0, 0.75), vec2<f32>(0.0, -0.75),
        vec2<f32>(0.70512277, 0.70512277), vec2<f32>(-0.70512277, -0.70512277),
        vec2<f32>(0.70512277, -0.70512277), vec2<f32>(-0.70512277, 0.70512277));
    var scene = vec3<f32>(0.0);
    for (var k = 0; k < 9; k++) {
        // (offsets in the half-resolution target's texels: CB1[0].zw)
        let uv = clamp(in.uv + offsets[k] * texel * 2.0, texel * 0.5, vec2<f32>(1.0) - texel * 0.5);
        scene += bloom_scene_sample(uv);
    }
    return vec4<f32>(bloom_source(scene / 9.0), 1.0);
}

// Linear pyramid levels use the same nine-tap pattern without decode or threshold.
// Every pyramid pass offsets its taps in its render TARGET's texels
// (CB1[0].zw is the target's 1/size: DownSampleGjoel8UVVS ±0.75, UpSampleTentFS
// ±2), i.e. ±1.5 source texels down and ±1 source texel up. Read as source
// texels the glow came out twice as wide per level; in the target's it matches
// Studio's capture of corpus/bloom.rbxlx (863x675) within 3 levels at every
// distance (4-stud ball +12 px: 73 vs 71, +16: 33 vs 32).

@fragment fn fs_bloom_down(in: PostOut) -> @location(0) vec4<f32> {
    let t = 1.0 / vec2<f32>(textureDimensions(hdr_tex));
    var c = textureSampleLevel(hdr_tex, hdr_sampler, in.uv, 0.0).rgb;
    if (TERRAIN_CAPTURE_ID) { return vec4<f32>(c, 1.0); }
    let offsets = array<vec2<f32>,8>(vec2<f32>(0.75,0.0),vec2<f32>(-0.75,0.0),vec2<f32>(0.0,0.75),vec2<f32>(0.0,-0.75),vec2<f32>(0.70512277),vec2<f32>(-0.70512277),vec2<f32>(0.70512277,-0.70512277),vec2<f32>(-0.70512277,0.70512277));
    for(var i=0;i<8;i++){ c += textureSampleLevel(hdr_tex,hdr_sampler,clamp(in.uv+offsets[i]*t*2.0,t*0.5,vec2<f32>(1.0)-t*0.5),0.0).rgb; }
    return vec4<f32>(c/9.0,1.0);
}
@fragment fn fs_bloom_up(in: PostOut) -> @location(0) vec4<f32> {
    let full = vec2<f32>(textureDimensions(bloom_tex));
    let dim = vec2<f32>(textureDimensions(hdr_tex));
    let lod = min(5.999,3.0+max(-1.0,log2(sqrt(full.x*full.y/2073600.0))+max(0.0,log2(g.bloom.y/7.0))));
    let level = round(log2(full.x/dim.x));
    let weight = select(1.0,fract(lod),level >= floor(lod)-0.1);
    let t = 1.0 / dim;
    var c = vec3<f32>(0.0);
    for(var y=-1;y<=1;y++){for(var x=-1;x<=1;x++){
        let w = select(1.0,2.0,x==0)*select(1.0,2.0,y==0);
        let uv = clamp(in.uv+vec2<f32>(f32(x),f32(y))*t,0.5/dim,vec2<f32>(1.0)-0.5/dim);
        c += textureSampleLevel(hdr_tex,hdr_sampler,uv,0.0).rgb*w;
    }}
    return vec4<f32>(c*(weight/16.0),1.0);
}

// Studio BokehFarCoCFS: 45 taps on four rings, radius 0.014 *
// intensity * CoC squared, aspect corrected; reject foreground taps.
const DOF_DISK: array<vec2<f32>, 45> = array<vec2<f32>, 45>(
vec2<f32>(0.22490672767162322998046875, 0.16340430080890655517578125),
    vec2<f32>(-0.085906721651554107666015625, 0.2643937170505523681640625),
    vec2<f32>(-0.27799999713897705078125, 3.4044057403885696227487100973264e-17),
    vec2<f32>(-0.085906721651554107666015625, -0.2643937170505523681640625),
    vec2<f32>(0.22490672767162322998046875, -0.16340430080890655517578125),
    vec2<f32>(0.540000021457672119140625, 0.0),
    vec2<f32>(0.436869204044342041015625, 0.3174040615558624267578125),
    vec2<f32>(0.16686917841434478759765625, 0.5135705471038818359375),
    vec2<f32>(-0.16686917841434478759765625, 0.5135705471038818359375),
    vec2<f32>(-0.436869204044342041015625, 0.3174040615558624267578125),
    vec2<f32>(-0.540000021457672119140625, 6.6128748929759884316731399778178e-17),
    vec2<f32>(-0.436869204044342041015625, -0.3174040615558624267578125),
    vec2<f32>(-0.16686917841434478759765625, -0.5135705471038818359375),
    vec2<f32>(0.16686917841434478759765625, -0.5135705471038818359375),
    vec2<f32>(0.436869204044342041015625, -0.3174040615558624267578125),
    vec2<f32>(0.7651021480560302734375, 0.18858073651790618896484375),
    vec2<f32>(0.58982646465301513671875, 0.522540628910064697265625),
    vec2<f32>(0.279428660869598388671875, 0.7367928028106689453125),
    vec2<f32>(-0.094982899725437164306640625, 0.78225457668304443359375),
    vec2<f32>(-0.4476350247859954833984375, 0.64851129055023193359375),
    vec2<f32>(-0.6977393627166748046875, 0.3662018477916717529296875),
    vec2<f32>(-0.78799998760223388671875, 4.4644126152591019802973182351025e-16),
    vec2<f32>(-0.6977393627166748046875, -0.3662018477916717529296875),
    vec2<f32>(-0.4476350247859954833984375, -0.64851129055023193359375),
    vec2<f32>(-0.094982899725437164306640625, -0.78225457668304443359375),
    vec2<f32>(0.279428660869598388671875, -0.7367928028106689453125),
    vec2<f32>(0.58982646465301513671875, -0.522540628910064697265625),
    vec2<f32>(0.7651021480560302734375, -0.18858073651790618896484375),
    vec2<f32>(1.0, 0.0),
    vec2<f32>(0.93247222900390625, 0.3612416684627532958984375),
    vec2<f32>(0.73900890350341796875, 0.673695623874664306640625),
    vec2<f32>(0.4457383453845977783203125, 0.8951632976531982421875),
    vec2<f32>(0.09226836264133453369140625, 0.995734155178070068359375),
    vec2<f32>(-0.273662984371185302734375, 0.961825668811798095703125),
    vec2<f32>(-0.602634608745574951171875, 0.798017203807830810546875),
    vec2<f32>(-0.850217163562774658203125, 0.52643215656280517578125),
    vec2<f32>(-0.9829730987548828125, 0.18374951183795928955078125),
    vec2<f32>(-0.9829730987548828125, -0.18374951183795928955078125),
    vec2<f32>(-0.850217163562774658203125, -0.52643215656280517578125),
    vec2<f32>(-0.602634608745574951171875, -0.798017203807830810546875),
    vec2<f32>(-0.273662984371185302734375, -0.961825668811798095703125),
    vec2<f32>(0.09226836264133453369140625, -0.995734155178070068359375),
    vec2<f32>(0.4457383453845977783203125, -0.8951632976531982421875),
    vec2<f32>(0.73900890350341796875, -0.673695623874664306640625),
    vec2<f32>(0.93247222900390625, -0.3612416684627532958984375));
const DOF_CHEAP_DISK: array<vec2<f32>, 27> = array<vec2<f32>, 27>(
    vec2<f32>(0.5400000215, 0),
    vec2<f32>(0.436869204, 0.3174040616),
    vec2<f32>(0.1668691784, 0.5135705471),
    vec2<f32>(-0.1668691784, 0.5135705471),
    vec2<f32>(-0.436869204, 0.3174040616),
    vec2<f32>(-0.5400000215, 6.612874893e-17),
    vec2<f32>(-0.436869204, -0.3174040616),
    vec2<f32>(-0.1668691784, -0.5135705471),
    vec2<f32>(0.1668691784, -0.5135705471),
    vec2<f32>(0.436869204, -0.3174040616),
    vec2<f32>(1, 0),
    vec2<f32>(0.932472229, 0.3612416685),
    vec2<f32>(0.7390089035, 0.6736956239),
    vec2<f32>(0.4457383454, 0.8951632977),
    vec2<f32>(0.09226836264, 0.9957341552),
    vec2<f32>(-0.2736629844, 0.9618256688),
    vec2<f32>(-0.6026346087, 0.7980172038),
    vec2<f32>(-0.8502171636, 0.5264321566),
    vec2<f32>(-0.9829730988, 0.1837495118),
    vec2<f32>(-0.9829730988, -0.1837495118),
    vec2<f32>(-0.8502171636, -0.5264321566),
    vec2<f32>(-0.6026346087, -0.7980172038),
    vec2<f32>(-0.2736629844, -0.9618256688),
    vec2<f32>(0.09226836264, -0.9957341552),
    vec2<f32>(0.4457383454, -0.8951632977),
    vec2<f32>(0.7390089035, -0.6736956239),
    vec2<f32>(0.932472229, -0.3612416685)
);
fn dof_coc(uv: vec2<f32>) -> f32 {
    let d = fx_distance(uv);
    let far = clamp((d - g.dof.x - g.dof.y - 0.5) / d, 0.0, 1.0);
    let near = clamp((g.dof.x - g.dof.y + 0.5 - d) / d, 0.0, 1.0);
    // Preserve which side of focus produced the CoC through the half-size pass.
    // BokehFarCoCFS uses its far radius parameter, independently of near.
    return select(select(0.0, far, g.dof.w > 0.0), -near, near > 0.0 && g.dof.z > 0.0);
}
@fragment fn fs_dof_h(in: PostOut) -> @location(0) vec4<f32> {
    // DOFFullscreenFarFieldCoCFS decodes scene RGB squared times exposure.
    // The renderer stores that radiance directly in its floating-point target.
    let c = textureSampleLevel(hdr_tex, hdr_sampler, in.uv, 0.0).rgb;
    return vec4<f32>(c, dof_coc(in.uv));
}
// Native CPU writer Studio: reduction footprint
// is the fraction removed along each axis, normalized by full viewport width.
fn near_reduction_params() -> vec2<f32> {
    let full = vec2<f32>(textureDimensions(fx_depth_ms));
    let quarter = max(floor((full + (full % 2.0)) / 4.0), vec2<f32>(1.0));
    return vec2<f32>(2.0 * (full.x - quarter.x), full.x - quarter.y) / full.x;
}
// The shared far prepare stores squared color. Undo it at texel centers
// before linear filtering, then square the filtered color as native H4 does.
fn near_color(uv: vec2<f32>) -> vec3<f32> {
    let size = vec2<i32>(textureDimensions(hdr_tex));
    let p = uv * vec2<f32>(size) - 0.5;
    let b = vec2<i32>(floor(p)); let f = fract(p);
    let hi = size - vec2<i32>(1);
    let a = sqrt(max(textureLoad(hdr_tex,clamp(b,vec2<i32>(0),hi),0).rgb,vec3<f32>(0)));
    let c = sqrt(max(textureLoad(hdr_tex,clamp(b+vec2<i32>(1,0),vec2<i32>(0),hi),0).rgb,vec3<f32>(0)));
    let d = sqrt(max(textureLoad(hdr_tex,clamp(b+vec2<i32>(0,1),vec2<i32>(0),hi),0).rgb,vec3<f32>(0)));
    let e = sqrt(max(textureLoad(hdr_tex,clamp(b+vec2<i32>(1,1),vec2<i32>(0),hi),0).rgb,vec3<f32>(0)));
    return mix(mix(a,c,f.x),mix(d,e,f.x),f.y);
}
@fragment fn fs_near_h(in: PostOut) -> @location(0) vec4<f32> {
    let full = vec2<f32>(textureDimensions(fx_depth_ms));
    let quarter_width = max(floor((full.x + (full.x % 2.0)) / 4.0), 1.0);
    let dx = near_reduction_params().x / quarter_width;
    let uv_max = vec2<f32>(1.0) - 0.5 / vec2<f32>(quarter_width, full.y);
    var color = vec3<f32>(0.0); var coc = 0.0;
    for (var i=0; i<4; i++) {
        let uv = min(in.uv + vec2<f32>((f32(i)-1.5)*dx,0.0), uv_max);
        let c = near_color(uv);
        let d = fx_distance(uv);
        color += c*c * 0.25;
        coc = max(coc, clamp((g.dof.x-g.dof.y+0.5-d)/d,0.0,1.0));
    }
    return vec4<f32>(color,coc);
}
@fragment fn fs_near_v(in: PostOut) -> @location(0) vec4<f32> {
    let full = vec2<f32>(textureDimensions(fx_depth_ms));
    let quarter = max(floor((full + (full % 2.0)) / 4.0), vec2<f32>(1.0));
    let dy = near_reduction_params().y / quarter.y;
    let uv_max = vec2<f32>(1.0) - 0.5 / vec2<f32>(quarter.x, full.y);
    let a = textureSampleLevel(hdr_tex,hdr_sampler,min(in.uv+vec2<f32>(0.0,0.5*dy),uv_max),0.0);
    let b = textureSampleLevel(hdr_tex,hdr_sampler,min(in.uv-vec2<f32>(0.0,0.5*dy),uv_max),0.0);
    return vec4<f32>((a.rgb+b.rgb)*0.5,max(a.a,b.a));
}
@fragment fn fs_near_mask0(in: PostOut) -> @location(0) vec4<f32> {
    let step = vec2<f32>(1.0,0.0) / vec2<f32>(textureDimensions(hdr_tex)) * near_reduction_params().x;
    let a = textureSampleLevel(hdr_tex,hdr_sampler,in.uv,0.0).a;
    let b = textureSampleLevel(hdr_tex,hdr_sampler,in.uv+step,0.0).a;
    let c = textureSampleLevel(hdr_tex,hdr_sampler,in.uv+2.0*step,0.0).a;
    let d = textureSampleLevel(hdr_tex,hdr_sampler,in.uv-step,0.0).a;
    let e = textureSampleLevel(hdr_tex,hdr_sampler,in.uv-2.0*step,0.0).a;
    return vec4<f32>(max(a,max(max(b,c),max(d,e))));
}
@fragment fn fs_near_mask1(in: PostOut) -> @location(0) vec4<f32> {
    let step = vec2<f32>(0.0,1.0) / vec2<f32>(textureDimensions(hdr_tex)) * near_reduction_params().y;
    let a = textureSampleLevel(hdr_tex,hdr_sampler,in.uv,0.0).r;
    let b = textureSampleLevel(hdr_tex,hdr_sampler,in.uv+step,0.0).r;
    let c = textureSampleLevel(hdr_tex,hdr_sampler,in.uv+2.0*step,0.0).r;
    let d = textureSampleLevel(hdr_tex,hdr_sampler,in.uv-step,0.0).r;
    let e = textureSampleLevel(hdr_tex,hdr_sampler,in.uv-2.0*step,0.0).r;
    return vec4<f32>(max(a,max(max(b,c),max(d,e))));
}
@fragment fn fs_near_mask2(in: PostOut) -> @location(0) vec4<f32> {
    let step = vec2<f32>(1.0,0.0) / vec2<f32>(textureDimensions(hdr_tex)) * g.dof.z;
    let a = textureSampleLevel(hdr_tex,hdr_sampler,in.uv,0.0).r;
    let b = textureSampleLevel(hdr_tex,hdr_sampler,in.uv+step,0.0).r;
    let c = textureSampleLevel(hdr_tex,hdr_sampler,in.uv+2.0*step,0.0).r;
    let d = textureSampleLevel(hdr_tex,hdr_sampler,in.uv-step,0.0).r;
    let e = textureSampleLevel(hdr_tex,hdr_sampler,in.uv-2.0*step,0.0).r;
    return vec4<f32>(max(a,max(max(b,c),max(d,e))));
}
@fragment fn fs_near_mask3(in: PostOut) -> @location(0) vec4<f32> {
    let step = vec2<f32>(0.0,1.0) / vec2<f32>(textureDimensions(hdr_tex)) * g.dof.z;
    let a = textureSampleLevel(hdr_tex,hdr_sampler,in.uv,0.0).r;
    let b = textureSampleLevel(hdr_tex,hdr_sampler,in.uv+step,0.0).r;
    let c = textureSampleLevel(hdr_tex,hdr_sampler,in.uv+2.0*step,0.0).r;
    let d = textureSampleLevel(hdr_tex,hdr_sampler,in.uv-step,0.0).r;
    let e = textureSampleLevel(hdr_tex,hdr_sampler,in.uv-2.0*step,0.0).r;
    return vec4<f32>(max(a,max(max(b,c),max(d,e))));
}
@fragment fn fs_near_mask4(in: PostOut) -> @location(0) vec4<f32> {
    let step = vec2<f32>(1.0,0.0) / vec2<f32>(textureDimensions(hdr_tex)) * g.dof.z;
    let a = textureSampleLevel(hdr_tex,hdr_sampler,in.uv,0.0).r;
    let b = textureSampleLevel(hdr_tex,hdr_sampler,in.uv+step,0.0).r;
    let c = textureSampleLevel(hdr_tex,hdr_sampler,in.uv+2.0*step,0.0).r;
    let d = textureSampleLevel(hdr_tex,hdr_sampler,in.uv-step,0.0).r;
    let e = textureSampleLevel(hdr_tex,hdr_sampler,in.uv-2.0*step,0.0).r;
    return vec4<f32>(min(a,min(max(b,c),min(d,e))));
}
@fragment fn fs_near_mask5(in: PostOut) -> @location(0) vec4<f32> {
    let step = vec2<f32>(0.0,1.0) / vec2<f32>(textureDimensions(hdr_tex)) * g.dof.z;
    let a = textureSampleLevel(hdr_tex,hdr_sampler,in.uv,0.0).r;
    let b = textureSampleLevel(hdr_tex,hdr_sampler,in.uv+step,0.0).r;
    let c = textureSampleLevel(hdr_tex,hdr_sampler,in.uv+2.0*step,0.0).r;
    let d = textureSampleLevel(hdr_tex,hdr_sampler,in.uv-step,0.0).r;
    let e = textureSampleLevel(hdr_tex,hdr_sampler,in.uv-2.0*step,0.0).r;
    return vec4<f32>(min(a,min(max(b,c),min(d,e))));
}
// Executed native event700 (completion-shader-700.spv). Keep the second
// predicate's color red channel: this is the actual register value flow.
@fragment fn fs_near_edge(in: PostOut) -> @location(0) vec4<f32> {
    let step = 1.0 / vec2<f32>(textureDimensions(hdr_tex));
    let center = textureSampleLevel(hdr_tex,hdr_sampler,in.uv,0.0);
    let threshold = textureSampleLevel(bloom_tex,hdr_sampler,in.uv,0.0).r * 1.05;
    let offsets = array<vec2<f32>,4>(vec2<f32>(-1.0,-1.0),vec2<f32>(1.0,-1.0),vec2<f32>(-1.0,1.0),vec2<f32>(1.0,1.0));
    var sum = center.rgb; var count = 1.0;
    for (var i=0;i<4;i++) {
        let uv = in.uv + offsets[i]*step;
        let color = textureSampleLevel(hdr_tex,hdr_sampler,uv,0.0).rgb;
        let mask = textureSampleLevel(bloom_tex,hdr_sampler,uv,0.0).r;
        if (threshold >= select(mask,color.r,i==1)) { sum += color; count += 1.0; }
    }
    return vec4<f32>(sum/count,center.a);
}
@fragment fn fs_near_bokeh(in: PostOut) -> @location(0) vec4<f32> {
    let center = textureSampleLevel(hdr_tex,hdr_sampler,in.uv,0.0);
    let size = vec2<f32>(textureDimensions(hdr_tex));
    let mask = textureSampleLevel(bloom_tex,hdr_sampler,in.uv,0.0).r;
    let radius = mask*mask*g.dof.z;
    let scale = vec2<f32>(size.y/size.x,1.0)*0.014;
    var sum = center; var weight = mask*mask;
    for (var i=0; i<45; i++) {
        let uv = in.uv + DOF_DISK[i]*radius*scale;
        let t = textureSampleLevel(hdr_tex,hdr_sampler,uv,0.0);
        if (all(uv>=vec2<f32>(0.0)) && all(uv<=vec2<f32>(1.0))) {sum += t*t.a; weight += t.a;}
    }
    return sum*clamp(1.0/(weight+0.001),0.0,1.0);
}
@fragment fn fs_near_tent(in: PostOut) -> @location(0) vec4<f32> {
    let step = 0.5/vec2<f32>(textureDimensions(hdr_tex));
    return (textureSampleLevel(hdr_tex,hdr_sampler,in.uv+step,0.0)+textureSampleLevel(hdr_tex,hdr_sampler,in.uv-step,0.0)+textureSampleLevel(hdr_tex,hdr_sampler,in.uv+step*vec2<f32>(1.0,-1.0),0.0)+textureSampleLevel(hdr_tex,hdr_sampler,in.uv+step*vec2<f32>(-1.0,1.0),0.0))*0.25;
}
// Studio picks each side's DoF path by its intensity (Windows 0.744: far
// Studio reads, near Studio reads; checks/dof-intensity):
// below 0.22 the full-resolution CheapBokehFS pass Studio,
// radius 1.4 × intensity, weight CoC²; from 0.22 the reduced
// chain, radius = intensity, resolve weight (1.5 CoC)² (DOFResolveFar/NearFS).
const DOF_CHEAP_BELOW: f32 = 0.22;
fn dof_radius(coc: f32, intensity: f32) -> f32 {
    return coc * coc * intensity * select(1.0, 1.4, intensity < DOF_CHEAP_BELOW);
}
fn dof_weight(coc: f32, intensity: f32) -> f32 {
    let a = select(min(coc * 1.5, 1.0), coc, intensity < DOF_CHEAP_BELOW);
    return select(0.0, a * a, intensity > 0.0 && coc > 0.0);
}
@fragment fn fs_dof_v(in: PostOut) -> @location(0) vec4<f32> {
    let center = textureSampleLevel(hdr_tex, hdr_sampler, in.uv, 0.0);
    // Near pixels (negative CoC) take this pass only on the cheap path; the
    // near chain (fs_near_*, fs_post) covers NearIntensity from 0.22.
    let near = center.a < 0.0 && g.dof.z > 0.0 && g.dof.z < DOF_CHEAP_BELOW;
    let side = select(1.0, -1.0, near);
    let c = max(center.a * side, 0.0);
    let coc2 = c * c;
    let size = vec2<f32>(textureDimensions(hdr_tex));
    let scale = vec2<f32>(size.y / size.x, 1.0) * 0.014;
    let intensity = select(g.dof.w, g.dof.z, near);
    let radius = dof_radius(c, intensity);
    var sum = center * coc2;
    var weight = coc2;
    for (var i = 0; i < 27; i++) {
        let offset = DOF_CHEAP_DISK[i] * radius;
        let uv = in.uv + offset * scale;
        let tap = textureSampleLevel(hdr_tex, hdr_sampler, clamp(uv, vec2<f32>(0.0), vec2<f32>(1.0)), 0.0);
        let coc = max(tap.a * side, 0.0);
        if (all(uv >= vec2<f32>(0.0)) && all(uv <= vec2<f32>(1.0))) {
            sum += tap*coc;
            weight += coc;
        }
    }
    let blurred = sum * clamp(1.0 / (weight + 0.001), 0.0, 1.0);
    // The far chain blends in its resolve (fs_post): hand it the bokeh.
    if (!near && intensity >= DOF_CHEAP_BELOW) {
        return vec4<f32>(select(center.rgb, blurred.rgb, c > 0.0), center.a);
    }
    // CheapBokehFS: mix(center*(1+a), blurred*a, a) = mix(center, blurred, a*a).
    return vec4<f32>(mix(center.rgb, blurred.rgb, dof_weight(c, intensity)), center.a);
}

// Studio's BlurEffect (Blur7FS.0.glsl,
// ImageProcessBlurFXCompositionLinearFS.0.glsl): 1/4-res downsample + separable
// 7-pair bilinear Gaussian blur with sigma = clamp(Size * 0.125, 0, 7).
@fragment
fn fs_blur_down(in: PostOut) -> @location(0) vec4<f32> {
    let texel = 1.0 / vec2<f32>(textureDimensions(hdr_tex));
    let cap = vec3<f32>(4.0 / max(g.params.y, 1e-4));
    let o = texel;
    let c0 = min(textureSampleLevel(hdr_tex, hdr_sampler, clamp(in.uv + vec2<f32>(-o.x, -o.y), texel * 0.5, vec2<f32>(1.0) - texel * 0.5), 0.0).rgb, cap);
    let c1 = min(textureSampleLevel(hdr_tex, hdr_sampler, clamp(in.uv + vec2<f32>( o.x, -o.y), texel * 0.5, vec2<f32>(1.0) - texel * 0.5), 0.0).rgb, cap);
    let c2 = min(textureSampleLevel(hdr_tex, hdr_sampler, clamp(in.uv + vec2<f32>(-o.x,  o.y), texel * 0.5, vec2<f32>(1.0) - texel * 0.5), 0.0).rgb, cap);
    let c3 = min(textureSampleLevel(hdr_tex, hdr_sampler, clamp(in.uv + vec2<f32>( o.x,  o.y), texel * 0.5, vec2<f32>(1.0) - texel * 0.5), 0.0).rgb, cap);
    return vec4<f32>((c0 + c1 + c2 + c3) * 0.25, 1.0);
}

fn blur_gaussian_1d(uv: vec2<f32>, axis: vec2<f32>) -> vec4<f32> {
    let dim = vec2<f32>(textureDimensions(hdr_tex));
    let texel = 1.0 / dim;
    let step = axis * texel;
    let uv_min = texel * 0.5;
    let uv_max = vec2<f32>(1.0) - uv_min;
    let sigma = max(clamp(g.sky_rot.y * 0.125, 0.0, 7.0), 0.25);
    let denom = 2.0 * sigma * sigma;
    var acc = textureSampleLevel(hdr_tex, hdr_sampler, clamp(uv, uv_min, uv_max), 0.0).rgb;
    var wsum = 1.0;
    for (var k = 0; k < 7; k++) {
        let a = f32(2 * k + 1);
        let b = a + 1.0;
        let wb = exp(-(b * b) / denom);
        let w = exp(-(a * a) / denom) + wb;
        let off = step * (a + wb / max(w, 1e-8));
        let p = textureSampleLevel(hdr_tex, hdr_sampler, clamp(uv + off, uv_min, uv_max), 0.0).rgb;
        let m = textureSampleLevel(hdr_tex, hdr_sampler, clamp(uv - off, uv_min, uv_max), 0.0).rgb;
        acc += (p + m) * w;
        wsum += 2.0 * w;
    }
    return vec4<f32>(acc / wsum, 1.0);
}

@fragment
fn fs_blur_h(in: PostOut) -> @location(0) vec4<f32> {
    return blur_gaussian_1d(in.uv, vec2<f32>(1.0, 0.0));
}

@fragment
fn fs_blur_v(in: PostOut) -> @location(0) vec4<f32> {
    return blur_gaussian_1d(in.uv, vec2<f32>(0.0, 1.0));
}

@group(2) @binding(0) var fx_depth_ms: texture_depth_multisampled_2d;
@group(2) @binding(1) var fx_unused: texture_2d<f32>;
@group(2) @binding(2) var fx_blur: texture_2d<f32>;
fn fx_depth(uv: vec2<f32>) -> f32 {
    let size = vec2<i32>(textureDimensions(fx_depth_ms));
    let p = clamp(vec2<i32>(uv * vec2<f32>(size)), vec2<i32>(0), size - vec2<i32>(1));
    return textureLoad(fx_depth_ms, p, 0);
}
fn fx_distance(uv: vec2<f32>) -> f32 {
    let z = g.ssao.z / max(fx_depth(uv), 1e-8);
    let ray = vec2<f32>((uv.x * 2.0 - 1.0) / (2.0 * g.ssao.x), (1.0 - uv.y * 2.0) / (2.0 * g.ssao.y));
    return min(z * sqrt(1.0 + dot(ray, ray)), 500.0);
}

// This slot also serves unfilterable SSAO textures; explicitly bilinear-filter near RGBA.
fn post_near(uv: vec2<f32>) -> vec4<f32> {
    let size = vec2<i32>(textureDimensions(fx_unused));
    let p = uv * vec2<f32>(size) - 0.5;
    let b = vec2<i32>(floor(p)); let f = fract(p);
    let hi = size - vec2<i32>(1);
    return mix(mix(textureLoad(fx_unused, clamp(b, vec2<i32>(0), hi), 0),
                   textureLoad(fx_unused, clamp(b + vec2<i32>(1,0), vec2<i32>(0), hi), 0), f.x),
               mix(textureLoad(fx_unused, clamp(b + vec2<i32>(0,1), vec2<i32>(0), hi), 0),
                   textureLoad(fx_unused, clamp(b + vec2<i32>(1,1), vec2<i32>(0), hi), 0), f.x), f.y);
}

fn post_blur(uv: vec2<f32>) -> vec3<f32> {
    let size = vec2<i32>(textureDimensions(fx_blur));
    let p = uv * vec2<f32>(size) - 0.5;
    let b = vec2<i32>(floor(p)); let f = fract(p);
    let hi = size - vec2<i32>(1);
    return mix(mix(textureLoad(fx_blur, clamp(b, vec2<i32>(0), hi), 0).rgb,
                   textureLoad(fx_blur, clamp(b + vec2<i32>(1,0), vec2<i32>(0), hi), 0).rgb, f.x),
               mix(textureLoad(fx_blur, clamp(b + vec2<i32>(0,1), vec2<i32>(0), hi), 0).rgb,
                   textureLoad(fx_blur, clamp(b + vec2<i32>(1,1), vec2<i32>(0), hi), 0).rgb, f.x), f.y);
}

@fragment
fn fs_post(in: PostOut) -> @location(0) vec4<f32> {
    var c = textureSampleLevel(hdr_tex, hdr_sampler, in.uv, 0.0).rgb;
    if (TERRAIN_CAPTURE_ID) { return vec4<f32>(c, 1.0); }
    // Native DoF resolves linear radiance before ImageProcessFXCompositionLinearFS.
    if (g.dof.z > 0.0 || g.dof.w > 0.0) {
        let distance = fx_distance(in.uv);
        let far_coc = clamp((distance - (g.dof.x + g.dof.y + 0.5)) / distance, 0.0, 1.0);
        let near_coc = clamp(((g.dof.x - g.dof.y + 0.5) - distance) / distance, 0.0, 1.0);
        // Native stages: full-resolution far resolve (and the cheap near
        // pass, fs_dof_v), then the near chain's coverage over it.
        let scene = c;
        if (g.dof.w > 0.0 || g.dof.z < DOF_CHEAP_BELOW) {
            c = max(textureSampleLevel(surface_tex, hdr_sampler, in.uv, 0.0).rgb, vec3<f32>(0.0));
        }
        if (g.dof.w >= DOF_CHEAP_BELOW && far_coc > 0.0) {
            // DOFResolveFarFS: a 9-tap tent of the bokeh, 2 half-resolution
            // texels (4 px) apart, over the scene by (1.5 CoC)².
            let step = vec2<f32>(4.0) / vec2<f32>(textureDimensions(surface_tex));
            var tent = vec3<f32>(0.0);
            for (var y = -1; y <= 1; y++) {
                for (var x = -1; x <= 1; x++) {
                    let w = select(1.0, 2.0, x == 0) * select(1.0, 2.0, y == 0);
                    let uv = clamp(in.uv + vec2<f32>(f32(x), f32(y)) * step, vec2<f32>(0.0), vec2<f32>(1.0));
                    tent += max(textureSampleLevel(surface_tex, hdr_sampler, uv, 0.0).rgb, vec3<f32>(0.0)) * w * 0.0625;
                }
            }
            c = mix(scene, tent, dof_weight(far_coc, g.dof.w));
        }
        if (g.dof.z >= DOF_CHEAP_BELOW) {
            // Native resolve (event748): tent-filter RGBA, then max the
            // filtered coverage with current near CoC before squaring weight.
            let step = vec2<f32>(4.0) / vec2<f32>(textureDimensions(hdr_tex));
            var blurred = vec4<f32>(0.0);
            for (var y = -1; y <= 1; y++) {
                for (var x = -1; x <= 1; x++) {
                    let weight = select(1.0, 2.0, x == 0) * select(1.0, 2.0, y == 0);
                    blurred += post_near(in.uv + vec2<f32>(f32(x), f32(y)) * step) * weight * 0.0625;
                }
            }
            let amount = min(max(blurred.a, near_coc) * 1.5, 1.0);
            c = mix(c, blurred.rgb, amount * amount);
        }
    }

    // ImageProcessFXCompositionLinearFS reads the scene from Studio's
    // R10G10B10A2_UNORM target (Laser Tag capture: 6014) as 4 e², with e =
    // sqrt(L × 0.25 × exposure) stored clamped to 1: the composited scene
    // never exceeds 4 / exposure (bloom_scene_sample applies the same).
    c = min(c, vec3<f32>(4.0 / max(g.params.y, 1e-4)));
    // ImageProcessFXCompositionLinearFS / ImageProcessBlurFXCompositionLinearFS:
    // add bloom to the resolved scene, blend 1/4-res BlurEffect (
    // weight = clamp(Size / 12, 0, 1)), then apply tone curve and colour correction.
    c += textureSampleLevel(bloom_tex, hdr_sampler, in.uv, 0.0).rgb * g.cc_tint.w / max(g.params.y, 1e-3);
    if (g.sky_rot.y > 0.0) {
        let blur_weight = clamp(g.sky_rot.y * (1.0 / 12.0), 0.0, 1.0);
        c = mix(c, post_blur(in.uv), blur_weight);
    }
    c = tonemap(c * g.params.y);

    // ColorCorrectionEffect (display space).
    if (g.cc.w > 0.5) {
        c = c + vec3<f32>(g.cc.x);
        c = (c - vec3<f32>(0.5)) * (1.0 + g.cc.y) + vec3<f32>(0.5);
        let luma = dot(c, vec3<f32>(0.299, 0.587, 0.114));
        c = mix(vec3<f32>(luma), c, 1.0 + g.cc.z);
        c = c * g.cc_tint.rgb;
    }
    return vec4<f32>(clamp(c, vec3<f32>(0.0), vec3<f32>(1.0)), 1.0);
}

// ------------------------------------------------------------------ SSAO
// Studio's screen-space ambient occlusion (SSAODepthDownFS, SSAOFS,
// SSAOBlurX/YFS, SSAOCompositFS; Studio measurements "Environment light and
// AO"), at half resolution; the result multiplies the HDR scene
// (SSAOApply). g.ssao: x, y half the projection diagonal, z near plane,
// w on.
@group(1) @binding(0) var ssao_depth_ms: texture_depth_multisampled_2d;
@group(1) @binding(1) var ssao_in: texture_2d<f32>;
@group(1) @binding(2) var ssao_scene: texture_2d<f32>;

/// AO depth from the reverse-Z depth buffer: view depth × 0.002 (sky 1).
fn ssao_lin(d: f32) -> f32 {
    if (d <= 0.0) {
        return 1.0;
    }
    return min(g.ssao.z / d * SSAO_DEPTH_SCALE, SSAO_DEPTH_MAX);
}

fn ssao_load(uv: vec2<f32>) -> vec4<f32> {
    let dims = vec2<i32>(textureDimensions(ssao_in));
    let p = clamp(vec2<i32>(uv * vec2<f32>(dims)), vec2<i32>(0), dims - vec2<i32>(1));
    return textureLoad(ssao_in, p, 0);
}

// Full → half resolution: the nearest of each 2×2.

@fragment
fn fs_ssao_down(in: PostOut) -> @location(0) vec4<f32> {
    let dims = vec2<i32>(textureDimensions(ssao_depth_ms)) - vec2<i32>(1);
    let p = vec2<i32>(in.pos.xy) * SSAO_DOWN_STEP;
    var m = 1.0;
    for (var j = 0; j < 2; j++) {
        for (var i = 0; i < 2; i++) {
            m = min(m, ssao_lin(textureLoad(ssao_depth_ms, min(p + vec2<i32>(i, j), dims), 0)));
        }
    }
    return vec4<f32>(m, 0.0, 0.0, 1.0);
}

// Bound native draw390: view-space hemisphere visibility, four directions
// and seven radial samples, not a depth-only paired kernel.
fn ssao_point(uv: vec2<f32>) -> vec3<f32> {
    let d = ssao_load(uv).x / SSAO_DEPTH_SCALE;
    return vec3<f32>((uv.x - 0.5) * d / g.ssao.x,
        (0.5 - uv.y) * d / g.ssao.y, -d);
}

@fragment
fn fs_ssao(in: PostOut) -> @location(0) vec4<f32> {
    let dims = vec2<f32>(textureDimensions(ssao_in));
    let texel = 1.0 / dims;
    let d = ssao_load(in.uv).x;
    if (d > 0.99 || g.ssao.w < 0.5) { return vec4<f32>(1.0, d, 0.0, 1.0); }
    let p = ssao_point(in.uv);
    let right = ssao_point(in.uv + vec2<f32>(texel.x, 0.0)) - p;
    let left = p - ssao_point(in.uv - vec2<f32>(texel.x, 0.0));
    let down = ssao_point(in.uv + vec2<f32>(0.0, texel.y)) - p;
    let up = p - ssao_point(in.uv - vec2<f32>(0.0, texel.y));
    let dx = select(right, left, abs(left.z) < abs(right.z));
    let dy = select(down, up, abs(up.z) < abs(down.z));
    let normal = normalize(cross(dy, dx));
    let pixel = vec2<u32>(in.pos.xy);
    let jitter = fract(f32((pixel.y - pixel.x) & 3u) * 0.25)
        + fract(fract(dot(in.uv * 0.5, vec2<f32>(0.06711056, 0.00583715))) * 52.9829189) * 0.5;
    let radial = max(4.0 / max(dot(p,p), 1e-8), 21.0) * 0.125 * (2.0 / f32(SSAO_DOWN_STEP));
    var occlusion = 0.0;
    let base_angle = (jitter - 0.25) * 1.57079632679;
    var dir_v = vec2<f32>(cos(base_angle), sin(base_angle));
    for (var direction = 0u; direction < 4u; direction += 1u) {
        let axis = dir_v * texel;
        dir_v = vec2<f32>(-dir_v.y, dir_v.x);
        for (var step = 0u; step < SSAO_STEPS; step += 1u) {
            let radius = max((jitter - 0.25 + f32(step)) * radial * (7.0 / f32(SSAO_STEPS)), f32(min(step + 1u, 2u)));
            let uv = clamp(in.uv + axis * radius, texel * 0.5, vec2<f32>(1.0) - texel * 0.5);
            let delta = ssao_point(uv) - p;
            let len2 = dot(delta, delta);
            let cosine = dot(normal, delta) * inverseSqrt(max(len2, 1e-8));
            occlusion += max(1.0 - len2 * 0.0625, 0.0) * select(0.0, clamp(cosine, 0.0, 1.0), cosine > 0.18);
        }
    }
    return vec4<f32>(1.0 - min(occlusion * (0.305 / f32(SSAO_STEPS)), 1.0), d, 0.0, 1.0);
}

const SSAO_BLUR_W: array<f32, 4> = array<f32, 4>(
    1.0,
    exp(-1.0 * SSAO_BLUR_K),
    exp(-4.0 * SSAO_BLUR_K),
    exp(-9.0 * SSAO_BLUR_K),
);

fn ssao_blur(uv: vec2<f32>, dir: vec2<f32>) -> vec4<f32> {
    let texel = 1.0 / vec2<f32>(textureDimensions(ssao_in));
    let c = ssao_load(uv);
    let th = clamp(c.y * SSAO_BLUR_DEPTH, SSAO_BLUR_DEPTH_MIN, SSAO_BLUR_DEPTH_MAX);
    var acc = 0.0;
    var ws = 0.0;
    for (var i = -SSAO_BLUR_RADIUS; i <= SSAO_BLUR_RADIUS; i++) {
        let fi = f32(i);
        let s = ssao_load(uv + dir * texel * fi);
        let w = SSAO_BLUR_W[min(abs(i), 3)] * select(0.0, 1.0, abs(s.y - c.y) < th);
        acc += s.x * w;
        ws += w;
    }
    return vec4<f32>(acc / max(ws, 1e-6), c.y, 0.0, 1.0);
}

@fragment
fn fs_ssao_blur_x(in: PostOut) -> @location(0) vec4<f32> {
    return ssao_blur(in.uv, vec2<f32>(1.0, 0.0));
}

@fragment
fn fs_ssao_blur_y(in: PostOut) -> @location(0) vec4<f32> {
    return ssao_blur(in.uv, vec2<f32>(0.0, 1.0));
}

// The occlusion at full resolution (SSAOCompositFS): the half-resolution
// value, or where its depth isn't this pixel's, the mean of the neighbours
// 2 pixels away that match; faded out by Lighting's linear fog; multiplies
// the scene (blend Zero, Src).
// Bound event358 downsamples encoded scene with a linear sampler. Native
// event498 samples that half-resolution scene with a linear sampler again.
fn ssao_encoded_pixel(pixel: vec2<i32>) -> vec3<f32> {
    let dims = vec2<i32>(textureDimensions(ssao_scene));
    let c = textureLoad(ssao_scene, clamp(pixel, vec2<i32>(0), dims-1), 0).rgb;
    return round(sqrt(clamp(c * g.params.y * 0.25, vec3<f32>(0.0), vec3<f32>(1.0))) * 255.0) / 255.0;
}
fn ssao_encoded_half(pixel: vec2<i32>) -> vec3<f32> {
    let full = vec2<f32>(textureDimensions(ssao_scene));
    let half = vec2<f32>((textureDimensions(ssao_scene) + 1u) / 2u);
    let position = (vec2<f32>(clamp(pixel, vec2<i32>(0), vec2<i32>(half)-1)) + 0.5) * full / half - 0.5;
    let p = vec2<i32>(floor(position));
    let t = fract(position);
    let c = mix(mix(ssao_encoded_pixel(p), ssao_encoded_pixel(p + vec2<i32>(1,0)), t.x),
        mix(ssao_encoded_pixel(p + vec2<i32>(0,1)), ssao_encoded_pixel(p + vec2<i32>(1,1)), t.x), t.y);
    // Native event358 target4755 is RGBA8 UNORM.
    return round(c * 255.0) / 255.0;
}
fn ssao_encoded_scene(uv: vec2<f32>) -> vec3<f32> {
    let half = vec2<f32>((textureDimensions(ssao_scene) + 1u) / 2u);
    let p = uv * half - 0.5;
    let q = vec2<i32>(floor(p));
    let t = fract(p);
    return mix(mix(ssao_encoded_half(q), ssao_encoded_half(q + vec2<i32>(1,0)), t.x),
        mix(ssao_encoded_half(q + vec2<i32>(0,1)), ssao_encoded_half(q + vec2<i32>(1,1)), t.x), t.y);
}

@fragment
fn fs_ssao_apply(in: PostOut) -> @location(0) vec4<f32> {
    if (g.ssao.w < 0.5) { return vec4<f32>(1.0); }
    let full = vec2<f32>(textureDimensions(ssao_depth_ms));
    let dims = vec2<i32>(full) - vec2<i32>(1);
    let p = clamp(vec2<i32>(in.pos.xy), vec2<i32>(0), dims);
    var raw = textureLoad(ssao_depth_ms, p, 0);
    if (all(textureDimensions(ssao_in) == vec2<u32>(full))) {
        for (var sample = 1; sample < 4; sample++) {
            raw = min(raw, textureLoad(ssao_depth_ms, p, sample));
        }
    }
    let d = ssao_lin(raw);
    let o = 2.0 / full;
    let c = ssao_load(in.uv);
    var ao = c.x;
    if (any(textureDimensions(ssao_in) != vec2<u32>(full)) && abs(c.y - d) > 0.00001) {
        let n = array<vec4<f32>, 4>(
            ssao_load(in.uv + vec2<f32>(o.x, 0.0)),
            ssao_load(in.uv - vec2<f32>(o.x, 0.0)),
            ssao_load(in.uv + vec2<f32>(0.0, o.y)),
            ssao_load(in.uv - vec2<f32>(0.0, o.y)),
        );
        var m = 0.0;
        var s = 0.0;
        for (var i = 0; i < 4; i++) {
            let k = select(0.0, 1.0, abs(n[i].y - d) < SSAO_UPSAMPLE_DEPTH);
            m += k;
            s += n[i].x * k;
        }
        if (abs(c.y - d) * m > 0.00004) {
            ao = s / m;
        }
    }
    if (all(textureDimensions(ssao_in) == vec2<u32>(full))) {
        // Native event498: blend linear AO with a four-texel gather mean.
        let hi = vec2<i32>(textureDimensions(ssao_in)) - 1;
        let gathered = (c.x + textureLoad(ssao_in, min(p + vec2<i32>(1,0), hi), 0).x
            + textureLoad(ssao_in, min(p + vec2<i32>(0,1), hi), 0).x
            + textureLoad(ssao_in, min(p + vec2<i32>(1,1), hi), 0).x) * 0.25;
        ao = c.x + (gathered - c.x) * 0.25;
    }
    // LinearizeDepthFS's y: Lighting's linear fog at the pixel (Params1.zw
    // = FogEnd, 1 / (FogEnd − FogStart)), the radial distance as Studio
    // estimates it.
    var y = 0.0;
    if (g.fog.z > 0.5 && raw > 0.0) {
        let uvc = in.uv - vec2<f32>(0.5);
        let dist = sqrt(dot(uvc, uvc) * 0.5 + 1.0) * (g.ssao.z / raw);
        y = fog_amount(dist);
    }
    let a = (1.0 - y) * max(ao, 0.5) + y;
    let visibility = max(a, 0.5);
    if (SSAO_FAST_APPLY) {
        return vec4<f32>(vec3<f32>(visibility * visibility), 1.0);
    }
    // Native draw498 operates on sqrt(scene * exposure / 4).
    // Its blend multiplies that encoded scene; our HDR buffer is linear.
    let encoded = ssao_encoded_scene(in.uv);
    let q = max(vec3<f32>(visibility), visibility * (
        visibility * (visibility * (encoded * 2.0404 - 0.3324)
            + (encoded * -4.7951 + 0.6417)) + (encoded * 2.7552 + 0.6903)));
    return vec4<f32>(q * q, 1.0);
}


// Resolve the nearest covered sample, retaining reversed-Z for reconstruction.
@fragment
fn fs_glass_depth(in: PostOut) -> @location(0) vec4<f32> {
    let pixel = vec2<i32>(in.pos.xy);
    var z = 0.0;
    for (var i = 0; i < VIEWPORT_SAMPLES; i++) { z = max(z, textureLoad(ssao_depth_ms, pixel, i)); }
    return vec4<f32>(z, 0.0, 0.0, 1.0);
}
