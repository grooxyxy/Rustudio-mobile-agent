//! MeshPart collision geometry, by Enum.CollisionFidelity:
//!
//! - Box (2): the part's box (physics.rs builds it, no mesh needed).
//! - Hull (1): one convex hull of the mesh's vertices.
//! - Default (0) and PreciseConvexDecomposition (3): an approximate convex
//!   decomposition of the mesh (parry's V-HACD). Studio decomposes with its
//!   own HACD, tuned by fast-ints read from Studio:
//!   HACDConcavityMillionth 10 000 000 against HACDNormalizationDistanceMillionth
//!   1 000 000 000, i.e. pieces may be at most 1% of the mesh's size concave;
//!   rustudio decomposes at that concavity (docs/MECHANICS.md, "Collision").
//!
//! Hulls are kept in the mesh's unit box (−0.5..0.5, the same space as
//! assets::mesh_triangles), so one decomposition serves every part using the
//! mesh: each part stretches the hull points to its Size (a stretched convex
//! set stays convex). Decompositions run on background threads; results are
//! kept in memory and in ~/.cache/rustudio/collision (asset ids never change,
//! so a second run doesn't decompose again).

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use glam::Vec3;
use rapier3d::parry::transformation::vhacd::{VHACDParameters, VHACD};
use rapier3d::prelude as rp;

/// Enum.CollisionFidelity values (Roblox docs).
pub const FIDELITY_DEFAULT: u32 = 0;
pub const FIDELITY_HULL: u32 = 1;
pub const FIDELITY_BOX: u32 = 2;
pub const FIDELITY_PRECISE: u32 = 3;

/// Convex pieces in the mesh's unit box.
pub type Hulls = Arc<Vec<Vec<Vec3>>>;

#[derive(Clone)]
enum State {
    Pending,
    Ready(Hulls),
    Failed,
    /// The mesh's bytes weren't there yet (still downloading or being imported):
    /// tracks (first_seen, last_checked) so we retry until loaded without spinning forever.
    Missing(std::time::Instant, std::time::Instant),
}

struct Store {
    states: Mutex<HashMap<(String, u32), State>>,
    queue: Mutex<VecDeque<(String, u32)>>,
    wake: Condvar,
}

/// Bump when the decomposition settings change (old cache files are ignored).
const CACHE_VERSION: &str = "hacd-c0.01-v4";

fn store() -> &'static Store {
    static S: OnceLock<Store> = OnceLock::new();
    S.get_or_init(|| {
        let max_workers = if cfg!(target_os = "android") { 1 } else { 8 };
        let workers = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4)
            .saturating_sub(2)
            .clamp(1, max_workers);
        for _ in 0..workers {
            std::thread::Builder::new()
                .name("collision".into())
                .spawn(|| loop {
                    let job = {
                        let s = store();
                        let mut q = s.queue.lock().unwrap_or_else(|e| e.into_inner());
                        loop {
                            if let Some(j) = q.pop_front() {
                                break j;
                            }
                            q = s.wake.wait(q).unwrap_or_else(|e| e.into_inner());
                        }
                    };
                    let result = compute(&job.0, job.1);
                    let st = match result {
                        Some(h) => State::Ready(Arc::new(h)),
                        None => State::Failed,
                    };
                    store()
                        .states
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(job, st);
                })
                .ok();
        }
        Store {
            states: Mutex::new(HashMap::new()),
            queue: Mutex::new(VecDeque::new()),
            wake: Condvar::new(),
        }
    })
}

/// V-HACD settings for a fidelity: concavity 0.01 for Default (32³ voxels) and
/// tighter 0.005 / 64³ voxels for PreciseConvexDecomposition, using flood-fill
/// voxelization so solid walls stay solid while open rooms, tunnels, arches,
/// and caves remain passable (anchored PreciseConvexDecomposition uses exact
/// trimesh directly).
pub fn params(fidelity: u32) -> VHACDParameters {
    use rapier3d::parry::transformation::voxelization::FillMode;
    let android = cfg!(target_os = "android");
    if fidelity == FIDELITY_PRECISE {
        VHACDParameters {
            concavity: 0.005,
            resolution: if android { 32 } else { 64 },
            max_convex_hulls: if android { 64 } else { 128 },
            fill_mode: FillMode::FloodFill {
                detect_cavities: false,
            },
            ..Default::default()
        }
    } else {
        VHACDParameters {
            concavity: 0.01,
            resolution: if android { 24 } else { 32 },
            max_convex_hulls: if android { 32 } else { 64 },
            fill_mode: FillMode::FloodFill {
                detect_cavities: false,
            },
            ..Default::default()
        }
    }
}

fn cache_file(id: &str, fidelity: u32) -> PathBuf {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (CACHE_VERSION, id, fidelity).hash(&mut h);
    rustudio_core::assets::cache_dir()
        .join("collision")
        .join(format!("{:016x}.bin", h.finish()))
}

fn load_cached(id: &str, fidelity: u32) -> Option<Vec<Vec<Vec3>>> {
    if id.starts_with("rbxtemp://") {
        return None;
    }
    const MAX_HULLS: usize = 10_000;
    const MAX_POINTS_PER_HULL: usize = 100_000;
    let b = std::fs::read(cache_file(id, fidelity)).ok()?;
    let mut at = 0usize;
    let read_u32 = |at: &mut usize| -> Option<u32> {
        let end = at.checked_add(4)?;
        let v = u32::from_le_bytes(b.get(*at..end)?.try_into().ok()?);
        *at = end;
        Some(v)
    };
    let n = read_u32(&mut at)? as usize;
    let rem = b.len().saturating_sub(at);
    if n > MAX_HULLS || n.checked_mul(4).map_or(true, |need| need > rem) {
        return None;
    }
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let m = read_u32(&mut at)? as usize;
        let rem = b.len().saturating_sub(at);
        if m > MAX_POINTS_PER_HULL || m.checked_mul(12).map_or(true, |need| need > rem) {
            return None;
        }
        let mut pts = Vec::with_capacity(m);
        for _ in 0..m {
            let x = f32::from_bits(read_u32(&mut at)?);
            let y = f32::from_bits(read_u32(&mut at)?);
            let z = f32::from_bits(read_u32(&mut at)?);
            if !x.is_finite() || !y.is_finite() || !z.is_finite() {
                return None;
            }
            pts.push(Vec3::new(x, y, z));
        }
        out.push(pts);
    }
    Some(out)
}

fn save_cached(id: &str, fidelity: u32, hulls: &[Vec<Vec3>]) {
    if id.starts_with("rbxtemp://") {
        return;
    }
    let mut b = Vec::new();
    b.extend_from_slice(&(hulls.len() as u32).to_le_bytes());
    for h in hulls {
        b.extend_from_slice(&(h.len() as u32).to_le_bytes());
        for p in h {
            for c in [p.x, p.y, p.z] {
                b.extend_from_slice(&c.to_bits().to_le_bytes());
            }
        }
    }
    let path = cache_file(id, fidelity);
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    static TMP_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = TMP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let tmp = path.with_extension(format!("bin.{}.{seq}.tmp", std::process::id()));
    if std::fs::write(&tmp, b).is_ok() && std::fs::rename(&tmp, &path).is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
}

#[inline]
fn norm_f32(v: f32) -> f32 {
    if v == 0.0 { 0.0 } else { v }
}

#[inline]
fn clean_vec3(v: Vec3) -> Option<Vec3> {
    if v.is_finite() {
        Some(Vec3::new(norm_f32(v.x), norm_f32(v.y), norm_f32(v.z)))
    } else {
        None
    }
}

#[inline]
pub(crate) fn sanitize_size(size: Vec3) -> Vec3 {
    let fix = |v: f32| if v.is_finite() && v > 0.0 { v.max(1e-4) } else { 0.05 };
    Vec3::new(fix(size.x), fix(size.y), fix(size.z))
}

/// Filters non-finite vertices, normalizes `-0.0`, and deduplicates identical points.
pub(crate) fn sanitize_points(pts: &[rp::Vector]) -> Vec<rp::Vector> {
    let mut seen: HashMap<[u32; 3], ()> = HashMap::with_capacity(pts.len());
    let mut out = Vec::with_capacity(pts.len());
    for p in pts {
        if !p.x.is_finite() || !p.y.is_finite() || !p.z.is_finite() {
            continue;
        }
        let x = norm_f32(p.x);
        let y = norm_f32(p.y);
        let z = norm_f32(p.z);
        let key = [x.to_bits(), y.to_bits(), z.to_bits()];
        if seen.insert(key, ()).is_none() {
            out.push(rp::Vector::new(x, y, z));
        }
    }
    out
}

/// Builds a Rapier convex hull safely from arbitrary points:
/// - strips NaN/Inf and duplicate vertices,
/// - catches parry panics on degenerate inputs,
/// - for thin/coplanar point sets (or single triangles), thickens slightly along
///   the plane normal so the exact 2D outline is preserved as a thin 3D hull,
/// - only falls back to a tight AABB cuboid when genuinely 1D-collinear.
/// Returns `None` only when fewer than 3 finite distinct vertices exist.
pub(crate) fn safe_convex_hull(pts: &[rp::Vector]) -> Option<rp::SharedShape> {
    let clean = sanitize_points(pts);
    if clean.len() < 3 {
        return None;
    }
    let mut lo = rp::Vector::splat(f32::INFINITY);
    let mut hi = rp::Vector::splat(f32::NEG_INFINITY);
    for p in &clean {
        lo = rp::Vector::new(lo.x.min(p.x), lo.y.min(p.y), lo.z.min(p.z));
        hi = rp::Vector::new(hi.x.max(p.x), hi.y.max(p.y), hi.z.max(p.z));
    }
    let ext = hi - lo;
    let max_ext = ext.x.max(ext.y).max(ext.z);
    if !max_ext.is_finite() || max_ext <= 1e-7 {
        return None;
    }

    if clean.len() >= 4 {
        if let Ok(Some(shape)) = rustudio_core::crash::recoverable(|| rp::SharedShape::convex_hull(&clean)) {
            return Some(shape);
        }
    }

    // Coplanar / thin / 3-point triangle fallback: find plane normal and extrude by a small epsilon.
    let p0 = clean[0];
    let p1 = clean
        .iter()
        .copied()
        .max_by(|a, b| (*a - p0).length_squared().total_cmp(&(*b - p0).length_squared()))?;
    let e1 = p1 - p0;
    if e1.length_squared() > 1e-12 {
        let mut best_n = rp::Vector::ZERO;
        let mut best_len2 = 0.0f32;
        for &p in &clean {
            let n = e1.cross(p - p0);
            let l2 = n.length_squared();
            if l2 > best_len2 {
                best_len2 = l2;
                best_n = n;
            }
        }
        if best_len2 > 1e-24 {
            let n = best_n / best_len2.sqrt();
            let eps = (max_ext * 1e-3).clamp(1e-4, 0.01);
            let mut thickened = Vec::with_capacity(clean.len() * 2);
            for &p in &clean {
                thickened.push(p + n * eps);
                thickened.push(p - n * eps);
            }
            if let Ok(Some(shape)) = rustudio_core::crash::recoverable(|| rp::SharedShape::convex_hull(&thickened)) {
                return Some(shape);
            }
        }
    }

    // Genuinely 1D-collinear fallback: tight AABB cuboid around the sanitized points.
    let he = rp::Vector::new(
        (ext.x * 0.5).max(1e-3),
        (ext.y * 0.5).max(1e-3),
        (ext.z * 0.5).max(1e-3),
    );
    let center = (lo + hi) * 0.5;
    let cuboid = rp::SharedShape::cuboid(he.x, he.y, he.z);
    if center.length_squared() < 1e-10 {
        Some(cuboid)
    } else {
        Some(rp::SharedShape::compound(vec![(rp::Pose::from_translation(center), cuboid)]))
    }
}

/// Returns true when triangle `(a, b, c)` has finite vertices, non-zero area,
/// and is not numerically collinear (scale-invariant so tiny-scale or high-detail
/// meshes are never over-stripped).
#[inline]
pub(crate) fn is_nondegenerate_tri(a: rp::Vector, b: rp::Vector, c: rp::Vector) -> bool {
    let e1 = b - a;
    let e2 = c - a;
    let l1_sq = e1.length_squared();
    let l2_sq = e2.length_squared();
    let area2 = e1.cross(e2).length_squared();
    area2.is_finite()
        && l1_sq.is_finite()
        && l2_sq.is_finite()
        && area2 > 1e-28
        && area2 > l1_sq * l2_sq * 1e-12
}

/// Sanitizes a slice of triangles (unit box): strips NaN/Inf vertices, normalizes `-0.0`,
/// welds vertices, and removes zero-area / collinear degenerate triangles.
pub(crate) fn sanitize_triangles(tris: &[[Vec3; 3]]) -> Option<(Vec<rp::Vector>, Vec<[u32; 3]>)> {
    let mut index: HashMap<[u32; 3], u32> = HashMap::new();
    let mut verts = Vec::new();
    let mut faces = Vec::with_capacity(tris.len());
    for t in tris.iter() {
        let (Some(a), Some(b), Some(c)) = (clean_vec3(t[0]), clean_vec3(t[1]), clean_vec3(t[2])) else {
            continue;
        };
        if !is_nondegenerate_tri(
            rp::Vector::new(a.x, a.y, a.z),
            rp::Vector::new(b.x, b.y, b.z),
            rp::Vector::new(c.x, c.y, c.z),
        ) {
            continue;
        }
        let mut f = [0u32; 3];
        for (k, p) in [a, b, c].iter().enumerate() {
            let key = [p.x.to_bits(), p.y.to_bits(), p.z.to_bits()];
            f[k] = *index.entry(key).or_insert_with(|| {
                verts.push(rp::Vector::new(p.x, p.y, p.z));
                (verts.len() - 1) as u32
            });
        }
        if f[0] != f[1] && f[1] != f[2] && f[0] != f[2] {
            faces.push(f);
        }
    }
    (!faces.is_empty()).then_some((verts, faces))
}

/// The mesh's sanitized vertices (welded) and non-degenerate triangles in its unit box.
fn mesh_geometry(id: &str) -> Option<(Vec<rp::Vector>, Vec<[u32; 3]>)> {
    let tris = rustudio_core::assets::mesh_triangles(id)?;
    sanitize_triangles(&tris)
}

/// All finite, deduplicated vertices of a mesh in its unit box (even if all triangles are degenerate).
fn mesh_points(id: &str) -> Option<Vec<Vec3>> {
    let tris = rustudio_core::assets::mesh_triangles(id)?;
    let mut seen: HashMap<[u32; 3], ()> = HashMap::new();
    let mut pts = Vec::new();
    for t in tris.iter() {
        for &p in t {
            let Some(p) = clean_vec3(p) else { continue };
            let key = [p.x.to_bits(), p.y.to_bits(), p.z.to_bits()];
            if seen.insert(key, ()).is_none() {
                pts.push(p);
            }
        }
    }
    (pts.len() >= 3).then_some(pts)
}

/// How far (unit box) a mesh's surface may dip under its convex hull and
/// still be one convex piece: Studio's HACD concavity, 1% of the size.
const CONVEX_TOLERANCE: f32 = 0.01;

/// Whether the mesh's surface lies on its own convex hull (to within
/// `CONVEX_TOLERANCE`): its vertices, edge midpoints and face centres. HACD
/// measures concavity on the surface, so such a mesh is one piece in Studio
/// even when it isn't closed. Converted brushes often aren't (the source game's brush
/// hulls drop faces: Map 3's spawn-stair ramp has no lower slope), and
/// V-HACD's flood fill leaks through the hole and leaves most of the solid
/// out (the ramp's lower half was hollow: players walked into its middle).
fn is_convex(verts: &[rp::Vector], faces: &[[u32; 3]], tol: f32) -> bool {
    use rapier3d::parry::transformation::try_convex_hull;
    // (flat or degenerate meshes fail here and go to V-HACD as before)
    let Ok(Ok((hp, hf))) = rustudio_core::crash::recoverable(|| try_convex_hull(verts)) else {
        return false;
    };
    if hf.len() < 4 {
        return false;
    }
    let centre = hp.iter().fold(rp::Vector::ZERO, |a, p| a + *p) / hp.len() as f32;
    let planes: Vec<(rp::Vector, rp::Vector)> = hf
        .iter()
        .filter_map(|f| {
            let [a, b, c] = f.map(|i| hp[i as usize]);
            let n = (b - a).cross(c - a);
            let len = n.length();
            (len > 1e-9).then(|| {
                let n = n / len;
                // Outward, away from the hull's middle.
                (a, if n.dot(a - centre) < 0.0 { -n } else { n })
            })
        })
        .collect();
    if planes.len() < 4 {
        return false;
    }
    // How deep a point lies under the hull's surface.
    let depth = |p: rp::Vector| planes.iter().map(|(a, n)| n.dot(*a - p)).fold(f32::INFINITY, f32::min);
    faces.iter().all(|f| {
        let [a, b, c] = f.map(|i| verts[i as usize]);
        [a, b, c, (a + b) * 0.5, (b + c) * 0.5, (c + a) * 0.5, (a + b + c) / 3.0]
            .into_iter()
            .all(|p| depth(p) <= tol)
    })
}

/// Computes the hulls for a mesh (no caching; runs on a worker).
fn compute(id: &str, fidelity: u32) -> Option<Vec<Vec<Vec3>>> {
    if fidelity == FIDELITY_HULL {
        if let Some(h) = load_cached(id, fidelity) {
            return Some(h);
        }
        let pts = mesh_geometry(id)
            .map(|(v, _)| v.into_iter().map(|p| Vec3::new(p.x, p.y, p.z)).collect::<Vec<_>>())
            .or_else(|| mesh_points(id))?;
        if pts.len() < 3 {
            return None;
        }
        let hulls = vec![pts];
        save_cached(id, fidelity, &hulls);
        return Some(hulls);
    }

    // A convex mesh is its own hull at every fidelity (checked before the
    // disk cache: older cache files hold V-HACD's pieces of these).
    let geometry = mesh_geometry(id);
    let convex_tol = if fidelity == FIDELITY_PRECISE {
        0.005
    } else {
        CONVEX_TOLERANCE
    };
    if let Some((verts, faces)) = &geometry {
        if is_convex(verts, faces, convex_tol) {
            return Some(vec![verts.iter().map(|v| Vec3::new(v.x, v.y, v.z)).collect()]);
        }
    }
    if let Some(h) = load_cached(id, fidelity) {
        return Some(h);
    }
    let Some((verts, faces)) = geometry else {
        // Mesh has no non-degenerate triangles, but may still have >= 3 valid vertices.
        let pts = mesh_points(id)?;
        return Some(vec![pts]);
    };

    // parry's VHACD can panic or produce 0 hulls on thin/open/degenerate meshes.
    // Catch panics and fall back cleanly to the sanitized convex hull when empty.
    let decomposed = rustudio_core::crash::recoverable(|| {
        let decomp = VHACD::decompose(&params(fidelity), &verts, &faces, true);
        decomp
            .compute_exact_convex_hulls(&verts, &faces)
            .into_iter()
            .map(|(pts, _)| {
                pts.iter()
                    .filter_map(|v| clean_vec3(Vec3::new(v.x, v.y, v.z)))
                    .collect::<Vec<_>>()
            })
            .filter(|p| p.len() >= 3)
            .collect::<Vec<_>>()
    });
    let hulls: Vec<Vec<Vec3>> = match decomposed {
        Ok(h) if !h.is_empty() => h,
        Ok(_) => {
            vec![verts.iter().map(|v| Vec3::new(v.x, v.y, v.z)).collect()]
        }
        Err(_) => {
            eprintln!("collision: decomposition of {id} failed; using its convex hull");
            vec![verts.iter().map(|v| Vec3::new(v.x, v.y, v.z)).collect()]
        }
    };
    if hulls.is_empty() {
        return None;
    }
    save_cached(id, fidelity, &hulls);
    Some(hulls)
}

/// What a part's collider can use right now.
pub enum Lookup {
    Ready(Hulls),
    /// Being computed: ask again later.
    Pending,
    /// The mesh isn't available here (or can't be decomposed).
    Unavailable,
}

/// Whether the mesh is currently waiting on asset bytes to arrive (not permanently failed).
pub fn is_missing(id: &str, fidelity: u32) -> bool {
    let s = store();
    let key = (id.to_string(), fidelity);
    let states = s.states.lock().unwrap_or_else(|e| e.into_inner());
    match states.get(&key) {
        Some(State::Missing(first, _)) => first.elapsed() < std::time::Duration::from_secs(30),
        _ => false,
    }
}

/// The convex pieces for a mesh at a fidelity (Hull, Default or Precise),
/// starting the work in the background the first time.
pub fn hulls(id: &str, fidelity: u32) -> Lookup {
    let s = store();
    let key = (id.to_string(), fidelity);
    let now = std::time::Instant::now();
    {
        let mut states = s.states.lock().unwrap_or_else(|e| e.into_inner());
        let prev_first = match states.get(&key) {
            Some(State::Ready(h)) => return Lookup::Ready(h.clone()),
            Some(State::Pending) => return Lookup::Pending,
            Some(State::Failed) => return Lookup::Unavailable,
            Some(State::Missing(_, last))
                if !id.starts_with("rbxtemp://")
                    && last.elapsed() < std::time::Duration::from_millis(500) =>
            {
                return Lookup::Unavailable;
            }
            Some(State::Missing(first, _)) => Some(*first),
            None => None,
        };
        // Hull is cheap: do it here; decompositions go to the workers.
        if fidelity == FIDELITY_HULL {
            let st = match compute(id, fidelity) {
                Some(h) => State::Ready(Arc::new(h)),
                None if rustudio_core::assets::mesh_triangles(id).is_none() => {
                    State::Missing(prev_first.unwrap_or(now), now)
                }
                None => State::Failed,
            };
            states.insert(key, st.clone());
            return match st {
                State::Ready(h) => Lookup::Ready(h),
                _ => Lookup::Unavailable,
            };
        }
        if rustudio_core::assets::mesh_triangles(id).is_none() {
            states.insert(key, State::Missing(prev_first.unwrap_or(now), now));
            return Lookup::Unavailable;
        }
        states.insert(key.clone(), State::Pending);
    }
    s.queue.lock().unwrap_or_else(|e| e.into_inner()).push_back(key);
    s.wake.notify_one();
    Lookup::Pending
}

/// Waits (up to `timeout`) for a pending decomposition: for tests.
#[allow(dead_code)]
pub fn wait_ready(id: &str, fidelity: u32, timeout: std::time::Duration) -> Lookup {
    let start = std::time::Instant::now();
    let mut fetched = false;
    loop {
        match hulls(id, fidelity) {
            Lookup::Pending if start.elapsed() < timeout => {
                std::thread::sleep(std::time::Duration::from_millis(20))
            }
            // The mesh's bytes are not here yet (still downloading): fetch them now rather
            // than taking the box and asking again 500 ms of wall clock later — that made a
            // part change shape on a load-dependent tick (RUSTUDIO_DETERMINISTIC runs,
            // CHAR-NOTES round CHAR-5 §4).
            Lookup::Unavailable if !fetched && rustudio_core::assets::mesh_triangles(id).is_none() => {
                fetched = true;
                let _ = rustudio_core::assets::content_blocking(id);
                if rustudio_core::assets::mesh_triangles(id).is_none() {
                    return Lookup::Unavailable;
                }
                store().states.lock().unwrap_or_else(|e| e.into_inner()).remove(&(id.to_string(), fidelity));
            }
            other => return other,
        }
    }
}

/// A collider shape from unit-box hulls stretched to a part's size.
/// Sanitizes NaN/Inf/duplicate points and handles thin/coplanar hulls cleanly.
pub fn shape_from_hulls(hulls: &[Vec<Vec3>], size: Vec3) -> Option<rp::SharedShape> {
    let size = sanitize_size(size);
    let mut parts = Vec::new();
    for h in hulls {
        let pts: Vec<rp::Vector> = h
            .iter()
            .filter_map(|p| clean_vec3(*p))
            .map(|p| rp::Vector::new(p.x * size.x, p.y * size.y, p.z * size.z))
            .collect();
        if let Some(s) = safe_convex_hull(&pts) {
            parts.push((rp::Pose::IDENTITY, s));
        }
    }
    if parts.is_empty() {
        let all: Vec<rp::Vector> = hulls
            .iter()
            .flat_map(|h| h.iter())
            .filter_map(|p| clean_vec3(*p))
            .map(|p| rp::Vector::new(p.x * size.x, p.y * size.y, p.z * size.z))
            .collect();
        return safe_convex_hull(&all);
    }
    match parts.len() {
        0 => None,
        1 => parts.pop().map(|(_, s)| s),
        _ => Some(rp::SharedShape::compound(parts)),
    }
}

/// Direct sanitized convex hull from a mesh's vertices stretched to `size`.
pub fn hull_shape(id: &str, size: Vec3) -> Option<rp::SharedShape> {
    let size = sanitize_size(size);
    let pts: Vec<rp::Vector> = mesh_points(id)?
        .into_iter()
        .map(|p| rp::Vector::new(p.x * size.x, p.y * size.y, p.z * size.z))
        .collect();
    safe_convex_hull(&pts)
}

/// A convex hull reduced to its extreme points along 50 fixed directions
/// (the 26 of a cube's faces, edges and corners plus 24 between them): the
/// touch shape of a moving non-colliding mesh, which is re-bounded every
/// step. Hulls with few points are returned as they are.
pub fn touch_hull(s: &rp::SharedShape) -> rp::SharedShape {
    let Some(c) = s.as_convex_polyhedron() else { return s.clone() };
    let pts = c.points();
    if pts.len() <= 50 {
        return s.clone();
    }
    let mut dirs: Vec<rp::Vector> = Vec::new();
    for x in -1i32..=1 {
        for y in -1i32..=1 {
            for z in -1i32..=1 {
                if (x, y, z) != (0, 0, 0) {
                    dirs.push(rp::Vector::new(x as f32, y as f32, z as f32));
                }
            }
        }
    }
    for (a, b) in [(1.0f32, 0.5f32), (0.5, 1.0)] {
        for sx in [-1.0f32, 1.0] {
            for sy in [-1.0f32, 1.0] {
                dirs.push(rp::Vector::new(sx * a, sy * b, 0.0));
                dirs.push(rp::Vector::new(0.0, sx * a, sy * b));
                dirs.push(rp::Vector::new(sy * b, 0.0, sx * a));
            }
        }
    }
    let mut keep: Vec<rp::Vector> = Vec::new();
    for d in dirs {
        if let Some(p) = pts.iter().copied().max_by(|a, b| a.dot(d).total_cmp(&b.dot(d))) {
            if !keep.iter().any(|k| (*k - p).length_squared() < 1e-8) {
                keep.push(p);
            }
        }
    }
    safe_convex_hull(&keep).unwrap_or_else(|| s.clone())
}

/// The mesh's own sanitized triangles stretched to a part's size (used for
/// anchored PreciseConvexDecomposition static geometry and as an interim or
/// fallback collider for anchored meshes).
pub fn trimesh(id: &str, size: Vec3) -> Option<rp::SharedShape> {
    use rapier3d::parry::shape::TriMeshFlags;
    let size = sanitize_size(size);
    let (verts, raw_faces) = mesh_geometry(id)?;
    let verts: Vec<rp::Vector> = verts
        .iter()
        .map(|v| rp::Vector::new(v.x * size.x, v.y * size.y, v.z * size.z))
        .collect();
    let faces: Vec<[u32; 3]> = raw_faces
        .into_iter()
        .filter(|f| {
            let a = verts[f[0] as usize];
            let b = verts[f[1] as usize];
            let c = verts[f[2] as usize];
            is_nondegenerate_tri(a, b, c)
        })
        .collect();
    if faces.is_empty() {
        return None;
    }
    let flags = TriMeshFlags::FIX_INTERNAL_EDGES | TriMeshFlags::DELETE_DEGENERATE_TRIANGLES;
    rustudio_core::crash::recoverable(|| {
        rp::SharedShape::trimesh_with_flags(verts.clone(), faces.clone(), flags)
            .or_else(|_| rp::SharedShape::trimesh(verts, faces))
            .ok()
    })
    .ok()
    .flatten()
}

/// An L-shaped prism as OBJ text (our own geometry, for the tests): the
/// L fills x, y in 0..2 except the 1..2 × 1..2 corner, z in 0..1. In the
/// unit box that empty corner is x, y in 0..0.5.
pub fn l_prism_obj() -> String {
    let l = [
        [0.0f32, 0.0],
        [2.0, 0.0],
        [2.0, 1.0],
        [1.0, 1.0],
        [1.0, 2.0],
        [0.0, 2.0],
    ];
    let mut pos: Vec<[f32; 3]> = Vec::new();
    let mut tri = |a: [f32; 3], b: [f32; 3], c: [f32; 3]| pos.extend([a, b, c]);
    // Caps: the L as two rectangles, wound outward.
    for (z, flip) in [(0.0f32, true), (1.0, false)] {
        for quad in [[0usize, 1, 2, 3], [0, 3, 4, 5]] {
            let p = |i: usize| [l[quad[i]][0], l[quad[i]][1], z];
            if flip {
                tri(p(0), p(2), p(1));
                tri(p(0), p(3), p(2));
            } else {
                tri(p(0), p(1), p(2));
                tri(p(0), p(2), p(3));
            }
        }
    }
    for i in 0..6 {
        let (a, b) = (l[i], l[(i + 1) % 6]);
        tri([a[0], a[1], 0.0], [b[0], b[1], 0.0], [b[0], b[1], 1.0]);
        tri([a[0], a[1], 0.0], [b[0], b[1], 1.0], [a[0], a[1], 1.0]);
    }
    let mut obj = String::new();
    for p in &pos {
        obj += &format!("v {} {} {}\n", p[0], p[1], p[2]);
    }
    for i in 0..pos.len() / 3 {
        obj += &format!("f {} {} {}\n", i * 3 + 1, i * 3 + 2, i * 3 + 3);
    }
    obj
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A moving sensor's touch hull: at most 50 points, the same extent
    /// along the axes, and inside the full hull.
    #[test]
    fn touch_hull_keeps_the_extremes_with_few_points() {
        let mut pts = Vec::new();
        let mut s: u32 = 12345;
        for _ in 0..400 {
            let mut r = || { s ^= s << 13; s ^= s >> 17; s ^= s << 5; (s % 10000) as f32 / 10000.0 - 0.5 };
            let v = rp::Vector::new(r(), r(), r());
            pts.push(v.normalize() * 5.5);
        }
        let full = rp::SharedShape::convex_hull(&pts).unwrap();
        let n_full = full.as_convex_polyhedron().unwrap().points().len();
        assert!(n_full > 50, "{n_full}");
        let t = touch_hull(&full);
        let c = t.as_convex_polyhedron().unwrap();
        assert!(c.points().len() <= 50, "{}", c.points().len());
        let ext = |pts: &[rp::Vector], d: rp::Vector| pts.iter().map(|p| p.dot(d)).fold(f32::MIN, f32::max);
        for d in [rp::Vector::X, rp::Vector::NEG_X, rp::Vector::Y, rp::Vector::NEG_Y, rp::Vector::Z, rp::Vector::NEG_Z] {
            assert!((ext(c.points(), d) - ext(&pts, d)).abs() < 1e-4, "extent along {d:?}");
        }
        // A sphere-ish hull loses at most a little volume.
        let v = |s: &rp::SharedShape| s.mass_properties(1.0).mass();
        assert!(v(&t) > 0.8 * v(&full) && v(&t) <= v(&full) + 1e-3, "{} vs {}", v(&t), v(&full));
    }

    #[test]
    fn hull_and_decomposition_of_an_l_shape() {
        let id = "rbxtemp://rustudio/test/l-shape.obj";
        rustudio_core::assets::register_generated(id, l_prism_obj().into_bytes());
        std::env::set_var(
            "RUSTUDIO_CACHE_DIR",
            std::env::temp_dir().join("rustudio-collision-test"),
        );
        let Lookup::Ready(hull) = hulls(id, FIDELITY_HULL) else {
            panic!("hull")
        };
        assert_eq!(hull.len(), 1);
        let Lookup::Ready(dec) =
            wait_ready(id, FIDELITY_PRECISE, std::time::Duration::from_secs(60))
        else {
            panic!("decomposition")
        };
        assert!(
            dec.len() >= 2,
            "an L needs at least two convex pieces, got {}",
            dec.len()
        );
        // The notch (x, y in the empty quarter) is outside every piece.
        let shape = shape_from_hulls(&dec, Vec3::splat(2.0)).unwrap();
        let notch = rp::Vector::new(0.3, 0.3, 0.0); // unit box ×2: in the empty corner, inside the hull
        let inside = shape.contains_local_point(notch);
        assert!(!inside, "decomposition fills the notch");
        let hull_shape = shape_from_hulls(&hull, Vec3::splat(2.0)).unwrap();
        assert!(
            hull_shape.contains_local_point(notch),
            "a hull does fill it"
        );
        // The solid bar under the corner is inside a piece.
        let bar = rp::Vector::new(0.5, -0.5, 0.0);
        assert!(
            shape.contains_local_point(bar),
            "decomposition misses the bar"
        );
    }

    /// Map 3's spawn-stair ramp clip (the source game brush hull H2019 in the live place's
    /// fbx pack_025): a wedge missing its lower slope face. Studio collides
    /// with the whole wedge; V-HACD's flood fill leaked through the hole
    /// and left the lower half hollow.
    #[test]
    fn open_convex_mesh_is_one_solid_piece() {
        let v: [[f32; 3]; 12] = [
            [0.5, -0.5, 0.5], [0.5, -0.5, -0.5], [0.5, -0.437, -0.5], [0.5, -0.058, -0.112],
            [0.5, 0.5, 0.471], [0.5, 0.5, 0.5], [-0.5, -0.5, -0.5], [-0.5, -0.5, 0.5],
            [-0.5, -0.437, -0.5], [-0.5, 0.5, 0.5], [-0.5, 0.5, 0.471], [-0.5, -0.058, -0.112],
        ];
        let f: [[usize; 3]; 18] = [
            [0, 1, 2], [0, 2, 3], [0, 3, 4], [0, 4, 5], [6, 1, 0], [6, 0, 7], [2, 1, 6], [2, 6, 8], [7, 0, 5],
            [7, 5, 9], [10, 9, 5], [10, 5, 4], [11, 10, 4], [11, 4, 3], [9, 10, 11], [9, 11, 8], [9, 8, 6], [9, 6, 7],
        ];
        let mut obj = String::new();
        for p in v {
            obj += &format!("v {} {} {}\n", p[0], p[1], p[2]);
        }
        for t in f {
            obj += &format!("f {} {} {}\n", t[0] + 1, t[1] + 1, t[2] + 1);
        }
        let id = "rbxtemp://rustudio/test/open-ramp.obj";
        rustudio_core::assets::register_generated(id, obj.into_bytes());
        std::env::set_var(
            "RUSTUDIO_CACHE_DIR",
            std::env::temp_dir().join("rustudio-collision-test"),
        );
        let Lookup::Ready(dec) = wait_ready(id, FIDELITY_DEFAULT, std::time::Duration::from_secs(60)) else {
            panic!("decomposition")
        };
        assert_eq!(dec.len(), 1, "a convex brush is one piece");
        // Sized as in the map: 9.6 × 7.68 × 11.04. Inside the ramp, just
        // under the missing slope (z near the low end) and deep inside.
        let size = Vec3::new(9.6, 7.68, 11.04);
        let shape = shape_from_hulls(&dec, size).unwrap();
        for p in [[0.0f32, -0.3, -0.3], [0.3, -0.45, -0.45], [0.0, 0.0, 0.2]] {
            let q = rp::Vector::new(p[0] * size.x, p[1] * size.y, p[2] * size.z);
            assert!(shape.contains_local_point(q), "{p:?} is inside the ramp");
        }
        // Above the slope stays out.
        let above = rp::Vector::new(0.0, 0.2 * size.y, -0.3 * size.z);
        assert!(!shape.contains_local_point(above));
    }

    #[test]
    fn sanitize_strips_nan_inf_and_degenerate_triangles() {
        let tris = vec![
            // Valid triangle
            [Vec3::new(-0.5, -0.5, 0.0), Vec3::new(0.5, -0.5, 0.0), Vec3::new(0.0, 0.5, 0.0)],
            // NaN vertex
            [Vec3::new(f32::NAN, 0.0, 0.0), Vec3::new(1.0, 0.0, 0.0), Vec3::new(0.0, 1.0, 0.0)],
            // Inf vertex
            [Vec3::new(f32::INFINITY, 0.0, 0.0), Vec3::new(1.0, 0.0, 0.0), Vec3::new(0.0, 1.0, 0.0)],
            // Collinear zero-area triangle
            [Vec3::new(0.0, 0.0, 0.0), Vec3::new(0.25, 0.0, 0.0), Vec3::new(0.5, 0.0, 0.0)],
            // Duplicate vertex triangle
            [Vec3::new(0.1, 0.1, 0.0), Vec3::new(0.1, 0.1, 0.0), Vec3::new(0.2, 0.3, 0.0)],
        ];
        let (verts, faces) = sanitize_triangles(&tris).expect("one valid triangle remains");
        assert_eq!(faces.len(), 1);
        assert_eq!(verts.len(), 3);
        assert!(verts.iter().all(|v| v.x.is_finite() && v.y.is_finite() && v.z.is_finite()));
    }

    #[test]
    fn thin_coplanar_and_nan_hull_never_returns_none() {
        // Flat triangle in XY plane plus NaN, Inf, and duplicate points.
        let pts = vec![
            rp::Vector::new(-2.0, -1.0, 0.0),
            rp::Vector::new(2.0, -1.0, -0.0),
            rp::Vector::new(0.0, 2.0, 0.0),
            rp::Vector::new(-2.0, -1.0, 0.0), // duplicate
            rp::Vector::new(f32::NAN, 0.0, 0.0),
            rp::Vector::new(0.0, f32::INFINITY, 0.0),
        ];
        let shape = safe_convex_hull(&pts).expect("thin coplanar triangle must produce a thickened hull");
        // Center of triangle should be inside; far outside corner of its AABB should be outside!
        assert!(shape.contains_local_point(rp::Vector::new(0.0, 0.0, 0.0)));
        assert!(
            !shape.contains_local_point(rp::Vector::new(-1.9, 1.9, 0.0)),
            "thickened triangle hull must preserve triangular silhouette instead of turning into a full AABB"
        );
    }

    #[test]
    fn hollow_room_mesh_has_open_interior_under_precise_and_default() {
        // A hollow cube room with a doorway on +Z: 5 walls (floor, ceiling, -X, +X, -Z).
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
                [0, 2, 1], [0, 3, 2],
                [4, 5, 6], [4, 6, 7],
                [0, 1, 5], [0, 5, 4],
                [3, 7, 6], [3, 6, 2],
                [0, 4, 7], [0, 7, 3],
                [1, 2, 6], [1, 6, 5],
            ];
            for f in faces {
                obj += &format!("f {} {} {}\n", vi + f[0], vi + f[1], vi + f[2]);
            }
            vi += 8;
        };
        add_box(0.0, 0.0, 0.0, 4.0, 0.4, 4.0); // floor
        add_box(0.0, 3.6, 0.0, 4.0, 4.0, 4.0); // ceiling
        add_box(0.0, 0.4, 0.0, 0.4, 3.6, 4.0); // -X wall
        add_box(3.6, 0.4, 0.0, 4.0, 3.6, 4.0); // +X wall
        add_box(0.0, 0.4, 0.0, 4.0, 3.6, 0.4); // -Z back wall

        let id = "rbxtemp://rustudio/import/fbx/hollow_room_test.obj";
        rustudio_core::assets::register_generated(id, obj.into_bytes());
        std::env::set_var(
            "RUSTUDIO_CACHE_DIR",
            std::env::temp_dir().join("rustudio-collision-room-test"),
        );

        let size = Vec3::splat(10.0);
        // Trimesh (anchored Precise)
        let tri = trimesh(id, size).expect("hollow room trimesh");
        let pose = rp::Pose::IDENTITY;
        // Ray from outside doorway (+Z) into room center must NOT hit an invisible wall at z = +5;
        // it should travel all the way through the room and hit the back wall at z ≈ -4.
        let ray_in = rp::Ray::new(rp::Vector::new(0.0, 0.0, 8.0), rp::Vector::NEG_Z);
        let toi = tri
            .cast_ray(&pose, &ray_in, 20.0, true)
            .expect("ray entering doorway should hit back wall");
        assert!(
            toi > 11.0 && toi < 13.0,
            "expected ray to pass doorway (toi ≈ 12.0 to back wall), got {toi}"
        );

        // VHACD decomposition (Default / dynamic Precise)
        let Lookup::Ready(dec) = wait_ready(id, FIDELITY_PRECISE, std::time::Duration::from_secs(60)) else {
            panic!("hollow room decomposition failed");
        };
        let dec_shape = shape_from_hulls(&dec, size).expect("hollow room hull shape");
        assert!(
            !dec_shape.contains_local_point(rp::Vector::ZERO),
            "center of hollow room must be empty under PreciseConvexDecomposition"
        );
        // Solid back wall (local z = -4.5) must be solid.
        assert!(
            dec_shape.contains_local_point(rp::Vector::new(0.0, 0.0, -4.5)),
            "back wall of hollow room must be solid"
        );
    }

    #[test]
    fn tiny_scale_mesh_triangles_are_not_over_stripped() {
        // High-detail unit-box triangles with edge length 0.0005 (area2 ≈ 4.7e-14 < old 1e-12 cutoff)
        // alongside genuinely collinear and NaN triangles.
        let tris = vec![
            [
                Vec3::new(0.0, 0.0, 0.0),
                Vec3::new(0.0005, 0.0, 0.0),
                Vec3::new(0.0, 0.0005, 0.0),
            ],
            [
                Vec3::new(0.0, 0.0, 0.0),
                Vec3::new(0.0005, 0.0, 0.0),
                Vec3::new(0.001, 0.0, 0.0), // collinear
            ],
            [
                Vec3::new(f32::NAN, 0.0, 0.0),
                Vec3::new(0.5, 0.0, 0.0),
                Vec3::new(0.0, 0.5, 0.0),
            ],
        ];
        let (verts, faces) = sanitize_triangles(&tris).expect("small valid triangle must survive");
        assert_eq!(faces.len(), 1);
        assert_eq!(verts.len(), 3);

        // Simulated tiny-scale imported mesh (e.g. scaled to 0.02 studs) with fine triangles.
        let mut obj = String::new();
        let mut vi = 1usize;
        for ix in 0..20 {
            for iy in 0..20 {
                let x0 = ix as f32 * 0.005;
                let y0 = iy as f32 * 0.005;
                let x1 = x0 + 0.005;
                let y1 = y0 + 0.005;
                obj += &format!(
                    "v {x0} {y0} 0.0
v {x1} {y0} 0.0
v {x1} {y1} 0.0
v {x0} {y1} 0.0
"
                );
                obj += &format!("f {} {} {}
f {} {} {}
", vi, vi + 1, vi + 2, vi, vi + 2, vi + 3);
                vi += 4;
            }
        }
        let id = "rbxtemp://rustudio/import/glb/tiny_scale_002_test.obj";
        rustudio_core::assets::register_generated(id, obj.into_bytes());
        let tri = trimesh(id, Vec3::splat(0.02))
            .expect("0.02-scale imported mesh must keep its valid triangles");
        let tm = tri.as_trimesh().expect("trimesh shape");
        assert!(
            tm.num_triangles() >= 400,
            "expected fine triangles to survive at 0.02 scale, got {}",
            tm.num_triangles()
        );
    }

    #[test]
    fn open_tunnel_stays_passable_and_walls_stay_solid_under_precise_and_trimesh() {
        // 4-wall square tunnel open at both -Z and +Z ends.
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
                [0, 2, 1], [0, 3, 2],
                [4, 5, 6], [4, 6, 7],
                [0, 1, 5], [0, 5, 4],
                [3, 7, 6], [3, 6, 2],
                [0, 4, 7], [0, 7, 3],
                [1, 2, 6], [1, 6, 5],
            ];
            for f in faces {
                obj += &format!("f {} {} {}\n", vi + f[0], vi + f[1], vi + f[2]);
            }
            vi += 8;
        };
        add_box(0.0, 0.0, 0.0, 4.0, 0.5, 8.0); // floor
        add_box(0.0, 3.5, 0.0, 4.0, 4.0, 8.0); // ceiling
        add_box(0.0, 0.5, 0.0, 0.5, 3.5, 8.0); // -X wall
        add_box(3.5, 0.5, 0.0, 4.0, 3.5, 8.0); // +X wall

        let id = "rbxtemp://rustudio/import/gltf/open_tunnel_test.obj";
        rustudio_core::assets::register_generated(id, obj.into_bytes());
        let size = Vec3::new(10.0, 10.0, 20.0);
        let pose = rp::Pose::IDENTITY;
        let ray_through = rp::Ray::new(rp::Vector::new(0.0, 0.0, -15.0), rp::Vector::Z);

        // Anchored Precise trimesh: ray flies completely through tunnel.
        let tri = trimesh(id, size).expect("tunnel trimesh");
        assert!(tri.cast_ray(&pose, &ray_through, 40.0, true).is_none());

        // Dynamic Precise VHACD: center stays open and side wall stays solid.
        let Lookup::Ready(dec) = wait_ready(id, FIDELITY_PRECISE, std::time::Duration::from_secs(60))
        else {
            panic!("tunnel decomposition failed");
        };
        let shape = shape_from_hulls(&dec, size).expect("tunnel shape");
        assert!(
            !shape.contains_local_point(rp::Vector::ZERO),
            "open tunnel center must stay passable"
        );
        assert!(
            shape.contains_local_point(rp::Vector::new(-4.5, 0.0, 0.0)),
            "tunnel side wall must remain solid"
        );
    }

    #[test]
    fn rbxtemp_mesh_skips_persistent_disk_cache() {
        let dir = std::env::temp_dir().join("rustudio-rbxtemp-nocache-test");
        let _ = std::fs::remove_dir_all(&dir);
        std::env::set_var("RUSTUDIO_CACHE_DIR", &dir);
        let id = "rbxtemp://rustudio/import/stl/ephemeral_test.obj";
        rustudio_core::assets::register_generated(id, l_prism_obj().into_bytes());
        let Lookup::Ready(_) = hulls(id, FIDELITY_HULL) else {
            panic!("hull");
        };
        assert!(
            !cache_file(id, FIDELITY_HULL).exists(),
            "ephemeral rbxtemp:// meshes must not pollute persistent disk cache"
        );
    }
}

/// Evicts completed V-HACD convex-hull decompositions from the process-wide cache
/// to reclaim RAM on place switch or Android memory pressure.
pub fn clear_cache() {
    let s = store();
    if let Ok(mut states) = s.states.lock() {
        states.retain(|_, v| matches!(v, State::Pending));
        states.shrink_to_fit();
    }
}
