//! A Humanoid's character as one dynamic assembly (checks/humanoid-physics
//! SPEC.md §1, §4.1): in Studio every rig joint of a living character is a
//! kinematic AnimationConstraint / Motor6D, so all its parts are one rigid
//! body (AssemblyRootPart = HumanoidRootPart, AssemblyMass = Σ parts).
//! Here that is one dynamic rapier body with a collider per part: the
//! collidable ones (R15 HumanoidRootPart, UpperTorso, LowerTorso, Head;
//! R6 Torso, Head) collide, the limbs are sensors that still carry their
//! mass. Each frame the colliders are put where the animated pose has the
//! parts, relative to the root — no sweep and no velocity, as Studio
//! teleports them inside the assembly — and the contact solver separates
//! whatever the new pose overlaps (the dance-clip measurements). No rotation
//! lock: Studio's Balancing torque keeps the body upright.
//!
//! The Humanoid controller (crate::humanoid) pushes the body with a force
//! and torque before every 240 Hz world step (`humanoid_forces`).
//!
//! The parts stay out of `Physics::parts` (and in `skip`): the assembly
//! builder never sees them, so a pose written to the document each frame
//! never teleports the body. Their colliders are in `by_collider` (touches,
//! other characters' floor rays).

use super::*;
use crate::humanoid::{Body, Floor, Humanoid, StepIn};
use crate::physics::part_mass;

pub struct HumPart {
    pub part: Ref,
    pub collider: rp::ColliderHandle,
    /// The part's own friction (restored after Freefall).
    friction: f32,
    /// The shape's own offset inside the part (cylinders, off-centre unions).
    offset: rp::Pose,
    /// The part's mass, centre and inertia in the collider's frame. The
    /// collider itself is massless: see `humanoid_rest_mass`.
    mp: rp::MassProperties,
}

/// The controller's per-step half and what it needs between frames.
pub struct HumCtl {
    pub hum: Humanoid,
    pub step: StepIn,
    /// The floor part under the character (the reaction force's target).
    pub floor_part: Option<Ref>,
    /// The HumanoidRootPart (the Humanoid's RootPart, Studio).
    pub hrp: Ref,
    /// The last step's force and torque (diagnostics, tests).
    pub last: crate::humanoid::Force,
    /// The timestep arbiter's level: 1 = a solve every 240 Hz
    /// tick, 2 = every 2nd.
    pub level: u8,
    /// Swimming: the velocity the measured swim law holds (no water
    /// buoyancy in this physics; play_humanoid.rs).
    pub swim: Option<Vec3>,
}

pub struct HumBody {
    pub body: rp::RigidBodyHandle,
    /// The assembly root (the body's frame): the HumanoidRootPart.
    pub root: Ref,
    pub parts: Vec<HumPart>,
    pub ctl: Option<HumCtl>,
    /// Seated: the seat part and, on a moving seat, the weld's joint.
    pub seat: Option<(Ref, Option<rp::ImpulseJointHandle>)>,
    /// Local pose of the character root in the moving seat's body frame (used
    /// by the Studio solver's rigid seat weld).
    pub seat_local: rp::Pose,
    /// Held by an Anchored HumanoidRootPart (`anchor_humanoid`).
    anchored: bool,
    /// The root's pose and velocities after the last world tick (a level-2
    /// assembly moves on every 2nd tick only: `MidSolve`), kept so that a
    /// teleport or a velocity write shows at once. None = the body as it is.
    shown: Option<(Xform, Vec3, Vec3)>,
    /// The assembly's level (ticks per solve, assembly byte) and the
    /// ticks left before it may rise (`ARB_DEBOUNCE`).
    lvl: u8,
    debounce: i32,
    /// This tick the level rose: see `humanoid_forces`.
    rose: bool,
    /// Between two level-2 solves (`MidSolve`): the pose and velocities to
    /// keep through the tick.
    hold: Option<(rp::Pose, Vec3, Vec3)>,
    /// The 240 Hz ticks the solve of this tick covers (0 between solves).
    span: u8,
    /// Linear and angular velocity the solve in progress began with (the
    /// restitution's reference) and the contacts that pushed during it.
    ref_v: Option<(Vec3, Vec3)>,
    hits: Vec<Hit>,
    /// Each touching pair's normal impulse in the last solve that had it
    /// (`CONTACT_KEEP`), by (own collider, other collider).
    lambda: HashMap<(rp::ColliderHandle, rp::ColliderHandle), f32>,
    /// What the body was built from (`humanoid_sig`): a part resized, given
    /// its mesh or another density since means it is built again.
    sig: u64,
    /// The centre of mass and orientation the solve in progress began with
    /// (the solver body's /, read after the solve by Studio).
    solve0: Option<(Vec3, glam::Quat)>,
    /// The body's own timestep requests from its last solve (`body_arbiter`):
    /// slot 0, the bounding box's, and slot 6, the position correction's
    /// (0 = none yet).
    arb: [u8; 2],
}

/// World ticks a loose floor keeps the character's level after the character's last
/// floor reaction reached it (more than a level-4 solve's span; `Hums::floor_levels`).
const FLOOR_LEVEL_KEEP: u64 = 8;

/// The timestep arbiter's position-correction request (Studio, slot 6,
/// from the factors Studio writes after each solve, Studio):
/// a solve whose motion was more than DFIntSimArbiterPositionCorrection
/// FactorThresholdThou / 1000 (live 300: StudioAppSettings) correction asks
/// for level 1.
pub const ARB_POSITION_CORRECTION: f32 = 0.3;
/// SimPositionalCorrectionScaleThou / 1000 (50): the length (and angle)
/// added to the solve's motion in the factor's denominators.
pub const ARB_CORRECTION_SCALE: f32 = 0.05;
/// SimArbiterCFLLengthScaleThou / 1000 (5000).
pub const ARB_CFL_LENGTH: f32 = 5.0;
/// TimestepArbiterBoundingBoxIntersectionThresholdThou1 / 2 (500, 250).
pub const ARB_BOX_FOUR: f32 = 0.5;
pub const ARB_BOX_TWO: f32 = 0.25;

/// Whose simulation a collider belongs to, where the two meet (SetNetworkOwner).
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum OwnRole {
    /// The player's character: its client simulates it.
    Client,
    /// A character a script kept on the server (SetNetworkOwner(nil)).
    Server,
    /// The stand-in the server's bodies touch for the player's character.
    GhostOfClient,
    /// The stand-in the player's character touches for a server body.
    GhostOfServer,
}

/// A body's stand-in on the other side of the ownership boundary: a
/// kinematic copy of its colliding shapes that follows it.
pub struct Ghost {
    body: rp::RigidBodyHandle,
    /// (the original's collider, the copy).
    colliders: Vec<(rp::ColliderHandle, rp::ColliderHandle)>,
    role: OwnRole,
}

/// Studio leaves a penetration of up to 0.05 studs alone and takes what is
/// beyond it away within a frame, without giving the body speed. Measured in
/// Studio 0.747: a free block put 0.5 (0.1, 0.4) studs into an anchored floor
/// is at −0.0628 (−0.0500, −0.0501) after the first frame and stays at
/// −0.0500. Inside the band a contact only stops the approach: a block put
/// 0.02 (0.04) in with 0.5 studs/s downward stays there, sinking at 0.0033
/// studs/s (the solver's compliance, CollisionVelStageMinComplianceE7 =
/// 10010: 0.001 of the 3.27 studs/s a 60 Hz step of gravity asks the contact
/// to take; not ported). A character whose animated head is 0.4845
/// (0.7845) into a wall is out by 0.4048 (0.6593) after the frame's two
/// solves, i.e. each solve takes about 0.7 of the excess (probe T8). (Tick
/// by tick, ticks/README.md, one solve takes 0.0315 of a 0.0353 excess:
/// the position stage's row keeps PrimalCollisionPenetrationResolution
/// Damping / 100 = 0.1 of slop + separation, Studio. With 0.9 here
/// the wall lanes of tools/fidelity lose 5 points: open, PROGRESS.md.)
pub const ALLOWED_PENETRATION: f32 = 0.05;
pub const DEPENETRATION_PER_SOLVE: f32 = 0.7;
/// The same numbers in Studio's contact rows (CollisionConnector vtable
/// Studio slot 10, Studio, the LDL-PGS solver's): the position
/// term is −cfg[] × (slop + separation), cfg[] = 0.7 and the slop
/// = clamp((|g| + 0.1) × cfg[] / |ω|², cfg[],
/// cfg[]) = clamp((g + 0.1) × 0.05 / ω², 1e-4, 0.05), ω the faster
/// body's spin; the solver configuration's defaults are set in Studio.
pub const SLOP_MIN: f32 = 1.0e-4;
pub const SLOP_SPIN: f32 = 0.05;
pub const SLOP_GRAVITY_ADD: f32 = 0.1;
/// Restitution in that row: its velocity term is e × vₙ(reference) + vₙ, the
/// reference being the bodies' velocity the step began with, counted only
/// when it closes at cfg[] = 1 stud/s or more — on every step, not
/// only when the contact is new. e = Σ elasticity·weight / Σ weight
/// (Studio, written to the connector by Studio). The two
/// velocities are the body state's two sets (loader Studio: =
/// v + dt·F/m, = v). Measured on a free block (Studio 0.747): falling
/// into the floor at 9.81 it leaves at 4.89, at 4.92 at 2.45; arriving at
/// 0.82 it stops. A character pressed into a wall by a level-2 solve's
/// push arrives at more than 1 stud/s after every flight, so its bouncing
/// goes on in bursts (T19; Studio's own runs differ from each other).
pub const RESTITUTION_MIN_SPEED: f32 = 1.0;
/// How far apart two shapes may come before a contact between them forgets
/// its impulse and counts as new again. Bracketed by measurement, the
/// connector's own rule not read: a character 0.02 studs off the block it
/// bounced from did not bounce on return (T10), a block 0.057 above the
/// floor it bounced from did (in at 9.81, out at 4.89, in at 4.92, out at
/// 2.45). 0.05 is the solver configuration's cfg[].
pub const CONTACT_KEEP: f32 = 0.05;

/// A collider's friction and elasticity weights, kept in its user data
/// (0 = the default 1).
pub(super) fn weights_data(friction_weight: f32, elasticity_weight: f32) -> u128 {
    (friction_weight.to_bits() as u128) << 32 | elasticity_weight.to_bits() as u128
}

pub(super) fn weights_of(c: &rp::Collider) -> (f32, f32) {
    let d = c.user_data;
    if d == 0 {
        (1.0, 1.0)
    } else {
        (f32::from_bits((d >> 32) as u32), f32::from_bits(d as u32))
    }
}

/// Studio's contact material of two parts: friction and
/// elasticity, each the weighted mean of the two parts' values.
fn contact_material(a: &rp::Collider, b: &rp::Collider) -> (f32, f32) {
    let ((fa, ea), (fb, eb)) = (weights_of(a), weights_of(b));
    let mix = |x: f32, wx: f32, y: f32, wy: f32| if wx + wy > 1.0e-6 { (x * wx + y * wy) / (wx + wy) } else { 0.0 };
    (mix(a.friction(), fa, b.friction(), fb), mix(a.restitution(), ea, b.restitution(), eb))
}

/// A contact that pushed on a character during its current solve.
#[derive(Clone, Copy)]
struct Hit {
    /// The character's collider and the other one.
    own: rp::ColliderHandle,
    other: rp::ColliderHandle,
    /// Unit normal toward the character, and the point (world).
    n: Vec3,
    p: Vec3,
}

/// Contact filtering across the ownership boundary (see `set_ownership_split`),
/// and the allowed penetration of a character's contacts.
pub(super) struct OwnerHooks<'a>(
    pub &'a HashMap<rp::ColliderHandle, OwnRole>,
    pub f32,
    pub &'a MidSolve,
    /// The client's own bodies' stand-ins and the parts the client took away
    /// (physics_client_link.rs).
    pub &'a super::client_link::Link,
    pub &'a rustc_hash::FxHashMap<rp::ColliderHandle, Ref>,
);

/// Characters between two solves of the timestep arbiter's level 2. Studio
/// solves such an assembly on every 2nd 240 Hz tick, over 2h (Studio
/// with dt = level × h; the body states are loaded once per solve by
/// Studio: velocity + dt·F/m, and the velocity the solve began with).
/// On the tick in between the assembly is not in the solver: it neither
/// moves nor feels a contact. What it touches is solved with it, at its
/// rate. Measured (T10, a character pushing a loose 151-mass block): the
/// pair gains 0.3250 studs/s a frame while the push is at its limit, which
/// is two solves' pushes of m × 839 × 2h against one frame of the block's
/// friction, shared by both masses; a block solved on the ticks in between
/// as well, against a character it cannot move, would get its friction
/// loss back for nothing (rustudio did: 0.395 a frame). Here the world
/// steps every tick, so on the tick in between the character's contacts
/// are simply not solved: the other body goes on alone for that tick.
#[derive(Default)]
pub struct MidSolve {
    /// The colliders of those characters.
    colliders: HashSet<rp::ColliderHandle>,
    /// RUSTUDIO_SOLVER=studio (CHAR-3, T11): the other side's stand-ins touch this tick.
    /// The network interpolator writes a remote assembly's pose once a frame, after the
    /// frame's ticks (Studio → world vtbl[1] → …
    /// Studio, STEP §7a), and setPV is a property wake (SLEEP §7.2); the copy is a
    /// non-sim record at rest otherwise. Measured (Lab B, probes/studio/runs-T11B): the
    /// client's NPC copy reads its replicated pose before and after every frame's ticks,
    /// and the character pressed into it ends every frame at vz −9…−11 while moving
    /// 0.01–0.05 a frame — one tick stopped, then three of the Humanoid's capped push
    /// (3 × 839 h = 10.5); an anchored wall stops it every tick (−0.003). So the pair's
    /// contact is solved on the first tick of a frame only. Always true under rapier.
    pub remote_awake: bool,
}

impl rp::PhysicsHooks for OwnerHooks<'_> {
    fn filter_contact_pair(&self, c: &rp::PairFilterContext) -> Option<rp::SolverFlags> {
        use OwnRole::*;
        if let Some(f) = self.3.filter(c, self.4) {
            return f;
        }
        let (a, b) = (self.0.get(&c.collider1).copied(), self.0.get(&c.collider2).copied());
        match (a, b) {
            // Each side meets the other's stand-in, never the body itself.
            (Some(Client), Some(Server)) | (Some(Server), Some(Client)) => None,
            // (RUSTUDIO_SOLVER=studio: only on the tick the stand-in was written, see
            // `MidSolve::remote_awake`.)
            (Some(Client), Some(GhostOfServer)) | (Some(GhostOfServer), Some(Client)) | (Some(Server), Some(GhostOfClient)) | (Some(GhostOfClient), Some(Server)) => {
                self.2.remote_awake.then_some(rp::SolverFlags::COMPUTE_RIGID_IMPULSES)
            }
            (Some(GhostOfClient | GhostOfServer), _) | (_, Some(GhostOfClient | GhostOfServer)) => None,
            _ => Some(rp::SolverFlags::COMPUTE_RIGID_IMPULSES),
        }
    }

    /// (character colliders only: ActiveHooks::MODIFY_SOLVER_CONTACTS) The
    /// solver's position correction sees only the penetration beyond the
    /// allowed band; inside it the contact just stops approach.
    fn modify_solver_contacts(&self, c: &mut rp::ContactModificationContext) {
        let material = match (c.colliders.get(c.collider1), c.colliders.get(c.collider2)) {
            (Some(a), Some(b)) => Some(contact_material(a, b)),
            _ => None,
        };
        // The slop of this pair: smaller when one of the bodies spins fast.
        let spin2 = [c.rigid_body1, c.rigid_body2]
            .into_iter()
            .flatten()
            .filter_map(|h| c.bodies.get(h))
            .map(|b| gv(b.angvel()).length_squared())
            .fold(0.0, f32::max);
        let g = self.1; // (Workspace.Gravity)
        let slop = if spin2 > 0.0 {
            ((g + SLOP_GRAVITY_ADD) * SLOP_SPIN / spin2).clamp(SLOP_MIN, ALLOWED_PENETRATION)
        } else {
            ALLOWED_PENETRATION
        };
        // (`MidSolve`: between its solves a character has no contacts)
        let mid = &self.2;
        let idle = mid.colliders.contains(&c.collider1) || mid.colliders.contains(&c.collider2);
        if let Some(m) = c.rigid_mut() {
            if idle {
                m.solver_contacts.clear();
                return;
            }
            // Studio's rows have no separation term in their velocity part:
            // a contact acts once the shapes touch, not while they still
            // close on each other (a block at rest sits g·h² = 0.0034 inside
            // the floor: one tick of fall, then stopped). rapier's
            // speculative points (separation > 0) are left out.
            m.solver_contacts.retain(|sc| sc.dist <= 0.0);
            for sc in m.solver_contacts.iter_mut() {
                if sc.dist < 0.0 {
                    sc.dist = (sc.dist + slop).min(0.0);
                }
            }
            if let Some((friction, _)) = material {
                *m.friction = friction;
            }
            // (the bounce is `humanoid_restitution`'s: Studio's rule, not
            // rapier's new-contacts-only one)
            *m.restitution = 0.0;
        }
    }
}

#[derive(Default)]
pub struct Hums {
    force_models: Vec<Ref>,
    pub by_model: HashMap<Ref, HumBody>,
    /// Part → its character model.
    pub of_part: HashMap<Ref, Ref>,
    /// Force / torque this step from force-type movers (VectorForce,
    /// BodyForce, BodyThrust, Torque) by body: Studio's accumulator reads them.
    pub fext: HashMap<rp::RigidBodyHandle, (Vec3, Vec3)>,
    /// See `MidSolve`.
    pub(super) mid: MidSolve,
    /// RUSTUDIO_SOLVER=studio: loose floors under a character, with the world tick its
    /// floor reaction last reached them (`humanoid_forces`: their slot-3 request is the
    /// character's level meanwhile).
    pub(super) floor_levels: HashMap<rp::RigidBodyHandle, u64>,
    /// Movers the owning client made on its character (only the client
    /// document has them; Place A's LinearVelocity / AlignOrientation), by client
    /// instance, their part mapped to the server's.
    pub(super) foreign: HashMap<Ref, Mover>,
    /// Client-created constraints solved as rows by the Studio solver, in document order.
    pub(super) foreign_descs: Vec<(Ref, crate::solver::joints::instance::Desc)>,
    /// The force-based movers' client-only attachments: (server part, CFrame in it).
    pub(super) foreign_att: HashMap<Ref, (Ref, Xform)>,
    /// Movers of client-owned assemblies whose values came from the client document
    /// (`set_owned_movers`): under RUSTUDIO_SOLVER=studio they push through
    /// `apply_movers` (the solver's force item is built from the server's copy).
    pub(super) owned_movers: HashSet<Ref>,
    /// RUSTUDIO_SOLVER=studio: those movers' connector descriptions read from the client
    /// document (the owner's DataModel drives the connector, T13 / movement-nova), and
    /// the client part → server part map `studio_desc` resolves their attachments with.
    pub(super) owned_descs: HashMap<Ref, crate::solver::joints::instance::Desc>,
    /// Joint constraints (HingeConstraint, CylindricalConstraint, etc.) on a client-owned
    /// mechanism that a LocalScript (e.g. A-Chassis) has edited on the client document.
    pub(super) client_driven_joints: HashSet<Ref>,
    /// Last seen client-document values of `JOINT_CLIENT_PROPS` per server joint Ref,
    /// so server-side `apply_vehicle_seats` writes are never misclassified as client edits.
    pub(super) last_client_joint_props: HashMap<Ref, Vec<Option<rbx_dom_weak::types::Variant>>>,
    /// Rapier joint data built from the client document for `client_driven_joints`.
    pub(super) owned_rapier_joints: HashMap<Ref, (rp::GenericJoint, rp::RigidBodyHandle, rp::RigidBodyHandle, Vec<f32>)>,
    pub(super) desc_remap: HashMap<Ref, Ref>,
    /// The ownership boundary (`set_ownership_split`): each collider's side,
    /// and the stand-ins by the body they copy.
    pub(super) roles: HashMap<rp::ColliderHandle, OwnRole>,
    pub(super) ghosts: HashMap<rp::RigidBodyHandle, Ghost>,
    /// The coming world tick is the first of a frame (physics.rs `step`): the
    /// network interpolator's once-per-frame write (STEP §7) is due.
    pub(super) frame_start: bool,
    /// RUSTUDIO_SOLVER=studio: each copied body's frame-start states (world tick, pose,
    /// v, ω), oldest first; a stand-in is written from the one `repl_delay` old.
    pub(super) history: HashMap<rp::RigidBodyHandle, std::collections::VecDeque<(u64, rp::Pose, Vec3, Vec3)>>,
    /// RUSTUDIO_SOLVER=studio, `RUSTUDIO_REPL=interp` (default): the receiving side's
    /// interpolation buffer of each copied body (`Repl`).
    pub(super) repl: HashMap<rp::RigidBodyHandle, Repl>,
    /// Cached Workspace.FluidForces == Experimental (`sync_fluid_forces`).
    pub(super) fluid_forces_enabled: bool,
    /// Cached Workspace.AirDensity (studs/mass density; default 0.0012 when unset).
    pub(super) air_density: f32,
    /// Cached Workspace.GlobalWind (studs/s).
    pub(super) global_wind: Vec3,
    /// Dynamic non-humanoid parts with BasePart.EnableFluidForces == true (`sync_fluid_forces`).
    pub(super) fluid_parts: HashSet<Ref>,
}

impl Hums {
    /// A new world (`Physics::reconcile`): the characters' bodies are built
    /// again by their owners, and what is kept by body or collider handle
    /// (forces, floors, stand-ins, replication buffers) was the old world's.
    pub(super) fn new_world(&mut self) {
        self.force_models.clear();
        self.by_model.clear();
        self.of_part.clear();
        self.fext.clear();
        self.mid = MidSolve::default();
        self.floor_levels.clear();
        self.roles.clear();
        self.ghosts.clear();
        self.history.clear();
        self.repl.clear();
        self.fluid_parts.clear();
        self.client_driven_joints.clear();
        self.last_client_joint_props.clear();
        self.owned_rapier_joints.clear();
    }
}

/// One replicated state of an assembly: the sender's stamp (its clock, s), pose, v, ω.
#[derive(Clone, Copy)]
pub(super) struct Sample {
    t: f64,
    pose: rp::Pose,
    v: Vec3,
    w: Vec3,
}

/// The receiver's per-primitive interpolation state (prim, ctor Studio), with
/// the sender and the wire in front of it. Read (Windows 0.744), CHAR-NOTES round CHAR-5:
/// * a packet's sample goes in Studio (clock offset, `offset`) and
///   Studio (`interval`, the ring of ≤ 10 samples, the trim);
/// * once a frame the interpolator Studio
///   takes the target time Studio, the sample index Studio and the
///   pose Studio (Hermite Studio, velocity Studio) and writes
///   it with Primitive::setPV Studio.
/// **Fitted** (the network, not in the binary): the sender's period and the wire's transit
/// (`repl_net`), to Lab B's server copy (`probes/studio/runs-T11B/r1`).
pub(super) struct Repl {
    wire: std::collections::VecDeque<(f64, Sample)>,
    buf: std::collections::VecDeque<Sample>,
    /// The record before the first sample (buffer: the copy's PV when the first
    /// sample came, at that frame's target time; Studio tail, count == 1).
    first: Option<Sample>,
    /// I: mean stamp gap (f32, 0.1 at construction).
    interval: f32,
    /// I: mean (arrival − stamp), 0 until the first packet.
    offset: f64,
    /// buffer /: the last frame's time and target time.
    prev_now: f64,
    prev_target: f64,
    /// The pose / v / ω written last (buffer.., held while the target does not move).
    out: Option<(rp::Pose, Vec3, Vec3)>,
    frames: u64,
    /// (index, alpha, gap) of the last interpolation (RUSTUDIO_REPL_DEBUG).
    dbg: (usize, f32, f32),
}

impl Default for Repl {
    fn default() -> Self {
        Repl {
            wire: Default::default(),
            buf: Default::default(),
            first: None,
            interval: 0.1, // Studio: param_1[4] = 0x3dcccccd
            offset: 0.0,
            prev_now: 0.0,
            prev_target: 0.0,
            out: None,
            frames: 0,
            dbg: (0, 0.0, 0.0),
        }
    }
}

/// `RUSTUDIO_REPL`: `interp` (default: `Repl`), anything else: CHAR-4's fixed delay
/// (`RUSTUDIO_REPL_DELAY`, default 0 = the owner's frame-start state every frame).
pub(super) fn repl_mode() -> &'static str {
    static M: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    M.get_or_init(|| std::env::var("RUSTUDIO_REPL").unwrap_or_else(|_| "interp".into()))
}

/// The network in front of the interpolator: (send period, transit) in seconds, for the
/// server's copy of a client-owned body (`to_server`) or the client's copy of a
/// server-owned one. **Fitted** (the binary does not fix the network) to the T11 rows of
/// the full contact place (CHAR-NOTES round CHAR-5 §1): a sample every frame, no transit
/// either way, passes all six; any transit (0.0167 s one way or the other, 0.05, 0.21) fails
/// T11_push's root speed. Lab B's server copy trails its owner by 0.38 → 0.30 s, which the
/// read structure reproduces only with a 0.21 s transit (`0.0333,0.2083,0`, 1 of 6 rows):
/// the two recordings are not reconciled. `RUSTUDIO_REPL_NET=period,to_server,to_client`.
fn repl_net(to_server: bool) -> (f64, f64) {
    static N: std::sync::OnceLock<(f64, f64, f64)> = std::sync::OnceLock::new();
    let n = *N.get_or_init(|| {
        std::env::var("RUSTUDIO_REPL_NET")
            .ok()
            .and_then(|v| {
                let mut it = v.split(',').map(|x| x.trim().parse::<f64>().ok());
                Some((it.next()??, it.next()??, it.next()??))
            })
            .unwrap_or((1.0 / 60.0, 0.0, 0.0))
    });
    (n.0, if to_server { n.1 } else { n.2 })
}

impl Repl {
    // Live constants (Windows 0.744; StudioAppSettings of in a hidden Studio for the D-flags).
    /// DFIntTargetTimeDelayFacctorTenths (default 10 at Studio, live 20) / 10.0.
    const K: f32 = 2.0;
    /// DFIntInterpolationAwareTargetTimeLerpHundredth 13 / 100.0.
    const LERP: f32 = 0.13;
    /// DFIntMaxAverageFrameDelayExceedFactor 3.
    const EXCEED: f32 = 3.0;
    /// DFIntInterpolationMaxDelayMSec 500 / 1000.0.
    const MAX_GAP: f32 = 0.5;
    /// The ring's capacity (Studio = 10) and NumFramesToKeepAfterInterpolation (1).
    const CAP: usize = 10;
    const KEEP: usize = 1;

    /// Studio (InterpolationAwareTargetTime on): the time the copy is shown at.
    fn target(&self, now: f64) -> f64 {
        let iv = self.interval as f64;
        let lag = if iv >= 1e-6 { (Self::K * self.interval) as f64 } else { 0.0 };
        let raw = now - self.offset - lag;
        if self.prev_target != 0.0 && self.prev_now != 0.0 {
            let a = Self::LERP as f64;
            let t = (((now - self.prev_now) as f32) as f64 + self.prev_target) * (1.0 - a) + a * raw;
            if let Some(n) = self.buf.back() {
                if t > n.t {
                    return n.t;
                }
            }
            if self.prev_target <= t {
                return t;
            }
            return self.prev_target;
        }
        raw
    }

    /// Studio: the first sample whose stamp is not before `t` (len when none).
    fn index(&self, t: f64) -> usize {
        self.buf.iter().position(|s| !(s.t < t)).unwrap_or(self.buf.len())
    }

    /// One frame: send the owner's state, take what arrived, write the copy's state.
    /// `owner` is the owner's frame-start state, `shown` the copy's current one.
    fn frame(&mut self, now: f64, to_server: bool, owner: (rp::Pose, Vec3, Vec3), shown: (rp::Pose, Vec3, Vec3)) -> Option<(rp::Pose, Vec3, Vec3)> {
        self.frame_net(now, repl_net(to_server), owner, shown)
    }

    /// `frame` with the network given: (send period, transit) in seconds.
    fn frame_net(&mut self, now: f64, net: (f64, f64), owner: (rp::Pose, Vec3, Vec3), shown: (rp::Pose, Vec3, Vec3)) -> Option<(rp::Pose, Vec3, Vec3)> {
        let (period, transit) = net;
        let every = ((period * 60.0).round() as u64).max(1);
        if self.frames % every == 0 {
            self.wire.push_back((now + transit, Sample { t: now, pose: owner.0, v: owner.1, w: owner.2 }));
        }
        self.frames += 1;
        while self.wire.front().is_some_and(|(at, _)| *at <= now + 1e-9) {
            let (_, s) = self.wire.pop_front().unwrap();
            // Studio: offset = first (arrival − stamp), then += 0.1·(new − offset).
            let o = now - s.t;
            self.offset = if self.offset != 0.0 { (o - self.offset) * 0.1 + self.offset } else { o };
            // Studio: a sample later than the newest feeds the mean gap.
            if let Some(n) = self.buf.back() {
                let gap = s.t - n.t;
                if gap < 0.0 {
                    continue;
                }
                if gap <= 1e-6 {
                    *self.buf.back_mut().unwrap() = Sample { t: n.t, ..s };
                    continue;
                }
                self.interval = (gap as f32).min(Self::MAX_GAP) * 0.1 + self.interval * 0.9;
            }
            if self.buf.len() == Self::CAP {
                self.buf.pop_front();
            }
            // Samples more than KEEP before the last target time go.
            let mut i = self.index(self.prev_target);
            while i > Self::KEEP && !self.buf.is_empty() {
                self.buf.pop_front();
                i -= 1;
            }
            self.buf.push_back(s);
            if self.buf.len() == 1 {
                self.prev_target = self.target(now);
                self.first = Some(Sample { t: self.prev_target, pose: shown.0, v: shown.1, w: shown.2 });
            }
        }
        if self.buf.is_empty() {
            return None;
        }
        let t = self.target(now);
        let newest = *self.buf.back().unwrap();
        // Studio: past the newest sample the newest is held; a target that did not
        // move keeps the last output (InterpolationAwareTargetTime).
        let res = if t >= newest.t {
            (newest.pose, newest.v, newest.w)
        } else if t == self.prev_target && self.out.is_some() {
            self.out.unwrap()
        } else {
            let i = self.index(t);
            let mut p = if i == 0 { self.first.unwrap_or(newest) } else { self.buf[i - 1] };
            let mut n = self.buf[i];
            let mut g = (n.t - p.t) as f32;
            // Studio: a gap over 3 mean gaps restarts from one frame back, at rest.
            if self.interval * Self::EXCEED < g {
                p.t = t - 0.0166;
                p.v = Vec3::ZERO;
                p.w = Vec3::ZERO;
                n.v = Vec3::ZERO;
                n.w = Vec3::ZERO;
                g = (n.t - p.t) as f32;
                if i == 0 {
                    self.first = Some(p);
                } else {
                    self.buf[i - 1] = p;
                }
                self.buf[i] = n;
            }
            let a = if g > 1e-6 { ((t - p.t) / g as f64) as f32 } else { 1.0 };
            self.dbg = (i, a, g);
            let (a2, a3) = (a * a, a * a * a);
            let h00 = 2.0 * a3 - 3.0 * a2 + 1.0;
            let h01 = 3.0 * a2 - 2.0 * a3;
            let h10 = a3 - 2.0 * a2 + a;
            let h11 = a3 - a2;
            // Studio: cubic Hermite of the positions with the sample velocities as
            // tangents (× the gap); the rotation here is a slerp by h01 (Studio's own
            // rotation blend through the angular velocities is not ported: the copies T11
            // compares do not turn).
            let pt = gv(p.pose.translation);
            let nt = gv(n.pose.translation);
            let pos = pt * h00 + nt * h01 + (p.v * h10 + n.v * h11) * g;
            let mut pose = n.pose;
            pose.translation = rv(pos);
            pose.rotation = p.pose.rotation.slerp(n.pose.rotation, h01);
            // Studio: v = v_n·s + v_p·(1 − s), s = 3a² − 2a³ (the samples' own
            // velocities, not a pose difference).
            let v = n.v * h01 + p.v * h00;
            let w = n.w * h01 + p.w * h00;
            // Studio: samples before i − 1 go.
            for _ in 0..i.saturating_sub(1) {
                self.buf.pop_front();
            }
            (pose, v, w)
        };
        self.prev_now = now;
        self.prev_target = t;
        self.out = Some(res);
        Some(res)
    }
}

/// The client's copy of a part the server took over (lane DEATH, CHAR-NOTES round DEATH): a
/// dead character's loose parts are the server's from the frame its Humanoid dies there
/// (Studio Play, probe T14srv_parts: GetNetworkOwner nil for every part, the client's
/// ReceiveAge 0 for ~0.1 s, then ~0.08), and from then on the client only shows the
/// server's copy through the receiver's interpolation buffer (`Repl`, STEP §7b): its view
/// freezes for ~0.2 s and then trails the server by 0.18–0.20 s in all three recordings.
/// **Fitted** (the binary does not fix the network): `RUSTUDIO_REPL_NET_HANDOVER=period,transit`,
/// default 1/15 s and 0.03 s, fitted to the three recordings' Head / LowerTorso / LeftUpperArm
/// heights (`target/death/fitdead.py`: 0.10 stud rms; CHAR-5's `RUSTUDIO_REPL_NET` stream,
/// a sample every frame and no transit, gives 0.61 here). The two fits are of the same
/// server → client stream and are not reconciled.
#[derive(Default)]
pub struct Handover {
    repl: Repl,
}

fn handover_net() -> (f64, f64) {
    static N: std::sync::OnceLock<(f64, f64)> = std::sync::OnceLock::new();
    *N.get_or_init(|| {
        std::env::var("RUSTUDIO_REPL_NET_HANDOVER")
            .ok()
            .and_then(|v| {
                let mut it = v.split(',').map(|x| x.trim().parse::<f64>().ok());
                Some((it.next()??, it.next()??))
            })
            .unwrap_or((1.0 / 15.0, 0.03))
    })
}

impl Handover {
    /// One frame at game time `now`: the server's state of the part (CFrame, v, ω) goes on
    /// the wire, the client's copy (now at `shown`) gets the buffer's pose, if any yet.
    pub fn frame(&mut self, now: f64, owner: (Xform, Vec3, Vec3), shown: Xform) -> Option<Xform> {
        let o = (pose(&owner.0), owner.1, owner.2);
        let sh = (pose(&shown), owner.1, owner.2);
        self.repl.frame_net(now, handover_net(), o, sh).map(|(p, _, _)| xform(&p))
    }
}

/// CHAR-4's replication delay (`RUSTUDIO_REPL` other than `interp`): the stand-in is the owner's
/// frame-start state `RUSTUDIO_REPL_DELAY=server,client` seconds old (default 0 0). Superseded
/// by `Repl` (the buffer as read, STEP §7b); kept for comparison.
fn repl_delay(role: OwnRole) -> f32 {
    static D: std::sync::OnceLock<(f32, f32)> = std::sync::OnceLock::new();
    let d = *D.get_or_init(|| {
        std::env::var("RUSTUDIO_REPL_DELAY")
            .ok()
            .and_then(|v| {
                let mut it = v.split(',').map(|x| x.trim().parse::<f32>().ok());
                Some((it.next()??, it.next()??))
            })
            .unwrap_or((0.0, 0.0))
    });
    if role == OwnRole::GhostOfClient { d.0 } else { d.1 }
}

impl Physics {
    /// Builds (or rebuilds) a character's body at its parts' current poses.
    /// `parts`: every BasePart of the character with its world pose.
    pub fn add_humanoid(&mut self, doc: &Document, model: Ref, root: Ref, parts: &[(Ref, Xform)]) {
        self.remove_humanoid(model);
        let Some(root_xf) = parts.iter().find(|(r, _)| *r == root).map(|(_, x)| *x) else { return };
        let root_pose = pose(&root_xf);
        let rb = rp::RigidBodyBuilder::dynamic().pose(root_pose).ccd_enabled(true).can_sleep(false);
        let body = self.world.insert_body(rb.build());
        self.dyn_version += 1;
        let inv = root_pose.inverse();
        let mut list = Vec::new();
        let sig_hash = Self::humanoid_sig(doc, root, parts);
        for (r, xf) in parts {
            let Some((_, mut sig)) = part_sig(doc, *r) else { continue };
            // A part's volume comes from its physics geometry
            // (primitive) when that is a mesh, else from its Size box.
            // Studio's default R15 body: torso and limbs weigh exactly their
            // box (UpperTorso 2.3190, UpperArm 0.8717 for boxes 2.3187 /
            // 0.8720), the Head its mesh (0.7729 for a 0.7735 hull, box
            // 1.1133): the body parts' geometry is their box, the Head's its
            // mesh. They collide as that geometry too.
            let name = doc.dom.get_by_ref(*r).map(|i| i.name.clone()).unwrap_or_default();
            let body_part = sig.mesh.is_some() && name != "Head" && rustudio_core::body::is_body_part_name(&name);
            if body_part {
                sig.mesh = None;
                sig.fidelity = crate::collision::FIDELITY_BOX;
            }
            let (b, offset, _) = collider(&sig);
            let massless = matches!(doc.prop(*r, "Massless"), Some(Variant::Bool(true))) && *r != root;
            let pm = part_mass(doc, *r);
            // The part's mass as Lua reads it (part_mass: a Head's from its
            // mesh geometry, Studio), whatever shape it collides as right
            // now: the collision shape of a mesh can arrive later or not at
            // all, and the assembly must still weigh Studio's 14.2551 (a
            // Head weighed from a stand-in box made it 14.599: the walk's
            // acceleration cap m × 196.2 × μ showed it, feel/README.md).
            let mp = if massless {
                rp::MassProperties::default()
            } else {
                let com = offset.inverse() * rv(pm.com);
                rp::MassProperties::new(com, pm.mass, rv(pm.inertia))
            };
            // Contacts use the part's own friction () and elasticity.
            let props = crate::physics::phys_props(doc, *r);
            let b = b
                .mass_properties(rp::MassProperties::default())
                .friction(props.friction)
                .restitution(props.elasticity)
                // (rapier only: the slop / MidSolve emulation; the Studio solver reads
                // the manifolds' points itself)
                .active_hooks(if self.studio.is_some() { rp::ActiveHooks::empty() } else { rp::ActiveHooks::MODIFY_SOLVER_CONTACTS })
                .user_data(weights_data(props.friction_weight, props.elasticity_weight))
                .collision_groups(self.part_groups(doc, *r));
            let local = inv * pose(xf);
            let c = self.world.insert_collider(b.position(local * offset), Some(body));
            if let Some(sv) = self.studio.as_mut() {
                sv.note_character_collider(c);
            }
            self.register_collider(c, *r);
            self.hums.of_part.insert(*r, model);
            list.push(HumPart { part: *r, collider: c, offset, friction: props.friction, mp });
        }
        let total = list
            .iter()
            .filter_map(|p| Some(p.mp.transform_by(self.world.colliders.get(p.collider)?.position_wrt_parent()?)))
            .fold(rp::MassProperties::default(), |a, b| a + b);
        if let Some(b) = self.world.bodies.get_mut(body) {
            b.set_additional_mass_properties(total, true);
            b.recompute_mass_properties_from_colliders(&self.world.colliders);
        }
        if crate::physics::hum_debug() {
            let m = self.world.bodies.get(body).map(|b| b.mass());
            let head = list.iter().find(|p| doc.dom.get_by_ref(p.part).is_some_and(|i| i.name == "Head")).and_then(|p| self.world.colliders.get(p.collider));
            eprintln!("HUMDBG body built: mass {m:?}, head {:?} mass {:?}", head.map(|c| c.shape().shape_type()), head.map(|c| c.mass()));
            for p in &list {
                let name = doc.dom.get_by_ref(p.part).map(|i| i.name.clone()).unwrap_or_default();
                eprintln!("HUMDBG   {name} {:?} doc {:.4}", p.mp.mass(), part_mass(doc, p.part).mass);
            }
        }
        self.hums.by_model.insert(model, HumBody { body, root, parts: list, ctl: None, seat: None, seat_local: rp::Pose::IDENTITY, anchored: false, shown: None, lvl: 1, debounce: 0, rose: false, hold: None, span: 1, ref_v: None, hits: Vec::new(), lambda: HashMap::default(), sig: sig_hash, solve0: None, arb: [0, 0] });
    }

    /// What a character's body depends on besides its pose: each part's
    /// size, shape, mesh (and whether it has loaded), mass and Massless.
    fn humanoid_sig(doc: &Document, root: Ref, parts: &[(Ref, Xform)]) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::collections::hash_map::DefaultHasher::new();
        root.hash(&mut h);
        for (r, _) in parts {
            let Some((_, mut sig)) = part_sig(doc, *r) else { continue };
            // (As add_humanoid builds it: body parts as their box.)
            let name = doc.dom.get_by_ref(*r).map(|i| i.name.clone()).unwrap_or_default();
            if sig.mesh.is_some() && name != "Head" && rustudio_core::body::is_body_part_name(&name) {
                sig.mesh = None;
                sig.fidelity = crate::collision::FIDELITY_BOX;
            }
            r.hash(&mut h);
            for v in [sig.size.x, sig.size.y, sig.size.z] {
                v.to_bits().hash(&mut h);
            }
            sig.kind.hash(&mut h);
            sig.fidelity.hash(&mut h);
            sig.mesh.as_deref().hash(&mut h);
            // A mesh that hasn't loaded yet stands in as its box (or an
            // interim hull): check lightweight cache status without constructing
            // a Rapier SharedShape / convex hull every frame.
            let (shape_tag, hull_count, pending) = Self::humanoid_mesh_shape_sig(&sig);
            shape_tag.hash(&mut h);
            hull_count.hash(&mut h);
            pending.hash(&mut h);
            sig.collide.hash(&mut h);
            sig.pieces.hash(&mut h);
            part_mass(doc, *r).mass.to_bits().hash(&mut h);
            matches!(doc.prop(*r, "Massless"), Some(Variant::Bool(true))).hash(&mut h);
        }
        h.finish()
    }

    /// Lightweight mesh-collision signature for `humanoid_sig` that never allocates
    /// a Rapier `SharedShape` or runs `touch_hull` on every frame.
    fn humanoid_mesh_shape_sig(sig: &Sig) -> (u8, usize, bool) {
        use crate::collision::{self as col, Lookup};
        if sig.mesh.is_none() || sig.fidelity == col::FIDELITY_BOX {
            return (0, 0, false);
        }
        if sig.pieces != 0 {
            return (1, sig.pieces as usize, false);
        }
        let Some(id) = sig.mesh.as_deref() else {
            return (0, 0, false);
        };
        let fid = if !sig.collide && !sig.anchored {
            col::FIDELITY_HULL
        } else {
            sig.fidelity
        };
        match col::hulls(id, fid) {
            Lookup::Pending => (2, 0, true),
            Lookup::Ready(hulls) => (3, hulls.len(), false),
            Lookup::Unavailable => (4, 0, false),
        }
    }

    /// The character's body (a new one each time it is built).
    pub fn humanoid_body_handle(&self, model: Ref) -> Option<rp::RigidBodyHandle> {
        self.hums.by_model.get(&model).map(|h| h.body)
    }

    /// The signature the character's body was built with (`humanoid_sig`).
    pub fn humanoid_sig_of(&self, model: Ref) -> Option<u64> {
        self.hums.by_model.get(&model).map(|h| h.sig)
    }

    /// Whether everything `humanoid_sig` reads from these parts is final:
    /// no mesh whose collision shape or (a Head's) mass still waits for its
    /// download or decomposition. Until then the signature can change
    /// without any property changing, so it has to be checked every frame.
    pub fn humanoid_parts_settled(doc: &Document, parts: &[Ref]) -> bool {
        use crate::collision::{self as col, Lookup};
        let mesh_id = |r: Ref| match doc.prop(r, "MeshId") {
            Some(Variant::ContentId(c)) => c.as_str().to_string(),
            Some(Variant::Content(c)) => c.as_uri().unwrap_or("").to_string(),
            Some(Variant::String(s)) => s,
            _ => String::new(),
        };
        for r in parts {
            let Some((_, sig)) = part_sig(doc, *r) else { continue };
            let Some(inst) = doc.dom.get_by_ref(*r) else { continue };
            // A character's MeshPart Head weighs its collision mesh (part_mass).
            if inst.class == "MeshPart" && inst.name == "Head" {
                let id = mesh_id(*r);
                if !id.is_empty() {
                    let fid = enum_u32(doc.prop(*r, "CollisionFidelity")).unwrap_or(col::FIDELITY_DEFAULT);
                    if !matches!(col::hulls(&id, fid), Lookup::Ready(_)) {
                        return false;
                    }
                }
            }
            let Some(id) = sig.mesh.as_deref() else { continue };
            // (As add_humanoid builds it: body parts as their box.)
            if inst.name != "Head" && rustudio_core::body::is_body_part_name(&inst.name) {
                continue;
            }
            // Stored pieces (PhysicalConfigData) and a Box fidelity don't wait.
            if sig.pieces != 0 || sig.fidelity == col::FIDELITY_BOX {
                continue;
            }
            let fid = if !sig.collide && !sig.anchored { col::FIDELITY_HULL } else { sig.fidelity };
            if !matches!(col::hulls(id, fid), Lookup::Ready(_)) {
                return false;
            }
        }
        true
    }

    /// The character's parts changed (an avatar's scale or meshes arrived, a
    /// script resized a limb): the body is built again where it is, keeping
    /// its velocity, its controller and its seat. Studio's assembly takes
    /// its mass from the parts as they are (AssemblyMass follows a resize).
    pub fn refresh_humanoid(&mut self, doc: &Document, model: Ref, root: Ref, parts: &[(Ref, Xform)]) {
        let Some(h) = self.hums.by_model.get(&model) else { return };
        if h.sig == Self::humanoid_sig(doc, root, parts) {
            return;
        }
        let Some((xf, _, _)) = self.humanoid_root_now(model) else { return };
        let vel = self.world.bodies.get(h.body).map(|b| (b.linvel(), b.angvel()));
        let seat = h.seat.map(|(s, _)| s);
        let ctl = self.hums.by_model.get_mut(&model).and_then(|h| h.ctl.take());
        // The parts' poses relative to the root as the document has them,
        // at the body's own pose.
        let Some(doc_root) = parts.iter().find(|(r, _)| *r == root).map(|(_, x)| *x) else { return };
        use rustudio_core::math::{cf_inv, cf_mul};
        let inv = cf_inv(&doc_root);
        let placed: Vec<(Ref, Xform)> = parts.iter().map(|(r, x)| (*r, cf_mul(&xf, &cf_mul(&inv, x)))).collect();
        self.add_humanoid(doc, model, root, &placed);
        if let Some(h) = self.hums.by_model.get_mut(&model) {
            h.ctl = ctl;
            if let (Some((v, w)), Some(b)) = (vel, self.world.bodies.get_mut(h.body)) {
                b.set_linvel(v, true);
                b.set_angvel(w, true);
            }
        }
        if crate::physics::hum_debug() {
            eprintln!("HUMDBG body rebuilt: mass {:?}", self.humanoid_mass(model));
        }
        if let Some(seat) = seat {
            let at = self.humanoid_root(model).map(|r| r.0);
            if let Some(at) = at {
                self.seat_humanoid(model, Some((seat, at)));
            }
        }
    }

    /// The network-ownership boundary between the player's character (its
    /// client simulates it) and the characters a script kept on the server
    /// with SetNetworkOwner(nil). In Studio each side simulates only its own
    /// assemblies and meets the other's as bodies it cannot move, at the
    /// poses it last received: a player walking into a server-owned NPC is
    /// stopped by it and barely moves it (probe T11: 0.5–1.1 studs/s; with
    /// both in one solver they shared momentum and went on at 8), and two
    /// walking into each other hold each other up. Here each such body has
    /// a kinematic stand-in that follows it; the player's character collides
    /// with the server bodies' stand-ins and they with its stand-in
    /// (`OwnerHooks`), never with each other directly.
    pub fn set_ownership_split(&mut self, client: Option<Ref>, server: &[Ref]) {
        let mut want: HashMap<rp::RigidBodyHandle, OwnRole> = HashMap::default();
        if !server.is_empty() {
            if let Some(h) = client.and_then(|m| self.hums.by_model.get(&m)) {
                want.insert(h.body, OwnRole::GhostOfClient);
                for m in server {
                    if let Some(h) = self.hums.by_model.get(m) {
                        want.insert(h.body, OwnRole::GhostOfServer);
                    }
                }
            }
        }
        if want.len() < 2 {
            want.clear();
        }
        // Stand-ins no longer needed (the body went, the split ended).
        let gone: Vec<rp::RigidBodyHandle> = self
            .hums
            .ghosts
            .iter()
            .filter(|(b, g)| want.get(*b) != Some(&g.role) || self.world.bodies.get(**b).is_none())
            .map(|(b, _)| *b)
            .collect();
        for b in gone {
            self.hums.history.remove(&b);
            self.hums.repl.remove(&b);
            if let Some(g) = self.hums.ghosts.remove(&b) {
                for (_, gc) in &g.colliders {
                    self.by_collider.remove(gc);
                }
                self.world.remove_body(g.body);
            }
        }
        // (In body order: the stand-ins' arena slots, and with them the solver's body
        // order, are then the same on every run.)
        let mut want: Vec<(rp::RigidBodyHandle, OwnRole)> = want.into_iter().collect();
        want.sort_unstable_by_key(|(b, _)| b.into_raw_parts());
        for (b, role) in &want {
            if self.hums.ghosts.contains_key(b) {
                continue;
            }
            let Some(orig) = self.world.bodies.get(*b) else { continue };
            let list: Vec<rp::ColliderHandle> = orig.colliders().to_vec();
            let builder = rp::RigidBodyBuilder::kinematic_position_based().pose(*orig.position());
            let ghost = self.world.insert_body(builder.build());
            let mut colliders = Vec::new();
            for ch in list {
                let Some(c) = self.world.colliders.get(ch) else { continue };
                if c.is_sensor() {
                    continue;
                }
                let copy = rp::ColliderBuilder::new(c.shared_shape().clone())
                    .position(c.position_wrt_parent().copied().unwrap_or(rp::Pose::IDENTITY))
                    .friction(c.friction())
                    .restitution(c.restitution())
                    .collision_groups(c.collision_groups())
                    .density(0.0)
                    .active_hooks(rp::ActiveHooks::FILTER_CONTACT_PAIRS);
                let gc = self.world.insert_collider(copy, Some(ghost));
                if let Some(sv) = self.studio.as_mut() {
                    sv.note_character_collider(gc);
                }
                // Touching the stand-in is touching the part (Touched).
                if let Some(part) = self.by_collider.get(&ch).copied() {
                    self.register_collider(gc, part);
                }
                colliders.push((ch, gc));
            }
            self.hums.ghosts.insert(*b, Ghost { body: ghost, colliders, role: *role });
        }
        self.hums.frame_start = true;
        // Every collider's side.
        self.hums.roles.clear();
        for (b, g) in &self.hums.ghosts {
            let side = if g.role == OwnRole::GhostOfClient { OwnRole::Client } else { OwnRole::Server };
            if let Some(orig) = self.world.bodies.get(*b) {
                for ch in orig.colliders().to_vec() {
                    self.hums.roles.insert(ch, side);
                    if let Some(c) = self.world.colliders.get_mut(ch) {
                        if !c.active_hooks().contains(rp::ActiveHooks::FILTER_CONTACT_PAIRS) {
                            c.set_active_hooks(c.active_hooks() | rp::ActiveHooks::FILTER_CONTACT_PAIRS);
                        }
                    }
                }
            }
            for (_, gc) in &g.colliders {
                self.hums.roles.insert(*gc, g.role);
            }
        }
    }

    /// Each stand-in goes where its body is (before a world step), its
    /// shapes where the body's animated pose has them.
    pub(super) fn ghosts_follow(&mut self) {
        if self.hums.ghosts.is_empty() {
            return;
        }
        let list: Vec<(rp::RigidBodyHandle, rp::RigidBodyHandle)> = self.hums.ghosts.iter().map(|(b, g)| (*b, g.body)).collect();
        if crate::physics::hum_debug() && self.steps % 60 == 0 {
            for (b, g) in &self.hums.ghosts {
                let touching: usize = g
                    .colliders
                    .iter()
                    .map(|(_, gc)| self.world.narrow_phase.contact_pairs_with(*gc).filter(|p| p.has_any_active_contact()).count())
                    .sum();
                let pairs: usize = g.colliders.iter().map(|(_, gc)| self.world.narrow_phase.contact_pairs_with(*gc).count()).sum();
                let info: Vec<String> = g.colliders.iter().filter_map(|(_, gc)| self.world.colliders.get(*gc)).map(|c| format!("{:?} groups {:?} hooks {:?} sensor {} enabled {}", c.shape().shape_type(), c.collision_groups(), c.active_hooks(), c.is_sensor(), c.is_enabled())).collect();
                eprintln!("HUMGHOST   pairs {pairs} {:?} body type {:?}", info.first(), self.world.bodies.get(g.body).map(|b| b.body_type()));
                let at = |h: rp::RigidBodyHandle| self.world.bodies.get(h).map(|b| b.position().translation);
                eprintln!("HUMGHOST step={} of {:?} colliders {} touching {} body at {:?} ghost at {:?}", self.steps, g.role as u8, g.colliders.len(), touching, at(*b), at(g.body));
            }
        }
        let mut list = list;
        list.sort_unstable_by_key(|(b, _)| b.into_raw_parts());
        // RUSTUDIO_SOLVER=studio: the other side's copy takes the owner's pose and velocity
        // once a frame, when the network interpolator writes it (Studio →
        // world vtbl[1], after a frame's ticks, STEP §7); between, a copy is a
        // non-sim record that keeps its pose (§7a step 5) and is touched only on the tick
        // after the write (`MidSolve::remote_awake`). Under rapier the stand-ins follow
        // every tick.
        let frame = std::mem::take(&mut self.hums.frame_start);
        let studio = self.studio.is_some();
        self.hums.mid.remote_awake = frame || !studio;
        for (orig, ghost) in list {
            if studio && !frame {
                self.ghost_shapes(orig);
                continue;
            }
            let Some(mut p) = self.world.bodies.get(orig).map(|b| *b.position()) else { continue };
            // The state the other side has now: the owner's frame-start state
            // `repl_delay` ago (studio path; the newest one at least that old, else
            // the oldest kept).
            let mut delayed = None;
            if studio && repl_mode() == "interp" {
                let dt = self.world.integration_parameters.dt.max(1e-6) as f64;
                let now = self.steps as f64 * dt;
                let (v, w) = self.world.bodies.get(orig).map(|b| (gv(b.velocity_at_point(p.translation)), gv(b.angvel()))).unwrap_or_default();
                let shown = self
                    .world
                    .bodies
                    .get(ghost)
                    .map(|g| (*g.position(), gv(g.linvel()), gv(g.angvel())))
                    .unwrap_or((p, v, w));
                let to_server = self.hums.ghosts.get(&orig).map(|g| g.role) == Some(OwnRole::GhostOfClient);
                let r = self.hums.repl.entry(orig).or_default();
                let res = r.frame(now, to_server, (p, v, w), shown);
                if std::env::var_os("RUSTUDIO_REPL_DEBUG").is_some() {
                    eprintln!(
                        "REPL t={now:.4} owner z={:.3} vz={:.2} copy {:?} n={} iv={:.4} off={:.4} tgt={:.4} dbg {:?} n {}",
                        p.translation.z,
                        v.z,
                        res.map(|(q, v, _)| (q.translation.z, v.z)),
                        r.buf.len(),
                        r.interval,
                        r.offset,
                        r.prev_target,
                        r.dbg,
                        r.buf.len()
                    );
                }
                match res {
                    Some((q, v, w)) => {
                        p = q;
                        delayed = Some((v, w));
                    }
                    None => {
                        p = shown.0;
                        delayed = Some((shown.1, shown.2));
                    }
                }
            } else if studio {
                let role = self.hums.ghosts.get(&orig).map(|g| g.role).unwrap_or(OwnRole::GhostOfServer);
                let dt = self.world.integration_parameters.dt.max(1e-6);
                let lag = (repl_delay(role) / dt).round() as u64;
                let now = self.steps;
                let (v, w) = self.world.bodies.get(orig).map(|b| (gv(b.velocity_at_point(p.translation)), gv(b.angvel()))).unwrap_or_default();
                let hist = self.hums.history.entry(orig).or_default();
                hist.push_back((now, p, v, w));
                while hist.len() > 1 && now.saturating_sub(hist[1].0) >= lag {
                    hist.pop_front();
                }
                let e = hist[0];
                p = e.1;
                delayed = Some((e.2, e.3));
            }
            // Put there, not moved there: a stand-in has no velocity of its
            // own to hand over (the other side only knows where the body is;
            // moved kinematically it rammed the server's character away at
            // the player's walking speed).
            // RUSTUDIO_SOLVER=studio: the other side's copy of an assembly is a
            // non-simulated body of the batch at the velocity its PV holds (STEP §7a
            // step 5: v = obj, ω = obj, infinite mass), the owner's velocity
            // as replicated; its contact rows move at it (T11's creep). Under rapier
            // the stand-in keeps no velocity (see above).
            let vel = delayed;
            if let Some(g) = self.world.bodies.get_mut(ghost) {
                if *g.position() != p {
                    g.set_position(p, true);
                }
                if let Some((v, w)) = vel {
                    g.set_linvel(rv(v), true);
                    g.set_angvel(rv(w), true);
                }
            }
            self.ghost_shapes(orig);
        }
    }

    /// A stand-in's shapes where its body's animated pose has them.
    fn ghost_shapes(&mut self, orig: rp::RigidBodyHandle) {
        let pairs = self.hums.ghosts.get(&orig).map(|g| g.colliders.clone()).unwrap_or_default();
        for (oc, gc) in pairs {
            let Some(local) = self.world.colliders.get(oc).and_then(|c| c.position_wrt_parent().copied()) else { continue };
            if let Some(c) = self.world.colliders.get_mut(gc) {
                let have = c.position_wrt_parent().copied().unwrap_or(rp::Pose::IDENTITY);
                if (local.translation - have.translation).length() > 1e-6 || local.rotation.angle_between(have.rotation) > 1e-6 {
                    c.set_position_wrt_parent(local);
                }
            }
        }
    }

    /// Freefall (enter Studio) zeroes the friction (primitive,
    /// setter Studio) of the Head and the RootPart and restores it
    /// on leaving: `zero` = in Freefall.
    pub fn humanoid_air_friction(&mut self, model: Ref, parts: &[Ref], zero: bool) {
        let Some(h) = self.hums.by_model.get(&model) else { return };
        for p in &h.parts {
            if !parts.contains(&p.part) {
                continue;
            }
            if let Some(c) = self.world.colliders.get_mut(p.collider) {
                let f = if zero { 0.0 } else { p.friction };
                if c.friction() != f {
                    c.set_friction(f);
                }
            }
        }
    }

    /// Each part's CanCollide as the document has it now: a collider
    /// collides or only senses accordingly.
    pub fn sync_humanoid_collide(&mut self, model: Ref, collide: &std::collections::HashMap<Ref, bool>) {
        let Some(h) = self.hums.by_model.get(&model) else { return };
        for p in &h.parts {
            let Some(on) = collide.get(&p.part) else { continue };
            if let Some(c) = self.world.colliders.get_mut(p.collider) {
                if c.is_sensor() == *on {
                    c.set_sensor(!*on);
                }
            }
        }
    }

    /// Syncs Workspace fluid/aerodynamics settings (`FluidForces`, `AirDensity`,
    /// `GlobalWind`) and per-part `EnableFluidForces` flags for dynamic assemblies.
    pub fn sync_fluid_forces(&mut self, doc: &Document) {
        let Some(ws) = doc.workspace() else {
            self.hums.fluid_forces_enabled = false;
            self.hums.air_density = 0.0;
            self.hums.global_wind = Vec3::ZERO;
            self.hums.fluid_parts.clear();
            return;
        };
        self.hums.fluid_forces_enabled = enum_u32(doc.prop(ws, "FluidForces")) == Some(1);
        self.hums.air_density = f32_of(doc.prop(ws, "AirDensity")).unwrap_or(0.0012).max(0.0);
        self.hums.global_wind = vec3_of(doc.prop(ws, "GlobalWind")).unwrap_or(Vec3::ZERO);
        self.hums.fluid_parts.clear();
        if self.hums.fluid_forces_enabled {
            for a in self.asms.values() {
                for &r in &a.parts {
                    if !matches!(doc.prop(r, "EnableFluidForces"), Some(Variant::Bool(false))) {
                        self.hums.fluid_parts.insert(r);
                    }
                }
            }
        }
    }

    /// Bodies whose character left Workspace (destroyed, respawned,
    /// unparented) go: a LoadCharacter while the old character was alive
    /// left its assembly standing at the spawn, unseen, and the new
    /// character was thrown off it.
    pub fn prune_humanoids(&mut self, doc: &Document) {
        self.sync_fluid_forces(doc);
        let Some(ws) = doc.workspace() else { return };
        let gone: Vec<Ref> = self.hums.by_model.keys().copied().filter(|m| !doc.exists(*m) || !doc.is_ancestor(ws, *m)).collect();
        for m in gone {
            self.remove_humanoid(m);
        }
    }

    pub fn has_humanoid(&self, model: Ref) -> bool {
        self.hums.by_model.contains_key(&model)
    }

    /// Takes a character's body out of the world (death splits it; Play stops).
    pub fn remove_humanoid(&mut self, model: Ref) {
        let Some(h) = self.hums.by_model.remove(&model) else { return };
        for p in &h.parts {
            self.by_collider.remove(&p.collider);
            self.hums.of_part.remove(&p.part);
        }
        self.hums.foreign_descs.retain(|(_, d)| d.a.body != Some(h.body) && d.b.body != Some(h.body));
        self.world.remove_body(h.body);
        self.dyn_version += 1;
    }

    /// The assembly's mass, centre of mass and inertia are those of its
    /// joints' own pose (C0·C1⁻¹ chained, `rest`), whatever the Animator has
    /// in Motor6D.Transform: measured in Studio 0.747, a default R15
    /// character's AssemblyCenterOfMass stays at (0, −0.469, 0.000) in its
    /// root's frame while it idles, walks, runs and presses against a wall
    /// (hands up to 1.6 studs ahead, UpperTorso 0.26). A part outside the
    /// rig counts where its collider is.
    fn humanoid_rest_mass<S: std::hash::BuildHasher>(&mut self, model: Ref, rest: &std::collections::HashMap<Ref, Xform, S>) {
        let Some(h) = self.hums.by_model.get(&model) else { return };
        let total = h
            .parts
            .iter()
            .filter_map(|p| {
                let at = match rest.get(&p.part) {
                    Some(xf) => pose(xf) * p.offset,
                    None => *self.world.colliders.get(p.collider)?.position_wrt_parent()?,
                };
                Some(p.mp.transform_by(&at))
            })
            .fold(rp::MassProperties::default(), |a, b| a + b);
        let body = h.body;
        let Some(b) = self.world.bodies.get_mut(body) else { return };
        let have = b.mass_properties().local_mprops;
        let same = (have.local_com - total.local_com).length() < 1.0e-5
            && (have.mass() - total.mass()).abs() < 1.0e-5
            && (have.principal_inertia() - total.principal_inertia()).length() < 1.0e-4;
        if !same {
            b.set_additional_mass_properties(total, true);
            b.recompute_mass_properties_from_colliders(&self.world.colliders);
        }
    }

    /// Puts each part's collider where the animated pose has it: `local` =
    /// each part's pose relative to the root (C0·Transform·C1⁻¹ chained).
    pub fn set_humanoid_pose(&mut self, model: Ref, local: &std::collections::HashMap<Ref, Xform>, rest: &std::collections::HashMap<Ref, Xform>) {
        self.set_humanoid_pose_with(model, local, Some(rest));
    }

    /// `set_humanoid_pose`; `rest` None leaves the mass alone (the caller
    /// set it from the same rest pose on this same body already: the mass
    /// depends only on the rest pose and the colliders outside the rig,
    /// which no pose moves).
    pub fn set_humanoid_pose_with<S: std::hash::BuildHasher, T: std::hash::BuildHasher>(&mut self, model: Ref, local: &std::collections::HashMap<Ref, Xform, S>, rest: Option<&std::collections::HashMap<Ref, Xform, T>>) {
        if let Some(rest) = rest {
            self.humanoid_rest_mass(model, rest);
        }
        let Some(h) = self.hums.by_model.get(&model) else { return };
        for p in &h.parts {
            let Some(xf) = local.get(&p.part) else { continue };
            if let Some(c) = self.world.colliders.get_mut(p.collider) {
                let want = pose(xf) * p.offset;
                let have = c.position_wrt_parent().copied().unwrap_or(rp::Pose::IDENTITY);
                let moved = (want.translation - have.translation).length() > 1e-6
                    || want.rotation.angle_between(have.rotation) > 1e-6;
                if moved {
                    c.set_position_wrt_parent(want);
                }
            }
        }
    }

    /// The root's world pose, its velocity and the assembly's angular
    /// velocity, as of the assembly's last solve (`HumBody::shown`).
    pub fn humanoid_root(&self, model: Ref) -> Option<(Xform, Vec3, Vec3)> {
        match self.hums.by_model.get(&model)?.shown {
            Some(s) => Some(s),
            None => self.humanoid_root_now(model),
        }
    }

    /// After a world tick: the contact points that pushed on each character
    /// and may bounce. Studio's live solver (the primal one: its contact rows
    /// are Studio, vtable slot 11) gives a row its restitution term only
    /// while the impulse it kept from its last solve is zero (connector
    ///), i.e. on a contact that is new or that last ended up carrying
    /// nothing. Measured (T10): a character running into a loose block at 16
    /// studs/s bounces off it (back at +6.4 against the block's −1.6: e × 16)
    /// and, coming back at 6.3 two frames later, does not: the two then move
    /// as one.
    fn humanoid_hits(&mut self) {
        for h in self.hums.by_model.values_mut() {
            if h.ref_v.is_none() {
                continue;
            }
            let own: HashSet<rp::ColliderHandle> = h.parts.iter().map(|p| p.collider).collect();
            let mut seen: HashSet<(rp::ColliderHandle, rp::ColliderHandle)> = HashSet::default();
            for p in &h.parts {
                let Some(c) = self.world.colliders.get(p.collider) else { continue };
                if c.is_sensor() {
                    continue;
                }
                for pair in self.world.narrow_phase.contact_pairs_with(p.collider) {
                    let first = pair.collider1 == p.collider;
                    let other = if first { pair.collider2 } else { pair.collider1 };
                    if own.contains(&other) {
                        continue;
                    }
                    // (the pair as one contact: which of a box's features
                    // touch changes with every animated pose)
                    let key = (p.collider, other);
                    let points = || pair.manifolds().iter().flat_map(|m| m.points.iter().map(move |pt| (m, pt)));
                    if points().next().is_some() {
                        seen.insert(key);
                    }
                    if !points().any(|(_, pt)| pt.dist <= 0.0) {
                        continue; // (not in this solve: its impulse stays)
                    }
                    let now = points().filter(|(_, pt)| pt.dist <= 0.0).map(|(_, pt)| pt.data.impulse).fold(0.0, f32::max);
                    let kept = h.lambda.insert(key, now).unwrap_or(0.0);
                    if kept != 0.0 {
                        continue;
                    }
                    for (m, pt) in points() {
                        if pt.dist <= 0.0 && pt.data.impulse > 0.0 {
                            let n = gv(m.data.normal);
                            let at = gv(*c.position() * if first { pt.local_p1 } else { pt.local_p2 });
                            h.hits.push(Hit { own: p.collider, other, n: if first { -n } else { n }, p: at });
                        }
                    }
                }
            }
            // A pair the narrow phase no longer lists keeps its impulse
            // while the two shapes are within `CONTACT_KEEP` of each other.
            let colliders = &self.world.colliders;
            h.lambda.retain(|k, _| {
                seen.contains(k)
                    || match (colliders.get(k.0), colliders.get(k.1)) {
                        (Some(a), Some(b)) => rapier3d::parry::query::distance(a.position(), a.shape(), b.position(), b.shape()).is_ok_and(|d| d.distance <= CONTACT_KEEP),
                        _ => false,
                    }
            });
        }
    }

    /// A solve is over: Studio's restitution (`RESTITUTION_MIN_SPEED`). Each
    /// contact point that pushed and that the bodies closed on at 1 stud/s
    /// or more when the solve began leaves at e times that speed or faster
    /// (a row of its own per point, as in Studio's solver: a head and a
    /// hip against the same wall each bounce, which is what rocks a pressed
    /// character); this tick's move follows the new velocity.
    fn humanoid_restitution(&mut self) {
        let h = 1.0 / mech::PHYSICS_HZ;
        let models: Vec<Ref> = self.hums.by_model.keys().copied().collect();
        for model in models {
            let Some(hb) = self.hums.by_model.get_mut(&model) else { continue };
            if hb.hold.is_some() {
                continue;
            }
            let (Some((v0, w0)), hits) = (hb.ref_v.take(), std::mem::take(&mut hb.hits)) else { continue };
            let body = hb.body;
            let Some(b) = self.world.bodies.get(body) else { continue };
            if !b.is_dynamic() || hits.is_empty() {
                continue;
            }
            let com = gv(b.center_of_mass());
            let (lv0, av0) = (gv(b.linvel()), gv(b.angvel()));
            // (point, normal toward the character, the other body, the speed
            // to leave at, the pair's friction)
            let mut rows: Vec<(Vec3, Vec3, Option<rp::RigidBodyHandle>, f32, f32)> = Vec::new();
            for hit in &hits {
                let (Some(c), Some(oc)) = (self.world.colliders.get(hit.own), self.world.colliders.get(hit.other)) else { continue };
                let (mu, e) = contact_material(c, oc);
                if e <= 0.0 {
                    continue;
                }
                let ob = oc.parent();
                let other_at = ob.and_then(|ob| self.world.bodies.get(ob)).map_or(Vec3::ZERO, |o| gv(o.velocity_at_point(rv(hit.p))));
                // (closing speed with the velocity the solve began with)
                let closing = -hit.n.dot(v0 + w0.cross(hit.p - com) - other_at);
                if closing >= RESTITUTION_MIN_SPEED {
                    rows.push((hit.p, hit.n, ob, e * closing, mu));
                }
            }
            if rows.is_empty() {
                continue;
            }
            if crate::physics::hum_debug() {
                eprintln!("HUMBOUNCE {} rows {:?}", self.steps, rows.iter().map(|r| (r.0, r.3)).collect::<Vec<_>>());
            }
            for _ in 0..8 {
                let mut done = true;
                for (p, n, ob, want, mu) in &rows {
                    let Some(b) = self.world.bodies.get(body) else { continue };
                    let r = *p - com;
                    let other = ob.and_then(|ob| self.world.bodies.get(ob)).filter(|o| o.is_dynamic());
                    let other_at = ob.and_then(|ob| self.world.bodies.get(ob)).map_or(Vec3::ZERO, |o| gv(o.velocity_at_point(rv(*p))));
                    let now = n.dot(gv(b.linvel()) + gv(b.angvel()).cross(r) - other_at);
                    if now >= *want - 1.0e-4 {
                        continue;
                    }
                    let mut k = 1.0 / b.mass() + n.dot((world_inv_inertia(b) * r.cross(*n)).cross(r));
                    if let Some(o) = other {
                        let ro = *p - gv(o.center_of_mass());
                        k += 1.0 / o.mass() + n.dot((world_inv_inertia(o) * ro.cross(*n)).cross(ro));
                    }
                    if k <= 0.0 {
                        continue;
                    }
                    done = false;
                    let jn = (*want - now) / k;
                    // The bounce is part of the row's normal impulse, so the
                    // friction rows' bound μ·λₙ (row = friction ×
                    // cfg[]) grows with it: friction against the slide.
                    let slide = gv(b.linvel()) + gv(b.angvel()).cross(r) - other_at;
                    let slide = slide - *n * slide.dot(*n);
                    let speed = slide.length();
                    let mut j = *n * jn;
                    if speed > 1.0e-4 && *mu > 0.0 {
                        let t = slide / speed;
                        let mut kt = 1.0 / b.mass() + t.dot((world_inv_inertia(b) * r.cross(t)).cross(r));
                        if let Some(o) = other {
                            let ro = *p - gv(o.center_of_mass());
                            kt += 1.0 / o.mass() + t.dot((world_inv_inertia(o) * ro.cross(t)).cross(ro));
                        }
                        if kt > 0.0 {
                            j -= t * (*mu * jn).min(speed / kt);
                        }
                    }
                    let moves_other = other.is_some();
                    if let Some(b) = self.world.bodies.get_mut(body) {
                        b.apply_impulse_at_point(rv(j), rv(*p), true);
                    }
                    if moves_other {
                        if let Some(o) = ob.and_then(|ob| self.world.bodies.get_mut(ob)) {
                            o.apply_impulse_at_point(rv(-j), rv(*p), true);
                        }
                    }
                }
                if done {
                    break;
                }
            }
            if let Some(b) = self.world.bodies.get_mut(body) {
                let (dv, dw) = (gv(b.linvel()) - lv0, gv(b.angvel()) - av0);
                let mut p = *b.position();
                let turn = glam::Quat::from_scaled_axis(dw * h);
                let origin = gv(p.translation);
                p.translation = rv(com + turn * (origin - com) + dv * h);
                p.rotation = rp::Rotation::from_xyzw(turn.x, turn.y, turn.z, turn.w) * p.rotation;
                b.set_position(p, true);
            }
        }
    }

    /// After a solve: a character deeper than the allowed band in something
    /// that doesn't move is carried out along the contact normals by
    /// `DEPENETRATION_PER_SOLVE` of the excess, its velocity untouched.
    fn humanoid_depenetrate(&mut self) {
        let mut moves: Vec<(rp::RigidBodyHandle, Vec3)> = Vec::new();
        for h in self.hums.by_model.values() {
            if h.seat.is_some() || h.hold.is_some() {
                continue;
            }
            if !self.world.bodies.get(h.body).is_some_and(|b| b.is_dynamic()) {
                continue;
            }
            let own: HashSet<rp::ColliderHandle> = h.parts.iter().map(|p| p.collider).collect();
            let mut deep: Vec<(f32, Vec3)> = Vec::new();
            for p in &h.parts {
                for pair in self.world.narrow_phase.contact_pairs_with(p.collider) {
                    let other = if pair.collider1 == p.collider { pair.collider2 } else { pair.collider1 };
                    if own.contains(&other) {
                        continue;
                    }
                    let Some(oc) = self.world.colliders.get(other) else { continue };
                    if oc.is_sensor() || oc.parent().and_then(|b| self.world.bodies.get(b)).is_some_and(|b| b.is_dynamic()) {
                        continue;
                    }
                    for m in pair.manifolds() {
                        if !m.data.solver_flags.contains(rp::SolverFlags::COMPUTE_RIGID_IMPULSES) {
                            continue;
                        }
                        let depth = m.points.iter().map(|pt| -pt.dist).fold(0.0, f32::max);
                        let excess = depth - ALLOWED_PENETRATION;
                        if excess > 0.0 {
                            let n = gv(m.data.normal);
                            deep.push((excess, if pair.collider1 == p.collider { -n } else { n }));
                        }
                    }
                }
            }
            if deep.is_empty() {
                continue;
            }
            deep.sort_by(|a, b| b.0.total_cmp(&a.0));
            let mut total = Vec3::ZERO;
            for (excess, n) in deep {
                let need = excess * DEPENETRATION_PER_SOLVE - total.dot(n);
                if need > 0.0 {
                    total += n * need;
                }
            }
            moves.push((h.body, total));
        }
        for (body, d) in moves {
            if let Some(b) = self.world.bodies.get_mut(body) {
                let mut p = *b.position();
                p.translation += rv(d);
                b.set_position(p, true);
            }
        }
    }

    /// After a world step: a character whose assembly has just finished a
    /// solve (every tick at level 1, every 2nd at level 2) shows that state.
    pub(super) fn humanoid_solved(&mut self) {
        if self.studio.is_some() {
            // RUSTUDIO_SOLVER=studio: the solver itself does what the rest of this
            // function emulates on rapier (restitution rows, the 0.05 slop / 0.7
            // depenetration, the level-2 2h solve with the assembly out of the solver
            // in between, the arbiter's slots 0 / 6): Studio observations.
            // A body between its solves is not moved, so what scripts read is the body.
            let all: Vec<Ref> = self.hums.by_model.keys().copied().collect();
            for m in all {
                let now = self.humanoid_root_now(m);
                if let Some(h) = self.hums.by_model.get_mut(&m) {
                    h.rose = false;
                    h.shown = now;
                }
            }
            return;
        }
        // (`MidSolve`: the tick between two level-2 solves changed nothing)
        for hb in self.hums.by_model.values() {
            if let (Some((p, v, w)), Some(b)) = (hb.hold, self.world.bodies.get_mut(hb.body)) {
                b.set_position(p, true);
                b.set_linvel(rv(v), true);
                b.set_angvel(rv(w), true);
            }
        }
        self.humanoid_hits();
        self.humanoid_depenetrate();
        self.humanoid_restitution();
        let h = 1.0 / mech::PHYSICS_HZ;
        // A level-2 solve covers 2h: its second h of motion, with the
        // velocity the solve ended with.
        for hb in self.hums.by_model.values_mut() {
            hb.rose = false;
            if hb.hold.take().is_none() && hb.span == 2 {
                if let Some(b) = self.world.bodies.get_mut(hb.body) {
                    if b.is_dynamic() {
                        let p = b.predict_position_using_velocity(h);
                        b.set_position(p, true);
                    }
                }
            }
        }
        self.body_arbiter();
        let all: Vec<Ref> = self.hums.by_model.keys().copied().collect();
        for m in all {
            let now = self.humanoid_root_now(m);
            if crate::physics::hum_debug() {
                if let (Some((xf, _, w)), Some(v)) = (now, self.humanoid_com_velocity(m)) {
                    // (after the tick, as Studio's StepPhysics shows it:
                    // checks/humanoid-physics/ticks)
                    eprintln!(
                        "HUMPOST {} {:.4} {:.4} {:.4} | {:.4} {:.4} {:.4} | {:.4} {:.4} {:.4} | {:.5} {:.5}",
                        self.steps, xf.pos.x, xf.pos.y, xf.pos.z, v.x, v.y, v.z, w.x, w.y, w.z, xf.rot.y_axis.z, xf.rot.y_axis.x
                    );
                }
            }
            if let Some(h) = self.hums.by_model.get_mut(&m) {
                h.shown = now;
            }
        }
    }

    /// A character's solve is over: the timestep arbiter's requests from it
    /// (live: SimAdaptiveEnable60HzParts on, SimAdaptiveRemoveVelocity
    /// CriteriaHistoryDependence on, so Studio takes slot 0 from
    /// Studio). A lower level than the assembly's takes effect at once
    /// (`humanoid_forces`).
    ///
    /// * Slot 6: the solve's correction factor (Studio,
    ///   body) = ½ (|Δx − dt·v| / (s + |Δx|) + |Δθ − dt·ω| / (s + |Δθ|)),
    ///   Δx and Δθ the solve's motion of the centre of mass and the turn, v
    ///   and ω the velocities it ends with, dt its span, s
    ///   `ARB_CORRECTION_SCALE`: above `ARB_POSITION_CORRECTION`, while the
    ///   body moved at all (CFL = (|Δθ|·r + |Δx|) / `ARB_CFL_LENGTH`
    ///   above 1e-6), level 1, else 4.
    /// * Slot 0: the body's box (about its centre
    ///   of mass: the same in Studio at the world's origin and 4243 studs
    ///   from it) moved by v and turned by ω over 4 ticks keeps more than
    ///   `ARB_BOX_FOUR` of its volume: 4; else over 2 ticks more than
    ///   `ARB_BOX_TWO`: 2; else 1.
    /// Slot 4 (body against the arbiter context's, reset to 1
    /// each time) is not ported: no request.
    fn body_arbiter(&mut self) {
        let h = 1.0 / mech::PHYSICS_HZ;
        let models: Vec<Ref> = self.hums.by_model.keys().copied().collect();
        for model in models {
            let Some(hb) = self.hums.by_model.get(&model) else { continue };
            if hb.span == 0 || hb.seat.is_some() {
                continue;
            }
            let Some((x0, q0)) = hb.solve0 else { continue };
            let Some(b) = self.world.bodies.get(hb.body) else { continue };
            if !b.is_dynamic() {
                continue;
            }
            let dt = h * hb.span.max(1) as f32;
            let (x1, q1) = (gv(b.center_of_mass()), quat_of(b.rotation()));
            let (v, w) = (gv(b.linvel()), gv(b.angvel()));
            let dx = x1 - x0;
            let mut dq = q1 * q0.inverse();
            if dq.w < 0.0 {
                dq = -dq;
            }
            let dth = dq.to_scaled_axis();
            let s = ARB_CORRECTION_SCALE;
            let factor = 0.5 * ((dx - v * dt).length() / (s + dx.length()) + (dth - w * dt).length() / (s + dth.length()));
            // The assembly's box about its centre of mass (..).
            let mut lo = Vec3::splat(f32::MAX);
            let mut hi = Vec3::splat(f32::MIN);
            for p in &hb.parts {
                if let Some(c) = self.world.colliders.get(p.collider) {
                    let bb = c.compute_aabb();
                    lo = lo.min(gv(bb.mins) - x1);
                    hi = hi.max(gv(bb.maxs) - x1);
                }
            }
            let radius = (hi - lo).length() * 0.5;
            let cfl = (dth.length() * radius + dx.length()) / ARB_CFL_LENGTH;
            let slot6 = if factor > ARB_POSITION_CORRECTION && cfl > 1.0e-6 { 1 } else { 4 };
            let slot0 = if lo.cmple(hi).all() {
                let keep = |k: f32| box_kept(lo, hi, v, w, k * h);
                if keep(4.0) > ARB_BOX_FOUR { 4 } else if keep(2.0) > ARB_BOX_TWO { 2 } else { 1 }
            } else {
                1
            };
            if crate::physics::hum_debug() {
                eprintln!("HUMARB {} span={} factor={factor:.4} cfl={cfl:.6} slot0={slot0} slot6={slot6}", self.steps, hb.span);
            }
            if let Some(hb) = self.hums.by_model.get_mut(&model) {
                hb.arb = [slot0, slot6];
            }
        }
    }

    /// RotationType CameraRelative's turn (play_humanoid.rs `hum_face_camera`):
    /// the assembly turned about the vertical through its root by `delta`,
    /// its velocities untouched.
    pub fn turn_humanoid(&mut self, model: Ref, delta: f32) {
        let Some(h) = self.hums.by_model.get_mut(&model) else { return };
        let turn = Mat3::from_rotation_y(delta);
        if let Some((xf, _, _)) = h.shown.as_mut() {
            xf.rot = turn * xf.rot;
        }
        if let Some(b) = self.world.bodies.get_mut(h.body) {
            let mut xf = xform(b.position());
            xf.rot = turn * xf.rot;
            b.set_position(pose(&xf), true);
        }
    }

    /// The root's world pose and velocities as the body is this tick.
    pub fn humanoid_root_now(&self, model: Ref) -> Option<(Xform, Vec3, Vec3)> {
        let h = self.hums.by_model.get(&model)?;
        let b = self.world.bodies.get(h.body)?;
        let p = *b.position();
        let xf = xform(&p);
        Some((xf, gv(b.velocity_at_point(rv(xf.pos))), gv(b.angvel())))
    }

    /// The assembly's linear velocity: its centre of mass's (what
    /// AssemblyLinearVelocity reads; measured in Studio on a spinning
    /// character: 53.0114 where the root part's own point moves at 52.9998).
    pub fn humanoid_com_velocity(&self, model: Ref) -> Option<Vec3> {
        let h = self.hums.by_model.get(&model)?;
        Some(gv(self.world.bodies.get(h.body)?.linvel()))
    }

    /// The assembly's mass (AssemblyMass).
    pub fn humanoid_mass(&self, model: Ref) -> Option<f32> {
        let h = self.hums.by_model.get(&model)?;
        Some(self.world.bodies.get(h.body)?.mass())
    }

    /// A script moved the root (PivotTo, CFrame): the body goes there,
    /// keeping its velocity (Roblox moves the assembly).
    pub fn teleport_humanoid(&mut self, model: Ref, root: &Xform) {
        let Some(h) = self.hums.by_model.get_mut(&model) else { return };
        h.shown = None;
        if let Some(b) = self.world.bodies.get_mut(h.body) {
            b.set_position(pose(root), true);
        }
    }

    /// AssemblyLinearVelocity / AssemblyAngularVelocity written by a script.
    pub fn set_humanoid_velocity(&mut self, model: Ref, v: Option<Vec3>, w: Option<Vec3>) {
        let Some(h) = self.hums.by_model.get_mut(&model) else { return };
        let body = h.body;
        let seat_part = h.seat.and_then(|(part, j)| j.map(|_| part));
        if let Some(b) = self.world.bodies.get_mut(body) {
            if let Some(v) = v {
                b.set_linvel(rv(v), true);
            }
            if let Some(w) = w {
                b.set_angvel(rv(w), true);
            }
        }
        // (what scripts and this frame's Humanoid step read is the write)
        if let Some(s) = h.shown.as_mut() {
            if let Some(v) = v {
                s.1 = v;
            }
            if let Some(w) = w {
                s.2 = w;
            }
        }
        // Seated on a loose vehicle/seat: SeatWeld makes the character and
        // vehicle one assembly in Studio, so a write to HumanoidRootPart's
        // Velocity / RotVelocity drives the vehicle body too. Keep the two
        // rigidly welded bodies kinematically consistent (v_h = v_sb + w × r).
        if let Some(sb) = seat_part.and_then(|p| self.body_of(p)) {
            let (sb_dyn, sb_v, sb_w, sb_com) = self
                .world
                .bodies
                .get(sb)
                .map(|b| (b.is_dynamic(), gv(b.linvel()), gv(b.angvel()), gv(b.center_of_mass())))
                .unwrap_or((false, Vec3::ZERO, Vec3::ZERO, Vec3::ZERO));
            if sb_dyn {
                let new_v = v.unwrap_or(sb_v);
                let new_w = w.unwrap_or(sb_w);
                if let Some(b) = self.world.bodies.get_mut(sb) {
                    if v.is_some() {
                        b.set_linvel(rv(new_v), true);
                    }
                    if w.is_some() {
                        b.set_angvel(rv(new_w), true);
                    }
                }
                if let Some(b) = self.world.bodies.get_mut(body) {
                    let h_com = gv(b.center_of_mass());
                    b.set_linvel(rv(new_v + new_w.cross(h_com - sb_com)), true);
                    if w.is_some() {
                        b.set_angvel(rv(new_w), true);
                    }
                }
                if let Some(h) = self.hums.by_model.get_mut(&model) {
                    if let Some(s) = h.shown.as_mut() {
                        if let Some(b) = self.world.bodies.get(body) {
                            s.1 = gv(b.linvel());
                            s.2 = gv(b.angvel());
                        }
                    }
                }
            }
        }
    }

    /// The character body of a part, if it has one.
    pub(super) fn humanoid_body_of(&self, part: Ref) -> Option<rp::RigidBodyHandle> {
        let m = self.hums.of_part.get(&part)?;
        self.hums.by_model.get(m).map(|h| h.body)
    }

    /// The pose of a character part (its collider without the shape offset).
    pub(super) fn humanoid_part_xform(&self, part: Ref) -> Option<Xform> {
        let m = self.hums.of_part.get(&part)?;
        let h = self.hums.by_model.get(m)?;
        self.humanoid_part_pose(h, part)
    }

    fn humanoid_part_pose(&self, h: &HumBody, part: Ref) -> Option<Xform> {
        let p = h.parts.iter().find(|p| p.part == part)?;
        let c = self.world.colliders.get(p.collider)?;
        // From the body's pose: a collider's own follows a teleport only in
        // the next world step, and the controller's first force after one
        // (the hip PD's error) must already see it.
        match (self.world.bodies.get(h.body), c.position_wrt_parent()) {
            (Some(b), Some(local)) => Some(xform(&(*b.position() * *local * p.offset.inverse()))),
            _ => Some(xform(&(*c.position() * p.offset.inverse()))),
        }
    }

    /// The owning client's movers on its character (read each frame from
    /// the client document): both client-only movers (`foreign` / `foreign_descs`)
    /// and replicated movers whose properties a LocalScript mutates locally
    /// (`owned_movers` / `owned_descs`, matching Studio where the owning client
    /// simulates its character from its own DataModel).
    ///
    /// Called immediately after `set_owned_movers`, which clears the per-frame
    /// `owned_*` and `foreign*` collections before populating vehicle/assembly movers.
    pub fn set_client_movers(&mut self, cd: &Document, c2s: &rustudio_core::RefMap, client_model: Ref) {
        let Some(cws) = cd.workspace() else { return };
        let all_movers: Vec<Ref> = cd
            .dom
            .descendants_of(client_model)
            .filter(|i| is_mover_class(&i.class))
            .map(|i| i.referent())
            .collect();
        for r in all_movers {
            // Replicated mover on the character (e.g. a server-spawned VectorForce
            // whose Force/Enabled a LocalScript updates each frame).
            if let Some(&sr) = c2s.get(&r) {
                self.hums.owned_movers.insert(sr);
                if self.studio.is_some() {
                    self.hums.desc_remap.clear();
                    let parts = ["Attachment0", "Attachment1"]
                        .iter()
                        .filter_map(|n| match cd.prop(r, n) {
                            Some(rbx_dom_weak::types::Variant::Ref(a)) if !a.is_none() => cd.dom.get_by_ref(a).map(|i| i.parent()),
                            _ => None,
                        })
                        .chain(cd.dom.get_by_ref(r).map(|i| i.parent()))
                        .collect::<Vec<_>>();
                    for cp in parts {
                        if let Some(sp) = c2s.get(&cp) {
                            self.hums.desc_remap.insert(cp, *sp);
                        }
                    }
                    if let Some(d) = self.studio_desc(cd, cws, r) {
                        self.hums.owned_descs.insert(sr, d);
                    } else {
                        self.hums.owned_descs.remove(&sr);
                    }
                    self.hums.desc_remap.clear();
                } else if let Some(mut m) = read_mover(cd, cws, r) {
                    if let Some(sp) = c2s.get(&m.part).copied() {
                        m.part = sp;
                        let mut ok = true;
                        for a in [&mut m.att0, &mut m.att1] {
                            if let Some(ar) = *a {
                                match c2s.get(&ar) {
                                    Some(s) => *a = Some(*s),
                                    None => ok = false,
                                }
                            }
                        }
                        if ok {
                            self.movers.insert(sr, m);
                        }
                    }
                } else {
                    self.movers.remove(&sr);
                }
                continue;
            }
            let Some(mut m) = read_mover(cd, cws, r) else { continue };
            let Some(sp) = c2s.get(&m.part).copied() else { continue };
            // The fallback's velocity and orientation servos compute a wrench for
            // one world tick. An adaptive body may integrate it over several
            // ticks at once, so a rigid correction can overshoot and grow.
            // Use the same solver rows as for server-created constraints.
            // The legacy movers too (Roblox: LBG's Savage Fangs, a LocalScript's
            // BodyPosition P 160 D 22 then a BodyVelocity of 44 studs/s on its
            // own HumanoidRootPart): as rows they move the character the way
            // Studio's do (the BodyPosition a spring on the assembly, the
            // BodyVelocity reaching its speed within MaxForce), where the
            // fallback's force fought the Humanoid's own floor control, which
            // closes any velocity it did not ask for at up to its friction
            // acceleration: the character slid at 33 of 44 studs/s.
            if self.studio.is_some()
                && matches!(
                    m.law,
                    Law::LinearVelocity { .. }
                        | Law::AlignOrientation { .. }
                        | Law::BodyVelocity { .. }
                        | Law::BodyPosition { .. }
                        | Law::BodyGyro { .. }
                        | Law::BodyAngularVelocity { .. }
                )
            {
                let parts = [m.att0, m.att1].into_iter().flatten()
                    .filter_map(|a| rustudio_core::body::attachment_part(cd, a));
                self.hums.desc_remap.extend(parts.filter_map(|p| c2s.get(&p).map(|s| (p, *s))));
                // (a legacy mover's end is its parent part: `mover_end`)
                self.hums.desc_remap.insert(m.part, sp);
                let desc = self.studio_desc(cd, cws, r);
                self.hums.desc_remap.clear();
                if let Some(desc) = desc {
                    self.hums.foreign_descs.push((r, desc));
                    continue;
                }
            }
            m.part = sp;
            for a in [&mut m.att0, &mut m.att1] {
                let Some(ar) = *a else { continue };
                if let Some(s) = c2s.get(&ar) {
                    *a = Some(*s);
                    continue;
                }
                let parent = cd.dom.get_by_ref(ar).map(|i| i.parent()).unwrap_or_else(Ref::none);
                let Some(spart) = c2s.get(&parent).copied() else {
                    *a = None;
                    continue;
                };
                let local = match cd.prop(ar, "CFrame") {
                    Some(Variant::CFrame(cf)) => Xform::from_cframe(&cf).orthonormalized(),
                    _ => Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY },
                };
                self.hums.foreign_att.insert(ar, (spart, local));
            }
            self.hums.foreign.insert(r, m);
        }
    }

    /// Assemblies the player's client simulates (SetNetworkOwner(player),
    /// the vehicle it sits in): their movers act with the values the client
    /// has, as in Studio, where the owner's own DataModel drives them (probe
    /// T13: the LocalScript sets the vehicle's VectorForce.Force; the server
    /// never sees it, and the vehicle accelerates at F / m all the same).
    pub fn set_owned_movers(
        &mut self,
        server: &Document,
        cd: &Document,
        s2c: &rustudio_core::RefMap,
        c2s: &rustudio_core::RefMap,
        owned: &[Ref],
    ) {
        self.hums.owned_movers.clear();
        self.hums.owned_descs.clear();
        self.hums.owned_rapier_joints.clear();
        self.hums.foreign.clear();
        self.hums.foreign_descs.clear();
        self.hums.foreign_att.clear();
        if owned.is_empty() {
            self.hums.client_driven_joints.clear();
            self.hums.last_client_joint_props.clear();
            return;
        }
        let Some(cws) = cd.workspace() else { return };
        let mut asms: HashSet<_> = owned.iter().filter_map(|r| self.parts.get(r).and_then(|p| p.asm)).collect();
        if asms.is_empty() {
            self.hums.client_driven_joints.clear();
            self.hums.last_client_joint_props.clear();
            return;
        }
        // Expand ownership across connected joint constraints (wheels, steering
        // knuckles, suspension arms) so the whole vehicle mechanism is included.
        if !self.joint_cons.is_empty() {
            let mut edges: Vec<(u32, u32)> = Vec::new();
            for &r in &self.joint_cons {
                let (Some(a0), Some(a1)) = (ref_prop(server, r, "Attachment0"), ref_prop(server, r, "Attachment1")) else {
                    continue;
                };
                let (Some(p0), Some(p1)) = (attachment_part(server, a0), attachment_part(server, a1)) else {
                    continue;
                };
                if let (Some(m0), Some(m1)) = (
                    self.parts.get(&p0).and_then(|p| p.asm),
                    self.parts.get(&p1).and_then(|p| p.asm),
                ) {
                    if m0 != m1 {
                        edges.push((m0, m1));
                    }
                }
            }
            for _ in 0..4 {
                let mut grew = false;
                for &(m0, m1) in &edges {
                    if asms.contains(&m0) && asms.insert(m1) {
                        grew = true;
                    } else if asms.contains(&m1) && asms.insert(m0) {
                        grew = true;
                    }
                }
                if !grew {
                    break;
                }
            }
        }
        let list: Vec<Ref> = self
            .movers
            .iter()
            .filter(|(_, m)| self.parts.get(&m.part).and_then(|p| p.asm).is_some_and(|a| asms.contains(&a)))
            .map(|(r, _)| *r)
            .collect();
        for r in list {
            let Some(cr) = s2c.get(&r) else { continue };
            let Some(mut m) = read_mover(cd, cws, *cr) else { continue };
            let Some(sp) = c2s.get(&m.part).copied() else { continue };
            m.part = sp;
            let mut ok = true;
            for a in [&mut m.att0, &mut m.att1] {
                if let Some(ar) = *a {
                    match c2s.get(&ar) {
                        Some(s) => *a = Some(*s),
                        None => ok = false,
                    }
                }
            }
            if ok {
                self.movers.insert(r, m);
                self.hums.owned_movers.insert(r);
            }
        }
        // The solver's connector for each, from the client's values (studio_constraints).
        if self.studio.is_some() {
            let owned: Vec<Ref> = self.hums.owned_movers.iter().copied().collect();
            for r in owned {
                let Some(cr) = s2c.get(&r).copied() else { continue };
                self.hums.desc_remap.clear();
                let parts = ["Attachment0", "Attachment1"]
                    .iter()
                    .filter_map(|n| match cd.prop(cr, n) {
                        Some(rbx_dom_weak::types::Variant::Ref(a)) if !a.is_none() => cd.dom.get_by_ref(a).map(|i| i.parent()),
                        _ => None,
                    })
                    .chain(cd.dom.get_by_ref(cr).map(|i| i.parent()))
                    .collect::<Vec<_>>();
                for cp in parts {
                    if let Some(sp) = c2s.get(&cp) {
                        self.hums.desc_remap.insert(cp, *sp);
                    }
                }
                if let Some(d) = self.studio_desc(cd, cws, cr) {
                    self.hums.owned_descs.insert(r, d);
                }
            }
            self.hums.desc_remap.clear();
        }
        // Movers created on the client (only in `cd`, not replicated from the
        // server) on any part of an assembly this player owns (e.g. a LocalScript
        // putting BodyThrust / BodyVelocity / BodyAngularVelocity on a car).
        let asm_parts: Vec<Ref> = asms
            .iter()
            .filter_map(|id| self.asms.get(id))
            .flat_map(|a| a.parts.iter().copied())
            .collect();
        for sp in asm_parts {
            let Some(&cp) = s2c.get(&sp) else { continue };
            let local_movers: Vec<Ref> = cd
                .dom
                .descendants_of(cp)
                .filter(|i| is_mover_class(&i.class))
                .map(|i| i.referent())
                .filter(|cr| !c2s.contains_key(cr))
                .collect();
            for cr in local_movers {
                if self.studio.is_some() {
                    self.hums.desc_remap.clear();
                    self.hums.desc_remap.insert(cp, sp);
                    for n in ["Attachment0", "Attachment1"] {
                        if let Some(rbx_dom_weak::types::Variant::Ref(a)) = cd.prop(cr, n) {
                            if !a.is_none() {
                                if let Some(ap) = cd.dom.get_by_ref(a).map(|i| i.parent()) {
                                    if let Some(&sap) = c2s.get(&ap) {
                                        self.hums.desc_remap.insert(ap, sap);
                                    }
                                }
                            }
                        }
                    }
                    if let Some(desc) = self.studio_desc(cd, cws, cr) {
                        self.hums.foreign_descs.push((cr, desc));
                    }
                    self.hums.desc_remap.clear();
                } else {
                    let Some(mut m) = read_mover(cd, cws, cr) else { continue };
                    let Some(msp) = c2s.get(&m.part).copied() else { continue };
                    m.part = msp;
                    for a in [&mut m.att0, &mut m.att1] {
                        let Some(ar) = *a else { continue };
                        if let Some(s) = c2s.get(&ar) {
                            *a = Some(*s);
                            continue;
                        }
                        let parent = cd.dom.get_by_ref(ar).map(|i| i.parent()).unwrap_or_else(Ref::none);
                        let Some(spart) = c2s.get(&parent).copied() else {
                            *a = None;
                            continue;
                        };
                        let local = match cd.prop(ar, "CFrame") {
                            Some(Variant::CFrame(cf)) => Xform::from_cframe(&cf).orthonormalized(),
                            _ => Xform { pos: Vec3::ZERO, rot: Mat3::IDENTITY },
                        };
                        self.hums.foreign_att.insert(ar, (spart, local));
                    }
                    self.hums.foreign.insert(cr, m);
                }
            }
        }
        // Joint constraints (HingeConstraint, CylindricalConstraint, etc.) on
        // client-owned mechanisms whose motor/servo/spring properties a LocalScript
        // (e.g. A-Chassis or mobile car scripts) edited on the client document.
        const JOINT_CLIENT_PROPS: [&str; 18] = [
            "Enabled",
            "ActuatorType",
            "AngularActuatorType",
            "AngularVelocity",
            "MotorMaxTorque",
            "MotorMaxAcceleration",
            "MotorMaxAngularAcceleration",
            "TargetAngle",
            "ServoMaxTorque",
            "AngularResponsiveness",
            "Velocity",
            "MotorMaxForce",
            "TargetPosition",
            "ServoMaxForce",
            "LinearResponsiveness",
            "Stiffness",
            "Damping",
            "FreeLength",
        ];
        let mut owned_joint_refs: HashSet<Ref> = HashSet::default();
        let joint_list: Vec<Ref> = self.joint_cons.iter().copied().collect();
        for r in joint_list {
            let (Some(a0), Some(a1)) = (ref_prop(server, r, "Attachment0"), ref_prop(server, r, "Attachment1")) else {
                continue;
            };
            let (Some(p0), Some(p1)) = (attachment_part(server, a0), attachment_part(server, a1)) else {
                continue;
            };
            let in_owned = self.parts.get(&p0).and_then(|p| p.asm).is_some_and(|a| asms.contains(&a))
                || self.parts.get(&p1).and_then(|p| p.asm).is_some_and(|a| asms.contains(&a));
            if !in_owned {
                continue;
            }
            owned_joint_refs.insert(r);
            let Some(&cr) = s2c.get(&r) else { continue };
            let cur_client: Vec<Option<rbx_dom_weak::types::Variant>> =
                JOINT_CLIENT_PROPS.iter().map(|&k| cd.prop(cr, k)).collect();
            let client_edited = match self.hums.last_client_joint_props.get(&r) {
                Some(prev) => *prev != cur_client,
                None => false,
            };
            self.hums.last_client_joint_props.insert(r, cur_client);
            if client_edited {
                self.hums.client_driven_joints.insert(r);
            }
            if !self.hums.client_driven_joints.contains(&r) {
                continue;
            }
            self.hums.owned_movers.insert(r);
            self.hums.desc_remap.clear();
            for n in ["Attachment0", "Attachment1"] {
                if let Some(rbx_dom_weak::types::Variant::Ref(a)) = cd.prop(cr, n) {
                    if !a.is_none() {
                        if let Some(ap) = cd.dom.get_by_ref(a).map(|i| i.parent()) {
                            if let Some(&sap) = c2s.get(&ap) {
                                self.hums.desc_remap.insert(ap, sap);
                            }
                        }
                    }
                }
            }
            if self.studio.is_some() {
                if let Some(d) = self.studio_desc(cd, cws, cr) {
                    self.hums.owned_descs.insert(r, d);
                }
            } else if bool_prop(cd, cr, "Enabled", true) {
                if let Some(class) = cd.class_of(cr) {
                    if let Some(jd) = self.joint_data(cd, cr, &class) {
                        self.hums.owned_rapier_joints.insert(r, jd);
                    }
                }
            }
            self.hums.desc_remap.clear();
        }
        self.hums.client_driven_joints.retain(|r| owned_joint_refs.contains(r));
        self.hums.last_client_joint_props.retain(|r, _| owned_joint_refs.contains(r));
    }

    /// An Anchored HumanoidRootPart holds the character where its root is
    /// (Studio 0.747: a server PivotTo of a player's character with the root
    /// anchored stays there, 5 studs up, in Freefall, for as long as it is
    /// anchored); the controller's forces and gravity move nothing. None lets
    /// it go again. A seated character is the seat's.
    pub fn anchor_humanoid(&mut self, model: Ref, at: Option<Xform>) {
        let Some(hb) = self.hums.by_model.get(&model) else { return };
        if hb.seat.is_some() {
            return;
        }
        let body = hb.body;
        match at {
            Some(root_at) => {
                if let Some(b) = self.world.bodies.get_mut(body) {
                    if !b.is_kinematic() {
                        b.set_linvel(rp::Vector::ZERO, true);
                        b.set_angvel(rp::Vector::ZERO, true);
                        b.set_body_type(rp::RigidBodyType::KinematicPositionBased, true);
                    }
                    if *b.position() != pose(&root_at) {
                        b.set_position(pose(&root_at), true);
                    }
                    b.set_next_kinematic_position(pose(&root_at));
                    b.set_linvel(rp::Vector::ZERO, true);
                    b.set_angvel(rp::Vector::ZERO, true);
                }
                if let Some(h) = self.hums.by_model.get_mut(&model) {
                    h.anchored = true;
                    h.shown = None;
                    h.hold = None;
                }
            }
            None => {
                if !hb.anchored {
                    return;
                }
                if let Some(b) = self.world.bodies.get_mut(body) {
                    b.set_body_type(rp::RigidBodyType::Dynamic, true);
                }
                if let Some(h) = self.hums.by_model.get_mut(&model) {
                    h.anchored = false;
                }
            }
        }
    }

    /// Sitting is a weld into the seat's assembly (SPEC §3): on an anchored
    /// seat the character is held where the SeatWeld puts its root; on a
    /// loose one a fixed joint makes the two move as one.
    pub fn seat_humanoid(&mut self, model: Ref, seat: Option<(Ref, Xform)>) {
        let Some(hb) = self.hums.by_model.get(&model) else { return };
        let body = hb.body;
        let had = hb.seat;
        match seat {
            None => {
                if let Some((_, j)) = had {
                    if let Some(j) = j {
                        self.world.impulse_joints.remove(j, true);
                    }
                    if let Some(b) = self.world.bodies.get_mut(body) {
                        b.set_body_type(rp::RigidBodyType::Dynamic, true);
                    }
                }
                if let Some(h) = self.hums.by_model.get_mut(&model) {
                    h.seat = None;
                }
            }
            Some((part, root_at)) => {
                let seat_body = self.body_of(part).filter(|b| self.world.bodies.get(*b).is_some_and(|b| b.is_dynamic()));
                match seat_body {
                    None => {
                        if let Some(b) = self.world.bodies.get_mut(body) {
                            if !b.is_kinematic() {
                                // Zeroed while still dynamic: rapier ignores set_linvel on a
                                // position-based kinematic body and only its own step rewrites
                                // it from the move, which RUSTUDIO_SOLVER=studio never runs —
                                // the walk's velocity stayed through the seated phase and the
                                // character left the seat with it (T12_seat103.5 / 104).
                                b.set_linvel(rp::Vector::ZERO, true);
                                b.set_angvel(rp::Vector::ZERO, true);
                                b.set_body_type(rp::RigidBodyType::KinematicPositionBased, true);
                            }
                            b.set_next_kinematic_position(pose(&root_at));
                            b.set_linvel(rp::Vector::ZERO, true);
                            b.set_angvel(rp::Vector::ZERO, true);
                        }
                        // RUSTUDIO_SOLVER=studio: welded to an anchored seat the character is
                        // part of the seat's anchored assembly, at seat · C0 · C1⁻¹. The
                        // kinematic target alone never got there (the body stayed where Seated
                        // began, 0.8 stud off the seat's centre on Seat_103, and left the seat
                        // from there: SEATJUMP_103 landed with its outer floor rays on the
                        // ground, 0.8 stud into the seat, T12_seat103.5 / 104).
                        if self.studio.is_some() {
                            if let Some(b) = self.world.bodies.get_mut(body) {
                                if *b.position() != pose(&root_at) {
                                    b.set_position(pose(&root_at), true);
                                }
                            }
                        }
                        if let Some(h) = self.hums.by_model.get_mut(&model) {
                            h.seat = Some((part, None));
                        }
                    }
                    Some(sb) => {
                        if let Some((p, Some(j))) = had {
                            let alive = p == part
                                && self.world.impulse_joints.get(j).is_some_and(|ij| {
                                    (ij.body1() == sb && ij.body2() == body)
                                        || (ij.body1() == body && ij.body2() == sb)
                                });
                            if alive {
                                return;
                            }
                        }
                        if let Some((_, Some(j))) = had {
                            self.world.impulse_joints.remove(j, true);
                        }
                        let Some(a) = self.world.bodies.get(sb) else { return };
                        let seat_pose = *a.position();
                        let seat_linvel = gv(a.linvel());
                        let seat_angvel = gv(a.angvel());
                        let seat_com = gv(a.center_of_mass());
                        let f1 = seat_pose.inverse() * pose(&root_at);
                        if let Some(bm) = self.world.bodies.get_mut(body) {
                            bm.set_body_type(rp::RigidBodyType::Dynamic, true);
                            bm.set_position(pose(&root_at), true);
                            let h_com = gv(bm.center_of_mass());
                            bm.set_linvel(rv(seat_linvel + seat_angvel.cross(h_com - seat_com)), true);
                            bm.set_angvel(rv(seat_angvel), true);
                        }
                        let joint = rp::FixedJointBuilder::new()
                            .local_frame1(f1)
                            .local_frame2(rp::Pose::IDENTITY)
                            .contacts_enabled(false);
                        let j = self.world.impulse_joints.insert(sb, body, joint, true);
                        if let Some(h) = self.hums.by_model.get_mut(&model) {
                            h.seat = Some((part, Some(j)));
                            h.seat_local = f1;
                            h.shown = None;
                        }
                    }
                }
            }
        }
    }

    /// The character's current part pairs (Touched, seats). The small contact
    /// margin keeps a resting collision alive when the solver separates its shapes.
    pub fn humanoid_touching(&self, model: Ref) -> HashSet<(Ref, Ref)> {
        let Some(h) = self.hums.by_model.get(&model) else { return HashSet::default() };
        let own: HashSet<rp::ColliderHandle> = h.parts.iter().map(|p| p.collider).collect();
        let qp = self.world.query_pipeline();
        let mut out: HashSet<(Ref, Ref)> = HashSet::default();
        for p in &h.parts {
            let Some(c) = self.world.colliders.get(p.collider) else { continue };
            let aabb = rapier3d::parry::bounding_volume::BoundingVolume::loosened(&c.compute_aabb(), 0.1);
            let half = (aabb.maxs - aabb.mins) * 0.5;
            let centre = (aabb.maxs + aabb.mins) * 0.5;
            let probe = rp::Cuboid::new(half);
            for (hd, _) in qp.intersect_shape(rp::Pose::from_translation(centre), &probe) {
                if own.contains(&hd) {
                    continue;
                }
                // The AABB is coarse: keep what the part's own shape is
                // within 0.1 of (a resting contact keeps a small gap). A
                // part that doesn't collide (a limb the animation swings)
                // touches only what it overlaps: Studio's walking character
                // is seated by its leg entering a 2-stud seat, not by the
                // hand that swings past 0.12 beside it two frames earlier
                // (probe T12; the limbs' reach is the same in both, frame by
                // frame).
                let Some(other) = self.world.colliders.get(hd) else { continue };
                let slack = if c.is_sensor() { 0.0 } else { 0.1 };
                let close = rapier3d::parry::query::distance(c.position(), c.shape(), other.position(), other.shape())
                    .map(|d| d.distance <= slack)
                    .unwrap_or(true);
                if close {
                    if let Some(r) = self.by_collider.get(&hd) {
                        if *r != p.part {
                            out.insert((p.part, *r));
                        }
                    }
                }
            }
        }
        out
    }

    /// The character's active contacts with other assemblies: (world
    /// point, normal toward the character).
    fn humanoid_contacts(&self, model: Ref) -> Vec<(Vec3, Vec3)> {
        let mut out = Vec::new();
        let Some(h) = self.hums.by_model.get(&model) else { return out };
        for p in &h.parts {
            for pair in self.world.narrow_phase.contact_pairs_with(p.collider) {
                if !pair.has_any_active_contact() {
                    continue;
                }
                let other = if pair.collider1 == p.collider { pair.collider2 } else { pair.collider1 };
                if self.world.colliders.get(other).and_then(|c| c.parent()) == Some(h.body) {
                    continue;
                }
                let sign = if pair.collider1 == p.collider { -1.0 } else { 1.0 };
                let Some(c1) = self.world.colliders.get(pair.collider1) else { continue };
                let pose1 = *c1.position();
                for m in pair.manifolds() {
                    let n = gv(m.data.normal) * sign;
                    for c in m.points.iter().filter(|c| c.dist <= 0.0) {
                        out.push((gv(pose1 * c.local_p1), n));
                    }
                }
            }
        }
        out
    }

    /// Whether the Humanoid's sensor list (count) is non-empty: Studio
    /// asks level 1 while it is, Studio puts slot 3 = 1 on each listed part's body
    /// (STEP §3.7 [C3]/[C4]). Its writer is not found ([C4]: not the ladder sensor
    /// Studio, not Studio). On the studio path it is taken as
    /// empty: Studio's T10 pushes run at the pair's level-2 values (14.26 / 9.93 = the
    /// port's 14.263 / 9.877 with the list empty; with "touching something that moves"
    /// the character asks 1 and the pair runs at 14.81 / 11.91) — fitted to that
    /// recording (CHAR-NOTES round CHAR-4). `RUSTUDIO_HUM_LIST=moving` restores the
    /// stand-in there; the rapier path keeps it (`=ladder` empties it there too).
    pub fn humanoid_touching_moving(&self, model: Ref) -> bool {
        static EMPTY: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        if *EMPTY.get_or_init(|| match std::env::var("RUSTUDIO_HUM_LIST").as_deref() {
            Ok("ladder") => true,
            Ok("moving") => false,
            _ => crate::solver::kind() != crate::solver::SolverKind::Rapier,
        }) {
            return false;
        }
        let Some(h) = self.hums.by_model.get(&model) else { return false };
        for p in &h.parts {
            for pair in self.world.narrow_phase.contact_pairs_with(p.collider) {
                if !pair.has_any_active_contact() {
                    continue;
                }
                let other = if pair.collider1 == p.collider { pair.collider2 } else { pair.collider1 };
                let Some(c) = self.world.colliders.get(other) else { continue };
                if c.parent().and_then(|b| self.world.bodies.get(b)).is_some_and(|b| b.is_dynamic()) && c.parent() != Some(h.body) {
                    return true;
                }
            }
        }
        false
    }

    /// Whether a floor part is static (anchored, terrain): the arbiter's floor test.
    pub fn floor_static(&self, part: Option<Ref>) -> bool {
        match part.and_then(|p| self.body_of(p)) {
            None => true,
            Some(b) => !self.world.bodies.get(b).is_some_and(|b| b.is_dynamic()),
        }
    }

    pub fn humanoid_ctl(&mut self, model: Ref) -> Option<&mut HumCtl> {
        self.hums.by_model.get_mut(&model)?.ctl.as_mut()
    }

    pub fn set_humanoid_ctl(&mut self, model: Ref, ctl: Option<HumCtl>) {
        if let Some(h) = self.hums.by_model.get_mut(&model) {
            h.ctl = ctl;
        }
    }

    /// Body state for the frame's timestep arbiter. This calculation only
    /// needs mass and inertia, so no contact graph traversal is necessary.
    pub fn humanoid_body(&self, model: Ref) -> Option<Body> {
        self.humanoid_body_input(model, false)
    }

    /// Whether an active `BodyVelocity` or `LinearVelocity` mover drives this
    /// character's root assembly along world `[X, Z]` with nonzero horizontal `MaxForce`.
    fn humanoid_vel_mover_xz(&self, body: rp::RigidBodyHandle) -> [bool; 2] {
        let mut xz = [false, false];
        let eps = crate::humanoid::EPS;
        let eps2 = eps * eps;
        let mark_law = |law: &Law, xz: &mut [bool; 2]| match law {
            Law::BodyVelocity { max, .. } => {
                if max.x.abs() > eps {
                    xz[0] = true;
                }
                if max.z.abs() > eps {
                    xz[1] = true;
                }
            }
            Law::LinearVelocity { mode, line, t1, t2, planar_max, frame, limit, .. } => {
                let world = matches!(frame, Frame::World);
                let (has_x, has_z) = match limit {
                    Limit::None => (true, true),
                    Limit::Magnitude(f) => {
                        let on = f.abs() > eps;
                        (on, on)
                    }
                    Limit::PerAxis(v, _) => {
                        if world {
                            (v.x.abs() > eps, v.z.abs() > eps)
                        } else {
                            let on = v.x.abs() > eps || v.y.abs() > eps || v.z.abs() > eps;
                            (on, on)
                        }
                    }
                };
                match mode {
                    0 => {
                        if has_x || has_z {
                            if world {
                                if line.x.abs() > eps {
                                    xz[0] = true;
                                }
                                if line.z.abs() > eps {
                                    xz[1] = true;
                                }
                            } else if line.length_squared() > eps2 {
                                xz[0] = true;
                                xz[1] = true;
                            }
                        }
                    }
                    1 => {
                        let on = match planar_max {
                            Some(pm) => pm[0].abs() > eps || pm[1].abs() > eps,
                            None => has_x || has_z,
                        };
                        if on {
                            if world {
                                if t1.x.abs() > eps || t2.x.abs() > eps {
                                    xz[0] = true;
                                }
                                if t1.z.abs() > eps || t2.z.abs() > eps {
                                    xz[1] = true;
                                }
                            } else {
                                xz[0] = true;
                                xz[1] = true;
                            }
                        }
                    }
                    _ => {
                        if has_x {
                            xz[0] = true;
                        }
                        if has_z {
                            xz[1] = true;
                        }
                    }
                }
            }
            _ => {}
        };
        let mark_desc = |d: &crate::solver::joints::instance::Desc, xz: &mut [bool; 2]| {
            if !d.in_world || (d.a.body != Some(body) && d.b.body != Some(body)) {
                return;
            }
            use crate::solver::joints::instance::Class as SClass;
            match &d.class {
                SClass::BodyVelocity { max_force, .. } => {
                    if max_force.x.abs() > eps {
                        xz[0] = true;
                    }
                    if max_force.z.abs() > eps {
                        xz[1] = true;
                    }
                }
                SClass::LinearVelocity {
                    mode,
                    relative_to,
                    force_limit_mode,
                    limits,
                    max_force,
                    max_axes_force,
                    line_direction,
                    max_planar_axes_force,
                    primary_tangent,
                    secondary_tangent,
                    ..
                } => {
                    let world = *relative_to == 2;
                    let (has_x, has_z) = if !*limits {
                        (true, true)
                    } else if *force_limit_mode == 0 {
                        let on = max_force.abs() > eps;
                        (on, on)
                    } else if world {
                        (max_axes_force.x.abs() > eps, max_axes_force.z.abs() > eps)
                    } else {
                        let on = max_axes_force.x.abs() > eps
                            || max_axes_force.y.abs() > eps
                            || max_axes_force.z.abs() > eps;
                        (on, on)
                    };
                    match mode {
                        0 => {
                            if has_x || has_z {
                                if world {
                                    if line_direction.x.abs() > eps {
                                        xz[0] = true;
                                    }
                                    if line_direction.z.abs() > eps {
                                        xz[1] = true;
                                    }
                                } else if line_direction.length_squared() > eps2 {
                                    xz[0] = true;
                                    xz[1] = true;
                                }
                            }
                        }
                        1 => {
                            let on = if !*limits {
                                true
                            } else if *force_limit_mode == 1 {
                                max_planar_axes_force[0].abs() > eps
                                    || max_planar_axes_force[1].abs() > eps
                            } else {
                                max_force.abs() > eps
                            };
                            if on {
                                if world {
                                    if primary_tangent.x.abs() > eps || secondary_tangent.x.abs() > eps {
                                        xz[0] = true;
                                    }
                                    if primary_tangent.z.abs() > eps || secondary_tangent.z.abs() > eps {
                                        xz[1] = true;
                                    }
                                } else {
                                    xz[0] = true;
                                    xz[1] = true;
                                }
                            }
                        }
                        _ => {
                            if has_x {
                                xz[0] = true;
                            }
                            if has_z {
                                xz[1] = true;
                            }
                        }
                    }
                }
                _ => {}
            }
        };

        for (r, m) in &self.movers {
            if self.hums.owned_descs.contains_key(r) {
                continue;
            }
            if self.body_of(m.part) == Some(body) {
                mark_law(&m.law, &mut xz);
                if xz == [true, true] {
                    return xz;
                }
            }
        }
        for m in self.hums.foreign.values() {
            if self.body_of(m.part) == Some(body) {
                mark_law(&m.law, &mut xz);
                if xz == [true, true] {
                    return xz;
                }
            }
        }
        for (_, d) in &self.hums.foreign_descs {
            mark_desc(d, &mut xz);
            if xz == [true, true] {
                return xz;
            }
        }
        for d in self.hums.owned_descs.values() {
            mark_desc(d, &mut xz);
            if xz == [true, true] {
                return xz;
            }
        }
        xz
    }

    /// What Studio's force functions read off the root assembly.
    fn humanoid_body_input(&self, model: Ref, force: bool) -> Option<Body> {
        let h = self.hums.by_model.get(&model)?;
        let b = self.world.bodies.get(h.body)?;
        let p = *b.position();
        let xf = xform(&p);
        let mp = b.mass_properties().local_mprops;
        let li = mp.reconstruct_inertia_matrix();
        let li = Mat3::from_cols(
            Vec3::new(li.x_axis.x, li.x_axis.y, li.x_axis.z),
            Vec3::new(li.y_axis.x, li.y_axis.y, li.y_axis.z),
            Vec3::new(li.z_axis.x, li.z_axis.y, li.z_axis.z),
        );
        let inertia = xf.rot * li * xf.rot.transpose();
        let mass = b.mass();
        let (fx, tx) = self.hums.fext.get(&h.body).copied().unwrap_or((Vec3::ZERO, Vec3::ZERO));
        let hrp = h.ctl.as_ref().map(|c| c.hrp).unwrap_or(h.root);
        let hrp_xf = self.humanoid_part_pose(h, hrp).unwrap_or(xf);
        Some(Body {
            mass,
            rot: xf.rot,
            pos: xf.pos,
            v: gv(b.velocity_at_point(rv(xf.pos))),
            w: gv(b.angvel()),
            inertia,
            fext: fx + Vec3::new(0.0, -mass * self.gravity, 0.0),
            text: tx,
            hrp_up: hrp_xf.rot.y_axis,
            hrp_y: hrp_xf.pos.y,
            gravity: self.gravity,
            contacts: if force && h.ctl.as_ref().is_some_and(|ctl| ctl.hum.needs_force_contacts(xf.pos.y)) {
                self.humanoid_contacts(model)
            } else {
                Vec::new()
            },
            vel_mover_xz: self.humanoid_vel_mover_xz(h.body),
        })
    }

    /// Before each world step: every controlled character's force and
    /// torque, and the opposite force on a movable floor.
    pub(super) fn humanoid_forces(&mut self, h: f32) {
        self.ghosts_follow();
        self.hums.mid.colliders.clear();
        let mut models = std::mem::take(&mut self.hums.force_models);
        models.extend(self.hums.by_model.iter().filter_map(|(&model, hb)| hb.ctl.is_some().then_some(model)));
        for &model in &models {
            let Some(hb) = self.hums.by_model.get_mut(&model) else { continue };
            let handle = hb.body;
            let mut level = None;
            if let Some(sv) = self.studio.as_mut() {
                // RUSTUDIO_SOLVER=studio (Studio observations): the Humanoid's level
                // is its slot-3 request (Studio(body, req, 3), STEP
                // §3.7); the solver's arbiter combines it with the body's own slots 0,
                // 4, 6 and applies debounce and the rise rule. The forces are external
                // forces on the root body's accumulator ( /) added only on
                // the body's own solve tick (Studio, JOINT §3) and
                // integrated over that solve's dt = L·h (STEP §4.1a): one force function
                // call per own solve with k = L substeps of h (Studio; FInt
                // SimAdaptiveHumanoidPDControllerSubstepMultiplier live 1).
                // RUSTUDIO_SOLVER_LAB_SLOT3=L (harness, run_rustudio_play.py): Studio's tick
                // labs step the world with workspace:StepPhysics from Edit, where the
                // Humanoid's frame step does not refresh its slot-3 request: the recordings
                // walk at level 2 throughout, also pressed against a moving block where the
                // Play-mode arbiter (touching something that moves) asks for 1. L holds it.
                static LAB: std::sync::OnceLock<Option<u8>> = std::sync::OnceLock::new();
                let lab = *LAB.get_or_init(|| std::env::var("RUSTUDIO_SOLVER_LAB_SLOT3").ok().and_then(|v| v.parse().ok()));
                let req = match (lab, hb.ctl.as_ref()) {
                    (_, None) => 0,
                    (Some(l), Some(_)) => l,
                    (None, Some(c)) => c.level.max(1),
                };
                sv.set_level_request(handle, 3, req);
                let (lvl, own) = sv.next_solve(handle);
                hb.lvl = lvl;
                hb.span = if own { lvl } else { 0 };
                if !own {
                    continue;
                }
                level = Some(lvl);
            }
            let Some(body) = self.humanoid_body_input(model, true) else { continue };
            let Some(hb) = self.hums.by_model.get_mut(&model) else { continue };
            if let Some(lvl) = level {
                let Some(ctl) = hb.ctl.as_mut() else { continue };
                let step = ctl.step;
                if let Some(v) = ctl.swim {
                    if let Some(b) = self.world.bodies.get_mut(handle) {
                        b.set_linvel(rv(v), true);
                        if b.gravity_scale() != 0.0 {
                            b.set_gravity_scale(0.0, true);
                        }
                    }
                    continue;
                }
                let f = ctl.hum.force(&body, &step, lvl as u32, h);
                ctl.last = f;
                if crate::physics::hum_debug() {
                    eprintln!(
                        "HUMSTEP {} st={:?} lvl={} pos={:.3},{:.3},{:.3} v={:.4},{:.4},{:.4} F={:.1},{:.1},{:.1} dv={:.4},{:.4},{:.4}",
                        self.steps, ctl.hum.state, lvl, body.pos.x, body.pos.y, body.pos.z, body.v.x, body.v.y, body.v.z,
                        f.force.x, f.force.y, f.force.z, f.dv.x, f.dv.y, f.dv.z
                    );
                }
                let floor_part = ctl.floor_part;
                if let Some(b) = self.world.bodies.get_mut(handle) {
                    if f.dv != Vec3::ZERO {
                        let v = gv(b.linvel()) + f.dv;
                        b.set_linvel(rv(v), true);
                    }
                    b.add_force(rv(f.force), true);
                    b.add_torque(rv(f.torque), true);
                    if b.gravity_scale() != 1.0 {
                        b.set_gravity_scale(1.0, true);
                    }
                    self.pushed.insert(handle);
                }
                // The reaction on a loose floor: the same accumulator
                // rule on the floor's body, i.e. only on the floor's own solve tick.
                if let (Some((force, at)), Some(fp)) = (f.floor, floor_part) {
                    if let Some(fb) = self.body_of(fp).filter(|fb| *fb != handle) {
                        if let Some(sv) = self.studio.as_mut() {
                            sv.floor_touched(fb);
                        }
                        // The loose floor is solved at the character's level while the
                        // character stands on it: its slot-3 request is the character's
                        // (withdrawn when no character's floor reaction reaches it, below).
                        // **Fitted** to probe T23 (a 25.2 swing on four ropes with the R15
                        // character on it, Studio 0.747): with the swing at its own level 4
                        // the reaction landed on one tick in four and the swing lost speed
                        // (peaks 17.02 / 16.32 / 15.69 / 15.12 against Studio's 18.03 / 17.92
                        // / 17.80 / 17.70, a 0.05 s longer half-period, the root sliding 0.37
                        // on it against 0.25); with the character's level, 18.04 / 17.92 /
                        // 17.81 / 17.71 and 0.255. The empty swing matches Studio either way.
                        // Not read: which native call raises the floor's level.
                        if !self.hums.by_model.values().any(|h| h.body == fb) {
                            if let Some(sv) = self.studio.as_mut() {
                                sv.set_level_request(fb, 3, lvl);
                            }
                            self.hums.floor_levels.insert(fb, self.steps);
                        }
                        let due = self.studio.as_ref().is_some_and(|sv| sv.next_solve(fb).1);
                        if crate::physics::hum_debug() {
                            let fl = self.studio.as_ref().map(|sv| sv.next_solve(fb));
                            let fv = self.world.bodies.get(fb).map(|b| gv(b.linvel()));
                            eprintln!("HUMFLOORSV {} lvl={} floor={:?} due={} F={:.1},{:.1},{:.1} at={:.2},{:.2},{:.2} floor_v={:?} step_v={:?}", self.steps, lvl, fl, due,
                                force.x, force.y, force.z, at.x, at.y, at.z, fv, step.floor.map(|f| f.v));
                        }
                        if let Some(b) = self.world.bodies.get_mut(fb).filter(|b| b.is_dynamic() && due) {
                            b.add_force_at_point(rv(force), rv(at), true);
                            self.pushed.insert(fb);
                        }
                    }
                }
                continue;
            }
            // The level the frame's arbiter asked for takes effect at once
            // when it is lower (Studio, which arms the debounce) and,
            // when higher, on a tick the new level divides
            // once the debounce has run out.
            // The requests (Studio: the lowest nonzero of the seven):
            // the Humanoid's (slot 3, per frame) and the body's own from its
            // last solve (`body_arbiter`).
            let want = hb.arb.iter().copied().filter(|l| *l != 0).fold(hb.ctl.as_ref().map_or(1, |c| c.level.max(1)), u8::min);
            if want < hb.lvl {
                hb.lvl = want;
                hb.debounce = crate::humanoid::ARB_DEBOUNCE;
            } else if want > hb.lvl && hb.debounce < 1 && (self.steps + 1) % want as u64 == 0 {
                // Studio: (level + sub-tick) % new level == 0, i.e. on
                // the tick a solve of the new level is due, and that solve
                // spans the new level's ticks although the last level-1
                // solve was one tick ago: the body gains a tick of motion.
                // (Studio, T3_turn180_cap10: the frame the turn returns to
                // level 2, 60 ticks after it began, turns 0.1748 rad where
                // level 1 alone turns 0.166 and level 2 less.)
                hb.lvl = want;
                hb.rose = true;
            }
            let lvl = hb.lvl;
            let rose = hb.rose;
            // Level 2: the assembly solves on every 2nd tick, over 2h with
            // N = 2 substeps of h, and is out of the solver on
            // the tick in between (`MidSolve`). The world here steps at
            // 240 Hz: the solve's tick carries the whole impulse (force and
            // gravity twice) and, afterwards, the second h of motion
            // (`humanoid_solved`). The tick a level rises is such a solve too.
            let two = lvl == 2 && hb.seat.is_none() && !hb.ctl.as_ref().is_some_and(|c| c.swim.is_some());
            let between = two && !rose && self.steps % 2 != 0;
            hb.span = if between { 0 } else if two { 2 } else { 1 };
            if rose || self.steps % lvl as u64 == 0 {
                hb.debounce = (hb.debounce - lvl as i32).max(0);
            }
            if between {
                if let Some(b) = self.world.bodies.get_mut(handle) {
                    hb.hold = Some((*b.position(), gv(b.linvel()), gv(b.angvel())));
                    if b.gravity_scale() != 0.0 {
                        b.set_gravity_scale(0.0, true);
                    }
                }
                self.hums.mid.colliders.extend(hb.parts.iter().map(|p| p.collider));
                continue;
            }
            // A solve begins: the velocity it begins with.
            hb.ref_v = self.world.bodies.get(handle).map(|b| (gv(b.linvel()), gv(b.angvel())));
            hb.solve0 = self.world.bodies.get(handle).map(|b| (gv(b.center_of_mass()), quat_of(b.rotation())));
            hb.hits.clear();
            let Some(ctl) = hb.ctl.as_mut() else { continue };
            let step = ctl.step;
            if let Some(v) = ctl.swim {
                if let Some(b) = self.world.bodies.get_mut(handle) {
                    b.set_linvel(rv(v), true);
                    if b.gravity_scale() != 0.0 {
                        b.set_gravity_scale(0.0, true);
                    }
                }
                continue;
            }
            let (f, scale) = if two { (ctl.hum.force(&body, &step, 2, h), 2.0) } else { (ctl.hum.force(&body, &step, 1, h), 1.0) };
            ctl.last = f;
            if crate::physics::hum_debug() {
                eprintln!(
                    "HUMSTEP {} st={:?} lvl={} pos={:.3},{:.3},{:.3} v={:.4},{:.4},{:.4} F={:.1},{:.1},{:.1} s={} w={:.4},{:.4},{:.4} up={:.4},{:.4},{:.4}",
                    self.steps, ctl.hum.state, lvl, body.pos.x, body.pos.y, body.pos.z, body.v.x, body.v.y, body.v.z,
                    f.force.x, f.force.y, f.force.z, scale, body.w.x, body.w.y, body.w.z, body.rot.y_axis.x, body.rot.y_axis.y, body.rot.y_axis.z
                );
            }
            let floor_part = ctl.floor_part;
            if let Some(b) = self.world.bodies.get_mut(handle) {
                if f.dv != Vec3::ZERO {
                    let v = gv(b.linvel()) + f.dv;
                    b.set_linvel(rv(v), true);
                }
                b.add_force(rv(f.force * scale), true);
                b.add_torque(rv(f.torque * scale), true);
                if b.gravity_scale() != scale {
                    b.set_gravity_scale(scale, true);
                }
                self.pushed.insert(handle);
            }
            let f = crate::humanoid::Force { floor: f.floor.map(|(fl, at)| (fl * scale, at)), ..f };
            if crate::physics::hum_debug() && self.steps % 120 == 0 {
                let fb = floor_part.and_then(|fp| self.body_of(fp));
                eprintln!("HUMFLOOR step={} floor={:?} part={:?} body={:?} dyn={:?}", self.steps, f.floor, floor_part, fb,
                    fb.and_then(|b| self.world.bodies.get(b)).map(|b| (b.is_dynamic(), b.mass())));
            }
            if let (Some((force, at)), Some(fp)) = (f.floor, floor_part) {
                if let Some(fb) = self.body_of(fp) {
                    if fb != handle {
                        if let Some(b) = self.world.bodies.get_mut(fb) {
                            if b.is_dynamic() {
                                b.add_force_at_point(rv(force), rv(at), true);
                                self.pushed.insert(fb);
                            }
                        }
                    }
                }
            }
        }
        models.clear();
        self.hums.force_models = models;
        // A floor no character has stood on for a while (its level-1 solves span
        // one tick, its level-2 two): its slot-3 request goes (`floor_levels`).
        if !self.hums.floor_levels.is_empty() {
            let now = self.steps;
            let gone: Vec<rp::RigidBodyHandle> =
                self.hums.floor_levels.iter().filter(|(_, t)| now.saturating_sub(**t) > FLOOR_LEVEL_KEEP).map(|(b, _)| *b).collect();
            for b in gone {
                self.hums.floor_levels.remove(&b);
                if let Some(sv) = self.studio.as_mut() {
                    sv.set_level_request(b, 3, 0);
                }
            }
        }
        self.hums.fext.clear();
        self.apply_fluid_forces(h);
    }

    /// Rigid-body water buoyancy, water drag, and aerodynamic fluid forces
    /// (`Workspace.FluidForces == Experimental` & `BasePart.EnableFluidForces == true`)
    /// for unanchored non-humanoid `BasePart` assemblies.
    fn apply_fluid_forces(&mut self, h: f32) {
        let has_water = self.voxels.is_some();
        let aero_on = self.hums.fluid_forces_enabled
            && self.hums.air_density > 0.0
            && !self.hums.fluid_parts.is_empty();
        if (!has_water && !aero_on) || self.asms.is_empty() {
            return;
        }
        // Water density in Roblox physics units (Plastic = 0.7 floats, Concrete = 2.4 sinks).
        const WATER_DENSITY: f32 = 1.0;
        const WATER_LIN_DRAG: f32 = 3.0;
        const WATER_QUAD_CD: f32 = 0.8;
        const WATER_ANG_DRAG: f32 = 4.0;
        const AERO_CD: f32 = 1.05;
        // Conservative max step for adaptive level-4 stability clamp (4 * h = 1/60 s).
        let dt_stab = (4.0 * h).max(1.0e-4);
        let gravity = self.gravity;
        let air_density = self.hums.air_density;
        let global_wind = self.hums.global_wind;

        let mut forces: Vec<(rp::RigidBodyHandle, Vec3, Vec3)> = Vec::new();
        for asm in self.asms.values() {
            let Some(b) = self.world.bodies.get(asm.body) else { continue };
            if !b.is_dynamic() || b.is_sleeping() {
                continue;
            }
            let body_pose = *b.position();
            let body_mass = b.mass();
            if body_mass <= 1.0e-6 {
                continue;
            }
            let com = gv(b.center_of_mass());
            let mut f_total = Vec3::ZERO;
            let mut t_total = Vec3::ZERO;
            let mut f_drag_total = Vec3::ZERO;
            let mut t_drag_total = Vec3::ZERO;
            let mut max_rel_speed = 0.0_f32;
            let mut max_sub_frac = 0.0_f32;

            for &part_ref in &asm.parts {
                let Some(pb) = self.parts.get(&part_ref) else { continue };
                let Some(col) = self.world.colliders.get(pb.collider) else { continue };
                let local_pose = col.position_wrt_parent().copied().unwrap_or(pb.local);
                let world_pose = body_pose * local_pose;
                let aabb = col.shape().compute_aabb(&world_pose);
                let mins = gv(aabb.mins);
                let maxs = gv(aabb.maxs);
                let ext = (maxs - mins).max(Vec3::splat(1.0e-3));
                let center = (mins + maxs) * 0.5;
                let half_y = (ext.y * 0.5).max(1.0e-3);

                // 1. Water buoyancy & linear water drag.
                let mut sub_frac = 0.0_f32;
                if has_water {
                    let probe_bottom = Vec3::new(center.x, mins.y + half_y.min(0.1), center.z);
                    let surface_y = self.water_top(probe_bottom).or_else(|| self.water_top(center));
                    if let Some(water_y) = surface_y {
                        let depth = (water_y - mins.y).clamp(0.0, 2.0 * half_y);
                        sub_frac = (depth / (2.0 * half_y)).clamp(0.0, 1.0);
                        if sub_frac > 0.0 {
                            max_sub_frac = max_sub_frac.max(sub_frac);
                            let shape_vol = col.shape().mass_properties(1.0).mass();
                            let vol = if shape_vol > 1.0e-6 { shape_vol } else { ext.x * ext.y * ext.z };
                            let submerged_vol = vol * sub_frac;
                            let buoyancy_pt = Vec3::new(center.x, mins.y + 0.5 * depth, center.z);
                            let f_buoy = Vec3::new(0.0, submerged_vol * WATER_DENSITY * gravity, 0.0);
                            f_total += f_buoy;
                            t_total += (buoyancy_pt - com).cross(f_buoy);

                            let v_pt = gv(b.velocity_at_point(rv(buoyancy_pt)));
                            let speed = v_pt.length();
                            if speed > 1.0e-4 {
                                let dir = v_pt / speed;
                                let area = ext.y * ext.z * dir.x.abs()
                                    + ext.x * ext.z * dir.y.abs()
                                    + ext.x * ext.y * dir.z.abs();
                                let sub_area = area * sub_frac;
                                let raw_mag = WATER_LIN_DRAG * submerged_vol * speed
                                    + 0.5 * WATER_DENSITY * WATER_QUAD_CD * sub_area * speed * speed;
                                max_rel_speed = max_rel_speed.max(speed);
                                let f_drag = -dir * raw_mag;
                                f_drag_total += f_drag;
                                t_drag_total += (buoyancy_pt - com).cross(f_drag);
                            }
                        }
                    }
                }

                // 2. Aerodynamics (Workspace.FluidForces == Experimental & BasePart.EnableFluidForces).
                if aero_on && sub_frac < 1.0 && self.hums.fluid_parts.contains(&part_ref) {
                    let v_pt = gv(b.velocity_at_point(rv(center)));
                    let v_rel = v_pt - global_wind;
                    let speed = v_rel.length();
                    if speed > 1.0e-4 {
                        let dir = v_rel / speed;
                        let area = if let Some(cuboid) = col.shape().as_cuboid() {
                            let s = gv(cuboid.half_extents) * 2.0;
                            let rot = xform(&world_pose).rot;
                            s.y * s.z * rot.x_axis.dot(dir).abs()
                                + s.x * s.z * rot.y_axis.dot(dir).abs()
                                + s.x * s.y * rot.z_axis.dot(dir).abs()
                        } else if let Some(ball) = col.shape().as_ball() {
                            std::f32::consts::PI * ball.radius * ball.radius
                        } else {
                            ext.y * ext.z * dir.x.abs()
                                + ext.x * ext.z * dir.y.abs()
                                + ext.x * ext.y * dir.z.abs()
                        };
                        let exposed = 1.0 - sub_frac;
                        let rho = air_density * (-center.y.max(0.0) / 33381.0).exp();
                        let raw_mag = 0.5 * rho * AERO_CD * area * exposed * speed * speed;
                        max_rel_speed = max_rel_speed.max(speed);
                        let f_aero = -dir * raw_mag;
                        f_drag_total += f_aero;
                        t_drag_total += (center - com).cross(f_aero);
                    }
                }
            }

            // Clamp total assembly linear drag (not per-part) so multi-part assemblies cannot oscillate/explode.
            let drag_mag = f_drag_total.length();
            let max_drag = 0.5 * body_mass * max_rel_speed / dt_stab;
            if drag_mag > max_drag && drag_mag > 1.0e-6 {
                let scale = max_drag / drag_mag;
                f_drag_total *= scale;
                t_drag_total *= scale;
            }
            f_total += f_drag_total;
            t_total += t_drag_total;

            // Angular water drag damping for submerged assemblies.
            if max_sub_frac > 0.0 {
                let w = gv(b.angvel());
                if w.length_squared() > 1.0e-8 {
                    let mp = b.mass_properties().local_mprops;
                    let li = mp.reconstruct_inertia_matrix();
                    let li = Mat3::from_cols(
                        Vec3::new(li.x_axis.x, li.x_axis.y, li.x_axis.z),
                        Vec3::new(li.y_axis.x, li.y_axis.y, li.y_axis.z),
                        Vec3::new(li.z_axis.x, li.z_axis.y, li.z_axis.z),
                    );
                    let rot = xform(&body_pose).rot;
                    let inertia = rot * li * rot.transpose();
                    t_total -= inertia * w * (WATER_ANG_DRAG * max_sub_frac);
                }
            }

            if (f_total.length_squared() > 1.0e-12 || t_total.length_squared() > 1.0e-12)
                && f_total.is_finite()
                && t_total.is_finite()
            {
                forces.push((asm.body, f_total, t_total));
            }
        }

        for (handle, f, t) in forces {
            if let Some(b) = self.world.bodies.get_mut(handle) {
                b.add_force(rv(f), false);
                b.add_torque(rv(t), false);
                self.pushed.insert(handle);
            }
        }
    }

    /// The floor under a character for the controller (Studio via
    /// `find_floor`) with the floor's velocity, friction mix and solidity.
    pub fn humanoid_floor<S: std::hash::BuildHasher>(
        &self,
        doc: &Document,
        model: Ref,
        root: Vec3,
        rot: Quat,
        sh: &HumShape,
        had_floor: bool,
        own: &std::collections::HashSet<Ref, S>,
    ) -> Option<(Floor, Option<Ref>)> {
        let f = self.find_floor(root, rot, sh, had_floor, own)?;
        let (v, w) = match f.part {
            Some(p) => self.floor_velocity(doc, p, f.point),
            None => (Vec3::ZERO, Vec3::ZERO),
        };
        let mu = match f.part {
            Some(p) => self.floor_mix(doc, p, f.point),
            None => mech::PART_FRICTION,
        };
        let my_mass = self.humanoid_mass(model).unwrap_or(0.0);
        let solid = match f.part.and_then(|p| self.body_of(p)) {
            None => true,
            Some(fb) => match self.world.bodies.get(fb) {
                Some(b) if b.is_dynamic() => b.mass() >= SOLID_FLOOR_MASS_MULT * my_mass,
                _ => true,
            },
        };
        Some((Floor { y: f.y, point: f.point, normal: f.normal, v, w, mu, solid }, f.part))
    }

    /// Studio's friction mix of a floor with the character's Plastic
    ///: (f·w + 0.3·1) / (w + 1),
    /// the floor's material (terrain: the voxel's) or its custom properties.
    fn floor_mix(&self, doc: &Document, part: Ref, at: Vec3) -> f32 {
        let props = if doc.class_of(part).is_some_and(|c| c == "Terrain") {
            let name = self
                .terrain_material_under(at + Vec3::Y * 0.1)
                .map(rustudio_core::terrain::material_name)
                .unwrap_or("Grass");
            rustudio_core::mech::PhysicalProperties::for_material(name)
        } else if let Some((f, w)) = self.link.friction_of(part) {
            // A client part's stand-in or copy (physics_client_link.rs): the server's
            // document doesn't have it.
            rustudio_core::mech::PhysicalProperties { friction: f, friction_weight: w, ..rustudio_core::mech::PhysicalProperties::for_material("Plastic") }
        } else {
            crate::physics::phys_props(doc, part)
        };
        let plastic = rustudio_core::mech::PhysicalProperties::for_material("Plastic");
        let wsum = props.friction_weight + plastic.friction_weight;
        if wsum <= crate::humanoid::EPS {
            return 0.0;
        }
        (props.friction * props.friction_weight + plastic.friction * plastic.friction_weight) / wsum
    }
}

/// FInt SolidFloorMassMultTenth 50 / 10.
const SOLID_FLOOR_MASS_MULT: f32 = crate::humanoid::SOLID_FLOOR_MASS_MULT;

/// A body's inverse inertia tensor in world axes.
pub(super) fn world_inv_inertia(b: &rp::RigidBody) -> Mat3 {
    let li = b.mass_properties().local_mprops.reconstruct_inertia_matrix();
    let li = Mat3::from_cols(
        Vec3::new(li.x_axis.x, li.x_axis.y, li.x_axis.z),
        Vec3::new(li.y_axis.x, li.y_axis.y, li.y_axis.z),
        Vec3::new(li.z_axis.x, li.z_axis.y, li.z_axis.z),
    );
    let rot = xform(b.position()).rot;
    let w = rot * li * rot.transpose();
    if w.determinant().abs() > 1.0e-12 { w.inverse() } else { Mat3::ZERO }
}

/// A rapier rotation as glam's.
fn quat_of(r: &rp::Rotation) -> glam::Quat {
    glam::Quat::from_xyzw(r.x, r.y, r.z, r.w)
}

/// Studio: how much of a box [lo, hi] (about the centre of mass) is
/// still covered by the same box moved by v and turned by w over t: the
/// moved box's centre is R·c + v·t, its half extents |R|·e (R the turn
/// w·t, Studio), the overlap's volume over the box's.
fn box_kept(lo: Vec3, hi: Vec3, v: Vec3, w: Vec3, t: f32) -> f32 {
    let r = glam::Mat3::from_quat(glam::Quat::from_scaled_axis(w * t));
    let c = (hi + lo) * 0.5;
    let e = (hi - lo) * 0.5;
    let ra = glam::Mat3::from_cols(r.x_axis.abs(), r.y_axis.abs(), r.z_axis.abs());
    let c2 = r * c + v * t;
    let e2 = ra * e;
    let (lo2, hi2) = (c2 - e2, c2 + e2);
    let o = (hi.min(hi2) - lo.max(lo2)).max(Vec3::ZERO);
    let vol = (hi - lo).x * (hi - lo).y * (hi - lo).z;
    if vol <= 0.0 {
        return 0.0;
    }
    o.x * o.y * o.z / vol
}
