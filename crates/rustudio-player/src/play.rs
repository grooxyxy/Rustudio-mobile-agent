//! Play (F5), Run (F8) and Stop (Shift+F5).
//!
//! Play runs two DataModels like a Roblox test session: the **server** (a
//! deep copy of the edit DataModel, running Scripts and physics) and one
//! **client** (a replicated copy without ServerStorage / ServerScriptService
//! contents, running LocalScripts). Server changes stream to the client
//! every frame; client changes stay local, except the character, which the
//! client owns (its movement is written to both sides). Remotes carry calls
//! across. Run (F8) is the server alone. Stop restores the edit DataModel.
//!
//! While a session runs, the editor shows one side (`showing`); the other
//! waits in `other_doc`. Each tick puts the server in front, works, and puts
//! the chosen side back.

use std::collections::{HashMap, HashSet};

use glam::{Mat3, Vec3};
use mlua::Value;
use rbx_dom_weak::types::{Ref, Variant};
use rbx_dom_weak::{ustr, InstanceBuilder};

use crate::game::{Game, GameHost};
use rustudio_render::camera::{Camera, CameraMode};
use rustudio_core::doc::{self, Document};
use rustudio_core::log::Level;
use rustudio_engine::gui::{GuiArg, GuiEvent};
use rustudio_engine::ltypes::LEnumItem;
use rustudio_core::math::Xform;
use rustudio_core::mech;
use rustudio_physics::physics::{CharBody, Physics, PhysicsFrame, PhysicsJob, StepResult};
use rustudio_engine::replicate::{self, RepMap};
use rustudio_core::body::State;
use rustudio_engine::rig::{self, Rig, RigType};
use rustudio_engine::runtime::signal_timing::SignalMode;
use rustudio_engine::runtime::{RemoteKind, RepOp, RunMode, Runtime, Side, World};
use rustudio_render::scene::f32_of;

#[path = "play_game.rs"]
pub mod game;
#[path = "play_drag.rs"]
mod drag_input;
#[path = "play_humanoid.rs"]
mod hum_glue;
#[path = "play_npc.rs"]
mod npc;

/// The player's character (refs are server-side).
pub struct Character {
    pub model: Ref,
    /// Accessories the rig's attachments were last worked out for (unused:
    /// the Npcs journal reader redoes them, play_npc.rs `npc_journal`).
    pub accessories_seen: usize,
    /// Humanoid.FloorMaterial as last written (Enum.Material value).
    pub floor_material: u32,
    pub humanoid: Ref,
    pub rig: Rig,
    pub rig_type: RigType,
    pub body: CharBody,
    /// HumanoidRootPart centre above the capsule centre.
    root_lift: f32,
    pub yaw: f32,
    /// Velocity last frame (studs/s): what AssemblyLinearVelocity reports.
    pub velocity: Vec3,
    pub dead: bool,
    touching: HashSet<Ref>,
    touch_pairs: rustc_hash::FxHashSet<(Ref, Ref)>,
    /// What it touched when the seats last looked (a Seat sits whoever
    /// starts touching it, not whoever stands on it).
    seat_seen: HashSet<Ref>,
    pub state: State,
    landed_for: f32,
    last_speed: f32,
    /// Where the controller last put the HumanoidRootPart (a script moving
    /// it elsewhere teleports the character).
    last_root: Option<Xform>,
    /// The Seat / VehicleSeat it sits in (server ref).
    pub seat: Option<Ref>,
    /// The client copy's Humanoid.Sit last frame (the client owns its
    /// character: a LocalScript setting Sit = false gets up).
    client_sit: bool,
    /// What Studio's Humanoid controller knows of the body (round 22).
    pub shape: rustudio_physics::physics::HumShape,
    /// The last frame was a floating mode (swim, climb, mover, seat).
    hum_mode_left: bool,
    /// A wall the body was pushed into last frame (its outward normal):
    /// AutoRotate turns the body flush against it, as Studio's does.
    wall: Option<Vec3>,
    /// The root's forward tilt (radians, negative = looking down): a
    /// swimming Humanoid lies flat (Studio's root looks down while it swims).
    pitch: f32,
    /// Seconds before it may sit again after leaving a seat.
    seat_cooldown: f32,
    /// FallingDown / GettingUp / Ragdoll / Physics asked for by ChangeState.
    forced: Option<State>,
    /// Time in the forced state.
    forced_for: f32,
    /// Climbing / Swimming speed last reported (their events fire on change).
    last_move_speed: f32,
    /// The ladder sensor's last result (hit normal) and the updates left
    /// before FindLadder runs again (see `ladder_interval`).
    ladder: Option<Vec3>,
    ladder_wait: u8,
    /// Studio's Humanoid controller state (the dynamic body, play_humanoid.rs).
    dynamic: hum_glue::HumDyn,
    /// Parts welded onto the body after it spawned (play_npc.rs `npc_journal`):
    /// taken out of the loose simulation while they hang from it.
    pub(crate) carried: HashSet<Ref>,
}

/// FindLadder's period in a state, vtable : Running (and Landed,
/// Jumping) Studio → 2, Climbing and Freefall Studio → 0.
pub fn ladder_interval(state: State) -> u8 {
    if matches!(state, State::Climbing | State::Freefall) { 0 } else { 2 }
}

/// A change of seat this frame: Humanoid.Seated(active, seat).
struct SeatChange {
    active: bool,
    seat: Option<Ref>,
}

/// Which input decided the Play character's rig.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RigSource {
    /// The R15 / R6 picker in the test bar (an explicit choice wins).
    Picker,
    /// StarterPlayer.GameSettingsAvatar.
    Place,
    /// The signed-in person's avatar (playerAvatarType).
    Avatar,
    /// Nothing chose: rustudio's default.
    Default,
}

impl RigSource {
    pub fn label(self) -> &'static str {
        match self {
            RigSource::Picker => "picker",
            RigSource::Place => "place setting",
            RigSource::Avatar => "avatar",
            RigSource::Default => "default",
        }
    }
}

/// Maximum number of simultaneous simulated local clients in a Local Server / Play session.
pub const MAX_LOCAL_CLIENTS: usize = 4;

/// Which DataModel view the Play session is showing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PlayViewTarget {
    Server,
    Client(usize), // 0-based index (displayed as Client 1..N)
}

/// Per-client runtime, replicated DataModel, character, and local simulation state.
pub struct PlayClient {
    pub runtime: SideState,
    pub doc: Option<Document>,
    pub map: RepMap,
    pub player: Ref,
    pub character: Option<Character>,
    pub initial_spawn_frames: Option<u8>,
    pub respawn_at: Option<f64>,
    pub character_client_pending: Option<Ref>,
    pub handover: HashMap<Ref, rustudio_physics::physics::hum_body::Handover>,
    pub spawns: u32,
    pub client_joints: rustudio_physics::client_joints::ClientJoints,
    pub client_sim: rustudio_physics::physics::client::ClientSim,
    pub client_touches: Vec<(Ref, Ref, bool)>,
    pub own_client: std::cell::RefCell<Option<((u64, usize, u64), rustc_hash::FxHashSet<Ref>)>>,
    pub vehicle_engine_active: Option<Ref>,
    pub mouse_behavior: u32,
    pub mouse_icon: bool,
    pub cursor_image: Option<String>,
    pub camera_relative: bool,
    pub game: game::GameState,
}

/// One side's runtime and (while not entered) its World.
pub struct SideState {
    pub runtime: Runtime,
    world: Option<World>,
}

impl SideState {
    /// `f` on this side's World, entered or not.
    fn with_world<R>(&self, f: impl FnOnce(&World) -> R) -> Option<R> {
        match &self.world {
            Some(w) => Some(f(w)),
            None => self.runtime.world_mut().map(|w| f(&w)),
        }
    }
}

/// Physics is present during the simulation phases. While a worker owns it,
/// the editor and player viewport use the last published documents instead.
pub struct PlayPhysics(Option<Box<Physics>>);

impl std::ops::Deref for PlayPhysics {
    type Target = Physics;
    fn deref(&self) -> &Physics {
        self.0.as_deref().expect("physics is in flight")
    }
}

impl std::ops::DerefMut for PlayPhysics {
    fn deref_mut(&mut self) -> &mut Physics {
        self.0.as_deref_mut().expect("physics is in flight")
    }
}

impl PlaySession {
    /// Character/tool exclusions used by the mouse query during presentation.
    pub(super) fn physics_skip(&self) -> &rustc_hash::FxHashSet<Ref> {
        match &self.pending_frame {
            Some(pending) => &pending.skip,
            None => self.presentation.as_ref().map_or_else(|| &self.physics.skip, |view| &view.skip),
        }
    }
}

struct PlayFrameInput {
    mode: RunMode,
    dt: f32,
    realtime: bool,
    humanoids: Vec<(usize, hum_glue::HumFrameOut)>,
    local_input_edge: bool,
}

struct PlayKeys {
    focused: bool,
    keys: HashSet<String>,
    began: Vec<(String, bool)>,
    ended: Vec<(String, bool)>,
    perf_stats_toggle: bool,
}

pub(crate) struct PlayKeyboard {
    focused: bool,
    blocked: bool,
    textbox: bool,
    modifiers: egui::Modifiers,
    shift_tapped: bool,
    perf_stats_toggle: bool,
    no_ui: bool,
    shift: bool,
}

impl PlayKeyboard {
    pub(crate) fn read(ctx: &egui::Context, textbox: bool, no_ui: bool, shift: bool) -> Self {
        let (focused, modifiers, shift_tapped, perf_stats_toggle) = ctx.input(|i| {
            let taps = rustudio_engine::mouse_lock::shift_taps(false, &i.raw.events, i.modifiers.shift);
            let perf = i.raw.events.iter().any(|e| {
                matches!(
                    e,
                    egui::Event::Key {
                        key: egui::Key::F7,
                        pressed: true,
                        repeat: false,
                        modifiers,
                        ..
                    } if modifiers.ctrl && modifiers.shift
                )
            });
            (i.focused, i.modifiers, taps > 0, perf)
        });
        Self {
            focused,
            blocked: ctx.egui_wants_keyboard_input(),
            textbox,
            modifiers,
            shift_tapped,
            perf_stats_toggle,
            no_ui,
            shift,
        }
    }
}

struct PendingPlayFrame {
    input: PlayFrameInput,
    job: Option<PhysicsJob>,
    ready: Option<PhysicsFrame>,
    deferred_dt: f32,
    skip: rustc_hash::FxHashSet<Ref>,
}

/// What the server half of a finished Play tick hands its client half
/// (play.rs `finish_server_phase` / `finish_client_phase`).
struct ClientHumPhase {
    idx: usize,
    state_change: Option<(State, State)>,
    seat_change: Option<SeatChange>,
    move_event: Option<(&'static str, f32)>,
    running_speed: Option<f32>,
    humanoid_server: Option<Ref>,
    seat_server: Option<Ref>,
}

impl ClientHumPhase {
    fn fire_humanoid(&self, rt: &Runtime, h: Option<Ref>, seat: Option<Ref>, client: bool) {
        let Some(h) = h else { return };
        if let Some((old, new)) = self.state_change {
            let item = |s: State| {
                LEnumItem::from_name("HumanoidStateType", s.enum_name())
                    .and_then(|i| rustudio_engine::ltypes::enum_value(&rt.lua, i).ok())
                    .unwrap_or(Value::Nil)
            };
            rt.fire(h, "StateChanged", vec![item(old), item(new)]);
            match new {
                State::Jumping => rt.fire(h, "Jumping", vec![Value::Boolean(true)]),
                State::Freefall => rt.fire(h, "FreeFalling", vec![Value::Boolean(true)]),
                _ => {}
            }
            if old == State::Freefall {
                rt.fire(h, "FreeFalling", vec![Value::Boolean(false)]);
            }
            for (s, on) in [(old, false), (new, true)] {
                if matches!(s, State::FallingDown | State::GettingUp | State::Ragdoll) {
                    rt.fire(h, s.enum_name(), vec![Value::Boolean(on)]);
                }
                if client && s == State::PlatformStanding {
                    rt.fire(h, "PlatformStanding", vec![Value::Boolean(on)]);
                }
            }
        }
        if let Some(c) = &self.seat_change {
            let part = if c.active {
                seat.map(|s| rt.inst(s)).unwrap_or(Value::Nil)
            } else {
                Value::Nil
            };
            rt.fire(h, "Seated", vec![Value::Boolean(c.active), part]);
        }
        if let Some((ev, sp)) = self.move_event {
            rt.fire(h, ev, vec![Value::Number(sp as f64)]);
        }
        if let Some(sp) = self.running_speed {
            rt.fire(h, "Running", vec![Value::Number(sp as f64)]);
        }
    }
}

pub(crate) struct ServerPhase {
    mode: RunMode,
    dt: f32,
    realtime: bool,
    part_touches: Vec<(Ref, Ref, bool)>,
    character_touch_start: usize,
    client_only: HashSet<Ref>,
    velocities: rustc_hash::FxHashMap<Ref, Vec3>,
    state_names: HashMap<Ref, &'static str>,
    npc_events: Vec<npc::NpcEvent>,
    hum_phases: Vec<ClientHumPhase>,
    /// Humanoids that died, Players that asked for a new character
    /// (LoadCharacter), Player.Character writes (player, model).
    server_out: (Vec<Ref>, Vec<Ref>, Vec<(Ref, Ref)>),
}

impl ServerPhase {
    fn fire_npcs(&self, rt: &Runtime, map: Option<&rustudio_core::RefMap>) {
        let m = |r: Ref| match map {
            Some(m) => m.get(&r).copied(),
            None => Some(r),
        };
        for e in &self.npc_events {
            match e {
                npc::NpcEvent::State(h, old, new) => {
                    let Some(h) = m(*h) else { continue };
                    let item = |s: State| {
                        LEnumItem::from_name("HumanoidStateType", s.enum_name())
                            .and_then(|e| rustudio_engine::ltypes::enum_value(&rt.lua, e).ok())
                            .unwrap_or(Value::Nil)
                    };
                    rt.fire(h, "StateChanged", vec![item(*old), item(*new)]);
                    match new {
                        State::Jumping => rt.fire(h, "Jumping", vec![Value::Boolean(true)]),
                        State::Freefall => rt.fire(h, "FreeFalling", vec![Value::Boolean(true)]),
                        _ => {}
                    }
                    if *old == State::Freefall {
                        rt.fire(h, "FreeFalling", vec![Value::Boolean(false)]);
                    }
                    for (s, on) in [(*old, false), (*new, true)] {
                        if matches!(s, State::FallingDown | State::GettingUp | State::Ragdoll) {
                            rt.fire(h, s.enum_name(), vec![Value::Boolean(on)]);
                        }
                    }
                }
                npc::NpcEvent::Running(h, sp) => {
                    if let Some(h) = m(*h) {
                        rt.fire(h, "Running", vec![Value::Number(*sp as f64)]);
                    }
                }
                npc::NpcEvent::Move(h, ev, sp) => {
                    if let Some(h) = m(*h) {
                        rt.fire(h, ev, vec![Value::Number(*sp as f64)]);
                    }
                }
            }
        }
    }

    fn fire_touches(&self, rt: &Runtime, map: Option<&rustudio_core::RefMap>) {
        let m = |r: Ref| match map {
            Some(m) => m.get(&r).copied().or_else(|| self.client_only.contains(&r).then_some(r)),
            None => (!self.client_only.contains(&r)).then_some(r),
        };
        for (index, (a, b, started)) in self.part_touches.iter().enumerate() {
            let ev = if *started { "Touched" } else { "TouchEnded" };
            let character_touch = index >= self.character_touch_start;
            if let (Some(a), Some(b)) = (m(*a), m(*b)) {
                rt.fire(a, ev, vec![rt.inst(b)]);
                rt.fire(b, ev, vec![rt.inst(a)]);
                if *started {
                    rustudio_engine::rig::fire_humanoid_touched(rt, a, b);
                    if character_touch == map.is_some() {
                        rt.fire(a, "LocalSimulationTouched", vec![rt.inst(b)]);
                    }
                    if map.is_none() {
                        rt.fire(b, "LocalSimulationTouched", vec![rt.inst(a)]);
                    }
                } else {
                    rt.fire(a, "StoppedTouching", vec![rt.inst(b)]);
                    rt.fire(b, "StoppedTouching", vec![rt.inst(a)]);
                }
            }
        }
    }

}

pub struct PlaySession {
    pub mode: RunMode,
    /// Place content loads only Roblox content while this session lives
    /// (assets::place_content_allowed).
    _scripts_running: Option<rustudio_core::assets::ScriptsRunning>,
    pub(super) saved_doc: Option<Document>,
    saved_cam: Camera,
    saved_sel: Vec<Ref>,
    server: Option<SideState>,
    client: Option<SideState>,
    pub(super) presentation: Option<crate::play_worker::PlayView>,
    /// The DataModel not shown in the editor right now.
    other_doc: Option<Document>,
    /// Stored peer client slots (length 0 for Run, 1..=4 for Play).
    /// Slot `loaded_client` is `None` while checked out into the top-level fields.
    pub(crate) clients: Vec<Option<PlayClient>>,
    /// Total client count (0 for Run, 1..=4 for Play).
    pub client_count: usize,
    /// Current view target (Server or Client(idx)).
    pub active_view: PlayViewTarget,
    /// Active client index receiving live user input (0-based).
    pub active_client: usize,
    /// Client index currently checked out into PlaySession's top-level fields.
    pub(crate) loaded_client: usize,
    /// Latched `Workspace.AuthorityMode == Enum.AuthorityMode.Server` at Play start.
    pub server_authority: bool,
    /// Which DataModel the editor shows (Explorer, Properties, viewport).
    pub showing: Side,
    pub map: RepMap,
    pub physics: PlayPhysics,
    pending_frame: Option<PendingPlayFrame>,
    /// A tick whose server half the gameplay worker already ran while it
    /// waited for the display boundary (`play_worker_idle`), with the
    /// elapsed time its step deferred.
    server_phase: Option<(ServerPhase, f32)>,
    /// (server, client) `World::touch_rev` the physics' touch interest was built from.
    touch_seen: Option<(u64, u64)>,
    pub character: Option<Character>,
    /// The Player instance (server ref).
    pub player: Ref,
    initial_spawn_frames: Option<u8>,
    respawn_at: Option<f64>,
    /// A model a server script made the character (`adopt_character`) whose
    /// client half (the property, CharacterAdded, the camera) waits for it
    /// to replicate.
    character_client_pending: Option<Ref>,
    /// The dead character's parts the server took over (lane DEATH): server part → the
    /// client copy's interpolation buffer (physics::hum_body::Handover).
    handover: HashMap<Ref, rustudio_physics::physics::hum_body::Handover>,
    pub time: f64,
    keys_prev: HashSet<String>,
    /// Keys whose InputBegan was game-processed (pressed into a TextBox):
    /// their InputEnded is too.
    keys_processed: HashSet<String>,
    /// The OS window had focus last frame (UserInputService.WindowFocused).
    window_focused: bool,
    /// Joystick devices seen (sorted names; slot i = Enum.UserInputType.Gamepad(i+1))
    /// and when they were last scanned.
    gamepads: crate::gamepad::Gamepads,
    /// When the instance collector last ran (`collect_garbage`), and parts the
    /// engine itself took out of the tree (fallen) for it to free.
    gc_at: f64,
    engine_orphans: Vec<Ref>,
    /// RUSTUDIO_MEMSTATS: when the last line was printed, and frames since.
    memstats_at: f64,
    memstats_frames: u32,
    memstats_worst: f32,
    /// Places the parts of assemblies only the client has.
    client_joints: rustudio_physics::client_joints::ClientJoints,
    /// Places the parts of server-side AnimationController / anchored Humanoid rigs.
    server_joints: rustudio_physics::client_joints::ClientJoints,
    /// The client DataModel's own simulation (crates/rustudio-physics/src/physics_client.rs).
    client_sim: rustudio_physics::physics::client::ClientSim,
    /// Touch changes between the client world's parts (client refs), fired on
    /// the client in its next script phase: Studio fires Touched where the
    /// part is simulated, so a LocalScript's clones (a pot lid and
    /// ingredients) touch on their client.
    client_touches: Vec<(Ref, Ref, bool)>,
    /// Humanoid state transitions so far (shown in Output, read by the self-test).
    pub state_log: Vec<String>,
    /// Clicks, chat, tools, sounds and other in-game interaction.
    pub game: game::GameState,
    /// Mouse motion (pixels) and wheel notches over the game view since last frame.
    pub mouse_delta: glam::Vec2,
    /// Characters spawned so far (the first one keeps the joining Backpack).
    pub spawns: u32,
    pub mouse_moved: bool,
    pub mouse_move_processed: bool,
    pub wheel: f32,
    pub wheel_processed: bool,
    /// The client's UserInputService.MouseBehavior (0 Default, 1 LockCenter,
    /// 2 LockCurrentPosition) and MouseIconEnabled, read after its scripts ran.
    pub mouse_behavior: u32,
    pub mouse_icon: bool,
    /// The game's cursor image: UserInputService.MouseIcon, else the
    /// PlayerMouse's Icon (None = the system arrow).
    pub cursor_image: Option<String>,
    /// UserGameSettings.RotationType is CameraRelative (shift-lock, first person).
    pub camera_relative: bool,
    /// Server VehicleSeat ref that the engine itself drove with non-zero input
    /// on the previous frame (so releasing keyboard/gamepad/touch MoveDirection
    /// zeroes it, without clobbering client scripts like VehicleController/A-Chassis
    /// that write ThrottleFloat/SteerFloat directly).
    vehicle_engine_active: Option<Ref>,
    /// The other Humanoids in Workspace (NPCs), driven like the player's
    /// with the dynamic Humanoid (play_npc.rs).
    pub(crate) npcs: npc::Npcs,
    /// The client refs of the physics skip set (play_game.rs `own_parts`),
    /// with the fingerprint of the set and map sizes it was mapped from.
    pub(crate) own_client: std::cell::RefCell<Option<((u64, usize, u64), rustc_hash::FxHashSet<Ref>)>>,
    /// Reusable per-frame scratch buffers for Playtest hot loops.
    scratch_skip: rustc_hash::FxHashSet<Ref>,
    scratch_state_names: HashMap<Ref, &'static str>,
    scratch_map_s2c: rustudio_core::RefMap,
    scratch_velocities: rustc_hash::FxHashMap<Ref, Vec3>,
    scratch_part_touches: Vec<(Ref, Ref, bool)>,
    scratch_client_only: HashSet<Ref>,
    scratch_transient: rustc_hash::FxHashMap<(Ref, Ref), bool>,
}

impl PlaySession {
    pub(crate) fn push_state_log(&mut self, name: String) {
        const MAX_STATE_LOG: usize = 256;
        if self.state_log.len() >= MAX_STATE_LOG {
            let drop_n = self.state_log.len() + 1 - MAX_STATE_LOG;
            self.state_log.drain(0..drop_n);
        }
        self.state_log.push(name);
    }

    pub(super) fn new(mode: RunMode, saved_doc: Document, saved_cam: Camera, saved_sel: Vec<Ref>) -> Self {
        Self {
            npcs: Default::default(),
            own_client: Default::default(),
            scratch_skip: Default::default(),
            scratch_state_names: Default::default(),
            scratch_map_s2c: Default::default(),
            scratch_velocities: Default::default(),
            scratch_part_touches: Vec::new(),
            scratch_client_only: HashSet::new(),
            scratch_transient: Default::default(),
            mode,
            _scripts_running: None,
            saved_doc: Some(saved_doc),
            saved_cam,
            saved_sel,
            server: None,
            client: None,
            presentation: None,
            other_doc: None,
            clients: Vec::new(),
            client_count: 0,
            active_view: PlayViewTarget::Server,
            active_client: 0,
            loaded_client: 0,
            server_authority: false,
            showing: Side::Server,
            map: Default::default(),
            physics: PlayPhysics(None),
            pending_frame: None,
            server_phase: None,
            touch_seen: None,
            character: None,
            player: Ref::none(),
            initial_spawn_frames: None,
            respawn_at: None,
            character_client_pending: None,
            handover: HashMap::default(),
            time: 0.0,
            keys_prev: HashSet::new(),
            keys_processed: HashSet::new(),
            window_focused: true,
            gamepads: Default::default(),
            gc_at: 0.0,
            engine_orphans: Vec::new(),
            memstats_at: 0.0,
            memstats_frames: 0,
            memstats_worst: 0.0,
            client_joints: Default::default(),
            server_joints: Default::default(),
            client_sim: Default::default(),
            client_touches: Vec::new(),
            state_log: Vec::new(),
            game: Default::default(),
            mouse_delta: glam::Vec2::ZERO,
            spawns: 0,
            mouse_moved: false,
            mouse_move_processed: false,
            wheel: 0.0,
            wheel_processed: false,
            mouse_behavior: 0,
            mouse_icon: true,
            cursor_image: None,
            vehicle_engine_active: None,
            camera_relative: false,
        }
    }

    /// The server side's collector counts while its runtime isn't entered:
    /// (unparented instances watched, instances freed so far, instances with
    /// a Lua slot). The self-test's `gc` step reads these.
    pub fn gc_counts(&self) -> (usize, u64, usize) {
        let Some(server) = self.server.as_ref() else { return (0, 0, 0) };
        let (orphans, freed) = server
            .world
            .as_ref()
            .map(|w| (w.orphans.len(), w.freed))
            .unwrap_or_default();
        (orphans, freed, server.runtime.lua_slots())
    }

    /// The id of the DataModel not shown (the server's while the client is).
    pub fn other_doc_id(&self) -> Option<u64> {
        self.other_doc.as_ref().map(|d| d.id)
    }

    /// Swaps the currently checked-out client (`loaded_client`) back into
    /// `self.clients[loaded_client]` and checks out `self.clients[target]`
    /// into `PlaySession`'s top-level fields.
    /// Precondition: the server doc is in `Game::doc` (`server_front()`).
    pub(crate) fn swap_loaded_client(&mut self, target: usize) {
        if target == self.loaded_client || target >= self.clients.len() {
            return;
        }
        let Some(incoming) = self.clients[target].take() else {
            return;
        };
        if let Some(outgoing_runtime) = self.client.take() {
            let outgoing = PlayClient {
                runtime: outgoing_runtime,
                doc: self.other_doc.take(),
                map: std::mem::take(&mut self.map),
                player: std::mem::replace(&mut self.player, Ref::none()),
                character: self.character.take(),
                initial_spawn_frames: self.initial_spawn_frames.take(),
                respawn_at: self.respawn_at.take(),
                character_client_pending: self.character_client_pending.take(),
                handover: std::mem::take(&mut self.handover),
                spawns: std::mem::replace(&mut self.spawns, 0),
                client_joints: std::mem::take(&mut self.client_joints),
                client_sim: std::mem::take(&mut self.client_sim),
                client_touches: std::mem::take(&mut self.client_touches),
                own_client: std::mem::take(&mut self.own_client),
                vehicle_engine_active: self.vehicle_engine_active.take(),
                mouse_behavior: std::mem::replace(&mut self.mouse_behavior, 0),
                mouse_icon: std::mem::replace(&mut self.mouse_icon, true),
                cursor_image: self.cursor_image.take(),
                camera_relative: std::mem::replace(&mut self.camera_relative, false),
                game: std::mem::take(&mut self.game),
            };
            self.clients[self.loaded_client] = Some(outgoing);
        }
        self.client = Some(incoming.runtime);
        self.other_doc = incoming.doc;
        self.map = incoming.map;
        self.player = incoming.player;
        self.character = incoming.character;
        self.initial_spawn_frames = incoming.initial_spawn_frames;
        self.respawn_at = incoming.respawn_at;
        self.character_client_pending = incoming.character_client_pending;
        self.handover = incoming.handover;
        self.spawns = incoming.spawns;
        self.client_joints = incoming.client_joints;
        self.client_sim = incoming.client_sim;
        self.client_touches = incoming.client_touches;
        self.own_client = incoming.own_client;
        self.vehicle_engine_active = incoming.vehicle_engine_active;
        self.mouse_behavior = incoming.mouse_behavior;
        self.mouse_icon = incoming.mouse_icon;
        self.cursor_image = incoming.cursor_image;
        self.camera_relative = incoming.camera_relative;
        self.game = incoming.game;
        self.loaded_client = target;
    }

    /// Returns all player character models across all clients (loaded + stored).
    pub(crate) fn all_character_models(&self) -> Vec<Ref> {
        let mut out = Vec::with_capacity(self.client_count.max(1));
        if let Some(c) = &self.character {
            out.push(c.model);
        }
        for c in self.clients.iter().flatten() {
            if let Some(ch) = &c.character {
                out.push(ch.model);
            }
        }
        out
    }

    /// Returns all non-dead player character models across all clients.
    pub(crate) fn live_character_models(&self) -> Vec<Ref> {
        let mut out = Vec::with_capacity(self.client_count.max(1));
        if let Some(c) = &self.character {
            if !c.dead {
                out.push(c.model);
            }
        }
        for c in self.clients.iter().flatten() {
            if let Some(ch) = &c.character {
                if !ch.dead {
                    out.push(ch.model);
                }
            }
        }
        out
    }

    /// Writes a server-space rig pose to every client's DataModel.
    pub(crate) fn write_pose_all_clients(&mut self, pose: &[(Ref, Xform)]) {
        if let Some(cdoc) = self.other_doc.as_mut() {
            rig::write_pose(cdoc, pose, Some(&self.map.s2c));
        }
        for c in self.clients.iter_mut().flatten() {
            if let Some(cdoc) = c.doc.as_mut() {
                rig::write_pose(cdoc, pose, Some(&c.map.s2c));
            }
        }
    }
}

/// KeyCode names for the keys the play session reports to scripts. `all`
/// (no-UI runs, where the editor reserves no key) adds the keys the editor
/// keeps for itself or never reported: F5–F15, Slash.
fn key_name(k: egui::Key, all: bool) -> Option<&'static str> {
    use egui::Key::*;
    if all {
        match k {
            F5 => return Some("F5"),
            F6 => return Some("F6"),
            F7 => return Some("F7"),
            F8 => return Some("F8"),
            F9 => return Some("F9"),
            F10 => return Some("F10"),
            F11 => return Some("F11"),
            F12 => return Some("F12"),
            F13 => return Some("F13"),
            F14 => return Some("F14"),
            F15 => return Some("F15"),
            Slash => return Some("Slash"),
            _ => {}
        }
    }
    Some(match k {
        A => "A",
        B => "B",
        C => "C",
        D => "D",
        E => "E",
        F => "F",
        G => "G",
        H => "H",
        I => "I",
        J => "J",
        K => "K",
        L => "L",
        M => "M",
        N => "N",
        O => "O",
        P => "P",
        Q => "Q",
        R => "R",
        S => "S",
        T => "T",
        U => "U",
        V => "V",
        W => "W",
        X => "X",
        Y => "Y",
        Z => "Z",
        Space => "Space",
        ArrowUp => "Up",
        ArrowDown => "Down",
        ArrowLeft => "Left",
        ArrowRight => "Right",
        Num0 => "Zero",
        Num1 => "One",
        Num2 => "Two",
        Num3 => "Three",
        Num4 => "Four",
        Num5 => "Five",
        Num6 => "Six",
        Num7 => "Seven",
        Num8 => "Eight",
        Num9 => "Nine",
        Enter => "Return",
        Tab => "Tab",
        Escape => "Escape",
        Backspace => "Backspace",
        Delete => "Delete",
        F1 => "F1",
        F2 => "F2",
        F3 => "F3",
        F4 => "F4",
        Comma => "Comma",
        Period => "Period",
        Slash => "Slash",
        Minus => "Minus",
        Equals => "Equals",
        Semicolon => "Semicolon",
        Quote => "Quote",
        OpenBracket => "LeftBracket",
        CloseBracket => "RightBracket",
        Backslash => "BackSlash",
        Backtick => "Backquote",
        PageUp => "PageUp",
        PageDown => "PageDown",
        Home => "Home",
        End => "End",
        Insert => "Insert",
        _ => return None,
    })
}

fn new_side(mode: RunMode, side: Side, peer: bool, signal_mode: SignalMode) -> Result<SideState, String> {
    new_side_seeded(mode, side, peer, signal_mode, if side == Side::Server { 1 } else { 2 })
}

fn new_side_seeded(mode: RunMode, side: Side, peer: bool, signal_mode: SignalMode, seed: u64) -> Result<SideState, String> {
    let runtime = Runtime::new()?;
    runtime
        .install_side()
        .map_err(|e| rustudio_engine::runtime::describe_error(&e))?;
    rustudio_core::load_trace::mark("runtime: side installed");
    // --fixed-dt: this side's math.random / Random.new seeds, not the
    // VM's address and the time (crates/rustudio-core/src/sim_clock.rs).
    rustudio_engine::lua_bridge::seed_vm(&runtime.lua, seed);
    let mut world = World::new(Document::empty(), mode);
    world.doc = None;
    world.side = side;
    world.has_peer = peer;
    world.signal_mode = signal_mode;
    Ok(SideState {
        runtime,
        world: Some(world),
    })
}

impl Game {
    pub fn is_playing(&self) -> bool {
        self.play.is_some()
    }

    /// The edit document Play keeps while it runs (the plugin host's).
    /// The edit document Play keeps aside while it runs.
    pub fn play_saved_doc(&self) -> Option<&Document> {
        self.play.as_ref()?.saved_doc.as_ref()
    }

    pub fn play_saved_doc_mut(&mut self) -> Option<&mut Document> {
        self.play.as_mut()?.saved_doc.as_mut()
    }

    /// True while the editor shows the client of a Play session: mouse and
    /// keys go to the game's scripts.
    pub fn play_game_input(&self) -> bool {
        self.play.as_ref().is_some_and(|p| {
            p.mode == RunMode::Play && p.showing == Side::Client
        })
    }

    /// True while a Play session drives a character.
    pub fn play_has_character(&self) -> bool {
        self.play.as_ref().is_some_and(|p| {
            p.mode == RunMode::Play && p.presentation.as_ref().map_or_else(
                || p.character.as_ref().is_some_and(|c| !c.dead), |p| p.has_character,
            )
        })
    }

    /// Puts the server DataModel in `self.doc` (the client one in `other_doc`).
    pub(super) fn server_front(&mut self) {
        if let Some(s) = self.play.as_mut() {
            if s.showing == Side::Client {
                if let Some(other) = s.other_doc.as_mut() {
                    std::mem::swap(&mut self.doc, other);
                }
            }
        }
    }

    /// Undoes `server_front`.
    pub(super) fn shown_front(&mut self) {
        self.server_front();
    }

    /// Returns the currently viewed target (`Server` or `Client(idx)`), if playing.
    pub fn play_view_target(&self) -> Option<PlayViewTarget> {
        self.play.as_ref().map(|s| s.active_view)
    }

    /// Number of simulated clients in the current Play session (0 when stopped or RunMode::Run).
    pub fn play_client_count(&self) -> usize {
        self.play.as_ref().map(|s| s.client_count).unwrap_or(0)
    }

    /// True while playing a place with `Workspace.AuthorityMode == Enum.AuthorityMode.Server`.
    pub fn play_server_authority(&self) -> bool {
        self.play.as_ref().is_some_and(|s| s.server_authority)
    }

    /// True while a Play session can spawn an additional simulated local client (up to `MAX_LOCAL_CLIENTS`).
    pub fn can_add_play_client(&self) -> bool {
        self.play.as_ref().is_some_and(|s| {
            s.mode == RunMode::Play
                && s.client_count > 0
                && s.client_count + self.pending_play_add_clients() < MAX_LOCAL_CLIENTS
        })
    }

    /// Spawns an additional simulated local client in an active Play / Local Server session,
    /// creating its `Player` instance, firing `Players.PlayerAdded`, setting up its replicated
    /// `DataModel` and `PlayerScripts`, and scheduling its character rig spawn.
    pub fn add_play_client(&mut self, host: &mut dyn GameHost) -> bool {
        if self.play_thread.is_some() {
            return self.add_worker_client(host);
        }
        let Some((saved_loaded, new_idx)) = self.play.as_ref().and_then(|s| {
            if s.mode == RunMode::Play && !s.clients.is_empty() && s.clients.len() < MAX_LOCAL_CLIENTS {
                Some((s.loaded_client, s.clients.len()))
            } else {
                None
            }
        }) else {
            return false;
        };
        let new_total = new_idx + 1;
        self.server_front();
        // Flush any pending server ops to existing clients before snapshotting self.doc
        // for the incoming client so existing and new clients start from the same state.
        self.replicate_now();

        let signal_mode = SignalMode::of(&self.doc);
        let groups = self
            .play
            .as_ref()
            .and_then(|s| s.server.as_ref())
            .and_then(|sv| sv.world.as_ref())
            .map(|w| w.groups.clone());
        let arrival = self
            .play
            .as_ref()
            .and_then(|s| s.server.as_ref())
            .and_then(|sv| sv.world.as_ref())
            .and_then(|w| w.teleport_arrival.clone());
        let base_title = self
            .play
            .as_ref()
            .and_then(|s| s.saved_doc.as_ref())
            .map(|d| d.title.clone())
            .unwrap_or_else(|| self.doc.title.clone());

        let mut new_rt = match new_side_seeded(
            RunMode::Play,
            Side::Client,
            true,
            signal_mode,
            2 + new_idx as u64,
        ) {
            Ok(c) => c,
            Err(e) => {
                self.shown_front();
                self.error(format!("Could not start client {} runtime: {e}", new_idx + 1));
                return false;
            }
        };
        if let Some(w) = new_rt.world.as_mut() {
            if let Some(g) = groups {
                w.groups = g;
            }
            w.teleport_arrival = arrival;
        }

        let title = format!("{base_title} (Play: Client {})", new_idx + 1);
        let (mut cdoc, cmap) = replicate::initial_client(&self.doc, title);
        let _ = rustudio_core::doc::workspace_server_authority(&cdoc);
        let cs = prepare_client_core_scripts(&mut cdoc);

        if let Some(s) = self.play.as_mut() {
            s.clients.push(Some(PlayClient {
                runtime: new_rt,
                doc: Some(cdoc),
                map: cmap,
                player: Ref::none(),
                character: None,
                initial_spawn_frames: None,
                respawn_at: None,
                character_client_pending: None,
                handover: HashMap::default(),
                spawns: 0,
                client_joints: Default::default(),
                client_sim: Default::default(),
                client_touches: Vec::new(),
                own_client: Default::default(),
                vehicle_engine_active: None,
                mouse_behavior: 0,
                mouse_icon: true,
                cursor_image: None,
                camera_relative: false,
                game: Default::default(),
            }));
            s.client_count = s.clients.len();
            s.swap_loaded_client(new_idx);
        }

        self.with_side(Side::Client, |rt, _, _| {
            if let Err(e) = rt.bind_globals() {
                if let Some(mut w) = rt.world_mut() {
                    w.output
                        .push((Level::Error, rustudio_engine::runtime::describe_error(&e)));
                }
            }
        });
        self.with_side(Side::Client, |rt, _, _| host.load_plugins(rt));

        self.create_player_for(new_idx, new_total);
        if self.play.as_ref().is_some_and(|s| s.map.streaming()) {
            let (position, _) = self.character_spawn_point();
            if let Some(s) = &mut self.play {
                s.map.set_streaming_spawn(position);
            }
        }
        let player = self
            .play
            .as_ref()
            .map(|p| p.player)
            .unwrap_or_else(Ref::none);
        let backpack: Vec<Ref> = ["Backpack", "PlayerGui"]
            .iter()
            .filter_map(|c| self.doc.find_child(player, c))
            .flat_map(|f| self.server_scripts(Some(f)))
            .collect();

        // Replicate the new Player and its containers to all clients before PlayerAdded fires.
        self.replicate_now();

        let players = self.doc.find_child(self.doc.dom.root_ref(), "Players");
        let joined = self
            .doc
            .dom
            .descendants_of(player)
            .map(|i| i.referent())
            .collect();
        self.with_side(Side::Server, |rt, _, _| {
            if let Some(p) = players {
                rt.fire(p, "PlayerAdded", vec![rt.inst(player)]);
                rt.notify_parent(player, Ref::none(), p, joined);
            }
            for r in backpack {
                rt.start_collected(r);
            }
            rt.dispatch();
        });
        self.replicate_now();

        self.with_side(Side::Client, |rt, _, _| rt.warm_queries());
        self.setup_client_player(cs);
        if self.character_auto_loads() {
            if let Some(s) = self.play.as_mut() {
                s.initial_spawn_frames = Some(1);
            }
        }

        if let Some(s) = self.play.as_mut() {
            s.swap_loaded_client(saved_loaded);
        }
        self.shown_front();
        self.info(format!(
            "Added local client Player{} ({new_total} clients active)",
            new_idx + 1
        ));
        true
    }

    /// Switches the editor view to `Server` or a specific `Client(idx)` (0-based).
    pub fn show_play_target(&mut self, target: PlayViewTarget, host: &mut dyn GameHost) {
        if self.play_thread.is_some() {
            self.show_worker_target(target, host);
            return;
        }
        let Some(s) = self.play.as_ref() else { return };
        if s.active_view == target {
            return;
        }
        if let PlayViewTarget::Client(idx) = target {
            if idx >= s.clients.len() || s.clients.is_empty() {
                return;
            }
        }
        self.server_front();
        if let Some(s) = self.play.as_mut() {
            match target {
                PlayViewTarget::Server => {
                    s.active_view = PlayViewTarget::Server;
                    s.showing = Side::Server;
                }
                PlayViewTarget::Client(idx) => {
                    s.swap_loaded_client(idx);
                    s.active_client = idx;
                    s.active_view = PlayViewTarget::Client(idx);
                    s.showing = Side::Client;
                }
            }
        }
        self.shown_front();
        self.doc.selection.clear();
        self.scene = rustudio_render::scene::Scene::default();
        self.draw_cache = Default::default();
        self.vf_scene = rustudio_render::scene::Scene::viewport_frames();
        self.vf_draw_cache = Default::default();
        if let Some(renderer) = self.renderer.as_mut() {
            renderer.clear_items();
        }
        self.gui.on_document_changed();
        host.document_changed(&self.doc);
    }

    /// Switches the editor between the server's and the active client's DataModel.
    pub fn show_play_side(&mut self, side: Side, host: &mut dyn GameHost) {
        let target = match side {
            Side::Server => PlayViewTarget::Server,
            Side::Client => {
                let idx = self.play.as_ref().map(|s| s.active_client).unwrap_or(0);
                PlayViewTarget::Client(idx)
            }
        };
        self.show_play_target(target, host);
    }

    /// Runs `f` with one side's runtime entered (its DataModel lent to Lua).
    /// `peer` is the other side's DataModel. Must be called with the server
    /// in front. Output is tagged with the side.
    pub(crate) fn with_side<R>(
        &mut self,
        side: Side,
        f: impl FnOnce(&Runtime, Option<&Document>, &mut RepMap) -> R,
    ) -> Option<R> {
        let s = self.play.as_mut()?;
        struct ServerGuard<'a> {
            runtime: &'a Runtime,
            world_slot: &'a mut Option<World>,
            doc_slot: &'a mut Document,
            output: Vec<(rustudio_core::log::Level, String)>,
            restored: bool,
        }
        impl<'a> ServerGuard<'a> {
            fn restore(&mut self) {
                if self.restored {
                    return;
                }
                self.restored = true;
                let mut w = self.runtime.leave();
                if let Some(d) = w.doc.take() {
                    *self.doc_slot = d;
                }
                self.output = std::mem::take(&mut w.output);
                *self.world_slot = Some(w);
            }
        }
        impl<'a> Drop for ServerGuard<'a> {
            fn drop(&mut self) {
                self.restore();
            }
        }

        struct ClientGuard<'a> {
            runtime: &'a Runtime,
            world_slot: &'a mut Option<World>,
            doc_slot: &'a mut Option<Document>,
            output: Vec<(rustudio_core::log::Level, String)>,
            restored: bool,
        }
        impl<'a> ClientGuard<'a> {
            fn restore(&mut self) {
                if self.restored {
                    return;
                }
                self.restored = true;
                let mut w = self.runtime.leave();
                *self.doc_slot = w.doc.take();
                self.output = std::mem::take(&mut w.output);
                *self.world_slot = Some(w);
            }
        }
        impl<'a> Drop for ClientGuard<'a> {
            fn drop(&mut self) {
                self.restore();
            }
        }

        let (result, output) = match side {
            Side::Server => {
                let server = s.server.as_mut()?;
                let mut w = server.world.take()?;
                w.doc = Some(std::mem::replace(&mut self.doc, Document::placeholder()));
                server.runtime.enter(w);
                let mut guard = ServerGuard {
                    runtime: &server.runtime,
                    world_slot: &mut server.world,
                    doc_slot: &mut self.doc,
                    output: Vec::new(),
                    restored: false,
                };
                let r = f(guard.runtime, s.other_doc.as_ref(), &mut s.map);
                guard.restore();
                let out = std::mem::take(&mut guard.output);
                (r, out)
            }
            Side::Client => {
                let c = s.client.as_mut()?;
                let mut w = c.world.take()?;
                let Some(other_doc) = s.other_doc.take() else {
                    c.world = Some(w);
                    return None;
                };
                w.doc = Some(other_doc);
                c.runtime.enter(w);
                let mut guard = ClientGuard {
                    runtime: &c.runtime,
                    world_slot: &mut c.world,
                    doc_slot: &mut s.other_doc,
                    output: Vec::new(),
                    restored: false,
                };
                let r = f(guard.runtime, Some(&self.doc), &mut s.map);
                guard.restore();
                let out = std::mem::take(&mut guard.output);
                (r, out)
            }
        };
        let tag = side.label();
        // Run has only a server, and Studio still marks its lines Server
        // (the green bar).
        let in_session = self.play.is_some();
        for (level, text) in output {
            if in_session {
                self.push_log(level, format!("[{tag}] {text}"));
            } else {
                self.push_log(level, text);
            }
        }
        Some(result)
    }

    fn server_world(&mut self) -> Option<&mut World> {
        self.play.as_mut()?.server.as_mut()?.world.as_mut()
    }

    fn client_world(&mut self) -> Option<&mut World> {
        self.play.as_mut()?.client.as_mut()?.world.as_mut()
    }

    fn record(&mut self, op: RepOp) {
        if let Some(w) = self.server_world() {
            w.record(op);
        }
    }

    pub fn start_play(&mut self, mode: RunMode, host: &mut dyn GameHost, clear_output: bool, live_ids: Option<(u64, u64)>) {
        self.start_play_with_clients(mode, host, clear_output, live_ids, 1);
    }

    pub fn start_play_with_clients(&mut self, mode: RunMode, host: &mut dyn GameHost, clear_output: bool, live_ids: Option<(u64, u64)>, client_count: u8) {
        if self.play.is_some() {
            return;
        }
        self.edit_audio.stop_playback();
        // Proactively reclaim idle caches, limbo instances, and allocator pages before
        // clone_for_play duplicates the DataModel + Physics + Luau VMs (prevents OOM spikes
        // on 3-4 GB Android devices without changing any user quality settings).
        let rs = self.render_state.clone();
        self.trim_memory(rs.as_ref(), false);
        {
            let mut sh = rustudio_engine::gui::share();
            sh.core_menu_open = false;
            sh.selection_visible = false;
            sh.ui_nav_toggle_disabled = false;
            sh.fullscreen_req = None;
            sh.microprofiler_req = None;
            sh.saved_quality = None;
        }
        rustudio_core::load_trace::mark("play: start asked");
        // A play-testing teleport plays its destination instead of the edit
        // document, and its player arrives with the teleport's data.
        let teleport = self.teleport_to.take();
        rustudio_engine::play_teleport::clear_request();
        rustudio_engine::play_teleport::set_in_flight(false);
        // A teleport's destination plays with its own ids (not a Team Create
        // session's); the first Play records where the session began.
        let live_ids = match &teleport {
            Some(t) => Some((t.universe_id, t.place_id)),
            None => {
                self.play_origin = live_ids;
                live_ids
            }
        };
        // rustudio's per-session physics options (solver, spin guard, client
        // link): RUSTUDIO_* env, else the saved option, read once per Play.
        let solver = rustudio_core::rustudio_settings::latch_for_play();
        // Studio Settings > Output > Clear Output On Start, for runs a person
        // drives (harness logs and --log keep everything).
        if clear_output {
            self.log.clear();
            self.log_cleared = true;
            self.log_drained = 0;
        }
        // The local player is the signed-in account (identity and avatar),
        // as in Studio: a session check still running at Play is waited for.
        if mode == RunMode::Play {
            // Wait for the signed-in user's avatar before scripts start, even
            // when CharacterAutoLoads is false: scripts commonly call
            // Players:GetHumanoidDescriptionFromUserId in PlayerAdded for lobby
            // or class-preview rigs.
            let settle_wait = if cfg!(target_os = "android") {
                std::time::Duration::from_secs(2)
            } else {
                std::time::Duration::from_secs(20)
            };
            for (level, text) in self.account.settle_for_play(settle_wait, true) {
                self.push_log(level, text);
            }
        }
        let n_clients: usize = if mode == RunMode::Play { (client_count as usize).clamp(1, 4) } else { 0 };
        let two = n_clients > 0;
        // From before any script runs until the session ends: no local files
        // as place content (assets::place_content_allowed).
        let scripts_running = rustudio_core::assets::ScriptsRunning::new();
        // Cloud data stays in memory for any published place but the
        // scratch experience (domains::data::local_mode_for).
        let universe = live_ids
            .map(|(u, _)| u)
            .or_else(|| self.doc.cloud.as_ref().map(|o| o.universe_id))
            .unwrap_or(0);
        rustudio_engine::runtime::domains::data::PLAY_UNIVERSE
            .store(universe, std::sync::atomic::Ordering::Relaxed);
        if rustudio_engine::runtime::domains::data::local_mode_for(universe) && universe != 0 {
            self.push_log(
                rustudio_core::log::Level::Warn,
                format!(
                    "DataStores, MemoryStores and Messaging stay in memory for this Play \
                     (universe {universe} is a published game; Studio Settings > rustudio > \
                     Use live DataStores uses its real data)"
                ),
            );
        }
        if rustudio_core::rustudio_settings::live_data() {
            self.info("DataStores: live");
        }
        let play_doc = teleport.as_ref().map_or(&self.doc, |destination| &destination.doc);
        let signal_mode = SignalMode::of(play_doc);
        // The player's arrival (Player:GetJoinData) rides in each side's own
        // World: a process-wide one would be reset by any other session
        // starting meanwhile (the tests run Play sessions side by side).
        let arrival = teleport.as_ref().map(|t| t.arrival.clone());
        let mut server = match new_side(mode, Side::Server, two, signal_mode) {
            Ok(s) => s,
            Err(e) => {
                self.error(format!("Could not start the Luau runtime: {e}"));
                return;
            }
        };
        if let Some(w) = server.world.as_mut() {
            w.teleport_arrival = arrival.clone();
        }
        let mut client_runtimes: Vec<SideState> = Vec::with_capacity(n_clients);
        for idx in 0..n_clients {
            match new_side_seeded(mode, Side::Client, true, signal_mode, 2 + idx as u64) {
                Ok(mut c) => {
                    if let Some(w) = c.world.as_mut() {
                        w.teleport_arrival = arrival.clone();
                    }
                    client_runtimes.push(c);
                }
                Err(e) => {
                    self.error(format!("Could not start client {} runtime: {e}", idx + 1));
                    return;
                }
            }
        }
        rustudio_core::load_trace::mark("play: runtimes made");
        // (the destination stands in for the edit document until the
        // session's copy is made; the edit document is what Stop brings back)
        let mut edit_doc = teleport.map(|t| std::mem::replace(&mut self.doc, t.doc));
        let label = if two { "Play" } else { "Run" };
        let mut server_doc = self
            .doc
            .clone_for_play(format!("{} ({label}: Server)", self.doc.title));
        // Roblox's default PlayerModule, PlayerScriptsLoader and
        // RbxCharacterSounds join StarterPlayerScripts, as Studio does.
        // Every Roblox DataModel has these services, even when the file
        // doesn't list them (a place saved with only a Workspace).
        // Workspace (with Terrain and a CurrentCamera) and the other services
        // exist before any script runs, as in every Roblox DataModel.
        server_doc.ensure_services();
        // Players starts empty, as in Studio's Play: a live Team Create
        // DataModel holds the collaborators' Player objects (a live Place A session:
        // Players.testuser1), and copied along they were a phantom first
        // player that Place A's match spawned and placed instead of the real one.
        if let Some(players) = server_doc.find_child(server_doc.dom.root_ref(), "Players") {
            let stale: Vec<_> = server_doc
                .dom
                .get_by_ref(players)
                .map(|i| i.children().to_vec())
                .unwrap_or_default()
                .into_iter()
                .filter(|c| server_doc.dom.get_by_ref(*c).is_some_and(|i| i.class == "Player"))
                .collect();
            for c in stale {
                server_doc.dom.destroy(c);
            }
        }
        // A place opened from Roblox plays with its real ids, as in Studio
        // (an unpublished one keeps 0: runtime_ext's DataModel defaults).
        if let Some(o) = server_doc.cloud.clone() {
            let root = server_doc.dom.root_ref();
            if let Some(i) = server_doc.dom.get_by_ref_mut(root) {
                use rbx_dom_weak::{types::Enum, ustr};
                i.properties.insert(ustr("PlaceId"), Variant::Int64(o.place_id as i64));
                i.properties.insert(ustr("GameId"), Variant::Int64(o.universe_id as i64));
                i.properties.insert(ustr("CreatorId"), Variant::Int64(o.creator_id as i64));
                i.properties.insert(
                    ustr("CreatorType"),
                    Variant::Enum(Enum::from_u32(o.creator_type.enum_value())),
                );
                i.properties.insert(ustr("PlaceVersion"), Variant::Int32(o.version as i32));
            }
        }
        // Direct live joins have no REST CloudOrigin. Their session still
        // supplies the published identity required by game initialization.
        if let Some((universe, place)) = live_ids {
            let root = server_doc.dom.root_ref();
            if let Some(i) = server_doc.dom.get_by_ref_mut(root) {
                i.properties.insert(ustr("PlaceId"), Variant::Int64(place as i64));
                i.properties.insert(ustr("GameId"), Variant::Int64(universe as i64));
            }
        }
        rustudio_core::load_trace::mark("play: server DataModel copied");
        let defaults = if two {
            match rustudio_core::default_scripts::insert_player_scripts(&mut server_doc) {
                Ok(added) => added,
                Err(error) => {
                    self.error(format!("Could not load Studio PlayerModule for Play: {error}"));
                    Vec::new()
                }
            }
        } else {
            Vec::new()
        };
        // Tools saved in an NPC's hand: gripped as the session's DataModel loads (Handle
        // CanCollide false, tool_grip.rs), before the client's copy is made from it.
        rustudio_engine::tool_grip::grip_at_load(&mut server_doc);
        // Ensure RobloxReplicatedStorage + version RemoteFunctions exist before
        // initial_client so SettingsHub's GetServerVersionBlocking() maps 1:1.
        if two && rustudio_core::rustudio_settings::core_scripts() {
            let root = server_doc.dom.root_ref();
            let rrs = server_doc
                .find_child(root, "RobloxReplicatedStorage")
                .unwrap_or_else(|| {
                    server_doc
                        .dom
                        .insert(root, InstanceBuilder::new("RobloxReplicatedStorage").with_name("RobloxReplicatedStorage"))
                });
            for rf_name in ["GetServerVersion", "GetServerChannel"] {
                if server_doc.find_child(rrs, rf_name).is_none() {
                    server_doc
                        .dom
                        .insert(rrs, InstanceBuilder::new("RemoteFunction").with_name(rf_name));
                }
            }
        }
        let server_authority = rustudio_core::doc::workspace_server_authority(&server_doc);
        let mut client_docs: Vec<Document> = Vec::with_capacity(n_clients);
        let mut client_maps: Vec<RepMap> = Vec::with_capacity(n_clients);
        let mut core_scripts_list: Vec<Option<Result<(rustudio_core::core_scripts::Installed, String), String>>> =
            Vec::with_capacity(n_clients);
        for idx in 0..n_clients {
            let title = if n_clients > 1 {
                format!("{} ({label}: Client {})", self.doc.title, idx + 1)
            } else {
                format!("{} ({label}: Client)", self.doc.title)
            };
            let (mut cdoc, cmap) = replicate::initial_client(&server_doc, title);
            let _ = rustudio_core::doc::workspace_server_authority(&cdoc);
            let cs = prepare_client_core_scripts(&mut cdoc);
            client_docs.push(cdoc);
            client_maps.push(cmap);
            core_scripts_list.push(cs);
        }
        rustudio_core::load_trace::mark("play: client DataModel replicated");
        let saved_sel = std::mem::take(&mut edit_doc.as_mut().unwrap_or(&mut self.doc).selection);
        let saved_doc = std::mem::replace(&mut self.doc, server_doc);
        let saved_doc = edit_doc.take().unwrap_or(saved_doc);
        let mut physics = Physics::new(&mut self.doc);
        rustudio_core::load_trace::mark("play: physics built");
        self.info(format!("Physics solver: {}", solver.name()));
        // One collision-group table for the session: the server's scripts
        // set it, the client's queries and the physics read it.
        let groups = rustudio_core::collision_groups::shared_from_doc(&self.doc);
        if let Ok(mut g) = groups.lock() {
            if g.names().len() > 1 {
                g.version = g.version.max(1);
            }
        }
        if let Some(w) = server.world.as_mut() {
            w.groups = groups.clone();
            w.avatar = self.account.avatar().cloned();
        }
        for (idx, c) in client_runtimes.iter_mut().enumerate() {
            if let Some(w) = c.world.as_mut() {
                w.groups = groups.clone();
                if n_clients == 1 || idx == 0 {
                    w.avatar = self.account.avatar().cloned();
                }
            }
        }
        physics.groups = groups;
        let mut rt_iter = client_runtimes.into_iter();
        let mut doc_iter = client_docs.into_iter();
        let mut map_iter = client_maps.into_iter();
        let first_client = rt_iter.next();
        let first_doc = doc_iter.next();
        let first_map = map_iter.next().unwrap_or_default();
        let mut clients: Vec<Option<PlayClient>> = Vec::with_capacity(n_clients);
        if first_client.is_some() {
            clients.push(None); // Slot 0 is checked out into PlaySession top-level fields.
            for ((rt, cdoc), cmap) in rt_iter.zip(doc_iter).zip(map_iter) {
                clients.push(Some(PlayClient {
                    runtime: rt,
                    doc: Some(cdoc),
                    map: cmap,
                    player: Ref::none(),
                    character: None,
                    initial_spawn_frames: None,
                    respawn_at: None,
                    character_client_pending: None,
                    handover: HashMap::default(),
                    spawns: 0,
                    client_joints: Default::default(),
                    client_sim: Default::default(),
                    client_touches: Vec::new(),
                    own_client: Default::default(),
                    vehicle_engine_active: None,
                    mouse_behavior: 0,
                    mouse_icon: true,
                    cursor_image: None,
                    camera_relative: false,
                    game: Default::default(),
                }));
            }
        }
        self.play = Some(PlaySession {
            _scripts_running: Some(scripts_running),
            server: Some(server),
            client: first_client,
            other_doc: first_doc,
            clients,
            client_count: n_clients,
            active_view: PlayViewTarget::Server,
            active_client: 0,
            loaded_client: 0,
            server_authority,
            map: first_map,
            physics: PlayPhysics(Some(Box::new(physics))),
            gamepads: if two { crate::gamepad::Gamepads::new() } else { Default::default() },
            ..PlaySession::new(mode, saved_doc, self.cam.clone(), saved_sel)
        });
        self.add_chat_stub();
        // The menu's settings from earlier playtests (volume, camera
        // sensitivity, inverted): onto the mixer now, and onto the client's
        // UserGameSettings on its first tick.
        rustudio_engine::runtime::domains::services::set_keep_game_settings(self.keep_game_settings);
        if self.keep_game_settings {
            let saved = rustudio_core::game_settings::load();
            if let Some(v) = saved.volume {
                rustudio_engine::audio::set_master_global(v);
            }
            if let Some(s) = self.play.as_mut() {
                s.game.menu.lua.extend(saved.client_lua());
            }
        }
        if !defaults.is_empty() {
            self.info(format!(
                "Default player scripts from Studio: {}",
                defaults.join(", ")
            ));
        }
        self.scene = rustudio_render::scene::Scene::default();
        host.document_changed(&self.doc);
        self.info(match mode {
            RunMode::Play => "▶ Play: a server and a client are running; WASD + Space to move, Shift+F5 to stop",
            RunMode::Run => "▶ Run: server scripts and physics running (no client, no character), Shift+F5 to stop",
            RunMode::Edit => "",
        });

        let bind = |rt: &Runtime, _: Option<&Document>, _: &mut RepMap| {
            if let Err(e) = rt.bind_globals() {
                if let Some(mut w) = rt.world_mut() {
                    w.output
                        .push((Level::Error, rustudio_engine::runtime::describe_error(&e)));
                }
            }
        };
        self.with_side(Side::Server, bind);
        for idx in 0..n_clients {
            if let Some(s) = self.play.as_mut() {
                s.swap_loaded_client(idx);
            }
            self.with_side(Side::Client, bind);
        }
        if let Some(s) = self.play.as_mut() {
            s.swap_loaded_client(0);
        }
        rustudio_core::load_trace::mark("play: globals bound");
        // Studio loads every plugin again in the Play server and client
        // DataModels (measured: each copy runs with IsEdit false).
        self.with_side(Side::Server, |rt, _, _| host.load_plugins(rt));
        for idx in 0..n_clients {
            if let Some(s) = self.play.as_mut() {
                s.swap_loaded_client(idx);
            }
            self.with_side(Side::Client, |rt, _, _| host.load_plugins(rt));
        }
        if let Some(s) = self.play.as_mut() {
            s.swap_loaded_client(0);
        }
        self.with_side(Side::Server, |rt, _, _| rt.warm_queries());
        rustudio_core::load_trace::mark("play: server queries warmed");
        // Server scripts start first, as on a real server; players join
        // after (so Players:GetPlayers() is empty when they start).
        let server_scripts = self.server_scripts(None);
        self.with_side(Side::Server, |rt, _, _| {
            for r in server_scripts {
                rt.start_collected(r);
            }
            rt.dispatch();
        });
        rustudio_core::load_trace::mark("play: server scripts started");
        if two {
            self.server_head_start();
            let mut joined_players: Vec<(usize, Ref, Vec<Ref>)> = Vec::with_capacity(n_clients);
            for idx in 0..n_clients {
                if let Some(s) = self.play.as_mut() {
                    s.swap_loaded_client(idx);
                }
                self.create_player_for(idx, n_clients);
                if self.play.as_ref().is_some_and(|s| s.map.streaming()) {
                    let (position, _) = self.character_spawn_point();
                    if let Some(s) = &mut self.play {
                        s.map.set_streaming_spawn(position);
                    }
                }
                let player = self
                    .play
                    .as_ref()
                    .map(|p| p.player)
                    .unwrap_or_else(Ref::none);
                let backpack: Vec<Ref> = ["Backpack", "PlayerGui"]
                    .iter()
                    .filter_map(|c| self.doc.find_child(player, c))
                    .flat_map(|f| self.server_scripts(Some(f)))
                    .collect();
                joined_players.push((idx, player, backpack));
            }
            if let Some(s) = self.play.as_mut() {
                s.swap_loaded_client(0);
            }
            // Establish all Players and their containers in the join snapshot
            // across every client before server PlayerAdded writes arrive.
            self.replicate_now();
            let players = self.doc.find_child(self.doc.dom.root_ref(), "Players");
            for (_idx, player, backpack) in joined_players {
                let joined = self.doc.dom.descendants_of(player).map(|i| i.referent()).collect();
                self.with_side(Side::Server, |rt, _, _| {
                    if let Some(p) = players {
                        rt.fire(p, "PlayerAdded", vec![rt.inst(player)]);
                        rt.notify_parent(player, Ref::none(), p, joined);
                    }
                    for r in backpack {
                        rt.start_collected(r);
                    }
                    rt.dispatch();
                });
            }
            rustudio_core::load_trace::mark("play: player added");
            let auto_loads = self.character_auto_loads();
            for (idx, cs) in core_scripts_list.into_iter().enumerate() {
                if let Some(s) = self.play.as_mut() {
                    s.swap_loaded_client(idx);
                }
                self.with_side(Side::Client, |rt, _, _| rt.warm_queries());
                self.setup_client_player(cs);
                if auto_loads {
                    if let Some(s) = self.play.as_mut() {
                        s.initial_spawn_frames = Some(6);
                    }
                }
            }
            if let Some(s) = self.play.as_mut() {
                s.swap_loaded_client(0);
            }
            // Client CoreScripts startup ran synchronously after server scripts
            // started (still at s.time == 0, before frame 1). Re-anchor server
            // timer wall clocks so server waits do not burst-fire on frame 1.
            self.with_side(Side::Server, |rt, _, _| rt.reset_timer_walls());
            rustudio_core::load_trace::mark("play: client player set up");
            if !auto_loads {
                self.info("No character: Players.CharacterAutoLoads is false (a script's Player:LoadCharacter spawns one)");
            }
        }
        self.start_autoplay_sounds();
        // Studio shows the first client's view while playing.
        if two && self.play_shows_client {
            self.show_play_target(PlayViewTarget::Client(0), host);
        }
        rustudio_core::load_trace::mark("play: DataModels running");
    }

    /// Player.CharacterRemoving (on both sides) just before the old character
    /// goes, as Roblox does on respawn and LoadCharacter.
    fn fire_character_removing(&mut self, model: Ref) {
        self.fire_character_removing_on(model, true, true);
    }

    /// `fire_character_removing` on the sides asked for (a script's
    /// Player.Character write fired the server's itself).
    fn fire_character_removing_on(&mut self, model: Ref, server: bool, client: bool) {
        let Some((player, cplayer, cmodel)) = self.play.as_ref().map(|s| {
            (
                s.player,
                s.map.s2c.get(&s.player).copied(),
                s.map.s2c.get(&model).copied(),
            )
        }) else {
            return;
        };
        let cplayer = cplayer.filter(|_| client);
        if player.is_some() && server {
            self.with_side(Side::Server, |rt, _, _| {
                rt.fire(player, "CharacterRemoving", vec![rt.inst(model)]);
                rt.dispatch();
            });
        }
        if let (Some(cp), Some(cm)) = (cplayer, cmodel) {
            self.with_side(Side::Client, |rt, _, _| {
                rt.fire(cp, "CharacterRemoving", vec![rt.inst(cm)]);
                rt.dispatch();
            });
        }
    }

    /// Players.PlayerRemoving when Play stops (the player leaves the server),
    /// with one dispatch so handlers run before the session goes.
    fn fire_player_removing(&mut self) {
        let n_clients = self.play.as_ref().map(|s| s.clients.len()).unwrap_or(0);
        let saved_loaded = self.play.as_ref().map(|s| s.loaded_client).unwrap_or(0);
        for idx in 0..n_clients {
            if let Some(s) = self.play.as_mut() {
                s.swap_loaded_client(idx);
            }
            let Some((players, player, cplayers, cplayer)) = self.play.as_ref().map(|s| {
                let root = self.doc.dom.root_ref();
                let players = self.doc.find_child(root, "Players");
                (
                    players,
                    s.player,
                    players.and_then(|p| s.map.s2c.get(&p).copied()),
                    s.map.s2c.get(&s.player).copied(),
                )
            }) else {
                continue;
            };
            if let Some(ps) = players.filter(|_| player.is_some()) {
                self.with_side(Side::Server, |rt, _, _| {
                    rt.fire(ps, "PlayerRemoving", vec![rt.inst(player)]);
                    rt.dispatch();
                });
            }
            if let (Some(ps), Some(p)) = (cplayers, cplayer) {
                self.with_side(Side::Client, |rt, _, _| {
                    rt.fire(ps, "PlayerRemoving", vec![rt.inst(p)]);
                    rt.dispatch();
                });
            }
        }
        if let Some(s) = self.play.as_mut() {
            s.swap_loaded_client(saved_loaded);
        }
    }

    pub fn stop_play(&mut self, host: &mut dyn GameHost) {
        // (a teleport ends this session to start the destination's)
        let teleporting = self.teleport_to.is_some() || std::mem::take(&mut self.quiet_stop);
        if teleporting {
            self.quiet_stop = true;
        }
        self.stop_play_worker();
        self.quiet_stop = false;
        self.play_here = None;
        let rs = self.render_state.clone();
        self.trim_memory(rs.as_ref(), false);
        // Immediately clear play touch & grab state so no held thumbstick/jump,
        // leaked TouchOwner::Game finger, or camera look_grab lingers after Stop Play.
        self.touch.reset_for_play_stop();
        self.look_grab = None;
        self.game_grab = None;
        self.game_cursor_hidden = false;
        self.highlight_index = None;
        crate::emote_wheel::close();
        drag_input::reset();
        // A TextBox focused in Play (the chat bar) doesn't keep the
        // editor's keyboard after the session ends.
        self.gui.drop_focus();
        // A game's orthographic camera ends with the session.
        self.cam.ortho = None;
        self.cam.stretch = 1.0;
        if self.play.is_some() {
            self.wait_for_play_physics();
            if let Some(s) = self.play.as_mut() {
                s.pending_frame = None;
                s.server_phase = None;
            }
            self.server_front();
            self.fire_player_removing();
            // The Play DataModels' plugin copies unload with them, the
            // client's first (measured in Studio: PlayClient, then PlayServer).
            let n_clients = self.play.as_ref().map(|s| s.clients.len()).unwrap_or(0);
            for idx in 0..n_clients {
                if let Some(s) = self.play.as_mut() {
                    s.swap_loaded_client(idx);
                }
                self.with_side(Side::Client, |rt, _, _| host.unload_plugins(rt));
            }
            self.with_side(Side::Server, |rt, _, _| host.unload_plugins(rt));
        }
        rustudio_core::telemetry::flush();
        self.stop_all_sounds();
        {
            let mut sh = rustudio_engine::gui::share();
            sh.core_menu_open = false;
            sh.selection_visible = false;
            sh.ui_nav_toggle_disabled = false;
            sh.fullscreen_req = None;
            sh.microprofiler_req = None;
            sh.saved_quality = None;
        }
        self.play_starting = None;
        self.cam.basis = None;
        let Some(mut s) = self.play.take() else {
            return;
        };
        rustudio_physics::physics::clear_shared(self.doc.id);
        if let Some(other) = &s.other_doc {
            rustudio_physics::physics::clear_shared(other.id);
        }
        for c in s.clients.iter().flatten() {
            if let Some(doc) = &c.doc {
                rustudio_physics::physics::clear_shared(doc.id);
            }
        }
        if let Some(d) = s.saved_doc.take() {
            self.doc = d;
        }
        self.edit_audio.stop_playback();
        self.doc.discard_marks_for(doc::Reader::EditAudio);
        self.doc.selection = s.saved_sel.clone();
        self.cam = s.saved_cam.clone();
        self.scene = rustudio_render::scene::Scene::default();
        self.vf_scene = rustudio_render::scene::Scene::viewport_frames();
        self.vf_draw_cache = Default::default();
        self.draw_cache = Default::default();
        self.effects = Default::default();
        if let Some(renderer) = self.renderer.as_mut() {
            if let Some(rs) = rs.as_ref() {
                renderer.release_transient_targets(rs);
            }
            renderer.clear_items();
        }
        self.gui.clear_textures();
        self.gui.on_document_changed();
        self.assets.clear_memory();
        self.textures.trim();
        rustudio_render::skin::clear_caches();
        rustudio_physics::physics_mesh::clear_shape_cache();
        rustudio_physics::collision::clear_cache();
        rustudio_core::assets::clear_place_generated();
        rustudio_engine::runtime::clear_engine_caches();
        host.document_changed(&self.doc);
        if !teleporting {
            rustudio_engine::play_teleport::clear_request();
            rustudio_engine::play_teleport::set_in_flight(false);
        }
        if s.presentation.is_none() && !teleporting {
            self.info(format!(
                "■ Stopped after {:.1} s; the edit DataModel is back as it was",
                s.time
            ));
        }
        drop(s);
        #[cfg(target_os = "android")]
        rustudio_core::core_scripts::clear_patch_cache();
        rustudio_core::heap::trim();
    }

    /// Server Scripts to start: under Workspace and ServerScriptService
    /// (Legacy / Server RunContext), or within `under` only.
    fn server_scripts(&self, under: Option<Ref>) -> Vec<Ref> {
        let d = &self.doc;
        let root = d.dom.root_ref();
        let roots: Vec<Ref> = match under {
            Some(u) => vec![u],
            None => ["Workspace", "ServerScriptService"]
                .iter()
                .filter_map(|s| d.find_child(root, s))
                .collect(),
        };
        let mut out = Vec::new();
        for s in &roots {
            for i in d.dom.descendants_of(*s) {
                let client = rustudio_render::scene::enum_u32(d.prop(i.referent(), "RunContext")) == Some(2);
                if i.class == "Script" && !client && script_enabled(d, i.referent()) {
                    out.push(i.referent());
                }
            }
        }
        // RunContext Server Scripts run wherever they are (Studio's own
        // StarterPlayer.PlayerModule.InputSetup; a game's in ReplicatedStorage),
        // but not as templates in a container that copies them to players.
        if under.is_none() {
            for name in ["ReplicatedStorage", "ReplicatedFirst", "StarterPlayer", "Lighting", "SoundService", "Teams", "Chat", "TextChatService", "Players"] {
                let Some(svc) = d.find_child(root, name) else { continue };
                for i in d.dom.descendants_of(svc) {
                    let r = i.referent();
                    if i.class != "Script" || rustudio_render::scene::enum_u32(d.prop(r, "RunContext")) != Some(1) || !script_enabled(d, r) {
                        continue;
                    }
                    let mut p = i.parent();
                    let mut template = false;
                    while let Some(a) = d.dom.get_by_ref(p) {
                        if matches!(a.class.as_str(), "StarterPlayerScripts" | "StarterCharacterScripts") {
                            template = true;
                            break;
                        }
                        p = a.parent();
                    }
                    if !template {
                        out.push(r);
                    }
                }
            }
        }
        out
    }

    /// The local player's name: the signed-in account's, as in Studio; offline
    /// Studio's "Player" when signed out.
    pub fn player_name(&self) -> String {
        self.account.names().map_or_else(|| mech::PLAYER_NAME.to_string(), |n| n.0)
    }

    fn player_display_name(&self) -> String {
        self.account.names().map_or_else(|| mech::PLAYER_NAME.to_string(), |n| n.1)
    }

    /// Creates Players.Player1 on the server with Backpack and PlayerGui
    /// filled from StarterPack / StarterGui (both replicate to the client).
    /// Steps the server for 6 Heartbeat/PostSimulation ticks before client join
    /// (matching upstream TouseefX/rustudio 5daf91f) so instances created by
    /// server scripts in task.spawn / task.wait exist before LocalScripts run.
    fn server_head_start(&mut self) {
        const FRAMES: u32 = 6;
        let dt = 1.0 / 60.0;
        let root = self.doc.dom.root_ref();
        let run_service = self.doc.find_child(root, "RunService");
        self.with_side(Side::Server, |rt, _, _| {
            for _ in 0..FRAMES {
                if let Some(rs) = run_service {
                    rt.fire(rs, "PostSimulation", vec![Value::Number(dt)]);
                    rt.fire(rs, "Heartbeat", vec![Value::Number(dt)]);
                }
                rt.step(dt);
            }
        });
        rustudio_core::load_trace::mark("play: server head start");
    }

    fn create_player_for(&mut self, idx: usize, total: usize) {
        let root = self.doc.dom.root_ref();
        let players = match self.doc.find_child(root, "Players") {
            Some(p) => p,
            None => self
                .doc
                .dom
                .insert(root, InstanceBuilder::new("Players").with_name("Players")),
        };
        let (name, display_name, user_id) = if total > 1 {
            let n = format!("Player{}", idx + 1);
            (n.clone(), n, -((idx as i64) + 1))
        } else {
            (
                self.player_name(),
                self.player_display_name(),
                self.account.user_id().unwrap_or(1) as i64,
            )
        };
        let player = self.doc.dom.insert(
            players,
            InstanceBuilder::new("Player")
                .with_name(name)
                .with_property("DisplayName", display_name)
                .with_property("UserId", user_id),
        );
        // Signed in: the account's AccountAge, verified badge and membership,
        // as a signed-in Studio's Play gives its local player (players_chat).
        if total == 1 {
          if let Some(uid) = self.account.user_id() {
            let id = rustudio_engine::runtime::domains::players_chat::account_identity(uid as i64, std::time::Duration::from_secs(5));
            if let (Some(id), Some(inst)) = (id, self.doc.dom.get_by_ref_mut(player)) {
                inst.properties.insert(ustr("AccountAge"), Variant::Int32(id.account_age));
                inst.properties.insert(ustr("HasVerifiedBadge"), Variant::Bool(id.verified));
                // Enum.MembershipType: None 0, Premium 4.
                inst.properties.insert(
                    ustr("MembershipType"),
                    Variant::Enum(rbx_dom_weak::types::Enum::from_u32(if id.premium { 4 } else { 0 })),
                );
                inst.properties.insert(ustr("CharacterAppearanceId"), Variant::Int64(uid as i64));
            }
          }
        }
        // The Player takes StarterPlayer's camera and control settings (Roblox docs, StarterPlayer).
        if let Some(sp) = self.doc.find_child(root, "StarterPlayer") {
            for (from, to) in mech::STARTER_PLAYER_TO_PLAYER {
                if let Some(v) = self.doc.prop(sp, from) {
                    if let Some(inst) = self.doc.dom.get_by_ref_mut(player) {
                        inst.properties.insert(ustr(to), v);
                    }
                }
            }
        }
        let backpack = self.doc.dom.insert(
            player,
            InstanceBuilder::new("Backpack").with_name("Backpack"),
        );
        let gui = self.doc.dom.insert(
            player,
            InstanceBuilder::new("PlayerGui").with_name("PlayerGui"),
        );
        self.doc.dom.insert(player, InstanceBuilder::new("StarterGear"));
        // PlayerGui & Backpack start empty: StarterGui and StarterPack are
        // copied in when a character spawns (reset_player_gui / refill_backpack),
        // as on Roblox, so StarterPack LocalScripts see LocalPlayer.Character
        // and Humanoid already present.
        let _ = (gui, backpack);
        // Teams: join the auto-assignable team with the fewest players.
        let team = self.doc.find_child(root, "Teams").and_then(|t| {
            let d = &self.doc;
            d.dom.get_by_ref(t).and_then(|i| {
                i.children().iter().copied().find(|c| {
                    d.class_of(*c).is_some_and(|k| k == "Team")
                        && !matches!(d.prop(*c, "AutoAssignable"), Some(Variant::Bool(false)))
                })
            })
        });
        if let Some(team) = team {
            let color = self.doc.prop(team, "TeamColor");
            if let Some(inst) = self.doc.dom.get_by_ref_mut(player) {
                inst.properties.insert(ustr("Team"), Variant::Ref(team));
                inst.properties
                    .insert(ustr("Neutral"), Variant::Bool(false));
                if let Some(c) = color {
                    inst.properties.insert(ustr("TeamColor"), c);
                }
            }
        }
        self.doc.mark_tree(player);
        if let Some(p) = self.play.as_mut() {
            p.player = player;
        }
        self.record(RepOp::Parent(player));
    }

    /// Client side of joining: LocalPlayer, PlayerScripts (client-only,
    /// filled from StarterPlayerScripts), then LocalScripts start.
    fn setup_client_player(
        &mut self,
        core: Option<Result<(rustudio_core::core_scripts::Installed, String), String>>,
    ) {
        let Some(s) = self.play.as_ref() else { return };
        let Some(cplayer) = s.map.s2c.get(&s.player).copied() else {
            return;
        };
        let mut local = Vec::new();
        if let Some(cdoc) = self.play.as_mut().and_then(|s| s.other_doc.as_mut()) {
            let root = cdoc.dom.root_ref();
            if let Some(players) = cdoc.find_child(root, "Players") {
                if let Some(i) = cdoc.dom.get_by_ref_mut(players) {
                    i.properties
                        .insert(ustr("LocalPlayer"), Variant::Ref(cplayer));
                }
                cdoc.mark_prop(players, ustr("LocalPlayer"));
            }
            // Every client has a Workspace.CurrentCamera (Roblox makes one if the place has none).
            if let Some(ws) = cdoc.workspace() {
                let has = matches!(cdoc.prop(ws, "CurrentCamera"), Some(Variant::Ref(c)) if cdoc.exists(c));
                if !has {
                    let cam = cdoc.find_child(ws, "Camera").unwrap_or_else(|| {
                        cdoc.dom.insert(
                            ws,
                            InstanceBuilder::new("Camera")
                                .with_name("Camera")
                                .with_property("FieldOfView", mech::FOV_DEG),
                        )
                    });
                    if let Some(i) = cdoc.dom.get_by_ref_mut(ws) {
                        i.properties
                            .insert(ustr("CurrentCamera"), Variant::Ref(cam));
                    }
                    cdoc.mark_tree(cam);
                }
                // A joining client's camera is Custom (the PlayerModule's
                // cameras drive it), whatever the edit camera was saved as.
                if let Some(Variant::Ref(cam)) = cdoc.prop(ws, "CurrentCamera") {
                    if let Some(i) = cdoc.dom.get_by_ref_mut(cam) {
                        i.properties.insert(
                            ustr("CameraType"),
                            Variant::Enum(rbx_dom_weak::types::Enum::from_u32(
                                mech::CAMERA_TYPE_CUSTOM,
                            )),
                        );
                    }
                    cdoc.mark_prop(cam, ustr("CameraType"));
                }
            }
            let scripts = cdoc.dom.insert(
                cplayer,
                InstanceBuilder::new("PlayerScripts").with_name("PlayerScripts"),
            );
            if let Some(sps) = cdoc
                .find_child(root, "StarterPlayer")
                .and_then(|sp| cdoc.find_child(sp, "StarterPlayerScripts"))
            {
                for k in cdoc
                    .dom
                    .get_by_ref(sps)
                    .map(|i| i.children().to_vec())
                    .unwrap_or_default()
                {
                    let c = cdoc.dom.clone_within(k);
                    cdoc.dom.transfer_within(c, scripts);
                }
            }
            cdoc.mark_tree(scripts);
            // ReplicatedFirst's LocalScripts run before anything else on the
            // client (Roblox docs, ReplicatedFirst; Studio Play agrees), so a
            // loading cover they parent is already there when the
            // PlayerScripts / PlayerGui scripts look for it.
            local = client_scripts(
                cdoc,
                &[cdoc.find_child(root, "ReplicatedFirst"), Some(cplayer)],
            );
            // RunContext = Client Scripts run anywhere replicated (skip
            // client-only CoreGui / CorePackages installed from the patch).
            let services: Vec<Ref> = cdoc
                .dom
                .get_by_ref(root)
                .map(|r| {
                    r.children()
                        .iter()
                        .copied()
                        .filter(|&c| {
                            cdoc.dom
                                .get_by_ref(c)
                                .is_some_and(|i| i.class != "CoreGui" && i.class != "CorePackages")
                        })
                        .collect()
                })
                .unwrap_or_default();
            for svc in services {
                for i in cdoc.dom.descendants_of(svc) {
                    if i.class == "Script"
                        && rustudio_render::scene::enum_u32(cdoc.prop(i.referent(), "RunContext")) == Some(2)
                        && script_enabled(cdoc, i.referent())
                        && !local.contains(&i.referent())
                    {
                        local.push(i.referent());
                    }
                }
            }
        }
        self.sync_view_size();
        match core {
            Some(Ok((installed, note))) => {
                self.info(note);
                // Attach server handlers for RobloxReplicatedStorage version queries.
                let _ = self.run_luau_as(
                    Side::Server,
                    r#"
                    local rrs = game:GetService("RobloxReplicatedStorage")
                    local gv = rrs:FindFirstChild("GetServerVersion")
                    if gv then gv.OnServerInvoke = function() return "0.747.0.7470000" end end
                    local gc = rrs:FindFirstChild("GetServerChannel")
                    if gc then gc.OnServerInvoke = function() return "LIVE" end end
                    "#,
                    rustudio_engine::runtime::security::CORE,
                );
                let started = self.with_side(Side::Client, |rt, _, _| rt.start_core_scripts(installed));
                match started {
                    Some(Ok(())) => {
                        if let Some(s) = self.play.as_mut() {
                            s.game.core_scripts_active = true;
                        }
                    }
                    Some(Err(e)) => self.error(format!("CoreScripts: {e}")),
                    None => {}
                }
            }
            Some(Err(e)) => self.error(e),
            None => {}
        }
        self.with_side(Side::Client, |rt, _, _| {
            for r in local {
                rt.start_collected(r);
            }
            rt.dispatch();
        });
    }

    /// Frees what each side's scripts can no longer reach (Runtime::collect),
    /// twice a second, and drops the freed instances from the replication
    /// pairs. Roblox's Lua GC does the same; without it every tracer, hole
    /// and effect part a game ever made stayed in memory for the session.
    fn collect_garbage(&mut self, dt: f32, host: &dyn GameHost) {
        let Some(s) = self.play.as_mut() else { return };
        s.memstats_frames += 1;
        s.memstats_worst = s.memstats_worst.max(dt);
        let pass = s.time - s.gc_at >= rustudio_core::mech::GC_INTERVAL;
        let n_clients = s.clients.len();
        let saved_loaded = s.loaded_client;
        {
            let _sc = rustudio_core::bench::scope("p9_gc_step");
            self.with_side(Side::Server, |rt, _, _| rt.gc_step(dt as f64));
            for idx in 0..n_clients {
                if let Some(s) = self.play.as_mut() {
                    s.swap_loaded_client(idx);
                }
                self.with_side(Side::Client, |rt, _, _| rt.gc_step(dt as f64));
            }
            if let Some(s) = self.play.as_mut() {
                s.swap_loaded_client(saved_loaded);
            }
        }
        let Some(s) = self.play.as_mut() else { return };
        if !pass {
            return;
        }
        s.gc_at = s.time;
        let fallen = std::mem::take(&mut s.engine_orphans);
        let mut pinned_players: HashSet<Ref> = HashSet::new();
        if s.player.is_some() {
            pinned_players.insert(s.player);
        }
        for c in s.clients.iter().flatten() {
            if c.player.is_some() {
                pinned_players.insert(c.player);
            }
        }
        let pinned_models: HashSet<Ref> = s.all_character_models().into_iter().collect();
        let due = rustudio_engine::runtime::memstats_on() && s.time - s.memstats_at >= 5.0;
        let _sc = rustudio_core::bench::scope("p9_collect");
        let (server_freed, srv) = self
            .with_side(Side::Server, |rt, _, map| {
                for r in &fallen {
                    rt.note_orphan(*r);
                }
                // (Plugin roots and the objects plugins made stay: src/plugin_host.)
                let plugin_pins = host.plugin_pins(&rt.lua);
                let freed = rt.collect(
                    &|r| pinned_players.contains(&r) || pinned_models.contains(&r) || map.s2c.contains_key(&r) || plugin_pins.contains(&r),
                    rustudio_core::mech::GC_BUDGET,
                );
                (freed.len(), if due { rt.mem_stats() } else { String::new() })
            })
            .unwrap_or_default();
        let mut client_freed = 0usize;
        let mut cli = String::new();
        for idx in 0..n_clients {
            if let Some(s) = self.play.as_mut() {
                s.swap_loaded_client(idx);
            }
            let (f, st) = self
                .with_side(Side::Client, |rt, _, map| {
                    let plugin_pins = host.plugin_pins(&rt.lua);
                    let freed = rt.collect(&|r| map.c2s.contains_key(&r) || plugin_pins.contains(&r), rustudio_core::mech::GC_BUDGET);
                    map.forget_collected_client(&freed);
                    (freed.len(), if due && idx == saved_loaded { rt.mem_stats() } else { String::new() })
                })
                .unwrap_or_default();
            client_freed += f;
            if !st.is_empty() {
                cli = st;
            }
        }
        if let Some(s) = self.play.as_mut() {
            s.swap_loaded_client(saved_loaded);
        }
        let Some(s) = self.play.as_mut() else { return };
        if !due {
            return;
        }
        let span = (s.time - s.memstats_at).max(1e-3);
        let fps = s.memstats_frames as f64 / span;
        let worst = s.memstats_worst * 1000.0;
        s.memstats_at = s.time;
        s.memstats_frames = 0;
        s.memstats_worst = 0.0;
        let rss = rustudio_core::platform::resident_bytes().map(|b| (b / 1024).to_string()).unwrap_or_default();
        let time = s.time;
        let (rs2c, rc2s) = (s.map.s2c.len(), s.map.c2s.len());
        eprintln!(
            "MEMSTATS t={time:.0} rss_kb={rss} fps={fps:.1} worst_ms={worst:.0} gc_freed={server_freed}/{client_freed} rep={rs2c}/{rc2s} | server {srv} | client {cli}"
        );
    }

    /// Streams queued server changes to the client, within the frame's
    /// replication budget (`replicate::apply_budgeted`).
    fn replicate(&mut self) {
        self.replicate_with(true);
    }

    /// Applies every waiting server change now: engine steps that read the
    /// client copy right after (player join, character spawn).
    fn replicate_now(&mut self) {
        self.replicate_with(false);
    }

    fn replicate_with(&mut self, budgeted: bool) {
        let (ops, requests) = match self.server_world() {
            Some(w) => (std::mem::take(&mut w.rep), std::mem::take(&mut w.stream_requests)),
            None => return,
        };
        let n_clients = self.play.as_ref().map(|p| p.clients.len()).unwrap_or(0);
        if n_clients == 0 {
            return;
        }
        let saved_loaded = self.play.as_ref().map(|p| p.loaded_client).unwrap_or(0);
        let mut reqs_by_player: HashMap<Ref, Vec<replicate::StreamRequest>> = HashMap::new();
        for req in requests {
            reqs_by_player.entry(req.player).or_default().push(req);
        }
        for idx in 0..n_clients {
            if let Some(s) = self.play.as_mut() {
                s.swap_loaded_client(idx);
            }
            let Some(play) = self.play.as_ref().filter(|p| p.client.is_some()) else { continue };
            let streaming = play.map.streaming();
            if !streaming && ops.is_empty() && play.map.backlog() == 0 {
                continue;
            }
            let player = play.player;
            let client_reqs = reqs_by_player.remove(&player).unwrap_or_default();
            let mut client_ops = ops.clone();
            self.with_side(Side::Client, |rt, server, map| {
                if let Some(server) = server {
                    if streaming {
                        replicate::update_streaming(server, rt, map, player, &mut client_ops, client_reqs);
                    }
                    if budgeted {
                        replicate::apply_budgeted(server, rt, map, client_ops);
                    } else {
                        replicate::apply(server, rt, map, client_ops);
                    }
                    if streaming {
                        replicate::finish_streaming(server, rt, map);
                    }
                }
                let _sc = rustudio_core::bench::scope("rep_dispatch");
                rt.dispatch();
            });
        }
        if let Some(s) = self.play.as_mut() {
            s.swap_loaded_client(saved_loaded);
        }
    }

    /// Legacy button input can reach server Scripts in the player's
    /// replicated PlayerGui during local Play.
    fn fire_server_gui_buttons(&mut self, buttons: Vec<GuiEvent>) {
        if buttons.is_empty() {
            return;
        }
        let Some(gui) = self.play.as_ref()
            .and_then(|s| self.doc.find_child(s.player, "PlayerGui"))
        else {
            return;
        };
        self.with_side(Side::Server, |rt, _, map| {
            for event in buttons {
                let GuiEvent::Fire(client, name @ ("MouseButton1Down" | "MouseButton1Click"), args) = event else {
                    continue;
                };
                let Some(server) = map.c2s.get(&client).copied() else {
                    continue;
                };
                let owned_button = rt.world_mut().is_some_and(|w| {
                    w.d().class_of(server).is_some_and(|class| doc::is_a(&class, "GuiButton"))
                        && w.d().is_ancestor(gui, server)
                });
                if owned_button {
                    let args = args.into_iter().filter_map(|arg| match arg {
                        GuiArg::Num(n) => Some(Value::Number(n)),
                        _ => None,
                    }).collect();
                    rt.fire(server, name, args);
                }
            }
            rt.dispatch();
        });
    }

    /// Carries remote calls across: client → server first (so replies can
    /// come back in the same frame), then server → client.
    fn deliver_remotes(&mut self) {
        let n_clients = self.play.as_ref().map(|p| p.clients.len()).unwrap_or(0);
        if n_clients == 0 {
            return;
        }
        let saved_loaded = self.play.as_ref().map(|p| p.loaded_client).unwrap_or(0);
        let no_backlog = self.play.as_ref().is_some_and(|s| {
            s.map.backlog() == 0 && s.clients.iter().flatten().all(|c| c.map.backlog() == 0)
        });
        for _ in 0..2 {
            let mut ran_server_remote = false;
            for idx in 0..n_clients {
                if let Some(s) = self.play.as_mut() {
                    s.swap_loaded_client(idx);
                }
                let Some(player) = self.play.as_ref().map(|p| p.player) else {
                    continue;
                };
                let to_server = self
                    .client_world()
                    .map(|w| std::mem::take(&mut w.outbox))
                    .unwrap_or_default();
                rustudio_engine::runtime::domains::services::perf::remotes(false, &to_server);
                if std::env::var_os("RUSTUDIO_GUI_DEBUG").is_some() {
                    for m in &to_server {
                        let name = self
                            .play_other_doc()
                            .and_then(|d| d.dom.get_by_ref(m.inst).map(|i| i.name.clone()))
                            .unwrap_or_default();
                        let mapped = self
                            .play
                            .as_ref()
                            .is_some_and(|s| s.map.c2s.contains_key(&m.inst));
                        self.info(format!(
                            "[remote] client {} → server {name} ({:?}) mapped={mapped} args={:?}",
                            idx + 1, m.kind, m.args
                        ));
                    }
                }
                if !to_server.is_empty() {
                    ran_server_remote = true;
                    self.with_side(Side::Server, |rt, _, map| {
                        let m: &RepMap = map;
                        let c2s = |c: Ref| m.c2s.get(&c).copied();
                        for msg in to_server {
                            if let RemoteKind::Reply(id, ok) = msg.kind {
                                rt.finish_invoke(id, ok, &msg.args, &c2s);
                                continue;
                            }
                            let Some(remote) = m.c2s.get(&msg.inst).copied() else {
                                continue;
                            };
                            match msg.kind {
                                RemoteKind::Event if rustudio_engine::runtime::domains::web_social::is_engine_msg(&msg.args) => {
                                    rustudio_engine::runtime::domains::web_social::engine_message(rt, remote, player, &msg.args, &c2s)
                                }
                                RemoteKind::Event if rustudio_engine::runtime::domains::gui_input::is_engine_msg(&msg.args) => {
                                    rustudio_engine::runtime::domains::gui_input::engine_message(rt, remote, player, &msg.args, &c2s)
                                }
                                RemoteKind::Event => rt.deliver_event(
                                    remote,
                                    "OnServerEvent",
                                    Some(player),
                                    &msg.args,
                                    &c2s,
                                ),
                                RemoteKind::Invoke(id) => {
                                    let server_id = ((idx as u64) << 32) | (id & 0xffff_ffff);
                                    rt.serve_invoke(remote, player, server_id, &msg.args, &c2s)
                                }
                                RemoteKind::Reply(..) => {}
                            }
                        }
                        rt.dispatch();
                    });
                }
            }
            if ran_server_remote && no_backlog {
                self.replicate_now();
            } else {
                self.replicate();
            }
            let server_outbox = self
                .server_world()
                .map(|w| std::mem::take(&mut w.outbox))
                .unwrap_or_default();
            let mut client_players: Vec<Ref> = Vec::with_capacity(n_clients);
            for idx in 0..n_clients {
                if let Some(s) = self.play.as_mut() {
                    s.swap_loaded_client(idx);
                }
                client_players.push(self.play.as_ref().map(|s| s.player).unwrap_or_else(Ref::none));
            }
            let mut per_client: Vec<Vec<rustudio_engine::runtime::RemoteMsg>> =
                (0..n_clients).map(|_| Vec::new()).collect();
            for msg in server_outbox {
                match msg.target {
                    None => {
                        for bucket in &mut per_client {
                            bucket.push(msg.clone());
                        }
                    }
                    Some(target_player) => {
                        if let Some(idx) = client_players.iter().position(|&p| p == target_player) {
                            per_client[idx].push(msg);
                        }
                    }
                }
            }
            let mut any_delivered = false;
            for (idx, bucket) in per_client.into_iter().enumerate() {
                if let Some(s) = self.play.as_mut() {
                    s.swap_loaded_client(idx);
                }
                // Behind the replication sent before them (Roblox keeps one order).
                let to_client = match self.play.as_mut() {
                    Some(s) => s.map.gate_remotes(bucket),
                    None => bucket,
                };
                rustudio_engine::runtime::domains::services::perf::remotes(true, &to_client);
                if to_client.is_empty() {
                    continue;
                }
                any_delivered = true;
                self.with_side(Side::Client, |rt, _, map| {
                    let m: &RepMap = map;
                    let s2c = |s: Ref| m.s2c.get(&s).copied();
                    for msg in to_client {
                        match msg.kind {
                            RemoteKind::Event if rustudio_engine::runtime::domains::web_social::is_engine_msg(&msg.args) => {
                                if let Some(remote) = m.s2c.get(&msg.inst).copied() {
                                    rustudio_engine::runtime::domains::web_social::engine_message(rt, remote, Ref::none(), &msg.args, &s2c);
                                }
                            }
                            RemoteKind::Event => {
                                if let Some(remote) = m.s2c.get(&msg.inst).copied() {
                                    rt.deliver_event(remote, "OnClientEvent", None, &msg.args, &s2c);
                                }
                            }
                            RemoteKind::Reply(id, ok) => {
                                rt.finish_invoke(id & 0xffff_ffff, ok, &msg.args, &s2c)
                            }
                            RemoteKind::Invoke(id) => {
                                if let Some(remote) = m.s2c.get(&msg.inst).copied() {
                                    rt.serve_client_invoke(remote, id, &msg.args, &s2c);
                                }
                            }
                        }
                    }
                    rt.dispatch();
                });
            }
            if !any_delivered {
                let any_pending = (0..n_clients).any(|idx| {
                    if let Some(s) = self.play.as_mut() {
                        s.swap_loaded_client(idx);
                    }
                    self.client_world().is_some_and(|w| !w.outbox.is_empty())
                });
                if !any_pending {
                    break;
                }
            }
        }
        if let Some(s) = self.play.as_mut() {
            s.swap_loaded_client(saved_loaded);
        }
    }

    /// Where characters appear: the capsule centre above the first enabled
    /// SpawnLocation, and the yaw they face there: the spawn's own facing,
    /// as Roblox keeps the SpawnLocation's rotation (about Y) for the root.
    fn character_spawn_point(&self) -> (Vec3, f32) {
        // Test Here: where the camera was when the test started.
        if let Some(p) = self.play_here {
            return (p, 0.0);
        }
        let d = &self.doc;
        let spawn_at = |r: Ref| -> Option<(Vec3, f32)> {
            let xf = rustudio_render::scene::xform_of(d, r)?;
            let size = rustudio_render::scene::vec3_of(d.prop(r, "Size")).unwrap_or(Vec3::ONE);
            let top = xf.pos + Vec3::Y * (size.y * 0.5);
            // rot_y(yaw) * -Z = (-sin yaw, 0, -cos yaw).
            let look = xf.rot * Vec3::NEG_Z;
            let yaw = if look.x.abs() + look.z.abs() > 1e-4 {
                (-look.x).atan2(-look.z)
            } else {
                0.0
            };
            Some((
                top + Vec3::Y * (mech::CHARACTER_HALF_HEIGHT + mech::CHARACTER_RADIUS + 0.5),
                yaw,
            ))
        };
        let player = self.play.as_ref().map(|p| p.player).filter(|p| p.is_some());
        // Player.RespawnLocation overrides automatic SpawnLocation selection.
        if let Some(p) = player {
            if let Some(Variant::Ref(rl)) = d.prop(p, "RespawnLocation") {
                if rl.is_some()
                    && d.exists(rl)
                    && d.class_of(rl).is_some_and(|c| c == "SpawnLocation")
                {
                    if let Some(pt) = spawn_at(rl) {
                        return pt;
                    }
                }
            }
        }
        // A team player spawns on a Neutral spawn or one in the team's colour;
        // a neutral player only spawns on Neutral spawns.
        let team_color = player
            .filter(|p| !matches!(d.prop(*p, "Neutral"), Some(Variant::Bool(true))))
            .and_then(|p| d.prop(p, "TeamColor"));
        let fits = |s: Ref| match &team_color {
            None => !matches!(d.prop(s, "Neutral"), Some(Variant::Bool(false))),
            Some(c) => {
                !matches!(d.prop(s, "Neutral"), Some(Variant::Bool(false)))
                    || d.prop(s, "TeamColor").as_ref() == Some(c)
            }
        };
        if let Some(ws) = d.workspace() {
            for i in d.dom.descendants_of(ws) {
                if i.class == "SpawnLocation"
                    && !matches!(d.prop(i.referent(), "Enabled"), Some(Variant::Bool(false)))
                    && fits(i.referent())
                {
                    if let Some(pt) = spawn_at(i.referent()) {
                        return pt;
                    }
                }
            }
        }
        (Vec3::new(0.0, mech::NO_SPAWN_HEIGHT, 0.0), 0.0)
    }

    /// The Humanoid's settings come from StarterPlayer (Character* properties).
    fn humanoid_builder(&self) -> InstanceBuilder {
        let d = &self.doc;
        let sp = d.find_child(d.dom.root_ref(), "StarterPlayer");
        let f =
            |name: &str, default: f32| sp.and_then(|s| f32_of(d.prop(s, name))).unwrap_or(default);
        let use_power = sp
            .map(|s| {
                matches!(
                    d.prop(s, "CharacterUseJumpPower"),
                    Some(Variant::Bool(true))
                )
            })
            .unwrap_or(false);
        let break_joints = sp
            .map(|s| {
                !matches!(
                    d.prop(s, "CharacterBreakJointsOnDeath"),
                    Some(Variant::Bool(false))
                )
            })
            .unwrap_or(true);
        InstanceBuilder::new("Humanoid")
            .with_name("Humanoid")
            .with_property("Health", 100.0f32)
            .with_property("MaxHealth", 100.0f32)
            .with_property("WalkSpeed", f("CharacterWalkSpeed", mech::WALK_SPEED))
            .with_property("JumpHeight", f("CharacterJumpHeight", mech::JUMP_HEIGHT))
            .with_property("JumpPower", f("CharacterJumpPower", mech::JUMP_POWER))
            .with_property("UseJumpPower", use_power)
            .with_property("BreakJointsOnDeath", break_joints)
            .with_property(
                "MaxSlopeAngle",
                f("CharacterMaxSlopeAngle", mech::MAX_SLOPE_DEG),
            )
            // Spawned characters carry an Animator (Animate finds it with
            // FindFirstChildOfClass).
            .with_child(InstanceBuilder::new("Animator").with_name("Animator"))
    }

    fn spawn_character(&mut self) {
        let Some(player) = self.play.as_ref().map(|p| p.player).filter(|p| p.is_some()) else {
            self.warn("No character: the play session has no Player (Run has none; Play makes one)");
            return;
        };
        let Some(ws) = self.doc.workspace() else {
            self.warn("No character: the place has no Workspace to spawn it in");
            return;
        };
        let (mut rig_type, colors, scales) = self.character_look();
        // StarterPlayer.StarterCharacter: a Model with a Humanoid is cloned
        // as every player's character, without their avatar (as on Roblox).
        let starter = self.starter_character();
        if let Some((_, r)) = starter {
            rig_type = r;
        }
        let (_, source) = self.rig_choice();
        let rig_name = |r: RigType| if r == RigType::R15 { "R15" } else { "R6" };
        let mut why = format!(
            "Character: {} (from the {})",
            rig_name(rig_type),
            source.label()
        );
        if let (RigSource::Picker, Some(p)) = (source, self.place_rig()) {
            if p != rig_type {
                why.push_str(&format!("; the place asks for {}", rig_name(p)));
            }
        }
        if starter.is_some() {
            why = format!("Character: StarterPlayer.StarterCharacter ({})", rig_name(rig_type));
        }
        self.info(why);
        let humanoid = self.humanoid_builder();
        let custom_starter = starter.is_some();
        let name = self
            .doc
            .dom
            .get_by_ref(player)
            .map(|i| i.name.clone())
            .unwrap_or_else(|| self.player_name());
        let m = match starter {
            Some((sc, _)) => {
                let m = self.doc.dom.clone_within(sc);
                self.doc.dom.transfer_within(m, ws);
                if let Some(i) = self.doc.dom.get_by_ref_mut(m) {
                    i.name = name.clone();
                }
                // Animate finds the Animator with FindFirstChildOfClass.
                if let Some(h) = self.doc.dom.descendants_of(m).find(|i| i.class == "Humanoid").map(|i| i.referent()) {
                    let has = self.doc.dom.get_by_ref(h).is_some_and(|i| {
                        i.children().iter().any(|c| self.doc.dom.get_by_ref(*c).is_some_and(|c| c.class == "Animator"))
                    });
                    if !has {
                        self.doc.dom.insert(h, InstanceBuilder::new("Animator").with_name("Animator"));
                    }
                }
                m
            }
            None => {
                let m = rig::insert_character(
                    &mut self.doc.dom,
                    ws,
                    &name,
                    rig_type,
                    &colors,
                    &scales,
                    humanoid,
                );
                // What the body is made of, for a report of a character that
                // can't be seen (the Studio files' meshes or the stand-in blocks).
                let (parts, meshes) = self
                    .doc
                    .dom
                    .get_by_ref(m)
                    .map(|i| {
                        i.children().iter().filter_map(|c| self.doc.dom.get_by_ref(*c)).fold((0usize, 0usize), |(p, mm), ch| {
                            (p + usize::from(doc::is_a(&ch.class, "BasePart")), mm + usize::from(&*ch.class == "MeshPart"))
                        })
                    })
                    .unwrap_or((0, 0));
                self.info(format!("Character body: {parts} parts, {meshes} of them MeshParts"));
                // Everything a player expects of the character comes from
                // Studio's content: the body with its face, Animate, and the
                // PlayerModule whose CameraModule follows it and whose
                // ControlModule moves it. Without, the game looks broken in
                // three ways at once; say which one it is.
                if meshes == 0 && rustudio_core::default_scripts::studio_dir().is_none() {
                    self.warn(concat!(
                        "Studio's content isn't installed yet, so this character is rustudio's stand-in: ",
                        "no face, no animations, and no camera or movement scripts follow it. ",
                        "The download that starts with rustudio ends with a \"Studio content … installed\" line above ",
                        "(or says what failed); stop and press Play again after it.",
                    ));
                }
                let single_client = self.play.as_ref().is_none_or(|s| s.client_count <= 1);
                if single_client {
                    self.dress_character(m);
                }
                // The avatar's equipped emotes (Humanoid:PlayEmote, /e, the
                // emote wheel read them from here).
                if single_client {
                  if let Some(look) = self.account.avatar().filter(|l| !l.emotes.is_empty()).cloned() {
                    if let Some(h) = self.doc.dom.descendants_of(m).find(|i| i.class == "Humanoid").map(|i| i.referent()) {
                        self.doc.dom.insert(h, rustudio_engine::avatar::emote_description(&look));
                    }
                  }
                }
                m
            }
        };
        // Studio's avatar joint upgrade (StarterPlayer.AvatarJointUpgrade):
        // an R15 default body's rig Motor6Ds become AnimationConstraints + ball
        // sockets; custom StarterCharacter models keep their authored Motor6Ds.
        if !custom_starter && rig_type == RigType::R15 && rig::joint_upgrade(&self.doc) {
            rig::upgrade_rig(&mut self.doc.dom, m);
        }
        // StarterCharacterScripts go into the character.
        let root_ref = self.doc.dom.root_ref();
        if let Some(scs) = self
            .doc
            .find_child(root_ref, "StarterPlayer")
            .and_then(|sp| self.doc.find_child(sp, "StarterCharacterScripts"))
        {
            for k in self
                .doc
                .dom
                .get_by_ref(scs)
                .map(|i| i.children().to_vec())
                .unwrap_or_default()
            {
                let c = self.doc.dom.clone_within(k);
                self.doc.dom.transfer_within(c, m);
            }
        }
        // Roblox's Health and Animate, unless the place brought its own.
        rustudio_core::default_scripts::insert_character_scripts(&mut self.doc, m, rig_type);
        // Animations (R15 only, as on Roblox): the avatar's packages unless
        // the game picks Standard, then the game's per-slot overrides and
        // custom clips (game_avatar.rs).
        if rig_type == RigType::R15 && starter.is_none() {
            let rules = rustudio_engine::game_avatar::rules(&self.doc);
            let client = self.account.shared_client();
            let mut packs = if rules.player_packs {
                self.account.avatar().map(|l| l.animations.clone()).unwrap_or_default()
            } else {
                Vec::new()
            };
            for (kind, id) in &rules.overrides {
                packs.retain(|p| &p.0 != kind);
                if *id > 0 {
                    match rustudio_engine::game_avatar::package(client.as_ref(), *id) {
                        Some(b) => packs.push((kind.clone(), *id, b)),
                        None => self.warn(format!("Game animation override {kind} {id} could not be downloaded")),
                    }
                }
            }
            let slots = rustudio_engine::avatar::put_on_animation_packs(&mut self.doc, m, &packs);
            if !slots.is_empty() {
                let whose = if rules.overrides.is_empty() { "Avatar" } else { "Avatar / game" };
                self.info(format!("{whose} animations: {}", slots.join(", ")));
            }
            let clips = rustudio_engine::avatar::put_on_custom_clips(&mut self.doc, m, &rules.clips);
            if !clips.is_empty() {
                self.info(format!("Game animation clips: {}", clips.join(", ")));
            }
        }
        let char_set = self
            .with_side(Side::Server, |rt, _, _| {
                rt.apply_prop(player, "Character", Variant::Ref(m));
                if let Some(mut w) = rt.world_mut() {
                    let world = &mut *w;
                    if let Some(d) = world.doc.as_ref() {
                        world.to_start.retain(|r| !d.is_ancestor(m, *r));
                    }
                }
            })
            .is_some();
        if !char_set {
            if let Some(inst) = self.doc.dom.get_by_ref_mut(player) {
                inst.properties.insert(ustr("Character"), Variant::Ref(m));
            }
            self.doc.mark_prop(player, ustr("Character"));
        }
        self.doc.mark_tree(m);
        let humanoid = self
            .doc
            .dom
            .get_by_ref(m)
            .and_then(|i| {
                i.children()
                    .iter()
                    .copied()
                    .find(|c| self.doc.class_of(*c).is_some_and(|k| k == "Humanoid"))
            })
            .unwrap_or_else(Ref::none);
        // Which parts collide, as on Studio's spawned character (round 22,
        // movement_probe: R15 HumanoidRootPart, UpperTorso, LowerTorso, Head;
        // R6 Torso, Head; limbs and R6's root don't). rustudio's controller
        // moves the body itself; scripts read these.
        let body: Vec<(Ref, bool)> = self
            .doc
            .dom
            .get_by_ref(m)
            .map(|i| i.children().to_vec())
            .unwrap_or_default()
            .into_iter()
            .filter_map(|c| {
                let i = self.doc.dom.get_by_ref(c)?;
                if !doc::is_a(&i.class, "BasePart") {
                    return None;
                }
                if custom_starter
                    && i.name != "HumanoidRootPart"
                    && !rustudio_core::body::is_body_part_name(&i.name)
                {
                    return None;
                }
                Some((c, rig::studio_collides(&i.name, rig_type)))
            })
            .collect();
        for (c, on) in body {
            if let Some(i) = self.doc.dom.get_by_ref_mut(c) {
                i.properties.insert(ustr("CanCollide"), Variant::Bool(on));
            }
        }
        // Align & scale all character accessories (R15 HeadScale/Body*Scale,
        // HairAttachment/HatAttachment/AttachmentPoint, AccessoryWeld C0/C1)
        // before Rig::read snapshots attachment offsets.
        hum_glue::sync_character_accessories(&mut self.doc, m, rig_type);
        let (mut start, start_yaw) = self.character_spawn_point();
        if let Some(s) = self.play.as_ref() {
            if s.client_count > 1 {
                let offset = (s.loaded_client as f32 - (s.client_count as f32 - 1.0) * 0.5) * 3.5;
                start.x += offset;
            }
        }
        self.play_here = None;
        let mut ch = self.character_at(m, rig_type, humanoid, start, start_yaw);
        let pose = character_pose(&ch, &HashMap::new());
        // Where it stands now: a script moving it before the first frame
        // (PivotTo at spawn) is a teleport too.
        ch.last_root = pose.iter().find(|(r, _)| *r == ch.rig.root).map(|(_, x)| *x);
        rig::write_pose(&mut self.doc, &pose, None);
        let parts: Vec<Ref> = self
            .doc
            .dom
            .descendants_of(m)
            .filter(|i| doc::is_a(&i.class, "BasePart"))
            .map(|i| i.referent())
            .collect();
        if let Some(p) = self.play.as_mut() {
            p.physics.skip.extend(parts.iter().copied());
            p.physics.refresh(parts);
            p.character = Some(ch);
            p.respawn_at = None;
            p.character_client_pending = None;
        }

        // Apply the player's StarterGear on each spawn. The first spawn
        // keeps the StarterPack copies that were made at player join.
        let first = self.play.as_ref().is_some_and(|s| s.spawns == 0);
        if let Some(s) = self.play.as_mut() {
            s.initial_spawn_frames = None;
            s.spawns += 1;
        }
        let tools = self.refill_backpack(player, first);

        // Publish the rig and Character ref before spawn callbacks can add children
        // to the rig. Such children follow the rig into the client replica.
        if let Some(w) = self.server_world() {
            w.rep.retain(|op| !matches!(op, RepOp::Prop(r, n) if *r == player && n == "Character"));
        }
        self.record(RepOp::Parent(m));
        self.record(RepOp::Prop(player, "Character".into()));
        let server_scripts = self.server_scripts(Some(m));
        let spawned = self.doc.dom.descendants_of(m).map(|i| i.referent()).collect();
        self.with_side(Side::Server, |rt, _, _| {
            rt.fire(player, "CharacterAdded", vec![rt.inst(m)]);
            rt.notify_parent(m, Ref::none(), ws, spawned);
            rt.spawn_global("__rs_character_appearance_loaded", vec![rt.inst(player), rt.inst(m)]);
            rt.dispatch();
        });
        self.with_side(Side::Server, |rt, _, _| {
            for r in server_scripts {
                rt.start_collected(r);
            }
            rt.dispatch();
        });
        // Replicate the new character, then the client's CharacterAdded and LocalScripts.
        // (Its LocalScripts wait for CharacterAdded and the GUI's: `held` below.)
        self.with_side(Side::Client, |rt, _, _| {
            if let Some(mut w) = rt.world_mut() {
                w.hold_character_scripts = true;
            }
        });
        self.replicate_now();
        let held = self
            .with_side(Side::Client, |rt, _, _| {
                rt.world_mut()
                    .map(|mut w| {
                        w.hold_character_scripts = false;
                        std::mem::take(&mut w.held)
                    })
                    .unwrap_or_default()
            })
            .unwrap_or_default();
        let (cplayer, cmodel) = match self.play.as_ref() {
            Some(s) => (s.map.s2c.get(&player).copied(), s.map.s2c.get(&m).copied()),
            None => (None, None),
        };
        let mut character_scripts = Vec::new();
        if let (Some(cp), Some(cm)) = (cplayer, cmodel) {
            let local = self
                .play
                .as_ref()
                .and_then(|s| {
                    let cd = s.other_doc.as_ref()?;
                    let mut under = vec![Some(cm)];
                    under.extend(tools.iter().map(|t| s.map.s2c.get(t).copied()));
                    Some(client_scripts(cd, &under))
                })
                .unwrap_or_default();
            // The client's camera follows the new character's Humanoid.
            let chum = self
                .play
                .as_ref()
                .and_then(|s| s.map.s2c.get(&humanoid).copied());
            let ccam = self
                .play
                .as_ref()
                .and_then(|s| s.other_doc.as_ref())
                .and_then(
                    |cd| match cd.workspace().and_then(|ws| cd.prop(ws, "CurrentCamera")) {
                        Some(Variant::Ref(c)) if cd.exists(c) => Some(c),
                        _ => None,
                    },
                );
            self.with_side(Side::Client, |rt, _, _| {
                if let (Some(cam), Some(h)) = (ccam, chum) {
                    if first {
                        // In Studio Play, the client's first character load (when
                        // CameraSubject was nil, e.g. CharacterAutoLoads = false)
                        // resets CurrentCamera.CameraType back to Custom so the
                        // default camera controller follows the new character even
                        // if a pre-spawn loading script set Scriptable. Subsequent
                        // respawns preserve CameraType.
                        rt.apply_prop(
                            cam,
                            "CameraType",
                            Variant::Enum(rbx_dom_weak::types::Enum::from_u32(
                                mech::CAMERA_TYPE_CUSTOM,
                            )),
                        );
                    }
                    rt.set(cam, "CameraSubject", rt.inst(h));
                }
                rt.fire(cp, "CharacterAdded", vec![rt.inst(cm)]);
                rt.dispatch();
            });
            character_scripts = held.into_iter().chain(local).collect();
        }
        // StarterGui into PlayerGui after CharacterAdded on both sides (Studio:
        // StarterGui's LocalScripts start after the client's CharacterAdded
        // and the deferred work it queued).
        let gui_copies = self.reset_player_gui(player, first);
        self.replicate_now();
        if let Some(cp) = cplayer {
            self.start_client_gui(cp, &gui_copies, first);
        }
        // Then the new character's (and its tools') LocalScripts: Studio Play's
        // client runs Added → the new GUI LocalScript → the new character
        // LocalScript (measured in Play).
        if !character_scripts.is_empty() {
            self.with_side(Side::Client, |rt, _, _| {
                for r in character_scripts {
                    rt.start_collected(r);
                }
                rt.dispatch();
            });
        }
    }

    /// A character spawn's PlayerGui reset on the server (measured in Studio
    /// Play): on a respawn everything there goes but the LayerCollectors with
    /// ResetOnSpawn false (a Folder too, made by a script or copied); the
    /// first spawn keeps what scripts made before it. Then StarterGui's
    /// children are copied in (a ResetOnSpawn false gui only the first time).
    /// Server Scripts in the copies start now; returns the copies for the
    /// client, whose LocalScripts start after its CharacterAdded.
    fn reset_player_gui(&mut self, player: Ref, first: bool) -> Vec<Ref> {
        let root = self.doc.dom.root_ref();
        let (Some(pg), Some(sg)) = (
            self.doc.find_child(player, "PlayerGui"),
            self.doc.find_child(root, "StarterGui"),
        ) else {
            return Vec::new();
        };
        let old: Vec<Ref> = self
            .doc
            .dom
            .get_by_ref(pg)
            .map(|i| i.children().to_vec())
            .unwrap_or_default()
            .into_iter()
            .filter(|c| !first && !kept_on_spawn(&self.doc, *c))
            .collect();
        self.with_side(Side::Server, |rt, _, _| {
            for c in &old {
                rt.apply_destroy(*c);
            }
        });
        let mut copies = Vec::new();
        for k in self.doc.dom.get_by_ref(sg).map(|i| i.children().to_vec()).unwrap_or_default() {
            if matches!(self.doc.prop(k, "Archivable"), Some(Variant::Bool(false))) {
                continue;
            }
            if kept_on_spawn(&self.doc, k) && !first {
                continue;
            }
            let c = self.doc.dom.clone_within(k);
            // Prune non-Archivable descendants from the cloned StarterGui tree
            let mut stack = vec![c];
            let mut non_archivable = Vec::new();
            while let Some(n) = stack.pop() {
                if let Some(inst) = self.doc.dom.get_by_ref(n) {
                    for &ch in inst.children() {
                        if matches!(self.doc.prop(ch, "Archivable"), Some(Variant::Bool(false))) {
                            non_archivable.push(ch);
                        } else {
                            stack.push(ch);
                        }
                    }
                }
            }
            for na in non_archivable {
                self.doc.dom.destroy(na);
            }
            self.doc.dom.transfer_within(c, pg);
            self.doc.mark_tree(c);
            self.record(RepOp::Parent(c));
            copies.push(c);
        }
        let scripts: Vec<Ref> = copies.iter().flat_map(|c| self.server_scripts(Some(*c))).collect();
        self.with_side(Side::Server, |rt, _, _| {
            for r in scripts {
                rt.start_collected(r);
            }
            rt.dispatch();
        });
        self.start_autoplay_sounds_in(&copies);
        copies
    }

    /// The client's side of a PlayerGui reset, after its CharacterAdded:
    /// what it made there goes too unless kept (the server's went by replication),
    /// then the replicated StarterGui copies' LocalScripts start.
    fn start_client_gui(&mut self, cplayer: Ref, copies: &[Ref], first: bool) {
        let Some((gone, local)) = self.play.as_ref().and_then(|s| {
            let cd = s.other_doc.as_ref()?;
            let pg = cd.find_child(cplayer, "PlayerGui")?;
            let ccopies: Vec<Ref> = copies.iter().filter_map(|c| s.map.s2c.get(c).copied()).collect();
            let gone: Vec<Ref> = cd
                .dom
                .get_by_ref(pg)
                .map(|i| i.children().to_vec())
                .unwrap_or_default()
                .into_iter()
                .filter(|c| !first && !ccopies.contains(c) && !kept_on_spawn(cd, *c))
                .collect();
            let under: Vec<Option<Ref>> = ccopies.into_iter().map(Some).collect();
            Some((gone, client_scripts(cd, &under)))
        }) else {
            return;
        };
        self.with_side(Side::Client, |rt, _, _| {
            for c in gone {
                rt.apply_destroy(c);
            }
            for r in local {
                rt.start_collected(r);
            }
            rt.dispatch();
        });
    }

    /// StarterPlayer.StarterCharacter (a Model holding a Humanoid) and its
    /// rig type (UpperTorso = R15).
    /// The controller's view of character model `m` standing at `start`
    /// (capsule centre) facing `yaw`: a fresh spawn's or an adopted rig's.
    fn character_at(&self, m: Ref, rig_type: RigType, humanoid: Ref, start: Vec3, yaw: f32) -> Character {
        let rig = Rig::read(&self.doc, m);
        let root_lift =
            rig::root_height(&self.doc, m)
                - (mech::CHARACTER_HALF_HEIGHT + mech::CHARACTER_RADIUS + mech::CHARACTER_HOVER);
        Character {
            model: m,
            accessories_seen: usize::MAX,
            floor_material: 0,
            humanoid,
            rig,
            rig_type,
            body: CharBody {
                pos: start,
                vel_y: 0.0,
                grounded: false,
                // Not just off a ledge: no coyote jump mid-air at spawn.
                air_time: f32::MAX,
                ..Default::default()
            },
            root_lift,
            yaw,
            velocity: Vec3::ZERO,
            dead: false,
            touching: HashSet::new(),
            touch_pairs: Default::default(),
            seat_seen: HashSet::new(),
            state: State::Freefall,
            landed_for: 0.0,
            last_speed: -1.0,
            last_root: None,
            seat: None,
            client_sit: false,
            shape: hum_shape(&self.doc, m, root_lift),
            hum_mode_left: false,
            pitch: 0.0,
            wall: None,
            seat_cooldown: 0.0,
            forced: None,
            forced_for: 0.0,
            last_move_speed: -1.0,
            ladder: None,
            ladder_wait: 0,
            dynamic: Default::default(),
            carried: HashSet::new(),
        }
    }

    /// A server script's `Player.Character = model` (or nil), which Roblox
    /// treats as a spawn: the setter (runtime.rs) stored it and fired the old
    /// character's CharacterRemoving; here the old one goes — out of
    /// Workspace now, destroyed once the new one's CharacterAdded fired, as
    /// on a respawn — and the new model is the player's character: the
    /// controller moves it from where it stands, CharacterAdded fires on the
    /// server, then on the client once the model has replicated, with the
    /// camera on its Humanoid and its LocalScripts started
    /// (`character_client_half`). Nothing is cloned into it (no
    /// StarterCharacterScripts, Animate or Health) and the Backpack and
    /// PlayerGui stay: that is LoadCharacter's work, not the property's, as
    /// on Roblox (a custom rig brings its own scripts). A games's rig swap
    /// (`player.Character = someRig`) was dead to input before: the
    /// controller still moved the old model the script had destroyed.
    fn adopt_character(&mut self, player: Ref, m: Ref) {
        if self.play.as_ref().is_none_or(|s| s.player != player || s.player.is_none()) {
            return;
        }
        let old = self.play.as_ref().and_then(|s| s.character.as_ref()).map(|c| c.model);
        if m.is_some() && old == Some(m) {
            return;
        }
        if let Some(old) = old {
            // The client's CharacterRemoving (the server's fired in the
            // setter); the tool it held goes with it; its body leaves the
            // controller; it leaves Workspace.
            self.fire_character_removing_on(old, false, true);
            self.unseat_character();
            self.drop_equipped();
            self.unequip_client_tool_dropped();
            let parts: Vec<Ref> = self
                .doc
                .dom
                .descendants_of(old)
                .filter(|i| doc::is_a(&i.class, "BasePart"))
                .map(|i| i.referent())
                .collect();
            if let Some(s) = self.play.as_mut() {
                s.character = None;
                s.physics.remove_humanoid(old);
                s.physics.skip.retain(|x| !parts.contains(x));
                s.physics.dead_parts.retain(|x| !parts.contains(x));
                s.physics.refresh(parts.iter().copied());
                s.game.states_off.clear();
                s.game.forced_state = None;
                s.game.sit_on = None;
                s.game.jump = false;
                s.game.move_target = None;
                s.game.move_target_elapsed = 0.0;
            }
            if self.doc.exists(old) {
                self.with_side(Side::Server, |rt, _, _| {
                    rt.apply_parent(old, Ref::none());
                    rt.dispatch();
                });
            }
        }
        if let Some(s) = self.play.as_mut() {
            s.respawn_at = None;
            s.character_client_pending = None;
            s.initial_spawn_frames = None;
        }
        let destroy_old = |this: &mut Self| {
            if let Some(old) = old.filter(|o| this.doc.exists(*o)) {
                this.with_side(Side::Server, |rt, _, _| {
                    rt.apply_destroy(old);
                    rt.dispatch();
                });
            }
        };
        if m.is_none() || !self.doc.exists(m) {
            // Character = nil (or a model gone since): no character; the
            // client learns it the same way.
            destroy_old(self);
            self.record(RepOp::Prop(player, "Character".into()));
            return;
        }
        // Out of the NPCs if it stood in Workspace as one.
        self.npc_remove(m);
        let humanoid = self
            .doc
            .dom
            .get_by_ref(m)
            .and_then(|i| {
                i.children()
                    .iter()
                    .copied()
                    .find(|c| self.doc.class_of(*c).is_some_and(|k| k == "Humanoid"))
            })
            .unwrap_or_else(Ref::none);
        let root = self.doc.find_named(m, "HumanoidRootPart");
        let root_xf = root.and_then(|r| rustudio_render::scene::xform_of(&self.doc, r));
        let name = self.doc.dom.get_by_ref(m).map(|i| i.name.clone()).unwrap_or_default();
        match (humanoid.is_some(), root_xf) {
            (true, Some(root_xf)) => {
                // R15 by its Humanoid.RigType, else by its torso.
                let rig_type = match rustudio_render::scene::enum_u32(self.doc.prop(humanoid, "RigType")) {
                    Some(0) => RigType::R6,
                    Some(1) => RigType::R15,
                    _ if self.doc.find_named(m, "UpperTorso").is_some() => RigType::R15,
                    _ => RigType::R6,
                };
                // Studio's limb collisions for the parts of its rigs; a custom
                // rig's other parts keep what they were saved with.
                let body: Vec<(Ref, bool)> = self
                    .doc
                    .dom
                    .get_by_ref(m)
                    .map(|i| i.children().to_vec())
                    .unwrap_or_default()
                    .into_iter()
                    .filter_map(|c| {
                        let i = self.doc.dom.get_by_ref(c)?;
                        (doc::is_a(&i.class, "BasePart") && rig::is_standard_part(&i.name))
                            .then(|| (c, rig::studio_collides(&i.name, rig_type)))
                    })
                    .collect();
                let changed_body: Vec<(Ref, bool)> = body
                    .into_iter()
                    .filter(|&(c, on)| self.doc.prop(c, "CanCollide") != Some(Variant::Bool(on)))
                    .collect();
                if !changed_body.is_empty() {
                    let set = self
                        .with_side(Side::Server, |rt, _, _| {
                            for &(c, on) in &changed_body {
                                rt.apply_prop(c, "CanCollide", Variant::Bool(on));
                            }
                            rt.dispatch();
                        })
                        .is_some();
                    for (c, on) in changed_body {
                        if !set {
                            if let Some(i) = self.doc.dom.get_by_ref_mut(c) {
                                i.properties.insert(ustr("CanCollide"), Variant::Bool(on));
                            }
                            self.doc.mark_prop(c, ustr("CanCollide"));
                        }
                        self.record(RepOp::Prop(c, "CanCollide".into()));
                    }
                }
                let mut ch = self.character_at(m, rig_type, humanoid, Vec3::ZERO, 0.0);
                // Where it stands, facing where it faces (a script's PivotTo
                // before the write is where it starts, as on Roblox).
                ch.body.pos = root_xf.pos - Vec3::Y * ch.root_lift;
                ch.yaw = rustudio_physics::humanoid::yaw_of_look(-root_xf.rot.z_axis);
                ch.last_root = Some(root_xf);
                let parts: Vec<Ref> = self
                    .doc
                    .dom
                    .descendants_of(m)
                    .filter(|i| doc::is_a(&i.class, "BasePart"))
                    .map(|i| i.referent())
                    .collect();
                self.info(format!(
                    "Character: {name} ({}, set by a script)",
                    if rig_type == RigType::R15 { "R15" } else { "R6" }
                ));
                if let Some(p) = self.play.as_mut() {
                    p.physics.skip.extend(parts.iter().copied());
                    p.physics.refresh(parts);
                    p.character = Some(ch);
                }
            }
            _ => self.warn(format!(
                "Character: {name} (set by a script) has no {}: nothing moves it",
                if humanoid.is_none() { "Humanoid" } else { "HumanoidRootPart" }
            )),
        }
        if let Some(s) = self.play.as_mut() {
            s.spawns += 1;
            s.character_client_pending = Some(m);
        }
        // Server: CharacterAdded, then the old character's Destroying.
        self.with_side(Side::Server, |rt, _, _| {
            rt.fire(player, "CharacterAdded", vec![rt.inst(m)]);
            rt.dispatch();
        });
        destroy_old(self);
    }

    /// The client's half of a character a script set (`adopt_character`),
    /// once the model has replicated (one parented later comes later): the
    /// property, with the model's LocalScripts held until the client's
    /// CharacterAdded; the camera on its Humanoid; CharacterAdded; the
    /// scripts — a spawn's order (`spawn_character`).
    fn character_client_half(&mut self) {
        let Some((player, m)) = self
            .play
            .as_ref()
            .and_then(|s| s.character_client_pending.map(|m| (s.player, m)))
        else {
            return;
        };
        if !self.doc.exists(m) {
            if let Some(s) = self.play.as_mut() {
                s.character_client_pending = None;
            }
            return;
        }
        self.replicate_now();
        let (Some(cp), Some(cm)) = self
            .play
            .as_ref()
            .map(|s| (s.map.s2c.get(&player).copied(), s.map.s2c.get(&m).copied()))
            .unwrap_or((None, None))
        else {
            return;
        };
        if let Some(s) = self.play.as_mut() {
            s.character_client_pending = None;
        }
        self.record(RepOp::Prop(player, "Character".into()));
        self.with_side(Side::Client, |rt, _, _| {
            if let Some(mut w) = rt.world_mut() {
                w.hold_character_scripts = true;
            }
        });
        self.replicate_now();
        let held = self
            .with_side(Side::Client, |rt, _, _| {
                rt.world_mut()
                    .map(|mut w| {
                        w.hold_character_scripts = false;
                        std::mem::take(&mut w.held)
                    })
                    .unwrap_or_default()
            })
            .unwrap_or_default();
        let humanoid = self
            .doc
            .dom
            .get_by_ref(m)
            .and_then(|i| {
                i.children()
                    .iter()
                    .copied()
                    .find(|c| self.doc.class_of(*c).is_some_and(|k| k == "Humanoid"))
            });
        let (chum, ccam, local) = self
            .play
            .as_ref()
            .map(|s| {
                let chum = humanoid.and_then(|h| s.map.s2c.get(&h).copied());
                let cd = s.other_doc.as_ref();
                let ccam = cd.and_then(|cd| match cd.workspace().and_then(|ws| cd.prop(ws, "CurrentCamera")) {
                    Some(Variant::Ref(c)) if cd.exists(c) => Some(c),
                    _ => None,
                });
                let local = cd.map(|cd| client_scripts(cd, &[Some(cm)])).unwrap_or_default();
                (chum, ccam, local)
            })
            .unwrap_or((None, None, Vec::new()));
        let scripts: Vec<Ref> = held.into_iter().chain(local).collect();
        self.with_side(Side::Client, |rt, _, _| {
            if let (Some(cam), Some(h)) = (ccam, chum) {
                rt.set(cam, "CameraSubject", rt.inst(h));
            }
            rt.fire(cp, "CharacterAdded", vec![rt.inst(cm)]);
            rt.dispatch();
            for r in scripts {
                rt.start_collected(r);
            }
            rt.dispatch();
        });
    }

    fn starter_character(&self) -> Option<(Ref, RigType)> {
        let root = self.doc.dom.root_ref();
        let sp = self.doc.find_child(root, "StarterPlayer")?;
        let sc = self.doc.dom.get_by_ref(sp)?.children().iter().copied().find(|c| {
            self.doc.dom.get_by_ref(*c).is_some_and(|i| i.name == "StarterCharacter" && i.class == "Model")
        })?;
        self.doc.dom.descendants_of(sc).find(|i| i.class == "Humanoid")?;
        let r15 = self.doc.find_named(sc, "UpperTorso").is_some();
        Some((sc, if r15 { RigType::R15 } else { RigType::R6 }))
    }

    /// The place's avatar setting (StarterPlayer.GameSettingsAvatar: R6 /
    /// R15; PlayerChoice leaves it to the avatar).
    pub fn place_rig(&self) -> Option<RigType> {
        let root = self.doc.dom.root_ref();
        self.doc
            .find_child(root, "StarterPlayer")
            .and_then(|sp| rustudio_render::scene::enum_u32(self.doc.prop(sp, "GameSettingsAvatar")))
            .or_else(|| {
                self.doc
                    .find_avatar_body_rules()
                    .and_then(|b| rustudio_render::scene::enum_u32(self.doc.prop(b, "AvatarType")))
            })
            .and_then(|v| match v {
                0 => Some(RigType::R6),
                1 => Some(RigType::R15),
                _ => None,
            })
    }

    /// Which rig the next character gets and which input decided it: the
    /// picker when it names one (an explicit choice wins), else the place's
    /// avatar setting, else the signed-in avatar, else the default (R15).
    pub fn rig_choice(&self) -> (RigType, RigSource) {
        if let Some(r) = self.play_rig {
            return (r, RigSource::Picker);
        }
        if let Some(r) = self.place_rig() {
            return (r, RigSource::Place);
        }
        if let Some(a) = self.account.avatar() {
            return (
                if a.r15 { RigType::R15 } else { RigType::R6 },
                RigSource::Avatar,
            );
        }
        let def = if mech::DEFAULT_RIG_R15 {
            RigType::R15
        } else {
            RigType::R6
        };
        (def, RigSource::Default)
    }

    /// Rig type, colours and scales for the next character: the rig from
    /// [`Self::rig_choice`]; colours and (R15) scales from the signed-in
    /// avatar when it has been fetched, else the default body's.
    fn character_look(&self) -> (RigType, rig::BodyColors, rig::Scales) {
        let (rig, _) = self.rig_choice();
        match self.account.avatar() {
            Some(a) => (
                rig,
                a.colors,
                if rig == RigType::R15 {
                    a.scales
                } else {
                    rig::Scales::default()
                },
            ),
            None => (rig, rig::BodyColors::default(), rig::Scales::default()),
        }
    }

    /// A property of the player's Humanoid as its owner (the client) has it.
    fn owned_humanoid_prop(&self, h: Ref, name: &str) -> Option<Variant> {
        let client = self
            .play
            .as_ref()
            .and_then(|s| s.other_doc.as_ref().zip(s.map.s2c.get(&h).copied()));
        match client {
            Some((cd, ch)) => cd.prop(ch, name),
            None => self.doc.prop(h, name),
        }
    }

    fn owned_humanoid_f32(&self, h: Ref, name: &str, default: f32) -> f32 {
        f32_of(self.owned_humanoid_prop(h, name)).unwrap_or(default)
    }

    fn humanoid_f32(&self, h: Ref, name: &str, default: f32) -> f32 {
        f32_of(self.doc.prop(h, name)).unwrap_or(default)
    }

    /// Unseats the local character via `__rs_unseat` if it is currently seated.
    fn unseat_character(&mut self) {
        let seated = self
            .play
            .as_mut()
            .and_then(|s| s.character.as_mut())
            .and_then(|ch| ch.seat.take().map(|seat| (ch.humanoid, seat)));
        if let Some((humanoid, seat)) = seated {
            self.with_side(Side::Server, |rt, _, _| {
                rt.spawn_global("__rs_unseat", vec![rt.inst(humanoid), rt.inst(seat)]);
                rt.dispatch();
            });
        }
    }

    fn respawn_time(&self) -> f32 {
        let root = self.doc.dom.root_ref();
        self.doc
            .find_child(root, "Players")
            .and_then(|p| f32_of(self.doc.prop(p, "RespawnTime")))
            .map(|t| t.max(0.0))
            .unwrap_or(mech::RESPAWN_TIME)
    }

    /// Death: joints break (BreakJointsOnDeath), the parts fall loose, and
    /// the character respawns after Players.RespawnTime.
    fn kill_character(&mut self) {
        let auto = self.character_auto_loads();
        let respawn_time = self.respawn_time();
        let (model, humanoid, parts) = {
            let Some(s) = self.play.as_mut() else { return };
            let Some(ch) = s.character.as_mut() else {
                return;
            };
            if ch.dead {
                return;
            }
            ch.dead = true;
            ch.state = State::Dead;
            s.respawn_at = auto.then(|| s.time + respawn_time as f64);
            let parts: Vec<Ref> = self
                .doc
                .dom
                .descendants_of(ch.model)
                .filter(|i| doc::is_a(&i.class, "BasePart"))
                .map(|i| i.referent())
                .collect();
            (ch.model, ch.humanoid, parts)
        };
        self.unseat_character();
        self.drop_equipped();
        self.unequip_client_tool_dropped();
        let break_joints = !matches!(
            self.doc.prop(humanoid, "BreakJointsOnDeath"),
            Some(Variant::Bool(false))
        );
        let mut motors = Vec::new();
        if break_joints {
            motors = self
                .doc
                .dom
                .descendants_of(model)
                .filter(|i| rustudio_engine::rig::is_animated_joint(&i.class))
                .map(|i| i.referent())
                .collect();
            for m in &motors {
                self.doc.dom.transfer_within(*m, Ref::none());
                self.doc.mark_tree(*m);
            }
            // An upgraded R15 body's ball sockets are disabled with it (Studio).
            for b in rustudio_engine::rig::ball_sockets(&self.doc, model) {
                if let Some(inst) = self.doc.dom.get_by_ref_mut(b) {
                    inst.properties.insert(ustr("Enabled"), Variant::Bool(false));
                }
                self.doc.mark_prop(b, ustr("Enabled"));
                self.record(RepOp::Prop(b, "Enabled".into()));
            }
            for r in &parts {
                if let Some(inst) = self.doc.dom.get_by_ref_mut(*r) {
                    inst.properties
                        .insert(ustr("CanCollide"), Variant::Bool(true));
                }
                self.doc.mark_prop(*r, ustr("CanCollide"));
                // (The client reads it too: Studio's probe T14 sees every limb
                // CanCollide true in the frame the joints go.)
                self.record(RepOp::Prop(*r, "CanCollide".into()));
            }
        }
        if let Some(s) = self.play.as_mut() {
            // The character's assembly splits (BreakJointsOnDeath): each part
            // its own body, keeping the velocity the assembly had.
            {
                let v = s.physics.humanoid_root(model).map(|(_, v, _)| v);
                s.physics.remove_humanoid(model);
                if let Some(v) = v {
                    for r in &parts {
                        s.physics.set_velocity(*r, v);
                    }
                }
            }
            s.physics.skip.retain(|x| !parts.contains(x));
            s.physics.dead_parts.extend(parts.iter().copied());
            // The server takes the loose parts over; the client shows its copy through
            // the interpolation buffer from now on (studio path).
            if s.physics.studio.is_some() && s.client.is_some() {
                for r in &parts {
                    s.handover.insert(*r, Default::default());
                    s.map.buffered.insert(*r);
                }
            }
            s.physics.refresh(parts.iter().copied());
        }
        for m in motors {
            self.record(RepOp::Parent(m));
        }
        if auto {
            self.warn(format!(
                "{} died; respawning in {:.0} s",
                self.player_name(),
                respawn_time
            ));
        } else {
            self.warn(format!(
                "{} died (CharacterAutoLoads is off: a script must call LoadCharacter)",
                self.player_name()
            ));
        }
    }

    /// The client copies of the parts the server took over (`kill_character`): once a
    /// frame, after the frame's replication, the server's state goes into each part's
    /// buffer and the client copy takes the buffer's pose (CHAR-NOTES round DEATH).
    fn handover_frame(&mut self) {
        let Some(s) = self.play.as_mut() else { return };
        if s.handover.is_empty() {
            return;
        }
        let now = s.time;
        if s.other_doc.is_none() {
            return;
        }
        let mut writes: Vec<(Ref, Xform)> = Vec::new();
        let gone: Vec<Ref> = s.handover.keys().copied().filter(|r| self.doc.dom.get_by_ref(*r).is_none()).collect();
        for r in gone {
            s.handover.remove(&r);
            s.map.buffered.remove(&r);
        }
        for (r, h) in s.handover.iter_mut() {
            let (Some(c), Some(Variant::CFrame(cf))) = (s.map.s2c.get(r).copied(), self.doc.prop(*r, "CFrame")) else {
                continue;
            };
            let owner = Xform::from_cframe(&cf);
            let (v, w) = s.physics.part_motion(*r).unwrap_or((Vec3::ZERO, Vec3::ZERO));
            let shown = s
                .other_doc
                .as_ref()
                .and_then(|d| match d.prop(c, "CFrame") {
                    Some(Variant::CFrame(x)) => Some(Xform::from_cframe(&x)),
                    _ => None,
                })
                .unwrap_or(owner);
            if let Some(x) = h.frame(now, (owner, v, w), shown) {
                writes.push((c, x));
            }
        }
        if writes.is_empty() {
            return;
        }
        self.with_side(Side::Client, |rt, _, _| {
            if let Some(mut w) = rt.world_mut() {
                let d = w.dm();
                for (c, x) in &writes {
                    if let Some(i) = d.dom.get_by_ref_mut(*c) {
                        i.properties.insert(ustr("CFrame"), Variant::CFrame(x.to_cframe()));
                    }
                    d.mark_prop(*c, ustr("CFrame"));
                }
            }
        });
    }

    fn respawn(&mut self) {
        if let Some(old) = self.play.as_ref().and_then(|s| s.character.as_ref()).map(|c| c.model) {
            self.fire_character_removing(old);
        }
        self.unseat_character();
        // The tool it held goes with it (it isn't put back in the Backpack).
        self.drop_equipped();
        self.unequip_client_tool_dropped();
        // The old character leaves Workspace before the new one is stored and
        // CharacterAdded fires, and is destroyed (Destroying on it and all it
        // holds; a no-op when a script destroyed it already) only after: the
        // Character setter's pre-store hook emits CharacterRemoving, detaches
        // and defers the disposal (Studio Play's server: Removing, detach ->
        // new CharacterAdded -> old Destroying).
        let old = self.play.as_mut().and_then(|s| s.character.take()).map(|c| c.model);
        if let Some(old) = old {
            let parts: Vec<Ref> = self
                .doc
                .dom
                .descendants_of(old)
                .filter(|i| doc::is_a(&i.class, "BasePart"))
                .map(|i| i.referent())
                .collect();
            if let Some(s) = self.play.as_mut() {
                s.physics.remove_humanoid(old);
                s.physics.skip.retain(|x| !parts.contains(x));
                s.physics.dead_parts.retain(|x| !parts.contains(x));
                s.physics.refresh(parts.iter().copied());
            }
            self.with_side(Side::Server, |rt, _, _| {
                rt.apply_parent(old, Ref::none());
                rt.dispatch();
            });
        }
        if let Some(s) = self.play.as_mut() {
            s.game.states_off.clear();
            s.game.forced_state = None;
            s.game.sit_on = None;
            s.game.jump = false;
            s.game.move_target = None;
            s.game.move_target_elapsed = 0.0;
        }
        self.spawn_character();
        if let Some(old) = old {
            self.with_side(Side::Server, |rt, _, _| {
                rt.apply_destroy(old);
                rt.dispatch();
            });
        }
    }

    /// Copies StarterGear on every spawn and refreshes the StarterPack
    /// tools on later spawns. Returns the copies for client LocalScripts.
    fn refill_backpack(&mut self, player: Ref, first: bool) -> Vec<Ref> {
        let Some(bp) = self.doc.find_child(player, "Backpack") else {
            return Vec::new();
        };
        if !first {
            let old = self.doc.dom.get_by_ref(bp)
                .map(|i| i.children().to_vec())
                .unwrap_or_default();
            self.with_side(Side::Server, |rt, _, _| {
                for c in &old {
                    rt.apply_destroy(*c);
                }
            });
        }
        let _ = first;
        let pack = self.doc.find_child(self.doc.dom.root_ref(), "StarterPack");
        let gear = self.doc.find_child(player, "StarterGear");
        let mut copies = Vec::new();
        for source in [pack, gear].into_iter().flatten() {
            let children = self.doc.dom.get_by_ref(source)
                .map(|i| i.children().to_vec())
                .unwrap_or_default();
            for child in children {
                let copy = self.doc.dom.clone_within(child);
                self.doc.dom.transfer_within(copy, bp);
                self.doc.mark_tree(copy);
                self.record(RepOp::Parent(copy));
                copies.push(copy);
            }
        }
        if copies.is_empty() {
            return copies;
        }
        let scripts: Vec<Ref> = copies
            .iter()
            .flat_map(|c| self.server_scripts(Some(*c)))
            .collect();
        self.with_side(Side::Server, |rt, _, _| {
            for r in scripts {
                rt.start_collected(r);
            }
            rt.dispatch();
        });
        copies
    }

    /// After the client's scripts ran: UserInputService.MouseBehavior /
    /// MouseIconEnabled (the view grabs the cursor) and UserGameSettings.RotationType.
    fn read_client_input_state(&mut self) {
        let Some(s) = self.play.as_mut() else { return };
        if let Some(cd) = s.other_doc.as_ref() {
            if let Some(u) = cd.find_child(cd.dom.root_ref(), "UserInputService") {
                let inst = cd.dom.get_by_ref(u);
                s.mouse_behavior = match inst.and_then(|i| i.properties.get(&ustr("MouseBehavior")))
                {
                    Some(Variant::Enum(e)) => e.to_u32(),
                    _ => 0,
                };
                s.mouse_icon = !matches!(
                    inst.and_then(|i| i.properties.get(&ustr("MouseIconEnabled"))),
                    Some(Variant::Bool(false))
                );
            }
            // The cursor image: UserInputService.MouseIcon wins over the
            // PlayerMouse's Icon (Roblox); "" means the system arrow.
            let content = |r: Ref, name: &str| match cd.prop(r, name) {
                Some(Variant::String(t)) => Some(t),
                Some(Variant::ContentId(c)) => Some(c.as_str().to_string()),
                Some(Variant::Content(c)) => c.as_uri().map(|u| u.to_string()),
                _ => None,
            }
            .filter(|t| !t.trim().is_empty());
            let uis_icon = cd
                .find_child(cd.dom.root_ref(), "UserInputService")
                .and_then(|u| content(u, "MouseIcon"));
            let mouse = s
                .client
                .as_ref()
                .and_then(|c| c.world.as_ref())
                .and_then(|w| w.input.mouse);
            s.cursor_image = uis_icon.or_else(|| mouse.and_then(|m| content(m, "Icon")));
        }
        if let Some(c) = s.client.as_ref() {
            let rot: Option<String> = c
                .runtime
                .lua
                .globals()
                .get::<mlua::Table>("__rs_user_game_settings")
                .ok()
                .and_then(|t| t.get::<Value>("RotationType").ok())
                .and_then(|v| match v {
                    Value::UserData(ud) => ud.borrow::<LEnumItem>().ok().map(|e| e.name.clone()),
                    _ => None,
                });
            s.camera_relative = rot.as_deref() == Some("CameraRelative");
        }
    }

    /// Each joint's Motor6D.Transform as its owner (the client) has it: what
    /// the Animator's tracks, or the game's own scripts, wrote this frame.
    /// Keyed by the server's motor; unset ones are left out.
    fn joint_transforms(&self) -> HashMap<Ref, Xform> {
        let mut out = HashMap::new();
        let Some(s) = self.play.as_ref() else {
            return out;
        };
        let Some(ch) = s.character.as_ref() else {
            return out;
        };
        for j in &ch.rig.joints {
            let client = s.other_doc.as_ref().zip(s.map.s2c.get(&j.motor).copied());
            let v = match client {
                Some((cd, m)) => cd
                    .dom
                    .get_by_ref(m)
                    .and_then(|i| i.properties.get(&ustr("Transform")).cloned()),
                None => self
                    .doc
                    .dom
                    .get_by_ref(j.motor)
                    .and_then(|i| i.properties.get(&ustr("Transform")).cloned()),
            };
            if let Some(Variant::CFrame(cf)) = v {
                out.insert(j.motor, Xform::from_cframe(&cf));
            }
        }
        out
    }

    /// The client Humanoid's MoveDirection (at most length 1; it only has a
    /// vertical part while swimming) and AutoRotate, for the server-side
    /// `humanoid`.
    fn client_move_request(&self, humanoid: Ref) -> (Vec3, bool) {
        let Some(s) = self.play.as_ref() else {
            return (Vec3::ZERO, true);
        };
        let Some((cd, h)) = s.other_doc.as_ref().zip(s.map.s2c.get(&humanoid).copied()) else {
            return (Vec3::ZERO, true);
        };
        let dir = match cd.prop(h, "MoveDirection") {
            Some(Variant::Vector3(v)) => Vec3::new(v.x, v.y, v.z),
            _ => Vec3::ZERO,
        };
        let dir = if dir.length() > 1.0 {
            dir.normalize()
        } else {
            dir
        };
        let auto = !matches!(cd.prop(h, "AutoRotate"), Some(Variant::Bool(false)));
        (if dir.is_finite() { dir } else { Vec3::ZERO }, auto)
    }

    /// Seats (Seat / VehicleSeat), as Roblox does them: touching an enabled,
    /// empty seat (or Seat:Sit) sits the humanoid — a SeatWeld from the seat
    /// to the HumanoidRootPart, Seat.Occupant, Humanoid.Sit and SeatPart —
    /// and jumping, Sit = false, a removed SeatWeld or a gone / disabled seat
    /// gets it up again. The welds and properties are made by the server's
    /// library (`__rs_seat` / `__rs_unseat`) so they replicate and fire
    /// Changed like a script's.
    fn update_seat(&mut self, humanoid: Ref, jump: bool, dt: f32) -> Option<SeatChange> {
        let (seat, touching, cooldown, root, dead, asked, seat_off, seen) = {
            let s = self.play.as_mut()?;
            let asked = s.game.sit_on.take();
            let off = s.game.states_off.contains("Seated");
            let ch = s.character.as_mut()?;
            ch.seat_cooldown = (ch.seat_cooldown - dt).max(0.0);
            let seen = std::mem::replace(&mut ch.seat_seen, ch.touching.clone());
            (
                ch.seat,
                ch.touching.clone(),
                ch.seat_cooldown,
                ch.rig.root,
                ch.dead,
                asked,
                off,
                seen,
            )
        };
        let seat_part = |doc: &Document, r: Ref| {
            doc.class_of(r)
                .is_some_and(|c| c == "Seat" || c == "VehicleSeat")
                && doc.dom.get_by_ref(r).is_some_and(|i| i.parent().is_some())
        };
        let usable = |doc: &Document, r: Ref| {
            seat_part(doc, r) && !matches!(doc.prop(r, "Disabled"), Some(Variant::Bool(true)))
        };
        // The client's Sit going from true to false (its LocalScript stood up).
        let client_sit = matches!(self.owned_humanoid_prop(humanoid, "Sit"), Some(Variant::Bool(true)));
        let client_stood = {
            let ch = self.play.as_mut().and_then(|s| s.character.as_mut());
            ch.map(|c| std::mem::replace(&mut c.client_sit, client_sit) && !client_sit).unwrap_or(false)
        };
        if let Some(seat) = seat {
            let by_weld = self.play.as_ref().and_then(|s| s.character.as_ref()).is_some_and(|c| c.dynamic.seat_by_weld);
            let held = if by_weld { seat_part(&self.doc, seat) } else { usable(&self.doc, seat) };
            let gone = !held
                || self.doc.find_named(seat, "SeatWeld").is_none()
                || client_stood
                || matches!(self.doc.prop(humanoid, "Sit"), Some(Variant::Bool(false)));
            if !(jump || gone || dead) {
                return None;
            }
            self.with_side(Side::Server, |rt, _, _| {
                rt.spawn_global("__rs_unseat", vec![rt.inst(humanoid), rt.inst(seat)]);
                rt.dispatch();
            });
            // Out of the seat: the capsule rises clear of the seat's top (it
            // sat sunk into it).
            let top = rustudio_render::scene::xform_of(&self.doc, seat).map(|xf| {
                let h = match self.doc.prop(seat, "Size") {
                    Some(Variant::Vector3(v)) => v.y,
                    _ => 1.0,
                };
                xf.pos.y + h / 2.0
            });
            if let Some(ch) = self.play.as_mut().and_then(|s| s.character.as_mut()) {
                ch.seat = None;
                ch.dynamic.seat_left = Some(seat);
                ch.seat_cooldown = mech::SEAT_COOLDOWN_S;
                if let Some(top) = top {
                    let clear = top
                        + mech::CHARACTER_HALF_HEIGHT
                        + mech::CHARACTER_RADIUS
                        + mech::CHARACTER_HOVER;
                    ch.body.pos.y = ch.body.pos.y.max(clear);
                }
            }
            return Some(SeatChange {
                active: false,
                seat: Some(seat),
            });
        }
        if dead || seat_off {
            return None;
        }
        let empty = |doc: &Document, r: Ref| match doc.prop(r, "Occupant") {
            Some(Variant::Ref(o)) => o.is_none() || o == humanoid,
            _ => true,
        };
        // Only a touch that began (Studio: standing on a seat after jumping
        // off it doesn't sit again; round 22 movement_probe seat).
        // The seat just left doesn't seat again for a while; another one
        // does at once (Studio 0.747: a different Seat touched 0.7 s after
        // leaving one seats the character, the same one doesn't).
        let left = self.play.as_ref().and_then(|s| s.character.as_ref()).and_then(|c| c.dynamic.seat_left);
        let touched = touching
            .iter()
            .copied()
            .filter(|r| !seen.contains(r))
            .filter(|r| cooldown <= 0.0 || Some(*r) != left)
            .find(|r| usable(&self.doc, *r) && empty(&self.doc, *r));
        // With the dynamic Humanoid a touch seats `SEAT_TOUCH_FRAMES` later
        // (the server's SeatWeld on its way back: play_humanoid.rs).
        let touched = {
            let ch = self.play.as_mut().and_then(|s| s.character.as_mut())?;
            match (ch.dynamic.seat_wait, touched) {
                (None, Some(r)) => {
                    ch.dynamic.seat_wait = Some((r, hum_glue::SEAT_TOUCH_FRAMES - 1));
                    None
                }
                (Some((r, 0)), _) => {
                    ch.dynamic.seat_wait = None;
                    Some(r).filter(|r| usable(&self.doc, *r) && empty(&self.doc, *r))
                }
                (Some((r, n)), _) => {
                    ch.dynamic.seat_wait = Some((r, n - 1));
                    None
                }
                (None, None) => None,
            }
        };
        // Seat:Sit takes a Disabled seat too (upstream 6fddde3).
        let asked = asked.filter(|r| seat_part(&self.doc, *r));
        let by_sit = asked.is_some_and(|r| !usable(&self.doc, r));
        let pick = asked.or(touched)?;
        self.with_side(Side::Server, |rt, _, _| {
            rt.spawn_global(
                "__rs_seat",
                vec![rt.inst(humanoid), rt.inst(pick), rt.inst(root)],
            );
            rt.dispatch();
        });
        if let Some(ch) = self.play.as_mut().and_then(|s| s.character.as_mut()) {
            ch.seat = Some(pick);
            ch.dynamic.seat_by_weld = by_sit;
        }
        // Mirror the character's new seated CFrames onto the client document
        // right away so that when SeatWeld replicates to the client,
        // entering_joint_moves sees the character already at the seat rather
        // than pulling an unanchored vehicle to the character's old position.
        if let Some(root_xf) = rustudio_render::scene::xform_of(&self.doc, root) {
            let pose = self
                .play
                .as_ref()
                .and_then(|s| s.character.as_ref())
                .map(|ch| ch.rig.solve(root_xf, &ch.dynamic.transforms));
            if let Some(pose) = pose {
                if let Some(s) = self.play.as_mut() {
                    if let Some(cdoc) = s.other_doc.as_mut() {
                        rig::write_pose(cdoc, &pose, Some(&s.map.s2c));
                    }
                    if let Some(ch) = s.character.as_mut() {
                        ch.last_root = Some(root_xf);
                    }
                }
            }
        }
        Some(SeatChange {
            active: true,
            seat: Some(pick),
        })
    }

    /// Players.CharacterAutoLoads (default true).
    pub(super) fn character_auto_loads(&self) -> bool {
        let root = self.doc.dom.root_ref();
        !self.doc.find_child(root, "Players").is_some_and(|p| {
            matches!(
                self.doc.prop(p, "CharacterAutoLoads"),
                Some(Variant::Bool(false))
            )
        })
    }

    /// Join the outstanding job. Bench summaries also use this to read the
    /// completed world's counts after collecting their final display frame.
    pub(crate) fn wait_for_play_physics(&mut self) {
        let Some(s) = self.play.as_mut() else { return };
        let Some(pending) = s.pending_frame.as_mut() else { return };
        if let Some(job) = pending.job.take() {
            let (physics, ready) = job.join();
            s.physics.0 = Some(physics);
            pending.ready = Some(ready);
        }
    }

    fn capture_play_keys(&mut self, keyboard: &PlayKeyboard) -> PlayKeys {
        // Keys: character movement and UserInputService (client side).
        // A focused TextBox has the keys: the character doesn't hear them, but
        // UserInputService still does, with gameProcessedEvent true (chat typing).
        // The key positions are physical, like Roblox's KeyCodes: WASD moves
        // from the keys labelled ZQSD on AZERTY (src/keys.rs).
        let textbox = keyboard.textbox;
        // No-UI runs report every key Roblox has a KeyCode for (F5–F12, /).
        let all_keys = keyboard.no_ui;
        let blocked = keyboard.blocked
            || self.play.as_ref().is_some_and(|s| s.game.menu_open);
        let typing = blocked || textbox;
        let raw_keys: HashSet<String> = if blocked {
            HashSet::new()
        } else {
            let mut k: HashSet<String> = self
                .phys
                .iter()
                .filter_map(|k| key_name(k, all_keys))
                .map(String::from)
                .collect();
            // egui reports modifiers apart from keys (shift-lock is LeftShift).
            let mods = keyboard.modifiers;
            for (on, name) in [
                (mods.shift || keyboard.shift, "LeftShift"),
                (mods.ctrl, "LeftControl"),
                (mods.alt, "LeftAlt"),
            ] {
                if on {
                    k.insert(name.to_string());
                }
            }
            k
        };
        let keys: HashSet<String> = if typing { HashSet::new() } else { raw_keys.clone() };
        // (name, gameProcessedEvent)
        let (began, ended): (Vec<(String, bool)>, Vec<(String, bool)>) = {
            let s = self.play.as_mut().expect("playing");
            let mut b: Vec<(String, bool)> = raw_keys
                .difference(&s.keys_prev)
                .map(|k| (k.clone(), textbox))
                .collect();
            let mut e: Vec<String> = s.keys_prev.difference(&raw_keys).cloned().collect();
            // A tap that came and went between two frames: began and ended now
            // (processed when a TextBox had the keys as it was pressed, the
            // Enter that submits it included).
            let taps = std::mem::take(&mut s.game.key_taps);
            {
                // (Escape only arrives here in no-UI runs, processed, and gets
                // past the menu it just opened or closed.)
                for (k, processed) in taps {
                    if blocked && k != egui::Key::Escape {
                        continue;
                    }
                    let Some(k) = key_name(k, all_keys) else { continue };
                    let k = k.to_string();
                    if !raw_keys.contains(&k)
                        && !s.keys_prev.contains(&k)
                        && !b.iter().any(|(n, _)| *n == k)
                    {
                        b.push((k.clone(), processed));
                        e.push(k);
                    }
                }
            }
            if !blocked {
                // Shift has no key event in egui, only modifier state: a
                // tap pressed and released between two frames (a hitch, a
                // quick press) would never reach shift lock without this.
                let shift = "LeftShift".to_string();
                if !raw_keys.contains(&shift) && !s.keys_prev.contains(&shift) {
                    if keyboard.shift_tapped {
                        b.push((shift.clone(), textbox));
                        e.push(shift);
                    }
                }
            }
            for (k, p) in &b {
                if *p {
                    s.keys_processed.insert(k.clone());
                }
            }
            let e = e
                .into_iter()
                .map(|k| {
                    let p = s.keys_processed.remove(&k);
                    (k, p)
                })
                .collect();
            s.keys_prev = raw_keys;
            (b, e)
        };
        if !typing && began.iter().any(|(key, processed)| {
            !processed && matches!(key.as_str(), "W" | "A" | "S" | "D" | "Up" | "Down" | "Space")
        }) {
            self.play_input_pose_due = true;
        }
        PlayKeys {
            focused: keyboard.focused,
            keys,
            began,
            ended,
            perf_stats_toggle: !typing && keyboard.perf_stats_toggle,
        }
    }

    /// One frame of the play session.
    pub fn play_tick(&mut self, ctx: &egui::Context, dt: f32, host: &mut dyn GameHost, no_ui: bool, shift: bool) {
        rustudio_core::load_trace::play_frame();
        let keyboard = PlayKeyboard::read(ctx, self.gui.focus.is_some(), no_ui, shift);
        if self.play_thread.is_some() {
            self.threaded_step(keyboard, dt, host);
        } else if !self.play.as_ref().is_some_and(|s| s.presentation.is_some()) {
            self.step_play(dt, host, &keyboard, false);
        }
    }

    /// One Play step while the compositor sends the window no redraws (another
    /// workspace, minimized): nothing is drawn, and the game sees no keys, as
    /// when Studio's window loses focus.
    pub fn play_tick_hidden(&mut self, dt: f32, host: &mut dyn GameHost, no_ui: bool) {
        let keyboard = PlayKeyboard {
            focused: false,
            blocked: true,
            textbox: false,
            modifiers: egui::Modifiers::default(),
            shift_tapped: false,
            perf_stats_toggle: false,
            no_ui,
            shift: false,
        };
        if self.play_thread.is_some() {
            self.threaded_step(keyboard, dt, host);
        } else if !self.play.as_ref().is_some_and(|s| s.presentation.is_some()) {
            self.step_play(dt, host, &keyboard, false);
        }
    }

    fn hum_script_moves_all(&mut self) {
        let n_clients = self.play.as_ref().map(|s| s.clients.len()).unwrap_or(0);
        if n_clients == 0 {
            return;
        }
        let saved_loaded = self.play.as_ref().map(|s| s.loaded_client).unwrap_or(0);
        for idx in 0..n_clients {
            if let Some(s) = self.play.as_mut() {
                s.swap_loaded_client(idx);
            }
            self.hum_script_moves();
        }
        if let Some(s) = self.play.as_mut() {
            s.swap_loaded_client(saved_loaded);
        }
    }

    /// Whether the gameplay worker should look in on its world's physics
    /// while it waits for the next step (`play_worker_idle`).
    pub(crate) fn play_worker_idle_due(&self) -> bool {
        self.fixed_dt.is_none()
            && self.play.as_ref().is_some_and(|s| {
                s.server_phase.is_none() && s.pending_frame.as_ref().is_some_and(|p| p.job.is_some())
            })
    }

    /// The gameplay worker between steps: once the world's batch has
    /// finished, the tick's server half runs now instead of after the next
    /// display boundary. It needs nothing from that boundary (the keys reach
    /// the client half, which still runs there), and it shortens the next
    /// step's path to its physics batch by the server's scripts and
    /// replication (a test place on a low-end laptop: ~3.3 of ~11 ms). An unfinished
    /// batch is left to the step, which can still hurry it.
    pub(crate) fn play_worker_idle(&mut self) {
        if !self.play_worker_idle_due() {
            return;
        }
        let Some(s) = self.play.as_mut() else { return };
        let Some(pending) = s.pending_frame.as_mut() else { return };
        let Some((physics, ready)) = pending.job.as_ref().and_then(|job| job.try_join()) else { return };
        pending.job = None;
        s.physics.0 = Some(physics);
        pending.ready = Some(ready);
        let Some(pending) = s.pending_frame.take() else { return };
        let _early = rustudio_core::bench::scope("gameplay_early_server");
        self.server_front();
        // (Before the batch's poses land: a script's move of the player's
        // character while it ran, `hum_script_moves`.)
        self.hum_script_moves_all();
        let result = self.play.as_mut().expect("playing").physics.finish_frame(
            &mut self.doc, pending.ready.expect("joined physics frame"),
        );
        let phase = self.finish_server_phase(pending.input, result);
        if let Some(s) = self.play.as_mut() {
            s.server_phase = Some((phase, pending.deferred_dt));
        }
        self.shown_front();
    }

    pub(crate) fn step_play(&mut self, dt: f32, host: &mut dyn GameHost, keyboard: &PlayKeyboard, render_in_parallel: bool) -> bool {
        let mut dt = dt;
        let mut display_keys = None;
        if let Some((phase, deferred)) = self.play.as_mut().and_then(|s| s.server_phase.take()) {
            // (Its server half ran early: play_worker_idle.)
            dt += deferred;
            self.server_front();
            let keys = display_keys.insert(self.capture_play_keys(keyboard));
            self.finish_client_phase(host, phase, keys);
        }
        if let Some(s) = self.play.as_mut() {
            if let Some(pending) = s.pending_frame.as_mut() {
                if let Some(job) = pending.job.as_ref() {
                    let mut result = job.try_join();
                    if result.is_none() && rustudio_physics::physics::hurry_enabled() && job.should_hurry() {
                        // The world's batch is still running: it yields to this
                        // frame (the Humanoids finish their ticks against the
                        // environment held still; the environment's ticks are owed
                        // and caught up between frames, physics.rs `PhysicsJob::hurry`).
                        // Studio's client steps the local character apart from the
                        // server's world, whose physics never holds up its frame.
                        // (Not when hurrying would gain little: `should_hurry`.)
                        job.hurry();
                        let _wait = rustudio_core::bench::scope("physics_pose_wait");
                        let _tail = rustudio_core::bench::scope("physics_hurry_tail");
                        result = Some(pending.job.take().expect("pending physics job").join());
                    }
                    let result = result.or_else(|| {
                        // During movement, continue as soon as physics is
                        // ready. Threaded Play keeps drawing its last snapshot
                        // while this waits, except at the first input edge.
                        let moving = pending.input.humanoids.iter().any(|(_, h)| h.active_input);
                        // On the gameplay worker every step completes: waiting
                        // here blocks only the worker (the viewport keeps
                        // drawing the last publication), while skipping cost a
                        // whole display boundary for a batch that was usually
                        // a few ms from done (a test place on a low-end laptop: 215 of 1,893
                        // displays carried no new state). The direct path
                        // still skips while idle so it never stalls a frame.
                        let must_publish = moving || render_in_parallel;
                        must_publish.then(|| {
                            let _wait = rustudio_core::bench::scope("physics_pose_wait");
                            pending.job.take().expect("pending physics job").join()
                        })
                    });
                    let Some((physics, ready)) = result else {
                        // An unfinished step can miss presentation without
                        // blocking it. Limit the elapsed time the next step
                        // inherits to the same simulation hitch budget.
                        let elapsed = pending.deferred_dt + dt;
                        pending.deferred_dt = elapsed.min(rustudio_core::mech::MAX_FRAME_DT);
                        if elapsed > pending.deferred_dt {
                            rustudio_core::bench::add("physics_elapsed_clipped", f64::from(elapsed - pending.deferred_dt) * 1000.0, 1);
                        }
                        rustudio_core::bench::add("physics_wait_frames", 0.0, 1);
                        return false;
                    };
                    pending.job = None;
                    s.physics.0 = Some(physics);
                    pending.ready = Some(ready);
                }
            }
        }
        if let Some(pending) = self.play.as_mut().and_then(|s| s.pending_frame.take()) {
            if let Some(s) = self.play.as_mut() {
                s.scratch_skip = pending.skip;
            }
            dt += pending.deferred_dt;
            self.server_front();
            // (Before the batch's poses land: a script's move of the player's
            // character while it ran, `hum_script_moves`.)
            self.hum_script_moves_all();
            let result = self.play.as_mut().unwrap().physics.finish_frame(
                &mut self.doc, pending.ready.expect("joined physics frame"),
            );
            // Keyboard edges belong to the upcoming RenderStepped, which
            // feeds the local controller for the batch we prepare below.
            let keys = display_keys.insert(self.capture_play_keys(keyboard));
            self.finish_play_tick(host, pending.input, result, keys);
        }
        let Some(mode) = self.play.as_ref().map(|p| p.mode) else {
            return true;
        };
        // An avatar that arrived after Play started (it wasn't waited for:
        // CharacterAutoLoads off) is the next LoadCharacter's.
        if let (Some(look), Some(s)) = (self.account.avatar(), self.play.as_mut()) {
            for w in [s.server.as_mut().and_then(|server| server.world.as_mut()), s.client.as_mut().and_then(|c| c.world.as_mut())].into_iter().flatten() {
                if w.avatar.is_none() {
                    w.avatar = Some(look.clone());
                }
            }
        }
        // Roblox steps the game by at most 1/15 s a frame: slower frames slow
        // time(), physics and animations, while waits keep wall time (World::realtime).
        let realtime = self.fixed_dt.is_none();
        let elapsed = dt.clamp(0.0, rustudio_core::mech::MAX_FRAME_DT);
        if realtime && dt > elapsed {
            rustudio_core::bench::add("physics_elapsed_clipped", f64::from(dt - elapsed) * 1000.0, 1);
        }
        let dt = elapsed;
        // The in-game menu's Leave stops the session; Reset Character kills
        // the character on the server (Humanoid.Health = 0, as Roblox does).
        if self.play.as_ref().is_some_and(|s| {
            s.game.leave_request
                || s.server.as_ref().and_then(|vm| vm.world.as_ref()).is_some_and(|w| w.shutdown_requested)
                || s.client.as_ref().and_then(|vm| vm.world.as_ref()).is_some_and(|w| w.shutdown_requested)
                || s.clients.iter().flatten().any(|c| c.runtime.world.as_ref().is_some_and(|w| w.shutdown_requested))
        }) {
            self.stop_play(host);
            return true;
        }
        // StudioTestService:EndTest ends the session; the Studio services
        // read the editor's settings (runtime/domains/testing*.rs).
        {
            use rustudio_engine::runtime::domains::testing as t;
            let ended = self.play.as_ref()
                .and_then(|p| p.server.as_ref())
                .and_then(|s| t::take_end_request(&s.runtime.lua));
            if let Some(value) = ended {
                self.stop_play(host);
                host.end_test(value, &self.log);
                return true;
            }
            t::set_editor_state(t::EditorState {
                snap_move: self.snap_move,
                move_inc: self.move_inc,
                snap_rotate: self.snap_rotate,
                rotate_inc: self.rotate_inc,
                local_space: self.local_space,
                ..Default::default()
            });
        }
        if rustudio_core::profiler::active() {
            use rustudio_core::profiler::{counter_unit, frame, Cat, FrameKind, Unit};
            frame(FrameKind::Heartbeat);
            if let Some(s) = self.play.as_ref() {
                let server = s.server.as_ref().map_or(0, |x| x.runtime.lua.used_memory());
                let client = s.client.as_ref().map_or(0, |x| x.runtime.lua.used_memory());
                counter_unit("Luau heap (server)", Cat::Script, Unit::Bytes, server as f64);
                counter_unit("Luau heap (client)", Cat::Script, Unit::Bytes, client as f64);
            }
        }
        self.server_front();
        if let Some(h) = self.play.as_mut().and_then(|s| {
            std::mem::take(&mut s.game.reset_request)
                .then(|| s.character.as_ref().map(|c| c.humanoid))
                .flatten()
        }) {
            self.with_side(Side::Server, |rt, _, _| {
                rt.set(h, "Health", Value::Number(0.0));
            });
        }
        // The menu's Settings: UserGameSettings changes on the client.
        let menu_lua = self
            .play
            .as_mut()
            .map(|s| std::mem::take(&mut s.game.menu.lua))
            .unwrap_or_default();
        for code in menu_lua {
            if let Some(e) = self.run_luau_as(Side::Client, &code, rustudio_engine::runtime::security::CORE) {
                self.warn(format!("Settings: {e}"));
            }
        }

        // 1. Server script changes from last frame reach physics.
        let sc = rustudio_core::bench::scope("p1_physics_sync");
        let physics_sync_mark: u64;
        {
            let Some(s) = self.play.as_mut() else {
                drop(sc);
                return false;
            };
            let Some(w) = s.server.as_mut().and_then(|server| server.world.as_mut()) else {
                eprintln!("step_play: server world unavailable; skipping physics step");
                drop(sc);
                return false;
            };
            let vel = std::mem::take(&mut w.velocity_requests);
            s.physics.sync(&mut self.doc);
            physics_sync_mark = self.doc.journal_end();
            s.physics.set_streaming_visibility(
                s.map.streaming_collider_revision(),
                s.map.unstreamed_parts(),
            );
            if let Some(c) = s.other_doc.as_mut() {
                s.physics.follow_client(&self.doc, c, &s.map.c2s);
            }
            for peer in s.clients.iter_mut().flatten() {
                if let Some(c) = peer.doc.as_mut() {
                    s.physics.follow_client(&self.doc, c, &peer.map.c2s);
                }
            }
            for (r, v) in vel {
                s.physics.set_velocity(r, v);
            }
            // The client's own loose parts near the character, in this world as
            // stand-ins the character stands on and pushes (studio path,
            // physics_client_link.rs).
            if studio_path() && mode == RunMode::Play {
                let _l = rustudio_core::bench::scope("p1b_client_link");
                let model = s.character.as_ref().map(|c| c.model);
                s.physics.link_client_bodies(&s.client_sim, &s.map.c2s, model);
            }
            s.time += dt as f64;
        }

        drop(sc);
        // Clicks, chat, tool keys and mouse buttons from the viewport.
        self.game_inputs();
        // Studio's frame order (checks/humanoid-physics SPEC §0.1): the
        // RunService events before the world steps fire before it, the
        // Humanoid steps between PreAnimation and the Animator.
        {
            let _s = rustudio_core::bench::scope("p2a_lua_pre");
            // (CameraRelative's turn: on the studio path after the client's
            // RenderStepped, at the end of the last frame, `hum_face_camera`.)
            if mode == RunMode::Play && !studio_path() {
                self.hum_face_camera();
            }
            self.lua_pre_physics(mode, dt, 0);
        }
        // 2. Characters (across all simulated clients).
        let sc = rustudio_core::bench::scope("p2_character");
        let n_clients = self.play.as_ref().map(|s| s.clients.len()).unwrap_or(0);
        let active_idx = self.play.as_ref().map(|s| s.active_client).unwrap_or(0);
        let mut hum_outs: Vec<(usize, hum_glue::HumFrameOut)> = Vec::with_capacity(n_clients);
        if mode == RunMode::Play {
            let _s = rustudio_core::bench::scope("p2_player_humanoid");
            for idx in 0..n_clients {
                if let Some(s) = self.play.as_mut() {
                    s.swap_loaded_client(idx);
                }
                let has_live = self.play.as_ref().is_some_and(|s| {
                    s.character.as_ref().is_some_and(|c| !c.dead) && !s.map.gameplay_paused()
                });
                if has_live {
                    let out = self.hum_pre(dt);
                    // (the roots the Animator's markers / Stepped / PreSimulation
                    // write against: `hum_stepped_root`)
                    self.hum_roots_seen();
                    hum_outs.push((idx, out));
                }
            }
            if let Some(s) = self.play.as_mut() {
                s.swap_loaded_client(active_idx);
            }
        }
        {
            let _s = rustudio_core::bench::scope("p2_npc_pre");
            self.npc_pre(dt);
        }
        {
            let _s = rustudio_core::bench::scope("p2b_lua_pre");
            self.lua_pre_physics(mode, dt, 1);
        }
        // The client's writes to its character in Stepped / PreSimulation (a mover's
        // value, AssemblyLinearVelocity) are this frame's (probe T26_presim_*).
        if !hum_outs.is_empty() {
            let _s = rustudio_core::bench::scope("p2_client_writes");
            for &(idx, _) in &hum_outs {
                if let Some(s) = self.play.as_mut() {
                    s.swap_loaded_client(idx);
                }
                if let Some(model) = self.play.as_ref().and_then(|s| s.character.as_ref()).map(|c| c.model) {
                    self.hum_client_writes(model);
                }
            }
            if let Some(s) = self.play.as_mut() {
                s.swap_loaded_client(active_idx);
            }
        }
        // Changes from Stepped / PreSimulation reach this frame's solve.
        {
            let _s = rustudio_core::bench::scope("p2_stepped_sync");
            if let Some(s) = self.play.as_mut() {
                let vel = s.server.as_mut().and_then(|server| server.world.as_mut()).map(|w| std::mem::take(&mut w.velocity_requests)).unwrap_or_default();
                if self.doc.journal_end() != physics_sync_mark {
                    s.physics.sync(&mut self.doc);
                }
                if let Some(c) = s.other_doc.as_mut() {
                    s.physics.follow_client(&self.doc, c, &s.map.c2s);
                }
                for peer in s.clients.iter_mut().flatten() {
                    if let Some(c) = peer.doc.as_mut() {
                        s.physics.follow_client(&self.doc, c, &peer.map.c2s);
                    }
                }
                for (r, v) in vel {
                    s.physics.set_velocity(r, v);
                }
            }
            // If `sync` rebuilt the vehicle assembly (e.g. on the frame SeatWeld was
            // created), re-attach any seated character's FixedJoint to the live seat body.
            for &(idx, _) in &hum_outs {
                if let Some(s) = self.play.as_mut() {
                    s.swap_loaded_client(idx);
                }
                if let Some((model, seat, seat_root)) = self
                    .play
                    .as_ref()
                    .and_then(|s| s.character.as_ref())
                    .and_then(|c| c.seat.map(|seat| (c.model, seat)))
                    .and_then(|(m, seat)| self.seat_root_xform().map(|xf| (m, seat, xf)))
                {
                    if let Some(s) = self.play.as_mut() {
                        s.physics.seat_humanoid(model, Some((seat, seat_root)));
                    }
                }
            }
            if let Some(s) = self.play.as_mut() {
                s.swap_loaded_client(active_idx);
            }
        }
        if !hum_outs.is_empty() {
            for &(idx, _) in &hum_outs {
                if let Some(s) = self.play.as_mut() {
                    s.swap_loaded_client(idx);
                }
                self.hum_stepped_root();
                self.hum_roots_seen();
                let _pose = rustudio_core::bench::scope("p2_humanoid_pose");
                self.hum_pose();
            }
            if let Some(s) = self.play.as_mut() {
                s.swap_loaded_client(active_idx);
            }
        }
        {
            let _pose = rustudio_core::bench::scope("p2_npc_pose");
            self.npc_pose();
            self.server_pose_rigs();
        }

        drop(sc);
        // Keep the rendered document on the UI thread while the solver works
        // on its owned world. Commit and replicate at the next frame boundary.
        let sc = rustudio_core::bench::scope("p3_physics_step");
        self.sync_touch_interest();
        let input = PlayFrameInput {
            mode, dt, realtime, humanoids: hum_outs, local_input_edge: self.play_input_pose_due,
        };
        let s = self.play.as_mut().expect("playing");
        let mut physics = s.physics.0.take().expect("physics is ready");
        physics.set_realtime(realtime);
        let queued = if realtime {
            let mut skip = std::mem::take(&mut s.scratch_skip);
            skip.clone_from(&physics.skip);
            match physics.start_frame(&mut self.doc, dt) {
                Ok(job) => Ok((job, skip)),
                Err(physics) => {
                    s.scratch_skip = skip;
                    Err(physics)
                }
            }
        } else {
            Err(physics)
        };
        match queued {
            Ok((job, skip)) => {
                s.pending_frame = Some(PendingPlayFrame {
                    input, job: Some(job), ready: None, deferred_dt: 0.0, skip,
                });
                self.shown_front();
            }
            Err(mut physics) => {
                let result = physics.step(&mut self.doc, dt);
                s.physics.0 = Some(physics);
                drop(sc);
                let keys = display_keys.get_or_insert_with(|| self.capture_play_keys(keyboard));
                self.finish_play_tick(host, input, result, keys);
            }
        }
        true
    }

    fn finish_play_tick(&mut self, host: &mut dyn GameHost, input: PlayFrameInput, result: StepResult, display_keys: &mut PlayKeys) {
        let phase = self.finish_server_phase(input, result);
        self.finish_client_phase(host, phase, display_keys);
    }

    /// The server half of a finished tick (the world's step published,
    /// touches, server scripts, replication). Its client half follows at
    /// the display boundary with that boundary's keys (`finish_client_phase`);
    /// a gameplay worker whose physics finished early runs this half in
    /// the idle time before the boundary (`play_worker_idle`).
    fn finish_server_phase(&mut self, input: PlayFrameInput, result: StepResult) -> ServerPhase {
        let PlayFrameInput { mode, dt, realtime, humanoids: hum_outs, .. } = input;
        let sc = rustudio_core::bench::scope("p3_physics_publish");
        let n_clients = self.play.as_ref().map(|s| s.clients.len()).unwrap_or(0);
        let active_idx = self.play.as_ref().map(|s| s.active_client).unwrap_or(0);
        let mut char_touches_list: Vec<(usize, rustc_hash::FxHashSet<(Ref, Ref)>)> = Vec::new();
        let mut hum_phases: Vec<ClientHumPhase> = Vec::with_capacity(hum_outs.len());
        {
            let _s = rustudio_core::bench::scope("p3a_npc_post");
            self.npc_post();
            self.server_pose_rigs();
        }
        for (idx, mut o) in hum_outs {
            let _s = rustudio_core::bench::scope("p3a_humanoid_post");
            if let Some(s) = self.play.as_mut() {
                s.swap_loaded_client(idx);
            }
            self.hum_post(&mut o);
            if let Some(touches) = std::mem::take(&mut o.touches) {
                char_touches_list.push((idx, touches));
            }
            if idx == active_idx {
                if let (Some((_, next)), Some(s)) = (o.state_change, self.play.as_mut()) {
                    s.push_state_log(next.enum_name().to_string());
                }
            }
            let seat_change = o.seat_change.take();
            let seat_server = seat_change.as_ref().and_then(|c| c.seat);
            let humanoid_server = o.humanoid.is_some().then_some(o.humanoid);
            hum_phases.push(ClientHumPhase {
                idx,
                state_change: o.state_change,
                seat_change,
                move_event: o.move_event,
                running_speed: o.running_speed,
                humanoid_server,
                seat_server,
            });
        }
        if let Some(s) = self.play.as_mut() {
            s.swap_loaded_client(active_idx);
        }
        for (r, _) in &result.moved {
            self.record(RepOp::Moved(*r));
        }
        // Below FallenPartsDestroyHeight a part is taken out of the tree: its
        // Parent goes to nil (Studio: ChildRemoved and AncestryChanged fire, not
        // Destroying, and it can be parented back), ancestor Models lose a
        // PrimaryPart that fell, and ancestor Models with no remaining BaseParts
        // are removed as well.
        let (fallen_signals, fallen_removed) = unparent_fallen_parts(&mut self.doc, &result.fallen);
        for r in &fallen_removed {
            self.record(RepOp::Parent(*r));
        }
        for (r, old, below) in fallen_signals {
            self.with_side(Side::Server, |rt, _, _| rt.notify_parent(r, old, Ref::none(), below));
        }
        if let Some(s) = self.play.as_mut() {
            s.engine_orphans.extend(fallen_removed);
        }

        drop(sc);
        // Touch events (CanTouch parts only).
        let sc = rustudio_core::bench::scope("p3b_touch_prep");
        let (mut part_touches, mut transient, mut client_only) = self
            .play
            .as_mut()
            .map(|s| {
                (
                    std::mem::take(&mut s.scratch_part_touches),
                    std::mem::take(&mut s.scratch_transient),
                    std::mem::take(&mut s.scratch_client_only),
                )
            })
            .unwrap_or_default();
        part_touches.clear();
        transient.clear();
        client_only.clear();
        let client_doc = self.play.as_ref().and_then(|s| s.other_doc.as_ref());
        let can_touch = |doc: &Document, r: Ref| {
            let v = doc.prop(r, "CanTouch").or_else(|| {
                doc.dom.get_by_ref(r).is_none().then(|| client_doc.and_then(|cd| cd.prop(r, "CanTouch"))).flatten()
            });
            !matches!(v, Some(Variant::Bool(false)))
        };
        let all_char_models: HashSet<Ref> = self
            .play
            .as_ref()
            .map(|s| s.all_character_models().into_iter().collect())
            .unwrap_or_default();
        let is_character_part = |r: Ref| {
            self.play.as_ref().is_some_and(|s| {
                s.physics.hums.of_part.get(&r).is_some_and(|m| all_char_models.contains(m))
            })
        };
        for (a, b, began) in result.touches {
            if !can_touch(&self.doc, a) || !can_touch(&self.doc, b) {
                continue;
            }
            let pair = if char_touches_list.is_empty() {
                None
            } else if is_character_part(a) {
                Some((a, b))
            } else if is_character_part(b) {
                Some((b, a))
            } else {
                None
            };
            if let Some(pair) = pair {
                if began {
                    transient.entry(pair).or_insert(false);
                } else if let Some(ended) = transient.get_mut(&pair) {
                    *ended = true;
                }
            } else {
                part_touches.push((a, b, began));
            }
        }
        let character_touch_start = part_touches.len();
        for (idx, mut now) in char_touches_list {
            if let Some(s) = self.play.as_mut() {
                s.swap_loaded_client(idx);
            }
            let cdoc = self.play.as_ref().and_then(|s| s.other_doc.as_ref());
            now.retain(|(a, b)| {
                let ct = |r: Ref| {
                    let v = self.doc.prop(r, "CanTouch").or_else(|| {
                        self.doc.dom.get_by_ref(r).is_none().then(|| cdoc.and_then(|cd| cd.prop(r, "CanTouch"))).flatten()
                    });
                    !matches!(v, Some(Variant::Bool(false)))
                };
                ct(*a) && ct(*b)
            });
            if let Some(ch) = self.play.as_mut().and_then(|s| s.character.as_mut()) {
                part_touches.extend(now.difference(&ch.touch_pairs).map(|&(a, b)| (a, b, true)));
                part_touches.extend(ch.touch_pairs.difference(&now).map(|&(a, b)| (a, b, false)));
                if idx == active_idx {
                    for (pair @ (a, b), ended) in transient.drain() {
                        if ended && !now.contains(&pair) && !ch.touch_pairs.contains(&pair) {
                            part_touches.extend([(a, b, true), (a, b, false)]);
                        }
                    }
                }
                client_only.extend(part_touches[character_touch_start..].iter().map(|&(_, b, _)| b)
                    .filter(|&r| self.doc.dom.get_by_ref(r).is_none()));
                ch.touching.clear();
                ch.touching.extend(now.iter().map(|&(_, b)| b));
                ch.touching.extend(ch.dynamic.floor_part.filter(|r| {
                    !matches!(self.doc.prop(*r, "CanTouch"), Some(Variant::Bool(false)))
                }));
                ch.touch_pairs = now;
            }
        }
        if let Some(s) = self.play.as_mut() {
            s.swap_loaded_client(active_idx);
        }
        transient.clear();
        if let Some(s) = self.play.as_mut() {
            s.scratch_transient = transient;
        }
        let mut velocities = self
            .play
            .as_mut()
            .map(|s| std::mem::take(&mut s.scratch_velocities))
            .unwrap_or_default();
        if let Some(s) = self.play.as_ref() {
            s.physics.velocities_into(&mut velocities);
        } else {
            velocities.clear();
        }
        let mut state_names: HashMap<Ref, &'static str> = self
            .play
            .as_mut()
            .map(|s| std::mem::take(&mut s.scratch_state_names))
            .unwrap_or_default();
        state_names.clear();
        if let Some(s) = self.play.as_ref() {
            if let Some(c) = s.character.as_ref() {
                state_names.insert(c.humanoid, c.state.enum_name());
            }
            for peer in s.clients.iter().flatten() {
                if let Some(c) = peer.character.as_ref() {
                    state_names.insert(c.humanoid, c.state.enum_name());
                }
            }
        }
        // The other Humanoids (play_npc.rs): their states and this frame's
        // StateChanged / Running / Climbing / Swimming events.
        let npc_events: Vec<npc::NpcEvent> = match self.play.as_mut() {
            Some(s) => {
                state_names.extend(s.npcs.states());
                std::mem::take(&mut s.npcs.events)
            }
            None => Vec::new(),
        };
        drop(sc);
        let sc = rustudio_core::bench::scope("p4_server_lua");
        let root = self.doc.dom.root_ref();
        let run_service = self.doc.find_child(root, "RunService");
        let mut phase = ServerPhase {
            mode, dt, realtime, part_touches, character_touch_start, client_only, velocities,
            state_names, npc_events, hum_phases, server_out: Default::default(),
        };
        phase.server_out = self
            .with_side(Side::Server, |rt, _, _| {
                if let Some(mut w) = rt.world_mut() {
                    w.velocities.clear();
                    w.velocities.extend(phase.velocities.iter().map(|(k, v)| (*k, *v)));
                    w.humanoid_states.clone_from(&phase.state_names);
                }
                phase.fire_touches(rt, None);
                for hp in &phase.hum_phases {
                    hp.fire_humanoid(rt, hp.humanoid_server, hp.seat_server, false);
                }
                phase.fire_npcs(rt, None);
                if let Some(rs) = run_service {
                    rt.fire(rs, "PostSimulation", vec![Value::Number(dt as f64)]);
                    rt.fire(rs, "Heartbeat", vec![Value::Number(dt as f64)]);
                }
                if let Some(mut w) = rt.world_mut() {
                    w.realtime = realtime;
                }
                rt.step(dt as f64);
                rt.world_mut()
                    .map(|mut w| {
                        (
                            std::mem::take(&mut w.died),
                            std::mem::take(&mut w.load_character),
                            std::mem::take(&mut w.character_set),
                        )
                    })
                    .unwrap_or_default()
            })
            .unwrap_or_default();
        self.game_requests(Side::Server);

        drop(sc);
        // 5. Replicate to all clients, then client scripts.
        let sc = rustudio_core::bench::scope("p5_replicate");
        // The server's Animator track slots, then the frame's replication.
        self.with_side(Side::Server, |rt, _, _| rustudio_engine::anim_replicate::publish(&rt.lua));
        for idx in 0..n_clients {
            if let Some(s) = self.play.as_mut() {
                s.swap_loaded_client(idx);
                s.map.begin_frame(dt as f64);
            }
        }
        if let Some(s) = self.play.as_mut() {
            s.swap_loaded_client(active_idx);
        }
        self.replicate();
        for idx in 0..n_clients {
            if let Some(s) = self.play.as_mut() {
                s.swap_loaded_client(idx);
            }
            self.handover_frame();
        }
        if let Some(s) = self.play.as_mut() {
            s.swap_loaded_client(active_idx);
        }
        drop(sc);
        phase
    }

    /// The client half of a finished tick: client scripts with the keys of
    /// this display boundary, the client's own simulation, respawns, the view.
    fn finish_client_phase(&mut self, host: &mut dyn GameHost, mut phase: ServerPhase, display_keys: &mut PlayKeys) {
        let PlayKeys { focused: focused_now, keys, began, ended, perf_stats_toggle } = display_keys;
        let focused_now = *focused_now;
        let active_began = std::mem::take(began);
        let active_ended = std::mem::take(ended);
        let (mode, dt, realtime) = (phase.mode, phase.dt, phase.realtime);
        let mut velocities = std::mem::take(&mut phase.velocities);
        let mut state_names = std::mem::take(&mut phase.state_names);
        let n_clients = self.play.as_ref().map(|s| s.clients.len()).unwrap_or(0);
        let active_idx = self.play.as_ref().map(|s| s.active_client).unwrap_or(0);
        let empty_keys: HashSet<String> = HashSet::new();
        let sc = rustudio_core::bench::scope("p6_client_lua");
        if mode == RunMode::Play {
          let mut active_began_opt = Some(active_began);
          let mut active_ended_opt = Some(active_ended);
          for client_idx in 0..n_clients {
            if let Some(s) = self.play.as_mut() {
                s.swap_loaded_client(client_idx);
            }
            let is_active = client_idx == active_idx;
            let keys: &HashSet<String> = if is_active { keys } else { &empty_keys };
            let began: Vec<(String, bool)> = if is_active {
                active_began_opt.take().unwrap_or_default()
            } else {
                Vec::new()
            };
            let ended: Vec<(String, bool)> = if is_active {
                active_ended_opt.take().unwrap_or_default()
            } else {
                Vec::new()
            };
            let client_focused = is_active && focused_now;
            let client_perf_toggle = is_active && *perf_stats_toggle;
            let hp = phase.hum_phases.iter().find(|h| h.idx == client_idx);
            let humanoid_server = hp.and_then(|h| h.humanoid_server);
            let seat_server = hp.and_then(|h| h.seat_server);
            let prep = rustudio_core::bench::scope("p6a_prep");
            // Server → client refs for just what this phase looks up (touches,
            // the character, humanoid states, moving parts): cloning the whole
            // map (116k instances) was 0.75 ms a frame.
            let current_seat = self
                .play
                .as_ref()
                .and_then(|s| s.character.as_ref())
                .and_then(|c| c.seat);
            let mut map_s2c: rustudio_core::RefMap = self
                .play
                .as_mut()
                .map(|s| std::mem::take(&mut s.scratch_map_s2c))
                .unwrap_or_default();
            map_s2c.clear();
            if let Some(s) = self.play.as_ref() {
                let full = &s.map.s2c;
                map_s2c.extend(
                    phase.part_touches
                        .iter()
                        .flat_map(|(a, b, _)| [*a, *b])
                        .chain(humanoid_server)
                        .chain(seat_server)
                        .chain(current_seat)
                        .chain(velocities.keys().copied())
                        .chain(state_names.keys().copied())
                        .chain(s.character.as_ref().map(|c| c.rig.root))
                        .filter_map(|r| full.get(&r).map(|c| (r, *c))),
                );
            }
            let (crs, cuis) = match self.play.as_ref().and_then(|s| s.other_doc.as_ref()) {
                Some(cd) => {
                    let r = cd.dom.root_ref();
                    (
                        cd.find_child(r, "RunService"),
                        cd.find_child(r, "UserInputService"),
                    )
                }
                None => (None, None),
            };
            self.game_client_inputs();
            self.check_equipped_tool();
            self.check_client_tool();
            let client_touches = self
                .play
                .as_mut()
                .map(|s| std::mem::take(&mut s.client_touches))
                .unwrap_or_default();
            let humanoid_client = humanoid_server.and_then(|h| map_s2c.get(&h).copied());
            let (gui_events, gui_layout, mouse_events, menu_events, menu_open) =
                match self.play.as_mut() {
                    Some(s) => (
                        std::mem::take(&mut s.game.gui_events),
                        std::mem::take(&mut s.game.gui_layout),
                        std::mem::take(&mut s.game.uis_mouse),
                        std::mem::take(&mut s.game.menu_events),
                        s.game.menu_open,
                    ),
                    None => Default::default(),
                };
            let server_buttons = gui_events.iter()
                .filter(|event| matches!(event, GuiEvent::Fire(_, "MouseButton1Down" | "MouseButton1Click", _)))
                .cloned()
                .collect();
            // The game's fingers and their gestures (touch screens).
            let (touches, touch_gestures) = match self.play.as_mut() {
                Some(s) => {
                    s.game.touches_fed = 0;
                    (std::mem::take(&mut s.game.touches), std::mem::take(&mut s.game.touch_gestures))
                }
                None => Default::default(),
            };
            let gui_service = self
                .play
                .as_ref()
                .and_then(|s| s.other_doc.as_ref())
                .and_then(|cd| cd.find_child(cd.dom.root_ref(), "GuiService"));
            // Mouse over the game view: position (GUI coordinates, under the
            // top bar), motion and wheel since last frame.
            let (mouse_xy, mouse_delta, mouse_moved, mouse_move_processed, wheel, wheel_processed) =
                if is_active {
                    match self.play.as_mut() {
                        Some(s) => {
                            let xy = s.game.last_pointer.map(|p| p.xy).unwrap_or([0.0, 0.0]);
                            (
                                xy,
                                std::mem::take(&mut s.mouse_delta),
                                std::mem::take(&mut s.mouse_moved),
                                std::mem::take(&mut s.mouse_move_processed),
                                std::mem::take(&mut s.wheel),
                                std::mem::take(&mut s.wheel_processed),
                            )
                        }
                        None => ([0.0, 0.0], glam::Vec2::ZERO, false, false, 0.0, false),
                    }
                } else {
                    ([0.0, 0.0], glam::Vec2::ZERO, false, false, 0.0, false)
                };
            let (mx, my) = (
                mouse_xy[0] as f64,
                (mouse_xy[1] - mech::GUI_TOP_INSET) as f64,
            );
            // The OS window gained or lost focus since last frame.

            let window_focus_change = if is_active {
                self.play.as_mut().and_then(|s| {
                    (s.window_focused != client_focused).then(|| {
                        s.window_focused = client_focused;
                        client_focused
                    })
                })
            } else {
                None
            };
            let accepts_gamepad = is_active && client_focused && self.play_game_input() && !menu_open;
            let gamepads = if is_active {
                self.play
                    .as_mut()
                    .map(|s| s.gamepads.poll(accepts_gamepad))
                    .unwrap_or_default()
            } else {
                Default::default()
            };
            // Moving parts' velocities on the client, its own character's too.
            let char_root_vel = self
                .play
                .as_ref()
                .and_then(|s| s.character.as_ref())
                .map(|c| (c.rig.root, c.velocity));
            // What the client simulates itself (parts its scripts made or
            // cloned) reads the client world's motion, as in Studio.
            let client_own = self
                .play
                .as_ref()
                .map(|s| s.client_sim.own_motion(&s.map.c2s))
                .unwrap_or_default();
            drop(prep);
            let vehicle_seat_pair: Option<(Ref, Ref)> = current_seat
                .filter(|&seat| self.doc.class_of(seat).as_deref() == Some("VehicleSeat"))
                .and_then(|seat| map_s2c.get(&seat).copied().map(|cseat| (seat, cseat)));
            let vehicle_input: Option<(Ref, Ref, f32, f32, bool)> = vehicle_seat_pair.map(|(seat, cseat)| {
                let fwd = keys.contains("W") || keys.contains("Up");
                let back = keys.contains("S") || keys.contains("Down");
                let right = keys.contains("D") || keys.contains("Right");
                let left = keys.contains("A") || keys.contains("Left");
                let mut tf = (i32::from(fwd) - i32::from(back)) as f32;
                let mut sf = (i32::from(right) - i32::from(left)) as f32;
                if tf == 0.0 && sf == 0.0 {
                    for input in &gamepads.inputs {
                        if input.key == "Thumbstick1" {
                            if input.position.y.abs() > 0.14 {
                                tf = input.position.y.clamp(-1.0, 1.0);
                            }
                            if input.position.x.abs() > 0.14 {
                                sf = input.position.x.clamp(-1.0, 1.0);
                            }
                        }
                    }
                }
                // Mobile touch thumbstick / ControlModule:Move fallback via client
                // Humanoid.MoveDirection projected onto the horizontal camera basis
                // (exact inverse of library.luau M.Move).
                if tf == 0.0 && sf == 0.0 {
                    if let (Some(ch), Some(cd)) = (
                        humanoid_client,
                        self.play.as_ref().and_then(|s| s.other_doc.as_ref()),
                    ) {
                        let move_dir = match cd.prop(ch, "MoveDirection") {
                            Some(Variant::Vector3(v)) => Vec3::new(v.x, v.y, v.z),
                            _ => Vec3::ZERO,
                        };
                        if move_dir.is_finite() && move_dir.length_squared() > 1e-6 {
                            let cam_xf = cd
                                .workspace()
                                .and_then(|ws| match cd.prop(ws, "CurrentCamera") {
                                    Some(Variant::Ref(cr)) if cr.is_some() => Some(cr),
                                    _ => None,
                                })
                                .and_then(|cr| match cd.prop(cr, "CFrame") {
                                    Some(Variant::CFrame(cf)) => Some(Xform::from_cframe(&cf)),
                                    _ => None,
                                });
                            let (look, up) = match cam_xf {
                                Some(xf) => (-xf.rot.z_axis, xf.rot.y_axis),
                                None => (self.cam.forward(), Vec3::Y),
                            };
                            let mut flat = Vec3::new(look.x, 0.0, look.z);
                            if flat.length() < 1e-4 {
                                flat = Vec3::new(up.x, 0.0, up.z) * if look.y > 0.0 { -1.0 } else { 1.0 };
                            }
                            if flat.length() > 1e-4 {
                                let f = flat.normalize();
                                let r = Vec3::new(-f.z, 0.0, f.x);
                                let t = move_dir.dot(f).clamp(-1.0, 1.0);
                                let s = move_dir.dot(r).clamp(-1.0, 1.0);
                                if t.abs() > 1e-3 {
                                    tf = t;
                                }
                                if s.abs() > 1e-3 {
                                    sf = s;
                                }
                            }
                        }
                    }
                }
                let has_input = tf.abs() > 1e-4 || sf.abs() > 1e-4;
                let was_active = self
                    .play
                    .as_ref()
                    .and_then(|s| s.vehicle_engine_active)
                    == Some(seat);
                if let Some(s) = self.play.as_mut() {
                    s.vehicle_engine_active = has_input.then_some(seat);
                }
                (seat, cseat, tf, sf, has_input || was_active)
            });
            if vehicle_seat_pair.is_none() {
                if let Some(s) = self.play.as_mut() {
                    s.vehicle_engine_active = None;
                }
            }
            let read_vehicle_state = |d: &Document, seat_ref: Ref| -> (i32, f32, i32, f32) {
                let i32p = |k: &str| match d.prop(seat_ref, k) {
                    Some(Variant::Int32(n)) => n,
                    Some(Variant::Float32(f)) => f as i32,
                    _ => 0,
                };
                let f32p = |k: &str| match d.prop(seat_ref, k) {
                    Some(Variant::Float32(f)) => f,
                    Some(Variant::Int32(n)) => n as f32,
                    _ => 0.0,
                };
                (i32p("Throttle"), f32p("ThrottleFloat"), i32p("Steer"), f32p("SteerFloat"))
            };
            let server_vehicle_state = vehicle_seat_pair
                .map(|(seat, _)| read_vehicle_state(&self.doc, seat));
            let mut vehicle_changed: Option<(Ref, i32, f32, i32, f32)> = None;
            let lua_sc = rustudio_core::bench::scope("p6b_lua");
            let server_doc_id = self.doc.id;
            self.with_side(Side::Client, |rt, _, _| {
                if let Some((_, cseat, tf, sf, apply_engine)) = vehicle_input {
                    if apply_engine {
                        let ti = if tf > 1e-4 { 1 } else if tf < -1e-4 { -1 } else { 0 };
                        let si = if sf > 1e-4 { 1 } else if sf < -1e-4 { -1 } else { 0 };
                        let (cur_t, cur_tf, cur_s, cur_sf) = rt
                            .world_mut()
                            .map(|w| read_vehicle_state(w.d(), cseat))
                            .unwrap_or((0, 0.0, 0, 0.0));
                        if cur_t != ti {
                            rt.apply_prop(cseat, "Throttle", Variant::Int32(ti));
                        }
                        if (cur_tf - tf).abs() > 1e-4 {
                            rt.apply_prop(cseat, "ThrottleFloat", Variant::Float32(tf));
                        }
                        if cur_s != si {
                            rt.apply_prop(cseat, "Steer", Variant::Int32(si));
                        }
                        if (cur_sf - sf).abs() > 1e-4 {
                            rt.apply_prop(cseat, "SteerFloat", Variant::Float32(sf));
                        }
                    }
                }
                if let Some(mut w) = rt.world_mut() {
                    w.velocities.clear();
                    w.velocities.extend(
                        velocities
                            .iter()
                            .filter_map(|(k, v)| map_s2c.get(k).map(|c| (*c, *v))),
                    );
                    if let Some((root, vel)) = char_root_vel {
                        if let Some(cr) = map_s2c.get(&root) {
                            w.velocities.insert(*cr, vel);
                        }
                    }
                    w.velocities.extend(client_own.iter().map(|(r, m)| (*r, m.0)));
                    // Angular velocities / awake counts for the client's
                    // scripts (domains/world_part.rs reads them by document).
                    let _s = rustudio_core::bench::scope("p6b_mirror");
                    rustudio_physics::physics::live::mirror(server_doc_id, w.d().id, &map_s2c);
                    rustudio_physics::physics::live::overlay_spins(
                        w.d().id,
                        client_own.iter().map(|(r, m)| (*r, (m.1, m.2))),
                    );
                    drop(_s);
                    w.keys_down.retain(|k| keys.contains(k));
                    for k in keys.iter() {
                        if !w.keys_down.contains(k) {
                            w.keys_down.insert(k.clone());
                        }
                    }
                    w.humanoid_states.clear();
                    w.humanoid_states.extend(
                        state_names
                            .iter()
                            .filter_map(|(k, v)| map_s2c.get(k).map(|c| (*c, *v))),
                    );
                    if !gui_layout.is_empty() {
                        // (the client's plugin widgets keep their boxes:
                        // plugin_host/widgets_ui.rs lays them out)
                        let old = std::mem::replace(&mut w.input.gui_layout, gui_layout);
                        host.keep_play_layout(&old, &mut w.input.gui_layout);
                    }
                    w.input.menu_open = menu_open;
                }
                // AbsoluteSize / AbsolutePosition / ViewportSize changes from
                // the new layout (a resized window refits screen-sized GUIs).
                {
                    let _s = rustudio_core::bench::scope("p6b_layout_changes");
                    let _ = rustudio_engine::runtime::ext::fire_layout_changes(&rt.lua);
                }
                // GuiService.MenuOpened / MenuClosed (the Esc menu).
                if let Some(gs) = gui_service {
                    for open in &menu_events {
                        rt.fire(gs, if *open { "MenuOpened" } else { "MenuClosed" }, vec![]);
                    }
                }
                // Input reaches ContextActionService's bound actions, then
                // UserInputService (InputBegan / InputChanged / InputEnded,
                // PointerAction for the wheel), one InputObject per device.
                let ev = |state: &str,
                          uit: &str,
                          key: &str,
                          pos: (f64, f64, f64),
                          delta: (f64, f64),
                          gpe: bool| {
                    let (Ok(st), Ok(ui), Ok(ky)) = (
                        rt.lua.create_string(state),
                        rt.lua.create_string(uit),
                        rt.lua.create_string(key),
                    ) else {
                        if let Some(mut w) = rt.world_mut() {
                            w.push_output(
                                rustudio_core::log::Level::Warn,
                                "Dropped input event: Luau memory limit reached".into(),
                            );
                        }
                        return;
                    };
                    rt.spawn_global(
                        "__rs_input_event",
                        vec![
                            Value::String(st),
                            Value::String(ui),
                            Value::String(ky),
                            Value::Number(pos.0),
                            Value::Number(pos.1),
                            Value::Number(pos.2),
                            Value::Number(delta.0),
                            Value::Number(delta.1),
                            Value::Boolean(gpe),
                        ],
                    );
                };
                rt.spawn_global("__rs_input_frame_end", vec![Value::Number(dt as f64)]);
                // The device's motion sensors' new samples (touch screens).
                if rustudio_engine::device_sensors::available() != (false, false) {
                    rt.spawn_global("__rs_sensor_frame", vec![]);
                }
                // A press reaches UserInputService.InputBegan before the GUI's
                // MouseButton1Down / Up / Click / Activated, even when press and
                // release land in the same frame (the harness's --click).
                let mouse_buttons = |begin: bool| {
                    for (button, down, processed) in &mouse_events {
                        if *down != begin {
                            continue;
                        }
                        let uit = if *button == 1 { "MouseButton1" } else { "MouseButton2" };
                        ev(
                            if *down { "Begin" } else { "End" },
                            uit,
                            "Unknown",
                            (mx, my, 0.0),
                            (0.0, 0.0),
                            *processed,
                        );
                    }
                };
                mouse_buttons(true);
                game::fire_gui_events(rt, gui_events, gui_service);
                // Coalesce consecutive TouchState::Change events per finger id so a
                // 90Hz/120Hz Android touch-move storm during a slow frame fires at most
                // one Luau InputChanged/TouchMoved callback per finger while preserving
                // total accumulated camera/thumbstick delta (dx, dy).
                let touches = coalesce_game_touches(touches);
                // Fingers, after the GUI's events for them: the input action
                // system and the bound actions, then UserInputService's
                // InputBegan / TouchStarted … (src/library.luau
                // `__rs_touch_event`); then the gestures.
                for t in &touches {
                    let (Ok(st), Ok(began_on)) = (
                        rt.lua.create_string(t.state.name()),
                        rt.lua.create_table(),
                    ) else {
                        if let Some(mut w) = rt.world_mut() {
                            w.push_output(
                                rustudio_core::log::Level::Warn,
                                "Dropped touch event: Luau memory limit reached".into(),
                            );
                        }
                        continue;
                    };
                    for r in &t.began_on {
                        let _ = began_on.push(rt.inst(*r));
                    }
                    rt.spawn_global(
                        "__rs_touch_event",
                        vec![
                            Value::String(st),
                            Value::Number(t.id as f64),
                            Value::Number(t.x as f64),
                            Value::Number(t.y as f64),
                            Value::Number(t.dx as f64),
                            Value::Number(t.dy as f64),
                            Value::Boolean(t.sunk),
                            Value::Table(began_on),
                        ],
                    );
                }
                for g in &touch_gestures {
                    use crate::touch_gestures::Gesture;
                    let s = |x: &str| rt.lua.create_string(x).ok().map(Value::String);
                    let points = |pts: &[(f32, f32)]| {
                        let t = rt.lua.create_table().ok()?;
                        for (x, y) in pts {
                            let _ = t.push(rustudio_engine::ltypes::LVector2(glam::Vec2::new(*x, *y)));
                        }
                        Some(Value::Table(t))
                    };
                    let n = |v: f32| Value::Number(v as f64);
                    let args: Option<Vec<Value>> = (|| match g {
                        Gesture::Tap { positions, gpe } => Some(vec![s("Tap")?, points(positions)?, Value::Nil, Value::Nil, Value::Nil, Value::Nil, Value::Nil, Value::Boolean(*gpe)]),
                        Gesture::TapInWorld { pos, processed_by_ui } => {
                            Some(vec![s("TapInWorld")?, points(&[*pos])?, Value::Nil, Value::Nil, Value::Nil, Value::Nil, Value::Nil, Value::Boolean(*processed_by_ui)])
                        }
                        Gesture::LongPress { positions, state, gpe } => {
                            Some(vec![s("LongPress")?, points(positions)?, Value::Nil, Value::Nil, Value::Nil, Value::Nil, s(state.name())?, Value::Boolean(*gpe)])
                        }
                        Gesture::Pan { positions, translation, velocity, state, gpe } => Some(vec![
                            s("Pan")?,
                            points(positions)?,
                            n(translation.0),
                            n(translation.1),
                            n(velocity.0),
                            n(velocity.1),
                            s(state.name())?,
                            Value::Boolean(*gpe),
                        ]),
                        Gesture::Pinch { positions, scale, velocity, state, gpe } => {
                            Some(vec![s("Pinch")?, points(positions)?, n(*scale), n(*velocity), Value::Nil, Value::Nil, s(state.name())?, Value::Boolean(*gpe)])
                        }
                        Gesture::Rotate { positions, rotation, velocity, state, gpe } => {
                            Some(vec![s("Rotate")?, points(positions)?, n(*rotation), n(*velocity), Value::Nil, Value::Nil, s(state.name())?, Value::Boolean(*gpe)])
                        }
                        Gesture::Swipe { direction, touches, gpe } => {
                            Some(vec![s("Swipe")?, Value::Nil, Value::Number(*touches as f64), Value::Nil, Value::Nil, Value::Nil, s(direction.name())?, Value::Boolean(*gpe)])
                        }
                    })();
                    if let Some(args) = args {
                        rt.spawn_global("__rs_touch_gesture", args);
                    } else if let Some(mut w) = rt.world_mut() {
                        w.push_output(
                            rustudio_core::log::Level::Warn,
                            "Dropped touch gesture: Luau memory limit reached".into(),
                        );
                    }
                }
                game::step_smooth_scrolls(rt, dt);
                if let Some(on) = window_focus_change {
                    rt.spawn_global("__rs_window_focus", vec![Value::Boolean(on)]);
                }
                if mouse_moved {
                    ev(
                        "Change",
                        "MouseMovement",
                        "Unknown",
                        (mx, my, 0.0),
                        (mouse_delta.x as f64, mouse_delta.y as f64),
                        mouse_move_processed,
                    );
                }
                if wheel != 0.0 {
                    ev(
                        "Change",
                        "MouseWheel",
                        "Unknown",
                        (mx, my, wheel as f64),
                        (0.0, 0.0),
                        wheel_processed,
                    );
                }
                // Button releases after the GUI's events (Up / Click / Activated).
                mouse_buttons(false);
                phase.fire_touches(rt, Some(&map_s2c));
                for (a, b, started) in &client_touches {
                    let (ev, twin) = if *started { ("Touched", "LocalSimulationTouched") } else { ("TouchEnded", "StoppedTouching") };
                    rt.fire(*a, ev, vec![rt.inst(*b)]);
                    rt.fire(*b, ev, vec![rt.inst(*a)]);
                    if *started {
                        rustudio_engine::rig::fire_humanoid_touched(rt, *a, *b);
                    }
                    rt.fire(*a, twin, vec![rt.inst(*b)]);
                    rt.fire(*b, twin, vec![rt.inst(*a)]);
                }
                let cseat = seat_server.and_then(|s| map_s2c.get(&s).copied());
                // Roblox switches CurrentCamera.CameraSubject to a VehicleSeat
                // on sit (activating PlayerModule's VehicleCamera) and restores
                // it to the Humanoid on stand.
                if let (Some(sc), Some(chum)) = (hp.and_then(|h| h.seat_change.as_ref()), humanoid_client) {
                    let cam_update = rt.world_mut().and_then(|w| {
                        let d = w.d();
                        let ws = d.workspace()?;
                        let cam = match d.prop(ws, "CurrentCamera") {
                            Some(Variant::Ref(c)) if d.exists(c) => c,
                            _ => return None,
                        };
                        let cur = match d.prop(cam, "CameraSubject") {
                            Some(Variant::Ref(r)) if r.is_some() => Some(r),
                            _ => None,
                        };
                        if sc.active {
                            let s = cseat?;
                            if d.class_of(s).as_deref() == Some("VehicleSeat") && cur == Some(chum) {
                                Some((cam, s))
                            } else {
                                None
                            }
                        } else if cur.is_some()
                            && (cur == cseat
                                || cur.is_some_and(|r| {
                                    !d.exists(r) || d.class_of(r).as_deref() == Some("VehicleSeat")
                                }))
                        {
                            Some((cam, chum))
                        } else {
                            None
                        }
                    });
                    if let Some((cam, subj)) = cam_update {
                        rt.set(cam, "CameraSubject", rt.inst(subj));
                    }
                }
                if let Some(hp) = hp {
                    hp.fire_humanoid(rt, humanoid_client, cseat, true);
                }
                phase.fire_npcs(rt, Some(&map_s2c));
                if let Some(mut w) = rt.world_mut() {
                    w.input.gamepads = gamepads.connected;
                }
                if let Some(uis) = cuis {
                    let pad = |i: usize| {
                        LEnumItem::from_name("UserInputType", &format!("Gamepad{}", i + 1))
                            .and_then(|e| rustudio_engine::ltypes::enum_value(&rt.lua, e).ok())
                            .unwrap_or(Value::Nil)
                    };
                    for i in 0..8 {
                        if gamepads.removed & (1 << i) != 0 {
                            rt.fire(uis, "GamepadDisconnected", vec![pad(i)]);
                        }
                        if gamepads.added & (1 << i) != 0 {
                            rt.fire(uis, "GamepadConnected", vec![pad(i)]);
                        }
                    }
                }
                if !gamepads.inputs.is_empty() {
                    rustudio_engine::gui::share().selection_visible = true;
                }
                for input in &gamepads.inputs {
                    ev(
                        input.state,
                        &format!("Gamepad{}", input.slot + 1),
                        input.key,
                        (f64::from(input.position.x), f64::from(input.position.y), 0.0),
                        (f64::from(input.delta.x), f64::from(input.delta.y)),
                        false,
                    );
                }
                // Ctrl+Shift+F7 toggles PerformanceStats overlay (like Studio/Client).
                let perf_shortcut = client_perf_toggle
                    || (began.iter().any(|(k, processed)| !processed && k == "F7")
                        && keys.contains("LeftControl")
                        && keys.contains("LeftShift"));
                if perf_shortcut {
                    let _ = rustudio_engine::runtime::security::with_main_identity(
                        &rt.lua,
                        rustudio_engine::runtime::security::CORE,
                        || {
                            rt.lua
                                .load(r#"local g = UserSettings():GetService("UserGameSettings"); g.PerformanceStatsVisible = not g.PerformanceStatsVisible"#)
                                .set_name("=perf_stats_shortcut")
                                .exec()
                        },
                    );
                }
                for (list, state) in [(&began, "Begin"), (&ended, "End")] {
                    for (k, processed) in list {
                        ev(state, "Keyboard", k, (0.0, 0.0, 0.0), (0.0, 0.0), *processed);
                    }
                }
                if let Some(rs) = crs {
                    // A client frame in Roblox's order: PreRender (RenderStepped),
                    // PreAnimation, PreSimulation (Stepped), PostSimulation (Heartbeat).
                    // With the split frame order (the dynamic Humanoid) the
                    // events before the world steps fired there, and
                    // RenderStepped is the last thing before the frame is
                    // drawn: Studio renders the state RenderStepped leaves,
                    // so the camera a script placed there and the character
                    // it followed are drawn together (fired before the world
                    // steps, the drawn character was a frame of motion ahead
                    // of its camera: checks/humanoid-physics/feel).
                    let d = || Value::Number(dt as f64);
                    {
                        // PostSimulation and Heartbeat with everything they
                        // resume (waits end at Heartbeat) run before
                        // RenderStepped fires: what a thread connects or
                        // sets when Heartbeat:Wait() or task.wait() returns
                        // is there for the render step that follows, as in
                        // Studio, where that render step opens the next
                        // frame. (Fired together, the render step missed a
                        // connection made at Heartbeat and a script's first
                        // Move came a frame late: tools/fidelity sprint.)
                        rt.fire(rs, "PostSimulation", vec![d()]);
                        rt.fire(rs, "Heartbeat", vec![d()]);
                        if let Some(mut w) = rt.world_mut() {
                            w.realtime = realtime;
                        }
                        rt.step(dt as f64);
                        if studio_path() {
                            if let Some(mut w) = rt.world_mut() {
                                hum_glue::scriptable_camera_focus(w.dm());
                            }
                        }
                        rt.fire(rs, "RenderStepped", vec![d()]);
                        rt.fire(rs, "PreRender", vec![d()]);
                        rt.dispatch();
                    }
                }
                if let Some(mut w) = rt.world_mut() {
                    w.realtime = realtime;
                }
                let _s = rustudio_core::bench::scope("p6b_rt_step");
                if crs.is_none() {
                    rt.step(dt as f64);
                }
                if let (Some((seat, cseat)), Some(pre)) = (vehicle_seat_pair, server_vehicle_state) {
                    if let Some(post) = rt.world_mut().map(|w| read_vehicle_state(w.d(), cseat)) {
                        let t_changed = post.0 != pre.0;
                        let tf_changed = (post.1 - pre.1).abs() > 1e-4;
                        let s_changed = post.2 != pre.2;
                        let sf_changed = (post.3 - pre.3).abs() > 1e-4;
                        if t_changed || tf_changed || s_changed || sf_changed {
                            let tf = if tf_changed {
                                post.1.clamp(-1.0, 1.0)
                            } else if t_changed {
                                post.0.clamp(-1, 1) as f32
                            } else {
                                post.1.clamp(-1.0, 1.0)
                            };
                            let ti = if t_changed && !tf_changed {
                                post.0.clamp(-1, 1)
                            } else if tf > 1e-4 {
                                1
                            } else if tf < -1e-4 {
                                -1
                            } else {
                                0
                            };
                            let sf = if sf_changed {
                                post.3.clamp(-1.0, 1.0)
                            } else if s_changed {
                                post.2.clamp(-1, 1) as f32
                            } else {
                                post.3.clamp(-1.0, 1.0)
                            };
                            let si = if s_changed && !sf_changed {
                                post.2.clamp(-1, 1)
                            } else if sf > 1e-4 {
                                1
                            } else if sf < -1e-4 {
                                -1
                            } else {
                                0
                            };
                            if post.0 != ti {
                                rt.apply_prop(cseat, "Throttle", Variant::Int32(ti));
                            }
                            if (post.1 - tf).abs() > 1e-4 {
                                rt.apply_prop(cseat, "ThrottleFloat", Variant::Float32(tf));
                            }
                            if post.2 != si {
                                rt.apply_prop(cseat, "Steer", Variant::Int32(si));
                            }
                            if (post.3 - sf).abs() > 1e-4 {
                                rt.apply_prop(cseat, "SteerFloat", Variant::Float32(sf));
                            }
                            vehicle_changed = Some((seat, ti, tf, si, sf));
                        }
                    }
                }
            });
            drop(lua_sc);
            if let Some(s) = self.play.as_mut() {
                map_s2c.clear();
                s.scratch_map_s2c = map_s2c;
            }
            if let Some((seat, ti, tf, si, sf)) = vehicle_changed {
                self.with_side(Side::Server, |rt, _, _| {
                    rt.apply_prop(seat, "Throttle", Variant::Int32(ti));
                    rt.apply_prop(seat, "ThrottleFloat", Variant::Float32(tf));
                    rt.apply_prop(seat, "Steer", Variant::Int32(si));
                    rt.apply_prop(seat, "SteerFloat", Variant::Float32(sf));
                    rt.dispatch();
                });
            }
            self.fire_server_gui_buttons(server_buttons);
            let req = rustudio_core::bench::scope("p6c_requests");
            self.game_requests(Side::Client);
            self.read_client_input_state();
            // Shift lock / first person: the root turns to the camera RenderStepped
            // left, before the frame is drawn (play_humanoid.rs `hum_face_camera`).
            if is_active && mode == RunMode::Play && studio_path() {
                self.hum_face_camera();
            }
            // Client -> Server Animator replication for the local player's character
            // (in Studio, the owning client drives its character's Animator and
            // replicates those tracks back to the server Animator).
            if let Some((s_anim, c_anim)) = self.play.as_ref().and_then(|s| {
                let hum = s.character.as_ref()?.humanoid;
                let sa = self
                    .doc
                    .dom
                    .get_by_ref(hum)?
                    .children()
                    .iter()
                    .copied()
                    .find(|r| self.doc.class_of(*r).is_some_and(|c| c == "Animator"))?;
                let ca = s.map.s2c.get(&sa).copied()?;
                Some((sa, ca))
            }) {
                let snaps = self
                    .with_side(Side::Client, |rt, _, _| {
                        rustudio_engine::anim_replicate::collect_client_tracks(&rt.lua, c_anim)
                    })
                    .unwrap_or_default();
                self.with_side(Side::Server, |rt, _, _| {
                    rustudio_engine::anim_replicate::sync_from_client(&rt.lua, s_anim, &snaps);
                });
            }
            drop(req);
            // The client's own assemblies (its simulation step in Studio).
            let _cj = rustudio_core::bench::scope("p6d_client_joints");
            if let Some(s) = self.play.as_mut() {
                if let Some(cd) = s.other_doc.as_mut() {
                    s.client_joints.solve(cd, &s.map.c2s);
                }
            }
            drop(_cj);
            let _cp = rustudio_core::bench::scope("p6e_client_physics");
            let server_doc = self.doc.id;
            let mut client_fallen_signals: Vec<(Ref, Ref, Vec<Ref>)> = Vec::new();
            if let Some(s) = self.play.as_mut() {
                // Velocities client scripts gave parts (the character's own
                // stay for client_root_movers).
                let vel: Vec<(Ref, glam::Vec3)> = match s.client.as_mut().and_then(|c| c.world.as_mut()) {
                    Some(w) if !w.velocity_requests.is_empty() => {
                        let own: HashSet<Ref> =
                            s.physics.skip.iter().filter_map(|r| s.map.s2c.get(r).copied()).collect();
                        let (keep, take) = std::mem::take(&mut w.velocity_requests)
                            .into_iter()
                            .partition(|(r, _)| own.contains(r));
                        w.velocity_requests = keep;
                        take
                    }
                    _ => Vec::new(),
                };
                // … and the assemblies this player owns besides its character
                // (SetNetworkOwner(player)): in Studio the owning client simulates
                // them, so its scripts' AssemblyLinearVelocity / AssemblyAngularVelocity
                // writes and impulses move them for everyone (probe T23_kickvel /
                // T23_kickimp: a client-owned swing set going by a LocalScript swings
                // and carries the character standing on it). Here the server's world
                // is the one simulation: they go there. (Replicated parts the client
                // does not own stay as they were: Studio ignores those writes.)
                // (RUSTUDIO_SOLVER=studio only: the rapier path keeps its behaviour.)
                let player = s.player;
                let mut roots: Vec<Ref> = if studio_path() && !s.server_authority {
                    rustudio_engine::runtime::domains::world::part::player_owned_roots_of(server_doc, player)
                } else {
                    Vec::new()
                };
                if studio_path() && !s.server_authority {
                    if let Some(seat) = s.character.as_ref().and_then(|c| c.seat) {
                        if !roots.contains(&seat) {
                            roots.push(seat);
                        }
                    }
                }
                let owned = if roots.is_empty() {
                    s.physics.client_owned.clear();
                    Default::default()
                } else {
                    let owned = s.physics.owned_bodies(&roots);
                    s.physics.client_owned.clone_from(&owned);
                    owned
                };
                let vel: Vec<(Ref, glam::Vec3)> = if owned.is_empty() {
                    vel
                } else {
                    let (mine, rest): (Vec<_>, Vec<_>) =
                        vel.into_iter().partition(|(r, _)| s.map.c2s.get(r).is_some_and(|sr| s.physics.in_bodies(*sr, &owned)));
                    for (r, v) in mine {
                        if let Some(sr) = s.map.c2s.get(&r).copied() {
                            s.physics.set_velocity(sr, v);
                        }
                    }
                    if let Some(cid) = s.other_doc.as_ref().map(|d| d.id) {
                        let pick = |r: Ref| s.map.c2s.get(&r).is_some_and(|sr| s.physics.in_bodies(*sr, &owned));
                        let sets = rustudio_physics::physics::live::take_spin_sets_of(cid, pick);
                        let adds = rustudio_physics::physics::live::take_spins_of(cid, pick);
                        for (r, w, add) in sets.into_iter().map(|(r, w)| (r, w, false)).chain(adds.into_iter().map(|(r, w)| (r, w, true))) {
                            if let Some(sr) = s.map.c2s.get(&r).copied() {
                                s.physics.set_spin(sr, w, add);
                            }
                        }
                    }
                    rest
                };
                // What the character's step did to those stand-ins goes to the bodies.
                let linked = studio_path() && s.physics.link_active();
                if linked {
                    let kicks = s.physics.link_kicks();
                    let bodies = s.physics.link_bodies();
                    s.client_sim.kick(&kicks, &bodies);
                }
                if let Some(cd) = s.other_doc.as_mut() {
                    let out = s.client_sim.step(&s.physics, cd, &s.map.s2c, &s.map.c2s, &vel, dt);
                    if linked {
                        let motion = s.client_sim.link_motion();
                        s.physics.link_note_motion(&motion, dt);
                    }
                    let can_touch = |r: Ref| !matches!(cd.prop(r, "CanTouch"), Some(Variant::Bool(false)));
                    s.client_touches
                        .extend(out.touches.into_iter().filter(|(a, b, _)| can_touch(*a) && can_touch(*b)));
                    let (c_sigs, _) = unparent_fallen_parts(cd, &out.fallen);
                    client_fallen_signals.extend(c_sigs);
                    // Its step published the client world's stats under the
                    // client's document: the server's mirror goes back under
                    // them for scripts that run before the next frame's.
                    if s.client_sim.has_bodies() {
                        rustudio_physics::physics::live::mirror(server_doc_id, cd.id, &s.map.s2c);
                        let own = s.client_sim.own_motion(&s.map.c2s);
                        rustudio_physics::physics::live::overlay_spins(cd.id, own.into_iter().map(|(r, m)| (r, (m.1, m.2))));
                    }
                }
            }
            for (r, old, below) in client_fallen_signals {
                self.with_side(Side::Client, |rt, _, _| rt.notify_parent(r, old, Ref::none(), below));
            }
          }
          if let Some(s) = self.play.as_mut() {
              s.swap_loaded_client(active_idx);
              state_names.clear();
              s.scratch_state_names = state_names;
              velocities.clear();
              s.scratch_velocities = velocities;
              phase.part_touches.clear();
              s.scratch_part_touches = std::mem::take(&mut phase.part_touches);
              phase.client_only.clear();
              s.scratch_client_only = std::mem::take(&mut phase.client_only);
          }
          self.deliver_remotes();
        } else if let Some(s) = self.play.as_mut() {
            state_names.clear();
            s.scratch_state_names = state_names;
            velocities.clear();
            s.scratch_velocities = velocities;
            phase.part_touches.clear();
            s.scratch_part_touches = std::mem::take(&mut phase.part_touches);
            phase.client_only.clear();
            s.scratch_client_only = std::mem::take(&mut phase.client_only);
        }
        drop(sc);

        self.collect_garbage(dt, host);

        // 6. Deaths, scripts' Player.Character writes, respawns (across all clients).
        let (died, reload, set) = std::mem::take(&mut phase.server_out);
        for idx in 0..n_clients {
            if let Some(s) = self.play.as_mut() {
                s.swap_loaded_client(idx);
            }
            let my_player = self.play.as_ref().map(|s| s.player).unwrap_or_else(Ref::none);
            let my_humanoid = self
                .play
                .as_ref()
                .and_then(|s| s.character.as_ref())
                .map(|c| c.humanoid);
            if my_humanoid.is_some_and(|h| died.contains(&h)) {
                if idx == active_idx {
                    if let Some(s) = self.play.as_mut() {
                        s.push_state_log("Dead".into());
                    }
                }
                self.kill_character();
            }
            for &(player, model) in &set {
                if player == my_player {
                    self.adopt_character(player, model);
                }
            }
            self.character_client_half();
            let due = self
                .play
                .as_ref()
                .is_some_and(|s| s.respawn_at.is_some_and(|t| s.time >= t));
            if due || reload.contains(&my_player) {
                self.respawn();
            }
            let initial_due = self.play.as_mut().is_some_and(|s| {
                let Some(frames) = s.initial_spawn_frames.as_mut() else { return false };
                *frames -= 1;
                if *frames != 0 {
                    return false;
                }
                s.initial_spawn_frames = None;
                true
            });
            if initial_due
                && self.character_auto_loads()
                && self.play.as_ref().is_some_and(|s| s.character.is_none())
            {
                self.spawn_character();
            }
        }
        if let Some(s) = self.play.as_mut() {
            s.swap_loaded_client(active_idx);
        }
        self.replicate();

        self.game_tick_end();

        // 7. The view is the client's Workspace.CurrentCamera, whatever its
        // CameraType: Roblox's CameraModule (or the place's own camera
        // script) moves it. Looking at the server side frees the editor camera.
        let client_cam = (mode == RunMode::Play
            && self
                .play
                .as_ref()
                .is_some_and(|s| s.showing == Side::Client))
        .then(|| self.play.as_ref().and_then(|s| s.other_doc.as_ref()))
        .flatten()
        .and_then(|cd| {
            let ws = cd.workspace()?;
            let cam = match cd.prop(ws, "CurrentCamera") {
                Some(Variant::Ref(r)) if cd.exists(r) => r,
                _ => cd.find_child(ws, "Camera")?,
            };
            let xf = rustudio_render::scene::xform_of(cd, cam)?;
            let fov = f32_of(cd.prop(cam, "FieldOfView")).unwrap_or(mech::FOV_DEG);
            // ProjectionType Orthographic (domains/world_camera.rs).
            let ortho = (rustudio_render::scene::enum_u32(cd.prop(cam, "ProjectionType")) == Some(1)).then(|| {
                (
                    f32_of(cd.prop(cam, "OrthographicSize")).unwrap_or(35.0),
                    rustudio_render::scene::enum_u32(cd.prop(cam, "OrthographicMode")).unwrap_or(0),
                )
            });
            let stretch = f32_of(cd.prop(cam, "ViewStretch")).unwrap_or(1.0);
            Some((xf, fov, ortho, stretch))
        });
        if let Some((xf, fov, ortho, stretch)) = client_cam {
            self.cam.ortho = ortho;
            self.cam.stretch = stretch;
            let look = -xf.rot.z_axis;
            self.cam.pos = xf.pos;
            self.cam.set_rotation(xf.rot);
            self.cam.focus = xf.pos + look * 10.0;
            self.cam.fov_deg = fov;
            self.cam.mode = CameraMode::Fly;
        } else {
            self.cam.ortho = None;
            self.cam.stretch = 1.0;
        }
        // RUSTUDIO_FEEL_TRACE: what this frame draws (the view's camera and
        // the character's root as they are when the tick ends), for
        // checks/humanoid-physics/feel.
        if feel_trace() {
            if let Some(s) = self.play.as_ref() {
                let root = s.character.as_ref().and_then(|c| {
                    let cr = s.map.s2c.get(&c.rig.root).copied()?;
                    rustudio_render::scene::xform_of(s.other_doc.as_ref()?, cr)
                });
                if let Some(r) = root {
                    let yaw = |look: Vec3| (-look.x).atan2(-look.z);
                    rustudio_core::log::tee_log(&format!(
                        "FEELR|{:.4}|{:.4}|{:.4},{:.4},{:.4}|{:.5}|{:.4},{:.4},{:.4}|{:.5}",
                        s.time,
                        dt,
                        r.pos.x,
                        r.pos.y,
                        r.pos.z,
                        yaw(-r.rot.z_axis),
                        self.cam.pos.x,
                        self.cam.pos.y,
                        self.cam.pos.z,
                        yaw(self.cam.forward()),
                    ));
                }
            }
        }
        self.shown_front();
    }


    /// Runs a Luau chunk on one side of the Play session (test harness);
    /// its prints go to Output like a script's. Returns an error message.
    pub fn run_luau(&mut self, side: Side, code: &str) -> Option<String> {
        self.run_luau_as(side, code, rustudio_engine::runtime::security::COMMAND)
    }

    /// `run_luau` at identity `id` (the in-game menu runs as a CoreScript).
    pub fn run_luau_as(&mut self, side: Side, code: &str, id: u8) -> Option<String> {
        if self.play_thread.is_some() {
            return self.threaded_luau(side, code, id);
        }
        self.server_front();
        let r = self.with_side(side, |rt, _, _| {
            // The given identity, for this chunk and what it spawns.
            let out = rustudio_engine::runtime::security::with_main_identity(&rt.lua, id, || {
                // Scripts' _G and shared, with every host global.
                let env = rustudio_engine::globals_parity::harness_env(&rt.lua)?;
                // As a thread, like the Studio command bar: the chunk may
                // yield (task.wait), and its errors still come back here.
                let f = rt.lua.load(code).set_name("=harness").set_environment(env).into_function()?;
                let th = rustudio_engine::runtime::domains::assets_cloud::scene::create_thread(&rt.lua, f)?;
                th.resume::<mlua::MultiValue>(()).map(|_| ())
            })
            .err()
            .map(|e| rustudio_engine::runtime::describe_error(&e));
            rt.dispatch();
            out
        });
        self.shown_front();
        r.flatten()
    }

    /// The chat button state and free rectangle of the client's top bar.
    pub(crate) fn play_topbar(&self) -> (bool, Option<rustudio_engine::ltypes::LRect>) {
        let Some(s) = self.play.as_ref() else {
            return (true, None);
        };
        if let Some(view) = s.presentation.as_ref() {
            return (view.chat_on, view.topbar_inset);
        }
        s.client
            .as_ref()
            .and_then(|c| c.world.as_ref())
            .map_or((true, None), |w| (!w.core_gui_off.contains("Chat"), w.topbar_inset))
    }

    /// `with_side` from outside the Play tick (the editor's UI, the plugin
    /// host): the server is put in front first and the shown side back
    /// after, so each side's runtime gets its own DataModel whichever side
    /// the editor shows.
    pub fn with_play_side<R>(
        &mut self,
        side: Side,
        f: impl FnOnce(&Runtime, Option<&Document>, &mut RepMap) -> R,
    ) -> Option<R> {
        self.server_front();
        let r = self.with_side(side, f);
        self.shown_front();
        r
    }

    /// The Play session's sides (server, and the client in Play).
    pub fn play_sides(&self) -> Vec<Side> {
        match self.play.as_ref() {
            Some(s) if s.mode == RunMode::Play => vec![Side::Server, Side::Client],
            Some(_) => vec![Side::Server],
            None => Vec::new(),
        }
    }

    /// A side's Lua state between frames (read its app data; don't call
    /// into the runtime with it).
    pub fn play_side_lua(&self, side: Side) -> Option<&mlua::Lua> {
        let s = self.play.as_ref()?;
        match side {
            Side::Server => s.server.as_ref().map(|server| &server.runtime.lua),
            Side::Client => s.client.as_ref().map(|c| &c.runtime.lua),
        }
    }

    /// A side's DataModel between frames (the shown one is `self.doc`).
    pub fn play_side_doc_mut(&mut self, side: Side) -> Option<&mut Document> {
        let s = self.play.as_mut()?;
        if s.showing == side {
            Some(&mut self.doc)
        } else {
            s.other_doc.as_mut()
        }
    }

    /// The other side's DataModel while playing (the one not shown).
    pub fn play_other_doc(&self) -> Option<&Document> {
        self.play.as_ref()?.other_doc.as_ref()
    }

    /// Status text for the toolbar / status bar.
    pub fn play_status(&self) -> Option<String> {
        if self.play_thread.is_some() {
            return self.threaded_status();
        }
        let s = self.play.as_ref()?;
        let what = if s.mode == RunMode::Play {
            "Playing"
        } else {
            "Running"
        };
        let ch = match &s.character {
            Some(c) if c.dead => " · respawning".to_string(),
            Some(c) => {
                let h = if s.showing == Side::Server {
                    self.humanoid_f32(c.humanoid, "Health", 100.0)
                } else {
                    s.map
                        .s2c
                        .get(&c.humanoid)
                        .and_then(|&ch| rustudio_render::scene::f32_of(self.doc.prop(ch, "Health")))
                        .unwrap_or(100.0)
                };
                format!(" · {} · health {h:.0}", c.state.enum_name())
            }
            None => String::new(),
        };
        let side = if s.client_count > 1 {
            match s.active_view {
                PlayViewTarget::Server => " · viewing Server".to_string(),
                PlayViewTarget::Client(i) => format!(" · viewing Client {}", i + 1),
            }
        } else if s.client.is_some() {
            format!(" · viewing {}", s.showing.label())
        } else {
            String::new()
        };
        Some(format!("{what} {:.1} s{ch}{side}", s.time))
    }
}

/// `RUSTUDIO_FEEL_TRACE` is set (the per-frame FEELR lines, with RUSTUDIO_LOG_TEE).
fn feel_trace() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RUSTUDIO_FEEL_TRACE").is_some())
}

fn script_enabled(d: &Document, r: Ref) -> bool {
    !matches!(d.prop(r, "Disabled"), Some(Variant::Bool(true)))
        && !matches!(d.prop(r, "Enabled"), Some(Variant::Bool(false)))
}

/// LocalScripts (and RunContext=Client Scripts) under the given client instances.
/// What a character spawn leaves in PlayerGui: a LayerCollector (ScreenGui,
/// BillboardGui, SurfaceGui) with ResetOnSpawn false. Everything else there
/// goes (measured in Studio Play, a script's Folder too).
fn kept_on_spawn(d: &Document, r: Ref) -> bool {
    d.class_of(r).is_some_and(|c| doc::is_a(&c, "LayerCollector"))
        && matches!(d.prop(r, "ResetOnSpawn"), Some(Variant::Bool(false)))
}

/// Puts Studio's data model patch in the client's DataModel
/// (core_scripts::install). Returns what to start and a line for Output.
fn prepare_client_core_scripts(
    cdoc: &mut Document,
) -> Option<Result<(rustudio_core::core_scripts::Installed, String), String>> {
    if rustudio_core::rustudio_settings::core_scripts()
        && (rustudio_core::core_scripts::patch_path().is_some()
            || rustudio_core::rustudio_settings::core_scripts_forced())
    {
        let root = cdoc.dom.root_ref();
        let stats = cdoc.find_child(root, "Stats").unwrap_or_else(|| {
            cdoc.dom
                .insert(root, InstanceBuilder::new("Stats").with_name("Stats"))
        });
        let perf = cdoc
            .dom
            .get_by_ref(stats)
            .and_then(|s| {
                s.children()
                    .iter()
                    .copied()
                    .find(|c| cdoc.dom.get_by_ref(*c).is_some_and(|i| i.name == "PerformanceStats"))
            })
            .unwrap_or_else(|| {
                cdoc.dom
                    .insert(stats, InstanceBuilder::new("Folder").with_name("PerformanceStats"))
            });
        for n in [
            "Memory", "CPU", "GPU", "NetworkSent", "NetworkReceived", "Ping",
            "MaxMemory", "MaxCPU", "MaxGPU", "MaxNetworkSent", "MaxNetworkReceived", "MaxPing",
        ] {
            let exists = cdoc.dom.get_by_ref(perf).is_some_and(|p| {
                p.children()
                    .iter()
                    .any(|c| cdoc.dom.get_by_ref(*c).is_some_and(|i| i.name == n))
            });
            if !exists {
                cdoc.dom.insert(
                    perf,
                    InstanceBuilder::new("StatsItem")
                        .with_name(n)
                        .with_property("DisplayName", rbx_dom_weak::types::Variant::String(n.into())),
                );
            }
        }
        Some(load_core_scripts(cdoc))
    } else {
        None
    }
}

fn load_core_scripts(cdoc: &mut Document) -> Result<(rustudio_core::core_scripts::Installed, String), String> {
    let path = rustudio_core::core_scripts::patch_path().ok_or_else(|| {
        format!("CoreScripts: no {} in the Studio install", rustudio_core::core_scripts::PATCH)
    })?;
    let t0 = std::time::Instant::now();
    let (installed, cached) =
        rustudio_core::core_scripts::install_cached(cdoc, &path).map_err(|e| format!("CoreScripts: {e}"))?;
    #[cfg(target_os = "android")]
    {
        // Release the 49k-module PATCH_CACHE (~80-120 MB) immediately after cloning into the Play
        // DataModel so it doesn't stay dual-resident in unified RAM for the entire Play session.
        rustudio_core::core_scripts::clear_patch_cache();
        rustudio_core::heap::trim();
    }
    let note = format!(
        "CoreScripts: {} modules and {} CoreScripts from {} ({} ms, {})",
        installed.modules.len(),
        installed.scripts.len(),
        path.display(),
        t0.elapsed().as_millis(),
        if cached { "cached" } else { "decoded" }
    );
    rustudio_core::load_trace::mark("play: core scripts installed");
    Ok((installed, note))
}

fn client_scripts(cd: &Document, under: &[Option<Ref>]) -> Vec<Ref> {
    let mut out = Vec::new();
    for u in under.iter().flatten() {
        for i in cd.dom.descendants_of(*u) {
            let client_script = i.class == "Script"
                && rustudio_render::scene::enum_u32(cd.prop(i.referent(), "RunContext")) == Some(2);
            if (i.class == "LocalScript" || client_script) && script_enabled(cd, i.referent()) {
                out.push(i.referent());
            }
        }
    }
    out
}

/// The character's pose: capsule → HumanoidRootPart → Motor6D chain, each
/// joint turned by its Motor6D.Transform.
/// Coalesces consecutive `TouchState::Change` events for the same finger id
/// (with matching `sunk` state), summing their `(dx, dy)` deltas and keeping
/// the latest `(x, y)` position. Prevents 90Hz/120Hz Android touch-move storms
/// from spawning dozens of redundant Luau `InputChanged`/`TouchMoved` callbacks
/// in a single frame while preserving exact camera drag & thumbstick deltas.
pub(crate) fn coalesce_game_touches(
    touches: Vec<rustudio_engine::gui::TouchOut>,
) -> Vec<rustudio_engine::gui::TouchOut> {
    use rustudio_engine::gui::{TouchOut, TouchState};
    if touches.len() <= 1 {
        return touches;
    }
    let mut out: Vec<TouchOut> = Vec::with_capacity(touches.len());
    // Track index in `out` of the latest open `Change` event per finger id.
    let mut last_change: HashMap<u64, usize> = HashMap::new();
    for t in touches {
        match t.state {
            TouchState::Change => {
                if let Some(&idx) = last_change.get(&t.id) {
                    if out[idx].sunk == t.sunk {
                        out[idx].x = t.x;
                        out[idx].y = t.y;
                        out[idx].dx += t.dx;
                        out[idx].dy += t.dy;
                        continue;
                    }
                }
                let idx = out.len();
                last_change.insert(t.id, idx);
                out.push(t);
            }
            TouchState::Begin | TouchState::End | TouchState::Cancel => {
                // Never merge a Change across a Begin/End/Cancel boundary for this finger.
                last_change.remove(&t.id);
                out.push(t);
            }
        }
    }
    out
}

fn character_pose(ch: &Character, transforms: &HashMap<Ref, Xform>) -> Vec<(Ref, Xform)> {
    let rot = Mat3::from_rotation_y(ch.yaw) * Mat3::from_rotation_x(ch.pitch);
    let root = Xform {
        pos: ch.body.pos + Vec3::Y * ch.root_lift,
        rot,
    };
    ch.rig.solve(root, transforms)
}

/// The Humanoid controller's view of a character (round 22): its hip
/// (R6: the 2-stud legs), root size and the box its torso, head and
/// root fill in the root's frame, from the root's bottom up (Studio's limbs
/// don't collide; anything under the root's bottom is the floor rays' job).
fn hum_shape(doc: &Document, model: Ref, root_lift: f32) -> rustudio_physics::physics::HumShape {
    let root = doc.find_named(model, "HumanoidRootPart");
    let root_xf = root.and_then(|r| rustudio_render::scene::xform_of(doc, r));
    let size = root.and_then(|r| rustudio_render::scene::vec3_of(doc.prop(r, "Size"))).unwrap_or(Vec3::new(2.0, 2.0, 1.0));
    let hip = rig::root_height(doc, model) - size.y * 0.5;
    let mut lo = -size * 0.5;
    let mut hi = size * 0.5;
    for inst in doc.dom.descendants_of(model) {
        if !doc::is_a(&inst.class, "BasePart") {
            continue;
        }
        let r = inst.referent();
        let s = rustudio_render::scene::vec3_of(doc.prop(r, "Size")).unwrap_or(Vec3::ONE);
        if !matches!(inst.name.as_str(), "UpperTorso" | "LowerTorso" | "Torso" | "Head") {
            continue;
        }
        let (Some(rx), Some(px)) = (root_xf, rustudio_render::scene::xform_of(doc, r)) else { continue };
        let inv = rx.rot.transpose();
        for i in 0..8 {
            let c = Vec3::new(
                if i & 1 == 0 { -s.x } else { s.x },
                if i & 2 == 0 { -s.y } else { s.y },
                if i & 4 == 0 { -s.z } else { s.z },
            ) * 0.5;
            let w = px.pos + px.rot * c;
            let l = inv * (w - rx.pos);
            lo = lo.min(l);
            hi = hi.max(l);
        }
    }
    // From the root's bottom up, whatever hangs lower.
    lo.y = -size.y * 0.5;
    let mut mass = 0.0f32;
    let mut parts = 0u32;
    for inst in doc.dom.descendants_of(model) {
        if doc::is_a(&inst.class, "BasePart") {
            parts += 1;
            if let Some(s) = rustudio_render::scene::vec3_of(doc.prop(inst.referent(), "Size")) {
                mass += s.x * s.y * s.z * mech::PART_DENSITY;
            }
        }
    }
    let r6 = doc.find_named(model, "UpperTorso").is_none() && doc.find_named(model, "Torso").is_some();
    rustudio_physics::physics::HumShape { hip, root_size: size, box_lo: lo, box_hi: hi, root_lift, mass, parts, r6 }
}

/// RUSTUDIO_SOLVER=studio (or studio-nextgen): the Play-side changes that came with the
/// Studio solver port (client-owned assemblies' script velocities, shift lock's turn
/// before the frame is drawn) apply; the default rapier path keeps its old behaviour.
fn studio_path() -> bool {
    rustudio_physics::solver::kind() != rustudio_physics::solver::SolverKind::Rapier
}

impl Game {
    /// The parts whose touches a script hears, on either side (`World::touch_refs`):
    /// the part itself, or every part of a character whose Humanoid.Touched is heard
    /// (rig.rs `fire_humanoid_touched`: the model's direct BasePart children). Given to
    /// the physics when a side's set grew.
    fn sync_touch_interest(&mut self) {
        let Some(s) = self.play.as_mut() else { return };
        let Some(server) = s.server.as_ref() else { return };
        let srev = server.with_world(|w| w.touch_rev).unwrap_or(0);
        let mut crev = s.client.as_ref().and_then(|c| c.with_world(|w| w.touch_rev)).unwrap_or(0);
        for c in s.clients.iter().flatten() {
            crev = crev.wrapping_add(c.runtime.with_world(|w| w.touch_rev).unwrap_or(0));
        }
        if s.touch_seen == Some((srev, crev)) {
            return;
        }
        s.touch_seen = Some((srev, crev));
        let mut refs: Vec<Ref> = server.with_world(|w| w.touch_refs.iter().copied().collect()).unwrap_or_default();
        let client: Vec<Ref> = s.client.as_ref().and_then(|c| c.with_world(|w| w.touch_refs.iter().copied().collect())).unwrap_or_default();
        for r in client {
            refs.push(r);
            if let Some(sr) = s.map.c2s.get(&r) {
                refs.push(*sr);
            }
        }
        for c in s.clients.iter().flatten() {
            let crefs: Vec<Ref> = c.runtime.with_world(|w| w.touch_refs.iter().copied().collect()).unwrap_or_default();
            for r in crefs {
                refs.push(r);
                if let Some(sr) = c.map.c2s.get(&r) {
                    refs.push(*sr);
                }
            }
        }
        let mut parts: rustc_hash::FxHashSet<Ref> = Default::default();
        for r in refs {
            parts.insert(r);
            for d in [Some(&self.doc), s.other_doc.as_ref()].into_iter().flatten() {
                let Some(i) = d.dom.get_by_ref(r) else { continue };
                if i.class != "Humanoid" {
                    continue;
                }
                let model = i.parent();
                for c in d.dom.get_by_ref(model).map(|m| m.children().to_vec()).unwrap_or_default() {
                    if d.dom.get_by_ref(c).is_some_and(|ci| doc::is_a(&ci.class, "BasePart")) {
                        parts.insert(c);
                        if let Some(sr) = s.map.c2s.get(&c) {
                            parts.insert(*sr);
                        }
                    }
                }
            }
        }
        s.physics.set_touch_interest(parts);
    }
}

#[cfg(test)]
mod client_start_order_tests {
    use crate::game::Game;
    use rbx_dom_weak::InstanceBuilder;
    use rustudio_engine::runtime::{RunMode, Side};

    #[test]
    fn play_uses_workspace_signal_behavior_on_both_sides() {
        use super::SignalMode;
        use rbx_dom_weak::{types::Enum, ustr};

        let mut game = Game::new(None);
        let workspace = game.doc.workspace().unwrap();
        game.doc.dom.get_by_ref_mut(workspace).unwrap().properties.insert(
            ustr("SignalBehavior2"),
            Enum::from_u32(2).into(),
        );
        game.start_play(RunMode::Play, &mut (), false, None);
        let play = game.play.as_ref().unwrap();
        for side in [&play.server, &play.client] {
            let world = side.as_ref().unwrap().world.as_ref().unwrap();
            assert_eq!(world.signal_mode, SignalMode::Deferred);
        }
    }

    /// Studio Play: a ReplicatedFirst LocalScript runs before the
    /// StarterPlayerScripts and StarterGui ones. A Future test place's
    /// boot cover (made in ReplicatedFirst, found and removed by a
    /// StarterPlayerScripts script) stayed black because rustudio ran the
    /// PlayerScripts first, which made a second cover nobody removed.
    #[test]
    fn replicated_first_local_scripts_run_first() {
        let mut game = Game::new(None);
        let root = game.doc.dom.root_ref();
        let ls = |src: &str| InstanceBuilder::new("LocalScript").with_property("Source", src.to_string());
        let rf = game.doc.find_child(root, "ReplicatedFirst")
            .unwrap_or_else(|| game.doc.dom.insert(root, InstanceBuilder::new("ReplicatedFirst").with_name("ReplicatedFirst")));
        let sp = game.doc.find_child(root, "StarterPlayer")
            .unwrap_or_else(|| game.doc.dom.insert(root, InstanceBuilder::new("StarterPlayer").with_name("StarterPlayer")));
        let sps = game.doc.find_child(sp, "StarterPlayerScripts")
            .unwrap_or_else(|| game.doc.dom.insert(sp, InstanceBuilder::new("StarterPlayerScripts").with_name("StarterPlayerScripts")));
        let sg = game.doc.find_child(root, "StarterGui")
            .unwrap_or_else(|| game.doc.dom.insert(root, InstanceBuilder::new("StarterGui").with_name("StarterGui")));
        let gui = game.doc.dom.insert(sg, InstanceBuilder::new("ScreenGui").with_name("G"));
        game.doc.dom.insert(sps, ls(r#"
            _G.order = (_G.order or "") .. "sps,"
            local pg = game:GetService("Players").LocalPlayer:WaitForChild("PlayerGui")
            _G.found = pg:FindFirstChild("Cover") ~= nil
        "#));
        game.doc.dom.insert(gui, ls(r#"_G.order = (_G.order or "") .. "gui,""#));
        game.doc.dom.insert(rf, ls(r#"
            _G.order = (_G.order or "") .. "rf,"
            local c = Instance.new("ScreenGui")
            c.Name = "Cover"
            c.Parent = game:GetService("Players").LocalPlayer:WaitForChild("PlayerGui")
        "#));
        game.start_play(RunMode::Play, &mut (), false, None);
        assert!(game.is_playing());
        let ctx = egui::Context::default();
        for _ in 0..30 {
            game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
        }
        assert_eq!(
            game.run_luau(Side::Client, r#"
                assert(string.sub(_G.order or "", 1, 3) == "rf,", "order " .. tostring(_G.order))
                assert(_G.found == true, "PlayerScripts script did not see ReplicatedFirst's cover")
            "#),
            None
        );
    }

    fn tick(game: &mut Game, n: usize) {
        let ctx = egui::Context::default();
        for _ in 0..n {
            game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
        }
    }

    #[test]
    fn engine_join_and_spawn_notify_server_scripts_before_client_gui() {
        let mut game = Game::new(None);
        let root = game.doc.dom.root_ref();
        let sss = game.doc.find_child(root, "ServerScriptService").unwrap();
        let sg = game.doc.find_child(root, "StarterGui").unwrap();
        game.doc.dom.insert(sss, InstanceBuilder::new("Script").with_property("Source", r#"
            local players = game:GetService("Players")
            players.ChildAdded:Connect(function(player)
                assert(player:IsA("Player") and player:FindFirstChildOfClass("Backpack"))
                Instance.new("Folder", player).Name = "Joined"
            end)
            players.PlayerAdded:Connect(function(player)
                player.Changed:Connect(function(property)
                    if property == "Character" then
                        Instance.new("Folder", player.Character).Name = "Assigned"
                        local tool = Instance.new("Tool")
                        tool.TextureId = "rbxassetid://123"
                        tool.Parent = player.Backpack
                    end
                end)
            end)
            workspace.ChildAdded:Connect(function(model)
                if players:GetPlayerFromCharacter(model) then
                    Instance.new("Folder", model).Name = "Parented"
                end
            end)
        "#.to_string()));
        let gui = game.doc.dom.insert(sg, InstanceBuilder::new("ScreenGui"));
        game.doc.dom.insert(gui, InstanceBuilder::new("LocalScript").with_property("Source", r#"
            local player = game:GetService("Players").LocalPlayer
            assert(player:FindFirstChild("Joined"), "join data missing when GUI started")
            assert(player.Character:FindFirstChild("Assigned"), "Character Changed data missing when GUI started")
            assert(player.Character:FindFirstChild("Parented"), "Workspace ChildAdded data missing when GUI started")
            local tool = player.Backpack:FindFirstChildOfClass("Tool")
            assert(tool and tool.TextureId == "rbxassetid://123", "spawn loadout missing when GUI started")
            _G.spawnReady = true
        "#.to_string()));
        game.start_play(RunMode::Play, &mut (), false, None);
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local player = game:GetService("Players").LocalPlayer
                assert(player.Character == nil and _G.spawnReady == nil, "character or GUI ran at join")
                assert(not player:FindFirstChild("Joined"), "join data arrived in the bootstrap snapshot")
            "#),
            None
        );
        tick(&mut game, 5);
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local player = game:GetService("Players").LocalPlayer
                assert(player:FindFirstChild("Joined"), "join data did not replicate")
                assert(player.Character == nil and _G.spawnReady == nil, "character or GUI ran before the sixth heartbeat")
            "#),
            None
        );
        tick(&mut game, 1);
        assert_eq!(
            game.run_luau(Side::Client, r#"assert(_G.spawnReady == true, "spawn GUI did not see initialized data")"#),
            None
        );
    }

    #[test]
    fn legacy_player_gui_clicks_reach_server_scripts() {
        use rustudio_engine::gui::{GuiArg, GuiEvent};

        let mut game = Game::new(None);
        let root = game.doc.dom.root_ref();
        let sg = game.doc.find_child(root, "StarterGui").unwrap();
        game.doc.dom.insert(sg, InstanceBuilder::new("ScreenGui").with_child(
            InstanceBuilder::new("TextButton").with_child(
                InstanceBuilder::new("Script").with_property("Source", r#"
                    _G.events = {}
                    script.Parent.MouseButton1Down:Connect(function(x, y)
                        table.insert(_G.events, x .. "," .. y)
                    end)
                    script.Parent.MouseButton1Click:Connect(function()
                        table.insert(_G.events, "clicked")
                    end)
                    script.Parent.Activated:Connect(function()
                        table.insert(_G.events, "activated")
                    end)
                "#.to_string()),
            ),
        ));
        game.play_shows_client = false;
        game.start_play(RunMode::Play, &mut (), false, None);
        tick(&mut game, 6);
        let s = game.play.as_ref().unwrap();
        let gui = game.doc.find_child(s.player, "PlayerGui").unwrap();
        let button = game.doc.dom.descendants_of(gui).find(|i| i.class == "TextButton").unwrap().referent();
        let client = s.map.s2c[&button];
        game.fire_server_gui_buttons(vec![
            GuiEvent::Fire(client, "MouseButton1Down", vec![GuiArg::Num(12.0), GuiArg::Num(34.0)]),
            GuiEvent::Fire(client, "MouseButton1Click", vec![]),
            GuiEvent::Fire(client, "Activated", vec![]),
        ]);
        assert_eq!(
            game.run_luau(Side::Server, r#"assert(table.concat(_G.events, ";") == "12,34;clicked")"#),
            None,
        );
    }

    /// Studio Play (measured): ReplicatedFirst, then StarterPlayerScripts
    /// (no character yet), then CharacterAdded, and only then StarterGui's
    /// LocalScripts, copied into PlayerGui when the character spawns. A
    /// CharacterAdded handler's deferred work runs before they start.
    #[test]
    fn starter_gui_copies_in_after_character_added() {
        let mut game = Game::new(None);
        let root = game.doc.dom.root_ref();
        let ls = |src: &str| InstanceBuilder::new("LocalScript").with_property("Source", src.to_string());
        let sp = game.doc.find_child(root, "StarterPlayer")
            .unwrap_or_else(|| game.doc.dom.insert(root, InstanceBuilder::new("StarterPlayer").with_name("StarterPlayer")));
        let sps = game.doc.find_child(sp, "StarterPlayerScripts")
            .unwrap_or_else(|| game.doc.dom.insert(sp, InstanceBuilder::new("StarterPlayerScripts").with_name("StarterPlayerScripts")));
        let sg = game.doc.find_child(root, "StarterGui")
            .unwrap_or_else(|| game.doc.dom.insert(root, InstanceBuilder::new("StarterGui").with_name("StarterGui")));
        let gui = game.doc.dom.insert(sg, InstanceBuilder::new("ScreenGui").with_name("G"));
        let sss = game.doc.find_child(root, "ServerScriptService")
            .unwrap_or_else(|| game.doc.dom.insert(root, InstanceBuilder::new("ServerScriptService")));
        game.doc.dom.insert(sss, InstanceBuilder::new("Script").with_property("Source", r#"
            local heartbeat = game:GetService("RunService").Heartbeat
            game:GetService("Players").PlayerAdded:Connect(function(player)
                local early = Instance.new("Folder")
                early.Name = "Early"
                early.Parent = player
                for _ = 1, 5 do heartbeat:Wait() end
                local afterBeat = Instance.new("Folder")
                afterBeat.Name = "AfterBeat"
                afterBeat.Parent = player
            end)
        "#.to_string()));
        game.doc.dom.insert(sps, ls(r#"
            local p = game:GetService("Players").LocalPlayer
            _G.log = { "sps char=" .. tostring(p.Character ~= nil) .. " g=" .. tostring(p.PlayerGui:FindFirstChild("G") ~= nil) }
            assert(not p:FindFirstChild("Early"), "PlayerAdded changes arrived in the bootstrap packet")
            p.ChildAdded:Connect(function(child)
                if child.Name == "Early" or child.Name == "AfterBeat" then
                    table.insert(_G.log, child.Name)
                end
            end)
            -- made before the first spawn: Studio keeps both through it
            Instance.new("ScreenGui", p.PlayerGui).Name = "PreGui"
            Instance.new("Folder", p.PlayerGui).Name = "PreFolder"
            p.CharacterAdded:Connect(function()
                table.insert(_G.log, "added")
                task.defer(function() table.insert(_G.log, "deferred") end)
            end)
        "#));
        game.doc.dom.insert(gui, ls(r#"
            local p = game:GetService("Players").LocalPlayer
            assert(p:FindFirstChild("AfterBeat"), "the GUI started before the player's replicated data")
            table.insert(_G.log, "gui char=" .. tostring(p.Character ~= nil))
        "#));
        game.start_play(RunMode::Play, &mut (), false, None);
        tick(&mut game, 30);
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local got = table.concat(_G.log, ",")
                assert(got == "sps char=false g=false,Early,AfterBeat,added,deferred,gui char=true", got)
                local pg = game:GetService("Players").LocalPlayer.PlayerGui
                assert(pg:FindFirstChild("PreGui") and pg:FindFirstChild("PreFolder"), "first spawn reset PlayerGui")
            "#),
            None
        );
    }

    /// Studio Play's respawn (measured): a ResetOnSpawn ScreenGui in PlayerGui
    /// is replaced by a fresh StarterGui copy, one a LocalScript made goes, a
    /// Folder too; a ResetOnSpawn false one (copied or made) stays, never
    /// copied twice.
    #[test]
    fn respawn_resets_player_gui() {
        let mut game = Game::new(None);
        let root = game.doc.dom.root_ref();
        let sg = game.doc.find_child(root, "StarterGui")
            .unwrap_or_else(|| game.doc.dom.insert(root, InstanceBuilder::new("StarterGui").with_name("StarterGui")));
        game.doc.dom.insert(sg, InstanceBuilder::new("ScreenGui").with_name("Resets"));
        game.doc.dom.insert(sg, InstanceBuilder::new("ScreenGui").with_name("Keeps").with_property("ResetOnSpawn", false));
        game.start_play(RunMode::Play, &mut (), false, None);
        tick(&mut game, 30);
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local pg = game:GetService("Players").LocalPlayer.PlayerGui
                _G.r, _G.k = pg:WaitForChild("Resets"), pg:WaitForChild("Keeps")
                local a = Instance.new("ScreenGui"); a.Name = "MadeResets"; a.Parent = pg
                local b = Instance.new("ScreenGui"); b.Name = "MadeKeeps"; b.ResetOnSpawn = false; b.Parent = pg
                local f = Instance.new("Folder"); f.Name = "MadeFolder"; f.Parent = pg
            "#),
            None
        );
        assert_eq!(game.run_luau(Side::Server, "game:GetService('Players'):GetPlayers()[1]:LoadCharacter()"), None);
        tick(&mut game, 30);
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local pg = game:GetService("Players").LocalPlayer.PlayerGui
                local function n(name) local k = 0 for _, c in pg:GetChildren() do if c.Name == name then k += 1 end end return k end
                assert(n("Resets") == 1 and pg.Resets ~= _G.r, "Resets not replaced")
                assert(n("Keeps") == 1 and pg.Keeps == _G.k, "Keeps copied again or replaced")
                assert(n("MadeResets") == 0, "MadeResets survived")
                assert(n("MadeKeeps") == 1, "MadeKeeps went")
                assert(n("MadeFolder") == 0, "MadeFolder survived")
            "#),
            None
        );
    }

    #[test]
    fn chat_modules_folder_added_when_load_default_chat_enabled() {
        let mut game = Game::new(None);
        let root = game.doc.dom.root_ref();
        if game.doc.find_child(root, "Chat").is_none() {
            game.doc.dom.insert(root, InstanceBuilder::new("Chat").with_name("Chat"));
        }
        game.start_play(RunMode::Play, &mut (), false, None);
        assert_eq!(
            game.run_luau(Side::Server, r#"assert(game:GetService("Chat"):FindFirstChild("ChatModules") ~= nil, "missing ChatModules")"#),
            None
        );

        let mut game_off = Game::new(None);
        let root_off = game_off.doc.dom.root_ref();
        let chat_off = game_off
            .doc
            .find_child(root_off, "Chat")
            .unwrap_or_else(|| game_off.doc.dom.insert(root_off, InstanceBuilder::new("Chat").with_name("Chat")));
        game_off
            .doc
            .dom
            .get_by_ref_mut(chat_off)
            .unwrap()
            .properties
            .insert(rbx_dom_weak::ustr("LoadDefaultChat"), rbx_dom_weak::types::Variant::Bool(false));
        game_off.start_play(RunMode::Play, &mut (), false, None);
        assert_eq!(
            game_off.run_luau(Side::Server, r#"assert(game:GetService("Chat"):FindFirstChild("ChatModules") == nil, "unexpected ChatModules")"#),
            None
        );
    }
}

#[cfg(test)]
mod character_weld_and_fall_tests {
    use crate::game::Game;
    use rbx_dom_weak::InstanceBuilder;
    use rustudio_engine::runtime::{RunMode, Side};

    fn tick(game: &mut Game, n: usize) {
        let ctx = egui::Context::default();
        for _ in 0..n {
            game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
        }
    }

    fn with_floor() -> Game {
        let mut game = Game::new(None);
        let ws = game.doc.workspace().expect("workspace");
        game.doc.dom.insert(ws, InstanceBuilder::new("Part").with_name("Floor")
            .with_property("Anchored", true)
            .with_property("Size", rbx_dom_weak::types::Vector3::new(200.0, 2.0, 200.0))
            .with_property("CFrame", rbx_dom_weak::types::CFrame::new(rbx_dom_weak::types::Vector3::new(0.0, -1.0, 0.0), rbx_dom_weak::types::Matrix3::identity())));
        game
    }

    /// A part a server script welds onto the character after it spawned
    /// (the weld made while the part is still unparented, then the part put
    /// in the character, as a game's accessory copy does) moves with the
    /// character as one assembly, as in Studio. It used to be simulated loose
    /// as well, fell away and was culled at FallenPartsDestroyHeight.
    #[test]
    fn part_welded_onto_character_after_spawn_rides_with_it() {
        let mut game = with_floor();
        game.start_play(RunMode::Play, &mut (), false, None);
        tick(&mut game, 60);
        assert_eq!(game.run_luau(Side::Server, r#"
            local ch = game:GetService("Players"):GetPlayers()[1].Character
            assert(ch, "no character")
            local head = ch:FindFirstChild("Head")
            local p = Instance.new("Part")
            p.Name = "Carried"; p.Size = Vector3.new(1, 1, 1); p.CanCollide = false; p.Massless = true
            p.CFrame = head.CFrame
            local w = Instance.new("Weld"); w.Part0 = head; w.Part1 = p; w.Parent = p
            p.Parent = ch
        "#), None);
        tick(&mut game, 180);
        assert_eq!(game.run_luau(Side::Server, r#"
            local ch = game:GetService("Players"):GetPlayers()[1].Character
            local p = ch:FindFirstChild("Carried")
            assert(p, "the welded part left the character")
            local d = (p.Position - ch.Head.Position).Magnitude
            assert(d < 0.5, "welded part " .. d .. " studs from the head")
        "#), None);
    }

    #[test]
    fn player_uses_workspace_fallen_parts_height() {
        let mut game = with_floor();
        let workspace = game.doc.workspace().unwrap();
        game.doc.set_prop_live(workspace, "FallenPartsDestroyHeight".into(), (-1000.0f32).into());
        game.start_play(RunMode::Play, &mut (), false, None);
        tick(&mut game, 10);
        assert_eq!(game.run_luau(Side::Server, r#"
            local character = game:GetService("Players"):GetPlayers()[1].Character
            character:PivotTo(CFrame.new(0, -600, 0))
        "#), None);
        tick(&mut game, 10);
        assert_eq!(game.run_luau(Side::Server, r#"
            local character = game:GetService("Players"):GetPlayers()[1].Character
            assert(character.HumanoidRootPart.Position.Y < -500)
            assert(character.Humanoid.Health > 0)
            character:PivotTo(CFrame.new(0, -1100, 0))
        "#), None);
        tick(&mut game, 10);
        assert!(game.play.as_ref().unwrap().character.as_ref().unwrap().dead);
    }

    /// Studio (measured in Play): a part below FallenPartsDestroyHeight goes
    /// to Parent nil: ChildRemoved and AncestryChanged fire, Destroying does
    /// not, and it can be parented back.
    #[test]
    fn fallen_part_is_unparented_with_signals() {
        let mut game = with_floor();
        game.start_play(RunMode::Play, &mut (), false, None);
        tick(&mut game, 10);
        assert_eq!(game.run_luau(Side::Server, r#"
            _G.fall = {}
            local m = Instance.new("Model"); m.Name = "FallTest"; m.Parent = workspace
            local p = Instance.new("Part"); p.Size = Vector3.new(1, 1, 1)
            p.Position = Vector3.new(50, -490, 50); p.Parent = m
            p.AncestryChanged:Connect(function(_, par) table.insert(_G.fall, "ancestry " .. tostring(par)) end)
            p.Destroying:Connect(function() table.insert(_G.fall, "destroying") end)
            m.ChildRemoved:Connect(function(c) table.insert(_G.fall, "removed " .. c.Name) end)
            _G.fallPart = p
        "#), None);
        tick(&mut game, 180);
        assert_eq!(game.run_luau(Side::Server, r#"
            local got = table.concat(_G.fall, ",")
            assert(_G.fallPart.Parent == nil, "still parented: " .. got)
            assert(string.find(got, "removed Part", 1, true), got)
            assert(string.find(got, "ancestry nil", 1, true), got)
            assert(not string.find(got, "destroying", 1, true), got)
            _G.fallPart.Parent = workspace
            assert(_G.fallPart.Parent == workspace)
        "#), None);
    }

    /// When a Model's PrimaryPart falls below FallenPartsDestroyHeight,
    /// PrimaryPart clears to nil and an ancestor Model left without BaseParts
    /// is removed from the tree (matching Studio).
    #[test]
    fn fallen_primary_part_clears_primary_part_and_empty_model() {
        let mut game = Game::new(None);
        game.start_play(RunMode::Play, &mut (), false, None);
        let ctx = egui::Context::default();
        let tick = |game: &mut Game, n: usize| {
            for _ in 0..n {
                game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
            }
        };
        tick(&mut game, 10);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local m = Instance.new("Model"); m.Name = "FallModel"
                local p = Instance.new("Part"); p.Name = "Handle"; p.Size = Vector3.new(1, 1, 1)
                p.Position = Vector3.new(80, -490, 80); p.Parent = m
                m.PrimaryPart = p
                m.Parent = workspace
                _G.fm = m
                _G.fp = p
            "#),
            None
        );
        tick(&mut game, 180);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                assert(_G.fp.Parent == nil, "Handle should unparent")
                assert(_G.fm.PrimaryPart == nil, "PrimaryPart should clear to nil")
                assert(_G.fm.Parent == nil, "empty Model should unparent after last BasePart fell")
            "#),
            None
        );
    }
}

#[cfg(test)]
mod spawn_script_order_tests {
    use crate::game::Game;
    use rbx_dom_weak::InstanceBuilder;
    use rustudio_engine::runtime::{RunMode, Side};

    /// Studio Play: on each spawn the client
    /// runs CharacterAdded, then the new ResetOnSpawn GUI's LocalScript, then the
    /// new character's LocalScript (StarterCharacterScripts). rustudio started the
    /// character's scripts with CharacterAdded, before the GUI's.
    #[test]
    fn gui_local_scripts_start_before_the_characters() {
        let mut game = Game::new(None);
        let root = game.doc.dom.root_ref();
        let ls = |src: &str| InstanceBuilder::new("LocalScript").with_property("Source", src.to_string());
        let child = |game: &mut Game, parent, class: &str| {
            game.doc.find_child(parent, class)
                .unwrap_or_else(|| game.doc.dom.insert(parent, InstanceBuilder::new(class).with_name(class)))
        };
        let sp = child(&mut game, root, "StarterPlayer");
        let scs = child(&mut game, sp, "StarterCharacterScripts");
        let sps = child(&mut game, sp, "StarterPlayerScripts");
        let sg = child(&mut game, root, "StarterGui");
        let gui = game.doc.dom.insert(sg, InstanceBuilder::new("ScreenGui").with_name("G"));
        game.doc.dom.insert(sps, ls(r#"
            _G.log = {}
            game:GetService("Players").LocalPlayer.CharacterAdded:Connect(function() table.insert(_G.log, "added") end)
        "#));
        game.doc.dom.insert(gui, ls(r#"table.insert(_G.log, "gui")"#));
        game.doc.dom.insert(scs, ls(r#"table.insert(_G.log, "char")"#).with_name("Probe"));
        game.start_play(RunMode::Play, &mut (), false, None);
        let ctx = egui::Context::default();
        let tick = |game: &mut Game, n: usize| {
            for _ in 0..n {
                game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
            }
        };
        tick(&mut game, 30);
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local got = table.concat(_G.log, ",")
                assert(got == "added,gui,char", got)
            "#),
            None
        );
        assert_eq!(game.run_luau(Side::Server, "game:GetService('Players'):GetPlayers()[1]:LoadCharacter()"), None);
        tick(&mut game, 30);
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local got = table.concat(_G.log, ",")
                assert(got == "added,gui,char,added,gui,char", got)
            "#),
            None
        );
    }
}

/// Unparent parts that fell below `Workspace.FallenPartsDestroyHeight`.
/// Matches Studio: clears `PrimaryPart` (preserving `WorldPivotData`) on any
/// ancestor `Model` whose `PrimaryPart` fell, unparents the fallen part, and
/// also unparents ancestor `Model`s (other than Workspace/characters) left
/// with no remaining `BasePart` descendants. Returns `(signals, removed)`.
fn unparent_fallen_parts(doc: &mut Document, fallen: &[Ref]) -> (Vec<(Ref, Ref, Vec<Ref>)>, Vec<Ref>) {
    let mut signals: Vec<(Ref, Ref, Vec<Ref>)> = Vec::new();
    let mut removed: Vec<Ref> = Vec::new();
    for &r in fallen {
        let Some(old) = doc.dom.get_by_ref(r).map(|i| i.parent()) else { continue };
        if old.is_none() {
            continue;
        }
        // Clear PrimaryPart on any ancestor Model pointing to `r` or its subtree.
        let mut clear_models: Vec<(Ref, Option<rbx_dom_weak::types::CFrame>)> = Vec::new();
        let mut cur = old;
        while cur.is_some() {
            let Some(inst) = doc.dom.get_by_ref(cur) else { break };
            if doc::is_a(&inst.class, "Model") {
                if let Some(Variant::Ref(pp)) = doc.prop(cur, "PrimaryPart") {
                    if pp.is_some() && (pp == r || doc.is_ancestor(r, pp)) {
                        let cf = match doc.prop(pp, "CFrame") {
                            Some(Variant::CFrame(c)) => Some(c),
                            _ => None,
                        };
                        clear_models.push((cur, cf));
                    }
                }
            }
            cur = inst.parent();
        }
        for (model, cf) in clear_models {
            doc.set_prop_live(model, "PrimaryPart".into(), Variant::Ref(Ref::none()));
            if let Some(c) = cf {
                doc.set_prop_live(model, "WorldPivotData".into(), Variant::OptionalCFrame(Some(c)));
            }
        }
        let below: Vec<Ref> = std::iter::once(r)
            .chain(doc.dom.descendants_of(r).map(|i| i.referent()).filter(|d| *d != r))
            .collect();
        doc.dom.transfer_within(r, Ref::none());
        doc.mark_tree(r);
        signals.push((r, old, below));
        removed.push(r);

        // Studio removes ancestor Models left without any BasePart descendants
        // after a part falls below FallenPartsDestroyHeight (excluding Workspace
        // and character models carrying a Humanoid).
        let mut anc = old;
        while anc.is_some() {
            let Some(inst) = doc.dom.get_by_ref(anc) else { break };
            if inst.class != "Model" {
                break;
            }
            let has_part_or_hum = doc
                .dom
                .descendants_of(anc)
                .any(|d| d.referent() != anc && (doc::is_a(&d.class, "BasePart") || d.class == "Humanoid"));
            if has_part_or_hum {
                break;
            }
            let m_old = inst.parent();
            let m_below: Vec<Ref> = std::iter::once(anc)
                .chain(doc.dom.descendants_of(anc).map(|i| i.referent()).filter(|d| *d != anc))
                .collect();
            doc.dom.transfer_within(anc, Ref::none());
            doc.mark_tree(anc);
            if m_old.is_some() {
                signals.push((anc, m_old, m_below));
            }
            removed.push(anc);
            anc = m_old;
        }
    }
    (signals, removed)
}

#[cfg(test)]
mod respawn_gui_tests {
    use crate::game::Game;
    use rbx_dom_weak::types::{self as rbx_types, Variant};
    use rbx_dom_weak::InstanceBuilder;
    use rustudio_engine::runtime::{RunMode, Side};

    /// Studio 0.748 (a test place's HP bar): on each
    /// spawn after the first, PlayerGui's ResetOnSpawn children are destroyed and
    /// StarterGui's copied in again, with Player.Character already the new model, so
    /// the copy's LocalScript reads the new Humanoid (100 / 100). rustudio kept the
    /// first copy, still bound to the dead Humanoid (HP 0 / 100).
    #[test]
    fn respawn_recopies_reset_on_spawn_guis_bound_to_the_new_humanoid() {
        let mut game = Game::new(None);
        let root = game.doc.dom.root_ref();
        let sg = match game.doc.find_child(root, "StarterGui") {
            Some(s) => s,
            None => game.doc.dom.insert(root, InstanceBuilder::new("StarterGui").with_name("StarterGui")),
        };
        let script = |counter: &str| {
            format!(
                r#"local p = game:GetService("Players").LocalPlayer
                local c = p.Character or p.CharacterAdded:Wait()
                local h = c:WaitForChild("Humanoid")
                script.Parent:SetAttribute("hp", h.Health)
                _G.{counter} = (_G.{counter} or 0) + 1"#
            )
        };
        for (name, reset) in [("Reset", true), ("Keep", false)] {
            let g = game.doc.dom.insert(
                sg,
                InstanceBuilder::new("ScreenGui").with_name(name).with_property("ResetOnSpawn", reset),
            );
            game.doc.dom.insert(
                g,
                InstanceBuilder::new("LocalScript").with_name("Bind").with_property("Source", script(name)),
            );
        }
        game.start_play(RunMode::Play, &mut (), false, None);
        assert!(game.is_playing());
        let ctx = egui::Context::default();
        let tick = |game: &mut Game, n: usize| {
            for _ in 0..n {
                game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
            }
        };
        tick(&mut game, 30);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local plr = game:GetService("Players"):GetPlayers()[1]
                if not plr.Character then plr:LoadCharacter() end
            "#),
            None
        );
        tick(&mut game, 60);
        assert_eq!(
            game.run_luau(Side::Client, "local pg = game:GetService('Players').LocalPlayer.PlayerGui
                assert(pg.Reset:GetAttribute('hp') == 100, 'first hp ' .. tostring(pg.Reset:GetAttribute('hp')))
                _G.keepGui = pg.Keep"),
            None
        );
        // Dies (Health 0), then respawns.
        assert_eq!(
            game.run_luau(Side::Server, "game:GetService('Players'):GetPlayers()[1].Character.Humanoid.Health = 0"),
            None
        );
        tick(&mut game, 10);
        assert_eq!(game.run_luau(Side::Server, "game:GetService('Players'):GetPlayers()[1]:LoadCharacter()"), None);
        tick(&mut game, 60);
        assert_eq!(
            game.run_luau(Side::Client, "local pg = game:GetService('Players').LocalPlayer.PlayerGui
                local n = 0
                for _, g in pg:GetChildren() do if g.Name == 'Reset' then n += 1 end end
                assert(n == 1, n .. ' Reset guis')
                assert(_G.Reset == 2, 'Reset ran ' .. tostring(_G.Reset))
                assert(pg.Reset:GetAttribute('hp') == 100, 'hp after respawn ' .. tostring(pg.Reset:GetAttribute('hp')))
                assert(_G.Keep == 1, 'Keep ran ' .. tostring(_G.Keep))
                assert(pg.Keep == _G.keepGui, 'Keep was replaced')"),
            None
        );
    }

    /// Sitting in an unanchored VehicleSeat moves the character onto the seat
    /// without pulling the vehicle toward the character, switches
    /// CurrentCamera.CameraSubject to the VehicleSeat on the client, and
    /// unseating zeroes Throttle/Steer and restores CameraSubject to Humanoid.
    #[test]
    fn vehicle_seat_seating_camera_subject_and_unseat() {
        let mut game = Game::new(None);
        let root = game.doc.dom.root_ref();
        let ws = game.doc.workspace().unwrap();
        let car = game.doc.dom.insert(ws, InstanceBuilder::new("Model").with_name("Car"));
        let chassis = game.doc.dom.insert(
            car,
            InstanceBuilder::new("Part")
                .with_name("Chassis")
                .with_property("Size", Variant::Vector3(rbx_types::Vector3::new(6.0, 1.0, 10.0)))
                .with_property("CFrame", Variant::CFrame(rbx_types::CFrame::new(
                    rbx_types::Vector3::new(40.0, 3.0, 0.0),
                    rbx_types::Matrix3::identity(),
                )))
                .with_property("Anchored", Variant::Bool(false)),
        );
        let seat = game.doc.dom.insert(
            car,
            InstanceBuilder::new("VehicleSeat")
                .with_name("DriveSeat")
                .with_property("Size", Variant::Vector3(rbx_types::Vector3::new(2.0, 1.0, 2.0)))
                .with_property("CFrame", Variant::CFrame(rbx_types::CFrame::new(
                    rbx_types::Vector3::new(40.0, 4.0, 0.0),
                    rbx_types::Matrix3::identity(),
                )))
                .with_property("Anchored", Variant::Bool(false)),
        );
        game.doc.dom.insert(
            seat,
            InstanceBuilder::new("WeldConstraint")
                .with_name("SeatToChassis")
                .with_property("Part0", Variant::Ref(chassis))
                .with_property("Part1", Variant::Ref(seat)),
        );
        // Floor under spawn and car.
        game.doc.dom.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_name("Floor")
                .with_property("Size", Variant::Vector3(rbx_types::Vector3::new(200.0, 2.0, 200.0)))
                .with_property("CFrame", Variant::CFrame(rbx_types::CFrame::new(
                    rbx_types::Vector3::new(20.0, 0.0, 0.0),
                    rbx_types::Matrix3::identity(),
                )))
                .with_property("Anchored", Variant::Bool(true)),
        );
        let _ = root;
        game.start_play(RunMode::Play, &mut (), false, None);
        let ctx = egui::Context::default();
        let tick = |game: &mut Game, n: usize| {
            for _ in 0..n {
                game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
            }
        };
        tick(&mut game, 30);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local plr = game:GetService("Players"):GetPlayers()[1]
                local hum = plr.Character:WaitForChild("Humanoid")
                workspace.Car.DriveSeat:Sit(hum)
            "#),
            None
        );
        tick(&mut game, 15);
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local seat = workspace.Car.DriveSeat
                local ch = workspace.Car.Chassis
                assert(seat.Occupant ~= nil, "Occupant should be set")
                assert(ch.Position.X > 35, "unanchored car must not teleport to spawn: " .. tostring(ch.Position))
                local cam = workspace.CurrentCamera
                assert(cam.CameraSubject == seat, "CameraSubject should switch to VehicleSeat, got " .. tostring(cam.CameraSubject))
            "#),
            None
        );
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local plr = game:GetService("Players"):GetPlayers()[1]
                plr.Character.Humanoid.Sit = false
            "#),
            None
        );
        tick(&mut game, 15);
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local plr = game:GetService("Players").LocalPlayer
                local hum = plr.Character.Humanoid
                local seat = workspace.Car.DriveSeat
                assert(seat.Occupant == nil, "Occupant should clear on unseat")
                assert(seat.Throttle == 0 and seat.Steer == 0, "Throttle/Steer should zero on unseat")
                local cam = workspace.CurrentCamera
                assert(cam.CameraSubject == hum, "CameraSubject should restore to Humanoid, got " .. tostring(cam.CameraSubject))
            "#),
            None
        );
    }

    /// Sitting in a VehicleSeat on a 4-wheeled HingeConstraint car and applying
    /// forward/turn input (both keyboard WASD and touch thumbstick MoveDirection,
    /// plus direct client-script ThrottleFloat writes) updates Throttle/ThrottleFloat/
    /// Steer/SteerFloat on both client and server, fires property-changed signals,
    /// wakes the vehicle, and moves the car forward.
    #[test]
    fn vehicle_seat_drives_with_keyboard_touch_and_client_script() {
        let mut game = Game::new(None);
        let ws = game.doc.workspace().unwrap();
        let car = game.doc.dom.insert(ws, InstanceBuilder::new("Model").with_name("DriveCar"));
        let chassis = game.doc.dom.insert(
            car,
            InstanceBuilder::new("Part")
                .with_name("Chassis")
                .with_property("Size", Variant::Vector3(rbx_types::Vector3::new(4.0, 1.0, 8.0)))
                .with_property("CFrame", Variant::CFrame(rbx_types::CFrame::new(
                    rbx_types::Vector3::new(40.0, 3.0, 0.0),
                    rbx_types::Matrix3::identity(),
                )))
                .with_property("Anchored", Variant::Bool(false)),
        );
        let seat = game.doc.dom.insert(
            car,
            InstanceBuilder::new("VehicleSeat")
                .with_name("DriveSeat")
                .with_property("Size", Variant::Vector3(rbx_types::Vector3::new(2.0, 1.0, 2.0)))
                .with_property("CFrame", Variant::CFrame(rbx_types::CFrame::new(
                    rbx_types::Vector3::new(40.0, 4.0, 0.0),
                    rbx_types::Matrix3::identity(),
                )))
                .with_property("MaxSpeed", Variant::Float32(30.0))
                .with_property("Torque", Variant::Float32(25.0))
                .with_property("TurnSpeed", Variant::Float32(1.0))
                .with_property("Anchored", Variant::Bool(false)),
        );
        game.doc.dom.insert(
            seat,
            InstanceBuilder::new("WeldConstraint")
                .with_name("SeatToChassis")
                .with_property("Part0", Variant::Ref(chassis))
                .with_property("Part1", Variant::Ref(seat)),
        );
        // 4 cylindrical wheels connected with Motor HingeConstraints.
        let wheel_offsets = [
            ("FL", -2.6f32, -0.5f32, -2.5f32),
            ("FR",  2.6f32, -0.5f32, -2.5f32),
            ("RL", -2.6f32, -0.5f32,  2.5f32),
            ("RR",  2.6f32, -0.5f32,  2.5f32),
        ];
        for (name, ox, oy, oz) in wheel_offsets {
            let wheel = game.doc.dom.insert(
                car,
                InstanceBuilder::new("Part")
                    .with_name(name)
                    .with_property("Shape", Variant::Enum(rbx_types::Enum::from_u32(2))) // Cylinder
                    .with_property("Size", Variant::Vector3(rbx_types::Vector3::new(1.0, 2.0, 2.0)))
                    .with_property("CFrame", Variant::CFrame(rbx_types::CFrame::new(
                        rbx_types::Vector3::new(40.0 + ox, 3.0 + oy, oz),
                        rbx_types::Matrix3::identity(),
                    )))
                    .with_property("Anchored", Variant::Bool(false)),
            );
            let a0 = game.doc.dom.insert(
                chassis,
                InstanceBuilder::new("Attachment")
                    .with_name(format!("A0_{name}"))
                    .with_property("CFrame", Variant::CFrame(rbx_types::CFrame::new(
                        rbx_types::Vector3::new(ox, oy, oz),
                        rbx_types::Matrix3::identity(),
                    ))),
            );
            let a1 = game.doc.dom.insert(
                wheel,
                InstanceBuilder::new("Attachment")
                    .with_name(format!("A1_{name}"))
                    .with_property("CFrame", Variant::CFrame(rbx_types::CFrame::new(
                        rbx_types::Vector3::new(0.0, 0.0, 0.0),
                        rbx_types::Matrix3::identity(),
                    ))),
            );
            game.doc.dom.insert(
                chassis,
                InstanceBuilder::new("HingeConstraint")
                    .with_name(format!("Hinge_{name}"))
                    .with_property("Attachment0", Variant::Ref(a0))
                    .with_property("Attachment1", Variant::Ref(a1))
                    .with_property("ActuatorType", Variant::Enum(rbx_types::Enum::from_u32(1))) // Motor
                    .with_property("MotorMaxTorque", Variant::Float32(50000.0)),
            );
        }
        // Floor under spawn and car.
        game.doc.dom.insert(
            ws,
            InstanceBuilder::new("Part")
                .with_name("Floor")
                .with_property("Size", Variant::Vector3(rbx_types::Vector3::new(400.0, 2.0, 400.0)))
                .with_property("CFrame", Variant::CFrame(rbx_types::CFrame::new(
                    rbx_types::Vector3::new(40.0, 0.0, 0.0),
                    rbx_types::Matrix3::identity(),
                )))
                .with_property("Anchored", Variant::Bool(true)),
        );

        game.start_play(RunMode::Play, &mut (), false, None);
        let ctx = egui::Context::default();
        let tick = |game: &mut Game, n: usize| {
            for _ in 0..n {
                game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
            }
        };
        tick(&mut game, 30);

        // Sit player in DriveSeat and attach property-changed listeners on both sides.
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local plr = game:GetService("Players"):GetPlayers()[1]
                local hum = plr.Character:WaitForChild("Humanoid")
                local seat = workspace.DriveCar.DriveSeat
                _G.srv_throttle_events = 0
                seat:GetPropertyChangedSignal("ThrottleFloat"):Connect(function()
                    _G.srv_throttle_events += 1
                end)
                seat:Sit(hum)
            "#),
            None
        );
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local seat = workspace.DriveCar.DriveSeat
                _G.cli_throttle_events = 0
                seat:GetPropertyChangedSignal("ThrottleFloat"):Connect(function()
                    _G.cli_throttle_events += 1
                end)
            "#),
            None
        );
        tick(&mut game, 15);

        let ws_play = game.doc.workspace().expect("play workspace");
        let car_play = game.doc.find_named(ws_play, "DriveCar").expect("play DriveCar");
        let chassis = game.doc.find_named(car_play, "Chassis").expect("play Chassis");
        let start_z = rustudio_render::scene::xform_of(&game.doc, chassis)
            .expect("chassis xform")
            .pos
            .z;

        // 1. Keyboard forward + steer input (W + D).
        let press = |game: &mut Game, key: egui::Key, pressed: bool| {
            game.phys.ingest(&egui::RawInput {
                events: vec![egui::Event::Key {
                    key,
                    physical_key: Some(key),
                    pressed,
                    repeat: false,
                    modifiers: egui::Modifiers::default(),
                }],
                ..Default::default()
            });
        };
        press(&mut game, egui::Key::W, true);
        press(&mut game, egui::Key::D, true);
        tick(&mut game, 30);

        assert_eq!(
            game.run_luau(Side::Server, r#"
                local seat = workspace.DriveCar.DriveSeat
                assert(seat.Throttle == 1, "server Throttle should be 1, got " .. tostring(seat.Throttle))
                assert(seat.ThrottleFloat > 0.9, "server ThrottleFloat should be ~1, got " .. tostring(seat.ThrottleFloat))
                assert(seat.Steer == 1, "server Steer should be 1, got " .. tostring(seat.Steer))
                assert(seat.SteerFloat > 0.9, "server SteerFloat should be ~1, got " .. tostring(seat.SteerFloat))
                assert(_G.srv_throttle_events >= 1, "server ThrottleFloat signal should fire")
            "#),
            None
        );
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local seat = workspace.DriveCar.DriveSeat
                assert(seat.Throttle == 1 and seat.Steer == 1, "client Throttle/Steer should be 1")
                assert(_G.cli_throttle_events >= 1, "client ThrottleFloat signal should fire")
            "#),
            None
        );

        let after_kb_z = rustudio_render::scene::xform_of(&game.doc, chassis)
            .expect("chassis xform")
            .pos
            .z;
        assert!(
            (after_kb_z - start_z).abs() > 0.5,
            "car should move with keyboard input (start_z={start_z}, after_kb_z={after_kb_z})"
        );

        // Release keyboard keys and verify throttle/steer return to 0.
        press(&mut game, egui::Key::W, false);
        press(&mut game, egui::Key::D, false);
        tick(&mut game, 5);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local seat = workspace.DriveCar.DriveSeat
                assert(seat.Throttle == 0 and seat.Steer == 0, "Throttle/Steer should return to 0 on key release")
            "#),
            None
        );

        // 2. Touch thumbstick input via LocalPlayer:Move(Vector3.new(0, 0, -1), true)
        //    (what Roblox's mobile ControlModule / DynamicThumbstick calls on Android).
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local plr = game:GetService("Players").LocalPlayer
                local cam = workspace.CurrentCamera
                cam.CFrame = CFrame.lookAt(Vector3.new(40, 8, 12), Vector3.new(40, 3, 0))
                plr:Move(Vector3.new(0, 0, -1), true)
            "#),
            None
        );
        let before_touch_z = rustudio_render::scene::xform_of(&game.doc, chassis)
            .expect("chassis xform")
            .pos
            .z;
        tick(&mut game, 30);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local seat = workspace.DriveCar.DriveSeat
                assert(seat.Throttle == 1, "touch thumbstick should set server Throttle=1, got " .. tostring(seat.Throttle))
                assert(seat.ThrottleFloat > 0.9, "touch thumbstick should set server ThrottleFloat~1, got " .. tostring(seat.ThrottleFloat))
            "#),
            None
        );
        let after_touch_z = rustudio_render::scene::xform_of(&game.doc, chassis)
            .expect("chassis xform")
            .pos
            .z;
        assert!(
            (after_touch_z - before_touch_z).abs() > 0.5,
            "car should move with touch thumbstick MoveDirection (before={before_touch_z}, after={after_touch_z})"
        );

        // Release touch thumbstick.
        assert_eq!(
            game.run_luau(Side::Client, r#"
                game:GetService("Players").LocalPlayer:Move(Vector3.zero, true)
            "#),
            None
        );
        tick(&mut game, 5);

        // 3. Direct client-script ThrottleFloat write (VehicleController / mobile GUI)
        //    must NOT be clobbered to 0 and must replicate to the server.
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local seat = workspace.DriveCar.DriveSeat
                seat.ThrottleFloat = 0.75
            "#),
            None
        );
        tick(&mut game, 5);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local seat = workspace.DriveCar.DriveSeat
                assert(seat.Throttle == 1, "client-script ThrottleFloat should replicate Throttle=1 to server, got " .. tostring(seat.Throttle))
                assert(math.abs(seat.ThrottleFloat - 0.75) < 0.02, "client-script ThrottleFloat should replicate 0.75 to server, got " .. tostring(seat.ThrottleFloat))
            "#),
            None
        );
    }

    /// Custom StarterPlayer.StarterCharacter models keep their authored Motor6D
    /// joints rather than being upgraded to read-only-C0 AnimationConstraints.
    #[test]
    fn custom_starter_character_keeps_motor6ds() {
        let mut game = Game::new(None);
        let sp = game.doc.find_child(game.doc.dom.root_ref(), "StarterPlayer").unwrap();
        let sc = rustudio_engine::rig::insert_character(
            &mut game.doc.dom,
            sp,
            "StarterCharacter",
            rustudio_engine::rig::RigType::R15,
            &rustudio_engine::rig::BodyColors::default(),
            &rustudio_engine::rig::Scales::default(),
            rbx_dom_weak::InstanceBuilder::new("Humanoid"),
        );
        assert!(game.doc.dom.descendants_of(sc).any(|i| i.class == "Motor6D"));
        game.start_play(RunMode::Play, &mut (), false, None);
        let ctx = egui::Context::default();
        for _ in 0..30 {
            game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
        }
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local ch = game:GetService("Players").LocalPlayer.Character
                assert(ch, "character missing")
                local waist = ch.UpperTorso:FindFirstChild("Waist")
                assert(waist and waist:IsA("Motor6D"), "expected Motor6D Waist, got " .. tostring(waist and waist.ClassName))
                local c0 = waist.C0
                waist.C0 = c0 * CFrame.Angles(0.1, 0, 0)
            "#),
            None
        );
    }

    #[test]
    fn first_character_load_resets_camera_type_to_custom_but_respawn_preserves_scriptable() {
        let mut game = Game::new(None);
        let root = game.doc.dom.root_ref();
        let players = match game.doc.find_child(root, "Players") {
            Some(p) => p,
            None => game
                .doc
                .dom
                .insert(root, InstanceBuilder::new("Players").with_name("Players")),
        };
        if let Some(i) = game.doc.dom.get_by_ref_mut(players) {
            i.properties.insert(
                rbx_dom_weak::ustr("CharacterAutoLoads"),
                rbx_dom_weak::types::Variant::Bool(false),
            );
        }
        game.start_play(RunMode::Play, &mut (), false, None);
        assert!(game.is_playing());
        let ctx = egui::Context::default();
        let tick = |game: &mut Game, n: usize| {
            for _ in 0..n {
                game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
            }
        };
        tick(&mut game, 5);
        assert_eq!(
            game.run_luau(
                Side::Client,
                r#"local cam = workspace.CurrentCamera
                cam.CameraType = Enum.CameraType.Scriptable
                assert(cam.CameraType == Enum.CameraType.Scriptable)"#,
            ),
            None
        );
        assert_eq!(
            game.run_luau(
                Side::Server,
                "game:GetService('Players'):GetPlayers()[1]:LoadCharacter()",
            ),
            None
        );
        tick(&mut game, 10);
        assert_eq!(
            game.run_luau(
                Side::Client,
                r#"local cam = workspace.CurrentCamera
                assert(cam.CameraType == Enum.CameraType.Custom, 'first load should reset to Custom, got ' .. tostring(cam.CameraType))
                assert(cam.CameraSubject ~= nil and cam.CameraSubject:IsA('Humanoid'), 'subject should be Humanoid')
                cam.CameraType = Enum.CameraType.Scriptable"#,
            ),
            None
        );
        assert_eq!(
            game.run_luau(
                Side::Server,
                "game:GetService('Players'):GetPlayers()[1]:LoadCharacter()",
            ),
            None
        );
        tick(&mut game, 10);
        assert_eq!(
            game.run_luau(
                Side::Client,
                r#"local cam = workspace.CurrentCamera
                assert(cam.CameraType == Enum.CameraType.Scriptable, 'respawn should preserve Scriptable, got ' .. tostring(cam.CameraType))"#,
            ),
            None
        );
    }

    #[test]
    fn remote_event_fire_before_client_connect_is_delivered_on_connect() {
        let mut game = Game::new(None);
        let root = game.doc.dom.root_ref();
        let rs = game
            .doc
            .find_child(root, "ReplicatedStorage")
            .unwrap_or_else(|| {
                game.doc
                    .dom
                    .insert(root, InstanceBuilder::new("ReplicatedStorage").with_name("ReplicatedStorage"))
            });
        game.doc
            .dom
            .insert(rs, InstanceBuilder::new("RemoteEvent").with_name("WaveEvent"));
        let sss = game
            .doc
            .find_child(root, "ServerScriptService")
            .unwrap_or_else(|| {
                game.doc.dom.insert(
                    root,
                    InstanceBuilder::new("ServerScriptService").with_name("ServerScriptService"),
                )
            });
        game.doc.dom.insert(
            sss,
            InstanceBuilder::new("Script")
                .with_name("WaveSender")
                .with_property(
                    "Source",
                    r#"
                    local Players = game:GetService("Players")
                    local re = game:GetService("ReplicatedStorage"):WaitForChild("WaveEvent")
                    -- Fired before any player has joined: must reach zero clients.
                    re:FireAllClients("pre-join-ignored")
                    Players.PlayerAdded:Connect(function(p)
                        re:FireClient(p, "early-1")
                        re:FireClient(p, "early-2")
                    end)
                    "#,
                ),
        );
        let sp = game
            .doc
            .find_child(root, "StarterPlayer")
            .unwrap_or_else(|| {
                game.doc
                    .dom
                    .insert(root, InstanceBuilder::new("StarterPlayer").with_name("StarterPlayer"))
            });
        let sps = game
            .doc
            .find_child(sp, "StarterPlayerScripts")
            .unwrap_or_else(|| {
                game.doc.dom.insert(
                    sp,
                    InstanceBuilder::new("StarterPlayerScripts")
                        .with_name("StarterPlayerScripts"),
                )
            });
        game.doc.dom.insert(
            sps,
            InstanceBuilder::new("LocalScript")
                .with_name("LateListener")
                .with_property(
                    "Source",
                    r#"
                    local re = game:GetService("ReplicatedStorage"):WaitForChild("WaveEvent")
                    -- Delay connecting past the first frames, like Knit bootstrapping controllers.
                    task.wait(0.1)
                    _G.received = {}
                    re.OnClientEvent:Connect(function(tag)
                        table.insert(_G.received, tag)
                    end)
                    "#,
                ),
        );

        game.start_play(RunMode::Play, &mut (), false, None);
        assert!(game.is_playing());
        let ctx = egui::Context::default();
        for _ in 0..20 {
            game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
        }
        assert_eq!(
            game.run_luau(
                Side::Client,
                r#"local got = table.concat(_G.received or {}, ",")
                assert(got == "early-1,early-2", "expected queued remotes, got: " .. got)"#,
            ),
            None
        );
    }
}

#[cfg(test)]
mod character_set_tests {
    use crate::game::Game;
    use rbx_dom_weak::types::{CFrame, Matrix3, Ref, Variant, Vector3};
    use rbx_dom_weak::{ustr, InstanceBuilder};
    use rustudio_engine::runtime::{RunMode, Side};

    fn tick(game: &mut Game, n: usize) {
        let ctx = egui::Context::default();
        for _ in 0..n {
            game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
        }
    }

    /// A rig as a game keeps one in ReplicatedStorage: HumanoidRootPart,
    /// Torso and Head on Motor6Ds, an R6 Humanoid, and a LocalScript of its
    /// own (its controls).
    fn rig_in_storage(game: &mut Game) -> Ref {
        let root = game.doc.dom.root_ref();
        let rs = match game.doc.find_child(root, "ReplicatedStorage") {
            Some(r) => r,
            None => game.doc.dom.insert(root, InstanceBuilder::new("ReplicatedStorage").with_name("ReplicatedStorage")),
        };
        let rig = game.doc.dom.insert(rs, InstanceBuilder::new("Model").with_name("SwapRig"));
        let at = |y: f32| CFrame::new(Vector3::new(0.0, y, 0.0), Matrix3::identity());
        let mut part = |name: &str, size: (f32, f32, f32), y: f32| -> Ref {
            game.doc.dom.insert(
                rig,
                InstanceBuilder::new("Part")
                    .with_name(name)
                    .with_property("Size", Vector3::new(size.0, size.1, size.2))
                    .with_property("CFrame", at(y)),
            )
        };
        let hrp = part("HumanoidRootPart", (2.0, 2.0, 1.0), 3.0);
        let torso = part("Torso", (2.0, 2.0, 1.0), 3.0);
        let head = part("Head", (2.0, 1.0, 1.0), 4.5);
        game.doc.dom.insert(
            hrp,
            InstanceBuilder::new("Motor6D").with_name("RootJoint").with_property("Part0", hrp).with_property("Part1", torso),
        );
        game.doc.dom.insert(
            torso,
            InstanceBuilder::new("Motor6D")
                .with_name("Neck")
                .with_property("Part0", torso)
                .with_property("Part1", head)
                .with_property("C0", at(1.0))
                .with_property("C1", at(-0.5)),
        );
        game.doc.dom.insert(
            rig,
            InstanceBuilder::new("Humanoid").with_property("RigType", rbx_dom_weak::types::Enum::from_u32(0)),
        );
        game.doc.dom.insert(
            rig,
            InstanceBuilder::new("LocalScript")
                .with_name("RigControl")
                .with_property("Source", "_G.rigScript = (_G.rigScript or 0) + 1".to_string()),
        );
        if let Some(m) = game.doc.dom.get_by_ref_mut(rig) {
            m.properties.insert(ustr("PrimaryPart"), Variant::Ref(hrp));
        }
        rig
    }

    const WATCH: &str = r#"
        _G.added = {}
        _G.removing = {}
        PLR.CharacterAdded:Connect(function(c) table.insert(_G.added, c) end)
        PLR.CharacterRemoving:Connect(function(c) table.insert(_G.removing, c) end)
    "#;

    /// A server script's `player.Character = rig` (a game's rig swap: the
    /// rig cloned from storage into Workspace, then the write), as Roblox
    /// treats it — a spawn: CharacterRemoving for the old character, which
    /// goes; CharacterAdded for the rig on both sides; the client's
    /// Player.Character the rig, the camera on its Humanoid, its own
    /// LocalScript started; and the player's input moves it from where it
    /// stood. rustudio stored the property and nothing more: the controller
    /// went on driving the old model (which the game then destroyed) and the
    /// rig stood in Workspace as an NPC, dead to input.
    #[test]
    fn server_set_character_is_the_player_character() {
        let mut game = Game::new(None);
        rig_in_storage(&mut game);
        game.start_play(RunMode::Play, &mut (), false, None);
        assert!(game.is_playing());
        tick(&mut game, 90);
        assert_eq!(
            game.run_luau(Side::Server, &format!("local PLR = game:GetService('Players'):GetPlayers()[1]; assert(PLR.Character, 'no character'); _G.old = PLR.Character {WATCH}")),
            None
        );
        assert_eq!(
            game.run_luau(Side::Client, &format!("local PLR = game:GetService('Players').LocalPlayer; _G.old = PLR.Character {WATCH}")),
            None
        );
        // The swap: the rig 12 studs ahead of the character, then the write.
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local plr = game:GetService("Players"):GetPlayers()[1]
                local old = plr.Character
                local rig = game:GetService("ReplicatedStorage").SwapRig:Clone()
                local base = old.HumanoidRootPart.CFrame * CFrame.new(0, 0, -12)
                for _, p in rig:GetChildren() do
                    if p:IsA("BasePart") then
                        p.CFrame = base * CFrame.new(0, p.Position.Y - 3, 0)
                    end
                end
                rig.Parent = workspace
                _G.rig = rig
                _G.rigStart = rig.HumanoidRootPart.Position
                plr.Character = rig
                assert(plr.Character == rig, "Character reads back the rig")
            "#),
            None
        );
        tick(&mut game, 10);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local plr = game:GetService("Players"):GetPlayers()[1]
                assert(plr.Character == _G.rig, "server Character: " .. tostring(plr.Character))
                assert(#_G.removing == 1 and _G.removing[1] == _G.old, "server CharacterRemoving " .. #_G.removing)
                assert(#_G.added == 1 and _G.added[1] == _G.rig, "server CharacterAdded " .. #_G.added)
                assert(_G.old.Parent == nil, "the old character is still in " .. tostring(_G.old.Parent))
                assert(_G.rig.Parent == workspace, "the rig left Workspace")
            "#),
            None
        );
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local plr = game:GetService("Players").LocalPlayer
                local ch = plr.Character
                assert(ch and ch.Name == "SwapRig" and ch ~= _G.old, "client Character: " .. tostring(ch))
                assert(#_G.removing == 1 and _G.removing[1] == _G.old, "client CharacterRemoving " .. #_G.removing)
                assert(#_G.added == 1 and _G.added[1] == ch, "client CharacterAdded " .. #_G.added)
                assert(workspace.CurrentCamera.CameraSubject == ch.Humanoid, "camera on " .. tostring(workspace.CurrentCamera.CameraSubject))
                assert(_G.rigScript == 1, "the rig's LocalScript ran " .. tostring(_G.rigScript) .. " times")
                assert(_G.old.Parent == nil, "the old character is still in " .. tostring(_G.old.Parent))
            "#),
            None
        );
        // The player's input moves the rig: Player:Move, as the control
        // scripts do each frame.
        for _ in 0..90 {
            assert_eq!(
                game.run_luau(Side::Client, "game:GetService('Players').LocalPlayer:Move(Vector3.new(1, 0, 0), false)"),
                None
            );
            tick(&mut game, 1);
        }
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local p = _G.rig.HumanoidRootPart.Position
                local d = p - _G.rigStart
                assert(d.X > 4, "the rig moved " .. tostring(d) .. " on the player's input")
                assert(p.Y > 0 and p.Y < 6, "the rig stands at " .. tostring(p))
                assert((_G.rig.Head.Position - p).Magnitude < 3, "the rig's head is " .. tostring(_G.rig.Head.Position))
            "#),
            None
        );
        // Character = nil: no character, on both sides, the rig gone as a
        // respawn's old character goes.
        assert_eq!(game.run_luau(Side::Server, "game:GetService('Players'):GetPlayers()[1].Character = nil"), None);
        tick(&mut game, 10);
        assert_eq!(
            game.run_luau(Side::Server, r#"
                local plr = game:GetService("Players"):GetPlayers()[1]
                assert(plr.Character == nil, "server Character: " .. tostring(plr.Character))
                assert(#_G.removing == 2 and _G.removing[2] == _G.rig, "server CharacterRemoving " .. #_G.removing)
                assert(_G.rig.Parent == nil, "the rig is still in " .. tostring(_G.rig.Parent))
            "#),
            None
        );
        assert_eq!(
            game.run_luau(Side::Client, r#"
                local plr = game:GetService("Players").LocalPlayer
                assert(plr.Character == nil, "client Character: " .. tostring(plr.Character))
                assert(#_G.removing == 2, "client CharacterRemoving " .. #_G.removing)
            "#),
            None
        );
    }

    #[test]
    fn coalesce_game_touches_preserves_total_camera_delta_and_boundaries() {
        use rustudio_engine::gui::{TouchOut, TouchState};
        let mk = |id, state, x, y, dx, dy, sunk| TouchOut {
            id,
            state,
            x,
            y,
            dx,
            dy,
            sunk,
            began_on: Vec::new(),
        };
        let input = vec![
            mk(1, TouchState::Begin, 100.0, 300.0, 0.0, 0.0, true),
            mk(2, TouchState::Begin, 500.0, 200.0, 0.0, 0.0, false),
            // 90Hz storm: 4 camera moves on finger 2, 3 thumbstick moves on finger 1
            mk(2, TouchState::Change, 510.0, 202.0, 10.0, 2.0, false),
            mk(1, TouchState::Change, 105.0, 290.0, 5.0, -10.0, true),
            mk(2, TouchState::Change, 525.0, 205.0, 15.0, 3.0, false),
            mk(1, TouchState::Change, 110.0, 280.0, 5.0, -10.0, true),
            mk(2, TouchState::Change, 540.0, 210.0, 15.0, 5.0, false),
            mk(1, TouchState::Change, 112.0, 275.0, 2.0, -5.0, true),
            mk(2, TouchState::End, 540.0, 210.0, 0.0, 0.0, false),
        ];
        let out = super::coalesce_game_touches(input);
        assert_eq!(out.len(), 5, "expected Begin(1), Begin(2), Change(2), Change(1), End(2); got {out:?}");
        assert_eq!(out[2].id, 2);
        assert_eq!(out[2].state, TouchState::Change);
        assert!((out[2].x - 540.0).abs() < 1e-3 && (out[2].y - 210.0).abs() < 1e-3);
        assert!((out[2].dx - 40.0).abs() < 1e-3 && (out[2].dy - 10.0).abs() < 1e-3);
        assert_eq!(out[3].id, 1);
        assert_eq!(out[3].state, TouchState::Change);
        assert!((out[3].x - 112.0).abs() < 1e-3 && (out[3].y - 275.0).abs() < 1e-3);
        assert!((out[3].dx - 12.0).abs() < 1e-3 && (out[3].dy - (-25.0)).abs() < 1e-3);
    }
}

#[cfg(test)]
mod multi_client_and_authority_tests {
    use super::PlayViewTarget;
    use crate::game::Game;
    use rbx_dom_weak::types::{Enum, Variant};
    use rbx_dom_weak::{ustr, InstanceBuilder};
    use rustudio_engine::runtime::{RunMode, Side};

    fn tick(game: &mut Game, n: usize) {
        let ctx = egui::Context::default();
        for _ in 0..n {
            game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
        }
    }

    #[test]
    fn multi_client_remote_isolation_and_broadcast() {
        let mut game = Game::new(None);
        let root = game.doc.dom.root_ref();
        let rs = game
            .doc
            .find_child(root, "ReplicatedStorage")
            .unwrap_or_else(|| {
                game.doc
                    .dom
                    .insert(root, InstanceBuilder::new("ReplicatedStorage").with_name("ReplicatedStorage"))
            });
        game.doc
            .dom
            .insert(rs, InstanceBuilder::new("RemoteEvent").with_name("TestRemote"));
        let sss = game
            .doc
            .find_child(root, "ServerScriptService")
            .unwrap_or_else(|| {
                game.doc
                    .dom
                    .insert(root, InstanceBuilder::new("ServerScriptService").with_name("ServerScriptService"))
            });
        game.doc.dom.insert(
            sss,
            InstanceBuilder::new("Script")
                .with_name("RemoteRouter")
                .with_property(
                    "Source",
                    r#"
                    local Players = game:GetService("Players")
                    local re = game:GetService("ReplicatedStorage"):WaitForChild("TestRemote")
                    _G.server_senders = {}
                    re.OnServerEvent:Connect(function(player, msg)
                        table.insert(_G.server_senders, player.Name .. ":" .. tostring(msg))
                        local p2 = Players:FindFirstChild("Player2")
                        if p2 then
                            re:FireClient(p2, "only2")
                        end
                        re:FireAllClients("all")
                    end)
                    "#,
                ),
        );
        let sp = game
            .doc
            .find_child(root, "StarterPlayer")
            .unwrap_or_else(|| {
                game.doc
                    .dom
                    .insert(root, InstanceBuilder::new("StarterPlayer").with_name("StarterPlayer"))
            });
        let sps = game
            .doc
            .find_child(sp, "StarterPlayerScripts")
            .unwrap_or_else(|| {
                game.doc
                    .dom
                    .insert(sp, InstanceBuilder::new("StarterPlayerScripts").with_name("StarterPlayerScripts"))
            });
        game.doc.dom.insert(
            sps,
            InstanceBuilder::new("LocalScript")
                .with_name("ClientListener")
                .with_property(
                    "Source",
                    r#"
                    local re = game:GetService("ReplicatedStorage"):WaitForChild("TestRemote")
                    _G.client_got = {}
                    re.OnClientEvent:Connect(function(tag)
                        table.insert(_G.client_got, tostring(tag))
                    end)
                    "#,
                ),
        );

        game.start_play_with_clients(RunMode::Play, &mut (), false, None, 2);
        assert!(game.is_playing());
        assert_eq!(game.play_client_count(), 2);
        tick(&mut game, 4);

        // Client 1 fires FireServer("from1") -> server receives Player1, unicasts "only2" to Player2, broadcasts "all" to both.
        game.show_play_target(PlayViewTarget::Client(0), &mut ());
        assert_eq!(
            game.run_luau(
                Side::Client,
                r#"game:GetService("ReplicatedStorage").TestRemote:FireServer("from1")"#,
            ),
            None
        );
        tick(&mut game, 6);

        assert_eq!(
            game.run_luau(
                Side::Server,
                r#"
                local got = table.concat(_G.server_senders or {}, ",")
                assert(got == "Player1:from1", "expected Player1:from1, got: " .. got)
                "#,
            ),
            None
        );
        game.show_play_target(PlayViewTarget::Client(0), &mut ());
        assert_eq!(
            game.run_luau(
                Side::Client,
                r#"
                local got = table.concat(_G.client_got or {}, ",")
                assert(got == "all", "Client 1 should only receive broadcast 'all', got: " .. got)
                "#,
            ),
            None
        );
        game.show_play_target(PlayViewTarget::Client(1), &mut ());
        assert_eq!(
            game.run_luau(
                Side::Client,
                r#"
                local got = table.concat(_G.client_got or {}, ",")
                assert(got == "only2,all", "Client 2 should receive 'only2,all', got: " .. got)
                "#,
            ),
            None
        );
        game.stop_play(&mut ());
    }

    #[test]
    fn multi_client_view_switching() {
        let mut game = Game::new(None);
        game.start_play_with_clients(RunMode::Play, &mut (), false, None, 2);
        assert!(game.is_playing());
        assert_eq!(game.play_client_count(), 2);
        assert_eq!(game.play_view_target(), Some(PlayViewTarget::Client(0)));
        let c0_doc_id = game.doc.id;

        assert_eq!(
            game.run_luau(
                Side::Client,
                r#"assert(game:GetService("Players").LocalPlayer.Name == "Player1")"#,
            ),
            None
        );

        game.show_play_target(PlayViewTarget::Server, &mut ());
        assert_eq!(game.play_view_target(), Some(PlayViewTarget::Server));
        let server_doc_id = game.doc.id;
        assert_ne!(server_doc_id, c0_doc_id);

        game.show_play_target(PlayViewTarget::Client(1), &mut ());
        assert_eq!(game.play_view_target(), Some(PlayViewTarget::Client(1)));
        let c1_doc_id = game.doc.id;
        assert_ne!(c1_doc_id, c0_doc_id);
        assert_ne!(c1_doc_id, server_doc_id);

        assert_eq!(
            game.run_luau(
                Side::Client,
                r#"assert(game:GetService("Players").LocalPlayer.Name == "Player2")"#,
            ),
            None
        );

        game.show_play_target(PlayViewTarget::Client(0), &mut ());
        assert_eq!(game.play_view_target(), Some(PlayViewTarget::Client(0)));
        assert_eq!(game.doc.id, c0_doc_id);
        assert_eq!(
            game.run_luau(
                Side::Client,
                r#"assert(game:GetService("Players").LocalPlayer.Name == "Player1")"#,
            ),
            None
        );

        game.stop_play(&mut ());
        assert_eq!(game.play_client_count(), 0);
        assert_eq!(game.play_view_target(), None);
    }

    #[test]
    fn add_play_client_spawns_player_fires_player_added_and_cleans_up() {
        let mut game = Game::new(None);
        let root = game.doc.dom.root_ref();
        let sss = game.doc.find_child(root, "ServerScriptService").unwrap_or_else(|| {
            game.doc.dom.insert(root, InstanceBuilder::new("ServerScriptService").with_name("ServerScriptService"))
        });
        game.doc.dom.insert(
            sss,
            InstanceBuilder::new("Script")
                .with_name("JoinTracker")
                .with_property(
                    "Source",
                    r#"
                    _G.joined = {}
                    game:GetService("Players").PlayerAdded:Connect(function(p)
                        table.insert(_G.joined, p.Name)
                    end)
                    "#,
                ),
        );

        let edit_doc_id = game.doc.id;
        game.start_play_with_clients(RunMode::Play, &mut (), false, None, 1);
        assert!(game.is_playing());
        assert_eq!(game.play_client_count(), 1);
        assert!(game.can_add_play_client());
        tick(&mut game, 8);

        assert!(game.add_play_client(&mut ()));
        assert_eq!(game.play_client_count(), 2);
        tick(&mut game, 4);

        assert_eq!(
            game.run_luau(
                Side::Server,
                r#"
                local got = _G.joined or {}
                assert(#got == 2, "expected 2 PlayerAdded events, got " .. tostring(#got))
                assert(got[2] == "Player2", "expected Player2, got " .. tostring(got[2]))
                assert(game:GetService("Players"):FindFirstChild("Player2") ~= nil, "Player2 missing")
                "#,
            ),
            None
        );

        game.show_play_target(PlayViewTarget::Client(1), &mut ());
        assert_eq!(game.play_view_target(), Some(PlayViewTarget::Client(1)));
        assert_eq!(
            game.run_luau(
                Side::Client,
                r#"assert(game:GetService("Players").LocalPlayer.Name == "Player2")"#,
            ),
            None
        );

        assert!(game.add_play_client(&mut ()));
        assert!(game.add_play_client(&mut ()));
        assert_eq!(game.play_client_count(), 4);
        assert!(!game.can_add_play_client());
        assert!(!game.add_play_client(&mut ()));

        game.stop_play(&mut ());
        assert!(!game.is_playing());
        assert_eq!(game.play_client_count(), 0);
        assert_eq!(game.play_view_target(), None);
        assert_eq!(game.doc.id, edit_doc_id);
    }

    #[test]
    fn tool_direct_parent_equip_activate_and_unequip() {
        let mut d = rustudio_core::doc::Document::new_place();
        let root = d.dom.root_ref();
        let sp = d.find_child(root, "StarterPack").unwrap();
        let tool = d.dom.insert(
            sp,
            rbx_dom_weak::InstanceBuilder::new("Tool")
                .with_name("Sword")
                .with_property("RequiresHandle", Variant::Bool(false)),
        );
        d.dom.insert(
            tool,
            rbx_dom_weak::InstanceBuilder::new("Script")
                .with_name("ServerTool")
                .with_property(
                    "Source",
                    Variant::String(
                        r#"
                        local t = script.Parent
                        _G.tool_log = _G.tool_log or {}
                        t.Equipped:Connect(function() table.insert(_G.tool_log, "srv_eq") end)
                        t.Activated:Connect(function() table.insert(_G.tool_log, "srv_act") end)
                        t.Unequipped:Connect(function() table.insert(_G.tool_log, "srv_uneq") end)
                        "#
                        .into(),
                    ),
                ),
        );
        d.dom.insert(
            tool,
            rbx_dom_weak::InstanceBuilder::new("LocalScript")
                .with_name("ClientTool")
                .with_property(
                    "Source",
                    Variant::String(
                        r#"
                        local t = script.Parent
                        _G.cli_log = _G.cli_log or {}
                        t.Equipped:Connect(function()
                            local in_char = t.Parent and t.Parent:FindFirstChildOfClass("Humanoid") ~= nil
                            table.insert(_G.cli_log, in_char and "cli_eq_ok" or "cli_eq_bad_parent")
                        end)
                        t.Activated:Connect(function() table.insert(_G.cli_log, "cli_act") end)
                        t.Unequipped:Connect(function() table.insert(_G.cli_log, "cli_uneq") end)
                        "#
                        .into(),
                    ),
                ),
        );

        let mut game = Game::new(None);
        game.doc = d;
        game.start_play(RunMode::Play, &mut (), false, None);
        let ctx = egui::Context::default();
        let tick = |g: &mut Game, n: usize| {
            for _ in 0..n {
                g.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
            }
        };
        tick(&mut game, 10);

        // Equip by direct `tool.Parent = character` (without Humanoid:EquipTool)
        assert_eq!(
            game.run_luau(
                Side::Server,
                r#"
                local plr = game:GetService("Players"):GetPlayers()[1]
                local bp = plr:FindFirstChildOfClass("Backpack")
                local t = bp:FindFirstChild("Sword")
                assert(t, "Sword missing from Backpack")
                t.Parent = plr.Character
                "#
            ),
            None
        );
        tick(&mut game, 6);

        // Activate from client `tool:Activate()` and verify server + client both hear Activated
        assert_eq!(
            game.run_luau(
                Side::Client,
                r#"
                local plr = game:GetService("Players").LocalPlayer
                local t = plr.Character:FindFirstChild("Sword")
                assert(t, "Sword missing from client character")
                t:Activate()
                "#
            ),
            None
        );
        tick(&mut game, 4);

        // Unequip by moving back to Backpack
        assert_eq!(
            game.run_luau(
                Side::Server,
                r#"
                local plr = game:GetService("Players"):GetPlayers()[1]
                local bp = plr:FindFirstChildOfClass("Backpack")
                plr.Character.Sword.Parent = bp
                "#
            ),
            None
        );
        tick(&mut game, 4);

        assert_eq!(
            game.run_luau(
                Side::Server,
                r#"
                local s = table.concat(_G.tool_log or {}, ",")
                assert(s == "srv_eq,srv_act,srv_uneq", "unexpected server tool log: " .. s)
                "#
            ),
            None
        );
        assert_eq!(
            game.run_luau(
                Side::Client,
                r#"
                local s = table.concat(_G.cli_log or {}, ",")
                assert(s == "cli_eq_ok,cli_act,cli_uneq", "unexpected client tool log: " .. s)
                "#
            ),
            None
        );
    }

    #[test]
    fn server_authority_rejects_client_cframe_and_velocity_overrides() {
        let mut game = Game::new(None);
        let ws = game.doc.workspace().unwrap();
        if let Some(inst) = game.doc.dom.get_by_ref_mut(ws) {
            // Enum.AuthorityMode.Server == 0
            inst.properties.insert(ustr("AuthorityMode"), Variant::Enum(Enum::from_u32(0)));
        }

        game.start_play_with_clients(RunMode::Play, &mut (), false, None, 1);
        assert!(game.is_playing());
        assert!(game.play_server_authority());
        tick(&mut game, 20);

        // Record authoritative server HumanoidRootPart position.
        assert_eq!(
            game.run_luau(
                Side::Server,
                r#"
                local plr = game:GetService("Players"):GetPlayers()[1]
                assert(plr and plr.Character, "character should have spawned")
                _G.auth_pos = plr.Character.HumanoidRootPart.Position
                "#,
            ),
            None
        );

        // Client attempts to teleport its HumanoidRootPart far away and inject huge velocity.
        assert_eq!(
            game.run_luau(
                Side::Client,
                r#"
                local plr = game:GetService("Players").LocalPlayer
                local hrp = plr.Character.HumanoidRootPart
                hrp.CFrame = CFrame.new(500, 100, 500)
                hrp.AssemblyLinearVelocity = Vector3.new(200, 200, 200)
                "#,
            ),
            None
        );

        tick(&mut game, 10);

        // Verify server authoritative position was NOT hijacked and client reconciled back.
        assert_eq!(
            game.run_luau(
                Side::Server,
                r#"
                local plr = game:GetService("Players"):GetPlayers()[1]
                local p = plr.Character.HumanoidRootPart.Position
                assert((p - _G.auth_pos).Magnitude < 10, "server position was hijacked: " .. tostring(p) .. " vs " .. tostring(_G.auth_pos))
                "#,
            ),
            None
        );
        assert_eq!(
            game.run_luau(
                Side::Client,
                r#"
                local plr = game:GetService("Players").LocalPlayer
                local p = plr.Character.HumanoidRootPart.Position
                assert(p.X < 100 and p.Z < 100, "client did not reconcile back to server authority: " .. tostring(p))
                "#,
            ),
            None
        );

        game.stop_play(&mut ());
        assert!(!game.play_server_authority());
    }

    #[test]
    fn remote_event_part_property_change_replicates_and_fires_client_signals() {
        let mut d = rustudio_core::doc::Document::new_place();
        let root = d.dom.root_ref();
        let rs = d.find_child(root, "ReplicatedStorage").unwrap();
        d.dom.insert(
            rs,
            rbx_dom_weak::InstanceBuilder::new("RemoteEvent").with_name("MutatePart"),
        );
        let ws = d.workspace().unwrap();
        d.dom.insert(
            ws,
            rbx_dom_weak::InstanceBuilder::new("Part")
                .with_name("TargetPart")
                .with_property("Anchored", Variant::Bool(true))
                .with_property(
                    "CFrame",
                    Variant::CFrame(rbx_dom_weak::types::CFrame::new(
                        rbx_dom_weak::types::Vector3::new(0.0, 5.0, 0.0),
                        rbx_dom_weak::types::Matrix3::identity(),
                    )),
                ),
        );

        let mut game = Game::new(None);
        game.doc = d;
        game.start_play(RunMode::Play, &mut (), false, None);
        tick(&mut game, 6);

        assert_eq!(
            game.run_luau(
                Side::Server,
                r#"
                game:GetService("ReplicatedStorage").MutatePart.OnServerEvent:Connect(function(_plr, part, color)
                    part.BrickColor = color
                    part.Position = Vector3.new(12, 24, 36)
                end)
                "#,
            ),
            None
        );

        assert_eq!(
            game.run_luau(
                Side::Client,
                r#"
                local part = workspace:WaitForChild("TargetPart")
                _G.sig_bc = false
                _G.sig_col = false
                _G.sig_pos = false
                part:GetPropertyChangedSignal("BrickColor"):Connect(function()
                    _G.sig_bc = true
                end)
                part:GetPropertyChangedSignal("Color"):Connect(function()
                    _G.sig_col = true
                end)
                part:GetPropertyChangedSignal("Position"):Connect(function()
                    _G.sig_pos = true
                end)
                game:GetService("ReplicatedStorage").MutatePart:FireServer(part, BrickColor.new("Bright red"))
                "#,
            ),
            None
        );

        tick(&mut game, 1);

        assert_eq!(
            game.run_luau(
                Side::Client,
                r#"
                local part = workspace.TargetPart
                local expected_bc = BrickColor.new("Bright red")
                local expected_col = expected_bc.Color
                assert(part.BrickColor == expected_bc, "BrickColor mismatch: " .. tostring(part.BrickColor))
                assert(
                    math.abs(part.Color.R - expected_col.R) < 0.02
                        and math.abs(part.Color.G - expected_col.G) < 0.02
                        and math.abs(part.Color.B - expected_col.B) < 0.02,
                    "Color mismatch: " .. tostring(part.Color)
                )
                assert(
                    (part.CFrame.Position - Vector3.new(12, 24, 36)).Magnitude < 0.01,
                    "CFrame position mismatch: " .. tostring(part.CFrame.Position)
                )
                assert(_G.sig_bc == true, "BrickColor signal did not fire")
                assert(_G.sig_col == true, "Color signal did not fire")
                assert(_G.sig_pos == true, "Position signal did not fire")
                "#,
            ),
            None
        );

        game.stop_play(&mut ());
    }

    #[test]
    fn multi_client_remote_function_invoke_server_isolates_replies() {
        let mut d = rustudio_core::doc::Document::new_place();
        let root = d.dom.root_ref();
        let rs = d.find_child(root, "ReplicatedStorage").unwrap();
        d.dom.insert(
            rs,
            rbx_dom_weak::InstanceBuilder::new("RemoteFunction").with_name("EchoRF"),
        );

        let mut game = Game::new(None);
        game.doc = d;
        game.start_play_with_clients(RunMode::Play, &mut (), false, None, 2);
        tick(&mut game, 6);

        assert_eq!(
            game.run_luau(
                Side::Server,
                r#"
                game:GetService("ReplicatedStorage").EchoRF.OnServerInvoke = function(plr, tag)
                    task.wait(0.02)
                    return plr.Name .. ":" .. tostring(tag)
                end
                "#,
            ),
            None
        );

        game.show_play_target(PlayViewTarget::Client(0), &mut ());
        assert_eq!(
            game.run_luau(
                Side::Client,
                r#"
                _G.rf_reply = nil
                task.spawn(function()
                    _G.rf_reply = game:GetService("ReplicatedStorage").EchoRF:InvokeServer("c1")
                end)
                "#,
            ),
            None
        );

        game.show_play_target(PlayViewTarget::Client(1), &mut ());
        assert_eq!(
            game.run_luau(
                Side::Client,
                r#"
                _G.rf_reply = nil
                task.spawn(function()
                    _G.rf_reply = game:GetService("ReplicatedStorage").EchoRF:InvokeServer("c2")
                end)
                "#,
            ),
            None
        );

        tick(&mut game, 10);

        game.show_play_target(PlayViewTarget::Client(0), &mut ());
        assert_eq!(
            game.run_luau(
                Side::Client,
                r#"
                assert(_G.rf_reply == "Player1:c1", "Client 1 got wrong reply: " .. tostring(_G.rf_reply))
                "#,
            ),
            None
        );

        game.show_play_target(PlayViewTarget::Client(1), &mut ());
        assert_eq!(
            game.run_luau(
                Side::Client,
                r#"
                assert(_G.rf_reply == "Player2:c2", "Client 2 got wrong reply: " .. tostring(_G.rf_reply))
                "#,
            ),
            None
        );

        game.stop_play(&mut ());
    }
}
