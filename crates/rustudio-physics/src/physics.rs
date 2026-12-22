//! rapier3d physics for Play / Run.
//!
//! Parts joined by welds (Weld, WeldConstraint, Snap, Glue, Motor6D…) form an
//! assembly, as in Roblox: an assembly with an anchored part is anchored and
//! its parts become fixed colliders built once; any other assembly is one
//! dynamic rigid body carrying a compound collider (one collider per part).
//! CanCollide=false parts are sensors (they still report touches) and the
//! player's character is a kinematic capsule. Changes come from the
//! document's change journal, so only the assemblies that changed are rebuilt.
//!
//! Body movers (BodyForce, BodyVelocity, BodyPosition, BodyGyro, …) and the
//! mover constraints (VectorForce, LinearVelocity, AlignPosition, …) push
//! dynamic assemblies with forces and torques recomputed before every step.
//! Terrain is a set of fixed triangle-mesh colliders built from its voxels.

#[path = "physics_rope.rs"]
mod rope;
#[path = "physics_client.rs"]
pub mod client;
#[path = "physics_client_link.rs"]
pub mod client_link;
#[path = "physics_joints.rs"]
mod joints;
#[path = "physics_humanoid.rs"]
pub mod hum_body;

// Fixed hasher (FxHash): iteration over these maps decides body creation, removal and
// stepping order, and under RUSTUDIO_DETERMINISTIC (counter refs) must be the same on every
// run; std's RandomState differs per process.
use rustc_hash::{FxHashMap as HashMap, FxHashSet as HashSet};
use std::sync::Mutex;

use glam::{Mat3, Quat, Vec3};
use rapier3d::control::{CharacterAutostep, CharacterLength, KinematicCharacterController};
use rapier3d::prelude as rp;
use rbx_dom_weak::types::{Ref, Variant};
use rbx_dom_weak::ustr;

use rustudio_core::doc::{self, enum_u32, f32_of, vec3_of, xform_of, Document};
use rustudio_core::math::Xform;
use rustudio_core::mech;
use rustudio_core::mech::PhysicalProperties;
use rustudio_core::body::{attachment_part, is_rigid_joint, joint_enabled, joint_frames, joint_parts};
use rustudio_core::terrain;

fn rv(v: Vec3) -> rp::Vector {
    rp::Vector::new(v.x, v.y, v.z)
}

fn gv(v: rp::Vector) -> Vec3 {
    Vec3::new(v.x, v.y, v.z)
}

fn pose(xf: &Xform) -> rp::Pose {
    let q = Quat::from_mat3(&xf.rot).normalize();
    rp::Pose::from_parts(rv(xf.pos), rp::Rotation::from_xyzw(q.x, q.y, q.z, q.w))
}

// ------------------------------------------------------------------ mass

/// A part's Size as a Vec3 (absent: None, so `part_mass` uses Vec3::ONE).
fn part_size(d: &Document, r: Ref) -> Option<Vec3> {
    match d.prop(r, "Size") {
        Some(Variant::Vector3(v)) => Some(Vec3::new(v.x, v.y, v.z)),
        _ => None,
    }
}

/// The PhysicalProperties a part simulates with.
pub fn phys_props(d: &Document, r: Ref) -> PhysicalProperties {
    if let Some(Variant::PhysicalProperties(rbx_dom_weak::types::PhysicalProperties::Custom(c))) =
        d.prop(r, "CustomPhysicalProperties")
    {
        let mut p = PhysicalProperties::for_material("Plastic");
        p.density = c.density();
        p.friction = c.friction();
        p.elasticity = c.elasticity();
        p.friction_weight = c.friction_weight();
        p.elasticity_weight = c.elasticity_weight();
        return p;
    }
    let mat = enum_u32(d.prop(r, "Material"))
        .and_then(|v| doc::enum_item_name("Material", v))
        .unwrap_or_else(|| "Plastic".into());
    PhysicalProperties::for_material(&mat)
}

#[derive(Clone, Copy, PartialEq)]
enum Shape {
    Block,
    Ball,
    Cylinder,
    Wedge,
    CornerWedge,
}

fn shape(d: &Document, r: Ref, class: &str) -> Shape {
    match class {
        "WedgePart" => return Shape::Wedge,
        "CornerWedgePart" => return Shape::CornerWedge,
        "Part" | "Seat" | "SpawnLocation" | "SkateboardPlatform" | "VehicleSeat" | "Platform" => {}
        _ => return Shape::Block,
    }
    match enum_u32(d.prop(r, "Shape")) {
        Some(0) => Shape::Ball,
        Some(2) => Shape::Cylinder,
        Some(3) => Shape::Wedge,
        Some(4) => Shape::CornerWedge,
        _ => Shape::Block,
    }
}

/// One part's own mass (Massless ignored), centre of mass in its frame and
/// principal inertia about that centre (its axes).
#[derive(Clone, Copy)]
pub struct PMass {
    pub mass: f32,
    pub com: Vec3,
    pub inertia: Vec3,
}

/// `r` is the Handle of an Accessory (Accoutrement) worn by a character
/// (a Model with a Humanoid).
pub fn accessory_handle_on_character(d: &Document, r: Ref) -> bool {
    let Some(i) = d.dom.get_by_ref(r) else { return false };
    if i.name != "Handle" {
        return false;
    }
    let Some(acc) = d.dom.get_by_ref(i.parent()) else { return false };
    if !rustudio_core::doc::is_a(&acc.class, "Accoutrement") {
        return false;
    }
    d.dom
        .get_by_ref(acc.parent())
        .is_some_and(|m| m.children().iter().any(|c| d.dom.get_by_ref(*c).is_some_and(|k| k.class == "Humanoid")))
}

pub fn part_mass(d: &Document, r: Ref) -> PMass {
    let class = d.class_of(r).map(|c| c.to_string()).unwrap_or_default();
    if class == "Terrain" {
        return PMass { mass: 0.0, com: Vec3::ZERO, inertia: Vec3::ZERO };
    }
    // An accessory's Handle on a character weighs nothing: Studio 0.747,
    // a Handle Part of 5.6 mass reads GetMass() 0 once Humanoid:AddAccessory
    // has it (Massless and CustomPhysicalProperties untouched, CanCollide
    // false), and the character's AssemblyMass stays 14.2551 / 12.6
    // (checks/humanoid-physics/measure/accessory-mass.md).
    if accessory_handle_on_character(d, r) {
        return PMass { mass: 0.0, com: Vec3::ZERO, inertia: Vec3::ZERO };
    }
    let s = part_size(d, r).unwrap_or(Vec3::ONE).max(Vec3::splat(0.05));
    let rho = phys_props(d, r).density;
    // A part's volume comes from its physics geometry when that
    // is a mesh: a character's Head weighs its mesh (Studio's default R15 Head
    // 0.7729, box 1.1133), its body parts their box (physics_humanoid.rs).
    if let Some(m) = head_mesh_mass(d, r, &class, s, rho) {
        return m;
    }
    let box_i = |m: f32, s: Vec3| {
        Vec3::new(s.y * s.y + s.z * s.z, s.x * s.x + s.z * s.z, s.x * s.x + s.y * s.y) * (m / 12.0)
    };
    match shape(d, r, &class) {
        Shape::Block => {
            let m = rho * s.x * s.y * s.z;
            PMass { mass: m, com: Vec3::ZERO, inertia: box_i(m, s) }
        }
        Shape::Ball => {
            let rr = s.min_element() * 0.5;
            let m = rho * 4.0 / 3.0 * std::f32::consts::PI * rr * rr * rr;
            PMass { mass: m, com: Vec3::ZERO, inertia: Vec3::splat(0.4 * m * rr * rr) }
        }
        Shape::Cylinder => {
            let rr = s.y.min(s.z) * 0.5;
            let m = rho * std::f32::consts::PI * rr * rr * s.x;
            let side = m * (3.0 * rr * rr + s.x * s.x) / 12.0;
            PMass { mass: m, com: Vec3::ZERO, inertia: Vec3::new(0.5 * m * rr * rr, side, side) }
        }
        Shape::Wedge => {
            let m = rho * s.x * s.y * s.z * 0.5;
            PMass { mass: m, com: Vec3::new(0.0, -s.y / 6.0, s.z / 6.0), inertia: box_i(m, s) }
        }
        Shape::CornerWedge => {
            let m = rho * s.x * s.y * s.z / 3.0;
            PMass { mass: m, com: Vec3::new(s.x / 8.0, -s.y / 4.0, -s.z / 8.0), inertia: box_i(m, s) }
        }
    }
}

/// The Studio solver's mass record of a part (solver/mass.rs, STEP §5b [L2]): shape code
/// prim, size, density. None where `part_mass` takes another route (terrain, a worn
/// accessory's Handle, a character's mesh Head).
pub fn studio_part_mass(d: &Document, r: Ref) -> Option<crate::solver::mass::PartMass> {
    use crate::solver::mass;
    let class = d.class_of(r).map(|c| c.to_string()).unwrap_or_default();
    if class == "Terrain" || accessory_handle_on_character(d, r) {
        return None;
    }
    let size = part_size(d, r).unwrap_or(Vec3::ONE);
    let rho = phys_props(d, r).density;
    if head_mesh_mass(d, r, &class, size.max(Vec3::splat(0.05)), rho).is_some() {
        return None;
    }
    let code = match shape(d, r, &class) {
        Shape::Ball => mass::BALL,
        Shape::Cylinder => mass::CYLINDER,
        Shape::Block => mass::BLOCK,
        Shape::Wedge => mass::WEDGE,
        Shape::CornerWedge => mass::CORNER_WEDGE,
    };
    Some(mass::part(code, size, rho))
}

/// A Humanoid character's MeshPart Head: mass, centre and inertia of its
/// collision mesh (cached per mesh and size).
fn head_mesh_mass(d: &Document, r: Ref, class: &str, s: Vec3, rho: f32) -> Option<PMass> {
    if class != "MeshPart" || d.dom.get_by_ref(r)?.name != "Head" {
        return None;
    }
    let parent = d.dom.get_by_ref(r)?.parent();
    let has_humanoid = d.dom.get_by_ref(parent)?.children().iter().any(|c| d.class_of(*c).is_some_and(|k| k == "Humanoid"));
    if !has_humanoid {
        return None;
    }
    let id = mesh_id_prop(d, r);
    if id.is_empty() {
        return None;
    }
    let fid = enum_u32(d.prop(r, "CollisionFidelity")).unwrap_or(crate::collision::FIDELITY_DEFAULT);
    thread_local! {
        static CACHE: std::cell::RefCell<HashMap<(String, [u32; 3], u32), (f32, Vec3, Vec3)>> = Default::default();
    }
    let key = (id.clone(), s.to_array().map(f32::to_bits), fid);
    let unit = CACHE.with(|c| c.borrow().get(&key).copied()).or_else(|| {
        let crate::collision::Lookup::Ready(h) = crate::collision::hulls(&id, fid) else { return None };
        let shape = crate::collision::shape_from_hulls(&h, s)?;
        let mp = shape.mass_properties(1.0);
        let pi = mp.principal_inertia();
        let com = mp.local_com;
        let v = (mp.mass(), Vec3::new(com.x, com.y, com.z), Vec3::new(pi.x, pi.y, pi.z));
        CACHE.with(|c| c.borrow_mut().insert(key, v));
        Some(v)
    })?;
    Some(PMass { mass: unit.0 * rho, com: unit.1, inertia: unit.2 * rho })
}


/// The Humanoid's body box (HumShape's box, root frame) with its vertical
/// edges cut off (round 26): at a wall's end Studio's box pivots round the
/// edge and gets free ~0.3 studs before a square box would (movement-wall
/// wall_jump_diag); the cut edge slides round it the same way and its
/// slanted normal turns the body as the pivot does. Running and Climbing
/// both move it.
fn hum_body_shape(sh: &HumShape) -> rp::SharedShape {
    let half = (sh.box_hi - sh.box_lo) * 0.5;
    let cut = mech::HUMANOID_BOX_CHAMFER.min(half.x.min(half.z) * 0.6);
    let mut hull = Vec::with_capacity(16);
    for sy in [-1.0f32, 1.0] {
        for (sx, sz) in [(1.0f32, 1.0f32), (1.0, -1.0), (-1.0, 1.0), (-1.0, -1.0)] {
            let y = sy * half.y;
            hull.push(rp::Vector::new(sx * half.x, y, sz * (half.z - cut)));
            hull.push(rp::Vector::new(sx * (half.x - cut), y, sz * half.z));
        }
    }
    rp::SharedShape::convex_hull(&hull).unwrap_or_else(|| rp::SharedShape::cuboid(half.x, half.y, half.z))
}

fn yaw_rot(yaw: f32) -> rp::Rotation {
    let q = Quat::from_rotation_y(yaw);
    rp::Rotation::from_xyzw(q.x, q.y, q.z, q.w)
}

fn xform(p: &rp::Pose) -> Xform {
    let q = p.rotation;
    Xform {
        pos: gv(p.translation),
        rot: Mat3::from_quat(Quat::from_xyzw(q.x, q.y, q.z, q.w).normalize()),
    }
}

/// Studio(prim, s) with s = Size clamped per axis by Studio
/// (`0.05 < s ? s : 0.05`, .rdata Studio..): a ball takes min(s) on all
/// three axes, a cylinder (along x) (x, min(y, z), min(y, z)); other shapes s as is. A
/// mesh (prim = 6) reads its geometry (Studio(prim), not read): s here.
fn studio_extent(sig: &Sig) -> glam::Vec3 {
    let c = |x: f32| if 0.05 < x { x } else { 0.05 };
    let s = glam::Vec3::new(c(sig.size.x), c(sig.size.y), c(sig.size.z));
    match sig.kind {
        1 if sig.mesh.is_none() => glam::Vec3::splat(s.min_element()),
        2 if sig.mesh.is_none() => {
            let m = s.y.min(s.z);
            glam::Vec3::new(s.x, m, m)
        }
        _ => s,
    }
}

/// What a part's collider depends on; a change means rebuilding its assembly.
#[derive(Debug, Clone, PartialEq)]
struct Sig {
    anchored: bool,
    collide: bool,
    size: Vec3,
    /// 0 block, 1 ball, 2 cylinder, 3 wedge, 4 corner wedge.
    kind: u8,
    /// A MeshPart's mesh and its Enum.CollisionFidelity.
    mesh: Option<std::sync::Arc<str>>,
    fidelity: u32,
    /// A moving MeshPart's stored collision pieces (physics_mesh registry
    /// id, 0 = none) and their stretch (Size / InitialSize).
    pieces: u32,
    piece_scale: Vec3,
    /// The part's own friction and elasticity (its material's or its
    /// CustomPhysicalProperties': contacts mix both sides').
    friction: f32,
    elasticity: f32,
    /// Their weights in a contact's mix (FrictionWeight, ElasticityWeight).
    friction_weight: f32,
    elasticity_weight: f32,
    /// A moving part's mass as GetMass reads it (0 while anchored: its
    /// body is fixed) and Massless.
    mass: f32,
    massless: bool,
}

/// Resolves a MeshPart's mesh asset URI from `MeshContent` or its legacy `MeshId` twin.
fn mesh_id_prop(doc: &Document, r: Ref) -> String {
    for key in ["MeshContent", "MeshId"] {
        let s = match doc.prop(r, key) {
            Some(Variant::ContentId(c)) => c.as_str().trim().to_string(),
            Some(Variant::Content(c)) => c.as_uri().unwrap_or("").trim().to_string(),
            Some(Variant::String(s)) => s.trim().to_string(),
            _ => String::new(),
        };
        if !s.is_empty() {
            return s;
        }
    }
    String::new()
}

fn part_sig(doc: &Document, r: Ref) -> Option<(Xform, Sig)> {
    let class = doc.class_of(r)?;
    let xf = xform_of(doc, r)?;
    let raw_size = vec3_of(doc.prop(r, "Size")).unwrap_or(Vec3::new(4.0, 1.2, 2.0));
    let fix_axis = |v: f32| if v.is_finite() { v.max(0.05) } else { 0.05 };
    let size = Vec3::new(fix_axis(raw_size.x), fix_axis(raw_size.y), fix_axis(raw_size.z));
    let kind = match class.as_str() {
        "WedgePart" => 3,
        "CornerWedgePart" => 4,
        c if doc::is_a(c, "Part") => match enum_u32(doc.prop(r, "Shape")) {
            Some(0) => 1,
            Some(2) => 2,
            Some(3) => 3,
            Some(4) => 4,
            _ => 0,
        },
        _ => 0,
    };
    let anchored = matches!(doc.prop(r, "Anchored"), Some(Variant::Bool(true)));
    let collide = !matches!(doc.prop(r, "CanCollide"), Some(Variant::Bool(false)));
    let mut pieces = 0;
    let mut piece_scale = Vec3::ONE;
    let (mesh, fidelity) = if class == "MeshPart" {
        let id = mesh_id_prop(doc, r);
        let mut fid = enum_u32(doc.prop(r, "CollisionFidelity"))
            .unwrap_or(crate::collision::FIDELITY_DEFAULT);
        // A moving MeshPart collides as Studio's physics does: with the
        // convex pieces stored in its PhysicalConfigData, at the fidelity
        // they were made for (a place file doesn't save CollisionFidelity
        // for MeshParts: Studio takes it from the blob, so a Box blob is a
        // box). Anchored ones keep the decomposition of the mesh for now.
        if !anchored {
            fid = crate::physics_mesh::fidelity(doc, r).unwrap_or(fid);
            if let Some((crate::physics_mesh::Geometry::Pieces(p), pid)) = crate::physics_mesh::of_part_id(doc, r) {
                if p.fidelity == fid && pid != 0 {
                    pieces = pid;
                    let initial = vec3_of(doc.prop(r, "InitialSize")).unwrap_or(size);
                    piece_scale = crate::physics_mesh::scale(initial, size);
                }
            }
        }
        (
            (!id.is_empty()).then(|| std::sync::Arc::from(id.as_str())),
            fid,
        )
    } else if doc::is_a(class.as_str(), "PartOperation") {
        let mesh = rustudio_core::mesh::union_mesh(doc, r).map(|m| std::sync::Arc::from(m.id));
        // A union collides with the convex pieces Studio stored in its
        // PhysicalConfigData, at the fidelity they were made for (the file
        // has no CollisionFidelity for unions either), anchored or not. Its
        // own decomposition of the render mesh at Default turned a test place's
        // Graveyard ground (stored: PreciseConvexDecomposition, 22 pieces)
        // into one convex blob 63 studs across, on which its loose stones
        // never came to rest.
        let fid = crate::physics_mesh::fidelity(doc, r).unwrap_or(crate::collision::FIDELITY_DEFAULT);
        if let Some((crate::physics_mesh::Geometry::Pieces(p), pid)) = crate::physics_mesh::of_part_id(doc, r) {
            if p.fidelity == fid && pid != 0 {
                pieces = pid;
                let initial = vec3_of(doc.prop(r, "InitialSize")).unwrap_or(size);
                piece_scale = crate::physics_mesh::scale(initial, size);
            }
        }
        (mesh, fid)
    } else {
        (None, crate::collision::FIDELITY_BOX)
    };
    // Contacts use each part's own friction and elasticity, bodies each
    // part's own mass (Studio: the material's PhysicalProperties or the
    // part's CustomPhysicalProperties). Every part was Plastic at density
    // 0.7 here: a script's 20-mass platform (density 0.3125) weighed 44.8 on
    // its spring (checks/humanoid-physics probe T18).
    let props = phys_props(doc, r);
    Some((
        xf,
        Sig {
            anchored,
            collide,
            size,
            kind,
            mesh,
            fidelity,
            pieces,
            piece_scale,
            friction: props.friction,
            elasticity: props.elasticity,
            friction_weight: props.friction_weight,
            elasticity_weight: props.elasticity_weight,
            mass: if anchored { 0.0 } else { part_mass(doc, r).mass },
            massless: matches!(doc.prop(r, "Massless"), Some(Variant::Bool(true))),
        },
    ))
}

/// A MeshPart's collider by its CollisionFidelity (collision.rs): Box → its
/// box; Hull → the mesh's convex hull; Default / PreciseConvexDecomposition →
/// the convex decomposition. While a decomposition is still being computed
/// an anchored part collides with the mesh's own triangles and a moving one
/// with the hull; `pending` asks for a rebuild once it is ready.
fn mesh_shape(sig: &Sig) -> Option<(rp::SharedShape, bool)> {
    use crate::collision::{self as col, Lookup};
    let mesh_arc = sig.mesh.as_ref()?;
    let id = mesh_arc.as_ref();
    if sig.fidelity == col::FIDELITY_BOX {
        return None;
    }
    // Built shapes by (mesh, fidelity, exact size, anchored): a map's copies
    // of one asset share their collider shape (SharedShape is an Arc).
    // Building each one (convex hulls / a trimesh BVH) was ~2.7 s when the live place's
    // Giant map (48k parts) was cloned in.
    type Key = (std::sync::Arc<str>, u32, [u32; 3], bool);
    // An interim shape (decomposition still running) is reused until the
    // decomposition is ready.
    thread_local! {
        static SHAPES: std::cell::RefCell<HashMap<Key, (rp::SharedShape, bool)>> = Default::default();
    }
    let key: Key = (std::sync::Arc::clone(mesh_arc), sig.fidelity, sig.size.to_array().map(f32::to_bits), sig.anchored);
    if let Some((s, pending)) = SHAPES.with(|m| m.borrow().get(&key).cloned()) {
        if !pending || matches!(col::hulls(id, sig.fidelity), Lookup::Pending) {
            return Some((s, pending));
        }
    }
    let built = mesh_shape_uncached(sig, id);
    if let Some(b) = &built {
        SHAPES.with(|m| {
            let mut m = m.borrow_mut();
            let cap = if cfg!(target_os = "android") { 4096 } else { 50_000 };
            if m.len() >= cap {
                m.clear();
            }
            m.insert(key, b.clone());
        });
    }
    built
}

fn mesh_shape_uncached(sig: &Sig, id: &str) -> Option<(rp::SharedShape, bool)> {
    use crate::collision::{self as col, Lookup};

    if sig.fidelity == col::FIDELITY_HULL {
        return match col::hulls(id, col::FIDELITY_HULL) {
            Lookup::Ready(h) => col::shape_from_hulls(&h, sig.size)
                .or_else(|| col::hull_shape(id, sig.size))
                .map(|s| (s, false)),
            Lookup::Pending => col::hull_shape(id, sig.size).map(|s| (s, true)),
            Lookup::Unavailable => {
                if col::is_missing(id, col::FIDELITY_HULL) {
                    None
                } else {
                    col::hull_shape(id, sig.size).map(|s| (s, false))
                }
            }
        };
    }

    // Anchored PreciseConvexDecomposition uses the exact sanitized triangle mesh
    // so hollow rooms, arches, tunnels, caves, and imported high-poly static meshes
    // are walkable with zero invisible walls and no background VHACD stall.
    if sig.fidelity == col::FIDELITY_PRECISE && sig.anchored {
        if let Some(tri) = col::trimesh(id, sig.size) {
            return Some((tri, false));
        }
        // Trigger a missing-state check if mesh bytes haven't arrived yet; otherwise
        // fall back to convex hull when all triangles were degenerate.
        let _ = col::hulls(id, col::FIDELITY_HULL);
        if col::is_missing(id, col::FIDELITY_HULL) {
            return None;
        }
        return col::hull_shape(id, sig.size).map(|s| (s, false));
    }

    // RUSTUDIO_DETERMINISTIC=1 (test runs): wait for the decomposition, so the part has
    // its final shape from its first tick on every run (the workers finish on wall time).
    let found = if rbx_dom_weak::deterministic() {
        col::wait_ready(id, sig.fidelity, std::time::Duration::from_secs(60))
    } else {
        col::hulls(id, sig.fidelity)
    };
    let fallback_shape = || {
        if sig.anchored {
            col::trimesh(id, sig.size).or_else(|| col::hull_shape(id, sig.size))
        } else {
            col::hull_shape(id, sig.size)
        }
    };
    match found {
        Lookup::Ready(h) => col::shape_from_hulls(&h, sig.size)
            .or_else(fallback_shape)
            .map(|s| (s, false)),
        Lookup::Unavailable => {
            if col::is_missing(id, sig.fidelity) {
                None
            } else {
                fallback_shape().map(|s| (s, false))
            }
        }
        Lookup::Pending => {
            let interim = if sig.anchored {
                col::trimesh(id, sig.size).or_else(|| col::hull_shape(id, sig.size))
            } else {
                match col::hulls(id, col::FIDELITY_HULL) {
                    Lookup::Ready(h) => col::shape_from_hulls(&h, sig.size)
                        .or_else(|| col::hull_shape(id, sig.size)),
                    _ => col::hull_shape(id, sig.size),
                }
            };
            interim.map(|s| (s, true))
        }
    }
}

fn rounded_cylinders() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        crate::solver::kind() != crate::solver::SolverKind::Rapier
            && std::env::var("RUSTUDIO_SOLVER_ROUND_CYLINDERS").as_deref() != Ok("0")
    })
}

/// Fidelity key to poll in `collision::hulls` when a mesh collider is still
/// pending or awaiting asset bytes.
fn effective_poll_fidelity(sig: &Sig) -> u32 {
    if (sig.fidelity == crate::collision::FIDELITY_PRECISE && sig.anchored)
        || (!sig.collide && !sig.anchored)
    {
        crate::collision::FIDELITY_HULL
    } else {
        sig.fidelity
    }
}

/// The collider shape for a part, the shape's own offset inside the part,
/// and whether a better (mesh) shape is still on its way.
fn collider(sig: &Sig) -> (rp::ColliderBuilder, rp::Pose, bool) {
    let h = sig.size * 0.5;
    let pts = |list: &[[f32; 3]]| -> Vec<rp::Vector> {
        list.iter()
            .map(|p| rp::Vector::new(p[0] * h.x, p[1] * h.y, p[2] * h.z))
            .collect()
    };
    let mut offset = rp::Pose::IDENTITY;
    let mut pending = false;
    // A moving CanCollide=false mesh only reports touches (it never pushes
    // anything): it touches as its convex hull (reduced to 50 extreme
    // points), not its decomposition. A compound of convex pieces on a moving
    // body is re-bounded piece by piece every step: Place B's 25–60 client
    // tumbleweeds (an 11-hull non-colliding mesh each) cost ~10 ms a step
    // that way, 0.6 ms as hulls.
    // (A Box fidelity, or a mesh the caller dropped, keeps the box.)
    let stored = (sig.pieces != 0 && sig.mesh.is_some() && sig.fidelity != crate::collision::FIDELITY_BOX)
        .then(|| crate::physics_mesh::collider_shape(sig.pieces, sig.piece_scale, !sig.collide, sig.anchored))
        .flatten();
    let mesh = if let Some(s) = stored {
        Some((if sig.collide { s } else { crate::collision::touch_hull(&s) }, false))
    } else if !sig.collide
        && !sig.anchored
        && sig.mesh.is_some()
        && sig.fidelity != crate::collision::FIDELITY_BOX
    {
        let mut hull = sig.clone();
        hull.fidelity = crate::collision::FIDELITY_HULL;
        mesh_shape(&hull).map(|(s, p)| (crate::collision::touch_hull(&s), p))
    } else {
        mesh_shape(sig)
    };
    let b = match sig.kind {
        _ if mesh.is_some() => {
            let (shape, p) = mesh.expect("mesh shape");
            pending = p;
            rp::ColliderBuilder::new(shape)
        }
        1 => rp::ColliderBuilder::ball(h.min_element()),
        2 => {
            // Roblox cylinders run along X; rapier's along Y.
            offset = rp::Pose::from_parts(
                rp::Vector::ZERO,
                rp::Rotation::from_rotation_z(-std::f32::consts::FRAC_PI_2),
            );
            if rounded_cylinders() {
                // Studio, GEOM §4: the collision support
                // shape shrinks the core by 0.05 and dilates it by that margin.
                // Assembly mass still comes from the unrounded part geometry.
                const MARGIN: f32 = 0.05;
                let h = h.max(Vec3::splat(0.025));
                rp::ColliderBuilder::round_cylinder(
                    (h.x - MARGIN).max(0.0),
                    (h.y.min(h.z) - MARGIN).max(0.0),
                    MARGIN,
                )
            } else {
                rp::ColliderBuilder::cylinder(h.x, h.y.min(h.z))
            }
        }
        3 => rp::ColliderBuilder::convex_hull(&pts(&[
            [-1.0, -1.0, -1.0],
            [1.0, -1.0, -1.0],
            [1.0, -1.0, 1.0],
            [-1.0, -1.0, 1.0],
            [-1.0, 1.0, 1.0],
            [1.0, 1.0, 1.0],
        ]))
        .unwrap_or_else(|| rp::ColliderBuilder::cuboid(h.x, h.y, h.z)),
        4 => rp::ColliderBuilder::convex_hull(&pts(&[
            [-1.0, -1.0, -1.0],
            [1.0, -1.0, -1.0],
            [1.0, -1.0, 1.0],
            [-1.0, -1.0, 1.0],
            [1.0, 1.0, -1.0],
        ]))
        .unwrap_or_else(|| rp::ColliderBuilder::cuboid(h.x, h.y, h.z)),
        _ => {
            if let Some(id) = sig.mesh.as_deref() {
                if sig.fidelity != crate::collision::FIDELITY_BOX {
                    let check_fid = effective_poll_fidelity(sig);
                    let lk = crate::collision::hulls(id, check_fid);
                    if matches!(lk, crate::collision::Lookup::Pending)
                        || crate::collision::is_missing(id, check_fid)
                    {
                        pending = true;
                    }
                }
            }
            rp::ColliderBuilder::cuboid(h.x, h.y, h.z)
        }
    };
    // An off-centre union (GeometryService keeps the main part's CFrame):
    // its shape (mesh or Box fidelity) sits where its geometry is.
    // (Stored pieces are already placed about the part's CFrame.)
    let off = sig.mesh.as_deref().filter(|_| sig.pieces == 0).map(rustudio_core::mesh_bvh::union_offset).unwrap_or(Vec3::ZERO) * sig.size;
    if off != Vec3::ZERO {
        offset = rp::Pose::from_parts(rp::Vector::new(off.x, off.y, off.z), rp::Rotation::IDENTITY);
    }
    let b = b
        .friction(sig.friction)
        .restitution(sig.elasticity)
        .user_data(hum_body::weights_data(sig.friction_weight, sig.elasticity_weight))
        .density(mech::PART_DENSITY)
        .sensor(!sig.collide)
        .active_events(rp::ActiveEvents::COLLISION_EVENTS);
    (b, offset, pending)
}

/// In the client world a fixed collider moved by less than this (studs, and
/// 1 − |q·q'|) stays put; the server's follow every write exactly.
pub(super) const FOLLOWER_EPS_POS: f32 = 0.05;
pub(super) const FOLLOWER_EPS_ROT: f32 = 1e-6;

// ------------------------------------------------------------------ movers

/// Legacy BodyMovers act on their parent part; the mover constraints act on
/// Attachment0's parent part.
fn is_mover_class(class: &str) -> bool {
    matches!(
        class,
        "BodyForce"
            | "BodyThrust"
            | "BodyVelocity"
            | "BodyPosition"
            | "BodyGyro"
            | "BodyAngularVelocity"
            | "VectorForce"
            | "Torque"
            | "LinearVelocity"
            | "AlignPosition"
            | "AlignOrientation"
            | "AngularVelocity"
            | "RocketPropulsion"
    )
}

fn is_legacy_mover(class: &str) -> bool {
    class.starts_with("Body") || class == "RocketPropulsion"
}

/// Enum.ActuatorRelativeTo (and BodyThrust's part space).
#[derive(Debug, Clone, Copy, PartialEq)]
enum Frame {
    World,
    Att0,
    Att1,
    Part,
}

fn actuator_frame(v: Option<u32>) -> Frame {
    match v {
        Some(0) => Frame::Att0,
        Some(1) => Frame::Att1,
        _ => Frame::World,
    }
}

/// How a constraint's force (or torque) is capped.
#[derive(Debug, Clone, Copy)]
enum Limit {
    None,
    Magnitude(f32),
    /// Per-axis caps along the axes of a frame (ForceLimitMode.PerAxis).
    PerAxis(Vec3, Frame),
}

#[derive(Debug, Clone, Copy)]
enum Law {
    /// BodyForce (world, centre of mass), BodyThrust (part space, at
    /// `at` in part space), VectorForce (frame; at Attachment0 unless
    /// ApplyAtCenterOfMass).
    Force {
        force: Vec3,
        frame: Frame,
        at: Option<Vec3>,
        at_att0: bool,
    },
    Torque {
        torque: Vec3,
        frame: Frame,
    },
    BodyVelocity {
        vel: Vec3,
        max: Vec3,
        p: f32,
    },
    LinearVelocity {
        mode: u32,
        vel: Vec3,
        line: Vec3,
        line_vel: f32,
        plane_vel: [f32; 2],
        t1: Vec3,
        t2: Vec3,
        planar_max: Option<[f32; 2]>,
        frame: Frame,
        limit: Limit,
    },
    BodyPosition {
        pos: Vec3,
        max: Vec3,
        p: f32,
        d: f32,
    },
    /// `goal` None = Attachment1's position (TwoAttachment).
    AlignPosition {
        goal: Option<Vec3>,
        limit: Limit,
        max_vel: f32,
        resp: f32,
        rigid: bool,
    },
    BodyGyro {
        rot: Quat,
        max: Vec3,
        p: f32,
        d: f32,
    },
    /// `goal` None = Attachment1's orientation (TwoAttachment).
    AlignOrientation {
        goal: Option<Quat>,
        primary_only: bool,
        max_torque: f32,
        max_angvel: f32,
        resp: f32,
        rigid: bool,
    },
    BodyAngularVelocity {
        w: Vec3,
        max: Vec3,
        p: f32,
    },
    AngularVelocity {
        w: Vec3,
        frame: Frame,
        max: f32,
    },
    /// RocketPropulsion: idle until Fire() (`live::rocket_fired`), then flies
    /// at MaxSpeed toward Target + TargetOffset (thrust capped by MaxThrust)
    /// and turns its front to it (TurnP / TurnD, MaxTorque); within
    /// TargetRadius it stops and hovers where it is (Studio 0.705: the part
    /// halts, ReachedTarget fires once) until Abort().
    Rocket {
        target: Ref,
        offset: Vec3,
        radius: f32,
        max_speed: f32,
        max_thrust: f32,
        max_torque: Vec3,
        turn_p: f32,
        turn_d: f32,
    },
}

/// An unlimited LinearVelocity is a rigid velocity constraint in Roblox:
/// it holds its velocity exactly whatever the floor's friction, where a
/// force added before rapier's solver loses friction's share every step
/// (a box driven at 10 on a Plastic floor ran at 9.02). Each step the
/// velocity the drive meant to reach (`v_pred`) is compared with what came
/// out of the solver; the loss along the constrained axes that isn't a
/// contact holding the body back (wall / floor normals) is friction, and is
/// added to the next step's push (`make_up`, a velocity), so the body moves
/// at the target speed while touching the floor.
/// The most friction make-up per step, in g·h (Roblox's friction tops out at
/// 2; a load stacked on the body presses harder).
const LV_MAKE_UP_MAX_G: f32 = 4.0;

#[derive(Debug, Clone, Copy, Default)]
struct LvTrack {
    /// Orthonormal constrained axes (world), `n` of them.
    axes: [Vec3; 3],
    n: usize,
    /// The velocity the forces alone would give at the end of the step.
    v_pred: Vec3,
    make_up: Vec3,
    /// Seen in this step's apply_movers.
    live: bool,
}

#[derive(Debug, Clone, Copy)]
struct Mover {
    /// The mover instance itself.
    inst: Ref,
    /// The part it pushes (its assembly's body takes the force).
    part: Ref,
    att0: Option<Ref>,
    att1: Option<Ref>,
    law: Law,
}

fn ref_prop(doc: &Document, r: Ref, name: &str) -> Option<Ref> {
    match doc.prop(r, name)? {
        Variant::Ref(x) if x.is_some() => Some(x),
        _ => None,
    }
}

fn bool_prop(doc: &Document, r: Ref, name: &str, default: bool) -> bool {
    match doc.prop(r, name) {
        Some(Variant::Bool(b)) => b,
        _ => default,
    }
}

fn num(doc: &Document, r: Ref, name: &str, default: f32) -> f32 {
    f32_of(doc.prop(r, name))
        .filter(|v| !v.is_nan())
        .unwrap_or(default)
}

fn vec(doc: &Document, r: Ref, name: &str) -> Vec3 {
    vec_or(doc, r, name, Vec3::ZERO)
}

fn vec_or(doc: &Document, r: Ref, name: &str, default: Vec3) -> Vec3 {
    vec3_of(doc.prop(r, name))
        .filter(|v| !v.is_nan())
        .unwrap_or(default)
}

fn rot_prop(doc: &Document, r: Ref, name: &str) -> Quat {
    match doc.prop(r, name) {
        Some(Variant::CFrame(cf)) => {
            Quat::from_mat3(&Xform::from_cframe(&cf).orthonormalized().rot).normalize()
        }
        _ => Quat::IDENTITY,
    }
}

/// Reads a mover's settings. None = not a mover, outside Workspace,
/// disabled, or a constraint without Attachment0.
fn read_mover(doc: &Document, ws: Ref, r: Ref) -> Option<Mover> {
    let class = doc.class_of(r)?;
    let class = class.as_str();
    if !is_mover_class(class) || !doc.is_ancestor(ws, r) {
        return None;
    }
    let (part, att0) = if is_legacy_mover(class) {
        (doc.dom.get_by_ref(r)?.parent(), None)
    } else {
        if !bool_prop(doc, r, "Enabled", true) {
            return None;
        }
        let a0 = ref_prop(doc, r, "Attachment0")?;
        (doc.dom.get_by_ref(a0)?.parent(), Some(a0))
    };
    let att1 = if is_legacy_mover(class) {
        None
    } else {
        ref_prop(doc, r, "Attachment1")
    };
    let e = |name: &str| enum_u32(doc.prop(r, name));
    let inf = f32::INFINITY;
    // ForceLimitMode: Magnitude 0, PerAxis 1.
    let limit = |mag: &str, axes: &str, frame: Frame| -> Limit {
        if e("ForceLimitMode") == Some(1) {
            Limit::PerAxis(vec(doc, r, axes).abs(), frame)
        } else {
            Limit::Magnitude(num(doc, r, mag, inf).abs())
        }
    };
    let law = match class {
        "BodyForce" => Law::Force {
            force: vec(doc, r, "Force"),
            frame: Frame::World,
            at: None,
            at_att0: false,
        },
        "BodyThrust" => Law::Force {
            force: vec(doc, r, "Force"),
            frame: Frame::Part,
            at: Some(vec(doc, r, "Location")),
            at_att0: false,
        },
        "VectorForce" => Law::Force {
            force: vec(doc, r, "Force"),
            frame: actuator_frame(e("RelativeTo")),
            at: None,
            at_att0: !bool_prop(doc, r, "ApplyAtCenterOfMass", false),
        },
        "Torque" => Law::Torque {
            torque: vec(doc, r, "Torque"),
            frame: actuator_frame(e("RelativeTo")),
        },
        "BodyVelocity" => Law::BodyVelocity {
            vel: vec(doc, r, "Velocity"),
            max: vec_or(doc, r, "MaxForce", Vec3::splat(4000.0)).abs(),
            p: num(doc, r, "P", 1250.0),
        },
        "LinearVelocity" => {
            let frame = actuator_frame(e("RelativeTo"));
            let limited = bool_prop(doc, r, "ForceLimitsEnabled", true);
            let per_axis = e("ForceLimitMode") == Some(1);
            let plane = match doc.prop(r, "PlaneVelocity") {
                Some(Variant::Vector2(v)) => [v.x, v.y],
                _ => [0.0, 0.0],
            };
            let planar_max = match doc.prop(r, "MaxPlanarAxesForce") {
                Some(Variant::Vector2(v)) if limited && per_axis => Some([v.x.abs(), v.y.abs()]),
                _ => None,
            };
            Law::LinearVelocity {
                // VelocityConstraintMode: Line 0, Plane 1, Vector 2.
                mode: e("VelocityConstraintMode").unwrap_or(2),
                vel: vec(doc, r, "VectorVelocity"),
                line: vec(doc, r, "LineDirection"),
                line_vel: num(doc, r, "LineVelocity", 0.0),
                plane_vel: plane,
                t1: vec(doc, r, "PrimaryTangentAxis"),
                t2: vec(doc, r, "SecondaryTangentAxis"),
                planar_max,
                frame,
                limit: if limited {
                    limit("MaxForce", "MaxAxesForce", frame)
                } else {
                    Limit::None
                },
            }
        }
        "BodyPosition" => Law::BodyPosition {
            pos: vec_or(doc, r, "Position", Vec3::new(0.0, 50.0, 0.0)),
            max: vec_or(doc, r, "MaxForce", Vec3::splat(4000.0)).abs(),
            p: num(doc, r, "P", 10000.0),
            d: num(doc, r, "D", 1250.0),
        },
        "AlignPosition" => {
            // PositionAlignmentMode: OneAttachment 0, TwoAttachment 1.
            let one = e("Mode") == Some(0);
            let frame = actuator_frame(e("ForceRelativeTo"));
            Law::AlignPosition {
                goal: one.then(|| vec(doc, r, "Position")),
                limit: limit("MaxForce", "MaxAxesForce", frame),
                max_vel: num(doc, r, "MaxVelocity", inf).abs(),
                resp: num(doc, r, "Responsiveness", 10.0).max(0.0),
                rigid: bool_prop(doc, r, "RigidityEnabled", false),
            }
        }
        "BodyGyro" => Law::BodyGyro {
            rot: rot_prop(doc, r, "CFrame"),
            max: vec(doc, r, "MaxTorque").abs(),
            p: num(doc, r, "P", 3000.0),
            d: num(doc, r, "D", 500.0),
        },
        "AlignOrientation" => {
            // OrientationAlignmentMode: OneAttachment 0, TwoAttachment 1.
            let one = e("Mode") == Some(0);
            Law::AlignOrientation {
                goal: one.then(|| rot_prop(doc, r, "CFrame")),
                // AlignType.PrimaryAxisParallel (2), or the deprecated
                // PrimaryAxisOnly: only Attachment0's X axis is aligned.
                // Perpendicular / LookAt types are treated as AllAxes.
                primary_only: bool_prop(doc, r, "PrimaryAxisOnly", false)
                    || e("AlignType") == Some(2),
                max_torque: num(doc, r, "MaxTorque", inf).abs(),
                max_angvel: num(doc, r, "MaxAngularVelocity", inf).abs(),
                resp: num(doc, r, "Responsiveness", 10.0).max(0.0),
                rigid: bool_prop(doc, r, "RigidityEnabled", false),
            }
        }
        "BodyAngularVelocity" => Law::BodyAngularVelocity {
            w: vec(doc, r, "AngularVelocity"),
            max: vec(doc, r, "MaxTorque").abs(),
            p: num(doc, r, "P", 1250.0),
        },
        "AngularVelocity" => Law::AngularVelocity {
            w: vec(doc, r, "AngularVelocity"),
            frame: actuator_frame(e("RelativeTo")),
            max: num(doc, r, "MaxTorque", inf).abs(),
        },
        "RocketPropulsion" => Law::Rocket {
            target: ref_prop(doc, r, "Target").unwrap_or_else(Ref::none),
            offset: vec(doc, r, "TargetOffset"),
            radius: num(doc, r, "TargetRadius", 4.0).max(0.0),
            max_speed: num(doc, r, "MaxSpeed", 30.0).max(0.0),
            max_thrust: num(doc, r, "MaxThrust", 4000.0).abs(),
            max_torque: vec3_of(doc.prop(r, "MaxTorque"))
                .filter(|v| !v.is_nan())
                .unwrap_or(Vec3::new(4e5, 4e5, 0.0))
                .abs(),
            turn_p: num(doc, r, "TurnP", 3000.0),
            turn_d: num(doc, r, "TurnD", 500.0),
        },
        _ => return None,
    };
    Some(Mover {
        inst: r,
        part,
        att0,
        att1,
        law,
    })
}

/// A dynamic body's state as the movers see it.
struct BodyState {
    mass: f32,
    com: Vec3,
    v: Vec3,
    w: Vec3,
    /// World-space inertia tensor about the centre of mass.
    inertia: Mat3,
}

impl BodyState {
    fn of(b: &rp::RigidBody) -> Option<BodyState> {
        let mp = &b.mass_properties().local_mprops;
        let mass = mp.mass();
        if !(mass > 0.0 && mass.is_finite()) {
            return None;
        }
        let pose = xform(b.position());
        let local = mp.reconstruct_inertia_matrix();
        let col = |c: rp::Vector| Vec3::new(c.x, c.y, c.z);
        let il = Mat3::from_cols(col(local.x_axis), col(local.y_axis), col(local.z_axis));
        let inertia = pose.rot * il * pose.rot.transpose();
        if !inertia.is_finite() {
            return None;
        }
        Some(BodyState {
            mass,
            com: pose.pos + pose.rot * gv(mp.local_com),
            v: gv(b.linvel()),
            w: gv(b.angvel()),
            inertia,
        })
    }

    /// Torque that changes the angular velocity to `w_new` over one step.
    fn torque_for(&self, w_new: Vec3, h: f32) -> Vec3 {
        self.inertia * (w_new - self.w) / h
    }

    /// Implicit (backward Euler) angular servo: torque = p·θ + c·(ω_goal − ω_new) − d·ω_new,
    /// solved for ω_new so stiff gains stay stable at the step rate.
    fn angular_servo(&self, theta: Vec3, p: f32, d: f32, c: f32, w_goal: Vec3, h: f32) -> Vec3 {
        let a = self.inertia / h + Mat3::from_diagonal(Vec3::splat(p * h + d + c));
        let rhs = self.inertia * self.w / h + p * theta + c * w_goal;
        if a.determinant().abs() < 1e-12 {
            return Vec3::ZERO;
        }
        let w_new = a.inverse() * rhs;
        self.torque_for(w_new, h)
    }
}

/// Rotation vector (axis × angle, shortest way) taking `from` to `to`.
fn rot_error(from: Quat, to: Quat) -> Vec3 {
    let mut q = (to * from.inverse()).normalize();
    if q.w < 0.0 {
        q = -q;
    }
    q.to_scaled_axis()
}

/// One step of a critically damped spring of natural frequency `w` toward an
/// error `e` (implicit, so any `w` is stable): the new relative velocity.
fn critical(v_rel: Vec3, e: Vec3, w: f32, h: f32) -> Vec3 {
    (v_rel + h * w * w * e) / (1.0 + 2.0 * mech::ALIGN_DAMPING_RATIO * h * w + h * h * w * w)
}

fn clamp_axes(v: Vec3, max: Vec3) -> Vec3 {
    v.clamp(-max, max)
}

// ------------------------------------------------------------------ events

/// Collects contact start/stop events during a step.
#[derive(Default)]
struct Collector(Mutex<Vec<(rp::ColliderHandle, rp::ColliderHandle, bool)>>);

impl rp::EventHandler for Collector {
    fn handle_collision_event(
        &self,
        _: &rp::RigidBodySet,
        _: &rp::ColliderSet,
        event: rp::CollisionEvent,
        _: Option<&rp::ContactPair>,
    ) {
        let mut v = self.0.lock().unwrap_or_else(|e| e.into_inner());
        match event {
            rp::CollisionEvent::Started(a, b, _) => v.push((a, b, true)),
            rp::CollisionEvent::Stopped(a, b, _) => v.push((a, b, false)),
        }
    }

    fn handle_contact_force_event(
        &self,
        _: rp::Real,
        _: &rp::RigidBodySet,
        _: &rp::ColliderSet,
        _: &rp::ContactPair,
        _: rp::Real,
    ) {
    }

    fn handle_soft_body_tear_event(&self, _: &rp::SoftBodySet, _: &rp::SoftBodyTearEvent) {}
}

struct PartBody {
    /// The dynamic assembly this part rides on (None = fixed collider).
    asm: Option<u32>,
    collider: rp::ColliderHandle,
    /// The part's pose relative to its assembly's body.
    local: rp::Pose,
}

struct Assembly {
    body: rp::RigidBodyHandle,
    parts: Vec<Ref>,
}

/// The player's capsule (position = capsule centre).
#[derive(Debug, Clone, Copy, Default)]
pub struct CharBody {
    pub pos: Vec3,
    pub vel_y: f32,
    pub grounded: bool,
    /// The Humanoid controller's velocity (round 22; vel.y is its own).
    pub vel: Vec3,
    /// The floor rays found a floor last step (they reach further then).
    pub had_floor: bool,
    /// Still rising from a jump (the floor doesn't hold it until it falls).
    pub jump_rise: bool,
    /// Seconds since the floor last held it (coyote time: a jump still
    /// takes off this soon after walking off a ledge).
    pub air_time: f32,
    /// It has come down onto its floor (root within HUMANOID_LAND_GAP of
    /// floor + hip): the floor rays reach well below the feet, but a jump
    /// only takes off once it has landed, not while falling into range.
    pub standing: bool,
    /// The next jump takes off whatever the floor (leaving a truss or a
    /// seat); cleared each move_humanoid.
    pub free_jump: bool,
    /// Diagonal impulse on leaving a ladder, consumed by move_humanoid.
    pub climb_jump: Option<Vec3>,
    /// The wall its body box last pushed against (outward normal).
    pub wall: Option<Vec3>,
    /// That wall's friction against the character's Plastic (Roblox's mix).
    pub wall_friction: f32,
    /// It walked into that wall on a floor and bounces off it (the mean
    /// friction), rather than being held flush (round 26).
    pub wall_bounce: bool,
    /// Jumping: the take-off speed is held for this long more against a
    /// wall (Studio's Jumping step re-applies it, round 26).
    pub jump_hold: f32,
    /// … the take-off speed.
    pub jump_speed: f32,
    /// After a jump against a wall: its friction brakes the rise this long.
    pub wall_grip: f32,
    /// The walk is a Plane LinearVelocity's (unlimited force, world): the
    /// root's horizontal velocity is held to it exactly, on slopes, against
    /// walls and in the air, as Roblox's solver does (Place A's pmove reads it
    /// back each frame; a Humanoid walk turned into a ramp's plane came
    /// back slower and with any sideways part grown, and fed back in).
    pub walk_exact: bool,
}

#[derive(Default)]
pub struct StepResult {
    /// Parts that moved (their CFrame is already written to the doc).
    pub moved: Vec<(Ref, Xform)>,
    /// (part, other part, started) contact changes.
    pub touches: Vec<(Ref, Ref, bool)>,
    /// Parts that fell below FallenPartsDestroyHeight.
    pub fallen: Vec<Ref>,
}

/// The world-tick budget prepared from one frame's script and document changes.
pub struct PhysicsFrame {
    doc_id: u64,
    journal_pos: u64,
    h: f32,
    max_steps: usize,
    due: f32,
    stepped: bool,
    /// 60 Hz frames of elapsed time the frame budget dropped.
    owed: u32,
    /// A real-time batch: the environmental throttle adapts to its cost.
    adaptive: bool,
}

type PhysicsJobOutput = (Box<Physics>, PhysicsFrame, Vec<(&'static str, f64, u64)>);

/// One in-flight frame of the server's simulation. The job owns the world
/// and leaves DOM and Lua access to the caller.
pub struct PhysicsJob {
    result: std::sync::mpsc::Receiver<std::thread::Result<PhysicsJobOutput>>,
    hurry: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// The frame's own ticks done so far, of `planned`.
    progress: std::sync::Arc<std::sync::atomic::AtomicU32>,
    planned: u32,
    /// Wall ms of a full tick and of a hurried one (moving averages when it started).
    full_ms: f32,
    hurried_ms: f32,
}

impl PhysicsJob {
    /// The next frame wants the world now (play.rs, at the publication boundary): the
    /// job steps only the Humanoid assemblies for the rest of its ticks and leaves the
    /// environment's share owed (`Physics::advance_world`), so it finishes within about
    /// one tick. Studio's client steps its character apart from the server's world;
    /// here both share one world, so the world yields to the character instead.
    pub fn hurry(&self) {
        self.hurry.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    /// Consume a completed job at the publication boundary.
    pub fn try_join(&self) -> Option<(Box<Physics>, PhysicsFrame)> {
        let start = std::time::Instant::now();
        let result = match self.result.try_recv() {
            Ok(result) => result,
            Err(std::sync::mpsc::TryRecvError::Empty) => return None,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => panic!("physics worker disconnected"),
        };
        Some(Self::finish_join(start, result))
    }

    /// Whether hurrying the unfinished job gets the frame its world sooner: always once
    /// its own ticks are done (it is catching up the environment); before that, when
    /// the rest of its ticks would take more than RUSTUDIO_PHYSICS_HURRY_MIN_MS (2) longer
    /// in full than hurried. A world whose Humanoid-only ticks cost about what its full
    /// ones do (a test place: ~100 NPCs, little else awake) is waited for as before.
    pub fn should_hurry(&self) -> bool {
        let done = self.progress.load(std::sync::atomic::Ordering::Relaxed);
        if done >= self.planned {
            return true;
        }
        let saving = (self.planned - done) as f32 * (self.full_ms - self.hurried_ms);
        saving > hurry_min_ms()
    }

    /// Wait for the world when stopping or reading a final benchmark snapshot.
    pub fn join(self) -> (Box<Physics>, PhysicsFrame) {
        let start = std::time::Instant::now();
        let result = self.result.recv().expect("physics worker disconnected");
        Self::finish_join(start, result)
    }

    fn finish_join(
        start: std::time::Instant,
        result: std::thread::Result<PhysicsJobOutput>,
    ) -> (Box<Physics>, PhysicsFrame) {
        rustudio_core::bench::add("physics_join_wall", start.elapsed().as_secs_f64() * 1000.0, 1);
        let (world, frame, sections) = result.unwrap_or_else(|panic| std::panic::resume_unwind(panic));
        for (name, work, calls) in sections {
            rustudio_core::bench::add(name, work, calls);
        }
        (world, frame)
    }
}

pub struct Physics {
    world: rp::PhysicsWorld,
    parts: rustc_hash::FxHashMap<Ref, PartBody>,
    asms: HashMap<u32, Assembly>,
    next_asm: u32,
    by_collider: rustc_hash::FxHashMap<rp::ColliderHandle, Ref>,
    /// Full rebuilds index the batch together in `prime`.
    query_live: bool,
    /// The parts whose overlaps something hears (play.rs `sync_touch_interest`); None:
    /// every part's (no runtime tells). See `apply_touch_quiet`.
    touch_parts: Option<rustc_hash::FxHashSet<Ref>>,
    touch_refresh: bool,
    /// Newly registered colliders awaiting touch filtering.
    touch_pending: Vec<rp::ColliderHandle>,
    /// Rigid joints: joint → (Part0, Part1), and part → its joints.
    joints: HashMap<Ref, (Ref, Ref)>,
    adj: HashMap<Ref, Vec<Ref>>,
    collector: Collector,
    accum: f32,
    /// Parts the physics leaves alone (the character's own parts).
    pub skip: HashSet<Ref>,
    /// Parts of a dead character (play.rs `kill_character`): loose bodies, their
    /// HumanoidRootPart free to turn like every other part (lane DEATH: Studio's
    /// root tips with the torso it rests on, probe T14srv_parts).
    pub dead_parts: HashSet<Ref>,
    /// Parts another simulation moves (the client's copies of what the
    /// server simulates): fixed colliders here, moved by their CFrame
    /// writes (see physics_client.rs).
    external: HashSet<Ref>,
    /// Bumped whenever a dynamic body is added or removed.
    dyn_version: u64,
    /// RUSTUDIO_SOLVER=studio: the connector descriptions of the last frame and what
    /// each was read from (physics_joints.rs `studio_constraints`).
    pub(super) sj_cache: Option<joints::SjCache>,
    /// How far a fixed collider may lag its part's CFrame (studs, rotation):
    /// exact on the server, FOLLOWER_EPS_* in the client world.
    pub(super) follower_eps: (f32, f32),
    /// Parts built since last taken (recorded only when Some: the client).
    fresh: Option<Vec<Ref>>,
    /// Parts to re-check on the next sync (e.g. after `skip` changed).
    queued: HashSet<Ref>,
    /// Mesh parts colliding with a stand-in until their decomposition is ready.
    mesh_pending: HashMap<Ref, (std::sync::Arc<str>, u32)>,
    /// Off-centre unions' shape offsets (mesh_bvh::union_offset), kept for
    /// teleports.
    union_offsets: HashMap<rp::ColliderHandle, rp::Pose>,
    mesh_checked: Option<std::time::Instant>,
    controller: KinematicCharacterController,
    /// The Humanoid's body box mover (no steps, no snapping: the floor
    /// rays and the hip spring do that, as in Studio).
    hum_controller: KinematicCharacterController,
    /// Velocities scripts gave anchored parts (a conveyor's
    /// AssemblyLinearVelocity carries what stands on it).
    anchored_vel: HashMap<Ref, Vec3>,
    /// Velocities scripts gave parts the physics hasn't built yet (made
    /// this frame): applied once their body exists (frames left to wait).
    pending_vel: HashMap<Ref, (Vec3, u8)>,
    /// The same for angular impulses (accumulated spin, frames waited).
    pending_spin: HashMap<Ref, (Vec3, u8)>,
    /// Anchored parts whose collider is where (and how big) the client has
    /// them, by server part: the client's pose and Size (follow_client;
    /// build() keeps them through rebuilds).
    client_over: HashMap<Ref, (Xform, Vec3)>,
    /// Parts the last sync moved for the server (their client marks are
    /// the same moves, replicated: follow_client skips them).
    server_moved: HashSet<Ref>,
    pub gravity: f32,
    /// Workspace.FallenPartsDestroyHeight (default -500): a moved part below it is reported in
    /// `StepResult::fallen` (both solvers).
    pub fallen_height: f32,
    pub steps: u64,
    /// Assemblies rebuilt by journal syncs (for the perf check).
    pub rebuilt: u64,
    /// Body movers and mover constraints under Workspace, by instance.
    movers: HashMap<Ref, Mover>,
    /// RopeConstraints seen under Workspace (apply_ropes walks only these).
    pub(super) ropes: HashSet<Ref>,
    /// Hinge / BallSocket / Prismatic / … constraints under Workspace and
    /// the joints made for them (physics_joints.rs).
    joint_cons: HashSet<Ref>,
    live_joints: HashMap<Ref, joints::LiveJoint>,
    /// Whether `sv.contacts.no_collide` needs rebuilding in `apply_joints`.
    pub(super) no_collide_dirty: bool,
    /// Last `(dyn_version, bodies.len(), colliders.len(), seat_sig)` used for `no_collide`.
    pub(super) no_collide_sig: (u64, usize, usize, u64),
    /// The fixed body anchored constraint ends hang on.
    ground: Option<rp::RigidBodyHandle>,
    /// Bodies that carry mover forces from the last step (reset each step).
    pushed: HashSet<rp::RigidBodyHandle>,
    /// Each pushed body's mover force and torque last step: a push that
    /// changes keeps (or wakes) the body awake, a steady one lets it sleep.
    pushed_last: HashMap<rp::RigidBodyHandle, (Vec3, Vec3)>,
    /// Bodies driven by an unlimited LinearVelocity, for its friction
    /// make-up (see `track_velocity_constraints`).
    lv_track: HashMap<rp::RigidBodyHandle, LvTrack>,
    /// Workspace.Terrain and its fixed triangle-mesh colliders, keyed by 32³ chunk
    /// so terrain edits only rebuild touched chunks.
    terrain: Option<Ref>,
    terrain_chunk_colliders: HashMap<[i32; 3], (Vec<rp::ColliderHandle>, usize)>,
    terrain_tris: usize,
    /// The terrain's voxels, kept for water (Humanoid swimming).
    voxels: Option<terrain::Voxels>,
    /// PhysicsService collision groups (shared with the session's runtimes)
    /// and the version last applied to the colliders.
    pub groups: rustudio_core::collision_groups::Shared,
    groups_seen: u64,
    /// The player character's CollisionGroup (its HumanoidRootPart's).
    pub char_group: String,
    /// Humanoid characters as dynamic assemblies (physics_humanoid.rs).
    pub hums: hum_body::Hums,
    /// RUSTUDIO_SOLVER=studio: the player's character and the client's own loose parts
    /// (physics_client_link.rs).
    pub(crate) link: client_link::Link,
    /// The loose bodies the player's client owns besides its character
    /// (SetNetworkOwner(player)), set by Play each frame: their client-side
    /// CFrame writes move them here (`follow_client`).
    pub client_owned: HashSet<rp::RigidBodyHandle>,
    /// RUSTUDIO_SOLVER=studio: the Studio solver port steps the bodies and
    /// rapier only finds the contacts (src/solver). None = rapier's pipeline.
    pub studio: Option<Box<crate::solver::StudioSolver>>,
    /// RUSTUDIO_SOLVER_STATS=1: bodies / contacts / islands counted after
    /// every world step (either solver; checks/humanoid-physics/solver/perf.sh).
    census: Option<Box<crate::solver::Census>>,
    /// Workspace.PhysicsEnvironmentalThrottle and its adaptive level (throttle.rs).
    throttle: crate::throttle::Throttle,
    /// Play steps by wall time (not --fixed-dt): the throttle may adapt.
    realtime: bool,
    /// Set by `PhysicsJob::hurry` while this world runs as a job.
    hurry: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// The running job's own ticks done (`PhysicsJob::should_hurry`).
    progress: std::sync::Arc<std::sync::atomic::AtomicU32>,
    /// Wall ms of a full tick and of a hurried one (moving averages).
    tick_full_ms: f32,
    tick_hurried_ms: f32,
    /// 240 Hz ticks of environment time that hurried frames still owe (`advance_world`).
    env_owed: u32,
    /// The current 60 Hz frame's environment sits out for a hurried frame (owed).
    env_hurried: bool,
    /// 60 Hz frames since the environment last stepped a tick.
    env_starved: u32,
    /// VehicleSeats currently under Workspace (O(1) skip in `apply_vehicle_seats`).
    vehicle_seats: HashSet<Ref>,
    /// Reusable per-frame scratch buffers to avoid hot-loop heap allocations.
    scratch_edited: HashSet<Ref>,
    scratch_edited_trees: HashSet<Ref>,
    scratch_skip_bodies: HashSet<rp::RigidBodyHandle>,
    scratch_moved: Vec<Ref>,
    scratch_movers: HashSet<Ref>,
    scratch_attachments: HashSet<Ref>,
    scratch_fc_changed: Vec<Ref>,
    scratch_fc_trees: Vec<Ref>,
    scratch_fc_collide: Vec<Ref>,
    scratch_fc_seen: HashSet<Ref>,
    scratch_mover_out: Vec<(rp::RigidBodyHandle, Vec3, Vec3)>,
    scratch_mover_states: HashMap<rp::RigidBodyHandle, BodyState>,
    scratch_mover_totals: HashMap<rp::RigidBodyHandle, Vec3>,
    scratch_mover_push: HashMap<rp::RigidBodyHandle, (Vec3, Vec3)>,
}

/// Environment ticks owed at most (Play's 1/15 s game-step cap); older ones are lost, as a
/// throttled frame's are.
const ENV_OWED_MAX: u32 = (mech::MAX_FRAME_DT * mech::PHYSICS_HZ) as u32;
/// Frames the environment may sit out in a row before a hurried job still catches up
/// one frame of it: Studio's highest throttle level steps it one frame in 16
/// (throttle.rs).
const ENV_STARVE_MAX: u32 = 15;

/// The bodies of the Humanoid assemblies (the throttle's exempt set, throttle.rs): each
/// Humanoid's body and, seated on a loose seat, the seat's body (the SeatWeld makes the
/// vehicle part of the character's assembly in Studio; here they are two bodies joined).
fn humanoid_assemblies<'a>(
    hums: &'a hum_body::Hums,
    parts: &'a rustc_hash::FxHashMap<Ref, PartBody>,
    asms: &'a HashMap<u32, Assembly>,
) -> impl Iterator<Item = rp::RigidBodyHandle> + 'a {
    hums.by_model.values().flat_map(move |hb| {
        let seat = match hb.seat {
            Some((part, Some(_))) => parts.get(&part).and_then(|pb| pb.asm).and_then(|id| asms.get(&id)).map(|a| a.body),
            _ => None,
        };
        std::iter::once(hb.body).chain(seat)
    })
}

/// RUSTUDIO_PHYSICS_HURRY=0: a publication waits for the whole world's batch (A/B).
pub fn hurry_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("RUSTUDIO_PHYSICS_HURRY").as_deref() != Ok("0"))
}

/// RUSTUDIO_PHYSICS_CATCHUP=0: a hurried frame's environment ticks are lost, as a
/// throttled frame's are, instead of owed (A/B).
fn catch_up_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var("RUSTUDIO_PHYSICS_CATCHUP").as_deref() != Ok("0"))
}

/// RUSTUDIO_PHYSICS_HURRY_MIN_MS: the least saving a hurry must promise
/// (`PhysicsJob::should_hurry`).
fn hurry_min_ms() -> f32 {
    static M: std::sync::OnceLock<f32> = std::sync::OnceLock::new();
    *M.get_or_init(|| std::env::var("RUSTUDIO_PHYSICS_HURRY_MIN_MS").ok().and_then(|v| v.parse().ok()).unwrap_or(2.0))
}

fn ema(avg: &mut f32, ms: f32) {
    *avg = if *avg == 0.0 { ms } else { 0.8 * *avg + 0.2 * ms };
}

/// `A/B/C`: find_named one segment at a time.
fn find_path(doc: &Document, from: Ref, path: &str) -> Option<Ref> {
    path.split('/').try_fold(from, |at, seg| doc.find_named(at, seg))
}

fn tick_dump_on() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RUSTUDIO_TICK_DUMP").is_some())
}

/// The world step: Studio's 1/240 s. (hz, iterations, max steps a frame)
/// RUSTUDIO_HUM_DEBUG is set (read once: the Humanoid paths asked the
/// environment per character per step).
pub fn hum_debug() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RUSTUDIO_HUM_DEBUG").is_some())
}

pub fn step_rate() -> (f32, usize, usize) {
    (mech::PHYSICS_HZ, mech::PHYSICS_SUBSTEPS, mech::MAX_PHYSICS_STEPS)
}

fn new_world(gravity: f32) -> rp::PhysicsWorld {
    let mut world = rp::PhysicsWorld::new();
    world.gravity = rp::Vector::new(0.0, -gravity, 0.0);
    let (hz, iters, _) = step_rate();
    world.integration_parameters.dt = 1.0 / hz;
    world.integration_parameters.num_solver_iterations = iters;
    // rapier's tolerances and sleep thresholds assume metre-sized objects;
    // Roblox parts are measured in studs with 20× Earth gravity.
    world.integration_parameters.length_unit = mech::PHYSICS_LENGTH_UNIT;
    world.physics_pipeline.counters.enable();
    world
}

impl Physics {
    pub fn new(doc: &mut Document) -> Self {
        Self::new_skipping(doc, HashSet::default())
    }

    /// A world that leaves `skip` out from the start (the client's: its
    /// replicated parts come in only near its own bodies, physics_client.rs).
    pub fn new_skipping(doc: &mut Document, skip: HashSet<Ref>) -> Self {
        let gravity = doc
            .workspace()
            .and_then(|w| f32_of(doc.prop(w, "Gravity")))
            .unwrap_or(mech::GRAVITY);
        let controller = KinematicCharacterController {
            up: rp::Vector::Y,
            offset: CharacterLength::Absolute(mech::CHARACTER_HOVER),
            slide: true,
            autostep: Some(CharacterAutostep {
                max_height: CharacterLength::Absolute(mech::CHARACTER_STEP_HEIGHT),
                min_width: CharacterLength::Absolute(0.3),
                include_dynamic_bodies: true,
            }),
            max_slope_climb_angle: mech::MAX_SLOPE_DEG.to_radians(),
            min_slope_slide_angle: mech::MAX_SLOPE_DEG.to_radians(),
            snap_to_ground: Some(CharacterLength::Absolute(0.5)),
            ..Default::default()
        };
        let hum_controller = KinematicCharacterController {
            up: rp::Vector::Y,
            offset: CharacterLength::Absolute(mech::HUMANOID_BOX_SKIN),
            slide: true,
            autostep: None,
            max_slope_climb_angle: mech::HUMANOID_BOX_CLIMB_DEG.to_radians(),
            // (any slope: at 90° a wall counted as one not to slide down, and a
            // body pressed into it hung there — round 23)
            min_slope_slide_angle: 1f32.to_radians(),
            snap_to_ground: None,
            ..Default::default()
        };
        let mut p = Physics {
            world: new_world(gravity),
            hum_controller,
            anchored_vel: HashMap::default(),
            pending_vel: HashMap::default(),
            pending_spin: HashMap::default(),
            client_over: HashMap::default(),
            server_moved: HashSet::default(),
            parts: Default::default(),
            asms: HashMap::default(),
            next_asm: 0,
            by_collider: Default::default(),
            query_live: true,
            touch_parts: None,
            touch_refresh: false,
            touch_pending: Vec::new(),
            joints: HashMap::default(),
            adj: HashMap::default(),
            collector: Collector::default(),
            accum: 0.0,
            skip: HashSet::default(),
            dead_parts: HashSet::default(),
            external: HashSet::default(),
            dyn_version: 0,
            sj_cache: None,
            follower_eps: (1e-5, 1e-9),
            fresh: None,
            queued: HashSet::default(),
            mesh_pending: HashMap::default(),
            union_offsets: HashMap::default(),
            mesh_checked: None,
            controller,
            gravity,
            fallen_height: mech::FALLEN_PARTS_HEIGHT,
            steps: 0,
            rebuilt: 0,
            movers: HashMap::default(),
            ropes: HashSet::default(),
            joint_cons: HashSet::default(),
            live_joints: HashMap::default(),
            no_collide_dirty: true,
            no_collide_sig: (0, 0, 0, 0),
            ground: None,
            pushed: HashSet::default(),
            pushed_last: HashMap::default(),
            lv_track: HashMap::default(),
            terrain: None,
            terrain_chunk_colliders: HashMap::default(),
            terrain_tris: 0,
            voxels: None,
            groups: rustudio_core::collision_groups::shared(),
            groups_seen: 0,
            char_group: rustudio_core::collision_groups::DEFAULT.to_string(),
            hums: Default::default(),
            link: Default::default(),
            client_owned: HashSet::default(),
            studio: (crate::solver::kind() != crate::solver::SolverKind::Rapier).then(|| Box::new(crate::solver::StudioSolver::new(crate::solver::kind()))),
            census: std::env::var_os("RUSTUDIO_SOLVER_STATS").is_some().then(Default::default),
            throttle: Default::default(),
            realtime: false,
            hurry: Default::default(),
            progress: Default::default(),
            tick_full_ms: 0.0,
            tick_hurried_ms: 0.0,
            env_owed: 0,
            env_hurried: false,
            env_starved: 0,
            vehicle_seats: HashSet::default(),
            scratch_edited: HashSet::default(),
            scratch_edited_trees: HashSet::default(),
            scratch_skip_bodies: HashSet::default(),
            scratch_moved: Vec::new(),
            scratch_movers: HashSet::default(),
            scratch_attachments: HashSet::default(),
            scratch_fc_changed: Vec::new(),
            scratch_fc_trees: Vec::new(),
            scratch_fc_collide: Vec::new(),
            scratch_fc_seen: HashSet::default(),
            scratch_mover_out: Vec::new(),
            scratch_mover_states: HashMap::default(),
            scratch_mover_totals: HashMap::default(),
            scratch_mover_push: HashMap::default(),
        };
        p.skip = skip;
        // Start reading the journal from here.
        let _ = doc.marks_for(doc::Reader::Physics);
        p.reconcile(doc);
        p
    }

    fn workspace_of(doc: &Document) -> Option<Ref> {
        doc.workspace()
    }

    /// A part the simulation should hold: a BasePart under Workspace, not skipped.
    fn wanted(&self, doc: &Document, ws: Ref, r: Ref) -> bool {
        !self.skip.contains(&r)
            && doc
                .class_of(r)
                .is_some_and(|c| c != "Terrain" && doc::is_a(&c, "BasePart"))
            && doc.is_ancestor(ws, r)
    }

    /// Full rebuild from the document.
    pub fn reconcile(&mut self, doc: &Document) {
        self.world = new_world(self.gravity);
        // The new arenas can reuse old handle values. Preserve solver
        // configuration and clock phase while discarding per-world records.
        if let Some(solver) = self.studio.as_mut() {
            let mut fresh = crate::solver::StudioSolver::new(solver.path);
            fresh.cfg = solver.cfg.clone();
            fresh.ticks = solver.ticks;
            fresh.throttled = solver.throttled;
            **solver = fresh;
        }
        self.sj_cache = None;
        self.link.new_world();
        self.client_owned.clear();
        self.touch_pending.clear();
        self.mesh_pending.clear();
        self.mesh_checked = None;
        self.union_offsets.clear();
        self.pushed_last.clear();
        self.lv_track.clear();
        self.parts.clear();
        self.asms.clear();
        self.dyn_version += 1;
        self.by_collider.clear();
        self.joints.clear();
        self.adj.clear();
        self.movers.clear();
        self.ropes.clear();
        self.joint_cons.clear();
        self.live_joints.clear();
        self.no_collide_dirty = true;
        self.vehicle_seats.clear();
        self.ground = None;
        self.pushed.clear();
        self.terrain_chunk_colliders.clear();
        self.terrain_tris = 0;
        self.terrain = None;
        // The world is new: characters' bodies are built again by their owner.
        self.hums.new_world();
        let Some(ws) = Self::workspace_of(doc) else {
            return;
        };
        let mut seeds = HashSet::default();
        for i in doc.dom.descendants_of(ws) {
            let r = i.referent();
            if i.class == "RopeConstraint" || i.class == "RodConstraint" {
                self.ropes.insert(r);
            } else if joints::is_joint_constraint(&i.class) {
                self.joint_cons.insert(r);
            }
            if is_rigid_joint(&i.class) {
                self.read_joint(doc, ws, r);
            } else if is_mover_class(&i.class) {
                if let Some(m) = read_mover(doc, ws, r) {
                    self.movers.insert(r, m);
                }
            } else if i.class != "Terrain"
                && doc::is_a(&i.class, "BasePart")
                && !self.skip.contains(&r)
            {
                if i.class == "VehicleSeat" {
                    self.vehicle_seats.insert(r);
                }
                seeds.insert(r);
            } else if i.class == "VehicleSeat" {
                self.vehicle_seats.insert(r);
            }
        }
        if let Some(sv) = self.studio.as_mut() {
            // A fat leaf stays valid while the real AABB fits inside it;
            // animated limbs can move without rewriting the map's query tree.
            self.world.broad_phase.adaptive_change_detection_margin = true;
            // Workspace.PhysicsSteppingMethod is authored in Studio. Default
            // and Adaptive keep three assembly rates, Fixed uses only 240 Hz.
            sv.cfg.max_level = if enum_u32(doc.prop(ws, "PhysicsSteppingMethod")) == Some(1) {
                1
            } else {
                crate::solver::Config::default().max_level
            };
            // Part serials for the solver's pair order (narrow.rs `first_is_a`).
            sv.number_parts(doc.dom.descendants_of(ws).map(|i| i.referent()));
        }
        self.query_live = false;
        self.build(doc, ws, seeds);
        self.build_terrain(doc);
        self.prime();
        self.query_live = true;
    }

    fn prime(&mut self) {
        if self.studio.is_some() {
            // The Studio solver owns islands and sleep: rapier's pipeline never
            // runs, so its island manager stays empty (crates/rustudio-physics/src/solver/step.rs).
            self.world.detect_collisions(&(), &self.collector);
        } else {
            self.world.integration_parameters.dt = 1e-6;
            self.world.step_with_events(&(), &self.collector);
            self.world.integration_parameters.dt = 1.0 / step_rate().0;
        }
        self.collector
            .0
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    /// (Re)reads a joint's parts; returns the parts it joined before and after.
    fn read_joint(&mut self, doc: &Document, ws: Ref, j: Ref) -> Vec<Ref> {
        let mut touched = Vec::new();
        if let Some((a, b)) = self.joints.remove(&j) {
            for p in [a, b] {
                if let Some(list) = self.adj.get_mut(&p) {
                    list.retain(|x| *x != j);
                }
                touched.push(p);
            }
        }
        let class = doc.class_of(j);
        // A kinematic AnimationConstraint (Studio's upgraded avatar joint)
        // holds its parts like a Motor6D; its parts come from its attachments.
        let animc = class.is_some_and(|c| c == "AnimationConstraint")
            && !matches!(doc.prop(j, "IsKinematic"), Some(Variant::Bool(false)));
        let rigid = if class.is_some_and(|c| c == "AnimationConstraint") {
            animc
        } else {
            class.is_some_and(|c| is_rigid_joint(&c))
        };
        let live = rigid && doc.is_ancestor(ws, j) && joint_enabled(doc, j);
        if live {
            let parts = if animc {
                joint_frames(doc, j).map(|(a, b, _, _)| (a, b))
            } else {
                joint_parts(doc, j)
            };
            if let Some((a, b)) = parts
            {
                if a.is_some() && b.is_some() && a != b {
                    self.joints.insert(j, (a, b));
                    self.adj.entry(a).or_default().push(j);
                    self.adj.entry(b).or_default().push(j);
                    touched.extend([a, b]);
                }
            }
        }
        touched
    }

    fn neighbours(&self, r: Ref) -> impl Iterator<Item = Ref> + '_ {
        self.adj.get(&r).into_iter().flatten().filter_map(move |j| {
            self.joints
                .get(j)
                .map(|(a, b)| if *a == r { *b } else { *a })
        })
    }

    /// Removes a part's collider (and its assembly's body once empty).
    fn drop_part(&mut self, r: Ref) {
        self.mesh_pending.remove(&r);
        let Some(pb) = self.parts.remove(&r) else {
            return;
        };
        self.by_collider.remove(&pb.collider);
        if let Some(sv) = self.studio.as_mut() {
            sv.support_changed(pb.collider);
        }
        self.world.remove_collider(pb.collider);
        self.no_collide_dirty = true;
        if let Some(id) = pb.asm {
            self.dyn_version += 1;
            if let Some(a) = self.asms.get_mut(&id) {
                a.parts.retain(|x| *x != r);
                if a.parts.is_empty() {
                    let body = a.body;
                    self.asms.remove(&id);
                    self.world.remove_body(body);
                }
            }
        }
    }

    /// Rebuilds the assemblies around `seeds`: everything welded to them and
    /// everything that shared an assembly with them.
    fn build(&mut self, doc: &Document, ws: Ref, seeds: HashSet<Ref>) {
        // 1. Close over welds and old assemblies.
        let b1 = rustudio_core::bench::scope("pb_close");
        let mut all: HashSet<Ref> = HashSet::default();
        // (Sets are walked in ref order: with RUSTUDIO_DETERMINISTIC refs follow
        // creation order, and rapier's arena indices — the solver's body and contact
        // order — come out the same on every run.)
        let mut stack: Vec<Ref> = seeds.iter().copied().collect();
        stack.sort_unstable_by_key(|r| rbx_dom_weak::ref_order(*r));
        while let Some(r) = stack.pop() {
            if !all.insert(r) {
                continue;
            }
            if let Some(id) = self.parts.get(&r).and_then(|p| p.asm) {
                if let Some(a) = self.asms.get(&id) {
                    stack.extend(a.parts.iter().copied());
                }
            }
            // Keep the existing fixed part as support in the rebuilt
            // group without walking its other welds.
            if !seeds.contains(&r)
                && self.parts.get(&r).is_some_and(|p| p.asm.is_none())
                && self.wanted(doc, ws, r)
                && (self.external.contains(&r) || matches!(doc.prop(r, "Anchored"), Some(Variant::Bool(true))))
            {
                continue;
            }
            stack.extend(self.neighbours(r));
        }
        drop(b1);
        let b2 = rustudio_core::bench::scope("pb_drop");
        // 2. Drop what's there now (remembering dynamic bodies' velocity so
        //    rebuilding an assembly, e.g. adding a Weld, preserves motion).
        let mut all: Vec<Ref> = all.into_iter().collect();
        all.sort_unstable_by_key(|r| rbx_dom_weak::ref_order(*r));
        let mut prev_vel: HashMap<Ref, (Vec3, Vec3)> = HashMap::default();
        for r in &all {
            if let Some(b) = self.body_of(*r).and_then(|h| self.world.bodies.get(h)) {
                if b.is_dynamic() {
                    let v = gv(b.linvel());
                    let w = gv(b.angvel());
                    if v != Vec3::ZERO || w != Vec3::ZERO {
                        prev_vel.insert(*r, (v, w));
                    }
                }
            }
        }
        for r in &all {
            self.drop_part(*r);
        }
        drop(b2);
        let b3 = rustudio_core::bench::scope("pb_sig");
        // 3. Group the parts that should exist into assemblies.
        let mut info: HashMap<Ref, (Xform, Sig)> = HashMap::default();
        for r in &all {
            if self.wanted(doc, ws, *r) {
                if let Some(mut v) = part_sig(doc, *r) {
                    if self.external.contains(r) {
                        v.1.anchored = true;
                    }
                    // A part the client moved or resized collides as the client has it.
                    if let Some((xf, size)) = self.client_over.get(r) {
                        if v.1.anchored {
                            v.0 = *xf;
                            v.1.size = *size;
                        } else {
                            self.client_over.remove(r);
                        }
                    }
                    info.insert(*r, v);
                }
            }
        }
        drop(b3);
        let _b4 = rustudio_core::bench::scope("pb_asm");
        let mut done: HashSet<Ref> = HashSet::default();
        let mut keys: Vec<Ref> = info.keys().copied().collect();
        keys.sort_unstable_by_key(|r| rbx_dom_weak::ref_order(*r));
        for start in keys {
            if done.contains(&start) {
                continue;
            }
            let mut group = Vec::new();
            let mut stack = vec![start];
            while let Some(r) = stack.pop() {
                if !info.contains_key(&r) || !done.insert(r) {
                    continue;
                }
                group.push(r);
                stack.extend(self.neighbours(r));
            }
            group.sort_unstable_by_key(|r| rbx_dom_weak::ref_order(*r));
            self.add_assembly(doc, &group, &info, &prev_vel);
            self.rebuilt += 1;
        }
    }

    fn add_assembly(
        &mut self,
        doc: &Document,
        group: &[Ref],
        info: &HashMap<Ref, (Xform, Sig)>,
        prev_vel: &HashMap<Ref, (Vec3, Vec3)>,
    ) {
        let anchored = group.iter().any(|r| info[r].1.anchored);
        if anchored {
            // Anchored assembly: plain fixed colliders, never simulated.
            for r in group {
                let (xf, sig) = &info[r];
                let (b, offset, pending) = collider(sig);
                if let (true, Some(m)) = (pending, sig.mesh.clone()) {
                    self.mesh_pending.insert(*r, (m, effective_poll_fidelity(sig)));
                }
                let b = b.collision_groups(self.part_groups(doc, *r));
                // Where the client has it (follow_client): only the
                // character's queries see it.
                let b = if self.client_over.contains_key(r) {
                    b.active_collision_types(rp::ActiveCollisionTypes::empty())
                } else {
                    b
                };
                let c = self
                    .world
                    .insert_collider(b.position(pose(xf) * offset), None);
                self.no_collide_dirty = true;
                self.register_collider(c, *r);
                if let (Some(sv), Some(co)) = (self.studio.as_mut(), self.world.colliders.get(c)) {
                    sv.note_collider(c, *r, co.shape());
                }
                if sig.mesh.as_deref().is_some_and(|m| rustudio_core::mesh_bvh::union_offset(m) != Vec3::ZERO) {
                    self.union_offsets.insert(c, offset);
                }
                if let Some(f) = self.fresh.as_mut() {
                    f.push(*r);
                }
                self.parts.insert(
                    *r,
                    PartBody {
                        asm: None,
                        collider: c,
                        local: rp::Pose::IDENTITY,
                    },
                );
            }
            return;
        }
        // The biggest part is the assembly's root.
        let root = *group
            .iter()
            .max_by(|a, b| {
                let va = info[*a].1.size;
                let vb = info[*b].1.size;
                (va.x * va.y * va.z).total_cmp(&(vb.x * vb.y * vb.z))
            })
            .expect("non-empty assembly");
        let root_pose = pose(&info[&root].0);
        // Humanoid characters stay upright (the rapier path's emulation). Not a dead
        // character's loose parts (both paths: Studio's dead root part turns with the torso
        // it rests on, probe T14srv_parts, lane DEATH), and not on the studio path, where a
        // living Humanoid's body is `add_humanoid`'s and balances by its state's torque
        // (SPEC §2.4); Studio locks no part's rotation.
        let upright = self.studio.is_none()
            && group.iter().any(|r| {
                !self.dead_parts.contains(r)
                    && doc
                        .dom
                        .get_by_ref(*r)
                        .is_some_and(|i| i.name == "HumanoidRootPart")
            });
        // Seed initial velocity: preserve across dynamic rebuilds, carry over
        // velocity assigned while Anchored = true (e.g. anchored projectiles
        // whose Velocity is set before unanchoring), or read saved Velocity.
        let mut init_lin = Vec3::ZERO;
        let mut init_ang = Vec3::ZERO;
        for &r in std::iter::once(&root).chain(group.iter().filter(|r| **r != root)) {
            let anch = self.anchored_vel.remove(&r);
            if init_lin == Vec3::ZERO {
                if let Some((v, w)) = prev_vel.get(&r) {
                    if v.is_finite() {
                        init_lin = *v;
                    }
                    if init_ang == Vec3::ZERO && w.is_finite() {
                        init_ang = *w;
                    }
                } else if let Some(v) = anch.filter(|v| v.is_finite() && *v != Vec3::ZERO) {
                    init_lin = v;
                } else if let Some(v) = vec3_of(doc.prop(r, "AssemblyLinearVelocity"))
                    .or_else(|| vec3_of(doc.prop(r, "Velocity")))
                    .filter(|v| v.is_finite() && *v != Vec3::ZERO)
                {
                    init_lin = v;
                }
            }
            if init_ang == Vec3::ZERO {
                if let Some(w) = vec3_of(doc.prop(r, "AssemblyAngularVelocity"))
                    .or_else(|| vec3_of(doc.prop(r, "RotVelocity")))
                    .filter(|w| w.is_finite() && *w != Vec3::ZERO)
                {
                    init_ang = w;
                }
            }
        }
        // Studio Settings > Physics > Allow Sleep.
        let mut rb = rp::RigidBodyBuilder::dynamic()
            .pose(root_pose)
            .linvel(rv(init_lin))
            .angvel(rv(init_ang))
            .can_sleep(rustudio_core::rustudio_settings::studio_flag("PhysicsSettings", "AllowSleep", true));
        if upright {
            rb = rb.lock_rotations();
        }
        let body = self.world.insert_body(rb.build());
        self.dyn_version += 1;
        let id = self.next_asm;
        self.next_asm += 1;
        let inv = root_pose.inverse();
        // A one-part body's mass record for the Studio solver (STEP §5 [L2]).
        let mut studio_mass: Option<crate::solver::mass::PartMass> = None;
        for r in group {
            let (xf, sig) = &info[r];
            let local = inv * pose(xf);
            let (b, offset, pending) = collider(sig);
            if let (true, Some(m)) = (pending, sig.mesh.clone()) {
                self.mesh_pending.insert(*r, (m, effective_poll_fidelity(sig)));
            }
            // The part's mass, centre and inertia as Lua reads them
            // (part_mass: shape, size and density), whatever it collides as;
            // a Massless part that isn't the assembly's root adds none.
            let mp = if sig.massless && *r != root {
                rp::MassProperties::default()
            } else {
                let pm = part_mass(doc, *r);
                if crate::solver::kind() != crate::solver::SolverKind::Rapier {
                    // Studio's own record (STEP §5b [L2]): the full tensor (a wedge's
                    // products of inertia), in the collider frame = the part's turned by
                    // `offset` (a cylinder's runs along Y in rapier, X in Roblox).
                    // (Only under the Studio solver, which leaves rapier's path as it was.)
                    match studio_part_mass(doc, *r) {
                        Some(sm) => {
                            let o = glam::Mat3::from_quat(crate::solver::body::q(offset.rotation));
                            let ic = o.transpose() * sm.inertia() * o;
                            if group.len() == 1 {
                                studio_mass = Some(sm);
                            }
                            rp::MassProperties::with_inertia_matrix(offset.inverse() * rv(sm.com), sm.mass, rapier3d::math::Mat3::from_cols_array(&ic.to_cols_array()))
                        }
                        None => rp::MassProperties::with_principal_inertia_frame(offset.inverse() * rv(pm.com), pm.mass, rv(pm.inertia), offset.rotation.inverse()),
                    }
                } else {
                    rp::MassProperties::new(offset.inverse() * rv(pm.com), pm.mass, rv(pm.inertia))
                }
            };
            let b = b.mass_properties(mp).collision_groups(self.part_groups(doc, *r));
            let c = self
                .world
                .insert_collider(b.position(local * offset), Some(body));
            self.no_collide_dirty = true;
            self.register_collider(c, *r);
            if let (Some(sv), Some(co)) = (self.studio.as_mut(), self.world.colliders.get(c)) {
                sv.note_collider(c, *r, co.shape());
            }
            if let Some(f) = self.fresh.as_mut() {
                f.push(*r);
            }
            self.parts.insert(
                *r,
                PartBody {
                    asm: Some(id),
                    collider: c,
                    local,
                },
            );
        }
        // Movers need the mass before the next step computes it.
        if let Some(b) = self.world.bodies.get_mut(body) {
            b.recompute_mass_properties_from_colliders(&self.world.colliders);
        }
        if let Some(sv) = self.studio.as_mut() {
            sv.note_mass(body, studio_mass);
            // The slot-0 box (STEP §3.4 [S2]: Studio): the
            // union of the parts' boxes ±s/2 (Studio: s = Studio of the clamped
            // Size), each turned into the root part's frame (|R|·e + c), Massless parts
            // included; grown by 0.3 a side in `boxes`. The same union without the margin
            // gives r = body (Studio, SLEEP §2.1 [S2]).
            let (mut lo, mut hi) = (glam::Vec3::splat(f32::INFINITY), glam::Vec3::splat(f32::NEG_INFINITY));
            for r in group {
                let (xf, sig) = &info[r];
                let local = inv * pose(xf);
                let rm = glam::Mat3::from_quat(crate::solver::body::q(local.rotation));
                let t = crate::solver::body::v(local.translation);
                let h = studio_extent(sig) * 0.5;
                let e = glam::Vec3::new(
                    rm.row(0).abs().dot(h),
                    rm.row(1).abs().dot(h),
                    rm.row(2).abs().dot(h),
                );
                lo = lo.min(t - e);
                hi = hi.max(t + e);
            }
            sv.note_box(body, lo, hi);
            // Studio: a one-part assembly r = 0.5·|s| (centre 0), else 0.5·|max − min| of
            // the union (×0.5 = .rdata Studio), stored at Studio.
            let rlen = if group.len() == 1 { 0.5 * studio_extent(&info[&group[0]].1).length() } else { 0.5 * (hi - lo).length() };
            sv.note_char_len(body, rlen);
        }
        self.asms.insert(
            id,
            Assembly {
                body,
                parts: group.to_vec(),
            },
        );
    }

    /// Queues parts to re-check (call after changing `skip`).
    pub fn refresh(&mut self, refs: impl IntoIterator<Item = Ref>) {
        self.queued.extend(refs);
    }

    /// Round 23: anchored parts a LocalScript moved on the client (a
    /// tweened platform) collide where the client has them. The character
    /// is the client's, and Studio's client simulates it against its own
    /// copy of the world; the server's copy stays where it was. Only parts
    /// whose client CFrame or Size differs from the server's: most client
    /// marks are the server's own moves replicated (Place A places whole maps),
    /// and following those put colliders a frame behind the server. A part
    /// is put back when the two agree again. Moving parts (with an
    /// assembly) stay the server's.
    ///
    /// Size counts too (Place B's spawn Teleporter: a LocalScript turns a 1×1×1
    /// part at the spawn into a 2048×1×2048 void catcher under the map). A
    /// journal read that comes back All (the client's start-up flood)
    /// compares every part instead of dropping the batch.
    pub fn follow_client(&mut self, server: &Document, client: &mut Document, c2s: &rustudio_core::RefMap) {
        let _b = rustudio_core::bench::scope("ps_follow_client");
        let marks = client.marks_for(doc::Reader::ClientPhysics);
        if matches!(&marks, doc::Marks::Some(m) if m.is_empty()) {
            return;
        }
        let cframe = ustr("CFrame");
        let size = ustr("Size");
        let can_collide = ustr("CanCollide");
        let mut trees = std::mem::take(&mut self.scratch_fc_trees);
        trees.clear();
        let mut collide = std::mem::take(&mut self.scratch_fc_collide);
        collide.clear();
        let mut changed = std::mem::take(&mut self.scratch_fc_changed);
        changed.clear();
        let mut all = false;
        match marks {
            doc::Marks::All => {
                all = true;
                changed.extend(c2s.keys().copied());
            }
            doc::Marks::Some(marks) => {
                for m in marks {
                    match m {
                        doc::Mark::Prop(c, name) if name == cframe || name == size => changed.push(c),
                        doc::Mark::Prop(c, name) if name == can_collide => collide.push(c),
                        doc::Mark::Tree(c) => trees.push(c),
                        _ => {}
                    }
                }
            }
        }
        // RUSTUDIO_SOLVER=studio: replicated parts the client took out of its Workspace
        // (physics_client_link.rs).
        if self.studio.is_some() && !client_link::off() && (all || !trees.is_empty()) {
            let _l = rustudio_core::bench::scope("ps_link_trees");
            self.link_note_trees(server, client, c2s, &trees, all);
        }
        // RUSTUDIO_SOLVER=studio: CanCollide the client changed on a replicated part
        // (physics_client_link.rs `nocollide`).
        if self.studio.is_some() && !client_link::off() {
            if all {
                self.link.nocollide.clear();
            }
            for &c in &collide {
                if let Some(&s) = c2s.get(&c) {
                    self.link_note_collide(server, client, c, s);
                }
            }
        }
        let mut seen = std::mem::take(&mut self.scratch_fc_seen);
        seen.clear();
        let mut resized: HashSet<Ref> = HashSet::default();
        for &c in &changed {
            let Some(&s) = c2s.get(&c) else { continue };
            let override_size = self.client_over.get(&s).map(|(_, size)| *size);
            if self.server_moved.contains(&s) && override_size.is_none() {
                continue;
            }
            // A loose assembly this player owns (`client_owned`): the owning client is
            // its simulation in Studio, so a client script's CFrame write moves it for
            // everyone (probe T23_kickcf) — here, its body in the one world.
            // Only follow the assembly's root part (whose local pose in the body is
            // identity, and which `carry_assembly` always moves on any part.CFrame
            // write), so client-local joint offset animations like `WheelWeld.C0`
            // on a non-root wheel do not teleport the entire vehicle body.
            if self.in_bodies(s, &self.client_owned) {
                let is_root = self.parts.get(&s).is_some_and(|pb| {
                    pb.local.translation.length_squared() < 1e-8
                        && pb.local.rotation.w.abs() > 1.0 - 1e-6
                });
                if is_root && seen.insert(c) {
                    if let (Some((cx, _)), Some((sx, _))) = (part_sig(client, c), part_sig(server, s)) {
                        let near = |a: Vec3, b: Vec3| (a - b).abs().max_element() < 1e-3;
                        if !(near(cx.pos, sx.pos) && cx.rot.abs_diff_eq(sx.rot, 1e-4)) {
                            self.teleport(s, &cx);
                        }
                    }
                }
                continue;
            }
            if !self.parts.get(&s).is_some_and(|pb| pb.asm.is_none()) {
                continue;
            }
            // Most eligible copies already match. An active override still
            // needs the normal transition when the server catches up.
            if override_size.is_none() {
                if let Some((client_part, server_part)) = client.dom.get_by_ref(c).zip(server.dom.get_by_ref(s)) {
                    if client_part.properties.get(&cframe) == server_part.properties.get(&cframe)
                        && client_part.properties.get(&size) == server_part.properties.get(&size)
                    {
                        continue;
                    }
                }
            }
            if !seen.insert(c) {
                continue;
            }
            let (Some((cx, csig)), Some((sx, ssig))) = (part_sig(client, c), part_sig(server, s)) else {
                continue;
            };
            let near = |a: Vec3, b: Vec3| (a - b).abs().max_element() < 1e-3;
            let same = near(cx.pos, sx.pos) && cx.rot.abs_diff_eq(sx.rot, 1e-4) && near(csig.size, ssig.size);
            // The size the collider has now.
            let had = override_size.unwrap_or(ssig.size);
            if !same {
                self.client_over.insert(s, (cx, csig.size));
                if near(had, csig.size) {
                    self.set_followed(s, true);
                    self.teleport(s, &cx);
                } else {
                    resized.insert(s);
                }
            } else if self.client_over.remove(&s).is_some() {
                if near(had, ssig.size) {
                    self.set_followed(s, false);
                    self.teleport(s, &sx);
                } else {
                    resized.insert(s);
                }
            }
        }
        if !resized.is_empty() {
            if let Some(ws) = Self::workspace_of(server) {
                self.build(server, ws, resized);
            }
        }
        trees.clear();
        collide.clear();
        changed.clear();
        seen.clear();
        self.scratch_fc_trees = trees;
        self.scratch_fc_collide = collide;
        self.scratch_fc_changed = changed;
        self.scratch_fc_seen = seen;
    }

    /// A collider placed where the client has its part stays out of the
    /// server's contacts: in Roblox the server never sees a client-side
    /// move, so its bodies can't react to one. The character (simulated
    /// here with queries, which still see it) stands on it as the client's
    /// would. Without this, a replicated part a LocalScript moves through
    /// the server's resting bodies shoves them awake (Place E fixture: its spawn
    /// lantern moved on the client woke the server's ~580 book parts every
    /// frame, ≈1250 contact pairs, 50–90 ms steps).
    fn set_followed(&mut self, r: Ref, on: bool) {
        let Some(pb) = self.parts.get(&r) else { return };
        if let Some(c) = self.world.colliders.get_mut(pb.collider) {
            let want = if on { rp::ActiveCollisionTypes::empty() } else { rp::ActiveCollisionTypes::default() };
            if c.active_collision_types() != want {
                c.set_active_collision_types(want);
            }
        }
    }

    /// Applies what changed in the document since the last sync: moved
    /// parts are teleported, anything else rebuilds just their assemblies.
    pub fn sync(&mut self, doc: &mut Document) {
        self.server_moved.clear();
        self.reapply_groups(doc);
        let marks = doc.marks_for(doc::Reader::Physics);
        let Some(ws) = Self::workspace_of(doc) else {
            return;
        };
        let marks = match marks {
            doc::Marks::All => {
                let _p = rustudio_core::bench::scope("ps_reconcile");
                self.queued.clear();
                self.reconcile(doc);
                self.sync_fluid_forces(doc);
                return;
            }
            doc::Marks::Some(m) => m,
        };
        // Decompositions that finished since: rebuild those parts with them.
        if !self.mesh_pending.is_empty()
            && self
                .mesh_checked
                .is_none_or(|t| t.elapsed().as_secs_f32() > 0.25)
        {
            self.mesh_checked = Some(std::time::Instant::now());
            let done: Vec<Ref> = self
                .mesh_pending
                .iter()
                .filter(|(_, (id, fid))| {
                    let lk = crate::collision::hulls(id, *fid);
                    !matches!(lk, crate::collision::Lookup::Pending)
                        && !crate::collision::is_missing(id, *fid)
                })
                .map(|(r, _)| *r)
                .collect();
            for r in done {
                self.mesh_pending.remove(&r);
                self.queued.insert(r);
            }
        }
        if marks.is_empty() && self.queued.is_empty() {
            self.sync_fluid_forces(doc);
            return;
        }
        let mut seeds: HashSet<Ref> = std::mem::take(&mut self.queued);
        let mut moved = std::mem::take(&mut self.scratch_moved);
        moved.clear();
        let cframe = ustr("CFrame");
        let structural = |n: &str| {
            matches!(
                n,
                "Anchored"
                    | "CanCollide"
                    | "Size"
                    | "Shape"
                    | "MeshId"
                    | "MeshContent"
                    | "CollisionFidelity"
                    | "PhysicalConfigData"
                    | "InitialSize"
                    | "SolidMeshHolder"
                    | "MeshData2"
                    | "MeshData"
                    | "Part0"
                    | "Part1"
                    | "Attachment0"
                    | "Attachment1"
                    | "IsKinematic"
                    | "Enabled"
                    | "CollisionGroup"
                    | "CollisionGroupId"
                    | "Massless"
                    | "CustomPhysicalProperties"
                    | "Material"
            )
        };
        // Movers to re-read, attachments that moved between parts, terrain.
        let mut movers = std::mem::take(&mut self.scratch_movers);
        movers.clear();
        let mut attachments = std::mem::take(&mut self.scratch_attachments);
        attachments.clear();
        let mut terrain = false;
        // Queued refs lost their property names: re-check them all ways.
        for r in &seeds {
            self.note_other(doc, *r, &mut movers, &mut attachments, &mut terrain);
        }
        let marks_scope = rustudio_core::bench::scope("ps_marks");
        rustudio_core::bench::add("ps_mark_count", 0.0, marks.len() as u64);
        for m in marks {
            match m {
                doc::Mark::Prop(r, name) => {
                    if name == cframe {
                        if self.parts.contains_key(&r) {
                            moved.push(r);
                        }
                        continue;
                    }
                    if self.movers.contains_key(&r)
                        || doc.class_of(r).is_some_and(|c| is_mover_class(&c))
                    {
                        movers.insert(r);
                    } else if name == "SmoothGrid"
                        && (Some(r) == self.terrain
                            || doc.class_of(r).is_some_and(|c| c == "Terrain"))
                    {
                        terrain = true;
                    }
                    if structural(name.as_str()) {
                        if matches!(name.as_str(), "Enabled" | "Part0" | "Part1")
                            && (self.joint_cons.contains(&r)
                                || doc.class_of(r).is_some_and(|c| c == "NoCollisionConstraint"))
                        {
                            self.no_collide_dirty = true;
                        }
                        if self.joints.contains_key(&r)
                            || doc.class_of(r).is_some_and(|c| is_rigid_joint(&c))
                        {
                            seeds.extend(self.read_joint(doc, ws, r));
                        } else {
                            seeds.insert(r);
                        }
                    }
                }
                doc::Mark::Tree(r) => {
                    for d in doc.subtree(r) {
                        self.note_other(doc, d, &mut movers, &mut attachments, &mut terrain);
                        if self.joints.contains_key(&d)
                            || doc.class_of(d).is_some_and(|c| is_rigid_joint(&c))
                        {
                            seeds.extend(self.read_joint(doc, ws, d));
                        } else {
                            seeds.insert(d);
                        }
                    }
                }
            }
        }
        drop(marks_scope);
        if !attachments.is_empty() {
            for (r, m) in &self.movers {
                if m.att0.is_some_and(|a| attachments.contains(&a))
                    || m.att1.is_some_and(|a| attachments.contains(&a))
                {
                    movers.insert(*r);
                }
            }
        }
        for r in movers.drain() {
            // A mover that changed (or appeared, or went) wakes the body it
            // pushes: apply_movers no longer wakes bodies every step, so a
            // sleeping assembly would otherwise ignore e.g. a script's new
            // BodyPosition.Position.
            let old_part = self.movers.get(&r).map(|m| m.part);
            match read_mover(doc, ws, r) {
                Some(m) => {
                    let part = m.part;
                    self.movers.insert(r, m);
                    self.wake_part(part);
                }
                None => {
                    self.movers.remove(&r);
                }
            }
            if let Some(p) = old_part {
                self.wake_part(p);
            }
        }
        if terrain {
            let _p = rustudio_core::bench::scope("ps_terrain");
            self.build_terrain(doc);
        }
        seeds.retain(|r| {
            self.parts.contains_key(r)
                || doc.class_of(*r).is_some_and(|c| doc::is_a(&c, "BasePart"))
        });
        if moved.is_empty() {
            if !seeds.is_empty() {
                let _p = rustudio_core::bench::scope("ps_build");
                rustudio_core::bench::add("ps_seeds", 0.0, seeds.len() as u64);
                self.build(doc, ws, seeds);
            }
        } else {
            if !seeds.is_empty() {
                let _p = rustudio_core::bench::scope("ps_build");
                rustudio_core::bench::add("ps_seeds", 0.0, seeds.len() as u64);
                self.build(doc, ws, seeds.clone());
            }
            for &r in &moved {
                self.server_moved.insert(r);
                if seeds.contains(&r) {
                    continue;
                }
                let Some(xf) = xform_of(doc, r) else { continue };
                self.teleport(r, &xf);
            }
        }
        moved.clear();
        attachments.clear();
        self.scratch_moved = moved;
        self.scratch_movers = movers;
        self.scratch_attachments = attachments;
        self.sync_fluid_forces(doc);
    }

    /// Sorts an instance from a Tree mark (or a queued ref) into the mover,
    /// attachment and terrain work lists.
    fn note_other(
        &mut self,
        doc: &Document,
        r: Ref,
        movers: &mut HashSet<Ref>,
        attachments: &mut HashSet<Ref>,
        terrain: &mut bool,
    ) {
        let class = doc.class_of(r);
        if class.is_some_and(|c| c == "RopeConstraint" || c == "RodConstraint") {
            self.ropes.insert(r);
        } else if class.is_some_and(|c| joints::is_joint_constraint(&c)) {
            if class.is_some_and(|c| c == "NoCollisionConstraint") {
                self.no_collide_dirty = true;
            }
            self.joint_cons.insert(r);
        } else if class.is_none() && self.joint_cons.contains(&r) {
            self.no_collide_dirty = true;
        }
        if self.movers.contains_key(&r) || class.is_some_and(|c| is_mover_class(&c)) {
            movers.insert(r);
        }
        // Removed instances have no class any more: they may be attachments.
        if class.is_none_or(|c| c == "Attachment" || c == "Bone") {
            attachments.insert(r);
        }
        if class.is_some_and(|c| c == "VehicleSeat") {
            self.vehicle_seats.insert(r);
        } else if class.is_none() {
            self.vehicle_seats.remove(&r);
        }
        if Some(r) == self.terrain || class.is_some_and(|c| c == "Terrain") {
            *terrain = true;
        }
    }

    /// How many body movers / mover constraints are tracked.
    pub fn mover_count(&self) -> usize {
        self.movers.len()
    }

    /// Triangles in the terrain colliders.
    pub fn terrain_triangles(&self) -> usize {
        self.terrain_tris
    }

    fn chunk_has_solid(v: &terrain::Voxels, key: [i32; 3]) -> bool {
        v.chunk_bytes(key)
            .is_some_and(|(mat, _)| mat.iter().any(|&m| m != 0 && m != terrain::WATER))
    }

    /// Whether chunk `key` can own any solid surface edge (edges span `key` and
    /// its `+1` axial neighbours). Skips empty, air-only, and water-only chunks.
    fn chunk_may_have_solid_surface(v: &terrain::Voxels, key: [i32; 3]) -> bool {
        Self::chunk_has_solid(v, key)
            || Self::chunk_has_solid(v, [key[0] + 1, key[1], key[2]])
            || Self::chunk_has_solid(v, [key[0], key[1] + 1, key[2]])
            || Self::chunk_has_solid(v, [key[0], key[1], key[2] + 1])
    }

    fn chunk_solid_eq(a: Option<(&[u8], &[u8])>, b: Option<(&[u8], &[u8])>) -> bool {
        match (a, b) {
            (None, None) => true,
            (Some((am, ao)), Some((bm, bo))) => {
                if am == bm && ao == bo {
                    return true;
                }
                am.iter()
                    .zip(ao.iter())
                    .zip(bm.iter().zip(bo.iter()))
                    .all(|((&ma, &oa), (&mb, &ob))| {
                        let sa = ma != 0 && ma != terrain::WATER;
                        let sb = mb != 0 && mb != terrain::WATER;
                        if !sa && !sb { true } else { sa == sb && oa == ob }
                    })
            }
            (Some((m, _)), None) | (None, Some((m, _))) => {
                !m.iter().any(|&x| x != 0 && x != terrain::WATER)
            }
        }
    }

    fn build_bucket_trimesh(bucket: &[[[f32; 3]; 3]]) -> Option<(rp::ColliderBuilder, usize)> {
        let build_vf = || -> (Vec<rp::Vector>, Vec<[u32; 3]>) {
            let mut remap: HashMap<[u32; 3], u32> = HashMap::default();
            let mut verts: Vec<rp::Vector> = Vec::with_capacity(bucket.len());
            let mut faces: Vec<[u32; 3]> = Vec::with_capacity(bucket.len());
            for tri in bucket {
                let f = [0, 1, 2].map(|k| {
                    let p = tri[k];
                    let key = [p[0].to_bits(), p[1].to_bits(), p[2].to_bits()];
                    *remap.entry(key).or_insert_with(|| {
                        verts.push(rv(Vec3::from(p)));
                        verts.len() as u32 - 1
                    })
                });
                faces.push(f);
            }
            (verts, faces)
        };
        let (verts, faces) = build_vf();
        let n = faces.len();
        // Fixing internal edges stops balls catching on triangle seams; only
        // rebuild vertices/faces on the rare fallback to avoid cloning on the
        // hot path.
        let flags = rapier3d::parry::shape::TriMeshFlags::FIX_INTERNAL_EDGES
            | rapier3d::parry::shape::TriMeshFlags::DELETE_DEGENERATE_TRIANGLES;
        let b = rp::ColliderBuilder::trimesh_with_flags(verts, faces, flags)
            .or_else(|_| {
                let (verts, faces) = build_vf();
                rp::ColliderBuilder::trimesh(verts, faces)
            })
            .ok()?;
        Some((b, n))
    }

    /// (Re)builds Workspace.Terrain's colliders: its non-water surface as fixed
    /// triangle meshes, incrementally per 32³ chunk and bucketed per
    /// TERRAIN_COLLIDER_CELL cube so each stays small.
    fn build_terrain(&mut self, doc: &Document) {
        let terrain = Self::workspace_of(doc).and_then(|ws| doc.find_child(ws, "Terrain"));
        let voxels = {
            let _dec = rustudio_core::bench::scope("pt_decode");
            terrain
                .and_then(|_| terrain::Voxels::from_dom(&doc.dom))
                .and_then(|result| result.map_err(|e| eprintln!("physics: terrain not loaded: {e}")).ok())
        };
        // Same solid voxels as the colliders were made from: keep them.
        if terrain == self.terrain
            && self.voxels.as_ref().zip(voxels.as_ref()).is_some_and(|(old, new)| new.same_solid(old))
        {
            self.voxels = voxels;
            return;
        }
        // Studio solver: a sleeping body resting on (or touching) terrain that changed wakes
        // (SLEEP §7.2's property-write wake; rapier's own wake on a removed collider is
        // undone there as a non-write).
        if let (Some(old), Some(sv)) = (self.voxels.as_ref(), self.studio.as_mut()) {
            let region = match &voxels {
                Some(new) => old.solid_diff_world_bounds(new),
                None => old.world_bounds(),
            };
            if let Some((lo, hi)) = region {
                sv.region_changed(Vec3::from(lo), Vec3::from(hi));
            }
        }
        let incremental = terrain == self.terrain
            && terrain.is_some()
            && self.voxels.is_some()
            && voxels.as_ref().is_some_and(|v| v.count() > 0);
        let (t, voxels, mut to_mesh) = if incremental {
            let t = terrain.unwrap();
            let voxels = voxels.unwrap();
            let old = self.voxels.as_ref().unwrap();
            let mut dirty: HashSet<[i32; 3]> = HashSet::default();
            for k in voxels.chunk_keys() {
                if !Self::chunk_solid_eq(old.chunk_bytes(k), voxels.chunk_bytes(k)) {
                    for dz in -1..=1 {
                        for dy in -1..=1 {
                            for dx in -1..=1 {
                                dirty.insert([k[0] + dx, k[1] + dy, k[2] + dz]);
                            }
                        }
                    }
                }
            }
            for k in old.chunk_keys() {
                if voxels.chunk_bytes(k).is_none() && Self::chunk_has_solid(old, k) {
                    for dz in -1..=1 {
                        for dy in -1..=1 {
                            for dx in -1..=1 {
                                dirty.insert([k[0] + dx, k[1] + dy, k[2] + dz]);
                            }
                        }
                    }
                }
            }
            let mut to_mesh: Vec<[i32; 3]> = Vec::new();
            for dk in dirty {
                if let Some((handles, tris)) = self.terrain_chunk_colliders.remove(&dk) {
                    for c in handles {
                        self.by_collider.remove(&c);
                        self.world.remove_collider(c);
                    }
                    self.terrain_tris = self.terrain_tris.saturating_sub(tris);
                }
                if Self::chunk_may_have_solid_surface(&voxels, dk) {
                    to_mesh.push(dk);
                }
            }
            (t, voxels, to_mesh)
        } else {
            for (_, (handles, _)) in self.terrain_chunk_colliders.drain() {
                for c in handles {
                    self.by_collider.remove(&c);
                    self.world.remove_collider(c);
                }
            }
            self.terrain_tris = 0;
            self.voxels = None;
            self.terrain = terrain;
            let (Some(t), Some(voxels)) = (terrain, voxels) else { return };
            if voxels.count() == 0 {
                return;
            }
            let mut keys: Vec<[i32; 3]> = Vec::new();
            for k in voxels.chunk_keys() {
                if Self::chunk_has_solid(&voxels, k) {
                    keys.push(k);
                    for a in 0..3 {
                        let mut n = k;
                        n[a] -= 1;
                        keys.push(n);
                    }
                }
            }
            keys.sort_unstable();
            keys.dedup();
            (t, voxels, keys)
        };
        to_mesh.sort_unstable();
        if to_mesh.is_empty() {
            self.voxels = Some(voxels);
            return;
        }
        let cell = mech::TERRAIN_COLLIDER_CELL.max(terrain::VOXEL);
        use rapier3d::rayon::prelude::*;
        let _col = rustudio_core::bench::scope("pt_colliders");
        // Mesh and build Rapier trimesh colliders per dirty chunk in parallel on
        // the shared pool, dropping intermediate TerrainVertex buffers immediately
        // per chunk to keep peak RAM low.
        let build = || -> Vec<([i32; 3], Vec<(rp::ColliderBuilder, usize)>)> {
            to_mesh
                .par_iter()
                .filter_map(|&key| {
                    let verts = terrain::chunk_triangles(&voxels, key, &|_| false);
                    if verts.is_empty() {
                        return None;
                    }
                    let mut buckets: HashMap<[i32; 3], Vec<[[f32; 3]; 3]>> = HashMap::default();
                    for tri in verts.chunks_exact(3) {
                        let p = [tri[0].pos, tri[1].pos, tri[2].pos];
                        let c = (Vec3::from(p[0]) + Vec3::from(p[1]) + Vec3::from(p[2])) / 3.0;
                        let bkey = (c / cell).floor();
                        buckets
                            .entry([bkey.x as i32, bkey.y as i32, bkey.z as i32])
                            .or_default()
                            .push(p);
                    }
                    let mut sorted_buckets: Vec<([i32; 3], Vec<[[f32; 3]; 3]>)> =
                        buckets.into_iter().collect();
                    sorted_buckets.sort_unstable_by_key(|(k, _)| *k);
                    let built: Vec<(rp::ColliderBuilder, usize)> = sorted_buckets
                        .into_iter()
                        .filter_map(|(_, tris)| Self::build_bucket_trimesh(&tris))
                        .collect();
                    if built.is_empty() { None } else { Some((key, built)) }
                })
                .collect()
        };
        let built = match par_pool() {
            Some(pool) => pool.install(build),
            None => build(),
        };
        self.voxels = Some(voxels);
        let terrain_groups = self.part_groups(doc, t);
        for (key, chunk_builders) in built {
            let mut handles = Vec::with_capacity(chunk_builders.len());
            let mut chunk_tris = 0usize;
            for (b, n) in chunk_builders {
                let b = b
                    .friction(mech::TERRAIN_FRICTION)
                    .restitution(mech::TERRAIN_ELASTICITY)
                    .collision_groups(terrain_groups)
                    .active_events(rp::ActiveEvents::COLLISION_EVENTS);
                let c = self.world.insert_collider(b, None);
                self.register_collider(c, t);
                handles.push(c);
                chunk_tris += n;
            }
            self.terrain_tris += chunk_tris;
            self.terrain_chunk_colliders.insert(key, (handles, chunk_tris));
        }
    }

    /// A part's pose: its body's for simulated parts, else the document's.
    fn part_xform(&self, doc: &Document, r: Ref) -> Option<Xform> {
        if let Some(xf) = self.humanoid_part_xform(r) {
            return Some(xf);
        }
        if let Some(pb) = self.parts.get(&r) {
            if let Some(b) = pb
                .asm
                .and_then(|id| self.asms.get(&id))
                .and_then(|a| self.world.bodies.get(a.body))
            {
                return Some(xform(&(*b.position() * pb.local)));
            }
        }
        xform_of(doc, r)
    }

    /// An attachment's world frame (its parent part's pose times its CFrame).
    fn attachment_xform(&self, doc: &Document, a: Ref) -> Option<Xform> {
        // A client-only attachment on a character part (set_client_movers).
        if let Some((part, local)) = self.hums.foreign_att.get(&a) {
            let pxf = self.part_xform(doc, *part)?;
            return Some(Xform { pos: pxf.pos + pxf.rot * local.pos, rot: pxf.rot * local.rot });
        }
        let part = doc.dom.get_by_ref(a)?.parent();
        let pxf = self.part_xform(doc, part)?;
        let local = match doc.prop(a, "CFrame") {
            Some(Variant::CFrame(cf)) => Xform::from_cframe(&cf).orthonormalized(),
            _ => Xform {
                pos: Vec3::ZERO,
                rot: Mat3::IDENTITY,
            },
        };
        Some(Xform {
            pos: pxf.pos + pxf.rot * local.pos,
            rot: pxf.rot * local.rot,
        })
    }

    /// Linear and angular velocity of the body an attachment's part rides on.
    fn attachment_motion(&self, doc: &Document, a: Ref) -> (Vec3, Vec3) {
        let part = match self.hums.foreign_att.get(&a) {
            Some((p, _)) => *p,
            None => doc
                .dom
                .get_by_ref(a)
                .map(|i| i.parent())
                .unwrap_or_else(Ref::none),
        };
        match self.body_of(part).and_then(|h| self.world.bodies.get(h)) {
            Some(b) => (gv(b.linvel()), gv(b.angvel())),
            None => (Vec3::ZERO, Vec3::ZERO),
        }
    }

    fn frame_rot(&self, doc: &Document, m: &Mover, part: &Xform, frame: Frame) -> Option<Mat3> {
        Some(match frame {
            Frame::World => Mat3::IDENTITY,
            Frame::Part => part.rot,
            Frame::Att0 => self.attachment_xform(doc, m.att0?)?.rot,
            Frame::Att1 => self.attachment_xform(doc, m.att1?)?.rot,
        })
    }

    fn limit(&self, doc: &Document, m: &Mover, part: &Xform, f: Vec3, limit: Limit) -> Vec3 {
        match limit {
            Limit::None => f,
            Limit::Magnitude(max) => f.clamp_length_max(max),
            Limit::PerAxis(max, frame) => {
                let rot = self
                    .frame_rot(doc, m, part, frame)
                    .unwrap_or(Mat3::IDENTITY);
                rot * clamp_axes(rot.transpose() * f, max)
            }
        }
    }

    /// The world axes an unlimited LinearVelocity (ForceLimitsEnabled off, or
    /// infinite MaxForce) or high-force BodyVelocity holds rigidly; None for
    /// limited ones and others.
    fn unlimited_velocity_axes(&self, doc: &Document, m: &Mover, part: &Xform) -> Option<Vec<Vec3>> {
        match m.law {
            Law::BodyVelocity { max, .. } => {
                let mut axes = Vec::new();
                if max.x.is_infinite() || max.x >= 1e5 {
                    axes.push(Vec3::X);
                }
                if max.y.is_infinite() || max.y >= 1e5 {
                    axes.push(Vec3::Y);
                }
                if max.z.is_infinite() || max.z >= 1e5 {
                    axes.push(Vec3::Z);
                }
                (!axes.is_empty()).then_some(axes)
            }
            Law::LinearVelocity {
                mode,
                line,
                t1,
                t2,
                planar_max,
                frame,
                limit,
                ..
            } => {
                let unlimited = match limit {
                    Limit::None => true,
                    Limit::Magnitude(x) => x.is_infinite(),
                    Limit::PerAxis(v, _) => v.min_element().is_infinite(),
                } && planar_max.is_none_or(|p| p[0].is_infinite() && p[1].is_infinite());
                if !unlimited {
                    return None;
                }
                let rot = self.frame_rot(doc, m, part, frame)?;
                Some(match mode {
                    0 => vec![rot * line],
                    1 => vec![rot * t1, rot * t2],
                    _ => vec![Vec3::X, Vec3::Y, Vec3::Z],
                })
            }
            _ => None,
        }
    }

    /// After a solver step: each unlimited LinearVelocity body's velocity
    /// lost along its axes to friction becomes next step's make-up (LvTrack).
    fn track_velocity_constraints(&mut self) {
        if self.lv_track.is_empty() {
            return;
        }
        let h = self.world.integration_parameters.dt;
        let cap = gv(self.world.gravity).length().max(1.0) * h * LV_MAKE_UP_MAX_G;
        let bodies: Vec<rp::RigidBodyHandle> = self.lv_track.keys().copied().collect();
        for body in bodies {
            let Some(b) = self.world.bodies.get(body) else {
                self.lv_track.remove(&body);
                continue;
            };
            let v = gv(b.linvel());
            // Contact normals: what holds the body back along them is the
            // contact (walls, slopes), not friction.
            let mut normals: Vec<Vec3> = Vec::new();
            for &c in b.colliders() {
                for pair in self.world.narrow_phase.contact_pairs_with(c) {
                    // Pairs the Studio solver's narrow.rs makes alone: its points (no parry manifolds).
                    if let Some(sv) = self.studio.as_ref() {
                        let mut ns: Vec<Vec3> = Vec::new();
                        if sv.external_points(pair.collider1, pair.collider2, |_, n, _| {
                            if ns.is_empty() {
                                ns.push(n);
                            }
                        }) {
                            for n in ns {
                                let mut n = if pair.collider1 == c { n } else { -n };
                                for o in &normals {
                                    n -= *o * o.dot(n);
                                }
                                if n.length_squared() > 1e-4 {
                                    normals.push(n.normalize());
                                }
                            }
                            continue;
                        }
                    }
                    if !pair.has_any_active_contact() {
                        continue;
                    }
                    for mf in pair.manifolds() {
                        if mf.data.solver_contacts.is_empty() {
                            continue;
                        }
                        let mut n = gv(mf.data.normal);
                        for o in &normals {
                            n -= *o * o.dot(n);
                        }
                        if n.length_squared() > 1e-4 {
                            normals.push(n.normalize());
                        }
                    }
                }
            }
            let Some(t) = self.lv_track.get_mut(&body) else { continue };
            if normals.is_empty() {
                t.make_up = Vec3::ZERO;
                continue;
            }
            let loss = t.v_pred - v;
            let mut l: Vec3 = t.axes[..t.n].iter().map(|a| *a * a.dot(loss)).sum();
            for n in &normals {
                l -= *n * n.dot(l);
            }
            // (What's left may have tilted off the axes: keep it on them.)
            let l: Vec3 = t.axes[..t.n].iter().map(|a| *a * a.dot(l)).sum();
            t.make_up = if l.is_finite() { l.clamp_length_max(cap) } else { Vec3::ZERO };
        }
    }

    /// The (force, torque) a mover puts on its body this step. Forces act at
    /// the centre of mass unless the law names a point; `g` is gravity.
    fn mover_effort(
        &self,
        doc: &Document,
        m: &Mover,
        st: &BodyState,
        part: &Xform,
        g: Vec3,
        h: f32,
    ) -> Option<(Vec3, Vec3)> {
        let mass = st.mass;
        // Force that brings the body to `v_new` in one step, gravity included.
        let force_for = |v_new: Vec3| mass * (v_new - st.v) / h - mass * g;
        Some(match m.law {
            Law::Force {
                force,
                frame,
                at,
                at_att0,
            } => {
                let f = self.frame_rot(doc, m, part, frame)? * force;
                let point = match (at, at_att0) {
                    (Some(loc), _) => part.pos + part.rot * loc,
                    (None, true) => self.attachment_xform(doc, m.att0?)?.pos,
                    (None, false) => st.com,
                };
                (f, (point - st.com).cross(f))
            }
            Law::Torque { torque, frame } => {
                (Vec3::ZERO, self.frame_rot(doc, m, part, frame)? * torque)
            }
            Law::BodyVelocity { vel, max, p } => {
                // Studio's BodyVelocity is a ConstraintLinearVelocity: closes
                // CONSTRAINT_RIGID_FRACTION of the velocity error each step,
                // holds up gravity, and clamps per world axis by MaxForce.
                // Guard NaN and ±inf so P = math.huge never produces NaN.
                if p.is_nan() || (!p.is_infinite() && p < 0.0) || (p.is_infinite() && p.is_sign_negative()) {
                    return None;
                }
                let f = mass * mech::CONSTRAINT_RIGID_FRACTION * (vel - st.v) / h - mass * g;
                (clamp_axes(f, max), Vec3::ZERO)
            }
            Law::LinearVelocity {
                mode,
                vel,
                line,
                line_vel,
                plane_vel,
                t1,
                t2,
                planar_max,
                frame,
                limit,
            } => {
                // A velocity constraint: closes CONSTRAINT_RIGID_FRACTION of
                // the velocity error each step along its constrained axes.
                let rot = self.frame_rot(doc, m, part, frame)?;
                let k = mech::CONSTRAINT_RIGID_FRACTION;
                let along = |axis: Vec3, goal: f32| {
                    axis * (mass * k * (goal - st.v.dot(axis)) / h - mass * g.dot(axis))
                };
                let f = match mode {
                    0 => {
                        let d = (rot * line).normalize_or_zero();
                        if d == Vec3::ZERO {
                            return None;
                        }
                        self.limit(doc, m, part, along(d, line_vel), limit)
                    }
                    1 => {
                        let a = (rot * t1).normalize_or_zero();
                        let b = rot * t2;
                        let b = (b - a * a.dot(b)).normalize_or_zero();
                        if a == Vec3::ZERO || b == Vec3::ZERO {
                            return None;
                        }
                        let (fa, fb) = (along(a, plane_vel[0]), along(b, plane_vel[1]));
                        match (planar_max, limit) {
                            (Some(pm), _) => {
                                fa.clamp_length_max(pm[0]) + fb.clamp_length_max(pm[1])
                            }
                            (None, Limit::Magnitude(x)) => (fa + fb).clamp_length_max(x),
                            _ => fa + fb,
                        }
                    }
                    _ => {
                        let goal = rot * vel;
                        let f = mass * k * (goal - st.v) / h - mass * g;
                        self.limit(doc, m, part, f, limit)
                    }
                };
                (f, Vec3::ZERO)
            }
            Law::BodyPosition { pos, max, p, d } => {
                // Roblox's BodyPosition is a PD controller on the
                // assembly's acceleration, independent of mass: a = P·e −
                // D·v re-evaluated every step (Roblox staff, devforum "Body
                // Mover Mathematics for P and D"), holding the part's
                // weight; the force is capped per world axis by MaxForce
                // (a 4-stud cube at the default 4000 falls, as in Studio).
                // Studio 0.744's large-D rates (P 1e4 D 1250 → 2.47/s, P
                // 4e4 → 9.88, D 5000 → 0.154, P 1e3 D 100 → ≈10) are that
                // controller's overdamped limit with D read as
                // D·max(1, D/386); below 386 it is the plain PD — an
                // underdamped P 160 D 22 lifts a character 33 studs in a
                // third of a second (LBG's Savage Fangs), where the earlier
                // first-order fit took seconds. Implicit in position and
                // velocity, so any P and D are stable. ReachedTarget:
                // within 0.1 stud (compares the squared gap with 0.01).
                let p = p.max(0.0);
                let d = d.max(0.0);
                let d_eff = d * (d / 386.0).max(1.0);
                let e = pos - part.pos;
                let v_new = (st.v + h * p * e) / (1.0 + h * d_eff + h * h * p);
                (clamp_axes(force_for(v_new), max), Vec3::ZERO)
            }
            Law::AlignPosition {
                goal,
                limit,
                max_vel,
                resp,
                rigid,
            } => {
                // Critically damped spring with natural frequency
                // Responsiveness (1/s) on Attachment0's position, holding its
                // weight, speed capped by MaxVelocity, force by MaxForce.
                // RigidityEnabled: reach the goal in one step, no limits.
                let p0 = self.attachment_xform(doc, m.att0?)?.pos;
                let (target, vt) = match goal {
                    Some(p) => (p, Vec3::ZERO),
                    None => {
                        let a1 = m.att1?;
                        (
                            self.attachment_xform(doc, a1)?.pos,
                            self.attachment_motion(doc, a1).0,
                        )
                    }
                };
                let e = target - p0;
                if rigid {
                    (
                        force_for(vt + mech::CONSTRAINT_RIGID_FRACTION * e / h),
                        Vec3::ZERO,
                    )
                } else {
                    let vr = critical(st.v - vt, e, resp, h).clamp_length_max(max_vel);
                    (
                        self.limit(doc, m, part, force_for(vt + vr), limit),
                        Vec3::ZERO,
                    )
                }
            }
            Law::Rocket {
                target,
                offset,
                max_speed,
                max_thrust,
                max_torque,
                turn_p,
                turn_d,
                ..
            } => {
                let Some(state) = live::rocket(m.inst) else {
                    return None;
                };
                let goal = self.part_xform(doc, target).map(|x| x.pos + offset)?;
                let f = match state {
                    // Hovering where it reached the target.
                    Some(hold) => force_for((hold - part.pos) * 0.5 / h),
                    None => {
                        let dir = (goal - part.pos).normalize_or_zero();
                        force_for(dir * max_speed)
                    }
                };
                let f = f.clamp_length_max(max_thrust + mass * g.length());
                // Turn the front (−Z) toward the goal.
                let look = (goal - part.pos).normalize_or_zero();
                let t = if look != Vec3::ZERO {
                    let q = Quat::from_mat3(&part.rot).normalize();
                    let want = Quat::from_rotation_arc(q * Vec3::NEG_Z, look) * q;
                    let p = (turn_p * mech::BODY_MOVER_P_SCALE).max(0.0);
                    let d = (turn_d * mech::BODY_MOVER_P_SCALE).max(0.0);
                    clamp_axes(st.angular_servo(rot_error(q, want), p, d, 0.0, Vec3::ZERO, h), max_torque)
                } else {
                    Vec3::ZERO
                };
                (f, t)
            }
            Law::BodyGyro { rot, max, p, d } => {
                // Angular spring-damper: torque P·θ − D·ω (scaled by
                // BODY_MOVER_P_SCALE), solved implicitly with the world
                // inertia; capped per world axis by MaxTorque.
                let q = Quat::from_mat3(&part.rot).normalize();
                let theta = rot_error(q, rot);
                let p = (p * mech::BODY_MOVER_P_SCALE).max(0.0);
                let d = (d * mech::BODY_MOVER_P_SCALE).max(0.0);
                (
                    Vec3::ZERO,
                    clamp_axes(st.angular_servo(theta, p, d, 0.0, Vec3::ZERO, h), max),
                )
            }
            Law::AlignOrientation {
                goal,
                primary_only,
                max_torque,
                max_angvel,
                resp,
                rigid,
            } => {
                let q0 = Quat::from_mat3(&self.attachment_xform(doc, m.att0?)?.rot).normalize();
                let (qt, wt) = match goal {
                    Some(q) => (q, Vec3::ZERO),
                    None => {
                        let a1 = m.att1?;
                        (
                            Quat::from_mat3(&self.attachment_xform(doc, a1)?.rot).normalize(),
                            self.attachment_motion(doc, a1).1,
                        )
                    }
                };
                let theta = if primary_only {
                    let arc = Quat::from_rotation_arc(q0 * Vec3::X, qt * Vec3::X);
                    rot_error(Quat::IDENTITY, arc)
                } else {
                    rot_error(q0, qt)
                };
                if rigid {
                    (
                        Vec3::ZERO,
                        st.torque_for(wt + mech::CONSTRAINT_RIGID_FRACTION * theta / h, h),
                    )
                } else {
                    let wr = critical(st.w - wt, theta, resp, h).clamp_length_max(max_angvel);
                    (
                        Vec3::ZERO,
                        st.torque_for(wt + wr, h).clamp_length_max(max_torque),
                    )
                }
            }
            Law::BodyAngularVelocity { w, max, p } => {
                // Angular velocity servo: torque P·(goal − ω), implicit.
                let p = (p * mech::BODY_MOVER_P_SCALE).max(0.0);
                (
                    Vec3::ZERO,
                    clamp_axes(st.angular_servo(Vec3::ZERO, 0.0, 0.0, p, w, h), max),
                )
            }
            Law::AngularVelocity { w, frame, max } => {
                let goal = self.frame_rot(doc, m, part, frame)? * w;
                let wn = st.w + mech::CONSTRAINT_RIGID_FRACTION * (goal - st.w);
                (Vec3::ZERO, st.torque_for(wn, h).clamp_length_max(max))
            }
        })
    }

    /// Puts every mover's force and torque on its body for the next step.
    /// Forces from the previous step are cleared first; bodies that get a
    /// non-zero push are woken.
    fn apply_movers(&mut self, doc: Option<&Document>) {
        for h in self.pushed.drain() {
            if let Some(b) = self.world.bodies.get_mut(h) {
                b.reset_forces(false);
                b.reset_torques(false);
            }
        }
        for t in self.lv_track.values_mut() {
            t.live = false;
        }
        // RUSTUDIO_SOLVER=studio: every mover class is the solver's (rows, a Solver::Force
        // item, or a JOINT Open hook): studio_constraints.
        let studio = self.studio.is_some();
        let has_work = (!studio && !self.movers.is_empty()) || !self.hums.foreign.is_empty();
        let Some(doc) = doc.filter(|_| has_work) else {
            self.lv_track.clear();
            if !has_work {
                self.pushed_last.clear();
            }
            return;
        };
        let h = self.world.integration_parameters.dt;
        let g = gv(self.world.gravity);
        let mut out = std::mem::take(&mut self.scratch_mover_out);
        out.clear();
        let mut states = std::mem::take(&mut self.scratch_mover_states);
        states.clear();
        let mut lv_axes: HashMap<rp::RigidBodyHandle, Vec<Vec3>> = HashMap::default();
        // (A client-owned assembly's movers too: their connectors are built from the
        // client's document, physics_joints.rs `studio_constraints`.)
        for m in self.movers.values().filter(|_| !studio).chain(self.hums.foreign.values()) {
            // A character's part rides on its Humanoid body (physics_humanoid.rs).
            let (body, part) = match self.parts.get(&m.part) {
                Some(pb) => {
                    let Some(body) = pb.asm.and_then(|id| self.asms.get(&id)).map(|a| a.body) else {
                        continue;
                    };
                    let Some(b) = self.world.bodies.get(body) else {
                        continue;
                    };
                    (body, xform(&(*b.position() * pb.local)))
                }
                None => {
                    let (Some(body), Some(xf)) = (self.humanoid_body_of(m.part), self.humanoid_part_xform(m.part)) else {
                        continue;
                    };
                    (body, xf)
                }
            };
            let Some(b) = self.world.bodies.get(body) else {
                continue;
            };
            if !states.contains_key(&body) {
                let Some(st) = BodyState::of(b) else { continue };
                states.insert(body, st);
            }
            let st = &states[&body];
            if let Some((f, t)) = self.mover_effort(doc, m, st, &part, g, h) {
                if f.is_finite() && t.is_finite() {
                    // Studio's force accumulator holds the
                    // force-type movers, not the solver constraints.
                    if matches!(m.law, Law::Force { .. } | Law::Torque { .. }) {
                        let e = self.hums.fext.entry(body).or_default();
                        e.0 += f;
                        e.1 += t;
                    }
                    out.push((body, f, t));
                    if let Some(axes) = self.unlimited_velocity_axes(doc, m, &part) {
                        lv_axes.entry(body).or_default().extend(axes);
                    }
                }
            }
        }
        // Unlimited LinearVelocity: last step's friction loss made up, and
        // the velocity the push should give recorded for after the step.
        let mut totals = std::mem::take(&mut self.scratch_mover_totals);
        totals.clear();
        if !lv_axes.is_empty() {
            for (body, f, _) in &out {
                *totals.entry(*body).or_default() += *f;
            }
            for (body, list) in lv_axes {
                let Some(st) = states.get(&body) else { continue };
                let mut axes = [Vec3::ZERO; 3];
                let mut n = 0;
                for a in list {
                    let mut a = a;
                    for b in &axes[..n] {
                        a -= *b * b.dot(a);
                    }
                    if n < 3 && a.length_squared() > 1e-6 {
                        axes[n] = a.normalize();
                        n += 1;
                    }
                }
                let t = self.lv_track.entry(body).or_default();
                let make_up = if t.n == n { t.make_up } else { Vec3::ZERO };
                let f_make_up = st.mass * make_up / h;
                out.push((body, f_make_up, Vec3::ZERO));
                let total = totals.get(&body).copied().unwrap_or(Vec3::ZERO) + f_make_up;
                *t = LvTrack {
                    axes,
                    n,
                    v_pred: st.v + (total / st.mass + g) * h,
                    make_up,
                    live: true,
                };
            }
        }
        self.lv_track.retain(|_, t| t.live);
        // Each body's total push this step.
        let mut push = std::mem::take(&mut self.scratch_mover_push);
        push.clear();
        for (body, f, t) in &out {
            let e = push.entry(*body).or_default();
            e.0 += *f;
            e.1 += *t;
        }
        // (Changed: by more than 1 % of itself plus 0.1 % of the body's
        // weight, per stud for torques: resting contact jitter stays below.)
        let changed = |now: Vec3, was: Vec3, floor: f32| (now - was).length() > 0.01 * now.length().max(was.length()) + floor;
        let gravity = self.gravity;
        let last = std::mem::take(&mut self.pushed_last);
        for (body, (f, t)) in push.drain() {
            if let Some(b) = self.world.bodies.get_mut(body) {
                let floor = 1e-3 * b.mass() * gravity + 1e-3;
                // A steady push doesn't keep its assembly awake: Studio lets a
                // resting part with a BodyForce or BodyGyro sleep
                // (checks/Place B-perf/sleep_probe.server.luau: 0 awake parts in
                // Vinegar), while a push that is still changing (a
                // BodyPosition closing on its goal, a gyro fighting a jiggle)
                // keeps it awake. Waking on every push reset rapier's sleep
                // timer each step, so no mover-held body ever slept. Mover
                // property changes wake the body in `sync`.
                let wake = last.get(&body).is_none_or(|(lf, lt)| changed(f, *lf, floor) || changed(t, *lt, floor));
                b.add_force(rv(f), wake);
                b.add_torque(rv(t), wake);
                self.pushed_last.insert(body, (f, t));
                self.pushed.insert(body);
            }
        }
        out.clear();
        states.clear();
        totals.clear();
        self.scratch_mover_out = out;
        self.scratch_mover_states = states;
        self.scratch_mover_totals = totals;
        self.scratch_mover_push = push;
    }

    /// A script set a part's CFrame: move its collider, or its whole assembly.
    fn teleport(&mut self, r: Ref, xf: &Xform) {
        let Some(pb) = self.parts.get(&r) else { return };
        let target = pose(xf);
        match pb.asm.and_then(|id| self.asms.get(&id)) {
            None => {
                // Fixed collider: keep the shape's own turn (cylinders).
                // A pose within `follower_eps` of where the collider is isn't
                // set again: setting it flags the collider modified (a
                // broad-phase leaf update every step). Place B's client moves
                // ~850 far-off NPC limbs by 0.0001–0.03 studs every frame.
                // Compared against the collider itself, so a slow real move
                // still lands once it passes the tolerance.
                let shape_offset = self.shape_offset(pb.collider);
                let (ep, er) = self.follower_eps;
                if let Some(c) = self.world.colliders.get(pb.collider) {
                    let want = target * shape_offset;
                    let cur = *c.position();
                    let same = cur == want
                        || ((cur.translation - want.translation).length_squared() < ep * ep
                            && cur.rotation.dot(want.rotation).abs() > 1.0 - er);
                    if !same {
                        self.world.colliders.get_mut(pb.collider).unwrap().set_position(want);
                        if let Some(sv) = self.studio.as_mut() {
                            sv.support_changed(pb.collider);
                        }
                    }
                }
            }
            Some(a) => {
                let body_pose = target * pb.local.inverse();
                let body = a.body;
                if let Some(b) = self.world.bodies.get(body) {
                    let cur = xform(b.position());
                    let want = xform(&body_pose);
                    if (cur.pos - want.pos).length() > 1e-4 || !cur.rot.abs_diff_eq(want.rot, 1e-4)
                    {
                        self.world.bodies.get_mut(body).unwrap().set_position(body_pose, true);
                    }
                }
            }
        }
    }

    /// The cylinder's turn inside its part (identity for other shapes).
    fn shape_offset(&self, c: rp::ColliderHandle) -> rp::Pose {
        let Some(col) = self.world.colliders.get(c) else {
            return rp::Pose::IDENTITY;
        };
        if let Some(o) = self.union_offsets.get(&c) {
            *o
        } else if col.shape().as_cylinder().is_some() || col.shape().as_round_cylinder().is_some() {
            rp::Pose::from_parts(
                rp::Vector::ZERO,
                rp::Rotation::from_rotation_z(-std::f32::consts::FRAC_PI_2),
            )
        } else {
            rp::Pose::IDENTITY
        }
    }

    fn body_of(&self, r: Ref) -> Option<rp::RigidBodyHandle> {
        let Some(pb) = self.parts.get(&r) else {
            return self.link.body_of(r).or_else(|| self.humanoid_body_of(r));
        };
        let id = pb.asm?;
        self.asms.get(&id).map(|a| a.body)
    }

    /// Harness (--solver-ticks RUSTUDIO_SOLVER_REPLAY): puts a part's body exactly at
    /// a recorded pose and velocity (no teleport tolerance).
    pub fn harness_set_state(&mut self, r: Ref, xf: &Xform, v: Vec3, w: Vec3) {
        let Some(pb) = self.parts.get(&r) else { return };
        let Some(a) = pb.asm.and_then(|id| self.asms.get(&id)) else { return };
        let body_pose = pose(xf) * pb.local.inverse();
        if let Some(b) = self.world.bodies.get_mut(a.body) {
            b.set_position(body_pose, true);
            b.set_linvel(rv(v), true);
            b.set_angvel(rv(w), true);
        }
    }

    pub fn set_velocity(&mut self, r: Ref, v: Vec3) {
        if !v.is_finite() {
            return;
        }
        // A part made this frame has no body until the next sync.
        if !self.parts.contains_key(&r) && !self.hums.of_part.contains_key(&r) {
            self.pending_vel.insert(r, (v, 30));
            return;
        }
        if let Some(body) = self.body_of(r) {
            if let Some(b) = self.world.bodies.get_mut(body) {
                if b.is_dynamic() {
                    b.set_linvel(rv(v), true);
                    return;
                }
            }
        }
        // Anchored: kept for what stands on it (a conveyor).
        self.anchored_vel.insert(r, v);
    }

    /// The loose bodies the given assembly roots are in (the parts a player owns:
    /// SetNetworkOwner(player) on their roots).
    pub fn owned_bodies(&self, roots: &[Ref]) -> HashSet<rp::RigidBodyHandle> {
        roots
            .iter()
            .filter_map(|r| self.body_of(*r))
            .filter(|b| self.world.bodies.get(*b).is_some_and(|b| b.is_dynamic()))
            .collect()
    }

    /// Whether part `r` moves with one of `bodies`.
    pub fn in_bodies(&self, r: Ref, bodies: &HashSet<rp::RigidBodyHandle>) -> bool {
        !bodies.is_empty() && self.parts.contains_key(&r) && self.body_of(r).is_some_and(|b| bodies.contains(&b))
    }

    /// AssemblyAngularVelocity written (`add` = false) or changed by `w` (an angular
    /// impulse's share, `add` = true) on a loose part's assembly.
    pub fn set_spin(&mut self, r: Ref, w: Vec3, add: bool) {
        if !w.is_finite() {
            return;
        }
        if let Some(b) = self.body_of(r).and_then(|body| self.world.bodies.get_mut(body)) {
            if b.is_dynamic() {
                let w = if add { gv(b.angvel()) + w } else { w };
                b.set_angvel(rv(w), true);
            }
        }
    }

    /// RUSTUDIO_TICK_DUMP=FILE (checks/humanoid-physics/ticks/solver, character
    /// scenes in Play): once Workspace.StepLab holds a child named "Tick0", every
    /// world tick appends `tick name` + the 18 columns of --solver-ticks for the
    /// parts named in RUSTUDIO_TICK_TRACK (comma-separated, searched under
    /// StepLab), positions relative to RUSTUDIO_TICK_ORIGIN (default 3000,500,3000).
    /// Only the world that first sees Tick0 with a moving tracked part dumps.
    fn dump_tick(&self, doc: &Document) {
        use std::io::Write;
        struct Dump {
            out: std::io::BufWriter<std::fs::File>,
            owner: usize,
            start: u64,
            names: Vec<String>,
            origin: [f64; 3],
        }
        static DUMP: Mutex<Option<Dump>> = Mutex::new(None);
        // (The server's world: the client's records `fresh` and holds only what
        // is near its own bodies.)
        if self.fresh.is_some() {
            return;
        }
        let me = self as *const Self as usize;
        let mut g = DUMP.lock().unwrap_or_else(|e| e.into_inner());
        if g.as_ref().is_some_and(|d| d.owner != me) {
            return;
        }
        let Some(ws) = doc.workspace() else { return };
        let Some(lab) = doc.find_named(ws, "StepLab") else { return };
        if g.is_none() {
            if doc.find_named(lab, "Tick0").is_none() {
                return;
            }
            let names: Vec<String> = std::env::var("RUSTUDIO_TICK_TRACK").unwrap_or_default().split(',').filter(|n| !n.is_empty()).map(String::from).collect();
            let moving = names.iter().filter_map(|n| find_path(doc, lab, n)).any(|r| self.part_motion(r).is_some());
            let Ok(f) = std::fs::File::create(std::env::var("RUSTUDIO_TICK_DUMP").unwrap_or_default()) else { return };
            if !moving {
                return;
            }
            let o: Vec<f64> = std::env::var("RUSTUDIO_TICK_ORIGIN").unwrap_or_else(|_| "3000,500,3000".into()).split(',').filter_map(|x| x.parse().ok()).collect();
            let mut out = std::io::BufWriter::new(f);
            writeln!(out, "# engine rustudio-play solver {} start step {}", crate::solver::kind().name(), self.steps).ok();
            *g = Some(Dump { out, owner: me, start: self.steps, names, origin: [o[0], o[1], o[2]] });
        }
        let Some(d) = g.as_mut() else { return };
        let t = self.steps - d.start;
        for n in &d.names {
            let Some(r) = find_path(doc, lab, n) else { continue };
            let xf = match self.humanoid_part_xform(r) {
                Some(x) => x,
                None => {
                    let Some(pb) = self.parts.get(&r) else { continue };
                    let Some(b) = pb.asm.and_then(|a| self.asms.get(&a)).and_then(|a| self.world.bodies.get(a.body)) else { continue };
                    xform(&(*b.position() * pb.local))
                }
            };
            let (v, w) = self.part_motion(r).unwrap_or((Vec3::ZERO, Vec3::ZERO));
            let m = xf.rot;
            writeln!(
                d.out,
                "{t} {n} {:.9e} {:.9e} {:.9e} {:.9e} {:.9e} {:.9e} {:.9e} {:.9e} {:.9e} {:.9e} {:.9e} {:.9e} {:.9e} {:.9e} {:.9e} {:.9e} {:.9e} {:.9e}",
                xf.pos.x as f64 - d.origin[0], xf.pos.y as f64 - d.origin[1], xf.pos.z as f64 - d.origin[2],
                m.x_axis.x, m.y_axis.x, m.z_axis.x, m.x_axis.y, m.y_axis.y, m.z_axis.y, m.x_axis.z, m.y_axis.z, m.z_axis.z,
                v.x, v.y, v.z, w.x, w.y, w.z
            )
            .ok();
        }
        d.out.flush().ok();
    }

    /// The velocities of the body a part rides on: (centre-of-mass linear,
    /// angular), as Studio's AssemblyLinearVelocity / AssemblyAngularVelocity.
    /// None for a fixed part. (checks/humanoid-physics/ticks/solver)
    pub fn part_motion(&self, r: Ref) -> Option<(Vec3, Vec3)> {
        let b = self.world.bodies.get(self.body_of(r)?)?;
        b.is_dynamic_or_kinematic().then(|| (gv(b.linvel()), gv(b.angvel())))
    }

    /// Sets the angular velocity of the body a part rides on.
    pub fn set_angular_velocity(&mut self, r: Ref, w: Vec3) {
        if !w.is_finite() {
            return;
        }
        if let Some(body) = self.body_of(r) {
            if let Some(b) = self.world.bodies.get_mut(body) {
                if b.is_dynamic() {
                    b.set_angvel(rv(w), true);
                }
            }
        }
    }

    /// Linear velocities of the parts on moving assemblies.
    pub fn velocities(&self) -> rustc_hash::FxHashMap<Ref, Vec3> {
        let mut out = HashMap::default();
        self.velocities_into(&mut out);
        out
    }

    /// Fills `out` with linear velocities of parts on moving assemblies, reusing its allocation.
    pub fn velocities_into(&self, out: &mut rustc_hash::FxHashMap<Ref, Vec3>) {
        out.clear();
        for a in self.asms.values() {
            let Some(b) = self.world.bodies.get(a.body) else {
                continue;
            };
            let v = gv(b.linvel());
            for r in &a.parts {
                out.insert(*r, v);
            }
        }
        for h in self.hums.by_model.values() {
            let Some(b) = self.world.bodies.get(h.body) else {
                continue;
            };
            let v = gv(b.linvel());
            for p in &h.parts {
                out.insert(p.part, v);
            }
        }
    }

    /// rapier's own per-stage timings of the last step (ms), plus how many
    /// movers and terrain triangles the world holds.
    pub fn stage_times(&self) -> String {
        let c = &self.world.physics_pipeline.counters;
        format!(
            "collision {:.2} islands {:.2} solver {:.2} ccd {:.2} total {:.2} movers {} terrain_tris {}",
            c.collision_detection_time_ms(),
            c.island_construction_time_ms(),
            c.solver_time_ms(),
            c.ccd_time_ms(),
            c.step_time_ms(),
            self.mover_count(),
            self.terrain_triangles()
        )
    }

    /// Dynamic assemblies that are awake right now.
    pub fn awake(&self) -> usize {
        self.asms
            .values()
            .filter(|a| {
                self.world
                    .bodies
                    .get(a.body)
                    .is_some_and(|b| !b.is_sleeping())
            })
            .count()
    }

    /// A few awake assemblies: (first part, position, velocity, part count).
    pub fn awake_sample(&self, n: usize) -> Vec<(Ref, Vec3, Vec3, usize)> {
        self.asms
            .values()
            .filter_map(|a| {
                let b = self.world.bodies.get(a.body)?;
                (!b.is_sleeping()).then(|| {
                    (
                        a.parts[0],
                        gv(b.translation()),
                        gv(b.linvel()),
                        a.parts.len(),
                    )
                })
            })
            .take(n)
            .collect()
    }

    /// How many dynamic assemblies and fixed colliders exist.
    pub fn counts(&self) -> (usize, usize) {
        (
            self.asms.len(),
            self.parts.values().filter(|p| p.asm.is_none()).count(),
        )
    }

    /// Workspace.Gravity as it is now. Roblox applies a script's change at
    /// once (Place A sets 64 = the source game's 800 units/s² from Server/Main after Play has
    /// started); read only at `new`, the change never reached the solver or
    /// the Humanoid, which then fell at the place's 196.2.
    /// Whether frames carry wall time (Play) rather than a fixed step: only then does the
    /// environmental throttle adapt its level to the cost (throttle.rs).
    pub fn set_realtime(&mut self, on: bool) {
        self.realtime = on;
    }

    pub fn sync_gravity(&mut self, doc: &Document) {
        let g = doc
            .workspace()
            .and_then(|w| f32_of(doc.prop(w, "Gravity")))
            .unwrap_or(mech::GRAVITY);
        if g.is_finite() && g != self.gravity {
            self.gravity = g;
            self.world.gravity = rp::Vector::new(0.0, -g, 0.0);
        }
        let h = doc.workspace().and_then(|w| f32_of(doc.prop(w, "FallenPartsDestroyHeight"))).unwrap_or(mech::FALLEN_PARTS_HEIGHT);
        // Studio clamps the property to -50 000 (it cannot be set lower).
        self.fallen_height = if h.is_finite() { h.max(-50_000.0) } else { mech::FALLEN_PARTS_HEIGHT };
    }

    /// Advances the simulation in fixed steps and writes moved parts' CFrames
    /// back into the document.
    /// The parts something hears touches of (a Touched / TouchEnded / … connection on
    /// the part, or Humanoid.Touched on its character): the others' colliders go quiet.
    pub fn set_touch_interest(&mut self, parts: rustc_hash::FxHashSet<Ref>) {
        if self.touch_parts.as_ref() != Some(&parts) {
            self.touch_parts = Some(parts);
            self.touch_refresh = true;
        }
    }

    fn register_collider(&mut self, handle: rp::ColliderHandle, part: Ref) {
        self.by_collider.insert(handle, part);
        // Studio's ContactManager::onAssemblyAdded inserts into the query
        // broad phase before the next world step (including floor rays).
        if self.query_live {
            let world = &mut self.world;
            if let Some(collider) = world.colliders.get(handle) {
                let aabb = collider.compute_broad_phase_aabb(&world.integration_parameters, &world.bodies);
                world.broad_phase.set_aabb(&world.integration_parameters, handle, aabb);
            }
        }
        if self.touch_parts.is_some() && !self.touch_refresh {
            self.touch_pending.push(handle);
        }
    }

    /// Studio tests a part's overlaps only when it has a TouchTransmitter (a script
    /// connected to its touch events): an NPC's 1271 CanCollide=false limbs and
    /// accessories in the NPC test place have none (204 weapon Handles do), and overlap tests
    /// of such pairs were most of rustudio's collision step. A sensor pair between two
    /// parts nobody hears is never made (rapier `touch_quiet`); it would only have
    /// fired events with no listener. Contact pairs are unaffected.
    fn apply_touch_quiet(&mut self) {
        let Some(set) = &self.touch_parts else { return };
        let colliders = &mut self.world.colliders;
        let mut update = |c, r| {
            let quiet = !set.contains(&r);
            if colliders.get(c).is_some_and(|co| co.touch_quiet() != quiet) {
                colliders.get_mut(c).unwrap().set_touch_quiet(quiet);
            }
        };
        if std::mem::take(&mut self.touch_refresh) {
            rustudio_core::bench::add("ph_touch_refresh", 0.0, self.by_collider.len() as u64);
            for (&c, &r) in &self.by_collider {
                update(c, r);
            }
            self.touch_pending.clear();
        } else {
            for c in self.touch_pending.drain(..) {
                if let Some(&r) = self.by_collider.get(&c) {
                    update(c, r);
                }
            }
        }
    }

    pub fn step(&mut self, doc: &mut Document, dt: f32) -> StepResult {
        let solve = rustudio_core::bench::scope("physics_solve");
        let frame = self.prepare_frame(doc, dt);
        if frame.stepped {
            if let Some(pool) = self.step_pool() {
                let start = std::time::Instant::now();
                let sections = pool.install(|| self.measure_batch(Some(doc), &frame));
                rustudio_core::bench::add("physics_join_wall", start.elapsed().as_secs_f64() * 1000.0, 1);
                for (name, work, calls) in sections {
                    rustudio_core::bench::add(name, work, calls);
                }
            } else {
                with_inline_pool(|pool| match pool {
                    Some(pool) => pool.install(|| self.advance_world(Some(doc), &frame)),
                    None => self.advance_world(Some(doc), &frame),
                });
            }
        }
        drop(solve);
        self.finish_frame(doc, frame)
    }

    /// Start a worker-owned step when all per-tick inputs are already held
    /// by the solver. Legacy movers and tick dumps can read the live DOM.
    pub fn start_frame(
        mut self: Box<Self>,
        doc: &mut Document,
        dt: f32,
    ) -> Result<PhysicsJob, Box<Self>> {
        static PIPELINE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let enabled = *PIPELINE.get_or_init(|| std::env::var("RUSTUDIO_PHYSICS_PIPELINE").as_deref() != Ok("0"));
        if !enabled || self.studio.is_none() || !self.hums.foreign.is_empty() || tick_dump_on() {
            return Err(self);
        }
        let Some(pool) = self.step_pool() else { return Err(self) };
        let _solve = rustudio_core::bench::scope("physics_solve");
        let frame = self.prepare_frame(doc, dt);
        self.hurry.store(false, std::sync::atomic::Ordering::Relaxed);
        let hurry = self.hurry.clone();
        self.progress.store(0, std::sync::atomic::Ordering::Relaxed);
        let progress = self.progress.clone();
        let mut planned = 0;
        if frame.stepped {
            let mut a = self.accum;
            while planned < frame.max_steps && a > frame.due {
                a -= frame.h;
                planned += 1;
            }
        }
        let (full_ms, hurried_ms) = (self.tick_full_ms, self.tick_hurried_ms);
        let (send, result) = std::sync::mpsc::sync_channel(1);
        pool.spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let sections = self.measure_batch(None, &frame);
                (self, frame, sections)
            }));
            let _ = send.send(result);
        });
        Ok(PhysicsJob { result, hurry, progress, planned: planned as u32, full_ms, hurried_ms })
    }

    fn measure_batch(&mut self, doc: Option<&Document>, frame: &PhysicsFrame) -> Vec<(&'static str, f64, u64)> {
        let start = std::time::Instant::now();
        let before = self.steps;
        {
            let _worker = rustudio_core::bench::scope("physics_solve_worker");
            if frame.stepped {
                self.advance_world(doc, frame);
            }
        }
        let ticks = self.steps - before;
        if doc.is_none() {
            rustudio_core::bench::add("physics_batch_ticks", 0.0, ticks);
            if ticks >= frame.max_steps as u64 {
                rustudio_core::bench::add("physics_batch_tick_cap", 0.0, 1);
            }
            if let Some(solver) = &self.studio {
                rustudio_core::bench::add("physics_batch_awake", 0.0, u64::from(solver.stats.awake));
                rustudio_core::bench::add("physics_batch_largest_island", 0.0, u64::from(solver.stats.largest_island));
            }
        }
        rustudio_core::bench::add("physics_batch_wall", start.elapsed().as_secs_f64() * 1000.0, 1);
        rustudio_core::bench::take_sections()
    }

    /// Drives `HingeConstraint` wheels connected to a `VehicleSeat`'s assembly
    /// using the seat's `ThrottleFloat`, `SteerFloat`, `MaxSpeed`, `Torque`, and `TurnSpeed`.
    fn apply_vehicle_seats(&mut self, doc: &mut Document) {
        if self.joint_cons.is_empty() || self.vehicle_seats.is_empty() {
            return;
        }
        let Some(ws) = doc.workspace() else { return };
        let mut asm_seat: HashMap<u32, Option<Ref>> = HashMap::default();
        let find_seat = |part: Ref, asm_seat: &mut HashMap<u32, Option<Ref>>, doc: &Document| -> Option<Ref> {
            if let Some(asm_id) = self.parts.get(&part).and_then(|pb| pb.asm) {
                if let Some(&cached) = asm_seat.get(&asm_id) {
                    return cached;
                }
                let found = self.asms.get(&asm_id).and_then(|a| {
                    a.parts
                        .iter()
                        .copied()
                        .find(|&r| doc.class_of(r).as_deref() == Some("VehicleSeat"))
                });
                asm_seat.insert(asm_id, found);
                return found;
            }
            if doc.class_of(part).as_deref() == Some("VehicleSeat") {
                return Some(part);
            }
            let mut visited: HashSet<Ref> = HashSet::default();
            let mut stack = vec![part];
            visited.insert(part);
            while let Some(cur) = stack.pop() {
                if visited.len() > 64 {
                    break;
                }
                if let Some(neighbors) = self.adj.get(&cur) {
                    for &n in neighbors {
                        if !visited.insert(n) {
                            continue;
                        }
                        if doc.class_of(n).as_deref() == Some("VehicleSeat") {
                            return Some(n);
                        }
                        stack.push(n);
                    }
                }
            }
            None
        };

        // Map assemblies attached to a VehicleSeat assembly via non-motor joints
        // (e.g. steering knuckles / suspension arms) so front-wheel motor hinges
        // mounted on steering knuckles also find their VehicleSeat.
        let mut knuckle_seat: HashMap<u32, Ref> = HashMap::default();
        for &jc in &self.joint_cons {
            if !doc.is_ancestor(ws, jc) || !bool_prop(doc, jc, "Enabled", true) {
                continue;
            }
            let cls = doc.class_of(jc);
            if cls.as_deref() == Some("HingeConstraint") && enum_u32(doc.prop(jc, "ActuatorType")) == Some(1) {
                continue;
            }
            let (Some(a0), Some(a1)) = (ref_prop(doc, jc, "Attachment0"), ref_prop(doc, jc, "Attachment1")) else {
                continue;
            };
            let (Some(p0), Some(p1)) = (attachment_part(doc, a0), attachment_part(doc, a1)) else {
                continue;
            };
            let (Some(m0), Some(m1)) = (
                self.parts.get(&p0).and_then(|pb| pb.asm),
                self.parts.get(&p1).and_then(|pb| pb.asm),
            ) else {
                continue;
            };
            if m0 == m1 {
                continue;
            }
            match (find_seat(p0, &mut asm_seat, doc), find_seat(p1, &mut asm_seat, doc)) {
                (Some(s), None) => {
                    knuckle_seat.entry(m1).or_insert(s);
                }
                (None, Some(s)) => {
                    knuckle_seat.entry(m0).or_insert(s);
                }
                _ => {}
            }
        }

        // (hinge, p0, p1, target_omega, motor_torque)
        let mut updates: Vec<(Ref, Ref, Ref, f32, f32)> = Vec::new();
        for &hinge in &self.joint_cons {
            // Never override hinges that a client script (e.g. A-Chassis) is driving.
            if self.hums.client_driven_joints.contains(&hinge) {
                continue;
            }
            if doc.class_of(hinge).as_deref() != Some("HingeConstraint")
                || !doc.is_ancestor(ws, hinge)
                || !bool_prop(doc, hinge, "Enabled", true)
            {
                continue;
            }
            // Only drive Motor hinges (ActuatorType == 1); leave None (0) and Servo (2) hinges untouched.
            if enum_u32(doc.prop(hinge, "ActuatorType")) != Some(1) {
                continue;
            }
            let (Some(a0), Some(a1)) = (ref_prop(doc, hinge, "Attachment0"), ref_prop(doc, hinge, "Attachment1")) else {
                continue;
            };
            let (Some(p0), Some(p1)) = (attachment_part(doc, a0), attachment_part(doc, a1)) else {
                continue;
            };
            let asm0 = self.parts.get(&p0).and_then(|pb| pb.asm);
            let asm1 = self.parts.get(&p1).and_then(|pb| pb.asm);
            if asm0 == asm1 {
                continue;
            }
            let seat0 = find_seat(p0, &mut asm_seat, doc)
                .or_else(|| asm0.and_then(|m| knuckle_seat.get(&m).copied()));
            let seat1 = find_seat(p1, &mut asm_seat, doc)
                .or_else(|| asm1.and_then(|m| knuckle_seat.get(&m).copied()));
            let (seat, chassis_is_a0, wheel_att, wheel_part) = match (seat0, seat1) {
                (Some(s), None) => (s, true, a1, p1),
                (None, Some(s)) => (s, false, a0, p0),
                _ => continue,
            };
            if bool_prop(doc, seat, "Disabled", false) {
                continue;
            }
            let throttle = {
                let tf = num(doc, seat, "ThrottleFloat", 0.0);
                if tf.abs() > 1e-4 { tf } else { num(doc, seat, "Throttle", 0.0) }
            };
            let steer = {
                let sf = num(doc, seat, "SteerFloat", 0.0);
                if sf.abs() > 1e-4 { sf } else { num(doc, seat, "Steer", 0.0) }
            };
            let torque = num(doc, seat, "Torque", 10.0).max(0.0);
            let max_speed = num(doc, seat, "MaxSpeed", 25.0).max(0.0);
            if torque <= 0.0 || max_speed <= 0.0 {
                continue;
            }
            let turn_speed = num(doc, seat, "TurnSpeed", 1.0).max(0.0);
            let Some(seat_xf) = self.part_xform(doc, seat).or_else(|| xform_of(doc, seat)) else {
                continue;
            };
            let seat_right = seat_xf.rot.x_axis;

            let wheel_pos = self
                .part_xform(doc, wheel_part)
                .and_then(|wp| {
                    let wp_doc = xform_of(doc, wheel_part)?;
                    let wa_doc = rustudio_core::attachment::world(doc, wheel_att, false)?;
                    let local_pos = wp_doc.rot.transpose() * (wa_doc.pos - wp_doc.pos);
                    Some(wp.pos + wp.rot * local_pos)
                })
                .or_else(|| self.part_xform(doc, wheel_part).map(|x| x.pos))
                .or_else(|| xform_of(doc, wheel_part).map(|x| x.pos));
            let Some(wheel_pos) = wheel_pos else { continue };
            let side = (wheel_pos - seat_xf.pos).dot(seat_right);

            let steer_term = if side > 1e-4 {
                -steer * turn_speed
            } else if side < -1e-4 {
                steer * turn_speed
            } else {
                0.0
            };
            let drive_speed = (throttle + steer_term).clamp(-1.0, 1.0) * max_speed;

            let a0_axis = self
                .part_xform(doc, p0)
                .and_then(|p0_now| {
                    let p0_doc = xform_of(doc, p0)?;
                    let a0_doc = rustudio_core::attachment::world(doc, a0, false)?;
                    let local_rot = p0_doc.rot.transpose() * a0_doc.rot;
                    Some(p0_now.rot * local_rot.x_axis)
                })
                .or_else(|| rustudio_core::attachment::world(doc, a0, false).map(|a| a.rot.x_axis))
                .unwrap_or(seat_right);

            let wheel_size = vec3_of(doc.prop(wheel_part, "Size")).unwrap_or(Vec3::splat(2.0));
            let wheel_rot = self
                .part_xform(doc, wheel_part)
                .or_else(|| xform_of(doc, wheel_part))
                .map_or(Mat3::IDENTITY, |x| x.rot);
            let local_axis = (wheel_rot.transpose() * a0_axis).abs();
            let wheel_radius = if local_axis.x >= local_axis.y && local_axis.x >= local_axis.z {
                0.5 * wheel_size.y.max(wheel_size.z)
            } else if local_axis.y >= local_axis.z {
                0.5 * wheel_size.x.max(wheel_size.z)
            } else {
                0.5 * wheel_size.x.max(wheel_size.y)
            }
            .max(0.25);

            // Forward rolling (+drive_speed along -seat_z) needs wheel angular velocity along -seat_right.
            let dir_sign = if a0_axis.dot(seat_right) >= 0.0 { -1.0 } else { 1.0 };
            let order_sign = if chassis_is_a0 { 1.0 } else { -1.0 };
            let target_omega = (drive_speed / wheel_radius) * dir_sign * order_sign;

            let motor_torque = torque * 1000.0;
            updates.push((hinge, p0, p1, target_omega, motor_torque));
        }

        for (hinge, p0, p1, target_omega, base_torque) in updates {
            let prev_vel = num(doc, hinge, "AngularVelocity", 0.0);
            let prev_torque = num(doc, hinge, "MotorMaxTorque", 0.0);
            let motor_torque = if prev_torque > base_torque { prev_torque } else { base_torque };
            let vel_changed = (prev_vel - target_omega).abs() > 1e-4;
            let torque_changed = (prev_torque - motor_torque).abs() > 1e-4;
            if vel_changed || torque_changed {
                if let Some(inst) = doc.dom.get_by_ref_mut(hinge) {
                    if vel_changed {
                        inst.properties.insert(ustr("AngularVelocity"), Variant::Float32(target_omega));
                    }
                    if torque_changed {
                        inst.properties.insert(ustr("MotorMaxTorque"), Variant::Float32(motor_torque));
                    }
                }
                if vel_changed {
                    doc.mark_prop(hinge, ustr("AngularVelocity"));
                }
                if torque_changed {
                    doc.mark_prop(hinge, ustr("MotorMaxTorque"));
                }
            }
            if target_omega.abs() > 1e-4 || vel_changed {
                for p in [p0, p1] {
                    if let Some(bh) = self.body_of(p) {
                        if let Some(b) = self.world.bodies.get_mut(bh) {
                            b.wake_up(true);
                        }
                        if let Some(sv) = self.studio.as_mut() {
                            sv.property_wake(bh);
                        }
                    }
                }
            }
        }
    }

    fn prepare_frame(&mut self, doc: &mut Document, dt: f32) -> PhysicsFrame {
        self.apply_touch_quiet();
        self.sync_gravity(doc);
        self.take_script_impulses(doc.id);
        for (r, (v, left)) in std::mem::take(&mut self.pending_vel) {
            if self.parts.contains_key(&r) {
                self.set_velocity(r, v);
            } else if left > 0 {
                self.pending_vel.insert(r, (v, left - 1));
            }
        }
        self.throttle.mode = doc
            .workspace()
            .and_then(|w| match doc.prop(w, "PhysicsEnvironmentalThrottle") {
                Some(Variant::Enum(e)) => Some(crate::throttle::Mode::from_value(e.to_u32())),
                _ => None,
            })
            .unwrap_or_default();
        // Harness: RUSTUDIO_PHYSICS_ENV_THROTTLE=<enum value> overrides the property
        // (it is not scriptable; 2 = Always measures Humanoid-only ticks).
        static FORCE: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
        if let Some(v) = *FORCE.get_or_init(|| std::env::var("RUSTUDIO_PHYSICS_ENV_THROTTLE").ok().and_then(|v| v.parse().ok())) {
            self.throttle.mode = crate::throttle::Mode::from_value(v);
        }
        let h = 1.0 / step_rate().0;
        // Studio's cyclic executive caps this frame and remembers less
        // than four steps for the next. The worker and inline paths use
        // the same frame budget, including the opening fractional tick.
        let max_steps = self.throttle.max_world_steps();
        let clamped_dt = if self.realtime {
            dt.clamp(0.0, mech::MAX_FRAME_DT)
        } else {
            dt.max(0.0)
        };
        let wanted = self.accum + clamped_dt;
        self.accum = wanted.min(h * (max_steps as f32 + mech::PHYSICS_CARRY_MAX_STEPS));
        let owed = ((wanted - self.accum) * 60.0) as u32;
        let jsc = rustudio_core::bench::scope("ph_joints");
        {
            let _v = rustudio_core::bench::scope("pj_vehicle_seats");
            self.apply_vehicle_seats(doc);
        }
        {
            let _a = rustudio_core::bench::scope("pj_apply_joints");
            self.apply_joints(doc);
        }
        {
            let _r = rustudio_core::bench::scope("pj_prune_ropes");
            self.prune_ropes(doc);
        }
        {
            let _c = rustudio_core::bench::scope("pj_studio_constraints");
            if self.studio.is_some() {
                let marks = doc.marks_for(doc::Reader::SolverJoints);
                self.studio_constraints(doc, marks);
            }
        }
        drop(jsc);
        // The world steps until it has caught up with the frame's time: a
        // tick that only part of the frame's time covers still runs now (the
        // next frame then owes less). Studio 0.747 at 60 fps: a frame a
        // little long runs 5 ticks (PostSimulation dt 0.0208) and the next
        // 3 (0.0125), never the short one first
        // (checks/humanoid-physics/feel/traces/studio.log). Waiting for whole
        // ticks instead ran 3 then 5, and a character walking at the
        // arbiter's level 2 then showed 1 and 3 solves where Studio shows 2
        // and 2.
        let due = h * 1e-3;
        let stepped = self.accum > due;
        self.hums.frame_start = true;
        PhysicsFrame { doc_id: doc.id, journal_pos: doc.journal_end(), h, max_steps, due, stepped, owed, adaptive: self.realtime }
    }

    /// Publish the completed step on the main thread before post-simulation scripts.
    pub fn finish_frame(&mut self, doc: &mut Document, frame: PhysicsFrame) -> StepResult {
        debug_assert_eq!(doc.id, frame.doc_id);
        let mut out = StepResult::default();
        if frame.stepped {
            // Stats.ContactsCount: collider pairs touching after the frame's
            // last step (read between frames; counting after every world
            // step only overwrote it).
            let external = self.studio.as_ref().map_or(0, |sv| sv.external_touching());
            rustudio_core::bench::perf::set_contacts(doc.id, self.world.narrow_phase.contact_pairs().filter(|p| p.has_any_active_contact()).count() + external);
        }
        self.mover_events(doc);
        self.publish_live(doc.id);
        let events: Vec<_> =
            std::mem::take(&mut *self.collector.0.lock().unwrap_or_else(|e| e.into_inner()));
        for (a, b, started) in events {
            if let (Some(ra), Some(rb)) = (self.by_collider.get(&a), self.by_collider.get(&b)) {
                out.touches.push((*ra, *rb, started));
            }
        }
        let cframe = ustr("CFrame");
        // UI and plugin edits can arrive while a step is running. Keep them
        // for the next sync and give them precedence over that step's poses.
        let Some(edits_slice) = doc.marks_since(frame.journal_pos) else {
            return out;
        };
        let edits_empty = edits_slice.is_empty();
        let mut skip = std::mem::take(&mut self.scratch_skip_bodies);
        skip.clear();
        if !edits_empty {
            // (Sets, not a scan of every edit for every part of every assembly:
            // A large test place has ~700 awake assemblies against a frame's edits.)
            let mut edited = std::mem::take(&mut self.scratch_edited);
            let mut edited_trees = std::mem::take(&mut self.scratch_edited_trees);
            edited.clear();
            edited_trees.clear();
            for mark in edits_slice {
                match *mark {
                    doc::Mark::Prop(part, _) => { edited.insert(part); }
                    doc::Mark::Tree(root) => { edited_trees.insert(root); }
                }
            }
            let touched = |r: Ref| {
                if edited.contains(&r) || edited_trees.contains(&r) {
                    return true;
                }
                if edited_trees.is_empty() {
                    return false;
                }
                let mut cur = doc.dom.get_by_ref(r).map(|i| i.parent());
                while let Some(p) = cur.filter(|p| p.is_some()) {
                    if edited_trees.contains(&p) {
                        return true;
                    }
                    cur = doc.dom.get_by_ref(p).map(|i| i.parent());
                }
                false
            };
            skip.extend(
                self.asms
                    .values()
                    .filter(|a| self.world.bodies.get(a.body).is_some_and(|b| !b.is_sleeping()))
                    .filter(|a| a.parts.iter().any(|r| touched(*r)))
                    .map(|a| a.body),
            );
            edited.clear();
            edited_trees.clear();
            self.scratch_edited = edited;
            self.scratch_edited_trees = edited_trees;
        }
        let use_eps = frame.adaptive && !rbx_dom_weak::deterministic();
        let mut same = 0u64;
        for a in self.asms.values() {
            let Some(b) = self.world.bodies.get(a.body) else {
                continue;
            };
            if b.is_sleeping() || (!skip.is_empty() && skip.contains(&a.body)) {
                continue;
            }
            let body_pose = *b.position();
            // Studio solver with the kept matrix: the part CFrame is the body's own R
            // (Studio copies it), not rapier's quaternion.
            let kept = self.studio.as_ref().and_then(|sv| {
                sv.body_matrix(a.body, gv(body_pose.translation), Quat::from_xyzw(body_pose.rotation.x, body_pose.rotation.y, body_pose.rotation.z, body_pose.rotation.w))
            });
            for r in &a.parts {
                let Some(pb) = self.parts.get(r) else {
                    continue;
                };
                let xf = match kept {
                    Some(m) => {
                        let lr = Mat3::from_quat(Quat::from_xyzw(pb.local.rotation.x, pb.local.rotation.y, pb.local.rotation.z, pb.local.rotation.w));
                        Xform { pos: m * gv(pb.local.translation) + gv(body_pose.translation), rot: if pb.local.rotation == rp::Rotation::IDENTITY { m } else { m * lr } }
                    }
                    None => xform(&(body_pose * pb.local)),
                };
                if xf.pos.y < self.fallen_height {
                    out.fallen.push(*r);
                }
                // An awake assembly between its solve ticks (or held by the
                // throttle, or jittering below epsilon in realtime Play) keeps
                // its existing CFrame so the journal, replication, and renderer
                // are not dirtied unnecessarily.
                let changed = match doc.dom.get_by_ref_mut(*r) {
                    Some(inst) => {
                        let cf = xf.to_cframe();
                        let unchanged = matches!(
                            inst.properties.get(&cframe),
                            Some(Variant::CFrame(old))
                                if same_bits(old, &cf) || (use_eps && near_cframe(old, &cf, 1e-4, 1e-4))
                        );
                        if unchanged {
                            false
                        } else {
                            inst.properties.insert(cframe, Variant::CFrame(cf));
                            true
                        }
                    }
                    None => true,
                };
                if changed {
                    doc.mark_prop(*r, cframe);
                    out.moved.push((*r, xf));
                } else {
                    same += 1;
                }
            }
        }
        skip.clear();
        self.scratch_skip_bodies = skip;
        rustudio_core::bench::add("ph_publish_unchanged", 0.0, same);
        // Our own CFrame writes aren't news to us.
        if edits_empty && !out.moved.is_empty() {
            if let doc::Marks::Some(rest) = doc.marks_for(doc::Reader::Physics) {
                for m in rest {
                    if !matches!(m, doc::Mark::Prop(_, n) if n == cframe) {
                        match m {
                            doc::Mark::Prop(r, _) | doc::Mark::Tree(r) => {
                                self.queued.insert(r);
                            }
                        }
                    }
                }
            }
        }
        out
    }

    /// Wakes the assembly a part belongs to (if it has one).
    fn wake_part(&mut self, r: Ref) {
        if let Some(body) = self.body_of(r) {
            if let Some(b) = self.world.bodies.get_mut(body) {
                b.wake_up(true);
            }
            if let Some(sv) = self.studio.as_mut() {
                sv.property_wake(body);
            }
        }
    }

    fn advance_world(&mut self, doc: Option<&Document>, frame: &PhysicsFrame) {
        let PhysicsFrame { doc_id, h, max_steps, due, .. } = *frame;
        let studio = self.studio.is_some();
        // A hurried job (`PhysicsJob::hurry`, real-time Play only) runs its remaining
        // ticks as throttled ones: the Humanoid assemblies step against the environment
        // held still. Unlike the throttle's frames the environment's ticks are owed, not
        // lost: `catch_up_environment` steps them while no frame is waiting.
        let can_hurry = studio && frame.adaptive && doc.is_none() && hurry_enabled();
        if let Some(sv) = self.studio.as_mut().filter(|sv| sv.throttled && sv.throttle_exempt.is_empty()) {
            sv.throttle_exempt.extend(humanoid_assemblies(&self.hums, &self.parts, &self.asms));
        }
        let mut hurried_frames = 0u64;
        // Wall-clock budget for real-time adaptive frames: always execute at least
        // one 240 Hz tick so simulation never stalls, then yield and drop excess
        // accumulator backlog if a low-end CPU exceeds the per-frame physics budget.
        let batch_start = std::time::Instant::now();
        let wall_budget = std::time::Duration::from_millis(if cfg!(target_os = "android") { 28 } else { 40 });
        // The environmental throttle decides per 60 Hz frame (a group of
        // maxLevel ticks); an unthrottled frame's wall time feeds its level
        // (its ticks may span two batches).
        for step_idx in 0..max_steps {
            if self.accum <= due {
                break;
            }
            if frame.adaptive && step_idx >= 1 && batch_start.elapsed() >= wall_budget {
                self.accum = self.accum.min(h * mech::PHYSICS_CARRY_MAX_STEPS);
                rustudio_core::bench::add("physics_wall_budget_cut", 0.0, 1);
                break;
            }
            let tick_start = std::time::Instant::now();
            if let Some(sv) = self.studio.as_mut() {
                let hurried = can_hurry && self.hurry.load(std::sync::atomic::Ordering::Relaxed);
                let was_throttled = sv.throttled;
                if sv.ticks % 4 == 0 {
                    let throttled = self.throttle.begin_frame();
                    // The environment joins a frame only at its own phase 0 (no partial
                    // frame owed) and sits out a hurried one.
                    self.env_hurried = !throttled && (self.env_owed % 4 != 0 || hurried);
                    if throttled || self.env_hurried {
                        self.env_starved += 1;
                    } else {
                        self.env_starved = 0;
                    }
                    if self.env_hurried {
                        self.throttle.cut();
                        hurried_frames += 1;
                    }
                    sv.throttled = throttled || self.env_hurried;
                } else if hurried && !sv.throttled {
                    self.env_hurried = true;
                    self.throttle.cut();
                    sv.throttled = true;
                    hurried_frames += 1;
                }
                if sv.throttled && (sv.ticks % 4 == 0 || !was_throttled) {
                    sv.throttle_exempt.clear();
                    sv.throttle_exempt.extend(humanoid_assemblies(&self.hums, &self.parts, &self.asms));
                }
                if self.env_hurried {
                    self.env_owed += 1;
                    if self.env_owed > ENV_OWED_MAX {
                        self.env_owed -= 4;
                        rustudio_core::bench::add("physics_env_lost_ticks", 0.0, 4);
                    }
                }
            }
            let msc = rustudio_core::bench::scope("ph_movers");
            self.apply_movers(doc);
            self.apply_drags(doc_id);
            drop(msc);
            let rsc = rustudio_core::bench::scope("ph_ropes_springs");
            if let Some(doc) = doc {
                self.apply_ropes(doc, h);
                self.apply_springs(doc, h);
            }
            drop(rsc);
            {
                let _hum = rustudio_core::bench::scope("ph_humanoid_forces");
                self.humanoid_forces(h);
            }
            self.link_forces(h);
            let wsc = rustudio_core::bench::scope("ph_world_step");
            self.world_step();
            drop(wsc);
            self.track_velocity_constraints();
            self.accum -= h;
            self.steps += 1;
            rustudio_core::profiler::frame(rustudio_core::profiler::FrameKind::Physics);
            // simulated seconds per real second (1.0 = real time)
            rustudio_core::profiler::rate("physics sim rate", rustudio_core::profiler::Cat::Physics, rustudio_core::profiler::Unit::Ratio, h as f64);
            if studio {
                self.throttle.record_tick(tick_start.elapsed().as_secs_f32() * 1000.0);
                let ms = tick_start.elapsed().as_secs_f64() * 1000.0;
                if self.env_hurried {
                    rustudio_core::bench::add("physics_hurried_tick", ms, 1);
                    ema(&mut self.tick_hurried_ms, ms as f32);
                } else if self.studio.as_ref().is_some_and(|sv| !sv.throttled) {
                    ema(&mut self.tick_full_ms, ms as f32);
                }
                self.progress.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
            if !studio {
                self.humanoid_solved();
            }
            if let Some(doc) = doc.filter(|_| tick_dump_on()) {
                self.dump_tick(doc);
            }
        }
        if studio {
            // Studio publishes moved poses after the frame's world steps.
            self.humanoid_solved();
            if frame.adaptive {
                self.throttle.adapt(1000.0 / 60.0, frame.owed);
            }
            rustudio_core::bench::add("physics_throttle_pct", self.throttle.percent(), 1);
            if hurried_frames > 0 {
                rustudio_core::bench::add("physics_hurried_frames", 0.0, hurried_frames);
            }
            self.catch_up_environment(doc, doc_id, h, frame.adaptive, batch_start, wall_budget);
        }
    }

    /// The environment's owed ticks (hurried frames, `advance_world`), oldest first, until
    /// a frame wants the world (`PhysicsJob::hurry`). Each runs at the phase the
    /// environment left off at, with the Humanoid assemblies and the client's stand-ins
    /// held still: they are already at the newer time.
    fn catch_up_environment(
        &mut self,
        doc: Option<&Document>,
        doc_id: u64,
        h: f32,
        adaptive: bool,
        batch_start: std::time::Instant,
        wall_budget: std::time::Duration,
    ) {
        if self.env_owed == 0 {
            return;
        }
        if !catch_up_enabled() {
            rustudio_core::bench::add("physics_env_lost_ticks", 0.0, u64::from(self.env_owed));
            self.env_owed = 0;
            return;
        }
        if adaptive && batch_start.elapsed() >= wall_budget {
            return;
        }
        let Some(sv) = self.studio.as_mut() else { return };
        let saved = std::mem::take(&mut sv.throttle_exempt);
        let was_throttled = std::mem::replace(&mut sv.throttled, false);
        sv.throttle_exempt.extend(humanoid_assemblies(&self.hums, &self.parts, &self.asms));
        sv.throttle_exempt.extend(self.link.proxy_bodies());
        let mut ticks = 0u64;
        // Cap per-frame environment catch-up so a slow frame cannot cascade into
        // 16 extra world steps on top of the main physics batch.
        const MAX_CATCHUP_TICKS_PER_FRAME: u64 = 4;
        // The floor: after ENV_STARVE_MAX frames without a tick the environment takes one
        // frame's worth even when hurried.
        let floor = if self.env_starved >= ENV_STARVE_MAX { 4 } else { 0 };
        while self.env_owed > 0
            && ticks < MAX_CATCHUP_TICKS_PER_FRAME
            && (ticks < floor || !self.hurry.load(std::sync::atomic::Ordering::Relaxed))
        {
            if adaptive && ticks > 0 && batch_start.elapsed() >= wall_budget {
                break;
            }
            let phase = ((4 - self.env_owed % 4) % 4) as u8;
            if let Some(sv) = self.studio.as_mut() {
                sv.env_phase = Some(phase);
            }
            {
                let _m = rustudio_core::bench::scope("ph_movers");
                self.apply_movers(doc);
                self.apply_drags(doc_id);
            }
            if let Some(doc) = doc {
                let _r = rustudio_core::bench::scope("ph_ropes_springs");
                self.apply_ropes(doc, h);
                self.apply_springs(doc, h);
            }
            let wsc = rustudio_core::bench::scope("ph_world_step");
            self.world_step();
            drop(wsc);
            self.track_velocity_constraints();
            self.env_owed -= 1;
            ticks += 1;
        }
        if let Some(sv) = self.studio.as_mut() {
            sv.env_phase = None;
            sv.throttled = was_throttled;
            sv.throttle_exempt = saved;
        }
        if ticks > 0 {
            self.env_starved = 0;
            rustudio_core::bench::add("physics_env_catchup_ticks", 0.0, ticks);
        }
    }

    /// Parallelize a frame when its previous tick had enough independent
    /// islands or contact pairs to keep more than one worker busy.
    fn step_pool(&self) -> Option<&'static rapier3d::rayon::ThreadPool> {
        static ALL_SERIAL: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *ALL_SERIAL.get_or_init(|| std::env::var_os("RUSTUDIO_SOLVER_SERIAL").is_some()) {
            return None;
        }
        let parallel = match &self.studio {
            Some(solver) => (solver.full_stats.awake >= 64 && solver.full_stats.islands >= 64)
                || solver.full_stats.contact_pairs >= 256,
            None => self.world.islands.active_bodies().count() > mech::PHYSICS_SERIAL_MAX_AWAKE,
        };
        parallel.then(par_pool).flatten().filter(|pool| pool.current_num_threads() > 1)
    }

    fn world_step(&mut self) {
        let step = rustudio_core::bench::scope("ph_step_thread");
        let (world, collector) = (&mut self.world, &self.collector);
        // (Contacts across the network-ownership boundary: physics_humanoid.rs.)
        let owner_hooks = hum_body::OwnerHooks(&self.hums.roles, self.gravity, &self.hums.mid, &self.link, &self.by_collider);
        let hooks: &dyn rp::PhysicsHooks = if self.hums.by_model.is_empty() && self.link.is_empty() { &() } else { &owner_hooks };
        if let Some(sv) = self.studio.as_mut() {
            // RUSTUDIO_SOLVER=studio: rapier's collision detection, then
            // src/solver for islands, rows, the solve and integration.
            sv.joint_instances.clear();
            for (r, l) in &self.live_joints {
                sv.joint_instances.insert(l.handle(), *r);
            }
            // Anchored parts' script velocities (conveyors): the non-sim record of
            // their contacts (solver/step.rs, STEP §7a).
            sv.anchored_vel.clear();
            for (r, v) in &self.anchored_vel {
                if let Some(c) = self.parts.get(r).map(|p| p.collider) {
                    if let Some(co) = world.colliders.get(c) {
                        sv.anchored_vel.insert(c, (*v, Vec3::ZERO, gv(co.position().translation)));
                    }
                }
            }
            let g = gv(world.gravity);
            let ((), work) = rustudio_core::bench::measure(|| sv.step(world, g, hooks, collector));
            if let Some(c) = self.census.as_ref() {
                rustudio_core::bench::add(c.section(), work, 1);
            }
            for (name, cost) in sv.take_costs() {
                rustudio_core::bench::add(name, cost, 1);
            }
        } else {
            let ((), work) = rustudio_core::bench::measure(|| world.step_with_events(hooks, collector));
            if let Some(c) = self.census.as_ref() {
                rustudio_core::bench::add(c.section(), work, 1);
            }
        }
        drop(step);
        if let Some(c) = self.census.as_mut() {
            // Under the Studio solver, awake = in that solver's last tick (sleep.rs state).
            c.observe(&self.world, self.studio.as_ref().map(|sv| &sv.bodies));
        }
    }

    /// The Studio solver's counts from its last tick (None under rapier).
    pub fn studio_stats(&self) -> Option<crate::solver::StepStats> {
        self.studio.as_ref().map(|s| s.stats)
    }

    /// A part's interaction groups from its CollisionGroup.
    fn part_groups(&self, doc: &Document, r: Ref) -> rp::InteractionGroups {
        let name = match doc.prop(r, "CollisionGroup") {
            Some(Variant::String(s)) if !s.is_empty() => s,
            _ => rustudio_core::collision_groups::DEFAULT.to_string(),
        };
        self.interaction(&name)
    }

    fn interaction(&self, group: &str) -> rp::InteractionGroups {
        let (m, f) = self.groups.lock().map(|g| g.bits(group)).unwrap_or((1, u32::MAX));
        rp::InteractionGroups::new(
            rp::Group::from_bits_truncate(m),
            rp::Group::from_bits_truncate(f),
            rp::InteractionTestMode::And,
        )
    }

    /// Scripts changed the collision groups: every collider takes its
    /// group's new bits.
    fn reapply_groups(&mut self, doc: &Document) {
        let v = self.groups.lock().map(|g| g.version).unwrap_or(0);
        if v == self.groups_seen {
            return;
        }
        self.groups_seen = v;
        let mut all: Vec<(Ref, rp::ColliderHandle)> =
            self.parts.iter().map(|(r, p)| (*r, p.collider)).collect();
        for h in self.hums.by_model.values() {
            for p in &h.parts {
                all.push((p.part, p.collider));
            }
        }
        if let Some(t) = self.terrain {
            for (handles, _) in self.terrain_chunk_colliders.values() {
                for &c in handles {
                    all.push((t, c));
                }
            }
        }
        for (r, c) in all {
            let g = self.part_groups(doc, r);
            if let Some(col) = self.world.colliders.get_mut(c) {
                if col.collision_groups() != g {
                    col.set_collision_groups(g);
                    if let Some(sv) = self.studio.as_mut() {
                        sv.support_changed(c);
                    }
                }
            }
        }
    }

    /// The solid terrain material under a point (the first solid voxel at
    /// most three voxels down), as Humanoid.FloorMaterial reports it.
    pub fn terrain_material_under(&self, p: Vec3) -> Option<u8> {
        let v = self.voxels.as_ref()?;
        let q = (p / terrain::VOXEL).floor();
        (0..=3).find_map(|dy| match v.get(q.x as i32, q.y as i32 - dy, q.z as i32) {
            (m, o) if m != 0 && m != terrain::WATER && o > 0.0 => Some(m),
            _ => None,
        })
    }

    /// Terrain water (0..1) at a point: the occupancy of the Water voxel
    /// holding it, shoreline water included; 0 without terrain.
    pub fn water_at(&self, p: Vec3) -> f32 {
        let Some(v) = &self.voxels else { return 0.0 };
        let q = (p / terrain::VOXEL).floor();
        v.water(q.x as i32, q.y as i32, q.z as i32)
    }

    /// The height of the water's surface above a point in water: the top of
    /// its column of water voxels, a part-filled top voxel's share of it.
    pub fn water_top(&self, p: Vec3) -> Option<f32> {
        let v = self.voxels.as_ref()?;
        let q = (p / terrain::VOXEL).floor();
        let (x, z) = (q.x as i32, q.z as i32);
        let mut y = q.y as i32;
        if v.water(x, y, z) <= mech::SWIM_ENTER_WATER {
            return None;
        }
        for _ in 0..64 {
            let o = v.water(x, y, z);
            if o < 0.999 {
                let bottom = y as f32 * terrain::VOXEL;
                return Some(if o > mech::SWIM_ENTER_WATER { bottom + o * terrain::VOXEL } else { bottom });
            }
            y += 1;
        }
        Some((y as f32) * terrain::VOXEL)
    }

    /// Classic FindLadder (Studio): upward horizontal samples,
    /// a hit followed by a gap, then another hit or a sufficiently high first rung.
    #[cfg(test)]
    pub fn ladder_ahead(&self, doc: &Document, root: Vec3, dir: Vec3, own: &std::collections::HashSet<Ref>) -> bool {
        const CLIMB_SCAN_HEIGHT: f32 = 3.0; // Default R6 hip plus half root height.
        self.ladder_ahead_scaled(doc, root, dir, CLIMB_SCAN_HEIGHT, mech::CLIMB_REACH, own)
    }

    #[cfg(test)]
    pub fn ladder_ahead_scaled(&self, doc: &Document, root: Vec3, dir: Vec3, height: f32, reach: f32, own: &std::collections::HashSet<Ref>) -> bool {
        self.ladder_normal_scaled(doc, root, dir, height, reach, own).is_some()
    }

    /// FindLadder's contact normal is retained for the climbing velocity basis.
    pub fn ladder_normal_scaled(&self, doc: &Document, root: Vec3, dir: Vec3, height: f32, reach: f32, own: &std::collections::HashSet<Ref>) -> Option<Vec3> {
        if height <= mech::CLIMB_BOTTOM_MARGIN || reach <= 0.0 { return None; }
        let max_drop = height - mech::CLIMB_BOTTOM_MARGIN;
        let by_collider = &self.by_collider;
        let look = dir.normalize_or_zero();
        // Studio broad query: a world box reach × 0.75 (Studio)
        // ahead of the root, as wide and deep, from root.y − (height − 0.3)
        // up to root.y + 1 (Studio). Its parts form the include list
        // of the floor ray and every sample ray (FUN_Studio's list), so
        // a part reaching above root + 1 only, or a floor outside the box,
        // is never seen. Studio, own hidden pid 6184: a 2-stud truss whose
        // bottom is 0.9 above the root climbs, 1.1 above does not.
        let r = reach * mech::CLIMB_QUERY_DEPTH_FACTOR;
        let centre = root + look * r;
        let lo = Vec3::new(centre.x - r, root.y - max_drop, centre.z - r);
        let hi = Vec3::new(centre.x + r, root.y + mech::CLIMB_QUERY_TOP, centre.z + r);
        let candidates: HashSet<rp::ColliderHandle> = {
            let not_own = |h: rp::ColliderHandle, _: &rp::Collider| by_collider.get(&h).is_none_or(|r| !own.contains(r)) && !self.link.hides_from(h, by_collider, own);
            let qp = self.world.query_pipeline_with_filter(
                rp::QueryFilter::default()
                    .exclude_sensors()
                    .groups(self.interaction(&self.char_group))
                    .predicate(&not_own),
            );
            qp.intersect_aabb_conservative(rp::Aabb::new(rv(lo), rv(hi)))
                .filter(|(_, co)| {
                    let b = co.compute_aabb();
                    b.mins.x < hi.x && b.maxs.x > lo.x && b.mins.y < hi.y && b.maxs.y > lo.y
                        && b.mins.z < hi.z && b.maxs.z > lo.z
                })
                .map(|(h, _)| h)
                .collect()
        };
        if candidates.is_empty() { return None; }
        let listed = |h: rp::ColliderHandle, _: &rp::Collider| candidates.contains(&h);
        let qp = self.world.query_pipeline_with_filter(rp::QueryFilter::default().exclude_sensors().predicate(&listed));
        // Studio: clamp the downward offset to the floor hit distance.
        let drop = qp.cast_ray(&rp::Ray::new(rv(root), rv(-Vec3::Y)), max_drop, true)
            .map_or(max_drop, |(_, toi)| toi);

        let step = height / mech::CLIMB_SCAN_DIVISOR * mech::CLIMB_SCAN_STEP_FACTOR;
        let limit = height / mech::CLIMB_SCAN_DIVISOR * mech::CLIMB_GAP_FACTOR;
        let mut first = None;
        let mut normal = -dir.normalize_or_zero();
        let mut gap = None;
        let mut gap_size = 0.0;
        let mut second = false;
        let samples = (max_drop / step) as usize + mech::CLIMB_SCAN_EXTRA_SAMPLES;
        for sample in 1..samples {
            let y = sample as f32 * step;
            let ray = rp::Ray::new(rv(root + Vec3::Y * (y - drop)), rv(look));
            let contact = qp.cast_ray_and_get_normal(&ray, reach * 2.0 * mech::CLIMB_QUERY_DEPTH_FACTOR, true);
            let hit = contact.and_then(|(h, _)| self.by_collider.get(&h).copied());
            if let Some((_, h)) = contact { normal = gv(h.normal); }
            if hit.is_some_and(|r| doc.class_of(r).is_some_and(|c| c == "TrussPart")) { return Some(normal); }
            if hit.is_some() {
                if first.is_none() { first = Some(y); }
                if gap.is_some() { second = true; }
            } else if first.is_some() && gap.is_none() {
                gap = Some(y);
                gap_size = y - first.unwrap();
            }
        }
        first.filter(|f| *f < limit && gap_size > 0.0 && gap_size < limit
            && (second || *f > limit / mech::CLIMB_SINGLE_RUNG_DIVISOR)).map(|_| normal)
    }

}

/// What Studio's Humanoid controller needs to know about its character
/// (round 22): HipHeight (R6's legs count as its hip), the root part's
/// size, the box its colliding parts fill (root frame, root at the origin;
/// its bottom is the root's, so anything lower than the hip passes under
/// it and the floor rays lift the character over it), and how
/// far the root sits above `CharBody::pos`.
impl Physics {
    /// Angular impulses scripts asked for (BasePart:ApplyAngularImpulse,
    /// ApplyImpulseAtPosition's turning part): added to the bodies' spin.
    fn take_script_impulses(&mut self, doc_id: u64) {
        let mut items: Vec<(Ref, Vec3, u8)> = live::take_spins(doc_id).into_iter().map(|(r, dw)| (r, dw, 0)).collect();
        items.extend(std::mem::take(&mut self.pending_spin).into_iter().map(|(r, (dw, n))| (r, dw, n)));
        for (r, dw, n) in items {
            // A part made this frame has no body yet: keep it a while.
            if !self.parts.contains_key(&r) && !self.hums.of_part.contains_key(&r) {
                if n < 30 {
                    let e = self.pending_spin.entry(r).or_insert((Vec3::ZERO, n + 1));
                    e.0 += dw;
                }
                continue;
            }
            if let Some(body) = self.body_of(r) {
                if let Some(b) = self.world.bodies.get_mut(body) {
                    if b.is_dynamic() && dw.is_finite() {
                        let w = gv(b.angvel()) + dw;
                        b.set_angvel(rv(w), true);
                    }
                }
            }
        }
        // AssemblyAngularVelocity writes replace the spin (a part made
        // this frame starts still, so the whole value waits as a delta).
        for (r, w) in live::take_spin_sets(doc_id) {
            if !w.is_finite() {
                continue;
            }
            if !self.parts.contains_key(&r) && !self.hums.of_part.contains_key(&r) {
                self.pending_spin.insert(r, (w, 1));
                continue;
            }
            if let Some(b) = self.body_of(r).and_then(|body| self.world.bodies.get_mut(body)) {
                if b.is_dynamic() {
                    b.set_angvel(rv(w), true);
                }
            }
        }
    }

    /// BodyPosition / RocketPropulsion ReachedTarget (Studio 0.705): a
    /// BodyPosition fires once its part comes within 0.1 stud of Position,
    /// again after Position changes; a fired RocketPropulsion fires once
    /// inside TargetRadius of its target, then hovers there.
    fn mover_events(&mut self, doc: &Document) {
        let mut reached = Vec::new();
        for m in self.movers.values() {
            match m.law {
                Law::BodyPosition { pos, .. } => {
                    let Some(at) = self.part_xform(doc, m.part).map(|x| x.pos) else { continue };
                    if live::bp_check(m.inst, pos, (at - pos).length() < 0.1) {
                        reached.push(m.inst);
                    }
                }
                Law::Rocket { target, offset, radius, .. } => {
                    let Some(Some(None)) = Some(live::rocket(m.inst)) else { continue };
                    let Some(at) = self.part_xform(doc, m.part).map(|x| x.pos) else { continue };
                    let Some(goal) = self.part_xform(doc, target).map(|x| x.pos + offset) else { continue };
                    if (goal - at).length() <= radius {
                        live::rocket_hold(m.inst, at);
                        reached.push(m.inst);
                    }
                }
                _ => {}
            }
        }
        live::push_reached(doc.id, reached);
    }

    /// DragDetector Physical drags (domains/world_drag.rs): each dragged
    /// part's grab point is pulled toward its goal as a critically damped
    /// spring of rate Responsiveness (not holding its weight), the force capped by
    /// MaxForce (at the centre of mass with ApplyAtCenterOfMass, else at the
    /// grab point); rotation styles also turn the part toward its goal
    /// orientation at that rate, the torque capped by MaxTorque.
    fn apply_drags(&mut self, doc_id: u64) {
        let drags = live::drags(doc_id);
        if drags.is_empty() {
            return;
        }
        let h = self.world.integration_parameters.dt;
        for (part, goal) in drags {
            let Some(pb) = self.parts.get(&part) else { continue };
            let local = pb.local;
            let Some(body) = self.body_of(part) else { continue };
            let Some(b) = self.world.bodies.get(body) else { continue };
            if !b.is_dynamic() {
                continue;
            }
            let Some(st) = BodyState::of(b) else { continue };
            let px = xform(&(*b.position() * local));
            let grab = px.apply(goal.grab_local);
            let at = if goal.at_com { st.com } else { grab };
            let v_at = st.v + st.w.cross(at - st.com);
            let w = goal.responsiveness.max(0.0);
            let v_new = critical(v_at, goal.goal - grab, w, h);
            // (The floor carries the weight: Studio's dragged box stays on
            // the ground and only turns about its up axis.)
            let mut f = st.mass * (v_new - v_at) / h;
            if f.length() > goal.max_force {
                f = f.normalize_or_zero() * goal.max_force;
            }
            let mut t = (at - st.com).cross(f);
            if let Some(q) = goal.goal_rot {
                let cur = Quat::from_mat3(&px.rot).normalize();
                let theta = rot_error(cur, q);
                let tw = st.torque_for(theta * w, h);
                t += tw.clamp_length_max(goal.max_torque);
            }
            if f.is_finite() && t.is_finite() {
                if let Some(b) = self.world.bodies.get_mut(body) {
                    b.add_force(rv(f), true);
                    b.add_torque(rv(t), true);
                    self.pushed.insert(body);
                }
            }
        }
    }

    /// What scripts read off the simulation (live::Stats) for this document.
    fn publish_live(&self, doc_id: u64) {
        live::publish_in_place(doc_id, |st| {
            st.awake_assemblies = 0;
            st.awake_parts = 0;
            st.throttle_pct = Some(self.throttle.percent());
            st.spin.clear();
            for a in self.asms.values() {
                let Some(b) = self.world.bodies.get(a.body) else { continue };
                if !b.is_dynamic() || b.is_sleeping() {
                    continue;
                }
                st.awake_assemblies += 1;
                st.awake_parts += a.parts.len();
                let w = gv(b.angvel());
                if w.length_squared() < 1e-10 {
                    continue;
                }
                let com = gv(b.center_of_mass());
                for r in &a.parts {
                    st.spin.insert(*r, (w, com));
                }
            }
            // A character's assembly (physics_humanoid.rs): every part reads
            // its angular velocity (AssemblyAngularVelocity was 0 while turning).
            for h in self.hums.by_model.values() {
                let Some(b) = self.world.bodies.get(h.body) else { continue };
                if !b.is_dynamic() {
                    continue;
                }
                st.awake_assemblies += 1;
                st.awake_parts += h.parts.len();
                if b.is_sleeping() {
                    continue;
                }
                let w = gv(b.angvel());
                if w.length_squared() < 1e-10 {
                    continue;
                }
                let com = gv(b.center_of_mass());
                for p in &h.parts {
                    st.spin.insert(p.part, (w, com));
                }
            }
        });
    }
}

/// Simulation facts shared with the runtimes (crates/rustudio-engine/src/domains/world.rs) and
/// script requests going the other way, keyed by the simulated document's
/// id (the server's DataModel in Play).
pub mod live {
    use super::*;

    #[derive(Default, Clone)]
    pub struct Stats {
        pub awake_assemblies: usize,
        pub awake_parts: usize,
        /// workspace:GetPhysicsThrottling() (throttle.rs), 100 when unthrottled.
        pub throttle_pct: Option<f64>,
        /// Part → (assembly angular velocity, assembly centre of mass).
        pub spin: HashMap<Ref, (Vec3, Vec3)>,
    }

    /// A DragDetector Physical drag's goal for one part.
    #[derive(Clone, Copy, Debug)]
    pub struct DragGoal {
        /// The grab point in the part's frame.
        pub grab_local: Vec3,
        /// Where the grab point should be (world).
        pub goal: Vec3,
        /// The part's goal orientation (rotation styles).
        pub goal_rot: Option<Quat>,
        pub max_force: f32,
        pub max_torque: f32,
        pub responsiveness: f32,
        pub at_com: bool,
    }

    #[derive(Default)]
    struct Shared {
        stats: HashMap<u64, Stats>,
        spins: HashMap<u64, Vec<(Ref, Vec3)>>,
        /// AssemblyAngularVelocity writes: the assembly's spin becomes this.
        spin_sets: HashMap<u64, Vec<(Ref, Vec3)>>,
        reached: HashMap<u64, Vec<Ref>>,
        /// RocketPropulsion fired: None flying, Some(point) hovering.
        rockets: HashMap<Ref, Option<Vec3>>,
        /// BodyPosition: the goal it last reached (no repeat until it changes).
        bp_done: HashMap<Ref, Vec3>,
        /// DragDetector Physical drags per document.
        drags: HashMap<u64, HashMap<Ref, DragGoal>>,
    }

    pub fn set_drag(doc: u64, part: Ref, goal: Option<DragGoal>) {
        let mut s = shared();
        match goal {
            Some(g) => {
                s.drags.entry(doc).or_default().insert(part, g);
            }
            None => {
                if let Some(m) = s.drags.get_mut(&doc) {
                    m.remove(&part);
                }
            }
        }
    }

    pub(super) fn drags(doc: u64) -> Vec<(Ref, DragGoal)> {
        shared().drags.get(&doc).map(|m| m.iter().map(|(k, v)| (*k, *v)).collect()).unwrap_or_default()
    }

    fn shared() -> std::sync::MutexGuard<'static, Shared> {
        static S: std::sync::OnceLock<Mutex<Shared>> = std::sync::OnceLock::new();
        S.get_or_init(Default::default)
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    pub fn publish(doc: u64, st: Stats) {
        shared().stats.insert(doc, st);
    }

    /// Updates `doc`'s live stats in place, reusing its `spin` map allocation.
    pub(super) fn publish_in_place(doc: u64, f: impl FnOnce(&mut Stats)) {
        let mut sh = shared();
        f(sh.stats.entry(doc).or_default());
    }

    /// The client's copy of the server's stats (Play): parts mapped to the
    /// client's refs, so its scripts read angular velocities and awake counts.
    pub fn mirror(from: u64, to: u64, s2c: &rustudio_core::RefMap) {
        if from == to {
            return;
        }
        let mut sh = shared();
        if !sh.stats.contains_key(&from) {
            return;
        }
        let mut copy = sh.stats.remove(&to).unwrap_or_default();
        copy.spin.clear();
        if let Some(st) = sh.stats.get(&from) {
            copy.awake_assemblies = st.awake_assemblies;
            copy.awake_parts = st.awake_parts;
            copy.throttle_pct = st.throttle_pct;
            copy.spin.extend(st.spin.iter().filter_map(|(k, v)| s2c.get(k).map(|c| (*c, *v))));
        }
        sh.stats.insert(to, copy);
    }

    /// The client's own simulation on top of the mirror (Play): its
    /// parts' angular velocities and centres of mass (physics_client.rs).
    pub fn overlay_spins(doc: u64, spins: impl IntoIterator<Item = (Ref, (Vec3, Vec3))>) {
        let mut sh = shared();
        let st = sh.stats.entry(doc).or_default();
        st.spin.extend(spins);
    }

    pub fn with_stats<R>(doc: u64, f: impl FnOnce(&Stats) -> R) -> Option<R> {
        shared().stats.get(&doc).map(f)
    }

    pub fn queue_spin(doc: u64, r: Ref, dw: Vec3) {
        shared().spins.entry(doc).or_default().push((r, dw));
    }

    pub(super) fn take_spins(doc: u64) -> Vec<(Ref, Vec3)> {
        shared().spins.remove(&doc).unwrap_or_default()
    }

    /// The queued angular impulses (`queue_spin`) of `doc` on the parts `mine` picks.
    pub fn take_spins_of(doc: u64, mine: impl Fn(Ref) -> bool) -> Vec<(Ref, Vec3)> {
        let mut sh = shared();
        let Some(list) = sh.spins.get_mut(&doc) else { return Vec::new() };
        let (out, rest): (Vec<_>, Vec<_>) = std::mem::take(list).into_iter().partition(|(r, _)| mine(*r));
        *list = rest;
        out
    }

    /// A script set a part's AssemblyAngularVelocity (its assembly spins at
    /// `w` from the next step; an anchored part keeps the property instead).
    pub fn queue_spin_set(doc: u64, r: Ref, w: Vec3) {
        shared().spin_sets.entry(doc).or_default().push((r, w));
    }

    pub(super) fn take_spin_sets(doc: u64) -> Vec<(Ref, Vec3)> {
        shared().spin_sets.remove(&doc).unwrap_or_default()
    }

    /// The queued AssemblyAngularVelocity writes of `doc` on the parts `mine`
    /// picks (the owning client's writes on its own character).
    pub fn take_spin_sets_of(doc: u64, mine: impl Fn(Ref) -> bool) -> Vec<(Ref, Vec3)> {
        let mut sh = shared();
        let Some(list) = sh.spin_sets.get_mut(&doc) else { return Vec::new() };
        let (out, rest): (Vec<_>, Vec<_>) = std::mem::take(list).into_iter().partition(|(r, _)| mine(*r));
        *list = rest;
        out
    }

    pub(super) fn push_reached(doc: u64, v: Vec<Ref>) {
        if !v.is_empty() {
            shared().reached.entry(doc).or_default().extend(v);
        }
    }

    /// Movers that reached their target since the last call.
    pub fn take_reached(doc: u64) -> Vec<Ref> {
        shared().reached.remove(&doc).unwrap_or_default()
    }

    pub fn rocket_fire(r: Ref) {
        shared().rockets.insert(r, None);
    }

    pub fn rocket_abort(r: Ref) {
        shared().rockets.remove(&r);
    }

    /// None = not fired; Some(None) flying; Some(Some(p)) hovering at p.
    pub fn rocket(r: Ref) -> Option<Option<Vec3>> {
        shared().rockets.get(&r).copied()
    }

    pub(super) fn rocket_hold(r: Ref, at: Vec3) {
        shared().rockets.insert(r, Some(at));
    }

    /// True once per goal when `near`.
    pub(super) fn bp_check(r: Ref, goal: Vec3, near: bool) -> bool {
        let mut s = shared();
        if s.bp_done.get(&r).is_some_and(|g| *g != goal) {
            s.bp_done.remove(&r);
        }
        if near && !s.bp_done.contains_key(&r) {
            s.bp_done.insert(r, goal);
            return true;
        }
        false
    }

    /// A BodyPosition's Position was set: it may fire again (Studio fires
    /// even for a goal it already sits at).
    pub fn bp_rearm(r: Ref) {
        shared().bp_done.remove(&r);
    }

    /// Removes all shared simulation state associated with `doc_id` so
    /// repeated Play/Stop cycles do not leak memory.
    pub fn clear_shared(doc_id: u64) {
        let mut s = shared();
        s.stats.remove(&doc_id);
        s.spins.remove(&doc_id);
        s.spin_sets.remove(&doc_id);
        s.reached.remove(&doc_id);
        s.drags.remove(&doc_id);
        if s.stats.is_empty() {
            s.rockets.clear();
            s.bp_done.clear();
        }
    }
}

pub use live::clear_shared;

#[derive(Debug, Clone, Copy)]
pub struct HumShape {
    pub hip: f32,
    pub root_size: Vec3,
    pub box_lo: Vec3,
    pub box_hi: Vec3,
    pub root_lift: f32,
    /// The character's mass and how many parts it has (water drag).
    pub mass: f32,
    pub parts: u32,
    /// An R6 rig (Torso, no UpperTorso): its wall contact differs (round 26).
    pub r6: bool,
}

/// The floor the rays found: mean hit height, normal and point, and the
/// part of the first hit.
#[derive(Debug, Clone, Copy)]
pub struct HumFloor {
    pub y: f32,
    pub normal: Vec3,
    pub point: Vec3,
    pub part: Option<Ref>,
}

/// One frame of `move_humanoid`.
#[derive(Debug, Default)]
pub struct HumMove {
    pub touched: Vec<Ref>,
    /// Standing on a floor (rays) or resting on the body box.
    pub grounded: bool,
    pub jumped: bool,
    /// Still Jumping: holding the take-off speed against a wall.
    pub jumping: bool,
    pub floor: Option<Ref>,
    /// The root's velocity (what it really moved, per second).
    pub velocity: Vec3,
    /// A wall it walked into (horizontal normal, pointing out of the wall).
    pub wall: Option<Vec3>,
}

impl Physics {
    /// Studio's floor finder (, called by
    ///): straight down from the root's local
    /// (0, −0.4·size.y, k·0.4·size.z), k = 0, 1, −1, 2, −2 (
    ///); if none hits, from the corners (±0.4·size.x,
    /// ±0.4·size.z). Length 0.3 × (HipHeight + size.y)
    /// (FInt ExtraFloorRaycastDistanceHipHeightPercent = 30) + HipHeight ×
    /// 1.5 with a floor already, 1.1 without.
    /// Sizes count at least 0.05. The hits are averaged. A ray that starts
    /// inside a part doesn't hit that part (Roblox raycasts).
    /// Jumping's ceiling check: rays straight up from the root
    /// part, first from (0, −0.4·size.y, 0) and, if that one is clear, from
    /// the four corners (±0.4·size.x, −0.4·size.y, ±0.4·size.z) (.rdata
    /// Studio = 0.4), each 1.5 × the root's height (.rdata Studio)
    /// plus the Head's height long, sizes not under 0.05; anything that is
    /// not the character ends the take-off.
    pub fn jump_ceiling(&self, root: Vec3, rot: Quat, root_size: Vec3, head_height: Option<f32>, own: &std::collections::HashSet<Ref>) -> bool {
        let size = root_size.max(Vec3::splat(mech::FLOOR_RAY_MIN_SIZE));
        let len = 1.5 * size.y + head_height.map_or(0.0, |h| h.max(mech::FLOOR_RAY_MIN_SIZE));
        let groups = self.interaction(&self.char_group);
        let by_collider = &self.by_collider;
        let link = &self.link;
        let keep = |h: rp::ColliderHandle, _: &rp::Collider| by_collider.get(&h).is_none_or(|r| !own.contains(r)) && !link.hides_from(h, by_collider, own);
        let qp = self.world.query_pipeline_with_filter(rp::QueryFilter::default().exclude_sensors().groups(groups).predicate(&keep));
        let hit = |local: Vec3| {
            let ray = rp::Ray::new(rv(root + rot * local), rp::Vector::new(0.0, 1.0, 0.0));
            qp.cast_ray(&ray, len, true).is_some()
        };
        let s = size * 0.4;
        hit(Vec3::new(0.0, -s.y, 0.0))
            || [(-1.0, -1.0), (-1.0, 1.0), (1.0, -1.0), (1.0, 1.0)].iter().any(|(i, j)| hit(Vec3::new(i * s.x, -s.y, j * s.z)))
    }

    pub fn find_floor<S: std::hash::BuildHasher>(&self, root: Vec3, rot: Quat, sh: &HumShape, had_floor: bool, own: &std::collections::HashSet<Ref, S>) -> Option<HumFloor> {
        let size = sh.root_size.max(Vec3::splat(mech::FLOOR_RAY_MIN_SIZE));
        let s = size * mech::FLOOR_RAY_SPREAD;
        let len = mech::FLOOR_RAY_EXTRA * (sh.hip + size.y)
            + sh.hip * if had_floor { mech::FLOOR_RAY_HIP_HELD } else { mech::FLOOR_RAY_HIP_FREE };
        let groups = self.interaction(&self.char_group);
        let by_collider = &self.by_collider;
        let cast = |o: Vec3| -> Option<(f32, Vec3, rp::ColliderHandle)> {
            let mut inside: Vec<rp::ColliderHandle> = Vec::new();
            for _ in 0..4 {
                let keep = |h: rp::ColliderHandle, _: &rp::Collider| {
                    by_collider.get(&h).is_none_or(|r| !own.contains(r)) && !inside.contains(&h) && !self.link.hides_from(h, by_collider, own)
                };
                let qp = self.world.query_pipeline_with_filter(
                    rp::QueryFilter::default().exclude_sensors().groups(groups).predicate(&keep),
                );
                let ray = rp::Ray::new(rv(o), rp::Vector::new(0.0, -1.0, 0.0));
                let (h, hit) = qp.cast_ray_and_get_normal(&ray, len, true)?;
                if hit.time_of_impact <= 1e-5 {
                    inside.push(h);
                    continue;
                }
                return Some((hit.time_of_impact, gv(hit.normal), h));
            }
            None
        };
        // The two outer rays (k = ±2) only add to a floor one of the three
        // inner rays found. Measured in Studio 0.747 over 0.2-stud strips: a
        // strip under k = 0, +1 or −1 alone holds the character; strips under
        // +2, −2 or both don't (it falls at once); with an inner hit the
        // outer hits are in the average (standing height across a 0.5 step
        // changes 0.1 at each of ±0.8, ±0.4, 0 × size.z).
        let mut hits = Vec::new();
        for k in mech::FLOOR_RAYS_ALONG {
            if k.abs() > 1.0 && hits.is_empty() {
                break;
            }
            if let Some(h) = cast(root + rot * Vec3::new(0.0, -s.y, k * s.z)) {
                hits.push((root + rot * Vec3::new(0.0, -s.y, k * s.z), h));
            }
        }
        if hits.is_empty() {
            for (cx, cz) in mech::FLOOR_RAYS_CORNERS {
                let o = root + rot * Vec3::new(cx * s.x, -s.y, cz * s.z);
                if let Some(h) = cast(o) {
                    hits.push((o, h));
                }
            }
        }
        if crate::physics::hum_debug() {
            eprintln!(
                "HUMFLOOR root={:.3},{:.3},{:.3} len={len:.3} held={had_floor} s={:?} hits {:?}",
                root.x,
                root.y,
                root.z,
                s,
                hits.iter().map(|(o, (t, _, h))| (o.z, o.y - t, self.by_collider.get(h).copied())).collect::<Vec<_>>()
            );
        }
        let first = hits.first()?.1 .2;
        let n = hits.len() as f32;
        let mut y = 0.0;
        let mut normal = Vec3::ZERO;
        let mut point = Vec3::ZERO;
        for (o, (t, nrm, _)) in &hits {
            y += o.y - t;
            normal += *nrm;
            point += *o - Vec3::Y * *t;
        }
        let normal = normal.normalize_or(Vec3::Y);
        Some(HumFloor { y: y / n, normal, point: point / n, part: self.by_collider.get(&first).copied() })
    }

    /// A floor part's velocity at a point: its body's if it moves, else what
    /// a script gave the anchored part (AssemblyLinearVelocity / Velocity,
    /// AssemblyAngularVelocity: a conveyor or a turntable).
    fn floor_velocity(&self, doc: &Document, part: Ref, at: Vec3) -> (Vec3, Vec3) {
        if let Some(b) = self.body_of(part).and_then(|b| self.world.bodies.get(b)) {
            if b.is_dynamic() {
                let w = gv(b.angvel());
                let c = gv(b.center_of_mass());
                return (gv(b.linvel()) + w.cross(at - c), w);
            }
        }
        let lin = self
            .anchored_vel
            .get(&part)
            .copied()
            .or_else(|| vec3_of(doc.prop(part, "AssemblyLinearVelocity")))
            .or_else(|| vec3_of(doc.prop(part, "Velocity")))
            .unwrap_or(Vec3::ZERO);
        let ang = vec3_of(doc.prop(part, "AssemblyAngularVelocity"))
            .or_else(|| vec3_of(doc.prop(part, "RotVelocity")))
            .unwrap_or(Vec3::ZERO);
        let c = xform_of(doc, part).map(|x| x.pos).unwrap_or(at);
        (lin + ang.cross(at - c), ang)
    }

    /// The friction between a character and its floor: Roblox's weighted
    /// mix (f₁w₁ + f₂w₂) / (w₁ + w₂), the character's parts being Plastic
    /// (0.3, weight 1).
    fn floor_friction(&self, doc: &Document, part: Ref) -> f32 {
        if doc.class_of(part).is_some_and(|c| c == "Terrain") {
            return (mech::TERRAIN_FRICTION + mech::PART_FRICTION) * 0.5;
        }
        if let Some((f, w)) = self.link.friction_of(part) {
            return (f * w + mech::PART_FRICTION) / (w + 1.0);
        }
        let (f, w) = match doc.prop(part, "CustomPhysicalProperties") {
            Some(Variant::PhysicalProperties(rbx_dom_weak::types::PhysicalProperties::Custom(c))) => {
                (c.friction(), c.friction_weight())
            }
            _ => (mech::PART_FRICTION, 1.0),
        };
        (f * w + mech::PART_FRICTION) / (w + 1.0)
    }

    /// Studio's Humanoid on its feet or in the air (round 22): the floor
    /// rays each 1/240 s step (Studio's rate), a spring lifting the root to
    /// floor + HipHeight + half the root (v = 39 × the gap, fitted to
    /// Studio's step-ups and landings) while gravity alone brings it down,
    /// the walk turned into the floor's plane at full WalkSpeed, the floor's
    /// own velocity carried (and its spin), braking limited by friction,
    /// and the body box (yaw-turned) colliding and pushing loose parts.
    #[allow(clippy::too_many_arguments)]
    pub fn move_humanoid(
        &mut self,
        doc: &Document,
        c: &mut CharBody,
        yaw: &mut f32,
        sh: &HumShape,
        walk: Vec3,
        jump_velocity: Option<f32>,
        support: bool,
        dt: f32,
        own: &std::collections::HashSet<Ref>,
    ) -> HumMove {
        let n = ((dt * mech::STUDIO_PHYSICS_HZ).ceil() as usize).clamp(1, 12);
        let h = dt / n as f32;
        let mid = (sh.box_hi + sh.box_lo) * 0.5;
        let shape = hum_body_shape(sh);
        let groups = self.interaction(&self.char_group);
        let mut out = HumMove::default();
        let start = c.pos;
        let mut touched: HashSet<Ref> = HashSet::default();
        let mut pushes: Vec<(rp::ColliderHandle, Vec3)> = Vec::new();
        let rest = sh.hip + sh.root_size.y * 0.5;
        for _ in 0..n {
            let root = c.pos + Vec3::Y * sh.root_lift;
            let rot = Quat::from_rotation_y(*yaw);
            // PlatformStand: no hip support, the body drops onto its box.
            let floor = support.then(|| self.find_floor(root, rot, sh, c.had_floor, own)).flatten();
            let target = floor.map(|f| f.y + rest);
            // Rising from a jump: the floor no longer holds it.
            if c.jump_rise && c.vel.y <= 0.0 {
                c.jump_rise = false;
            }
            let mut on_floor = target.is_some() && !c.jump_rise;
            if !on_floor {
                c.standing = false;
            } else if target.is_some_and(|t| root.y - t <= mech::HUMANOID_LAND_GAP) {
                c.standing = true;
            }
            if on_floor && c.standing {
                c.air_time = 0.0;
            } else {
                c.air_time += h;
            }
            // Coyote time: just off a ledge (falling, not from a jump) a jump
            // still takes off.
            let coyote = !on_floor
                && !c.jump_rise
                && c.vel.y <= 0.0
                && c.air_time <= mech::HUMANOID_COYOTE_S;
            if let (Some(v), true, false) = (jump_velocity, (on_floor && c.standing) || coyote || c.free_jump, out.jumped) {
                if let Some(direction) = c.climb_jump.take() {
                    c.vel += direction * (v - c.vel.dot(direction)).max(0.0);
                } else {
                    c.vel.y = v;
                }
                c.jump_rise = true;
                c.free_jump = false;
                out.jumped = true;
                on_floor = false;
                // Against a wall (walking into it) the wall's friction keeps
                // Studio's Jumping step from reaching the take-off speed, so
                // it re-applies it each step (: until 1.06 ×
                // GetJumpVelocity − v·up ≤ 1e-6), and brakes the rise after.
                c.jump_speed = v;
                c.jump_hold = 0.0;
                c.wall_grip = 0.0;
                // Straight in Studio's Jumping still lasts one step (the body
                // bounces straight off), only the brake: wall_jump 0.013 s.
                if let Some(wn) = c.wall {
                    let flat = Vec3::new(walk.x, 0.0, walk.z);
                    let into = -flat.dot(wn);
                    if into > 0.0 {
                        let slide = (flat + wn * into).length();
                        if slide > mech::HUMANOID_JUMP_WALL_SLIDE_MIN * flat.length() {
                            c.jump_hold = mech::HUMANOID_JUMP_WALL_HOLD_S;
                        }
                        c.wall_grip = mech::HUMANOID_WALL_AIR_GRIP_S;
                    }
                }
            }
            if on_floor {
                c.jump_hold = 0.0;
                c.wall_grip = 0.0;
            }
            // Walking: on a floor, in its plane at the same speed; into a
            // wall, its friction slows the slide along it on a floor (Studio:
            // 8.62 instead of 11.31 studs/s at 45° into Plastic) and in the
            // air the push into it speeds the slide up (round 25).
            let mut want = Vec3::new(walk.x, 0.0, walk.z);
            let mut pressed = false;
            if let Some(wn) = c.wall.filter(|_| !c.walk_exact) {
                let into = -want.dot(wn);
                pressed = into > 0.0;
                if into > 0.0 {
                    let tangent = want + wn * into;
                    let t_len = tangent.length();
                    if t_len > 1e-4 {
                        let dir = tangent / t_len;
                        // Held flush the slide loses the wall's Coulomb
                        // friction (Plastic 0.3: corner 7.92, R6 wall_jump_diag
                        // after landing 2.87); walked into, the body bounces
                        // off it and loses less on average (round 25's 0.24).
                        let f = if c.wall_friction > 0.0 { c.wall_friction } else { mech::PART_FRICTION };
                        let mu = if c.wall_bounce { f * mech::HUMANOID_WALL_BOUNCE_FRICTION } else { f };
                        let goal = if on_floor {
                            (t_len - mu * into).max(0.0)
                        } else {
                            let push = if sh.r6 { mech::HUMANOID_WALL_AIR_PUSH_R6 } else { mech::HUMANOID_WALL_AIR_PUSH };
                            t_len + push * into
                        };
                        // The air's faster slide builds up at a limited rate,
                        // and wears off after landing. Right after a jump
                        // into the wall it waits: held Jumping it keeps the
                        // floor's slide, then the wall's grip slows it (Studio
                        // R6 2.89 for 0.04 s, ~20 studs/s² for 0.1 s, then
                        // up to 10.6 at ~75; round 26).
                        let have = Vec3::new(c.vel.x, 0.0, c.vel.z).dot(dir);
                        let rate = if on_floor {
                            mech::HUMANOID_WALL_LAND_DECEL
                        } else if c.jump_hold > 0.0 {
                            0.0
                        } else if c.wall_grip > 0.0 {
                            mech::HUMANOID_WALL_GRIP_SLIDE_ACCEL
                        } else {
                            mech::HUMANOID_WALL_AIR_ACCEL
                        };
                        let step = rate * h;
                        let along = if on_floor { goal.max(have - step) } else { goal.min(have.max(0.0) + step) };
                        want = dir * along - wn * into;
                    }
                }
            }
            let mut spin = 0.0;
            if let (true, Some(f), false) = (on_floor, floor, c.walk_exact) {
                let nrm = f.normal;
                if nrm.y > 1e-3 && want.length_squared() > 1e-8 {
                    let p = want - nrm * nrm.dot(want);
                    if p.length_squared() > 1e-8 {
                        let p = p.normalize() * want.length();
                        want = Vec3::new(p.x, 0.0, p.z);
                    }
                }
                if let Some(part) = f.part {
                    let (fv, w) = self.floor_velocity(doc, part, f.point);
                    want += Vec3::new(fv.x, 0.0, fv.z);
                    spin = w.y;
                }
            }
            let cur = Vec3::new(c.vel.x, 0.0, c.vel.z);
            let next = match (on_floor, floor) {
                _ if c.walk_exact => want,
                // On a floor the velocity changes at most as fast as friction
                // allows, speeding up and braking alike (Studio: 0 → 16 in
                // 0.13 s and back on Friction 0.05; at once on Plastic).
                (true, Some(f)) => {
                    let mu = f.part.map(|p| self.floor_friction(doc, p)).unwrap_or(mech::PART_FRICTION);
                    let a = mech::HUMANOID_BRAKE_BASE + mech::HUMANOID_BRAKE_PER_FRICTION * mu;
                    let d = want - cur;
                    let step = a * h;
                    if d.length() <= step { want } else { cur + d.normalize() * step }
                }
                // Wall slide above already limits acceleration, including
                // the Jumping hold/grip phases. Do not limit it a second time.
                _ if pressed => want,
                // Freefall applies a bounded force to close velocity error,
                // rather than replacing horizontal velocity each substep.
                // gain getter = 150, cap = 143.
                _ => {
                    let acceleration = ((want - cur) * mech::HUMANOID_VELOCITY_GAIN)
                        .clamp_length_max(mech::HUMANOID_AIR_ACCEL);
                    cur + acceleration * h
                },
            };
            c.vel.x = next.x;
            c.vel.z = next.z;
            *yaw += spin * h;
            // Up: the spring to the floor; down: gravity (moved by the
            // velocity before gravity, as Studio's 240 Hz step).
            let spring = matches!((on_floor, target), (true, Some(t)) if root.y < t);
            if spring {
                c.vel.y = mech::HUMANOID_ALTITUDE_GAIN * (target.unwrap_or(root.y) - root.y);
            }
            // Jumping into a wall: the take-off speed held (Jumping), then the
            // wall's friction braking the rise for a moment (round 26).
            let mut held = false;
            if !on_floor && c.jump_hold > 0.0 {
                if pressed {
                    c.vel.y = c.jump_speed;
                    held = true;
                    out.jumping = true;
                    c.jump_hold -= h;
                } else {
                    c.jump_hold = 0.0;
                }
            } else if !on_floor && c.wall_grip > 0.0 {
                if pressed && c.vel.y > 0.0 {
                    c.vel.y = (c.vel.y - mech::HUMANOID_WALL_AIR_GRIP * h).max(0.0);
                }
                c.wall_grip -= h;
            }
            let desired = c.vel * h;
            if !spring && !held {
                c.vel.y -= self.gravity * h;
            }
            // The body box.
            let center = root + rot * mid;
            let at = rp::Pose::from_parts(rv(center), yaw_rot(*yaw));
            let by_collider = &self.by_collider;
            let not_own = |hd: rp::ColliderHandle, _: &rp::Collider| by_collider.get(&hd).is_none_or(|r| !own.contains(r)) && !self.link.hides_from(hd, by_collider, own);
            let qp = self.world.query_pipeline_with_filter(
                rp::QueryFilter::default().exclude_sensors().groups(groups).predicate(&not_own),
            );
            // Of the walls it pushes into, the one it already faces most (in
            // an inside corner Studio's body stays flush to the wall it slid
            // along; the last contact rapier reports changes from step to
            // step and turned it to the other one: round 25, corner lane).
            let facing = rot * Vec3::NEG_Z;
            let walk_flat = Vec3::new(walk.x, 0.0, walk.z);
            let mut wall_now: Option<(Vec3, f32, rp::ColliderHandle)> = None;
            let colliders = &self.world.colliders;
            let mv = self.hum_controller.move_shape(h, &qp, &*shape, &at, rv(desired), |hit| {
                let nrm = -gv(hit.hit.normal1);
                pushes.push((hit.handle, nrm));
                // A box wall counts by the face it was met on: the cut edges
                // meeting a wall's end edge give slanted contact normals, which
                // would turn the body (two walls' ends either side of a gap).
                let nrm = match colliders.get(hit.handle).filter(|c| c.shape().as_cuboid().is_some()) {
                    Some(col) => {
                        let x = xform(col.position());
                        let l = x.rot.transpose() * nrm;
                        let a = l.abs();
                        let axis = if a.x >= a.y && a.x >= a.z {
                            Vec3::X * l.x.signum()
                        } else if a.y >= a.z {
                            Vec3::Y * l.y.signum()
                        } else {
                            Vec3::Z * l.z.signum()
                        };
                        x.rot * axis
                    }
                    None => nrm,
                };
                if nrm.y.abs() < mech::HUMANOID_WALL_NORMAL_Y {
                    let wn = Vec3::new(-nrm.x, 0.0, -nrm.z).normalize_or_zero();
                    let faced = -facing.dot(wn);
                    if walk_flat.dot(wn) < 0.0 && wall_now.is_none_or(|(_, f, _)| faced > f + 1e-3) {
                        wall_now = Some((wn, faced, hit.handle));
                    }
                }
            });
            let moved = gv(mv.translation);
            c.pos += moved;
            // A wall met on a floor is walked into (the body bounces off it);
            // one it already pressed into in the air it lands against flush.
            match wall_now {
                None => c.wall_bounce = false,
                Some((_, _, hd)) => {
                    if c.wall.is_none() {
                        c.wall_bounce = on_floor;
                        c.wall_friction = self
                            .by_collider
                            .get(&hd)
                            .map(|p| self.floor_friction(doc, *p))
                            .unwrap_or(mech::PART_FRICTION);
                    } else if !on_floor {
                        c.wall_bounce = false;
                    }
                }
            }
            c.wall = wall_now.map(|(wn, _, _)| wn);
            if c.wall.is_some() {
                out.wall = c.wall;
            }
            if desired.y > 1e-5 && moved.y < desired.y * 0.5 {
                // Head against a ceiling: bounces back down.
                c.vel.y = -mech::HUMANOID_CEILING_BOUNCE * c.vel.y.max(0.0);
            } else if desired.y < -1e-5 && moved.y > desired.y * 0.5 {
                // The body box rests on something.
                c.vel.y = c.vel.y.max(0.0);
                if !on_floor {
                    out.grounded = true;
                }
            }
            c.had_floor = on_floor;
            if on_floor {
                out.grounded = true;
                out.floor = floor.and_then(|f| f.part);
            } else if !out.grounded {
                out.floor = None;
            }
            let _ = &qp;
        }
        // The last step decides.
        let root = c.pos + Vec3::Y * sh.root_lift;
        let floor = c.had_floor.then(|| self.find_floor(root, Quat::from_rotation_y(*yaw), sh, true, own)).flatten();
        c.free_jump = false;
        out.grounded = c.had_floor || out.grounded && c.vel.y.abs() < 1e-3;
        out.floor = floor.and_then(|f| f.part).or(if out.grounded { out.floor } else { None });
        out.velocity = (c.pos - start) / dt.max(1e-6);
        c.grounded = out.grounded;
        // Loose parts it walked into are pushed along at its speed.
        let push_v = Vec3::new(c.vel.x, 0.0, c.vel.z);
        for (hd, dir) in pushes {
            let Some(body) = self.world.colliders.get(hd).and_then(|col| col.parent()) else { continue };
            let Some(b) = self.world.bodies.get_mut(body) else { continue };
            if !b.is_dynamic() {
                continue;
            }
            let d = Vec3::new(dir.x, 0.0, dir.z).normalize_or_zero();
            let along = push_v.dot(d);
            if along <= 0.0 {
                continue;
            }
            let v = gv(b.linvel());
            let have = v.dot(d);
            if have < along {
                b.set_linvel(rv(v + d * (along - have)), true);
            }
        }
        // Touches include sensors (CanCollide = false parts), and reach down
        // to the feet: the legs touch what they don't collide with (a lava
        // pad on the floor fires Touched in Studio).
        let lo = Vec3::new(sh.box_lo.x, sh.box_lo.y - sh.hip, sh.box_lo.z);
        let t_half = (sh.box_hi - lo) * 0.5;
        let t_mid = (sh.box_hi + lo) * 0.5;
        let probe = rp::Cuboid::new(rv(t_half + Vec3::splat(0.1)));
        let qp = self.world.query_pipeline();
        let at = rp::Pose::from_parts(rv(root + Quat::from_rotation_y(*yaw) * t_mid), yaw_rot(*yaw));
        touched.extend(qp.intersect_shape(at, &probe).filter_map(|(hd, _)| self.by_collider.get(&hd).copied()));
        // Its floor too (the box floats above it).
        if let Some(f) = out.floor {
            touched.insert(f);
        }
        out.touched = touched.into_iter().collect();
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // (the module's maps hash with FxHash; the functions under test take std's sets)
    use std::collections::HashSet;
    use rbx_dom_weak::types::{CFrame, Vector3};
    use rbx_dom_weak::InstanceBuilder;

    /// Terrain water is found by point (what starts Humanoid Swimming).
    #[test]
    fn water_by_point() {
        let mut doc = Document::new_place();
        let mut p = Physics::new(&mut doc);
        let mut v = terrain::Voxels::empty();
        for x in 0..4 {
            for y in 0..3 {
                for z in 0..4 {
                    v.set([x, y, z], terrain::WATER, 1.0);
                }
            }
        }
        p.voxels = Some(v);
        assert!(p.water_at(Vec3::new(6.0, 6.0, 6.0)) > 0.99);
        assert_eq!(p.water_at(Vec3::new(6.0, 13.0, 6.0)), 0.0);
        assert_eq!(p.water_at(Vec3::new(-1.0, 6.0, 6.0)), 0.0);
        // The surface over a point: the column's top (three voxels: 12).
        assert_eq!(p.water_top(Vec3::new(6.0, 1.0, 6.0)), Some(12.0));
        assert_eq!(p.water_top(Vec3::new(6.0, 13.0, 6.0)), None);
    }

    #[test]
    fn humanoid_part_ladder_sensor() {
        for spacing in [0.4, 0.7, 1.2] {
            let rungs = (0..40).map(|i| part("Rung", Vec3::new(0.0, i as f32 * spacing, -1.0), true)
                .with_property("Size", Vector3::new(4.0, 0.2, 0.5))).collect();
            let (doc, p) = hum_world(rungs);
            assert!(p.ladder_ahead(&doc, Vec3::new(0.0, 10.0, 0.0), -Vec3::Z, &HashSet::default()), "spacing {spacing}");
        }
        for spacing in [4.0, 6.0] {
            let (doc, p) = hum_world((0..20).map(|i| part("Rung", Vec3::new(0.0, i as f32 * spacing, -1.0), true)
                .with_property("Size", Vector3::new(4.0, 0.2, 0.5))).collect());
            assert!(!p.ladder_ahead(&doc, Vec3::new(0.0, 10.6, 0.0), -Vec3::Z, &HashSet::default()));
        }
        let (doc, p) = hum_world(vec![part("Wall", Vec3::new(0.0, 10.0, -1.0), true)
            .with_property("Size", Vector3::new(4.0, 30.0, 0.5))]);
        assert!(!p.ladder_ahead(&doc, Vec3::new(0.0, 10.0, 0.0), -Vec3::Z, &HashSet::default()));
    }

    fn sensor_truss(y: f32) -> InstanceBuilder {
        InstanceBuilder::new("TrussPart").with_name("SensorTruss")
            .with_property("Anchored", true)
            .with_property("Size", Vector3::new(2.0, 0.1, 0.2))
            .with_property("CFrame", CFrame::new(Vector3::new(0.0, y, -0.8), CFrame::identity().orientation))
    }

    #[test]
    fn ladder_scan_uses_rig_height() {
        let (doc, p) = hum_world(vec![sensor_truss(6.0)]);
        let own = HashSet::default();
        assert!(!p.ladder_ahead_scaled(&doc, Vec3::Y * 10.0, -Vec3::Z, 3.0, 0.7, &own));
        assert!(p.ladder_ahead_scaled(&doc, Vec3::Y * 10.0, -Vec3::Z, 6.0, 0.7, &own));
    }

    fn truss_box(centre: Vec3, size: Vec3, tilt_deg: f32) -> InstanceBuilder {
        let (sn, cs) = tilt_deg.to_radians().sin_cos();
        let rot = rbx_dom_weak::types::Matrix3::new(Vector3::new(1.0, 0.0, 0.0),
            Vector3::new(0.0, cs, -sn), Vector3::new(0.0, sn, cs));
        InstanceBuilder::new("TrussPart").with_name("T")
            .with_property("Anchored", true)
            .with_property("Size", Vector3::new(size.x, size.y, size.z))
            .with_property("CFrame", CFrame::new(Vector3::new(centre.x, centre.y, centre.z), rot))
    }

    fn slab(z0: f32) -> InstanceBuilder {
        part("Slab", Vec3::new(0.0, 8.5, (3.0 + z0) / 2.0), true)
            .with_property("Size", Vector3::new(4.0, 1.0, 3.0 - z0))
    }

    /// Own hidden Studio pid 6184, R6, gravity 0, root near Y 10.3 walking
    /// at a 2-stud truss spanning Y 6.9..8.9 (face 0.5 ahead): with no slab,
    /// or a slab (top 9) under the root reaching only Z 0.1..3, it climbed
    /// (Climbing at root 10.378); the same slab reaching Z −1..3 — into the
    /// broad query box — stopped it: its floor hit lifted the samples above
    /// the truss.
    #[test]
    fn ladder_floor_adjusts_scan_origin() {
        let own = HashSet::default();
        let root = Vec3::new(0.0, 10.3, 0.0);
        let truss = || truss_box(Vec3::new(0.0, 7.9, -1.5), Vec3::splat(2.0), 0.0);
        let (doc, p) = hum_world(vec![truss()]);
        assert!(p.ladder_ahead_scaled(&doc, root, -Vec3::Z, 3.0, 0.7, &own), "no slab");
        let (doc, p) = hum_world(vec![truss(), slab(0.1)]);
        assert!(p.ladder_ahead_scaled(&doc, root, -Vec3::Z, 3.0, 0.7, &own), "slab outside the box");
        let (doc, p) = hum_world(vec![truss(), slab(-1.0)]);
        assert!(!p.ladder_ahead_scaled(&doc, root, -Vec3::Z, 3.0, 0.7, &own), "slab inside the box");
    }

    /// The broad query box ends at root.Y + 1 (Studio):
    /// Studio pid 6184, root Y 10, 2-stud truss bottom at 10.9 climbed,
    /// at 11.1 did not (the samples alone would reach root + 1.157).
    #[test]
    fn ladder_query_box_ends_above_root() {
        let own = HashSet::default();
        for (bottom, found) in [(10.5, true), (10.9, true), (11.1, false), (11.5, false)] {
            let (doc, p) = hum_world(vec![truss_box(Vec3::new(0.0, bottom + 1.0, -1.5), Vec3::splat(2.0), 0.0)]);
            assert_eq!(p.ladder_ahead_scaled(&doc, Vec3::Y * 10.0, -Vec3::Z, 3.0, 0.7, &own), found, "bottom {bottom}");
        }
    }

    /// The ledge probe place's lanes (own hidden Studio, ledge-r6.rbxlx and
    /// ledge-r15.rbxlx, 2026-11-11): the character starts at the origin
    /// facing −Z and walks at 16; every face is at z = −6. `block<h>`: an
    /// 8 × h × 6 block on the floor; `shelf<a>to<b>` / `table2to3`: the same
    /// with nothing under it from the floor to a; `rung2.6`: one 2 × 0.4 × 1
    /// bar at 2.6–3.0; `truss` a 2 × 12 × 2 TrussPart; `rungs` 12 bars
    /// 2 × 0.4 × 1 every stud (top 12); `+platform`: a 10 × 12 × 10 block
    /// right behind it.
    fn ledge_lane(kind: &str) -> Vec<InstanceBuilder> {
        let slab = |bottom: f32, top: f32| vec![part("S", Vec3::new(0.0, (bottom + top) / 2.0, -9.0), true)
            .with_property("Size", Vector3::new(8.0, top - bottom, 6.0))];
        let rungs = || (0..12).map(|i| part("R", Vec3::new(0.0, 0.8 + i as f32, -6.5), true)
            .with_property("Size", Vector3::new(2.0, 0.4, 1.0))).collect::<Vec<_>>();
        let platform = |z: f32| part("P", Vec3::new(0.0, 6.0, z - 5.0), true).with_property("Size", Vector3::new(10.0, 12.0, 10.0));
        let truss = || truss_box(Vec3::new(0.0, 6.0, -7.0), Vec3::new(2.0, 12.0, 2.0), 0.0);
        match kind {
            "truss" => vec![truss()],
            "truss+platform" => vec![truss(), platform(-8.0)],
            "rungs" => rungs(),
            "rungs+platform" => { let mut v = rungs(); v.push(platform(-7.0)); v }
            "rung2.6" => vec![part("S", Vec3::new(0.0, 2.8, -6.5), true).with_property("Size", Vector3::new(2.0, 0.4, 1.0))],
            "table2to3" => slab(2.0, 3.0),
            "shelf1to3" => slab(1.0, 3.0),
            "shelf1.5to3.5" => slab(1.5, 3.5),
            k => slab(0.0, k.strip_prefix("block").and_then(|h| h.parse().ok()).expect("lane")),
        }
    }

    /// The top of a rung ladder (rungs 0.4 every stud, top rung 11.6–12):
    /// FindLadder keeps it while the top rung alone starts more than 0.49
    /// up the scan, i.e. up to root 13.871 (R6). Studio's first Running
    /// frame there was at root 13.942 (column) and 13.992 (platform): one
    /// frame of climbing (≤ 11.2 / 60) past the last root that still found it.
    #[test]
    fn rung_ladder_top_release_matches_studio() {
        let (doc, p) = hum_world(ledge_lane("rungs"));
        let own = HashSet::default();
        let found = |y: f32| p.ladder_ahead_scaled(&doc, Vec3::new(0.0, y, -5.48), -Vec3::Z, 3.0, mech::CLIMB_REACH, &own);
        let last = (0..200).map(|k| 13.0 + k as f32 * 0.005).take_while(|y| found(*y)).last().expect("found below the top");
        for studio in [13.942_f32, 13.992] {
            assert!(last < studio && studio - last < 11.2 / 60.0 + 0.01, "kept up to {last}, Studio let go at {studio}");
        }
    }

    #[test]
    fn ladder_top_releases_when_lowest_sample_clears() {
        let (doc, p) = hum_world(vec![sensor_truss(10.0)]);
        let own = HashSet::default();
        assert!(p.ladder_ahead_scaled(&doc, Vec3::Y * 12.55, -Vec3::Z, 3.0, 0.7, &own));
        assert!(!p.ladder_ahead_scaled(&doc, Vec3::Y * 13.0, -Vec3::Z, 3.0, 0.7, &own));
    }

    fn hum_shape_r15() -> HumShape {
        HumShape {
            hip: 2.19,
            root_size: Vec3::new(2.0, 2.0, 1.0),
            box_lo: Vec3::new(-1.0, -1.0, -0.58),
            box_hi: Vec3::new(1.0, 2.27, 0.58),
            root_lift: 0.0,
            mass: 14.0,
            parts: 16,
            r6: false,
        }
    }

    #[test]
    fn floor_reach_clamps_small_root_height() {
        let (_, p) = hum_world(vec![]);
        let mut sh = hum_shape_r15();
        sh.root_size = Vec3::splat(0.01);
        sh.hip = 0.0;
        // Origin is .02 below the root, reach is .3 * .05 = .015.
        assert!(p.find_floor(Vec3::new(60.0, 0.03, 60.0), Quat::IDENTITY, &sh, false, &std::collections::HashSet::<Ref>::new()).is_some());
        assert!(p.find_floor(Vec3::new(60.0, 0.04, 60.0), Quat::IDENTITY, &sh, false, &std::collections::HashSet::<Ref>::new()).is_none());
    }

    #[test]
    fn prepared_studio_step_publishes_only_at_completion() {
        let fixture = || hum_world(vec![part("Block", Vec3::Y * 100.0, false)]);
        let (mut doc, mut physics) = fixture();
        let (mut sync_doc, mut sync) = fixture();
        let block = doc.find_named(doc.workspace().unwrap(), "Block").unwrap();
        let sync_block = sync_doc.find_named(sync_doc.workspace().unwrap(), "Block").unwrap();
        let before = doc.prop(block, "CFrame");
        let dt = 1.0 / 60.0;

        let frame = physics.prepare_frame(&mut doc, dt);
        physics.advance_world(None, &frame);
        assert_eq!(doc.prop(block, "CFrame"), before);
        physics.finish_frame(&mut doc, frame);
        sync.step(&mut sync_doc, dt);
        assert_ne!(doc.prop(block, "CFrame"), before);
        assert_eq!(doc.prop(block, "CFrame"), sync_doc.prop(sync_block, "CFrame"));
    }

    #[test]
    fn completed_frame_preserves_a_later_cframe_edit() {
        let (mut doc, mut physics) = hum_world(vec![part("Block", Vec3::Y * 100.0, false)]);
        let block = doc.find_named(doc.workspace().unwrap(), "Block").unwrap();
        let dt = 1.0 / 60.0;
        let frame = physics.prepare_frame(&mut doc, dt);
        physics.advance_world(None, &frame);

        let edited = Variant::CFrame(Xform { pos: Vec3::Y * 200.0, rot: Mat3::IDENTITY }.to_cframe());
        doc.dom.get_by_ref_mut(block).unwrap().properties.insert(ustr("CFrame"), edited.clone());
        doc.mark_prop(block, ustr("CFrame"));
        let result = physics.finish_frame(&mut doc, frame);

        assert_eq!(doc.prop(block, "CFrame"), Some(edited));
        assert!(!result.moved.iter().any(|(r, _)| *r == block));
        physics.sync(&mut doc);
        physics.step(&mut doc, dt);
        let Some(Variant::CFrame(cf)) = doc.prop(block, "CFrame") else { panic!("missing block pose") };
        let pos = Xform::from_cframe(&cf).pos;
        assert!((199.0..200.0).contains(&pos.y), "next frame continued from the edit: {pos}");
    }

    /// Workspace.PhysicsEnvironmentalThrottle: a throttled 60 Hz frame holds every
    /// assembly without a Humanoid still (Studio: plain parts gain 0.25 g per game
    /// second at 25 %), a resting one stays at rest, and Disabled steps every frame.
    #[test]
    fn environmental_throttle_steps_one_frame_in_n() {
        if crate::solver::kind() == crate::solver::SolverKind::Rapier {
            return; // the legacy solver steps everything (no throttle)
        }
        let fall = |mode: u32| {
            let (mut doc, mut physics) = hum_world(vec![
                part("Block", Vec3::Y * 100.0, false),
                part("Rest", Vec3::new(20.0, 1.0, 0.0), false),
            ]);
            let ws = doc.workspace().unwrap();
            doc.dom.get_by_ref_mut(ws).unwrap().properties.insert(
                ustr("PhysicsEnvironmentalThrottle"), Variant::Enum(rbx_dom_weak::types::Enum::from_u32(mode)),
            );
            let block = doc.find_named(ws, "Block").unwrap();
            let rest = doc.find_named(ws, "Rest").unwrap();
            for _ in 0..60 {
                physics.sync(&mut doc);
                physics.step(&mut doc, 1.0 / 60.0);
            }
            let y = |r| xform_of(&doc, r).unwrap().pos.y;
            (100.0 - y(block), y(rest), physics.throttle.percent())
        };
        let (free, rest, pct) = fall(1);
        assert_eq!(pct, 100.0);
        // Skip4: frames 0, 4, 8 … step: a quarter of the second's motion.
        let (skip4, rest4, pct4) = fall(4);
        assert_eq!(pct4, 25.0);
        let ratio = skip4 / free;
        assert!((0.04..0.1).contains(&ratio), "Skip4 fell {skip4} vs {free} ({ratio})");
        assert!((rest - 1.0).abs() < 0.05 && (rest4 - 1.0).abs() < 0.05, "resting block held: {rest} {rest4}");
        let (always, _, _) = fall(2);
        assert_eq!(always, 0.0, "Always: the environment never steps");
    }

    /// A hurried job (`PhysicsJob::hurry`) holds the environment still for the rest of its
    /// frames and owes their ticks; the next unhurried job steps them after its own. Once
    /// caught up, a falling block is where it is in a world that was never hurried.
    #[test]
    fn hurried_environment_is_caught_up_not_lost() {
        if crate::solver::kind() == crate::solver::SolverKind::Rapier {
            return;
        }
        let world = || {
            let (doc, mut physics) = hum_world(vec![
                part("Block", Vec3::Y * 100.0, false),
                part("Rest", Vec3::new(20.0, 1.0, 0.0), false),
            ]);
            physics.set_realtime(true);
            (doc, physics)
        };
        let batch_dt = |doc: &mut Document, physics: &mut Physics, hurry: bool, dt: f32| {
            physics.hurry.store(hurry, std::sync::atomic::Ordering::Relaxed);
            let frame = physics.prepare_frame(doc, dt);
            physics.advance_world(None, &frame);
            physics.finish_frame(doc, frame);
        };
        let batch = |doc: &mut Document, physics: &mut Physics, hurry: bool| batch_dt(doc, physics, hurry, 1.0 / 60.0);
        let y = |doc: &Document, name: &str| xform_of(doc, doc.find_named(doc.workspace().unwrap(), name).unwrap()).unwrap().pos.y;
        let (mut plain_doc, mut plain) = world();
        let (mut doc, mut hurried) = world();
        // Frame 1: hurried from its start, the block stays where it was.
        batch(&mut plain_doc, &mut plain, false);
        batch(&mut doc, &mut hurried, true);
        assert_eq!(y(&doc, "Block"), 100.0, "a hurried frame holds the environment");
        assert_eq!(hurried.env_owed, 4);
        // Frame 2 unhurried: its own four ticks, then the four owed.
        batch(&mut plain_doc, &mut plain, false);
        batch(&mut doc, &mut hurried, false);
        assert_eq!(hurried.env_owed, 0);
        assert_eq!(hurried.steps, plain.steps, "the frames' own ticks");
        let (a, b) = (y(&plain_doc, "Block"), y(&doc, "Block"));
        assert!(a < 99.95 && a == b, "caught up: {b} vs never hurried {a}");
        assert!((y(&doc, "Rest") - 1.0).abs() < 0.05);
        // A hurry in the middle of a frame owes the rest of that frame.
        let (mut doc, mut p) = world();
        batch_dt(&mut doc, &mut p, false, 1.0 / 120.0);
        assert_eq!(p.env_owed, 0);
        batch_dt(&mut doc, &mut p, true, 1.0 / 120.0);
        assert_eq!(p.env_owed, 2, "the frame's last two ticks");
        // The next frame can't take the environment at phase 2: it sits out too, then
        // all six are caught up.
        batch(&mut doc, &mut p, false);
        assert_eq!(p.env_owed, 0);
        // Owed time is kept up to 1/15 s; older is lost.
        let (mut doc, mut p) = world();
        for _ in 0..10 {
            batch(&mut doc, &mut p, true);
        }
        assert_eq!(p.env_owed, ENV_OWED_MAX);
    }

    #[test]
    fn welding_to_an_anchored_web_rebuilds_only_its_edge() {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let chain: Vec<Ref> = (0..20)
            .map(|i| doc.dom.insert(ws, part(&format!("M{i}"), Vec3::new(2.0 * i as f32, 30.0, 0.0), true)))
            .collect();
        for w in chain.windows(2) {
            doc.dom.insert(w[0], InstanceBuilder::new("WeldConstraint").with_property("Part0", w[0]).with_property("Part1", w[1]));
        }
        let loose = doc.dom.insert(ws, part("Loose", Vec3::new(40.0, 30.0, 0.0), false));
        doc.dom.insert(loose, InstanceBuilder::new("WeldConstraint").with_property("Part0", chain[19]).with_property("Part1", loose));
        let mut p = Physics::new(&mut doc);
        run(&mut p, &mut doc, 2);
        let collider = |p: &Physics, r: Ref| p.parts[&r].collider;
        let far = collider(&p, chain[10]);
        let loose_before = collider(&p, loose);
        // The regenerated model: a part welded to the map's first part, and
        // an unanchored one welded to it.
        let new = doc.dom.insert(ws, part("New", Vec3::new(-2.0, 30.0, 0.0), true));
        let hang = doc.dom.insert(ws, part("Hang", Vec3::new(-4.0, 30.0, 0.0), false));
        let j1 = doc.dom.insert(new, InstanceBuilder::new("WeldConstraint").with_property("Part0", new).with_property("Part1", chain[0]));
        let j2 = doc.dom.insert(new, InstanceBuilder::new("WeldConstraint").with_property("Part0", new).with_property("Part1", hang));
        for r in [new, hang, j1, j2] {
            doc.mark_tree(r);
        }
        p.sync(&mut doc);
        assert_eq!(collider(&p, chain[10]), far, "the rest of the map keeps its colliders");
        assert_eq!(collider(&p, loose), loose_before, "so does what hangs off it");
        assert!(p.parts[&new].asm.is_none() && p.parts[&hang].asm.is_none(), "the new parts are fixed");
        assert_eq!(p.counts().0, 0, "nothing simulated");
        // Unanchoring the new part: Hang still hangs off the map through it.
        doc.set_prop_live(new, ustr("Anchored"), Variant::Bool(false));
        p.sync(&mut doc);
        assert!(p.parts[&new].asm.is_none() && p.parts[&hang].asm.is_none(), "held by the map");
        // The weld to the map gone: New and Hang fall together.
        doc.dom.transfer_within(j1, Ref::none());
        doc.mark_tree(j1);
        p.sync(&mut doc);
        assert_eq!(p.counts().0, 1, "New and Hang are one loose assembly");
        assert_eq!(collider(&p, chain[10]), far, "the map still untouched");
    }

    #[test]
    fn part_added_under_a_standing_humanoid_holds_it_at_once() {
        for steps in [0, 3] {
            let (mut doc, mut p) = hum_world(vec![]);
            run(&mut p, &mut doc, steps);
            let ws = doc.workspace().unwrap();
            let slab = doc.dom.insert(
                ws,
                part("Slab", Vec3::new(0.0, 0.25, 0.0), true).with_property("Size", Vector3::new(20.0, 0.5, 20.0)),
            );
            doc.mark_tree(slab);
            p.sync(&mut doc);
            let sh = hum_shape_r15();
            let root = Vec3::Y * (0.5 + sh.hip + sh.root_size.y * 0.5);
            let floor = p.find_floor(root, Quat::IDENTITY, &sh, true, &HashSet::<Ref>::default()).expect("a floor");
            assert_eq!(floor.part, Some(slab), "the floor rays find the part parented this frame");
            assert!((floor.y - 0.5).abs() < 1e-3, "on the slab's top, not the floor below: {}", floor.y);
        }
    }

    #[test]
    fn character_in_a_rebuilt_world_stands_still() {
        use crate::humanoid::{Humanoid, StepIn};
        if crate::solver::kind() == crate::solver::SolverKind::Rapier {
            return;
        }
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        for name in ["SpawnLocation", "Baseplate"] {
            if let Some(r) = doc.find_named(ws, name) {
                doc.dom.destroy(r);
            }
        }
        // The old world: one loose 2×1.2×1 part, body (0, 0), mass record 1.68.
        let crate_part = doc.dom.insert(ws, part("Crate", Vec3::new(40.0, 20.0, 40.0), false).with_property("Size", Vector3::new(2.0, 1.2, 1.0)));
        let mut p = Physics::new(&mut doc);
        run(&mut p, &mut doc, 1);
        doc.dom.destroy(crate_part);
        doc.dom.insert(ws, part("Floor", Vec3::new(0.0, -1.0, 0.0), true).with_property("Size", Vector3::new(400.0, 2.0, 400.0)));
        let sh = hum_shape_r15();
        let full_hip = sh.root_size.y * 0.5 + sh.hip;
        let model = doc.dom.insert(ws, InstanceBuilder::new("Model").with_name("Character"));
        doc.dom.insert(model, InstanceBuilder::new("Humanoid"));
        let at = |x: f32, y: f32| Vec3::new(x, y, 0.0);
        // 2×2×1 at density 3.5: the whole character's 14.
        let heavy = rbx_dom_weak::types::PhysicalProperties::Custom(rbx_dom_weak::types::CustomPhysicalProperties::new(3.5, 0.3, 0.5, 1.0, 1.0, 1.0));
        let root = doc.dom.insert(
            model,
            part("HumanoidRootPart", at(0.0, full_hip), false).with_property("Size", Vector3::new(2.0, 2.0, 1.0)).with_property("CustomPhysicalProperties", heavy),
        );
        let limb = |name: &str, pos: Vec3, size: Vector3, collide: bool| {
            part(name, pos, false).with_property("Size", size).with_property("Massless", true).with_property("CanCollide", collide)
        };
        for (name, pos, size, collide) in [
            ("LowerTorso", at(0.0, full_hip - 0.8), Vector3::new(2.0, 0.4, 1.0), true),
            ("UpperTorso", at(0.0, full_hip + 0.2), Vector3::new(2.0, 1.6, 1.0), true),
            ("Head", at(0.0, full_hip + 1.6), Vector3::new(1.2, 1.2, 1.2), true),
            ("LeftUpperLeg", at(-0.5, 1.0), Vector3::new(1.0, 2.0, 1.0), false),
            ("RightUpperLeg", at(0.5, 1.0), Vector3::new(1.0, 2.0, 1.0), false),
        ] {
            doc.dom.insert(model, limb(name, pos, size, collide));
        }
        let parts_of = |doc: &Document| -> Vec<(Ref, Xform)> {
            doc.dom
                .descendants_of(model)
                .filter(|i| doc::is_a(&i.class, "BasePart"))
                .filter_map(|i| Some((i.referent(), xform_of(doc, i.referent())?)))
                .collect()
        };
        // The character's parts are the Humanoid's; the world is rebuilt
        // without the crate, so the character's body is its first.
        p.skip.extend(parts_of(&doc).iter().map(|(r, _)| *r));
        p.reconcile(&doc);
        p.add_humanoid(&doc, model, root, &parts_of(&doc));
        let root_at = xform_of(&doc, root).unwrap();
        let mut hum = Humanoid::default();
        let (mut worst_v, mut worst_w, mut lowest_up) = (0.0f32, 0.0f32, 1.0f32);
        for frame in 0..180 {
            if frame == 30 {
                // The server's accessories arrive after the character was taken.
                for (name, y) in [("Hat", full_hip + 2.4), ("Hair", full_hip + 1.8)] {
                    let acc = doc.dom.insert(model, InstanceBuilder::new("Accessory").with_name(name));
                    let handle = doc.dom.insert(acc, limb("Handle", at(0.0, y), Vector3::new(2.0, 1.0, 2.0), false));
                    doc.mark_tree(acc);
                    p.skip.insert(handle);
                }
                let parts = parts_of(&doc);
                p.refresh_humanoid(&doc, model, root, &parts);
                for (part, _) in parts {
                    assert_eq!(p.hums.of_part.get(&part), Some(&model));
                }
            }
            // Each part where the rig holds it, relative to the root (no animation).
            let local: std::collections::HashMap<Ref, Xform> =
                parts_of(&doc).into_iter().map(|(r, xf)| (r, Xform { pos: xf.pos - root_at.pos, rot: Mat3::IDENTITY })).collect();
            p.set_humanoid_pose(model, &local, &local);
            let (xf, _, _) = p.humanoid_root(model).unwrap();
            let own: HashSet<Ref> = local.keys().copied().collect();
            let floor = p.humanoid_floor(&doc, model, xf.pos, Quat::from_mat3(&xf.rot), &sh, true, &own);
            hum.floor_target_y = floor.map_or(f32::INFINITY, |f| f.0.y + full_hip);
            let step = StepIn {
                floor: floor.map(|f| f.0),
                full_hip,
                cos_max_slope: 89f32.to_radians().cos(),
                ladder: false,
                jump_velocity: 50.0,
                accel_scale: 1.0,
                ceiling: false,
            };
            let ctl = hum_body::HumCtl { hum: hum.clone(), step, floor_part: floor.and_then(|f| f.1), hrp: root, last: Default::default(), level: 1, swim: None };
            p.set_humanoid_ctl(model, Some(ctl));
            p.sync(&mut doc);
            p.step(&mut doc, DT);
            hum = p.humanoid_ctl(model).unwrap().hum.clone();
            let (xf, v, w) = p.humanoid_root(model).unwrap();
            worst_v = worst_v.max(v.length());
            worst_w = worst_w.max(w.length());
            lowest_up = lowest_up.min(xf.rot.y_axis.y);
        }
        let (xf, _, _) = p.humanoid_root(model).unwrap();
        assert!(worst_v < 1.0 && worst_w < 0.5 && lowest_up > 0.99, "standing: |v| up to {worst_v}, |ω| up to {worst_w}, up.y down to {lowest_up}");
        assert!((xf.pos - root_at.pos).length() < 0.2, "stays where it stood: {:?} from {:?}", xf.pos, root_at.pos);
    }

    #[test]
    fn matching_client_copy_clears_a_live_size_override() {
        let (mut server, mut physics) = hum_world(vec![part("Followed", Vec3::Y * 50.0, true)]);
        let r = server.find_named(server.workspace().unwrap(), "Followed").unwrap();
        let mut client = server.clone_for_play("Client".to_string());
        let c = client.find_named(client.workspace().unwrap(), "Followed").unwrap();
        let mut refs = rustudio_core::RefMap::default();
        refs.insert(c, r);
        let size = ustr("Size");
        let changed = Variant::Vector3(Vector3::new(5.0, 2.0, 3.0));
        client.set_prop_live(c, size, changed.clone());
        physics.follow_client(&server, &mut client, &refs);
        assert!(physics.client_over.contains_key(&r));
        server.set_prop_live(r, size, changed.clone());
        physics.sync(&mut server);
        client.set_prop_live(c, size, changed);
        // A replication mark may repeat the value already set by the client.
        client.mark_prop(c, size);
        physics.follow_client(&server, &mut client, &refs);
        assert!(!physics.client_over.contains_key(&r));
    }

    #[test]
    fn physics_hitch_caps_ticks_and_retains_only_four_steps_of_debt() {
        for (mode, cap) in [(1, 12), (4, 4)] {
            let (mut doc, mut physics) = hum_world(vec![]);
            let ws = doc.workspace().unwrap();
            doc.set_prop_live(ws, ustr("PhysicsEnvironmentalThrottle"), Variant::Enum(rbx_dom_weak::types::Enum::from_u32(mode)));
            let h = 1.0 / step_rate().0;
            physics.step(&mut doc, 1.0);
            assert_eq!(physics.steps, cap);
            assert!(physics.accum < 4.0 * h);
            physics.step(&mut doc, 1.0);
            assert_eq!(physics.steps, 2 * cap);
            physics.step(&mut doc, h);
            assert_eq!(physics.steps, 2 * cap + cap.min(5));
            physics.step(&mut doc, h);
            assert_eq!(physics.steps, 2 * cap + 6);
        }
    }

    #[test]
    fn fixed_workspace_keeps_awake_assemblies_at_240_hz() {
        let (mut doc, mut physics) = hum_world(vec![part("Block", Vec3::Y * 100.0, false)]);
        let ws = doc.workspace().unwrap();
        doc.dom.get_by_ref_mut(ws).unwrap().properties.insert(
            ustr("PhysicsSteppingMethod"), Variant::Enum(rbx_dom_weak::types::Enum::from_u32(1)),
        );
        physics.reconcile(&mut doc);
        let block = doc.find_named(ws, "Block").unwrap();
        let body = physics.body_of(block).unwrap();
        for frame in 1..=30 {
            physics.step(&mut doc, 1.0 / 60.0);
            assert_eq!(physics.steps, frame * 4);
            if let Some(solver) = &physics.studio {
                assert_eq!(solver.next_solve(body), (1, true));
            }
        }
    }

    /// A world with one big floor part (top at y = 0) and what else is given.
    fn hum_world(extra: Vec<InstanceBuilder>) -> (Document, Physics) {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        // The fixture promises one floor at Y=0; the default spawn's box
        // otherwise occludes both floor and low ladder rays at the origin.
        if let Some(spawn) = doc.find_named(ws, "SpawnLocation") {
            doc.dom.destroy(spawn);
        }
        if let Some(bp) = doc.find_named(ws, "Baseplate") {
            doc.dom.destroy(bp);
        }
        doc.dom.insert(
            ws,
            part("Floor", Vec3::new(0.0, -1.0, 0.0), true).with_property("Size", Vector3::new(400.0, 2.0, 400.0)),
        );
        for b in extra {
            doc.dom.insert(ws, b);
        }
        let mut p = Physics::new(&mut doc);
        p.sync(&mut doc);
        (doc, p)
    }

    fn run_hum(doc: &Document, p: &mut Physics, c: &mut CharBody, yaw: &mut f32, walk: Vec3, secs: f32) -> HumMove {
        let sh = hum_shape_r15();
        let mut last = HumMove::default();
        for _ in 0..(secs * 60.0) as usize {
            last = p.move_humanoid(doc, c, yaw, &sh, walk, None, true, 1.0 / 60.0, &HashSet::default());
        }
        last
    }

    /// Studio's rest height (HipHeight + half the root) on a flat floor,
    /// steps up to the hip climbed, higher ones stop it (round 22).
    #[test]
    fn humanoid_stands_and_steps_like_studio() {
        let step = |h: f32| {
            part("Step", Vec3::new(60.0, h / 2.0, 44.0), true).with_property("Size", Vector3::new(16.0, h, 20.0))
        };
        let (doc, mut p) = hum_world(vec![]);
        let mut c = CharBody { pos: Vec3::new(60.0, 4.0, 60.0), ..Default::default() };
        let mut yaw = 0.0;
        let m = run_hum(&doc, &mut p, &mut c, &mut yaw, Vec3::ZERO, 1.0);
        assert!((c.pos.y - 3.19).abs() < 0.02 && m.grounded, "rests at {:?}", c.pos);
        for (h, climbs) in [(1.0, true), (2.0, true), (2.5, false)] {
            let (doc, mut p) = hum_world(vec![step(h)]);
            let mut c = CharBody { pos: Vec3::new(60.0, 3.2, 60.0), ..Default::default() };
            let mut yaw = 0.0;
            run_hum(&doc, &mut p, &mut c, &mut yaw, Vec3::new(0.0, 0.0, -16.0), 1.5);
            assert_eq!(c.pos.y > 3.19 + h - 0.1, climbs, "step {h}: {:?}", c.pos);
        }
    }

    /// A Plane LinearVelocity's walk (Place A's pmove) goes up a ramp at exactly
    /// its horizontal velocity, sideways part included: turned into the
    /// ramp's plane it came back slower with the sideways part grown, which
    /// Place A fed back in (Map 3's spawn stairs: 15 → 9 studs/s, into the
    /// side wall).
    #[test]
    fn plane_velocity_walk_climbs_a_ramp_exactly() {
        let wedge = InstanceBuilder::new("WedgePart")
            .with_name("Ramp")
            .with_property("Anchored", true)
            .with_property("Size", Vector3::new(16.0, 8.0, 12.0))
            .with_property("CFrame", CFrame::new(Vector3::new(60.0, 4.0, 40.0), CFrame::identity().orientation));
        let top = part("Top", Vec3::new(60.0, 4.0, 56.0), true).with_property("Size", Vector3::new(16.0, 8.0, 20.0));
        let (doc, mut p) = hum_world(vec![wedge, top]);
        let mut c = CharBody { pos: Vec3::new(60.0, 3.2, 28.0), walk_exact: true, ..Default::default() };
        let mut yaw = std::f32::consts::PI;
        let walk = Vec3::new(0.6, 0.0, 15.0);
        let sh = hum_shape_r15();
        let mut on_ramp = 0;
        for _ in 0..90 {
            let m = p.move_humanoid(&doc, &mut c, &mut yaw, &sh, walk, None, true, 1.0 / 60.0, &HashSet::default());
            if c.pos.z > 35.0 && c.pos.z < 45.0 {
                on_ramp += 1;
                let flat = Vec3::new(m.velocity.x, 0.0, m.velocity.z);
                assert!((flat - walk).length() < 0.05, "held to the walk on the ramp: {m:?} at {:?}", c.pos);
            }
        }
        assert!(on_ramp > 20, "crossed the ramp ({on_ramp} frames)");
        assert!(c.pos.y > 8.0 + 3.0, "up on top: {:?}", c.pos);
    }

    /// Holding Space while falling: the next jump takes off on landing, not
    /// as soon as the floor rays (which reach 1–2 studs below the feet)
    /// find the floor.
    #[test]
    fn humanoid_held_jump_waits_for_landing() {
        let (doc, mut p) = hum_world(vec![]);
        let mut c = CharBody { pos: Vec3::new(60.0, 12.0, 60.0), air_time: f32::MAX, ..Default::default() };
        let mut yaw = 0.0;
        let sh = hum_shape_r15();
        let mut took_off = None;
        for _ in 0..120 {
            let y = c.pos.y;
            let m = p.move_humanoid(&doc, &mut c, &mut yaw, &sh, Vec3::ZERO, Some(50.0), true, 1.0 / 60.0, &HashSet::default());
            if m.jumped {
                took_off = Some(y);
                break;
            }
        }
        let y = took_off.expect("jumped on landing");
        assert!(y < 3.19 + 0.5, "jumped {:.2} studs above rest", y - 3.19);
    }

    /// Jumping off a truss mid-climb (free_jump): it takes off with no
    /// floor under it.
    #[test]
    fn humanoid_free_jump_leaves_midair() {
        let (doc, mut p) = hum_world(vec![]);
        let mut c = CharBody { pos: Vec3::new(60.0, 20.0, 60.0), vel: Vec3::new(0.0, 11.0, 0.0), air_time: f32::MAX, ..Default::default() };
        let mut yaw = 0.0;
        let sh = hum_shape_r15();
        let none = p.move_humanoid(&doc, &mut c, &mut yaw, &sh, Vec3::ZERO, Some(50.0), true, 1.0 / 60.0, &HashSet::default());
        assert!(!none.jumped, "no jump mid-air without it");
        c.free_jump = true;
        let m = p.move_humanoid(&doc, &mut c, &mut yaw, &sh, Vec3::ZERO, Some(50.0), true, 1.0 / 60.0, &HashSet::default());
        assert!(m.jumped && c.vel.y > 40.0 && !c.free_jump, "{m:?} {:?}", c.vel);
    }

    /// Jumping into a wall while holding forward: the body slides down it
    /// and lands (round 23: it hung on the wall).
    #[test]
    fn humanoid_falls_down_walls() {
        let wall = part("Wall", Vec3::new(63.5, 15.0, 60.0), true).with_property("Size", Vector3::new(1.0, 30.0, 40.0));
        let (doc, mut p) = hum_world(vec![wall]);
        // Mid-air against the wall, facing it, holding forward (+X).
        let mut c = CharBody { pos: Vec3::new(62.0, 12.0, 60.0), vel: Vec3::new(0.0, 10.0, 0.0), ..Default::default() };
        let mut yaw = -std::f32::consts::FRAC_PI_2;
        let walk = Vec3::new(16.0, 0.0, 0.0);
        let m = run_hum(&doc, &mut p, &mut c, &mut yaw, walk, 2.0);
        assert!(c.pos.y < 3.5 && m.grounded, "still on the wall: {:?} {:?}", c.pos, m);
    }

    /// Jumping while walking into a wall at an angle stays Jumping for a
    /// moment and peaks higher than a free jump; straight in, one step and
    /// lower (Studio: wall_jump_diag 8.0–8.4 (R6) / 8.7–9.1 (R15), wall_jump
    /// 6.55–6.76, free 7.27; round 26).
    #[test]
    fn humanoid_jumps_at_walls() {
        // walk: 0 = none (free), 1 = straight in, 2 = 26.6° off the normal.
        let peak = |walk_kind: u8| {
            let wall = part("Wall", Vec3::new(63.5, 15.0, 60.0), true).with_property("Size", Vector3::new(1.0, 30.0, 80.0));
            let (doc, mut p) = hum_world(if walk_kind > 0 { vec![wall] } else { vec![] });
            let mut c = CharBody { pos: Vec3::new(61.5, 3.2, 60.0), ..Default::default() };
            let mut yaw = -std::f32::consts::FRAC_PI_2;
            let walk = match walk_kind {
                0 => Vec3::ZERO,
                1 => Vec3::new(16.0, 0.0, 0.0),
                _ => Vec3::new(16.0, 0.0, 8.0).normalize() * 16.0,
            };
            run_hum(&doc, &mut p, &mut c, &mut yaw, walk, 0.5);
            let y0 = c.pos.y;
            let sh = hum_shape_r15();
            let mut top = y0;
            let mut held = 0;
            for i in 0..60 {
                let jump = (i == 0).then_some(53.0);
                let m = p.move_humanoid(&doc, &mut c, &mut yaw, &sh, walk, jump, true, 1.0 / 60.0, &HashSet::default());
                held += m.jumping as i32;
                top = top.max(c.pos.y);
            }
            (top - y0, held)
        };
        let (free, free_held) = peak(0);
        let (straight, straight_held) = peak(1);
        let (diag, diag_held) = peak(2);
        assert!(free_held == 0 && straight_held == 0 && diag_held >= 1, "Jumping held {free_held} / {straight_held} / {diag_held} frames");
        assert!((free - 7.27).abs() < 0.2, "free peak {free}");
        assert!(straight < free - 0.4 && straight > 6.2, "straight-in peak {straight}");
        assert!(diag > free + 0.6 && diag < 9.0, "diagonal peak {diag}");
    }

    /// Walking at 45° into a wall: flush to it, sliding at Studio's mean 8.62 (wall_slide).
    #[test]
    fn humanoid_slides_along_walls() {
        let wall = part("Wall", Vec3::new(63.5, 5.0, 22.0), true).with_property("Size", Vector3::new(1.0, 10.0, 80.0));
        let (doc, mut p) = hum_world(vec![wall]);
        let mut c = CharBody { pos: Vec3::new(60.0, 3.2, 60.0), ..Default::default() };
        let mut yaw = -std::f32::consts::FRAC_PI_2; // facing the wall, as AutoRotate leaves it
        let walk = Vec3::new(1.0, 0.0, -1.0).normalize() * 16.0;
        run_hum(&doc, &mut p, &mut c, &mut yaw, walk, 0.5);
        let z0 = c.pos.z;
        let m = run_hum(&doc, &mut p, &mut c, &mut yaw, walk, 1.0);
        let speed = z0 - c.pos.z;
        assert!(m.wall.is_some(), "wall seen");
        assert!((c.pos.x - 62.5).abs() < 0.1, "flush: {:?}", c.pos);
        assert!((speed - 8.62).abs() < 0.3, "slides at {speed}");
    }

    fn part(name: &str, pos: Vec3, anchored: bool) -> InstanceBuilder {
        InstanceBuilder::new("Part")
            .with_name(name)
            .with_property("Anchored", anchored)
            .with_property("Size", Vector3::new(2.0, 2.0, 2.0))
            .with_property(
                "CFrame",
                CFrame::new(
                    Vector3::new(pos.x, pos.y, pos.z),
                    CFrame::identity().orientation,
                ),
            )
    }

    const DT: f32 = 1.0 / 60.0;

    fn run(p: &mut Physics, doc: &mut Document, steps: usize) {
        for _ in 0..steps {
            p.sync(doc);
            p.step(doc, DT);
        }
    }

    fn pos_of(doc: &Document, r: Ref) -> Vec3 {
        xform_of(doc, r).unwrap().pos
    }

    fn vel_of(p: &Physics, r: Ref) -> Vec3 {
        p.velocities().get(&r).copied().unwrap_or(Vec3::ZERO)
    }

    fn v3(v: Vec3) -> Vector3 {
        Vector3::new(v.x, v.y, v.z)
    }

    /// Place B's spawn Teleporter: a LocalScript turns a 1×1×1 part at the
    /// spawn into a 2048×1×2048 plate under the map. The collider follows
    /// the client's Size and pose, also from an All journal read, and comes
    /// back when the client agrees with the server again.
    #[test]
    fn client_resized_anchored_part_collides_where_the_client_has_it() {
        let mut server = Document::new_place();
        let sws = server.workspace().unwrap();
        let s = server.dom.insert(sws, part("Teleporter", Vec3::new(0.0, 150.0, 0.0), true));
        let mut client = Document::new_place();
        let cws = client.workspace().unwrap();
        let c = client.dom.insert(cws, part("Teleporter", Vec3::new(0.0, 150.0, 0.0), true));
        let c2s: rustudio_core::RefMap = [(c, s)].into_iter().collect();
        let mut p = Physics::new(&mut server);
        let aabb = |p: &Physics| {
            let col = &p.world.colliders[p.parts[&s].collider];
            let a = col.compute_aabb();
            (gv(a.mins), gv(a.maxs))
        };
        let size = ustr("Size");
        let cf = ustr("CFrame");
        client.set_prop_live(c, size, Variant::Vector3(Vector3::new(2048.0, 1.0, 2048.0)));
        client.set_prop_live(
            c,
            cf,
            Variant::CFrame(CFrame::new(Vector3::new(65.0, -3.5, 336.0), CFrame::identity().orientation)),
        );
        // First read of the client journal is All.
        p.follow_client(&server, &mut client, &c2s);
        let (lo, hi) = aabb(&p);
        assert!((hi.x - lo.x - 2048.0).abs() < 0.5 && (hi.y + lo.y) * 0.5 < 0.0, "{lo:?} {hi:?}");
        // A rebuild from the server's copy keeps the client's collider.
        p.refresh([s]);
        p.sync(&mut server);
        let (lo, hi) = aabb(&p);
        assert!((hi.x - lo.x - 2048.0).abs() < 0.5, "after rebuild {lo:?} {hi:?}");
        // Back to the server's size and pose: the collider follows.
        client.set_prop_live(c, size, Variant::Vector3(Vector3::new(2.0, 2.0, 2.0)));
        client.set_prop_live(
            c,
            cf,
            Variant::CFrame(CFrame::new(Vector3::new(0.0, 150.0, 0.0), CFrame::identity().orientation)),
        );
        p.follow_client(&server, &mut client, &c2s);
        let (lo, hi) = aabb(&p);
        assert!((hi.x - lo.x - 2.0).abs() < 0.1 && (lo.y - 149.0).abs() < 0.1, "restored {lo:?} {hi:?}");
    }

    #[test]
    fn mesh_part_collides_by_its_decomposition() {
        use rbx_dom_weak::types::{ContentId, Enum};
        let id = "rbxtemp://rustudio/test/physics-l.obj";
        rustudio_core::assets::register_generated(id, crate::collision::l_prism_obj().into_bytes());
        std::env::set_var(
            "RUSTUDIO_CACHE_DIR",
            std::env::temp_dir().join("rustudio-physics-mesh-test"),
        );
        let _ = crate::collision::wait_ready(
            id,
            crate::collision::FIDELITY_PRECISE,
            std::time::Duration::from_secs(60),
        );
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        doc.dom.insert(
            ws,
            InstanceBuilder::new("MeshPart")
                .with_name("L")
                .with_property("Anchored", true)
                .with_property("Size", Vector3::new(8.0, 8.0, 8.0))
                .with_property(
                    "CFrame",
                    CFrame::new(
                        Vector3::new(10.0, 4.01, 0.0),
                        CFrame::identity().orientation,
                    ),
                )
                .with_property("MeshId", ContentId::from(id))
                .with_property("CollisionFidelity", Enum::from_u32(3)),
        );
        // A box let go just above the bar in the L's empty corner rests on
        // the corner's floor (the bar's top at the part's middle), not on
        // the part's box top (y 9). (A 4.5-stud drop landed edge-first on
        // the hull's 1.8° tilted top and tumbled off at 240 Hz.)
        let ball = floating(&mut doc, Vec3::new(12.0, 5.5, 0.0));
        let mut p = Physics::new(&mut doc);
        run(&mut p, &mut doc, 240);
        let at = pos_of(&doc, ball);
        assert!(
            (at.y - 5.0).abs() < 0.6,
            "the box should rest on the bar of the L at y≈5, got {at:?}"
        );
    }

    #[test]
    fn union_collision_fidelity_preserves_empty_corner() {
        use rbx_dom_weak::types::{BinaryString, Enum};
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let union = doc.dom.insert(ws, InstanceBuilder::new("UnionOperation")
            .with_property("Anchored", true)
            .with_property("Size", Vector3::new(8.0, 8.0, 8.0))
            .with_property("CFrame", CFrame::new(Vector3::new(10.0, 4.01, 0.0), CFrame::identity().orientation))
            .with_property("MeshData", BinaryString::from(crate::collision::l_prism_obj().into_bytes()))
            .with_property("CollisionFidelity", Enum::from_u32(3)));
        let (_, sig) = part_sig(&doc, union).unwrap();
        let id = sig.mesh.as_deref().expect("union must supply collision geometry");
        assert!(matches!(crate::collision::wait_ready(id, 3, std::time::Duration::from_secs(60)), crate::collision::Lookup::Ready(_)));
        let ball = floating(&mut doc, Vec3::new(12.0, 5.5, 0.0));
        let mut physics = Physics::new(&mut doc);
        run(&mut physics, &mut doc, 240);
        let decomposed_y = pos_of(&doc, ball).y;
        assert!((decomposed_y - 5.0).abs() < 0.6, "union corner: {decomposed_y}");
        doc.set_prop_live(union, ustr("CollisionFidelity"), Variant::Enum(Enum::from_u32(2)));
        let (_, boxed) = part_sig(&doc, union).unwrap();
        assert_eq!(boxed.fidelity, crate::collision::FIDELITY_BOX);
        assert!(mesh_shape(&boxed).is_none());
        doc.set_prop_live(ball, ustr("CFrame"), Variant::CFrame(CFrame::new(
            Vector3::new(12.0, 12.0, 0.0), CFrame::identity().orientation)));
        run(&mut physics, &mut doc, 240);
        let boxed_y = pos_of(&doc, ball).y;
        assert!((boxed_y - 9.01).abs() < 0.2, "changed fidelity must rebuild: {boxed_y}");
    }

    /// Builds a hollow rectangular arch OBJ: two pillars (x in [0,1] and [3,4], y in [0,3])
    /// topped by a lintel (x in [0,4], y in [2,3]), z in [0,1]. The opening x in (1,3), y in (0,2)
    /// is completely hollow.
    fn hollow_arch_obj() -> String {
        let mut obj = String::new();
        let mut vi = 1usize;
        let mut add_box = |x0: f32, y0: f32, z0: f32, x1: f32, y1: f32, z1: f32| {
            let v = [
                [x0, y0, z0], [x1, y0, z0], [x1, y1, z0], [x0, y1, z0],
                [x0, y0, z1], [x1, y0, z1], [x1, y1, z1], [x0, y1, z1],
            ];
            for p in v {
                obj += &format!("v {} {} {}\n", p[0], p[1], p[2]);
            }
            let faces = [
                [0, 2, 1], [0, 3, 2], // -z
                [4, 5, 6], [4, 6, 7], // +z
                [0, 1, 5], [0, 5, 4], // -y
                [3, 7, 6], [3, 6, 2], // +y
                [0, 4, 7], [0, 7, 3], // -x
                [1, 2, 6], [1, 6, 5], // +x
            ];
            for f in faces {
                obj += &format!("f {} {} {}\n", vi + f[0], vi + f[1], vi + f[2]);
            }
            vi += 8;
        };
        add_box(0.0, 0.0, 0.0, 1.0, 2.0, 1.0); // left pillar
        add_box(3.0, 0.0, 0.0, 4.0, 2.0, 1.0); // right pillar
        add_box(0.0, 2.0, 0.0, 4.0, 3.0, 1.0); // lintel
        obj
    }

    #[test]
    fn imported_meshpart_all_four_fidelities_and_hollow_arch() {
        use rapier3d::prelude as rp;
        use rbx_dom_weak::types::{Content, ContentId, Enum};

        let id = "rbxtemp://rustudio/import/gltf/test_arch_01.obj";
        rustudio_core::assets::register_generated(id, hollow_arch_obj().into_bytes());
        std::env::set_var(
            "RUSTUDIO_CACHE_DIR",
            std::env::temp_dir().join("rustudio-physics-arch-test"),
        );

        let size = Vec3::new(12.0, 9.0, 3.0);
        let pose = rp::Pose::IDENTITY;
        // Ray straight through the center of the hollow archway (local x=0, y=-1.5) along +Z.
        let ray_opening = rp::Ray::new(rp::Vector::new(0.0, -1.5, -5.0), rp::Vector::Z);
        // Ray straight into the solid left pillar (local x=-4.5, y=-1.5) along +Z.
        let ray_pillar = rp::Ray::new(rp::Vector::new(-4.5, -1.5, -5.0), rp::Vector::Z);
        // Ray straight into the solid top lintel (local x=0, y=3.0) along +Z.
        let ray_lintel = rp::Ray::new(rp::Vector::new(0.0, 3.0, -5.0), rp::Vector::Z);

        // 1. Box (2): mesh_shape returns None so collider() builds an exact oriented cuboid.
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let mp_box = doc.dom.insert(
            ws,
            InstanceBuilder::new("MeshPart")
                .with_property("Anchored", true)
                .with_property("Size", Vector3::new(size.x, size.y, size.z))
                .with_property("MeshId", ContentId::from(id))
                .with_property("CollisionFidelity", Enum::from_u32(crate::collision::FIDELITY_BOX)),
        );
        let (_, sig_box) = part_sig(&doc, mp_box).unwrap();
        assert_eq!(sig_box.fidelity, crate::collision::FIDELITY_BOX);
        assert!(mesh_shape(&sig_box).is_none());
        let (cb_box, _, _) = collider(&sig_box);
        let sh_box = cb_box.build();
        assert!(sh_box.shape().cast_ray(&pose, &ray_opening, 20.0, true).is_some(), "Box covers opening");

        // 2. Hull (1): convex hull spans across the arch opening and hits both opening and pillar.
        let mp_hull = doc.dom.insert(
            ws,
            InstanceBuilder::new("MeshPart")
                .with_property("Anchored", true)
                .with_property("Size", Vector3::new(size.x, size.y, size.z))
                .with_property("MeshContent", Variant::Content(Content::from_uri(id)))
                .with_property("CollisionFidelity", Enum::from_u32(crate::collision::FIDELITY_HULL)),
        );
        let (_, sig_hull) = part_sig(&doc, mp_hull).unwrap();
        assert_eq!(sig_hull.mesh.as_deref(), Some(id), "MeshContent must resolve MeshPart mesh id");
        let (sh_hull, pending_hull) = mesh_shape(&sig_hull).expect("Hull must build shape");
        assert!(!pending_hull);
        assert!(sh_hull.cast_ray(&pose, &ray_opening, 20.0, true).is_some(), "Hull bridges opening");
        assert!(sh_hull.cast_ray(&pose, &ray_pillar, 20.0, true).is_some(), "Hull hits pillar");

        // 3. PreciseConvexDecomposition (3) anchored: exact trimesh leaves opening 100% passable.
        let mp_precise = doc.dom.insert(
            ws,
            InstanceBuilder::new("MeshPart")
                .with_property("Anchored", true)
                .with_property("Size", Vector3::new(size.x, size.y, size.z))
                .with_property("MeshId", ContentId::from(id))
                .with_property("CollisionFidelity", Enum::from_u32(crate::collision::FIDELITY_PRECISE)),
        );
        let (_, sig_precise) = part_sig(&doc, mp_precise).unwrap();
        let (sh_precise, pending_precise) = mesh_shape(&sig_precise).expect("Precise anchored must build shape");
        assert!(!pending_precise, "Anchored PreciseConvexDecomposition should not stall pending");
        assert!(
            sh_precise.cast_ray(&pose, &ray_opening, 20.0, true).is_none(),
            "Precise anchored arch opening must NOT have an invisible wall"
        );
        assert!(
            sh_precise.cast_ray(&pose, &ray_pillar, 20.0, true).is_some(),
            "Precise anchored arch pillar must collide"
        );
        assert!(
            sh_precise.cast_ray(&pose, &ray_lintel, 20.0, true).is_some(),
            "Precise anchored arch lintel must collide"
        );

        // 4. Default (0) dynamic: convex decomposition preserves opening without panicking.
        let _ = crate::collision::wait_ready(
            id,
            crate::collision::FIDELITY_DEFAULT,
            std::time::Duration::from_secs(60),
        );
        let mp_default = doc.dom.insert(
            ws,
            InstanceBuilder::new("MeshPart")
                .with_property("Anchored", false)
                .with_property("Size", Vector3::new(size.x, size.y, size.z))
                .with_property("MeshId", ContentId::from(id))
                .with_property("CollisionFidelity", Enum::from_u32(crate::collision::FIDELITY_DEFAULT)),
        );
        let (_, sig_default) = part_sig(&doc, mp_default).unwrap();
        let (sh_default, _) = mesh_shape(&sig_default).expect("Default dynamic must build shape");
        assert!(
            sh_default.cast_ray(&pose, &ray_opening, 20.0, true).is_none(),
            "Default decomposition arch opening must NOT be blocked"
        );
        assert!(
            sh_default.cast_ray(&pose, &ray_pillar, 20.0, true).is_some(),
            "Default decomposition arch pillar must collide"
        );
    }

    #[test]
    fn dynamic_thin_and_degenerate_imported_mesh_does_not_panic() {
        use rbx_dom_weak::types::{ContentId, Enum};

        // Flat thin quad in XY plane (z = 0) with a degenerate zero-area triangle mixed in.
        let flat_obj = "v -1.0 -1.0 0.0
v 1.0 -1.0 0.0
v 1.0 1.0 0.0
v -1.0 1.0 0.0
f 1 2 3
f 1 3 4
f 1 1 2
";
        let id = "rbxtemp://rustudio/import/obj/thin_panel_test.obj";
        rustudio_core::assets::register_generated(id, flat_obj.as_bytes().to_vec());
        let _ = crate::collision::wait_ready(
            id,
            crate::collision::FIDELITY_PRECISE,
            std::time::Duration::from_secs(60),
        );
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let mp = doc.dom.insert(
            ws,
            InstanceBuilder::new("MeshPart")
                .with_property("Anchored", false)
                .with_property("Size", Vector3::new(6.0, 4.0, 0.05))
                .with_property("MeshId", ContentId::from(id))
                .with_property("CollisionFidelity", Enum::from_u32(crate::collision::FIDELITY_PRECISE)),
        );
        let (_, sig) = part_sig(&doc, mp).unwrap();
        let (shape, _) = mesh_shape(&sig).expect("Dynamic thin flat mesh must still build a valid collider");
        assert!(shape.contains_local_point(rapier3d::prelude::Vector::ZERO));
    }

    #[test]
    fn imported_meshpart_anchored_vs_dynamic_precise_no_cache_collision() {
        use rapier3d::prelude as rp;
        use rbx_dom_weak::types::{ContentId, Enum};

        let id = "rbxtemp://rustudio/import/fbx/arch_cache_split_test.obj";
        rustudio_core::assets::register_generated(id, hollow_arch_obj().into_bytes());
        let _ = crate::collision::wait_ready(
            id,
            crate::collision::FIDELITY_PRECISE,
            std::time::Duration::from_secs(60),
        );
        let size = Vec3::new(12.0, 9.0, 3.0);
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let mp_anch = doc.dom.insert(
            ws,
            InstanceBuilder::new("MeshPart")
                .with_property("Anchored", true)
                .with_property("Size", Vector3::new(size.x, size.y, size.z))
                .with_property("MeshId", ContentId::from(id))
                .with_property("CollisionFidelity", Enum::from_u32(crate::collision::FIDELITY_PRECISE)),
        );
        let mp_dyn = doc.dom.insert(
            ws,
            InstanceBuilder::new("MeshPart")
                .with_property("Anchored", false)
                .with_property("Size", Vector3::new(size.x, size.y, size.z))
                .with_property("MeshId", ContentId::from(id))
                .with_property("CollisionFidelity", Enum::from_u32(crate::collision::FIDELITY_PRECISE)),
        );
        let (_, sig_anch) = part_sig(&doc, mp_anch).unwrap();
        let (_, sig_dyn) = part_sig(&doc, mp_dyn).unwrap();
        let (sh_anch, p_anch) = mesh_shape(&sig_anch).expect("anchored precise");
        let (sh_dyn, p_dyn) = mesh_shape(&sig_dyn).expect("dynamic precise");
        assert!(!p_anch && !p_dyn);
        assert!(sh_anch.as_trimesh().is_some(), "anchored Precise must use exact TriMesh");
        assert!(sh_dyn.as_trimesh().is_none(), "dynamic Precise must use VHACD hulls, not TriMesh");
        let pose = rp::Pose::IDENTITY;
        let ray_opening = rp::Ray::new(rp::Vector::new(0.0, -1.5, -5.0), rp::Vector::Z);
        assert!(sh_anch.cast_ray(&pose, &ray_opening, 20.0, true).is_none());
        assert!(sh_dyn.cast_ray(&pose, &ray_opening, 20.0, true).is_none());
    }

    #[test]
    fn imported_meshpart_live_property_changes_and_late_mesh_arrival() {
        use rbx_dom_weak::types::{Content, Enum};

        let late_id = "rbxtemp://rustudio/import/ply/late_arrival_arch.obj";
        let ready_id = "rbxtemp://rustudio/import/stl/ready_arch.obj";
        rustudio_core::assets::register_generated(ready_id, hollow_arch_obj().into_bytes());

        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        // Dynamic CanCollide=false sensor referencing a not-yet-registered mesh.
        let mp = doc.dom.insert(
            ws,
            InstanceBuilder::new("MeshPart")
                .with_property("Anchored", false)
                .with_property("CanCollide", false)
                .with_property("Size", Vector3::new(12.0, 9.0, 3.0))
                .with_property("CFrame", CFrame::new(Vector3::new(0.0, 10.0, 0.0), CFrame::identity().orientation))
                .with_property("MeshContent", Variant::Content(Content::from_uri(late_id)))
                .with_property("CollisionFidelity", Enum::from_u32(crate::collision::FIDELITY_PRECISE)),
        );
        let mut p = Physics::new(&mut doc);
        assert!(
            p.mesh_pending.contains_key(&mp),
            "dynamic non-colliding MeshPart with missing mesh must be tracked in mesh_pending"
        );
        assert_eq!(
            p.mesh_pending.get(&mp).map(|(_, f)| *f),
            Some(crate::collision::FIDELITY_HULL),
            "dynamic sensor should poll FIDELITY_HULL rather than kicking off VHACD"
        );

        // Live MeshContent update to an already-loaded mesh must rebuild immediately and clear mesh_pending.
        doc.set_prop_live(mp, ustr("Anchored"), Variant::Bool(true));
        doc.set_prop_live(mp, ustr("CanCollide"), Variant::Bool(true));
        doc.set_prop_live(mp, ustr("MeshContent"), Variant::Content(Content::from_uri(ready_id)));
        p.sync(&mut doc);
        assert!(
            !p.mesh_pending.contains_key(&mp),
            "live MeshContent update to loaded mesh must clear stale mesh_pending entry"
        );
        let col_handle = p.parts.get(&mp).expect("rebuilt part").collider;
        let co = p.world.colliders.get(col_handle).expect("collider");
        assert!(
            co.shape().as_trimesh().is_some(),
            "anchored Precise MeshPart after live MeshContent update must use TriMesh"
        );

        // Live Size and CollisionFidelity -> Box change must rebuild to a Cuboid.
        doc.set_prop_live(mp, ustr("Size"), Variant::Vector3(Vector3::new(4.0, 4.0, 4.0)));
        doc.set_prop_live(mp, ustr("CollisionFidelity"), Variant::Enum(Enum::from_u32(crate::collision::FIDELITY_BOX)));
        p.sync(&mut doc);
        let col_handle = p.parts.get(&mp).expect("rebuilt box part").collider;
        let co = p.world.colliders.get(col_handle).expect("collider");
        assert!(co.shape().as_cuboid().is_some(), "live Box fidelity must rebuild to Cuboid");
    }

    #[test]
    fn imported_meshpart_special_mesh_and_file_mesh_keep_part_collider() {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let part = doc.dom.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_property("Anchored", true)
                .with_property("Size", Vector3::new(4.0, 2.0, 6.0)),
        );
        doc.dom.insert(part, InstanceBuilder::new("SpecialMesh"));
        doc.dom.insert(part, InstanceBuilder::new("FileMesh"));
        let (_, sig) = part_sig(&doc, part).unwrap();
        assert!(sig.mesh.is_none(), "SpecialMesh/FileMesh are visual-only in Roblox physics");
        let (cb, _, pending) = collider(&sig);
        assert!(!pending);
        let co = cb.build();
        assert!(co.shape().as_cuboid().is_some(), "Part with SpecialMesh/FileMesh keeps its Part shape");
    }

    /// A free 2×2×2 part (mass 0.7 × 8 = 5.6) high above the baseplate.
    fn floating(doc: &mut Document, at: Vec3) -> Ref {
        let ws = doc.workspace().unwrap();
        doc.dom.insert(ws, part("Box", at, false))
    }

    /// Savage Fangs (LBG) lifts the caster 33 studs with P 160, D 22,
    /// MaxForce 1e5: Roblox's PD on acceleration gets there in about a
    /// third of a second with a small overshoot, mass or not (a 3-stud
    /// cube weighs about what an R6 character does; 1e5 is not the cap).
    #[test]
    fn body_position_small_d_lifts_quickly() {
        for size in [2.0_f32, 3.0] {
            let mut doc = Document::new_place();
            let ws = doc.workspace().unwrap();
            let a = doc.dom.insert(
                ws,
                InstanceBuilder::new("Part")
                    .with_property("Size", Vector3::new(size, size, size))
                    .with_property("CFrame", CFrame::new(Vector3::new(0.0, 20.0, 0.0), CFrame::identity().orientation))
                    .with_property("Anchored", false),
            );
            let goal = Vec3::new(0.0, 53.0, 15.0);
            doc.dom.insert(
                a,
                InstanceBuilder::new("BodyPosition")
                    .with_property("Position", v3(goal))
                    .with_property("P", 160.0_f32)
                    .with_property("D", 22.0_f32)
                    .with_property("MaxForce", Vector3::new(1e5, 1e5, 1e5)),
            );
            let mut p = Physics::new(&mut doc);
            run(&mut p, &mut doc, 24);
            let at = pos_of(&doc, a);
            assert!(
                (at - goal).length() < 4.0,
                "size {size}: at {at:?} after 0.4 s, goal {goal:?}"
            );
            run(&mut p, &mut doc, 60);
            let at = pos_of(&doc, a);
            assert!((at - goal).length() < 0.5, "size {size}: settled at {at:?}, goal {goal:?}");
        }
    }

    #[test]
    fn body_position_hovers_near_its_target() {
        let mut doc = Document::new_place();
        let a = floating(&mut doc, Vec3::new(0.0, 20.0, 0.0));
        let goal = Vec3::new(3.0, 26.0, -2.0);
        doc.dom.insert(
            a,
            InstanceBuilder::new("BodyPosition").with_property("Position", v3(goal)),
        );
        let mut p = Physics::new(&mut doc);
        assert_eq!(p.mover_count(), 1);
        run(&mut p, &mut doc, 180);
        let at = pos_of(&doc, a);
        // Studio holds the weight: it sits on the goal (ReachedTarget needs
        // 0.1 stud).
        assert!(
            (at - goal).length() < 0.05,
            "hovers at {at:?}, goal {goal:?}"
        );
        assert!(vel_of(&p, a).length() < 0.5, "settled: {:?}", vel_of(&p, a));
        // Still holding a few seconds later (forces keep being applied).
        run(&mut p, &mut doc, 120);
        assert!((pos_of(&doc, a) - goal).length() < 0.5);
        // Anchored: the mover does nothing.
        doc.set_prop_live(a, ustr("Anchored"), Variant::Bool(true));
        doc.set_prop_live(
            a,
            ustr("CFrame"),
            Variant::CFrame(CFrame::new(
                Vector3::new(0.0, 40.0, 0.0),
                CFrame::identity().orientation,
            )),
        );
        run(&mut p, &mut doc, 30);
        assert_eq!(pos_of(&doc, a), Vec3::new(0.0, 40.0, 0.0));
    }

    #[test]
    fn body_velocity_drives_at_target_velocity() {
        let mut doc = Document::new_place();
        let a = floating(&mut doc, Vec3::new(0.0, 30.0, 0.0));
        let mut p = Physics::new(&mut doc);
        assert_eq!(p.mover_count(), 0);
        // Added mid-run: picked up from the journal.
        let bv = doc.dom.insert(
            a,
            InstanceBuilder::new("BodyVelocity")
                .with_property("Velocity", Vector3::new(12.0, 0.0, -5.0)),
        );
        doc.mark_tree(bv);
        run(&mut p, &mut doc, 60);
        assert_eq!(p.mover_count(), 1);
        let v = vel_of(&p, a);
        assert!(
            (v - Vec3::new(12.0, 0.0, -5.0)).length() < 0.3,
            "velocity {v:?}"
        );
        // Changing Velocity is seen next step.
        doc.set_prop_live(
            bv,
            ustr("Velocity"),
            Variant::Vector3(Vector3::new(0.0, 4.0, 0.0)),
        );
        run(&mut p, &mut doc, 30);
        let v = vel_of(&p, a);
        assert!(
            (v - Vec3::new(0.0, 4.0, 0.0)).length() < 0.3,
            "velocity {v:?}"
        );
        // Removing it lets the part fall.
        doc.dom.transfer_within(bv, Ref::none());
        doc.mark_tree(bv);
        run(&mut p, &mut doc, 20);
        assert_eq!(p.mover_count(), 0);
        assert!(vel_of(&p, a).y < -20.0, "falls: {:?}", vel_of(&p, a));
    }

    #[test]
    fn body_velocity_infinite_p_does_not_produce_nan() {
        let mut doc = Document::new_place();
        let a = floating(&mut doc, Vec3::new(0.0, 30.0, 0.0));
        doc.dom.insert(
            a,
            InstanceBuilder::new("BodyVelocity")
                .with_property("Velocity", Vector3::new(0.0, 0.0, -50.0))
                .with_property("MaxForce", Vector3::new(1e5, 0.0, 1e5))
                .with_property("P", f32::INFINITY),
        );
        let mut p = Physics::new(&mut doc);
        run(&mut p, &mut doc, 30);
        let v = vel_of(&p, a);
        assert!(v.is_finite(), "P = inf must not produce NaN velocity: {v:?}");
        assert!((v.z - (-50.0)).abs() < 1.0, "P = inf should reach target velocity: {v:?}");
        assert!(pos_of(&doc, a).is_finite(), "P = inf must keep finite position");
    }

    #[test]
    fn body_velocity_front_dash_reaches_target_across_max_forces() {
        use crate::humanoid::{Floor, Humanoid, StepIn};
        use crate::physics::hum_body::HumCtl;
        use rustudio_core::body::State;
        for max_f in [4000.0_f32, 10000.0, 1e5, f32::INFINITY] {
            let mut doc = Document::new_place();
            let ws = doc.workspace().unwrap();
            let floor_ref = doc.dom.insert(
                ws,
                part("Floor", Vec3::new(0.0, -1.0, 0.0), true)
                    .with_property("Size", Vector3::new(400.0, 2.0, 400.0)),
            );
            let mut p = Physics::new(&mut doc);
            let model = doc.dom.insert(ws, InstanceBuilder::new("Model"));
            let hrp = doc.dom.insert(
                model,
                InstanceBuilder::new("Part")
                    .with_name("HumanoidRootPart")
                    .with_property("Size", Vector3::new(2.0, 2.0, 1.0))
                    .with_property(
                        "CFrame",
                        CFrame::new(Vector3::new(0.0, 3.19, 0.0), CFrame::identity().orientation),
                    )
                    .with_property("Anchored", false),
            );
            let bv = doc.dom.insert(
                hrp,
                InstanceBuilder::new("BodyVelocity")
                    .with_property("Velocity", Vector3::new(0.0, 0.0, -60.0))
                    .with_property("MaxForce", Vector3::new(max_f, 0.0, max_f)),
            );
            p.skip.insert(hrp);
            p.add_humanoid(
                &doc,
                model,
                hrp,
                &[(hrp, Xform { pos: Vec3::new(0.0, 3.19, 0.0), rot: Mat3::IDENTITY })],
            );
            p.set_humanoid_ctl(
                model,
                Some(HumCtl {
                    hum: Humanoid { state: State::Running, floor_target_y: 3.19, ..Default::default() },
                    step: StepIn {
                        floor: Some(Floor {
                            y: 0.0,
                            point: Vec3::ZERO,
                            normal: Vec3::Y,
                            v: Vec3::ZERO,
                            w: Vec3::ZERO,
                            mu: 0.3,
                            solid: true,
                        }),
                        full_hip: 3.19,
                        cos_max_slope: 89f32.to_radians().cos(),
                        ladder: false,
                        jump_velocity: 50.0,
                        accel_scale: 1.0,
                        ceiling: false,
                    },
                    floor_part: Some(floor_ref),
                    hrp,
                    last: Default::default(),
                    level: 1,
                    swim: None,
                }),
            );
            doc.mark_tree(bv);
            run(&mut p, &mut doc, 30);
            let b = p.humanoid_body(model).expect("humanoid body");
            assert_eq!(b.vel_mover_xz, [true, true], "MaxForce={max_f} should mark XZ driven");
            assert!(b.v.is_finite(), "MaxForce={max_f} velocity must be finite: {:?}", b.v);
            assert!(
                b.v.z < -55.0,
                "MaxForce={max_f} front-dash should reach near -60 studs/s without idle braking overpowering it, got {:?}",
                b.v
            );
        }
    }

    #[test]
    fn body_velocity_upward_liftoff_clears_altitude_pd() {
        use crate::humanoid::{Floor, Humanoid, StepIn};
        use crate::physics::hum_body::HumCtl;
        use rustudio_core::body::State;
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let floor_ref = doc.dom.insert(
            ws,
            part("Floor", Vec3::new(0.0, -1.0, 0.0), true)
                .with_property("Size", Vector3::new(400.0, 2.0, 400.0)),
        );
        let mut p = Physics::new(&mut doc);
        let model = doc.dom.insert(ws, InstanceBuilder::new("Model"));
        let hrp = doc.dom.insert(
            model,
            InstanceBuilder::new("Part")
                .with_name("HumanoidRootPart")
                .with_property("Size", Vector3::new(2.0, 2.0, 1.0))
                .with_property(
                    "CFrame",
                    CFrame::new(Vector3::new(0.0, 3.19, 0.0), CFrame::identity().orientation),
                )
                .with_property("Anchored", false),
        );
        let bv = doc.dom.insert(
            hrp,
            InstanceBuilder::new("BodyVelocity")
                .with_property("Velocity", Vector3::new(0.0, 40.0, 0.0))
                .with_property("MaxForce", Vector3::new(0.0, 1e5, 0.0)),
        );
        p.skip.insert(hrp);
        p.add_humanoid(
            &doc,
            model,
            hrp,
            &[(hrp, Xform { pos: Vec3::new(0.0, 3.19, 0.0), rot: Mat3::IDENTITY })],
        );
        p.set_humanoid_ctl(
            model,
            Some(HumCtl {
                hum: Humanoid { state: State::Running, floor_target_y: 3.19, ..Default::default() },
                step: StepIn {
                    floor: Some(Floor {
                        y: 0.0,
                        point: Vec3::ZERO,
                        normal: Vec3::Y,
                        v: Vec3::ZERO,
                        w: Vec3::ZERO,
                        mu: 0.3,
                        solid: true,
                    }),
                    full_hip: 3.19,
                    cos_max_slope: 89f32.to_radians().cos(),
                    ladder: false,
                    jump_velocity: 50.0,
                    accel_scale: 1.0,
                    ceiling: false,
                },
                floor_part: Some(floor_ref),
                hrp,
                last: Default::default(),
                level: 1,
                swim: None,
            }),
        );
        doc.mark_tree(bv);
        run(&mut p, &mut doc, 20);
        let b = p.humanoid_body(model).expect("humanoid body");
        assert_eq!(b.vel_mover_xz, [false, false], "vertical-only MaxForce must not mark XZ driven");
        assert!(b.v.y > 30.0 && b.pos.y > 6.0, "upward BodyVelocity should lift off cleanly: pos={:?} v={:?}", b.pos, b.v);
    }

    #[test]
    fn unanchoring_part_preserves_assigned_velocity() {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let part = doc.dom.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_name("RocketCollider")
                .with_property("Size", Vector3::new(1.0, 1.0, 1.0))
                .with_property("CFrame", CFrame::new(Vector3::new(0.0, 30.0, 0.0), rbx_dom_weak::types::Matrix3::identity()))
                .with_property("Anchored", true),
        );
        doc.mark_tree(part);
        let mut p = Physics::new(&mut doc);
        run(&mut p, &mut doc, 2);
        // Script assigns velocity while Anchored = true, then unanchors next frame.
        p.set_velocity(part, Vec3::new(0.0, 0.0, -90.0));
        run(&mut p, &mut doc, 1);
        doc.set_prop_live(part, ustr("Anchored"), Variant::Bool(false));
        run(&mut p, &mut doc, 2);
        let v = vel_of(&p, part);
        assert!(
            (v.z - (-90.0)).abs() < 1.0,
            "unanchored part should keep velocity assigned while anchored, got {v:?}"
        );
    }

    #[test]
    fn linear_velocity_holds_vector_velocity() {
        let mut doc = Document::new_place();
        let a = floating(&mut doc, Vec3::new(0.0, 30.0, 0.0));
        let att = doc.dom.insert(a, InstanceBuilder::new("Attachment"));
        doc.dom.insert(
            a,
            InstanceBuilder::new("LinearVelocity")
                .with_property("Attachment0", att)
                .with_property("VectorVelocity", Vector3::new(0.0, 0.0, 8.0))
                .with_property("MaxForce", 1.0e6f32),
        );
        let mut p = Physics::new(&mut doc);
        run(&mut p, &mut doc, 30);
        let v = vel_of(&p, a);
        assert!(
            (v - Vec3::new(0.0, 0.0, 8.0)).length() < 0.2,
            "velocity {v:?}"
        );
    }

    /// Place A's Movement drive: an unlimited planar LinearVelocity on a box
    /// resting on a Plastic floor holds 10 exactly (rapier's friction took
    /// ~10% off a plain push), and covers the distance at that speed.
    #[test]
    fn unlimited_linear_velocity_beats_floor_friction() {
        use rbx_dom_weak::types::{Enum, Vector2};
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        doc.dom.insert(
            ws,
            part("Floor", Vec3::new(0.0, -1.0, 0.0), true).with_property("Size", Vector3::new(400.0, 2.0, 400.0)),
        );
        let a = floating(&mut doc, Vec3::new(0.0, 1.0, 0.0));
        let att = doc.dom.insert(a, InstanceBuilder::new("Attachment"));
        doc.dom.insert(
            a,
            InstanceBuilder::new("LinearVelocity")
                .with_property("Attachment0", att)
                .with_property("RelativeTo", Enum::from_u32(2))
                .with_property("VelocityConstraintMode", Enum::from_u32(1))
                .with_property("PrimaryTangentAxis", Vector3::new(1.0, 0.0, 0.0))
                .with_property("SecondaryTangentAxis", Vector3::new(0.0, 0.0, 1.0))
                .with_property("PlaneVelocity", Vector2::new(10.0, 0.0))
                .with_property("ForceLimitsEnabled", false),
        );
        let mut p = Physics::new(&mut doc);
        run(&mut p, &mut doc, 20);
        let x0 = pos_of(&doc, a).x;
        let n = 120;
        run(&mut p, &mut doc, n);
        let v = vel_of(&p, a);
        assert!((v.x - 10.0).abs() < 0.02 && v.y.abs() < 0.1, "velocity {v:?}");
        let moved = pos_of(&doc, a).x - x0;
        let want = 10.0 * DT * n as f32;
        assert!((moved - want).abs() < 0.05 * want, "moved {moved}, want {want}");
    }

    #[test]
    fn align_position_one_attachment_pulls_to_position() {
        let mut doc = Document::new_place();
        let a = floating(&mut doc, Vec3::new(0.0, 20.0, 0.0));
        let att = doc.dom.insert(a, InstanceBuilder::new("Attachment"));
        let goal = Vec3::new(10.0, 24.0, 5.0);
        doc.dom.insert(
            a,
            InstanceBuilder::new("AlignPosition")
                .with_property("Attachment0", att)
                .with_property("Mode", rbx_dom_weak::types::Enum::from_u32(0))
                .with_property("Position", v3(goal))
                .with_property("MaxForce", 1.0e5f32),
        );
        let mut p = Physics::new(&mut doc);
        run(&mut p, &mut doc, 180);
        let at = pos_of(&doc, a);
        assert!((at - goal).length() < 0.3, "at {at:?}, goal {goal:?}");
    }

    #[test]
    fn vector_force_equal_to_weight_floats() {
        let mut doc = Document::new_place();
        let a = floating(&mut doc, Vec3::new(0.0, 20.0, 0.0));
        let att = doc.dom.insert(a, InstanceBuilder::new("Attachment"));
        let vf = doc.dom.insert(
            a,
            InstanceBuilder::new("VectorForce")
                .with_property("Attachment0", att)
                .with_property("RelativeTo", rbx_dom_weak::types::Enum::from_u32(2))
                .with_property("ApplyAtCenterOfMass", true),
        );
        let mut p = Physics::new(&mut doc);
        let mass = mech::PART_DENSITY * 8.0;
        doc.set_prop_live(
            vf,
            ustr("Force"),
            Variant::Vector3(Vector3::new(0.0, mass * p.gravity, 0.0)),
        );
        run(&mut p, &mut doc, 120);
        let v = vel_of(&p, a);
        assert!(v.length() < 0.05, "floats: {v:?}");
        assert!(
            (pos_of(&doc, a).y - 20.0).abs() < 0.05,
            "{:?}",
            pos_of(&doc, a)
        );
    }

    #[test]
    fn body_gyro_keeps_orientation() {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let tilt = Xform {
            pos: Vec3::new(0.0, 25.0, 0.0),
            rot: Mat3::from_euler(glam::EulerRot::XYZ, 0.5, 0.3, -0.4),
        };
        let a = doc.dom.insert(
            ws,
            part("Box", Vec3::ZERO, false).with_property("CFrame", tilt.to_cframe()),
        );
        doc.dom.insert(
            a,
            InstanceBuilder::new("BodyPosition")
                .with_property("Position", Vector3::new(0.0, 25.0, 0.0)),
        );
        doc.dom.insert(
            a,
            InstanceBuilder::new("BodyGyro")
                .with_property(
                    "CFrame",
                    CFrame::new(Vector3::new(0.0, 0.0, 0.0), CFrame::identity().orientation),
                )
                .with_property("MaxTorque", Vector3::new(4.0e5, 4.0e5, 4.0e5)),
        );
        let mut p = Physics::new(&mut doc);
        // Kick it spinning too.
        let body = p.body_of(a).unwrap();
        p.world
            .bodies
            .get_mut(body)
            .unwrap()
            .set_angvel(rv(Vec3::new(3.0, -4.0, 2.0)), true);
        run(&mut p, &mut doc, 180);
        let rot = xform_of(&doc, a).unwrap().rot;
        let angle = rot_error(Quat::from_mat3(&rot), Quat::IDENTITY)
            .length()
            .to_degrees();
        assert!(angle < 2.0, "upright within {angle:.2}°");
    }

    #[test]
    fn align_orientation_and_angular_velocity() {
        let mut doc = Document::new_place();
        let a = floating(&mut doc, Vec3::new(0.0, 25.0, 0.0));
        let att = doc.dom.insert(a, InstanceBuilder::new("Attachment"));
        doc.dom.insert(
            a,
            InstanceBuilder::new("BodyPosition")
                .with_property("Position", Vector3::new(0.0, 25.0, 0.0)),
        );
        let goal = Xform {
            pos: Vec3::ZERO,
            rot: Mat3::from_rotation_y(1.0),
        };
        doc.dom.insert(
            a,
            InstanceBuilder::new("AlignOrientation")
                .with_property("Attachment0", att)
                .with_property("Mode", rbx_dom_weak::types::Enum::from_u32(0))
                .with_property("CFrame", goal.to_cframe())
                .with_property("MaxTorque", 1.0e6f32),
        );
        let b = floating(&mut doc, Vec3::new(20.0, 25.0, 0.0));
        let att_b = doc.dom.insert(b, InstanceBuilder::new("Attachment"));
        doc.dom.insert(
            b,
            InstanceBuilder::new("BodyPosition")
                .with_property("Position", Vector3::new(20.0, 25.0, 0.0)),
        );
        doc.dom.insert(
            b,
            InstanceBuilder::new("AngularVelocity")
                .with_property("Attachment0", att_b)
                .with_property("RelativeTo", rbx_dom_weak::types::Enum::from_u32(2))
                .with_property("AngularVelocity", Vector3::new(0.0, 2.0, 0.0))
                .with_property("MaxTorque", 1.0e6f32),
        );
        let mut p = Physics::new(&mut doc);
        assert_eq!(p.mover_count(), 4);
        run(&mut p, &mut doc, 180);
        let rot = xform_of(&doc, a).unwrap().rot;
        let err = rot_error(Quat::from_mat3(&rot), Quat::from_mat3(&goal.rot))
            .length()
            .to_degrees();
        assert!(err < 2.0, "aligned within {err:.2}°");
        let body = p.body_of(b).unwrap();
        let w = gv(p.world.bodies.get(body).unwrap().angvel());
        assert!(
            (w - Vec3::new(0.0, 2.0, 0.0)).length() < 0.05,
            "spins at {w:?}"
        );
    }

    /// A SmoothGrid with one 32³ chunk at the origin whose bottom `layers`
    /// voxel layers are solid Rock (material 8): x, z 0..128 studs.
    fn slab_grid(layers: usize) -> Vec<u8> {
        let mut b = vec![1u8, 5];
        b.extend_from_slice(&[0; 12]);
        // Cells run x fastest, then z, then y; runs of 256.
        let solid = layers * 32 * 32;
        for _ in 0..solid / 256 {
            // Grass: no shift jitter, so the top is flat.
            b.extend_from_slice(&[0x80 | 2, 255]);
        }
        for _ in 0..(32 * 32 * 32 - solid) / 256 {
            b.extend_from_slice(&[0x80, 255]);
        }
        b
    }

    /// Run with: cargo test --release -p rustudio-physics --lib terrain_collider_perf -- --ignored --nocapture
    #[test]
    #[ignore]
    fn terrain_collider_perf() {
        // 16×16 chunks (2048×2048 studs), two solid layers each.
        let mut b = vec![1u8, 5];
        let one = slab_grid(2);
        let mut prev = [0i32; 3];
        for cx in 0..16 {
            for cz in 0..16 {
                let k = [cx, 0, cz];
                let d = [0, 1, 2].map(|a| (k[a] - prev[a]).to_be_bytes());
                for byte in 0..4 {
                    for x in &d {
                        b.push(x[byte]);
                    }
                }
                prev = k;
                b.extend_from_slice(&one[14..]);
            }
        }
        let mut doc = Document::new_place();
        set_smooth_grid(&mut doc, rbx_dom_weak::types::BinaryString::from(b));
        let t = std::time::Instant::now();
        let p = Physics::new(&mut doc);
        let collider_count: usize = p.terrain_chunk_colliders.values().map(|(v, _)| v.len()).sum();
        println!(
            "{} terrain triangles in {} colliders: {:?}",
            p.terrain_triangles(),
            collider_count,
            t.elapsed()
        );
    }

    /// Fills the place's own Terrain (every place has one) with `grid`.
    fn set_smooth_grid(doc: &mut Document, grid: rbx_dom_weak::types::BinaryString) -> Ref {
        let ws = doc.workspace().unwrap();
        let t = doc.find_named(ws, "Terrain").unwrap();
        doc.dom
            .get_by_ref_mut(t)
            .unwrap()
            .properties
            .insert(rbx_dom_weak::ustr("SmoothGrid"), Variant::BinaryString(grid));
        t
    }

    #[test]
    fn ball_comes_to_rest_on_terrain() {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let bp = doc.find_named(ws, "Baseplate").unwrap();
        doc.dom.destroy(bp);
        let grid = rbx_dom_weak::types::BinaryString::from(slab_grid(2));
        let t = set_smooth_grid(&mut doc, grid);
        let ball = doc.dom.insert(
            ws,
            part("Ball", Vec3::new(64.0, 30.0, 64.0), false)
                .with_property("Shape", rbx_dom_weak::types::Enum::from_u32(0))
                .with_property("Size", Vector3::new(4.0, 4.0, 4.0)),
        );
        let mut p = Physics::new(&mut doc);
        assert!(p.terrain_triangles() > 0);
        let mut touched_terrain = false;
        for _ in 0..240 {
            p.sync(&mut doc);
            let out = p.step(&mut doc, DT);
            touched_terrain |= out
                .touches
                .iter()
                .any(|(x, y, s)| *s && ((*x == ball && *y == t) || (*x == t && *y == ball)));
        }
        let at = pos_of(&doc, ball);
        // Two solid layers (0..8): the surface half a voxel above them at
        // y = 10 (Studio's slab top, round 21), the ball's radius is 2.
        assert!((at.y - 12.0).abs() < 0.3, "rests at {at:?}");
        assert!(
            vel_of(&p, ball).length() < 0.5,
            "at rest: {:?}",
            vel_of(&p, ball)
        );
        assert!(touched_terrain, "Touched reports the Terrain");
        // Clearing the grid removes the colliders (journal mark on SmoothGrid).
        doc.set_prop_live(
            t,
            ustr("SmoothGrid"),
            Variant::BinaryString(Vec::new().into()),
        );
        p.sync(&mut doc);
        assert_eq!(p.terrain_triangles(), 0);
        run(&mut p, &mut doc, 30);
        assert!(
            pos_of(&doc, ball).y < 5.0,
            "falls through: {:?}",
            pos_of(&doc, ball)
        );
    }

    /// Studio solver (SLEEP §7.2): a block asleep on an anchored plate falls when the plate is
    /// deleted, made CanCollide false, moved away, made thinner under it, or given a
    /// collision group that does not collide with the block's; and a plate moved into it
    /// wakes it. (rapier keeps its own behaviour: skipped there.)
    #[test]
    fn sleeping_block_wakes_when_its_support_changes() {
        if crate::solver::kind() == crate::solver::SolverKind::Rapier {
            return;
        }
        let asleep = |p: &Physics, r: Ref| {
            let id = p.parts.get(&r).and_then(|pb| pb.asm).expect("dynamic");
            p.world.bodies.get(p.asms[&id].body).is_some_and(|b| b.is_sleeping())
        };
        for case in ["delete", "cancollide", "move", "resize", "group", "move_into"] {
            let mut doc = Document::new_place();
            let ws = doc.workspace().unwrap();
            let bp = doc.find_named(ws, "Baseplate").unwrap();
            doc.dom.destroy(bp);
            let plate = doc.dom.insert(ws, part("Plate", Vec3::new(0.0, 9.0, 0.0), true).with_property("Size", Vector3::new(8.0, 2.0, 8.0)));
            let block = doc.dom.insert(ws, part("Block", Vec3::new(0.0, 11.0, 0.0), false));
            let mut p = Physics::new(&mut doc);
            let mut slept = false;
            for _ in 0..600 {
                run(&mut p, &mut doc, 1);
                if asleep(&p, block) {
                    slept = true;
                    break;
                }
            }
            assert!(slept, "{case}: the block falls asleep on the plate");
            let y0 = pos_of(&doc, block).y;
            assert!((y0 - 11.0).abs() < 0.05, "{case}: rests on the plate at {y0}");
            let cf = |y: f32, x: f32| Variant::CFrame(CFrame::new(Vector3::new(x, y, 0.0), CFrame::identity().orientation));
            match case {
                "delete" => {
                    doc.remove(&[plate]);
                }
                "cancollide" => doc.set_prop_live(plate, ustr("CanCollide"), Variant::Bool(false)),
                "move" => doc.set_prop_live(plate, ustr("CFrame"), cf(9.0, 40.0)),
                "resize" => doc.set_prop_live(plate, ustr("Size"), Variant::Vector3(Vector3::new(8.0, 0.4, 8.0))),
                "group" => {
                    doc.set_prop_live(plate, ustr("CollisionGroup"), Variant::String("PlateGroup".into()));
                    if let Ok(mut g) = p.groups.lock() {
                        let _ = g.register("PlateGroup");
                        g.set_collidable("PlateGroup", "Default", false);
                    }
                }
                _ => {
                    // A second plate moved up into the sleeping block from below.
                    doc.set_prop_live(plate, ustr("CFrame"), cf(9.6, 0.0));
                }
            }
            run(&mut p, &mut doc, 30);
            let y = pos_of(&doc, block).y;
            if case == "move_into" {
                assert!(y > y0 + 0.3, "{case}: pushed up: {y} (was {y0})");
            } else if case == "resize" {
                // The plate's top drops by 0.8: the block follows it down.
                assert!((y - (y0 - 0.8)).abs() < 0.1, "{case}: settles on the thinner plate: {y} (was {y0})");
            } else {
                assert!(y < y0 - 5.0, "{case}: falls: {y} (was {y0})");
            }
        }
    }

    #[test]
    fn welded_parts_fall_as_one_assembly_and_anchoring_holds_them() {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let a = doc
            .dom
            .insert(ws, part("A", Vec3::new(0.0, 30.0, 0.0), false));
        let b = doc
            .dom
            .insert(ws, part("B", Vec3::new(2.0, 30.0, 0.0), false));
        let w = doc.dom.insert(
            a,
            InstanceBuilder::new("WeldConstraint")
                .with_property("Part0", a)
                .with_property("Part1", b),
        );
        let mut p = Physics::new(&mut doc);
        assert_eq!(p.counts().0, 1, "one dynamic assembly");
        for _ in 0..30 {
            p.sync(&mut doc);
            p.step(&mut doc, 1.0 / 60.0);
        }
        let ya = xform_of(&doc, a).unwrap().pos;
        let yb = xform_of(&doc, b).unwrap().pos;
        assert!(ya.y < 29.0, "fell: {ya:?}");
        assert!(
            ((yb - ya).length() - 2.0).abs() < 0.01,
            "stayed welded: {ya:?} {yb:?}"
        );
        // Anchoring one part anchors the assembly.
        doc.set_prop_live(b, ustr("Anchored"), Variant::Bool(true));
        p.sync(&mut doc);
        assert_eq!(
            p.counts(),
            (0, 4),
            "A and B fixed, plus baseplate and spawn"
        );
        let before = xform_of(&doc, a).unwrap().pos;
        for _ in 0..10 {
            p.sync(&mut doc);
            p.step(&mut doc, 1.0 / 60.0);
        }
        assert_eq!(xform_of(&doc, a).unwrap().pos, before, "held in place");
        // Removing the weld lets A fall alone.
        doc.dom.transfer_within(w, Ref::none());
        doc.mark_tree(w);
        p.sync(&mut doc);
        assert_eq!(p.counts(), (1, 3));
    }

    /// A live Team Create place (and a file) keeps a WeldConstraint's parts
    /// as Part0Internal / Part1Internal and its Enabled as State: Studio
    /// saves 3 enabled / 0 disabled, the live wire sends 1 (Place E's back rod
    /// fell apart when only Part0 / Enabled were read).
    #[test]
    fn weld_constraint_internal_parts_and_state() {
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let a = doc.dom.insert(ws, part("A", Vec3::new(0.0, 30.0, 0.0), false));
        let b = doc.dom.insert(ws, part("B", Vec3::new(2.0, 30.0, 0.0), false));
        let c = doc.dom.insert(ws, part("C", Vec3::new(4.0, 30.0, 0.0), false));
        let w1 = doc.dom.insert(a, InstanceBuilder::new("WeldConstraint")
            .with_property("Part0Internal", a).with_property("Part1Internal", b)
            .with_property("State", 1i32));
        let w0 = doc.dom.insert(a, InstanceBuilder::new("WeldConstraint")
            .with_property("Part0Internal", b).with_property("Part1Internal", c)
            .with_property("State", 0i32));
        assert!(joint_enabled(&doc, w1));
        assert!(!joint_enabled(&doc, w0));
        assert_eq!(joint_parts(&doc, w1), Some((a, b)));
        let p = Physics::new(&mut doc);
        assert_eq!(p.counts().0, 2, "A+B welded, C alone");
        // A RigidConstraint joins its attachments' parts.
        let mut doc = Document::new_place();
        let ws = doc.workspace().unwrap();
        let a = doc.dom.insert(ws, part("A", Vec3::new(0.0, 30.0, 0.0), false));
        let b = doc.dom.insert(ws, part("B", Vec3::new(2.0, 30.0, 0.0), false));
        let a0 = doc.dom.insert(a, InstanceBuilder::new("Attachment"));
        let a1 = doc.dom.insert(b, InstanceBuilder::new("Attachment"));
        doc.dom.insert(a, InstanceBuilder::new("RigidConstraint")
            .with_property("Attachment0", a0).with_property("Attachment1", a1));
        let p = Physics::new(&mut doc);
        assert_eq!(p.counts().0, 1, "one assembly");
    }
}

/// The calling thread as a one-worker rayon pool (`use_current_thread`): rayon work
/// started on this thread from now on runs on it, inline. Work meant for many
/// threads goes through `par_pool` explicitly (big world steps, the terrain build).
/// None when the thread can't be one (it already is a rayon worker).
fn with_inline_pool<R>(f: impl FnOnce(Option<&rapier3d::rayon::ThreadPool>) -> R) -> R {
    thread_local! {
        static INLINE: Option<rapier3d::rayon::ThreadPool> =
            rapier3d::rayon::ThreadPoolBuilder::new().num_threads(1).use_current_thread().build().ok();
    }
    INLINE.with(|p| f(p.as_ref()))
}

/// The pool for physics work worth spreading over the machine's threads.
fn par_pool() -> Option<&'static rapier3d::rayon::ThreadPool> {
    static POOL: std::sync::OnceLock<Option<rapier3d::rayon::ThreadPool>> = std::sync::OnceLock::new();
    POOL.get_or_init(|| {
        let available = std::thread::available_parallelism().map_or(1, |n| n.get());
        let threads = std::env::var("RUSTUDIO_PHYSICS_THREADS").ok()
            .and_then(|value| value.parse::<usize>().ok())
            .filter(|&count| count > 0)
            .unwrap_or(if cfg!(target_os = "android") { 2 } else { 4 })
            .min(available);
        rapier3d::rayon::ThreadPoolBuilder::new()
            .num_threads(threads)
            .thread_name(|i| format!("physics-par-{i}"))
            .build()
            .ok()
    }).as_ref()
}

/// The same twelve floats, bit for bit (-0.0 and 0.0 differ, as a script
/// printing them would see).
fn same_bits(a: &rbx_dom_weak::types::CFrame, b: &rbx_dom_weak::types::CFrame) -> bool {
    let f = |c: &rbx_dom_weak::types::CFrame| {
        let (p, o) = (c.position, c.orientation);
        [p.x, p.y, p.z, o.x.x, o.x.y, o.x.z, o.y.x, o.y.y, o.y.z, o.z.x, o.z.y, o.z.z].map(f32::to_bits)
    };
    f(a) == f(b)
}

/// True when two CFrames match within `pos_eps` (studs) and `rot_eps` (matrix elements).
fn near_cframe(
    a: &rbx_dom_weak::types::CFrame,
    b: &rbx_dom_weak::types::CFrame,
    pos_eps: f32,
    rot_eps: f32,
) -> bool {
    (a.position.x - b.position.x).abs() <= pos_eps
        && (a.position.y - b.position.y).abs() <= pos_eps
        && (a.position.z - b.position.z).abs() <= pos_eps
        && (a.orientation.x.x - b.orientation.x.x).abs() <= rot_eps
        && (a.orientation.x.y - b.orientation.x.y).abs() <= rot_eps
        && (a.orientation.x.z - b.orientation.x.z).abs() <= rot_eps
        && (a.orientation.y.x - b.orientation.y.x).abs() <= rot_eps
        && (a.orientation.y.y - b.orientation.y.y).abs() <= rot_eps
        && (a.orientation.y.z - b.orientation.y.z).abs() <= rot_eps
        && (a.orientation.z.x - b.orientation.z.x).abs() <= rot_eps
        && (a.orientation.z.y - b.orientation.z.y).abs() <= rot_eps
        && (a.orientation.z.z - b.orientation.z.z).abs() <= rot_eps
}


#[cfg(test)]
mod spiral_of_death_tests {
    use super::*;

    #[test]
    fn realtime_step_clamps_huge_frame_spike_to_prevent_spiral_of_death() {
        let mut doc = Document::new_place();
        let mut physics = Physics::new(&mut doc);
        physics.set_realtime(true);
        // Simulate a 3-second stall frame on a low-end phone.
        let _ = physics.step(&mut doc, 3.0);
        // At 240 Hz, MAX_PHYSICS_STEPS is 12; a 3.0 s spike must never run
        // 720 steps or leave seconds of backlog in `accum`.
        assert!(
            physics.steps <= mech::MAX_PHYSICS_STEPS as u64,
            "ran {} steps on a single 3s spike (max {})",
            physics.steps,
            mech::MAX_PHYSICS_STEPS
        );
        let max_carry_s = (mech::PHYSICS_CARRY_MAX_STEPS + 1.0) / mech::PHYSICS_HZ;
        assert!(
            physics.accum <= max_carry_s,
            "excess backlog left in accumulator: {} s > {} s",
            physics.accum,
            max_carry_s
        );
    }
}
