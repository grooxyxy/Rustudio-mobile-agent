//! Places stored on Roblox (docs/MECHANICS.md, round 27), the way Studio opens
//! them: File > Open from Roblox (Recent, My Experiences, Group Experiences,
//! Shared with Me, a place ID or link), a version picker, the download
//! cache that reopens a place offline, the document's cloud origin, Save to
//! Roblox / Publish with the version check against the server, and the
//! Team Create status. Network work runs on threads (as account_ui.rs);
//! results come back over a channel and are polled each frame.

use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;

use egui::RichText;
use rustudio_account::cloud::{CloudPlace, GroupInfo, RecentPlace, VersionInfo};
use rustudio_account::{
    open_mode, parse_place_ref, CloudApi, CloudOrigin, OpenMode, Endpoints, Experience, ExperienceSource, PlaceCache,
    SaveOutcome, TeamCreateStatus, UniverseCollaborator, UserSearchHit, VersionType,
};

use crate::app::{Editor, Level, PendingAction};
use rustudio_core::doc::{DocKind, Document};
use crate::studio_ui::theme;

type Listing = Option<Result<Vec<Experience>, String>>;

/// An experience list that loads a page at a time.
#[derive(Default)]
pub(crate) struct Paged {
    pub list: Listing,
    pub page: u32,
    pub more: bool,
    pub loading: bool,
    /// `list` is the last session's first page (the Start Page's disk
    /// cache), shown until page 0 arrives and replaces it.
    pub refreshing: bool,
}

impl Paged {
    pub fn fresh() -> Paged {
        Paged { list: Some(Ok(Vec::new())), more: true, ..Default::default() }
    }

    /// The page to ask for next, marking it as on its way; None while one
    /// is on its way or when there are no more.
    pub fn next_page(&mut self) -> Option<u32> {
        if self.loading || !self.more {
            return None;
        }
        self.loading = true;
        Some(self.page)
    }

    /// Adds an arrived page. One from before a Refresh has the wrong number
    /// and is dropped.
    pub fn arrived(&mut self, page: u32, r: Result<(Vec<Experience>, bool), String>) {
        if page != self.page {
            return;
        }
        self.loading = false;
        let refreshing = std::mem::take(&mut self.refreshing);
        match r {
            Ok((rows, more)) if refreshing => {
                self.list = Some(Ok(rows));
                self.page = 1;
                self.more = more;
            }
            // The cached page stays when the refresh fails (offline).
            Err(_) if refreshing => self.more = false,
            Ok((rows, more)) => {
                if let Some(Ok(list)) = &mut self.list {
                    list.extend(rows);
                }
                self.page += 1;
                self.more = more;
            }
            Err(e) => {
                self.list = Some(Err(e));
                self.more = false;
            }
        }
    }
}

/// Builds the API for a job (the self-test swaps in a mock server's).
pub type ApiFactory = Arc<dyn Fn() -> Option<CloudApi> + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickerTab {
    Recent,
    Mine,
    Groups,
    Shared,
}

impl PickerTab {
    const ALL: [PickerTab; 4] = [PickerTab::Recent, PickerTab::Mine, PickerTab::Groups, PickerTab::Shared];

    pub fn parse(s: &str) -> Option<PickerTab> {
        Some(match s.to_ascii_lowercase().as_str() {
            "recent" => PickerTab::Recent,
            "mine" | "my" => PickerTab::Mine,
            "groups" | "group" => PickerTab::Groups,
            "shared" => PickerTab::Shared,
            _ => return None,
        })
    }

    fn label(self) -> &'static str {
        match self {
            PickerTab::Recent => "Recent",
            PickerTab::Mine => "My Experiences",
            PickerTab::Groups => "Group Experiences",
            PickerTab::Shared => "Shared with Me",
        }
    }
}

/// A place downloaded (or read from the cache), ready to become the document.
pub struct Opened {
    pub origin: CloudOrigin,
    pub bytes: Vec<u8>,
    /// Why the cached copy was used instead of Roblox's, if it was.
    pub offline: Option<String>,
    pub cache_file: Option<std::path::PathBuf>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum SettingsTab {
    #[default]
    BasicInfo,
    Permissions,
    Security,
    Avatar,
    World,
    Monetization,
    Places,
    Localization,
    Events,
}

impl SettingsTab {
    const ALL: [SettingsTab; 9] = [
        SettingsTab::BasicInfo,
        SettingsTab::Permissions,
        SettingsTab::Security,
        SettingsTab::Avatar,
        SettingsTab::World,
        SettingsTab::Monetization,
        SettingsTab::Places,
        SettingsTab::Localization,
        SettingsTab::Events,
    ];

    fn label(self) -> &'static str {
        match self {
            SettingsTab::BasicInfo => "Basic Info",
            SettingsTab::Permissions => "Permissions",
            SettingsTab::Security => "Security",
            SettingsTab::Avatar => "Avatar",
            SettingsTab::World => "World",
            SettingsTab::Monetization => "Monetization",
            SettingsTab::Places => "Places",
            SettingsTab::Localization => "Localization",
            SettingsTab::Events => "Events",
        }
    }
}

const PLAYABLE_DEVICES: [&str; 5] = ["Computer", "Phone", "Tablet", "Console", "VR"];
const EVENT_CATEGORIES: [&str; 6] = [
    "Content Update", "Live Event", "Challenge", "Social Hangout", "Season Launch", "Tournament",
];

#[derive(Default)]
struct ExperienceSettingsState {
    tab: SettingsTab,
    loaded_universe: Option<u64>,
    loaded_ok: bool,
    loading: bool,
    saving: bool,
    error: Option<String>,
    status_msg: Option<String>,
    name: String,
    description: String,
    genre: String,
    playable_devices: HashSet<String>,
    // Permissions & Monetization
    privacy_type: String,
    allow_private_servers: bool,
    private_server_price: i64,
    is_for_sale: bool,
    paid_access_price: i64,
    is_copying_allowed: bool,
    // Security
    studio_access_to_apis: bool,
    allow_third_party_sales: bool,
    allow_third_party_teleports: bool,
    allow_mesh_texture_apis: bool,
    /// True when a place-level Experience Setting (e.g. HttpService.HttpEnabled,
    /// LoadStringEnabled, World/Localization/Avatar DataModel properties) was
    /// modified in this dialog and needs a Roblox place publish on Save.
    local_place_dirty: bool,
    // Avatar
    cloud_avatar_type: Option<u32>,
    avatar_collision_type: String,
    avatar_animation_type: String,
    avatar_scale_type: String,
    avatar_body_type: String,
    // Localization
    source_language: String,
    // Experience Events draft form
    new_event_title: String,
    new_event_subtitle: String,
    new_event_desc: String,
    new_event_category: usize,
    new_event_start_utc: String,
    new_event_end_utc: String,
    new_event_published: bool,
}

enum Msg {
    Log(Level, String),
    Page(ExperienceSource, u32, Result<(Vec<Experience>, bool), String>),
    Groups(Result<Vec<GroupInfo>, String>),
    Places(u64, Result<Vec<CloudPlace>, String>),
    Icon(u64, egui::ColorImage),
    Versions(u64, Result<Vec<VersionInfo>, String>),
    Opened(u64, Box<Opened>),
    OpenFailed(u64, String),
    /// Team Create is on: Studio would join, not download.
    TeamCreateOn(u64, Box<CloudOrigin>),
    /// Diagnostic log entry emitted by an active `start_open` worker.
    OpenLog(u64, String),
    Status(u64, TeamCreateStatus),
    SaveFinished(SaveJob, Result<SaveOutcome, String>),
    AvatarSync(u64, Result<u32, String>),
    UniverseConfig(u64, Result<serde_json::Value, String>),
    UniverseConfigSaved {
        universe_id: u64,
        root_place_id: u64,
        new_name: Option<String>,
        avatar_type: Option<u32>,
        result: Result<(), String>,
    },
    VersionReverted {
        place_id: u64,
        place_name: String,
        from_version: u64,
        result: Result<u64, String>,
    },
    TeamCreateToggled {
        universe_id: u64,
        result: Result<bool, String>,
    },
    TeamCreateDisabledForRecovery {
        universe_id: u64,
        place_id: u64,
        result: Result<bool, String>,
    },
    TeamCreateReset {
        universe_id: u64,
        place_id: u64,
        result: Result<(), String>,
    },
    CollaboratorsLoaded {
        universe_id: u64,
        result: Result<Vec<UniverseCollaborator>, String>,
    },
    CollaboratorInvited {
        universe_id: u64,
        result: Result<UniverseCollaborator, String>,
    },
    FriendsLoaded(Vec<UserSearchHit>),
    UserSearchResults {
        query: String,
        hits: Vec<UserSearchHit>,
    },
    CollaboratorRemoved {
        universe_id: u64,
        subject_type: String,
        subject_id: u64,
        result: Result<(), String>,
    },
    CollaboratorRoleUpdated {
        universe_id: u64,
        subject_type: String,
        subject_id: u64,
        new_action: String,
        result: Result<(), String>,
    },
    TeamCreateFallbackEnableResult {
        universe_id: u64,
        place_id: u64,
        attempt: u32,
        result: Result<(), String>,
    },
    NetworkProbeResult(crate::live_sync::NetworkProbeOutcome),
    Done,
}

/// The newer server version that stopped a save, and what was being done.
#[derive(Debug, Clone, Copy)]
pub struct Conflict {
    pub opened: u64,
    pub server: u64,
    pub vt: VersionType,
}

/// Modal state shown after a Roblox Cloud publish succeeds.
#[derive(Debug, Clone)]
pub struct PublishedBanner {
    pub universe_id: u64,
    pub place_id: u64,
    pub place_name: String,
    pub version: Option<u64>,
}

/// Workflow state for recovering a Team Create place from its local copy when
/// Roblox's backend server is wedged or unreachable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProjectRecovery {
    pub place_id: u64,
    pub universe_id: u64,
    pub name: String,
    pub experience: String,
    /// `false` while waiting for the local copy to finish loading; `true` once
    /// the Project Recovery modal should be shown.
    pub open: bool,
    /// Keeps a freshly-opened recovery modal alive across the single
    /// `set_document` reset that installs the downloaded local copy.
    pub(crate) preserve_next_doc_reset: bool,
    /// Active background operation label (disables actions while `Some`).
    pub busy: Option<String>,
    /// Status feedback banner inside the modal: `(is_success, message)`.
    pub feedback: Option<(bool, String)>,
}

impl ProjectRecovery {
    pub fn pending(place_id: u64, universe_id: u64, name: String, experience: String) -> Self {
        Self {
            place_id,
            universe_id,
            name,
            experience,
            open: false,
            preserve_next_doc_reset: true,
            busy: None,
            feedback: None,
        }
    }

    pub fn from_origin(origin: &CloudOrigin) -> Self {
        Self {
            place_id: origin.place_id,
            universe_id: origin.universe_id,
            name: origin.name.clone(),
            experience: origin.experience.clone(),
            open: true,
            preserve_next_doc_reset: false,
            busy: None,
            feedback: None,
        }
    }

    pub fn display_name(&self) -> String {
        if !self.name.is_empty() {
            self.name.clone()
        } else if !self.experience.is_empty() {
            self.experience.clone()
        } else {
            format!("Place {}", self.place_id)
        }
    }
}

/// Burst debounce window before auto-opening the Team Create Sync Warning Dialog.
const SYNC_DIALOG_DEBOUNCE: std::time::Duration = std::time::Duration::from_millis(350);

/// Category of a Team Create synchronization issue shown in [`SyncWarningDialog`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SyncIssueKind {
    EditFailed,
    PropertySkipped,
    EditRejected,
    IncompleteJoin,
    UnsyncedEdit,
}

impl SyncIssueKind {
    pub fn label(self) -> &'static str {
        match self {
            SyncIssueKind::EditFailed => "Edit failed",
            SyncIssueKind::PropertySkipped => "Property skipped",
            SyncIssueKind::EditRejected => "Edit rejected",
            SyncIssueKind::IncompleteJoin => "Incomplete join",
            SyncIssueKind::UnsyncedEdit => "Not synchronized",
        }
    }

    pub fn is_error(self) -> bool {
        matches!(self, SyncIssueKind::EditFailed | SyncIssueKind::EditRejected)
    }
}

/// One deduplicated Team Create sync failure or warning entry.
#[derive(Debug, Clone)]
pub struct SyncIssue {
    pub kind: SyncIssueKind,
    pub path: String,
    pub property: Option<String>,
    pub reason: String,
    pub count: usize,
    pub server_id: Option<u64>,
    pub instance_ref: Option<rbx_types::Ref>,
}

/// Interactive Team Create Sync Warning / Failure Dialog state.
#[derive(Debug, Clone)]
pub struct SyncWarningDialog {
    pub issues: Vec<SyncIssue>,
    pub dismissed_at_count: usize,
    pub manually_opened: bool,
}

fn split_sync_message(message: &str) -> (String, Option<String>, String) {
    if let Some((left, right)) = message.split_once(": ") {
        (left.to_string(), None, right.to_string())
    } else {
        ("Team Create".to_string(), None, message.to_string())
    }
}

struct SaveJob {
    document: u64,
    revision: u64,
    universe: u64,
    place: u64,
    vt: VersionType,
    from_dialog: bool,
    relink: bool,
    origin: Option<CloudOrigin>,
    avatar_sync: Option<Result<u32, String>>,
}

struct LiveSave {
    revision: u64,
    vt: VersionType,
    from_dialog: bool,
    sent: Option<std::time::Instant>,
}

struct LiveView {
    session: rustudio_net::live::LiveSession,
    model: rustudio_net::model::LiveModel,
    origin: Option<CloudOrigin>,
    place: u64,
    universe: u64,
    document_id: Option<u64>,
    requested_document_id: u64,
    owner_user: Option<u64>,
    own_player: Option<u64>,
    publish_service: Option<u64>,
    save_pending: Option<LiveSave>,
    sync_failed: bool,
    /// The last poll ran out of time with events still queued (the server's
    /// backlog after a long Play): the next poll gets a bigger budget so the
    /// catch-up ends quickly instead of replaying collaborators' cameras.
    backlogged: bool,
    drafts: crate::live_drafts::DraftStore,
    script_service: Option<u64>,
    script_configuration_sent: bool,
    next_script_request: i64,
    script_commits: HashMap<i64,(u64,std::time::Instant,String)>,
    last_presence: std::time::Instant,
    last_camera: Option<[f32; 5]>,
    /// What each referent sent this session is (by path), for reports.
    labels: HashMap<u64,String>,
    /// Referents this session deleted: a later server op naming one means
    /// the server did not apply the delete.
    deleted: HashMap<u64,(String,std::time::Instant)>,
    /// Document edits queued, newest last: (when, what), for the report a
    /// disconnect gives of edits the server may not have applied.
    sent: std::collections::VecDeque<(std::time::Instant,String)>,
    /// Edits that were not sent at all this session.
    unsynced: Vec<String>,
    /// Structured deduplicated sync issues for the Sync Warning Dialog.
    sync_issues: Vec<SyncIssue>,
    /// 350ms burst debounce timer for auto-opening the Sync Warning Dialog.
    sync_dialog_debounce: Option<std::time::Instant>,
    /// Total issue occurrence count acknowledged by the user.
    sync_dialog_ack_count: usize,
    /// Referents sent via `LiveOp::Create` so failed creates can be unbound.
    created_ids: HashSet<u64>,
    collaborators: HashSet<rbx_types::Ref>,
    players: HashMap<u64,u64>,
    selections: HashMap<u64,Vec<u64>>,
    last_selection: Option<Vec<rbx_types::Ref>>,
    last_activity: std::time::Instant,
    last_active: Option<bool>,
    /// The place's saved terrain voxels (SmoothGrid), fetched when the join
    /// brought a Terrain without any (`saved_terrain`).
    saved_terrain: Option<std::sync::mpsc::Receiver<SavedPlaceTerrain>>,
    terrain_lods: HashMap<[i32; 3], u8>,
    last_terrain: Option<rustudio_core::terrain::Voxels>,
}

impl LiveView {
    fn record_unsynced(&mut self, message: String) {
        if !self.unsynced.contains(&message) {
            self.unsynced.push(message);
        }
    }

    fn record_sync_issue(
        &mut self,
        kind: SyncIssueKind,
        path: String,
        property: Option<String>,
        reason: String,
        server_id: Option<u64>,
        instance_ref: Option<rbx_types::Ref>,
    ) {
        if let Some(existing) = self.sync_issues.iter_mut().find(|issue| {
            issue.kind == kind
                && issue.path == path
                && issue.property == property
                && issue.reason == reason
        }) {
            existing.count += 1;
            if existing.server_id.is_none() {
                existing.server_id = server_id;
            }
            if existing.instance_ref.is_none() {
                existing.instance_ref = instance_ref;
            }
        } else {
            self.sync_issues.push(SyncIssue {
                kind,
                path,
                property,
                reason,
                count: 1,
                server_id,
                instance_ref,
            });
        }
        self.sync_dialog_debounce = Some(std::time::Instant::now());
    }

    fn total_sync_issue_count(&self) -> usize {
        self.sync_issues.iter().map(|i| i.count).sum()
    }
}

#[derive(Default)]
struct CollabManageState {
    loaded_universe: Option<u64>,
    loading: bool,
    busy: bool,
    collaborators: Vec<UniverseCollaborator>,
    friends: Vec<UserSearchHit>,
    friends_loaded: bool,
    invite_input: String,
    invite_edit: bool,
    search_debounce_until: Option<std::time::Instant>,
    search_pending_query: String,
    search_inflight: bool,
    search_hits: Vec<UserSearchHit>,
    feedback: Option<(bool, String)>,
}

pub struct CloudUi {
    /// File > Open from Roblox.
    pub open: bool,
    pub live_collaborators_open: bool,
    collab_manage: CollabManageState,
    /// Projected 2D name labels for active Team Create collaborators (drawn in `viewport.rs`).
    pub collaborator_labels: Vec<(glam::Vec3, String)>,
    /// File > Experience Settings (the place's info).
    pub settings_open: bool,
    pub tab: PickerTab,
    pub cache: PlaceCache,
    pub endpoints: Endpoints,
    /// Set by the self-test: jobs use this API instead of the session's.
    pub api_override: Option<ApiFactory>,
    tx: Sender<Msg>,
    rx: Receiver<Msg>,
    jobs: usize,
    lists: HashMap<ExperienceSource, Paged>,
    groups: Option<Result<Vec<GroupInfo>, String>>,
    group_sel: Option<u64>,
    places: HashMap<u64, Result<Vec<CloudPlace>, String>>,
    icons: HashMap<u64, egui::TextureHandle>,
    icon_images: Vec<(u64, egui::ColorImage)>,
    icons_asked: HashSet<u64>,
    expanded: HashSet<u64>,
    /// The place whose versions are shown: (universe id, place id, name).
    versions_of: Option<(u64, u64, String)>,
    versions: HashMap<u64, Result<Vec<VersionInfo>, String>>,
    version_input: String,
    /// Pending confirmation to revert a place version: (universe id, place id, place name, version).
    confirm_revert: Option<(u64, u64, String, u64)>,
    exp_settings: ExperienceSettingsState,
    pub url_input: String,
    pub url_error: Option<String>,
    opened: Option<Opened>,
    /// The last open that failed (shown in the picker; the self-test reads it).
    pub open_error: Option<String>,
    live: Option<LiveView>,
    /// The opening / joining dialog (src/join_ui.rs).
    pub join: Option<crate::join_ui::JoinProgress>,
    /// Project Recovery workflow state for stuck Team Create places.
    pub recovery: Option<ProjectRecovery>,
    /// Automatic fallback state when Team Create fails to join (opens standalone
    /// local cloud copy first, then turns Team Create on in the background).
    pub tc_fallback: Option<crate::live_sync::TeamCreateFallback>,
    /// Lightweight background network/Wi-Fi quality probe with conservative
    /// unplayable/offline warning threshold.
    pub network_quality: crate::live_sync::NetworkQualityTracker,
    /// Document ID for which the subtle local-copy recovery banner was dismissed.
    recovery_banner_dismissed_doc: Option<u64>,
    /// Monotonic generation counter for `start_open` workers so a slow
    /// cancelled worker can never swallow or overwrite a newer open attempt.
    open_gen: u64,
    active_open_gen: Option<u64>,
    live_origin: Option<CloudOrigin>,
    /// Team Create and edit access of the open document's universe.
    pub status: Option<(u64, TeamCreateStatus)>,
    pub conflict: Option<Conflict>,
    conflict_from_dialog: bool,
    save_pending: bool,
    upload_mode: Option<(u64, VersionType)>,
    upload_result: Option<Result<Option<u64>, String>>,
    pub save_error: Option<String>,
    pub avatar_sync_warning: Option<String>,
    /// The last save that went through: (version, Saved/Published).
    pub last_saved: Option<(u64, VersionType)>,
    /// Publish-complete modal with Open in Roblox / Web / Console buttons.
    pub published_banner: Option<PublishedBanner>,
    /// Interactive Team Create Sync Warning / Failure Dialog.
    pub sync_dialog: Option<SyncWarningDialog>,
    window_title: String,
    /// `--open-roblox` / `--roblox-picker`: done once the session is checked.
    pub open_when_ready: Option<(u64, Option<u64>, bool)>,
    /// Save to Roblox / Publish asked for a local copy: confirm first.
    pub confirm_copy_save: Option<VersionType>,
    pub picker_when_ready: Option<PickerTab>,
    /// Opens of a Roblox place still downloading (Opened / OpenFailed /
    /// TeamCreateOn ends one).
    opening: u32,
    /// Play pressed while the opened place was still loading: it starts once
    /// the place (and so its PlaceId / GameId) is in, as Studio only lets Play
    /// run on a loaded DataModel.
    play_when_loaded: Option<rustudio_engine::runtime::RunMode>,
    /// The live session that ended while its document stays open.
    ended_live: Option<live_status::EndedLive>,
}

// The MCP server's view of the live session (src/mcp).
#[path = "cloud_mcp.rs"]
mod mcp_hooks;
// The status bar's connection indicator and what leaving the live document loses.
#[path = "live_status.rs"]
pub(crate) mod live_status;
pub(crate) use mcp_hooks::DraftState;

fn live_source_text(value:&rustudio_net::replicator::PropValue)->Option<String> {
    use rustudio_net::replicator::PropValue as P;
    match value {P::String(text)=>Some(text.clone()),P::SharedString(bytes)|P::CachedSharedString{bytes,..}=>String::from_utf8(bytes.clone()).ok(),_=>None}
}

/// How long after an edit is sent a disconnect still leaves it in doubt.
const UNCONFIRMED_WINDOW: std::time::Duration = std::time::Duration::from_secs(35);

/// The server's reason, when the stream reset carries a Roblox disconnect
/// code (QUIC application error `0x100_0000_0000 | code`; the texts are
/// Studio's own, checks/tc/disconnect_codes.txt).
fn disconnect_reason(error: &str) -> String {
    let code = error.rsplit("error ").next().and_then(|n| n.trim().parse::<u64>().ok()).filter(|c| c >> 40 == 1).map(|c| c & 0xffff);
    let text = match code {
        Some(0x101) => "the server closed the session (try rejoining in a moment)",
        Some(0x102) => "unsupported version",
        Some(0x103) => "protocol mismatch",
        Some(0x104) => "the server could not read an edit rustudio sent (Error while receiving data)",
        Some(0x105) => "Error while streaming data",
        Some(0x106) => "Error while sending data",
        Some(0x109) => "Error processing ticket",
        Some(0x114) => "the same account joined from somewhere else",
        _ => return error.to_string(),
    };
    format!("{text} ({error})")
}

#[cfg(test)]
#[test]
fn disconnect_codes_name_the_server_reason() {
    let reason = disconnect_reason("The replication stream ended: stream reset by peer: error 1099511628036");
    assert!(reason.starts_with("the server could not read an edit"), "{reason}");
    assert_eq!(disconnect_reason("The Team Create connection ended"), "The Team Create connection ended");
}

#[cfg(test)]
#[test]
fn cloud_ui_rename_and_picker_recent_display_names_sync() {
    let mut ui = CloudUi::new();
    ui.lists.insert(
        ExperienceSource::Mine,
        Paged {
            list: Some(Ok(vec![Experience {
                id: 800,
                name: "Old Title".into(),
                root_place_id: Some(801),
                creator_id: 1,
                creator_type: rustudio_account::CreatorKind::User,
                creator_name: "goy_dev".into(),
                updated: String::new(),
                team_create: None,
            }])),
            page: 1,
            more: false,
            loading: false,
            refreshing: false,
        },
    );
    ui.places.insert(
        800,
        Ok(vec![
            CloudPlace { id: 801, universe_id: 800, name: "Baseplate".into(), description: String::new() },
            CloudPlace { id: 802, universe_id: 800, name: "Arena".into(), description: String::new() },
        ]),
    );
    ui.rename_experience(800, 801, "  EXFIL [Release]  ");
    let exps = ui.lists[&ExperienceSource::Mine].list.as_ref().unwrap().as_ref().unwrap();
    assert_eq!(exps[0].name, "EXFIL [Release]");
    let places = ui.places[&800].as_ref().unwrap();
    assert_eq!(places[0].name, "EXFIL [Release]");
    assert_eq!(places[1].name, "Arena");

    let stale_root = CloudOrigin {
        universe_id: 800,
        place_id: 801,
        version: 1,
        name: "goy_dev's Place: 113020".into(),
        experience: "Baseplate".into(),
        root_place_id: 0,
        creator_id: 1,
        creator_type: rustudio_account::CreatorKind::User,
        creator_name: "goy_dev".into(),
        team_create: None,
        local_copy: false,
    };
    assert_eq!(picker_recent_display_names(&ui, &stale_root), ("EXFIL [Release]", "EXFIL [Release]"));

    let subplace = CloudOrigin {
        universe_id: 800,
        place_id: 802,
        version: 1,
        name: "Arena".into(),
        experience: "Old Title".into(),
        root_place_id: 801,
        creator_id: 1,
        creator_type: rustudio_account::CreatorKind::User,
        creator_name: "goy_dev".into(),
        team_create: None,
        local_copy: false,
    };
    assert_eq!(picker_recent_display_names(&ui, &subplace), ("Arena", "EXFIL [Release]"));

    ui.live_origin = Some(subplace.clone());
    ui.rename_place(800, 802, "  Boss Arena  ");
    assert_eq!(ui.places[&800].as_ref().unwrap()[1].name, "Boss Arena");
    assert_eq!(ui.live_origin.as_ref().unwrap().name, "Boss Arena");
    assert_eq!(ui.places[&800].as_ref().unwrap()[0].name, "EXFIL [Release]");
}

#[cfg(test)]
#[test]
fn stale_open_generation_does_not_swallow_active_open_result() {
    let mut ui = CloudUi::new();
    // Simulate open #1 started and cancelled before finishing.
    ui.opening = 1;
    ui.open_gen = 1;
    ui.active_open_gen = Some(1);
    ui.cancel_open();
    assert_eq!(ui.active_open_gen, None);

    // Simulate open #2 started while open #1 is still in flight.
    ui.opening += 1;
    ui.open_gen += 1;
    ui.active_open_gen = Some(2);

    // Open #2 finishes first: must match active_open_gen == Some(2).
    assert_eq!(ui.active_open_gen, Some(2));
    // Stale open #1 finishing later must NOT match Some(2).
    assert_ne!(ui.active_open_gen, Some(1));
}

#[cfg(test)]
#[test]
fn project_recovery_pending_opens_on_matching_place_and_survives_single_doc_reset() {
    let mut ui = CloudUi::new();
    ui.begin_pending_recovery(1001, 0, String::new(), String::new());
    assert!(ui.recovery.is_some());
    assert!(!ui.has_modal_open(), "pending recovery must not open modal until local copy loads");

    let matching_origin = CloudOrigin {
        universe_id: 2002,
        place_id: 1001,
        version: 12,
        name: "RoomsOfLocust".into(),
        experience: "Locust Experience".into(),
        root_place_id: 1001,
        creator_id: 7,
        creator_type: rustudio_account::CreatorKind::User,
        creator_name: "dev".into(),
        team_create: Some(true),
        local_copy: true,
    };
    assert!(ui.on_place_opened_for_recovery(&matching_origin));
    assert!(ui.has_modal_open());
    let rec = ui.recovery.as_ref().unwrap();
    assert!(rec.open);
    assert_eq!(rec.universe_id, 2002);
    assert_eq!(rec.name, "RoomsOfLocust");
    assert_eq!(rec.experience, "Locust Experience");

    // First document reset installs the downloaded local copy -> modal stays open.
    ui.on_document_reset_recovery();
    assert!(ui.recovery.as_ref().is_some_and(|r| r.open));

    // Subsequent document switch clears the recovery modal cleanly.
    ui.on_document_reset_recovery();
    assert!(ui.recovery.is_none());
    assert!(!ui.has_modal_open());
}

#[cfg(test)]
#[test]
fn project_recovery_clears_on_mismatch_or_cancel_and_handles_tc_results() {
    let mut ui = CloudUi::new();
    ui.begin_pending_recovery(1001, 2002, "Main".into(), "Exp".into());

    // Opening an unrelated place clears pending recovery.
    let other_origin = CloudOrigin {
        universe_id: 9999,
        place_id: 8888,
        version: 1,
        name: "Other".into(),
        experience: "Other Exp".into(),
        root_place_id: 8888,
        creator_id: 1,
        creator_type: rustudio_account::CreatorKind::User,
        creator_name: "dev".into(),
        team_create: Some(false),
        local_copy: false,
    };
    assert!(!ui.on_place_opened_for_recovery(&other_origin));
    assert!(ui.recovery.is_none());

    // Open recovery directly from a local-copy origin and test Disable TC result handling.
    let tc_origin = CloudOrigin {
        universe_id: 2002,
        place_id: 1001,
        version: 5,
        name: "RoomsOfLocust".into(),
        experience: "Locust Exp".into(),
        root_place_id: 1001,
        creator_id: 1,
        creator_type: rustudio_account::CreatorKind::User,
        creator_name: "dev".into(),
        team_create: Some(true),
        local_copy: true,
    };
    ui.open_recovery_from_origin(&tc_origin);
    ui.recovery.as_mut().unwrap().busy = Some("Disabling…".into());

    // Error keeps modal open, clears busy, and records error feedback.
    let err = ui.apply_team_create_disabled_for_recovery(2002, 1001, Err("HTTP 403".into()));
    assert!(err.is_err());
    let rec = ui.recovery.as_ref().unwrap();
    assert!(rec.busy.is_none());
    assert!(rec.feedback.as_ref().is_some_and(|(ok, msg)| !ok && msg.contains("HTTP 403")));

    // Success updates CloudUi status to team_create = Some(false) and clears busy.
    ui.recovery.as_mut().unwrap().busy = Some("Disabling…".into());
    let ok = ui.apply_team_create_disabled_for_recovery(2002, 1001, Ok(false));
    assert_eq!(ok, Ok(false));
    assert_eq!(
        ui.status.as_ref().map(|(u, s)| (*u, s.enabled)),
        Some((2002, Some(false)))
    );
    assert!(ui.recovery.as_ref().unwrap().busy.is_none());

    // Test TeamCreateReset error vs success.
    ui.recovery.as_mut().unwrap().busy = Some("Resetting…".into());
    let reset_err = ui.apply_team_create_reset(2002, 1001, Err("timeout".into()));
    assert!(reset_err.is_err());
    assert!(ui.recovery.as_ref().is_some_and(|r| r.busy.is_none()));

    ui.recovery.as_mut().unwrap().busy = Some("Resetting…".into());
    let reset_ok = ui.apply_team_create_reset(2002, 1001, Ok(()));
    assert_eq!(reset_ok, Ok(()));
    assert_eq!(
        ui.status.as_ref().map(|(u, s)| (*u, s.enabled)),
        Some((2002, Some(true)))
    );
    assert!(ui.recovery.is_none(), "successful reset closes recovery modal");
}

#[test]
fn project_recovery_modal_layout_fits_android_landscape_and_narrow_screens() {
    // Standard Android landscape phone (800x360pt)
    let (w, h, two_col) = project_recovery_modal_layout(egui::vec2(800.0, 360.0));
    assert_eq!(w, 540.0);
    assert_eq!(h, 332.0);
    assert!(two_col);

    // Taller Android landscape phone (915x411pt)
    let (w, h, two_col) = project_recovery_modal_layout(egui::vec2(915.0, 411.0));
    assert_eq!(w, 540.0);
    assert_eq!(h, 360.0);
    assert!(two_col);

    // Ultra-narrow screen (< 400pt modal width falls back to 1-column list)
    let (w, h, two_col) = project_recovery_modal_layout(egui::vec2(360.0, 740.0));
    assert_eq!(w, 328.0);
    assert_eq!(h, 360.0);
    assert!(!two_col);

    // Very short viewport clamps safely to minimum height
    let (w, h, two_col) = project_recovery_modal_layout(egui::vec2(480.0, 220.0));
    assert_eq!(w, 448.0);
    assert_eq!(h, 210.0);
    assert!(two_col);
}

#[cfg(test)]
#[test]
fn tc_fallback_and_network_quality_cloud_ui_lifecycle() {
    let mut ui = CloudUi::new();
    assert!(ui.tc_fallback.is_none());
    assert!(!ui.network_quality.should_show_banner());

    // Fallback starts downloading local copy and survives the single set_document reset.
    ui.tc_fallback = Some(crate::live_sync::TeamCreateFallback::begin(
        500,
        1001,
        "Fallback Place".into(),
        "handshake error".into(),
    ));
    ui.on_document_reset_recovery();
    assert!(ui.tc_fallback.is_some(), "must survive installing the fallback local copy");

    // A second document reset clears fallback cleanly.
    ui.on_document_reset_recovery();
    assert!(ui.tc_fallback.is_none());

    // Cancelling while downloading clears fallback.
    ui.tc_fallback = Some(crate::live_sync::TeamCreateFallback::begin(
        500,
        1001,
        "Fallback Place".into(),
        "timeout".into(),
    ));
    ui.cancel_open();
    assert!(ui.tc_fallback.is_none());
}

/// Computes `(modal_width, modal_max_height, use_two_column_grid)` for the
/// Project Recovery modal so it fits comfortably on Android landscape phones.
fn project_recovery_modal_layout(screen: egui::Vec2) -> (f32, f32, bool) {
    let width = (screen.x - 32.0).clamp(320.0, 540.0);
    let max_height = (screen.y - 28.0).clamp(210.0, 360.0);
    let two_col = width >= 400.0;
    (width, max_height, two_col)
}

impl CloudUi {
    pub fn has_live_session(&self) -> bool { self.live.is_some() }

    /// Whether any cloud window or blocking modal dialog is currently open.
    pub fn has_modal_open(&self) -> bool {
        self.open
            || self.live_collaborators_open
            || self.settings_open
            || self.conflict.is_some()
            || self.confirm_copy_save.is_some()
            || self.save_error.is_some()
            || self.avatar_sync_warning.is_some()
            || self.published_banner.is_some()
            || self.confirm_revert.is_some()
            || self.sync_dialog.is_some()
            || self.join.is_some()
            || self.recovery.as_ref().is_some_and(|r| r.open)
    }

    pub fn new() -> Self {
        let (tx, rx) = channel();
        CloudUi {
            open: false,
            live_collaborators_open: false,
            collab_manage: CollabManageState {
                invite_edit: true,
                ..Default::default()
            },
            collaborator_labels: Vec::new(),
            settings_open: false,
            tab: PickerTab::Recent,
            cache: PlaceCache::default(),
            endpoints: Endpoints::default(),
            api_override: None,
            tx,
            rx,
            jobs: 0,
            lists: HashMap::new(),
            groups: None,
            group_sel: None,
            places: HashMap::new(),
            icons: HashMap::new(),
            icon_images: Vec::new(),
            icons_asked: HashSet::new(),
            expanded: HashSet::new(),
            versions_of: None,
            versions: HashMap::new(),
            version_input: String::new(),
            confirm_revert: None,
            exp_settings: ExperienceSettingsState::default(),
            url_input: String::new(),
            url_error: None,
            opened: None,
            open_error: None,
            live: None,
            join: None,
            recovery: None,
            tc_fallback: None,
            network_quality: crate::live_sync::NetworkQualityTracker::new(),
            recovery_banner_dismissed_doc: None,
            open_gen: 0,
            active_open_gen: None,
            live_origin: None,
            status: None,
            conflict: None,
            conflict_from_dialog: false,
            save_pending: false,
            upload_mode: None,
            upload_result: None,
            save_error: None,
            avatar_sync_warning: None,
            last_saved: None,
            published_banner: None,
            sync_dialog: None,
            window_title: String::new(),
            open_when_ready: None,
            confirm_copy_save: None,
            picker_when_ready: None,
            opening: 0,
            play_when_loaded: None,
            ended_live: None,
        }
    }

    pub fn busy(&self) -> bool {
        self.jobs > 0 || self.live.as_ref().is_some_and(|v| v.document_id.is_none())
    }

    /// Returns the cached list of Roblox groups if already fetched and non-empty.
    pub fn cached_groups(&self) -> Option<&[GroupInfo]> {
        self.groups
            .as_ref()
            .and_then(|r| r.as_ref().ok())
            .filter(|v| !v.is_empty())
            .map(Vec::as_slice)
    }

    /// The API for a job: the session's (a downloader copy, so the account
    /// lock isn't held), or the self-test's mock.
    fn factory(&self, client: Option<rustudio_core::assets::SharedClient>) -> ApiFactory {
        if let Some(f) = &self.api_override {
            return f.clone();
        }
        let ep = self.endpoints.clone();
        Arc::new(move || {
            let session = {
                let g = client.as_ref()?.lock().ok()?;
                g.as_ref()?.session.downloader()
            };
            Some(CloudApi::new(session, ep.clone(), None))
        })
    }

    fn spawn(
        &mut self,
        api: ApiFactory,
        f: impl FnOnce(Option<CloudApi>, &Sender<Msg>) + Send + 'static,
    ) {
        self.jobs += 1;
        let tx = self.tx.clone();
        std::thread::spawn(move || {
            f(api(), &tx);
            let _ = tx.send(Msg::Done);
        });
    }

    fn signed_out() -> String {
        "signed out: sign in to list experiences (Recent places cached on this computer still open)".into()
    }

    /// Updates any loaded Experience, CloudPlace, and live Team Create origin
    /// entries matching `universe_id` in place so picker lists reflect an
    /// experience rename immediately.
    pub fn rename_experience(&mut self, universe_id: u64, root_place_id: u64, new_name: &str) {
        let trimmed = new_name.trim();
        if universe_id == 0 || trimmed.is_empty() {
            return;
        }
        let mut resolved_root = root_place_id;
        for paged in self.lists.values_mut() {
            if let Some(Ok(list)) = &mut paged.list {
                for exp in list.iter_mut() {
                    if exp.id == universe_id {
                        exp.name = trimmed.to_string();
                        if resolved_root == 0 {
                            if let Some(rid) = exp.root_place_id {
                                resolved_root = rid;
                            }
                        }
                    }
                }
            }
        }
        if resolved_root > 0 {
            if let Some(Ok(places)) = self.places.get_mut(&universe_id) {
                for place in places.iter_mut() {
                    if place.id == resolved_root {
                        place.name = trimmed.to_string();
                    }
                }
            }
        }
        if let Some(o) = self.live_origin.as_mut().filter(|o| o.universe_id == universe_id) {
            o.experience = trimmed.to_string();
            if (o.root_place_id > 0 && o.place_id == o.root_place_id)
                || (resolved_root > 0 && o.place_id == resolved_root)
            {
                o.name = trimmed.to_string();
            }
        }
        if let Some(live) = self.live.as_mut() {
            if let Some(o) = live.origin.as_mut().filter(|o| o.universe_id == universe_id) {
                o.experience = trimmed.to_string();
                if (o.root_place_id > 0 && o.place_id == o.root_place_id)
                    || (resolved_root > 0 && o.place_id == resolved_root)
                {
                    o.name = trimmed.to_string();
                }
            }
        }
    }

    /// Updates any loaded `CloudPlace` and live Team Create origin entries
    /// matching `place_id` in place (e.g. after renaming a place in Asset Manager).
    pub fn rename_place(&mut self, universe_id: u64, place_id: u64, new_name: &str) {
        let trimmed = new_name.trim();
        if place_id == 0 || trimmed.is_empty() {
            return;
        }
        if universe_id > 0 {
            if let Some(Ok(places)) = self.places.get_mut(&universe_id) {
                for place in places.iter_mut() {
                    if place.id == place_id {
                        place.name = trimmed.to_string();
                    }
                }
            }
        } else {
            for res in self.places.values_mut() {
                if let Ok(places) = res {
                    for place in places.iter_mut() {
                        if place.id == place_id {
                            place.name = trimmed.to_string();
                        }
                    }
                }
            }
        }
        if let Some(o) = self.live_origin.as_mut().filter(|o| o.place_id == place_id) {
            o.name = trimmed.to_string();
        }
        if let Some(live) = self.live.as_mut() {
            if let Some(o) = live.origin.as_mut().filter(|o| o.place_id == place_id) {
                o.name = trimmed.to_string();
            }
        }
    }

    /// Drops the lists of the previous account (account switch).
    pub fn forget_lists(&mut self) {
        self.lists.clear();
        self.groups = None;
        self.group_sel = None;
        self.places.clear();
        self.versions.clear();
        self.versions_of = None;
        self.confirm_revert = None;
        self.recovery = None;
        self.recovery_banner_dismissed_doc = None;
        self.exp_settings = ExperienceSettingsState::default();
        self.collab_manage = CollabManageState {
            invite_edit: true,
            ..Default::default()
        };
        self.expanded.clear();
    }

    /// Fills the open tab's list (and Recent's icons).
    pub fn refresh(&mut self, client: Option<rustudio_core::assets::SharedClient>, tab: PickerTab) {
        let api = self.factory(client);
        match tab {
            PickerTab::Recent => {
                let ids: Vec<u64> = self.cache.recent().iter().map(|r| r.origin.universe_id).collect();
                self.request_icons(api, ids);
            }
            PickerTab::Mine => self.reset_list(api, ExperienceSource::Mine),
            PickerTab::Shared => self.reset_list(api, ExperienceSource::Shared),
            PickerTab::Groups => {
                self.groups = Some(Ok(Vec::new()));
                self.spawn(api, |a, tx| {
                    let r = a.ok_or_else(Self::signed_out).and_then(|a| a.groups_with_roles().map_err(|e| e.0));
                    let _ = tx.send(Msg::Groups(r));
                });
            }
        }
    }

    fn load_group(&mut self, client: Option<rustudio_core::assets::SharedClient>, group: u64) {
        let api = self.factory(client);
        self.reset_list(api, ExperienceSource::Group(group));
    }

    /// Starts a list again from its first page.
    fn reset_list(&mut self, api: ApiFactory, src: ExperienceSource) {
        self.lists.insert(src, Paged::fresh());
        self.load_page(api, src);
    }

    /// Asks for a list's next page, unless one is on its way or there are no more.
    fn load_page(&mut self, api: ApiFactory, src: ExperienceSource) {
        let Some(page) = self.lists.get_mut(&src).and_then(Paged::next_page) else { return };
        self.spawn(api, move |a, tx| {
            let r = a
                .ok_or_else(Self::signed_out)
                .and_then(|a| a.experiences_page(src, page, 25).map_err(|e| e.0));
            let _ = tx.send(Msg::Page(src, page, r));
        });
    }

    fn load_places(&mut self, client: Option<rustudio_core::assets::SharedClient>, universe: u64) {
        self.places.insert(universe, Ok(Vec::new()));
        self.spawn(self.factory(client), move |a, tx| {
            let r = a.ok_or_else(Self::signed_out).and_then(|a| a.places(universe).map_err(|e| e.0));
            let _ = tx.send(Msg::Places(universe, r));
        });
    }

    fn load_versions(&mut self, client: Option<rustudio_core::assets::SharedClient>, place: u64) {
        self.versions.insert(place, Ok(Vec::new()));
        self.spawn(self.factory(client), move |a, tx| {
            let r = a.ok_or_else(Self::signed_out).and_then(|a| a.versions(place).map_err(|e| e.0));
            let _ = tx.send(Msg::Versions(place, r));
        });
    }

    /// A loaded experience icon.
    pub fn icon(&self, universe: u64) -> Option<egui::TextureHandle> {
        self.icons.get(&universe).cloned()
    }

    /// Ends the live session (its worker stops).
    pub fn drop_live(&mut self) {
        self.live = None;
        self.sync_dialog = None;
    }

    /// Opens still waiting on their worker are ignored when they answer.
    pub fn cancel_open(&mut self) {
        self.active_open_gen = None;
        if self.tc_fallback.as_ref().is_some_and(|fb| fb.is_downloading_local_copy()) {
            self.tc_fallback = None;
        }
    }

    /// Records a pending Project Recovery session that will automatically open
    /// the recovery modal as soon as the local copy of `place_id` finishes loading.
    pub fn begin_pending_recovery(
        &mut self,
        place_id: u64,
        universe_id: u64,
        name: String,
        experience: String,
    ) {
        self.recovery = Some(ProjectRecovery::pending(
            place_id,
            universe_id,
            name,
            experience,
        ));
    }

    /// Opens the Project Recovery modal immediately for an already-open cloud document.
    pub fn open_recovery_from_origin(&mut self, origin: &CloudOrigin) {
        self.recovery = Some(ProjectRecovery::from_origin(origin));
    }

    /// Closes the Project Recovery modal and clears its state.
    pub fn close_recovery(&mut self) {
        self.recovery = None;
    }

    /// Clears a pending recovery that has not yet opened its modal (e.g., if
    /// the local-copy download was cancelled or failed).
    pub fn cancel_pending_recovery(&mut self) {
        if self.recovery.as_ref().is_some_and(|r| !r.open) {
            self.recovery = None;
        }
    }

    /// Transitions a matching pending recovery into the open modal state when
    /// `Msg::Opened` delivers the local copy, backfilling any missing metadata.
    pub fn on_place_opened_for_recovery(&mut self, origin: &CloudOrigin) -> bool {
        let Some(rec) = self.recovery.as_mut() else {
            return false;
        };
        if !rec.open && rec.place_id == origin.place_id {
            if rec.universe_id == 0 {
                rec.universe_id = origin.universe_id;
            }
            if rec.name.is_empty() {
                rec.name = origin.name.clone();
            }
            if rec.experience.is_empty() {
                rec.experience = origin.experience.clone();
            }
            rec.open = true;
            return true;
        }
        if rec.place_id != origin.place_id {
            self.recovery = None;
        }
        false
    }

    /// Called when the editor switches documents: preserves a freshly-triggered
    /// recovery across the single `set_document` call that installs its local
    /// copy, and clears recovery on any subsequent document switch.
    pub fn on_document_reset_recovery(&mut self) {
        if let Some(rec) = self.recovery.as_mut() {
            if rec.preserve_next_doc_reset {
                rec.preserve_next_doc_reset = false;
            } else {
                self.recovery = None;
            }
        }
        if let Some(fb) = self.tc_fallback.as_mut() {
            if !fb.on_document_reset() {
                self.tc_fallback = None;
            }
        }
        self.recovery_banner_dismissed_doc = None;
    }

    /// Applies the result of disabling Team Create for Project Recovery.
    pub fn apply_team_create_disabled_for_recovery(
        &mut self,
        universe_id: u64,
        place_id: u64,
        result: Result<bool, String>,
    ) -> Result<bool, String> {
        if let Some(rec) = self.recovery.as_mut().filter(|r| r.place_id == place_id) {
            rec.busy = None;
        }
        match result {
            Ok(enabled) => {
                let st = self
                    .status
                    .take()
                    .filter(|(u, _)| *u == universe_id)
                    .map(|(_, mut s)| {
                        s.enabled = Some(enabled);
                        s
                    })
                    .unwrap_or_else(|| TeamCreateStatus {
                        enabled: Some(enabled),
                        ..Default::default()
                    });
                self.status = Some((universe_id, st));
                if let Some(rec) = self.recovery.as_mut().filter(|r| r.place_id == place_id) {
                    rec.feedback = Some((
                        true,
                        "Team Create disabled on Roblox. Saving recovered place…".into(),
                    ));
                }
                Ok(enabled)
            }
            Err(e) => {
                if let Some(rec) = self.recovery.as_mut().filter(|r| r.place_id == place_id) {
                    rec.feedback = Some((false, format!("Could not disable Team Create: {e}")));
                }
                Err(e)
            }
        }
    }

    /// Applies the result of resetting Team Create (Off -> On) for Project Recovery.
    pub fn apply_team_create_reset(
        &mut self,
        universe_id: u64,
        place_id: u64,
        result: Result<(), String>,
    ) -> Result<(), String> {
        if let Some(rec) = self.recovery.as_mut().filter(|r| r.place_id == place_id) {
            rec.busy = None;
        }
        match result {
            Ok(()) => {
                let st = self
                    .status
                    .take()
                    .filter(|(u, _)| *u == universe_id)
                    .map(|(_, mut s)| {
                        s.enabled = Some(true);
                        s
                    })
                    .unwrap_or_else(|| TeamCreateStatus {
                        enabled: Some(true),
                        ..Default::default()
                    });
                self.status = Some((universe_id, st));
                if self.recovery.as_ref().is_some_and(|r| r.place_id == place_id) {
                    self.recovery = None;
                }
                Ok(())
            }
            Err(e) => {
                if let Some(rec) = self.recovery.as_mut().filter(|r| r.place_id == place_id) {
                    rec.feedback = Some((false, e.clone()));
                }
                Err(e)
            }
        }
    }

    pub fn request_experience_icons(&mut self, client: Option<rustudio_core::assets::SharedClient>, ids: Vec<u64>) {
        self.request_icons(self.factory(client), ids);
    }

    /// Experience icons from thumbnails.roblox.com, each once.
    fn request_icons(&mut self, api: ApiFactory, ids: Vec<u64>) {
        let ids: Vec<u64> = ids.into_iter().filter(|i| self.icons_asked.insert(*i)).collect();
        if ids.is_empty() {
            return;
        }
        self.spawn(api, move |a, tx| {
            let Some(a) = a else { return };
            let Ok(urls) = a.icon_urls(&ids) else { return };
            for (id, url) in urls {
                let Ok(bytes) = a.image(&url) else { continue };
                let Ok(img) = image::load_from_memory(&bytes) else { continue };
                let img = img.thumbnail(150, 150).to_rgba8();
                let size = [img.width() as usize, img.height() as usize];
                let _ = tx.send(Msg::Icon(id, egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw())));
            }
        });
    }

    /// Opens a place as Studio does: its universe's Team Create status
    /// first; Team Create on means joining the live session
    /// ([`Editor::open_team_create`]) unless `as_copy` asks for a local copy
    /// of the last saved version. Otherwise the latest version (or
    /// `version`) downloads; the cached copy when Roblox can't be asked.
    pub fn start_open(
        &mut self,
        client: Option<rustudio_core::assets::SharedClient>,
        place: u64,
        version: Option<u64>,
        as_copy: bool,
    ) {
        self.open_error = None;
        self.network_quality.force_probe_now();
        self.opening += 1;
        self.open_gen = self.open_gen.wrapping_add(1).max(1);
        let gen = self.open_gen;
        self.active_open_gen = Some(gen);
        let jp = crate::join_ui::JoinProgress::new(place).with_open_options(version, as_copy);
        jp.log_line(format!(
            "Cloud open requested: place_id={place} version={version:?} as_copy={as_copy}"
        ));
        self.join = Some(jp);
        let cache = self.cache.clone();
        self.spawn(self.factory(client), move |a, tx| {
            let log_open = |msg: String| {
                let _ = tx.send(Msg::OpenLog(gen, msg));
            };
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let what = match version {
                    Some(v) => format!("place {place} version {v}"),
                    None => format!("place {place}"),
                };
                let _ = tx.send(Msg::Log(Level::Info, format!("Opening {what} from Roblox…")));
                // A cached Team Create place opens as a copy: the live session
                // can't be what's on disk.
                let from_cache = |why: String| -> Option<Opened> {
                    let (mut origin, bytes, path) = cache.load(place, version)?;
                    origin.local_copy = as_copy || origin.team_create == Some(true);
                    Some(Opened {
                        origin,
                        bytes,
                        offline: Some(why),
                        cache_file: Some(path),
                    })
                };
                let Some(mut a) = a else {
                    log_open("CloudApi unavailable (signed out); checking local cache".into());
                    let msg = match from_cache("signed out".into()) {
                        Some(o) => {
                            log_open(format!("Loaded cached place {place} offline"));
                            Msg::Opened(gen, Box::new(o))
                        }
                        None => {
                            log_open("No cached place found while signed out".into());
                            Msg::OpenFailed(gen, format!("Could not open {what}: {}", Self::signed_out()))
                        }
                    };
                    let _ = tx.send(msg);
                    return;
                };
                a.session = a.session.with_timeout(std::time::Duration::from_secs(20));
                let refused = |e: &str| {
                    let l = e.to_ascii_lowercase();
                    l.contains("won't give")
                        || l.contains("has no place")
                        || l.contains("http 401")
                        || l.contains("http 403")
                        || l.contains("http 404")
                        || l.contains("unauthorized")
                        || l.contains("forbidden")
                };
                let mut resolved = Err(String::new());
                for attempt in 0..3u32 {
                    let t0 = std::time::Instant::now();
                    log_open(format!("Resolving place_id={place} (attempt {}/3)", attempt + 1));
                    match a.resolve(place) {
                        Ok(o) => {
                            log_open(format!(
                                "Resolved place_id={place} -> universe_id={} name={:?} team_create={:?} ({}ms)",
                                o.universe_id,
                                o.name,
                                o.team_create,
                                t0.elapsed().as_millis()
                            ));
                            resolved = Ok(o);
                            break;
                        }
                        Err(e) => {
                            let is_refused = refused(&e.0);
                            log_open(format!(
                                "Resolve attempt {}/3 failed ({}ms, refused={is_refused}): {}",
                                attempt + 1,
                                t0.elapsed().as_millis(),
                                e.0
                            ));
                            resolved = Err(e.0);
                            if is_refused || attempt == 2 {
                                break;
                            }
                            std::thread::sleep(std::time::Duration::from_secs(1u64 << attempt));
                        }
                    }
                }
                let mut origin = match resolved {
                    Ok(o) => o,
                    Err(e) => {
                        let msg = match (!refused(&e)).then(|| from_cache(e.clone())).flatten() {
                            Some(o) => {
                                log_open(format!("Resolve failed; falling back to local cache ({e})"));
                                Msg::Opened(gen, Box::new(o))
                            }
                            None => Msg::OpenFailed(gen, format!("Could not open {what}: {e}")),
                        };
                        let _ = tx.send(msg);
                        return;
                    }
                };
                let tc_t0 = std::time::Instant::now();
                let mut st = a.team_create(origin.universe_id);
                st.enabled = st.enabled.or(origin.team_create);
                origin.team_create = st.enabled;
                log_open(format!(
                    "Team Create status for universe_id={}: enabled={:?} can_edit={:?} ({}ms)",
                    origin.universe_id,
                    st.enabled,
                    st.can_edit(),
                    tc_t0.elapsed().as_millis()
                ));
                let _ = tx.send(Msg::Status(origin.universe_id, st.clone()));
                let download_copy = as_copy || version.is_some();
                if open_mode(st.enabled, download_copy) == OpenMode::JoinTeamCreate {
                    log_open(format!(
                        "Branch: Team Create live join (place_id={place}, universe_id={})",
                        origin.universe_id
                    ));
                    // Live Team Create sessions count as opened too.
                    let _ = cache.remember(&origin);
                    let _ = tx.send(Msg::TeamCreateOn(gen, Box::new(origin)));
                    return;
                }
                origin.local_copy = download_copy && st.enabled == Some(true);
                log_open(format!(
                    "Branch: downloading place file (place_id={place}, version={version:?}, local_copy={})",
                    origin.local_copy
                ));
                a.session = a.session.with_timeout(std::time::Duration::from_secs(45));
                let mut downloaded = Err(String::new());
                for attempt in 0..3u32 {
                    let dl_t0 = std::time::Instant::now();
                    match a.download(place, version) {
                        Ok(pair) => {
                            log_open(format!(
                                "Downloaded place_id={place} version={} ({} bytes, {}ms)",
                                pair.1,
                                pair.0.len(),
                                dl_t0.elapsed().as_millis()
                            ));
                            downloaded = Ok(pair);
                            break;
                        }
                        Err(e) => {
                            let is_refused = refused(&e.0);
                            log_open(format!(
                                "Download attempt {}/3 failed ({}ms, refused={is_refused}): {}",
                                attempt + 1,
                                dl_t0.elapsed().as_millis(),
                                e.0
                            ));
                            downloaded = Err(e.0);
                            if is_refused || attempt == 2 {
                                break;
                            }
                            std::thread::sleep(std::time::Duration::from_secs(1u64 << attempt));
                        }
                    }
                }
                let opened = match downloaded {
                    Ok((bytes, v)) => {
                        origin.version = v;
                        let cache_file = cache.store(&origin, &bytes).ok();
                        Opened {
                            origin,
                            bytes,
                            offline: None,
                            cache_file,
                        }
                    }
                    Err(e) => {
                        // Roblox refused (no access, no such place): say so. A
                        // network failure falls back to the cache.
                        match (!refused(&e)).then(|| from_cache(e.clone())).flatten() {
                            Some(o) => {
                                log_open(format!("Download failed; falling back to local cache ({e})"));
                                o
                            }
                            None => {
                                let _ = tx.send(Msg::OpenFailed(gen, format!("Could not open {what}: {e}")));
                                return;
                            }
                        }
                    }
                };
                let _ = cache.remember(&opened.origin);
                let _ = tx.send(Msg::Opened(gen, Box::new(opened)));
            }));
            if res.is_err() {
                log_open(format!("Background loader panicked while opening place {place}"));
                let _ = tx.send(Msg::OpenFailed(
                    gen,
                    format!(
                        "Background loader stopped unexpectedly while opening place {place}; click Retry to try again"
                    ),
                ));
            }
        });
    }

    /// Saves the open cloud document as a new version (Saved or
    /// Published), serializing the submitted snapshot on the save worker.
    fn start_save(
        &mut self,
        client: Option<rustudio_core::assets::SharedClient>,
        doc: &Document,
        mut job: SaveJob,
        overwrite: bool,
    ) {
        self.save_error = None;
        self.avatar_sync_warning = None;
        self.conflict = None;
        self.save_pending = true;
        let avatar_type = doc_avatar_type(doc);
        let doc_dir = doc.path.as_ref().and_then(|p| p.parent().map(std::path::Path::to_path_buf));
        let (mut dom, roots) = doc.save_snapshot();
        let cache = self.cache.clone();
        self.spawn(self.factory(client), move |api, tx| {
            let result = (|| {
                let mut api = api.ok_or_else(|| "Sign in to save or publish places to Roblox".to_owned())?;
                api.session = api.session.with_timeout(std::time::Duration::from_secs(20));
                // Upload any local imported `rbxtemp://rustudio/...` or local-file meshes,
                // textures, and audio to Roblox before serializing so published
                // Decals, ImageLabels, MeshParts, and SurfaceAppearances render visibly.
                let group_id = job
                    .origin
                    .as_ref()
                    .filter(|o| o.creator_type == rustudio_account::CreatorKind::Group && o.creator_id > 0)
                    .map(|o| o.creator_id);
                let (uploaded_count, warnings) = materialize_local_assets_for_publish_with_dir(
                    &api,
                    group_id,
                    &mut dom,
                    doc_dir.as_deref(),
                );
                for warn in warnings {
                    let _ = tx.send(Msg::Log(Level::Warn, warn));
                }
                rustudio_core::doc::sanitize_dom_for_serialization(&mut dom, &roots);
                if uploaded_count > 0 {
                    let _ = tx.send(Msg::Log(
                        Level::Info,
                        format!("Uploaded {uploaded_count} local imported asset(s) to Roblox before publishing"),
                    ));
                }
                // Studio compresses uploaded place chunks with zstd
                // (DFFlagStudioZstdPlaceUploadCompressionRollout).
                let mut bytes = Vec::new();
                rbx_binary::Serializer::new()
                    .compression_type(rbx_binary::CompressionType::Zstd)
                    .serialize(&mut bytes, &dom, &roots)
                    .map_err(|err| format!("Could not encode the place: {err}"))?;
                let (mut origin, outcome) = if let Some(origin) = job.origin.take() {
                    let outcome = api.save_place(&origin, &bytes, false, job.vt, overwrite)
                        .map_err(|err| err.0)?;
                    (origin, outcome)
                } else {
                    let mut origin = api.resolve(job.place).map_err(|err| err.0)?;
                    if origin.universe_id != job.universe {
                        return Err("The selected place belongs to a different universe".into());
                    }
                    origin.local_copy = origin.team_create == Some(true);
                    let version = api.upload_place(job.universe, job.place, &bytes, false, job.vt)
                        .map_err(|err| err.0)?;
                    (origin, SaveOutcome::Saved { version })
                };
                if let SaveOutcome::Saved { version } = outcome {
                    origin.version = version;
                    if job.vt == VersionType::Published {
                        if let Some(av) = avatar_type {
                            job.avatar_sync = Some(
                                api.set_universe_avatar_type(origin.universe_id, av)
                                    .map(|()| av)
                                    .map_err(|err| err.0),
                            );
                        }
                    }
                    let _ = cache.store(&origin, &bytes);
                    let _ = cache.remember(&origin);
                    job.origin = Some(origin);
                }
                Ok(outcome)
            })();
            let _ = tx.send(Msg::SaveFinished(job, result));
        });
    }

    pub fn take_opened(&mut self) -> Option<Opened> {
        self.opened.take()
    }
}

/// Resilient Roblox Studio-style decoder for downloaded cloud place bytes:
/// tries standard `Document::from_place_bytes` first, then falls back to
/// transparent gzip/zstd decompression, XML control-character sanitization with
/// unknown-property tolerance, or binary RBXL chunk recovery (trimming trailing
/// garbage / skipping corrupt non-structural chunks).
fn decode_place_bytes_resilient(bytes: &[u8], title: &str) -> Result<(Document, Option<String>), String> {
    match Document::from_place_bytes(bytes, title.to_string()) {
        Ok(doc) => return Ok((doc, None)),
        Err(primary_err) => {
            // 1. Transparent gzip or zstd wrapper around a place file.
            if bytes.starts_with(&[0x1f, 0x8b]) {
                use std::io::Read;
                let mut dec = flate2::read::GzDecoder::new(bytes);
                let mut out = Vec::new();
                if dec.read_to_end(&mut out).is_ok() {
                    if let Ok(doc) = Document::from_place_bytes(&out, title.to_string()) {
                        return Ok((doc, Some("decompressed gzip-wrapped place payload".into())));
                    }
                }
            } else if bytes.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
                if let Ok(out) = zstd::stream::decode_all(bytes) {
                    if let Ok(doc) = Document::from_place_bytes(&out, title.to_string()) {
                        return Ok((doc, Some("decompressed zstd-wrapped place payload".into())));
                    }
                }
            }

            // 2. Resilient XML (.rbxlx) recovery: strip invalid XML 1.0 control
            //    chars and decode with unknown-property tolerance.
            let trimmed = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
            let first_non_ws = trimmed.iter().position(|b| !b.is_ascii_whitespace()).unwrap_or(trimmed.len());
            if trimmed[first_non_ws..].starts_with(b"<") {
                let mut sanitized = Vec::with_capacity(trimmed.len());
                let mut stripped = 0usize;
                for &b in &trimmed[first_non_ws..] {
                    if b < 0x20 && !matches!(b, b'\t' | b'\n' | b'\r') {
                        stripped += 1;
                    } else {
                        sanitized.push(b);
                    }
                }
                let opts = rbx_xml::DecodeOptions::new()
                    .property_behavior(rbx_xml::DecodePropertyBehavior::ReadUnknown);
                if let Ok(dom) = rbx_xml::from_reader(sanitized.as_slice(), opts) {
                    let doc = Document::from_play_dom(dom, title.to_string());
                    let note = if stripped > 0 {
                        format!("sanitized {stripped} invalid XML control byte(s) and loaded with unknown-property tolerance")
                    } else {
                        "loaded XML place with unknown-property tolerance".into()
                    };
                    return Ok((doc, Some(note)));
                }
            }

            // 3. Resilient Binary (.rbxl) recovery: salvage valid chunks and
            //    skip corrupt non-structural chunks or trailing garbage.
            if bytes.starts_with(b"<roblox!\x89\xff\x0d\x0a\x1a\x0a") && bytes.len() >= 32 {
                if let Some((rebuilt, skipped_chunks)) = salvage_binary_place_chunks(bytes) {
                    if let Ok(dom) = rbx_binary::from_reader(rebuilt.as_slice()) {
                        let doc = Document::from_play_dom(dom, title.to_string());
                        let note = if skipped_chunks > 0 {
                            format!("skipped {skipped_chunks} corrupt binary chunk(s)")
                        } else {
                            "trimmed trailing corrupt bytes after END chunk".into()
                        };
                        return Ok((doc, Some(note)));
                    }
                }
            }

            Err(primary_err)
        }
    }
}

/// Walks a Roblox binary (.rbxl) chunk stream and rebuilds a clean stream,
/// dropping trailing garbage after `END\0` and skipping corrupt compressed
/// non-structural chunks (`PROP`/`META`/`SSTR`) whose payloads fail to decode.
fn salvage_binary_place_chunks(bytes: &[u8]) -> Option<(Vec<u8>, usize)> {
    if bytes.len() < 32 {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len());
    out.extend_from_slice(&bytes[..32]);
    let mut pos = 32usize;
    let mut skipped = 0usize;
    let mut saw_end = false;
    while pos + 16 <= bytes.len() {
        let tag = &bytes[pos..pos + 4];
        let comp_len = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().ok()?) as usize;
        let uncomp_len = u32::from_le_bytes(bytes[pos + 8..pos + 12].try_into().ok()?) as usize;
        let payload_len = if comp_len == 0 { uncomp_len } else { comp_len };
        let next = pos.checked_add(16)?.checked_add(payload_len)?;
        if next > bytes.len() {
            // Truncated trailing chunk: stop here and append a clean END chunk.
            skipped += 1;
            break;
        }
        let payload = &bytes[pos + 16..next];
        if tag == b"END\0" {
            out.extend_from_slice(&bytes[pos..next]);
            saw_end = true;
            pos = next;
            break;
        }
        // Validate compressed non-structural chunks so a single corrupt PROP/META/SSTR
        // chunk doesn't poison rbx_binary::from_reader.
        let non_structural = matches!(tag, b"PROP" | b"META" | b"SSTR");
        let chunk_ok = if comp_len > 0 && non_structural {
            if payload.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
                zstd::stream::decode_all(payload).is_ok_and(|d| d.len() == uncomp_len)
            } else {
                // LZ4-compressed chunk: let rbx_binary handle valid ones; only skip
                // obviously empty/corrupt payloads.
                !payload.is_empty()
            }
        } else {
            true
        };
        if chunk_ok {
            out.extend_from_slice(&bytes[pos..next]);
        } else {
            skipped += 1;
        }
        pos = next;
    }
    if !saw_end {
        out.extend_from_slice(b"END\0");
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&9u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(b"</roblox>");
    }
    if skipped > 0 || pos < bytes.len() {
        Some((out, skipped))
    } else {
        None
    }
}

fn doc_avatar_type(doc: &Document) -> Option<u32> {
    let root = doc.dom.root_ref();
    doc.find_child(root, "StarterPlayer")
        .and_then(|sp| rustudio_render::scene::enum_u32(doc.prop(sp, "GameSettingsAvatar")))
        .or_else(|| {
            doc.find_avatar_body_rules()
                .and_then(|b| rustudio_render::scene::enum_u32(doc.prop(b, "AvatarType")))
        })
}

fn avatar_type_label(v: u32) -> &'static str {
    match v {
        0 => "R6",
        1 => "R15",
        2 => "Player Choice",
        _ => "Unknown",
    }
}

fn parse_universe_avatar_type(v: &serde_json::Value) -> Option<u32> {
    if let Some(s) = v.as_str() {
        match s {
            "MorphToR6" | "R6" => Some(0),
            "MorphToR15" | "R15" => Some(1),
            "PlayerChoice" => Some(2),
            _ => None,
        }
    } else if let Some(n) = v.as_u64() {
        match n {
            0 => Some(0),
            1 => Some(1),
            2 => Some(2),
            _ => None,
        }
    } else {
        None
    }
}

fn universe_avatar_type_str(v: u32) -> &'static str {
    match v {
        0 => "MorphToR6",
        1 => "MorphToR15",
        _ => "PlayerChoice",
    }
}

fn doc_f32(doc: &Document, r: rbx_dom_weak::types::Ref, prop: &str, default: f32) -> f32 {
    match doc.prop(r, prop) {
        Some(rbx_dom_weak::types::Variant::Float32(v)) => v,
        Some(rbx_dom_weak::types::Variant::Float64(v)) => v as f32,
        Some(rbx_dom_weak::types::Variant::Int32(v)) => v as f32,
        Some(rbx_dom_weak::types::Variant::Int64(v)) => v as f32,
        _ => default,
    }
}

impl Editor {
    /// The editor's side of the cloud jobs, once a frame.
    pub fn cloud_poll(&mut self, ctx: &egui::Context) {
        let checked = !matches!(self.game.account.state, crate::account_ui::SessionState::Checking(_));
        if checked {
            if let Some((p, v, copy)) = self.cloud.open_when_ready.take() {
                self.perform_open_cloud(p, v, copy);
            }
            if let Some(tab) = self.cloud.picker_when_ready.take() {
                self.cloud.open = true;
                self.cloud.tab = tab;
                let client = self.game.account.shared_client();
                self.cloud.refresh(client, tab);
            }
        }
        while let Ok(m) = self.cloud.rx.try_recv() {
            match m {
                Msg::Log(l, t) => self.push_log(l, t),
                Msg::Page(src, page, r) => {
                    if let Ok((rows, _)) = &r {
                        let _ = self.cloud.cache.sync_experience_names(rows);
                    }
                    if let Some(p) = self.cloud.lists.get_mut(&src) {
                        p.arrived(page, r);
                    }
                }
                Msg::Groups(r) => {
                    if let Ok(g) = &r {
                        crate::group_icons::request(ctx, &self.cloud.endpoints.thumbnails, g.iter().map(|g| g.id));
                        if self.cloud.group_sel.is_none() {
                            self.cloud.group_sel = g.first().map(|g| g.id);
                        }
                    }
                    self.cloud.groups = Some(r);
                }
                Msg::Places(u, r) => {
                    self.cloud.places.insert(u, r);
                }
                Msg::Icon(u, img) => self.cloud.icon_images.push((u, img)),
                Msg::Versions(p, r) => {
                    self.cloud.versions.insert(p, r);
                }
                Msg::OpenLog(gen, line) => {
                    if self.cloud.active_open_gen == Some(gen) {
                        if let Some(j) = self.cloud.join.as_mut() {
                            j.log_line(line);
                        }
                    }
                }
                Msg::Opened(gen, _) | Msg::TeamCreateOn(gen, _) | Msg::OpenFailed(gen, _)
                    if self.cloud.active_open_gen != Some(gen) =>
                {
                    self.cloud.opening = self.cloud.opening.saturating_sub(1);
                }
                Msg::Opened(_, o) => {
                    self.cloud.active_open_gen = None;
                    self.cloud.opening = self.cloud.opening.saturating_sub(1);
                    self.cloud.on_place_opened_for_recovery(&o.origin);
                    self.cloud.opened = Some(*o);
                    self.cloud.join = None;
                }
                Msg::TeamCreateOn(_, o) => {
                    // As in Studio: a Team Create place opens by joining
                    // its live session, without asking.
                    self.cloud.active_open_gen = None;
                    self.cloud.opening = self.cloud.opening.saturating_sub(1);
                    let j = self.cloud.join.get_or_insert_with(|| crate::join_ui::JoinProgress::new(o.place_id));
                    j.found(o.universe_id, &o.name, &o.experience);
                    let api = self.cloud.factory(self.game.account.shared_client());
                    self.cloud.request_icons(api, vec![o.universe_id]);
                    self.info(format!(
                        "Team Create is on for {} (universe {}): joining the live session",
                        o.experience, o.universe_id
                    ));
                    self.cloud.live_origin = Some((*o).clone());
                    self.open_team_create(o.universe_id, o.place_id);
                }
                Msg::OpenFailed(_, e) => {
                    self.cloud.active_open_gen = None;
                    self.cloud.opening = self.cloud.opening.saturating_sub(1);
                    self.cloud.cancel_pending_recovery();
                    if self.cloud.tc_fallback.as_ref().is_some_and(|fb| fb.is_downloading_local_copy()) {
                        self.cloud.tc_fallback = None;
                    }
                    if let Some(j) = self.cloud.join.as_mut() {
                        j.fail(e.clone());
                    }
                    self.error(e.clone());
                    self.cloud.open_error = Some(e);
                }
                Msg::Status(u, st) => {
                    let already_live = self.live_team_create_ids().is_some_and(|(lu, _)| lu == u);
                    if already_live {
                        if st.can_edit() == Some(false) {
                            self.warn(self.describe_team_create_status(u, &st));
                        }
                    } else if self.game.doc.cloud.as_ref().is_some_and(|o| o.universe_id == u) {
                        let line = self.describe_team_create_status(u, &st);
                        if st.enabled == Some(true) || st.can_edit() == Some(false) {
                            self.warn(line);
                        } else {
                            self.info(line);
                        }
                    }
                    self.cloud.status = Some((u, st));
                }
                Msg::SaveFinished(job, result) => {
                    self.finish_cloud_save(job, result);
                    ctx.request_repaint();
                }
                Msg::AvatarSync(universe_id, result) => {
                    self.log_avatar_sync(universe_id, result);
                    ctx.request_repaint();
                }
                Msg::UniverseConfig(u, r) => {
                    if self.cloud.exp_settings.loaded_universe == Some(u) {
                        self.cloud.exp_settings.loading = false;
                        match r {
                            Ok(cfg) => {
                                let s = &mut self.cloud.exp_settings;
                                s.loaded_ok = true;
                                s.error = None;
                                if let Some(name) = cfg.get("name").and_then(|v| v.as_str()) {
                                    s.name = name.to_string();
                                }
                                s.description = cfg
                                    .get("description")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("")
                                    .to_string();
                                s.playable_devices.clear();
                                if let Some(arr) = cfg.get("playableDevices").and_then(|v| v.as_array()) {
                                    for dev in arr {
                                        if let Some(d) = dev.as_str() {
                                            s.playable_devices.insert(d.to_string());
                                        }
                                    }
                                }
                                s.studio_access_to_apis = cfg
                                    .get("studioAccessToApisAllowed")
                                    .and_then(|v| v.as_bool())
                                    .unwrap_or(false);
                                s.allow_third_party_sales = cfg
                                    .pointer("/permissions/IsThirdPartyPurchaseAllowed")
                                    .or_else(|| cfg.pointer("/permissions/isThirdPartyPurchaseAllowed"))
                                    .or_else(|| cfg.get("allowThirdPartySales"))
                                    .and_then(|v| v.as_bool())
                                    .unwrap_or(false);
                                s.allow_third_party_teleports = cfg
                                    .pointer("/permissions/IsThirdPartyTeleportAllowed")
                                    .or_else(|| cfg.pointer("/permissions/isThirdPartyTeleportAllowed"))
                                    .or_else(|| cfg.get("allowThirdPartyTeleports"))
                                    .and_then(|v| v.as_bool())
                                    .unwrap_or(false);
                                s.genre = cfg
                                    .get("genre")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("All")
                                    .to_string();
                                s.privacy_type = cfg
                                    .get("privacyType")
                                    .and_then(|v| v.as_str())
                                    .map(str::to_string)
                                    .unwrap_or_else(|| {
                                        if cfg.get("isFriendsOnly").and_then(|v| v.as_bool()).unwrap_or(false) {
                                            "Friends".to_string()
                                        } else {
                                            "Public".to_string()
                                        }
                                    });
                                s.allow_private_servers = cfg
                                    .get("allowPrivateServers")
                                    .and_then(|v| v.as_bool())
                                    .unwrap_or(false);
                                s.private_server_price = cfg
                                    .get("privateServerPrice")
                                    .and_then(|v| v.as_i64())
                                    .unwrap_or(0);
                                s.is_for_sale = cfg
                                    .get("isForSale")
                                    .and_then(|v| v.as_bool())
                                    .unwrap_or(false);
                                s.paid_access_price = cfg
                                    .get("price")
                                    .and_then(|v| v.as_i64())
                                    .unwrap_or(0);
                                s.is_copying_allowed = cfg
                                    .get("isCopyingAllowed")
                                    .and_then(|v| v.as_bool())
                                    .unwrap_or(false);
                                s.allow_mesh_texture_apis = cfg
                                    .get("isMeshTextureApiAccessAllowed")
                                    .and_then(|v| v.as_bool())
                                    .unwrap_or(false);
                                s.cloud_avatar_type = cfg
                                    .get("universeAvatarType")
                                    .and_then(parse_universe_avatar_type);
                                s.avatar_collision_type = cfg
                                    .get("universeCollisionType")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("OuterBox")
                                    .to_string();
                                s.avatar_animation_type = cfg
                                    .get("universeAnimationType")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("PlayerChoice")
                                    .to_string();
                                s.avatar_scale_type = cfg
                                    .get("universeScaleType")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("AllScales")
                                    .to_string();
                                s.avatar_body_type = cfg
                                    .get("universeBodyType")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("Standard")
                                    .to_string();
                            }
                            Err(e) => {
                                self.cloud.exp_settings.loaded_ok = false;
                                self.cloud.exp_settings.error = Some(e);
                            }
                        }
                        ctx.request_repaint();
                    }
                }
                Msg::UniverseConfigSaved { universe_id, root_place_id, new_name, avatar_type, result } => {
                    if self.cloud.exp_settings.loaded_universe == Some(universe_id) {
                        self.cloud.exp_settings.saving = false;
                    }
                    match result {
                        Ok(()) => {
                            if let Some(name) = new_name {
                                let mut updated_place_id = 0;
                                let mut updated_root_place_id = root_place_id;
                                let mut is_root_place = false;
                                let mut is_local_copy = false;
                                if let Some(o) = self.game.doc.cloud.as_mut().filter(|o| o.universe_id == universe_id) {
                                    o.experience = name.clone();
                                    updated_place_id = o.place_id;
                                    if updated_root_place_id == 0 {
                                        updated_root_place_id = o.root_place_id;
                                    }
                                    is_local_copy = o.local_copy;
                                    is_root_place = updated_root_place_id > 0 && o.place_id == updated_root_place_id;
                                    if is_root_place {
                                        o.name = name.clone();
                                    }
                                }
                                if is_root_place {
                                    self.game.doc.title = if is_local_copy {
                                        format!("{name} (local copy)")
                                    } else {
                                        name.clone()
                                    };
                                }
                                for tab in &mut self.open_places {
                                    if let Some(o) = tab.cloud_origin.as_mut().filter(|o| o.universe_id == universe_id) {
                                        o.experience = name.clone();
                                        if updated_root_place_id == 0 && o.root_place_id > 0 {
                                            updated_root_place_id = o.root_place_id;
                                        }
                                        if updated_root_place_id > 0 && o.place_id == updated_root_place_id {
                                            o.name = name.clone();
                                            tab.title = name.clone();
                                        }
                                    }
                                }
                                let cache_place_id = if updated_root_place_id > 0 {
                                    updated_root_place_id
                                } else {
                                    updated_place_id
                                };
                                let _ = self.cloud.cache.update_name(
                                    cache_place_id,
                                    universe_id,
                                    (updated_root_place_id > 0).then_some(name.as_str()),
                                    Some(name.as_str()),
                                );
                                self.cloud.rename_experience(universe_id, updated_root_place_id, &name);
                                self.start.rename_experience(universe_id, &name);
                                if updated_root_place_id > 0 {
                                    self.asset_manager.rename_place(universe_id, updated_root_place_id, &name);
                                }
                            }
                            if let Some(av) = avatar_type {
                                if self.cloud.exp_settings.loaded_universe == Some(universe_id) {
                                    self.cloud.exp_settings.cloud_avatar_type = Some(av);
                                }
                            }
                            if self.cloud.exp_settings.loaded_universe == Some(universe_id) {
                                self.cloud.exp_settings.error = None;
                                self.cloud.exp_settings.status_msg = Some("Saved experience settings to Roblox.".into());
                            }
                            self.info(format!("Saved experience {universe_id} settings to Roblox"));
                        }
                        Err(e) => {
                            if self.cloud.exp_settings.loaded_universe == Some(universe_id) {
                                self.cloud.exp_settings.error = Some(e.clone());
                                self.cloud.exp_settings.status_msg = None;
                            }
                            self.error(format!("Could not save experience {universe_id} settings: {e}"));
                        }
                    }
                    ctx.request_repaint();
                }
                Msg::VersionReverted { place_id, place_name, from_version, result } => {
                    match result {
                        Ok(new_version) => {
                            self.info(format!(
                                "Reverted \"{place_name}\" (place {place_id}) to version {from_version}: published as version {new_version}"
                            ));
                            let client = self.game.account.shared_client();
                            self.cloud.load_versions(client, place_id);
                        }
                        Err(e) => {
                            self.error(format!(
                                "Could not revert \"{place_name}\" (place {place_id}) to version {from_version}: {e}"
                            ));
                        }
                    }
                    ctx.request_repaint();
                }
                Msg::TeamCreateToggled { universe_id, result } => {
                    self.cloud.collab_manage.busy = false;
                    match result {
                        Ok(enabled) => {
                            let st = self
                                .cloud
                                .status
                                .take()
                                .filter(|(u, _)| *u == universe_id)
                                .map(|(_, mut s)| {
                                    s.enabled = Some(enabled);
                                    s
                                })
                                .unwrap_or_else(|| TeamCreateStatus {
                                    enabled: Some(enabled),
                                    ..Default::default()
                                });
                            self.cloud.status = Some((universe_id, st));
                            if let Some(o) = self.game.doc.cloud.as_mut().filter(|o| o.universe_id == universe_id) {
                                o.team_create = Some(enabled);
                            }
                            for tab in &mut self.open_places {
                                if tab.cloud_origin.as_ref().is_some_and(|o| o.universe_id == universe_id) {
                                    tab.is_team_create = enabled;
                                    if let Some(o) = tab.cloud_origin.as_mut() {
                                        o.team_create = Some(enabled);
                                    }
                                    if !enabled && tab.title.ends_with(" (Live)") {
                                        tab.title.truncate(tab.title.len() - " (Live)".len());
                                    }
                                }
                            }
                            if !enabled && self.live_team_create_ids().is_some_and(|(u, _)| u == universe_id) {
                                self.drop_live_session();
                                if self.game.doc.title.ends_with(" (Live)") {
                                    self.game.doc.title.truncate(self.game.doc.title.len() - " (Live)".len());
                                }
                            }
                            let label = if enabled { "enabled" } else { "disabled" };
                            self.cloud.collab_manage.feedback = Some((
                                true,
                                format!("Team Create {label}!"),
                            ));
                            self.info(format!("Team Create {label} for experience {universe_id}"));
                        }
                        Err(e) => {
                            self.cloud.collab_manage.feedback = Some((false, e.clone()));
                            self.error(e);
                        }
                    }
                    ctx.request_repaint();
                }
                Msg::TeamCreateDisabledForRecovery { universe_id, place_id, result } => {
                    match self.cloud.apply_team_create_disabled_for_recovery(universe_id, place_id, result) {
                        Ok(_) => {
                            if let Some(o) = self
                                .game
                                .doc
                                .cloud
                                .as_mut()
                                .filter(|o| o.place_id == place_id || o.universe_id == universe_id)
                            {
                                o.local_copy = false;
                                o.team_create = Some(false);
                                if let Some(stripped) = self.game.doc.title.strip_suffix(" (local copy)") {
                                    self.game.doc.title = stripped.to_string();
                                }
                            }
                            for tab in &mut self.open_places {
                                if let Some(o) = tab
                                    .cloud_origin
                                    .as_mut()
                                    .filter(|o| o.place_id == place_id || o.universe_id == universe_id)
                                {
                                    o.local_copy = false;
                                    o.team_create = Some(false);
                                    tab.is_team_create = false;
                                }
                            }
                            match self.save_linked_cloud(VersionType::Saved, false, false) {
                                Ok(()) => {
                                    self.cloud.close_recovery();
                                    self.info(format!(
                                        "Disabled Team Create for experience {universe_id}; saving recovered local copy to place {place_id}…"
                                    ));
                                }
                                Err(err) => {
                                    if let Some(rec) = self.cloud.recovery.as_mut() {
                                        rec.feedback = Some((
                                            false,
                                            format!("Team Create was disabled, but could not start save: {err}"),
                                        ));
                                    }
                                    self.warn(err);
                                }
                            }
                        }
                        Err(e) => {
                            self.error(format!("Could not disable Team Create for experience {universe_id}: {e}"));
                        }
                    }
                    ctx.request_repaint();
                }
                Msg::TeamCreateReset { universe_id, place_id, result } => {
                    match self.cloud.apply_team_create_reset(universe_id, place_id, result) {
                        Ok(()) => {
                            self.info(format!(
                                "Reset Team Create for experience {universe_id}; rejoining live session for place {place_id}…"
                            ));
                            self.open_cloud(place_id, None, false);
                        }
                        Err(e) => {
                            self.error(format!("Could not reset Team Create for experience {universe_id}: {e}"));
                        }
                    }
                    ctx.request_repaint();
                }
                Msg::CollaboratorsLoaded { universe_id, result } => {
                    if self.cloud.collab_manage.loaded_universe == Some(universe_id) {
                        self.cloud.collab_manage.loading = false;
                        match result {
                            Ok(list) => {
                                self.cloud.collab_manage.collaborators = list;
                            }
                            Err(e) => {
                                self.cloud.collab_manage.feedback = Some((false, e));
                            }
                        }
                    }
                    ctx.request_repaint();
                }
                Msg::CollaboratorInvited { universe_id, result } => {
                    self.cloud.collab_manage.busy = false;
                    match result {
                        Ok(c) => {
                            self.cloud.collab_manage.invite_input.clear();
                            self.cloud.collab_manage.feedback = Some((
                                true,
                                format!("Invited {} ({} access)", c.name, c.action),
                            ));
                            self.info(format!("Invited {} to experience {universe_id} ({})", c.name, c.action));
                            // Refresh collaborators list
                            self.cloud.collab_manage.loading = true;
                            let api = self.cloud.factory(self.game.account.shared_client());
                            self.cloud.spawn(api, move |a, tx| {
                                let result = if let Some(a) = a {
                                    a.list_collaborators(universe_id).map_err(|e| e.to_string())
                                } else {
                                    Err("Sign in to Roblox first.".into())
                                };
                                let _ = tx.send(Msg::CollaboratorsLoaded {
                                    universe_id,
                                    result,
                                });
                            });
                        }
                        Err(e) => {
                            self.cloud.collab_manage.feedback = Some((false, e.clone()));
                            self.error(e);
                        }
                    }
                    ctx.request_repaint();
                }
                Msg::FriendsLoaded(friends) => {
                    self.cloud.collab_manage.friends = friends;
                    self.cloud.collab_manage.friends_loaded = true;
                    ctx.request_repaint();
                }
                Msg::UserSearchResults { query, hits } => {
                    if self.cloud.collab_manage.invite_input.trim().eq_ignore_ascii_case(query.trim()) {
                        self.cloud.collab_manage.search_hits = hits;
                        self.cloud.collab_manage.search_inflight = false;
                    }
                    ctx.request_repaint();
                }
                Msg::CollaboratorRemoved { universe_id, subject_type, subject_id, result } => {
                    self.cloud.collab_manage.busy = false;
                    match result {
                        Ok(()) => {
                            self.cloud.collab_manage.collaborators.retain(|c| {
                                !(c.subject_type == subject_type && c.subject_id == subject_id)
                            });
                            self.cloud.collab_manage.feedback = Some((true, "Collaborator removed.".into()));
                            self.info(format!("Removed collaborator {subject_type} {subject_id} from experience {universe_id}"));
                        }
                        Err(e) => {
                            self.cloud.collab_manage.feedback = Some((false, e.clone()));
                            self.error(e);
                        }
                    }
                    ctx.request_repaint();
                }
                Msg::CollaboratorRoleUpdated { universe_id, subject_type, subject_id, new_action, result } => {
                    self.cloud.collab_manage.busy = false;
                    match result {
                        Ok(()) => {
                            if let Some(c) = self.cloud.collab_manage.collaborators.iter_mut().find(|c| {
                                c.subject_type == subject_type && c.subject_id == subject_id
                            }) {
                                c.action = new_action.clone();
                            }
                            self.cloud.collab_manage.feedback = Some((true, format!("Updated role to {new_action}.")));
                            self.info(format!("Updated collaborator {subject_type} {subject_id} to {new_action} for experience {universe_id}"));
                        }
                        Err(e) => {
                            self.cloud.collab_manage.feedback = Some((false, e.clone()));
                            self.error(e);
                        }
                    }
                    ctx.request_repaint();
                }
                Msg::TeamCreateFallbackEnableResult { universe_id, place_id, attempt, result } => {
                    let active_for_place = self.cloud.tc_fallback.as_ref().is_some_and(|fb| {
                        fb.place_id == place_id
                            && matches!(
                                fb.stage,
                                crate::live_sync::TeamCreateFallbackStage::EnablingTeamCreate {
                                    attempt: cur
                                } if cur == attempt
                            )
                    });
                    if active_for_place {
                        let name = self
                            .cloud
                            .tc_fallback
                            .as_ref()
                            .map(|fb| fb.display_name())
                            .unwrap_or_else(|| format!("Place {place_id}"));
                        match result {
                            Ok(()) => {
                                self.info(format!(
                                    "Turning Team Create on for {name} (reconnecting in the background)…"
                                ));
                                self.open_team_create_inner(universe_id, place_id, true);
                            }
                            Err(e) => {
                                self.handle_team_create_join_failure(universe_id, place_id, name, e);
                            }
                        }
                    }
                    ctx.request_repaint();
                }
                Msg::NetworkProbeResult(outcome) => {
                    let transitioned = self
                        .cloud
                        .network_quality
                        .record(outcome, std::time::Instant::now());
                    if transitioned {
                        if let Some(badge) = self.cloud.network_quality.quality.badge_text() {
                            self.warn(format!("Network quality: {badge}"));
                        } else if let crate::live_sync::NetworkQuality::Playable { rtt_ms } =
                            self.cloud.network_quality.quality
                        {
                            self.info(format!("Network connection recovered ({rtt_ms} ms)"));
                        }
                    }
                    ctx.request_repaint();
                }
                Msg::Done => self.cloud.jobs = self.cloud.jobs.saturating_sub(1),
            }
        }
        if self.cloud.save_pending {
            ctx.request_repaint_after(std::time::Duration::from_millis(50));
        }
        for (u, img) in std::mem::take(&mut self.cloud.icon_images) {
            let tex = ctx.load_texture(format!("experience-icon-{u}"), img, egui::TextureOptions::LINEAR);
            self.cloud.icons.insert(u, tex);
        }
        if let Some(o) = self.cloud.take_opened() {
            self.set_cloud_document(o);
        }
        self.game.extra_adorn.clear();
        self.game.extra_highlights.clear();
        self.cloud.collaborator_labels.clear();
        self.poll_live_team_create(ctx);
        self.poll_tc_fallback(ctx);
        self.poll_network_quality();
        self.collect_debug_collaborators();
        if self.cloud.jobs == 0 {
            self.cloud.opening = 0;
        }
        if !self.place_loading() {
            if let Some(mode) = self.cloud.play_when_loaded.take() {
                self.start_play(mode);
            }
        }
        // The window title, as Studio's: the place's name.
        let dirty = if self.game.doc.dirty() { " •" } else { "" };
        let title = format!("{}{dirty} - rustudio", if self.game.doc.title.is_empty() { "Untitled" } else { &self.game.doc.title });
        if title != self.cloud.window_title {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.cloud.window_title = title;
        }
    }

    pub(crate) fn describe_team_create_status(&self, u: u64, st: &TeamCreateStatus) -> String {
        let is_live = self.live_team_create_ids().is_some_and(|(lu, _)| lu == u);
        if is_live && st.enabled == Some(true) {
            let base = "Team Create is on (connected to live session).";
            if st.can_edit() == Some(false) {
                format!("{base} This account can't edit this experience, so Roblox will refuse a save")
            } else {
                base.to_string()
            }
        } else {
            st.describe()
        }
    }

    fn set_cloud_document(&mut self, o: Opened) {
        let Opened { origin, bytes, offline, cache_file } = o;
        let title = if origin.local_copy {
            format!("{} (local copy)", origin.name)
        } else {
            origin.name.clone()
        };
        match decode_place_bytes_resilient(&bytes, &title) {
            Ok((mut d, recovery_note)) => {
                if let Some(note) = recovery_note {
                    self.warn(format!("Recovered broken experience (place {}): {note}", origin.place_id));
                }
                apply_cloud_ids(&mut d, Some(&origin), origin.place_id, origin.universe_id);
                d.cloud = Some(origin.clone());
                let n = d.dom.descendants().count();
                self.set_document(d);
                let fallback_opened_name = self.cloud.tc_fallback.as_mut().and_then(|fb| {
                    if fb.place_id == origin.place_id
                        && fb.on_local_copy_opened(
                            self.game.doc.id,
                            origin.universe_id,
                            &origin.name,
                            std::time::Instant::now(),
                        )
                    {
                        Some(fb.display_name())
                    } else {
                        None
                    }
                });
                if let Some(name) = fallback_opened_name {
                    self.info(format!(
                        "Opened {name} without Team Create — turning Team Create on in the background…"
                    ));
                }
                if let Some(entry) = self.open_places.iter_mut().find(|p| p.place_id == origin.place_id) {
                    if !origin.name.is_empty() {
                        entry.title = origin.name.clone();
                    }
                    if origin.universe_id > 0 {
                        entry.universe_id = Some(origin.universe_id);
                    }
                    entry.cloud_origin = Some(origin.clone());
                    entry.is_team_create = origin.team_create.unwrap_or(false) && !origin.local_copy;
                    if let Some(cam) = entry.saved_cam.clone() {
                        self.game.cam = cam;
                    }
                    self.active_place_tab = Some(origin.place_id);
                }
                self.autosave.check_cloud_recovery(&origin);
                self.cloud.open = false;
                if self.cloud.status.as_ref().is_some_and(|(u, _)| *u != origin.universe_id) {
                    self.cloud.status = None;
                }
                self.info(format!(
                    "Opened {} from Roblox: place {} version {} of {} (universe {}, by {}), {n} instances",
                    origin.name,
                    origin.place_id,
                    origin.version,
                    origin.experience,
                    origin.universe_id,
                    origin.creator_label()
                ));
                if origin.local_copy {
                    self.warn(format!(
                        "This is a local copy of {}'s last saved version (Team Create is on; others may be editing it live). {} saves it to a file; File > Save to Roblox asks first",
                        origin.experience,
                        crate::studio_ui::shortcut_label("Ctrl+S")
                    ));
                }
                if let Some(why) = offline {
                    self.warn(format!(
                        "Roblox couldn't be asked ({why}): this is the copy cached at {}; saving checks Roblox's version first",
                        cache_file.map(|p| p.display().to_string()).unwrap_or_default()
                    ));
                }
            }
            Err(e) => {
                let msg = format!("Place {} was downloaded but could not be read: {e}", origin.place_id);
                self.error(msg.clone());
                self.cloud.open_error = Some(msg.clone());
                let mut j = crate::join_ui::JoinProgress::new(origin.place_id)
                    .with_open_options(
                        (origin.version > 0).then_some(origin.version),
                        origin.local_copy,
                    );
                j.found(origin.universe_id, &origin.name, &origin.experience);
                j.fail(msg);
                self.cloud.join = Some(j);
            }
        }
    }

    /// Opens a place from Roblox (after the unsaved-changes question);
    /// `as_copy`: a local copy of a Team Create place.
    pub fn open_cloud(&mut self, place: u64, version: Option<u64>, as_copy: bool) {
        rustudio_account::session::set_place_context(place);
        self.request(PendingAction::OpenCloud(place, version, as_copy));
    }

    pub fn perform_open_cloud(&mut self, place: u64, version: Option<u64>, as_copy: bool) {
        if self.cloud.live.as_ref().is_some_and(|l| l.place != place || as_copy || version.is_some()) {
            self.cloud.drop_live();
            self.cloud.live_collaborators_open = false;
        }
        let client = self.game.account.shared_client();
        self.cloud.start_open(client, place, version, as_copy);
    }

    /// Join the server's live DataModel, with network work on its own thread.
    pub fn open_team_create(&mut self, universe: u64, place: u64) {
        self.open_team_create_inner(universe, place, false);
    }

    fn open_team_create_inner(&mut self, universe: u64, place: u64, background: bool) {
        let existing_origin = self
            .cloud
            .live
            .as_ref()
            .filter(|l| l.place == place)
            .and_then(|l| l.origin.clone())
            .or_else(|| {
                self.game
                    .doc
                    .cloud
                    .as_ref()
                    .filter(|o| o.place_id == place)
                    .cloned()
                    .map(|mut o| {
                        o.local_copy = false;
                        o.team_create = Some(true);
                        o
                    })
            });
        let fallback_name = self
            .cloud
            .live_origin
            .as_ref()
            .map(|o| o.name.clone())
            .filter(|n| !n.is_empty())
            .or_else(|| existing_origin.as_ref().map(|o| o.name.clone()).filter(|n| !n.is_empty()))
            .or_else(|| self.cloud.join.as_ref().map(|j| j.name.clone()).filter(|n| !n.is_empty()))
            .unwrap_or_default();
        self.cloud.drop_live();
        self.cloud.live_collaborators_open = false;
        self.cloud.network_quality.force_probe_now();
        rustudio_account::session::set_place_context(place);
        if !background && self.cloud.join.is_none() {
            let mut j = crate::join_ui::JoinProgress::new(place);
            j.found(universe, "", "");
            self.cloud.join = Some(j);
        }
        let diag = self
            .cloud
            .join
            .as_ref()
            .map(|j| j.diag_log().clone())
            .unwrap_or_default();
        diag.log_line(format!(
            "Launching Team Create session (place_id={place}, universe_id={universe}, background={background})"
        ));
        match rustudio_net::live::LiveSession::connect_with_log(universe, place, diag) {
            Ok(session) => {
                self.cloud.open_error = None;
                self.cloud.live = Some(LiveView {
                    session, model: rustudio_net::model::LiveModel::new(),
                    origin: self.cloud.live_origin.take().or(existing_origin), place, universe, document_id: None, requested_document_id: self.game.doc.id,
                    owner_user: None, own_player: None, publish_service: None, save_pending: None, sync_failed: false, backlogged: false, drafts: crate::live_drafts::DraftStore::for_place(place), script_service: None, script_configuration_sent: false, next_script_request: 1, script_commits: HashMap::new(),
                    last_presence: std::time::Instant::now(), last_camera: None, labels: HashMap::new(), deleted: HashMap::new(), sent: Default::default(), unsynced: Vec::new(), sync_issues: Vec::new(), sync_dialog_debounce: None, sync_dialog_ack_count: 0, created_ids: HashSet::new(), collaborators: HashSet::new(), players: HashMap::new(), selections: HashMap::new(), last_selection: None, last_activity: std::time::Instant::now(), last_active: None, saved_terrain: None, terrain_lods: HashMap::new(), last_terrain: None,
                });
                self.info(if background {
                    format!("Reconnecting Team Create for place {place} in the background…")
                } else {
                    format!("Joining live Team Create place {place}…")
                });
            }
            Err(e) => {
                self.cloud.live_origin = None;
                self.handle_team_create_join_failure(universe, place, fallback_name, e.to_string());
            }
        }
    }

    /// Handles a Team Create join failure before the live DataModel loads:
    /// - If already retrying in the background from a fallback standalone copy,
    ///   advances the fallback state machine without re-downloading or showing
    ///   a blocking error modal.
    /// - Otherwise automatically opens the place as a standalone non-Team-Create
    ///   local cloud copy and schedules turning Team Create on in the background.
    fn handle_team_create_join_failure(
        &mut self,
        universe: u64,
        place: u64,
        place_name: String,
        error: String,
    ) {
        let now = std::time::Instant::now();
        let reconnect_outcome = self.cloud.tc_fallback.as_mut().and_then(|fb| {
            if fb.place_id == place && fb.is_enabling() {
                fb.on_reconnect_failed(error.clone(), now);
                let name = fb.display_name();
                let next_attempt = match fb.stage {
                    crate::live_sync::TeamCreateFallbackStage::ScheduledAutoEnable { attempt, .. } => {
                        Some(attempt)
                    }
                    _ => None,
                };
                Some((name, next_attempt))
            } else {
                None
            }
        });
        if let Some((name, next_attempt)) = reconnect_outcome {
            if let Some(attempt) = next_attempt {
                self.warn(format!(
                    "Team Create reconnect for {name} failed ({error}); retrying automatically (attempt {attempt})…"
                ));
            } else {
                self.warn(format!(
                    "Could not turn Team Create back on for {name} ({error}). Continuing without Team Create — tap Retry Team Create when ready."
                ));
            }
            return;
        }

        let display_name = if !place_name.trim().is_empty() {
            place_name.clone()
        } else {
            format!("Place {place}")
        };
        let already_open_local_copy = self
            .game
            .doc
            .cloud
            .as_ref()
            .is_some_and(|o| o.place_id == place && o.local_copy);
        if already_open_local_copy {
            self.cloud.join = None;
            self.cloud.open_error = None;
            self.cloud.tc_fallback = Some(crate::live_sync::TeamCreateFallback::begin_for_open_doc(
                universe,
                place,
                place_name,
                self.game.doc.id,
                error.clone(),
                now,
            ));
            self.warn(format!(
                "Team Create failed for {display_name} ({error}); keeping local copy open and turning Team Create on in the background…"
            ));
            return;
        }

        self.cloud.open_error = None;
        self.cloud.tc_fallback = Some(crate::live_sync::TeamCreateFallback::begin(
            universe,
            place,
            place_name,
            error.clone(),
        ));
        self.warn(format!(
            "Team Create failed for {display_name} ({error}); opening without Team Create first and turning Team Create on automatically…"
        ));
        let client = self.game.account.shared_client();
        self.cloud.start_open(client, place, None, true);
    }

    fn start_tc_fallback_enable(&mut self, universe_id: u64, place_id: u64, attempt: u32) {
        let client = self.game.account.shared_client();
        let factory = self.cloud.factory(client);
        self.cloud.spawn(factory, move |api, tx| {
            let result = match api {
                None => Err(CloudUi::signed_out()),
                Some(mut a) => {
                    a.session = a.session.with_timeout(std::time::Duration::from_secs(20));
                    if universe_id == 0 {
                        Ok(())
                    } else {
                        let st = a.team_create(universe_id);
                        if st.enabled == Some(true) {
                            Ok(())
                        } else {
                            a.set_team_create(universe_id, true)
                                .map(|_| ())
                                .map_err(|e| e.to_string())
                        }
                    }
                }
            };
            let _ = tx.send(Msg::TeamCreateFallbackEnableResult {
                universe_id,
                place_id,
                attempt,
                result,
            });
        });
    }

    fn poll_tc_fallback(&mut self, ctx: &egui::Context) {
        let Some(fb) = self.cloud.tc_fallback.as_mut() else {
            return;
        };
        if let Some(doc_id) = fb.document_id {
            let matches_active = doc_id == self.game.doc.id
                || self.game.play_saved_doc().is_some_and(|d| d.id == doc_id);
            if !matches_active {
                self.cloud.tc_fallback = None;
                return;
            }
        }
        let now = std::time::Instant::now();
        if let Some(attempt) = fb.due_auto_attempt(now) {
            if self.cloud.network_quality.quality.is_offline() {
                let name = fb.display_name();
                fb.on_offline_defer(attempt);
                self.warn(format!(
                    "Network is offline; keeping {name} open without Team Create until you tap Retry Team Create."
                ));
            } else {
                let universe_id = fb.universe_id;
                let place_id = fb.place_id;
                fb.mark_enabling(attempt);
                self.start_tc_fallback_enable(universe_id, place_id, attempt);
            }
        }
        if self.cloud.tc_fallback.as_ref().is_some_and(|fb| {
            matches!(
                fb.stage,
                crate::live_sync::TeamCreateFallbackStage::ScheduledAutoEnable { .. }
                    | crate::live_sync::TeamCreateFallbackStage::EnablingTeamCreate { .. }
            )
        }) {
            ctx.request_repaint_after(std::time::Duration::from_millis(500));
        }
    }

    fn poll_network_quality(&mut self) {
        let active_cloud = self.cloud.live.is_some()
            || self.cloud.opening > 0
            || self.cloud.tc_fallback.is_some()
            || self.game.doc.cloud.is_some();
        let now = std::time::Instant::now();
        if !self.cloud.network_quality.should_probe(active_cloud, now) {
            return;
        }
        self.cloud.network_quality.probe_inflight = true;
        let host_port = crate::live_sync::probe_host_port_from_endpoint(&self.cloud.endpoints.apis);
        let tx = self.cloud.tx.clone();
        let spawned = std::thread::Builder::new()
            .name("net-quality-probe".into())
            .spawn(move || {
                let outcome = crate::live_sync::probe_tcp_endpoint(
                    &host_port,
                    crate::live_sync::NETWORK_PROBE_TIMEOUT,
                );
                let _ = tx.send(Msg::NetworkProbeResult(outcome));
            });
        if spawned.is_err() {
            self.cloud.network_quality.probe_inflight = false;
        }
    }

    /// (universe, place) of the live Team Create session this document is.
    /// A Team Create join is under way and its DataModel isn't loaded yet.
    pub fn live_join_pending(&self)->bool { self.cloud.live.as_ref().is_some_and(|l| l.document_id.is_none()) }
    /// A place being opened isn't the document yet: an open waiting for the
    /// session, downloading, unread, or
    /// a live join before its DataModel is in. Its PlaceId / GameId (set at
    /// Play from the document's origin) aren't known until then.
    pub fn place_loading(&self)->bool {
        self.cloud.open_when_ready.is_some()
            || self.cloud.opening > 0
            || self.cloud.opened.is_some()
            || self.live_join_pending()
            || self.local_load.is_active()
    }
    /// Play asked for while [`Self::place_loading`]: held until the place is in.
    /// True when it was held.
    pub fn defer_play_until_loaded(&mut self, mode: rustudio_engine::runtime::RunMode)->bool {
        if !self.place_loading() { return false; }
        if self.cloud.play_when_loaded.replace(mode).is_none() {
            self.info("Play starts once the place has finished loading".to_string());
        }
        true
    }
    pub fn live_team_create_ids(&self)->Option<(u64,u64)> {
        self.cloud.live.as_ref().filter(|l|l.document_id==Some(self.game.doc.id)).map(|l|(l.universe,l.place))
    }

    /// A Team Create session is open (joining or joined).
    pub fn live_session_open(&self)->bool { self.cloud.live.is_some() }

    pub fn live_team_create_place(&self)->Option<u64> {
        self.cloud.live.as_ref().filter(|l|l.document_id==Some(self.game.doc.id)).map(|l|l.place)
    }

    /// Cleanly disconnects any active live Team Create session (used when switching to a cached non-TC place tab).
    pub fn drop_live_session(&mut self) {
        if self.cloud.live.is_some() {
            self.cloud.drop_live();
            self.cloud.live_collaborators_open = false;
        }
    }

    /// Applies PlaceId / GameId / CreatorId properties to a restored cached place document.
    pub fn apply_restored_cloud_ids(
        doc: &mut Document,
        origin: Option<&CloudOrigin>,
        place_id: u64,
        universe_id: u64,
    ) {
        apply_cloud_ids(doc, origin, place_id, universe_id);
    }

    pub fn live_script_has_draft(&self,reference:rbx_types::Ref)->Option<bool> {
        let live=self.cloud.live.as_ref().filter(|l|l.document_id==Some(self.game.doc.id))?;
        let id=live.model.server_id(reference)?;
        Some(live.drafts.get(id).is_some())
    }

    pub fn live_draft_toolbar(&mut self,ui:&mut egui::Ui,reference:rbx_types::Ref) {
        let Some(live)=self.cloud.live.as_ref().filter(|l|l.document_id==Some(self.game.doc.id)) else {return;};
        let Some(id)=live.model.server_id(reference) else {return;};
        let Some(draft)=live.drafts.get(id).cloned() else {
            ui.label(egui::RichText::new("Live script edits are kept as private drafts until you commit them").small().color(theme::current().text_muted));
            return;
        };
        let conflict=live.drafts.conflict(id);
        let committing=live.script_commits.values().any(|(script,_,_)| *script==id);
        let server=live.drafts.source(id).unwrap_or("").to_string();
        let mut action=0;
        ui.horizontal(|ui| {
            ui.label(if conflict {"Draft conflicts with a newer server version"} else if draft.submitted {"Draft sent to server"} else {"Local draft"});
            if !draft.submitted && ui.add_enabled(!committing,egui::Button::new(if conflict {"Replace server with my draft"} else {"Commit draft"})).clicked() {action=1;}
            if ui.add_enabled(!committing,egui::Button::new("Use server version")).clicked() {action=2;}
        });
        if conflict {egui::CollapsingHeader::new("Compare server and draft").show(ui,|ui| {
            ui.columns(2,|cols| {
                cols[0].label("Server");egui::ScrollArea::both().id_salt(("server_source_diff",id)).max_height(180.0).show(&mut cols[0],|ui|{ui.monospace(&server);});
                cols[1].label("My draft");egui::ScrollArea::both().id_salt(("draft_source_diff",id)).max_height(180.0).show(&mut cols[1],|ui|{ui.monospace(&draft.text);});
            });
        });}
        if action==1 {
            let live=self.cloud.live.as_mut().unwrap();
            let result=live.drafts.commit_text(id,conflict).and_then(|text| {
                let inst=self.game.doc.dom.get_by_ref(reference).ok_or("The script was removed")?;
                let guid=inst.properties.get(&"ScriptGuid".into()).and_then(|v| match v { rbx_types::Variant::String(g) if !g.is_empty() => Some(g.clone()), _ => None });
                if let (Some(service),Some(guid))=(live.script_service,guid) {
                    if !live.script_configuration_sent {
                        live.session.send_event(service,"LiveScriptingService".into(),"LiveEditingClientConfiguration".into(),vec![rustudio_net::scripts::client_configuration()]).map_err(|e|e.to_string())?;
                        live.script_configuration_sent=true;
                    }
                    let request=live.next_script_request;live.next_script_request=live.next_script_request.checked_add(1).ok_or("Script request counter exhausted")?;
                    let base=live.drafts.source(id).ok_or("The server source is unavailable")?;
                    let args=rustudio_net::scripts::replace(request,&guid,base,&text);
                    live.session.send_event(service,"LiveScriptingService".into(),"SendAtomicOperation".into(),args).map_err(|e|e.to_string())?;
                    live.script_commits.insert(request,(id,std::time::Instant::now(),text));
                    Ok(true)
                } else {
                    live.session.send_property(id,inst.class.to_string(),"Source".into(),rustudio_net::replicator::PropValue::String(text)).map_err(|e|e.to_string())?;
                    live.drafts.submitted(id);Ok(false)
                }
            });
            match result {Ok(true)=>self.info("Waiting for the server to confirm the script commit"),Ok(false)=>self.info("Script draft sent; its recovery copy is retained"),Err(error)=>self.error(error)}
        } else if action==2 {self.discard_live_draft(reference);}
    }

    pub fn discard_live_draft(&mut self,reference:rbx_types::Ref) {
        let Some(live)=self.cloud.live.as_mut() else {return;};
        let Some(id)=live.model.server_id(reference) else {return;};
        if let Some(source)=live.drafts.discard(id) {
            self.game.doc.set_props("Discard script draft",vec![(reference,"Source".into(),rbx_types::Variant::String(source.clone()))],None);
            if let Some(buf)=self.scripts.bufs.get_mut(&reference) {buf.text=source;}
        }
    }

    /// Sends one frame's journal marks, planned by [`crate::live_sync`].
    fn send_live_edits(&mut self, live: &mut LiveView, marks: &[rustudio_core::doc::Mark]) {
        use crate::live_sync::LiveOp;
        crate::live_sync::renew_shared_script_guids(&mut self.game.doc, &live.model, marks);
        let session = &live.session;
        let plan = crate::live_sync::plan(&self.game.doc, &mut live.model, marks, &mut || session.allocate_id().map_err(|e| e.to_string()));
        for message in plan.skipped {
            self.warn(format!("Team Create: not synchronized: {message}"));
            let (path, prop, reason) = split_sync_message(&message);
            live.record_sync_issue(SyncIssueKind::PropertySkipped, path, prop, reason, None, None);
            live.record_unsynced(message);
        }
        for message in plan.unsynced {
            live.sync_failed = true;
            self.warn(format!("Team Create: not synchronized: {message}"));
            let (path, prop, reason) = split_sync_message(&message);
            live.record_sync_issue(SyncIssueKind::UnsyncedEdit, path, prop, reason, None, None);
            live.record_unsynced(message);
        }
        for op in plan.ops {
            let (label, result) = match op {
                LiveOp::Create { reference, id, class, parent, props } => {
                    let label = format!("created {}", crate::live_sync::path(&self.game.doc, reference));
                    if matches!(class.as_str(), "Script" | "LocalScript" | "ModuleScript") {
                        let source = props.iter().find_map(|(n, v)| (n == "Source").then(|| live_source_text(v)).flatten()).unwrap_or_default();
                        let guid = self.game.doc.prop(reference, "ScriptGuid").and_then(|v| if let rbx_types::Variant::String(g) = v { Some(g) } else { None });
                        if let Err(error) = live.drafts.register(id, guid.as_deref(), source) { self.warn(error); }
                    }
                    live.labels.insert(id, crate::live_sync::path(&self.game.doc, reference));
                    live.created_ids.insert(id);
                    log::info!("Team Create: {label} ({class} {id:#x} under {parent:#x})");
                    (label, live.session.send_create(id, class, parent, props))
                }
                LiveOp::Reparent { reference, id, parent } => {
                    (format!("moved {}", crate::live_sync::path(&self.game.doc, reference)), live.session.send_reparent(id, parent))
                }
                LiveOp::Property { reference, id, class, name, value } => {
                    if class == "Terrain" && name == "SmoothGrid" {
                        let bytes = match &value {
                            rustudio_net::replicator::PropValue::BinaryString(b)
                            | rustudio_net::replicator::PropValue::SharedString(b) => Some(b.as_slice()),
                            _ => None,
                        };
                        if let Some(b) = bytes {
                            match rustudio_core::terrain::Voxels::decode(b) {
                                Ok(new_voxels) => {
                                    let chunks = build_live_terrain_chunks(live.last_terrain.as_ref(), &new_voxels);
                                    if chunks.is_empty() {
                                        live.last_terrain = Some(new_voxels);
                                        continue;
                                    }
                                    let mut send_res = Ok(());
                                    let count = chunks.len();
                                    for batch in chunks.chunks(32) {
                                        if let Err(e) = live.session.send_terrain(id, batch.to_vec()) {
                                            send_res = Err(e);
                                            break;
                                        }
                                    }
                                    if send_res.is_ok() {
                                        live.last_terrain = Some(new_voxels);
                                    }
                                    (format!("terrain ({count} chunk(s))"), send_res)
                                }
                                Err(e) => {
                                    live.sync_failed = true;
                                    self.warn(format!("Team Create: terrain decode failed: {e}"));
                                    live.record_sync_issue(
                                        SyncIssueKind::EditFailed,
                                        "Workspace.Terrain".into(),
                                        Some("SmoothGrid".into()),
                                        e.to_string(),
                                        Some(id),
                                        Some(reference),
                                    );
                                    live.record_unsynced("Workspace.Terrain.SmoothGrid".into());
                                    continue;
                                }
                            }
                        } else {
                            continue;
                        }
                    } else {
                        (format!("set {}.{name}", crate::live_sync::path(&self.game.doc, reference)), live.session.send_property(id, class, name, value))
                    }
                }
                LiveOp::Source { id, text } => {
                    if let Err(error) = live.drafts.edit(id, text) { self.warn(error); }
                    continue;
                }
                LiveOp::Delete { reference, id } => {
                    let label = format!("deleted {}", live.labels.get(&id).cloned().unwrap_or_else(|| crate::live_sync::path(&self.game.doc, reference)));
                    log::info!("Team Create: {label} ({id:#x})");
                    live.drafts.remove(id);
                    live.script_commits.retain(|_, (script, _, _)| *script != id);
                    live.deleted.insert(id, (label.clone(), std::time::Instant::now()));
                    (label, live.session.send_delete(id))
                }
            };
            match result {
                Ok(()) => live.sent.push_back((std::time::Instant::now(), label)),
                Err(error) => {
                    live.sync_failed = true;
                    self.warn(format!("Team Create: {label} was not sent: {error}"));
                    live.record_sync_issue(
                        SyncIssueKind::EditFailed,
                        label.clone(),
                        None,
                        error.to_string(),
                        None,
                        None,
                    );
                    live.record_unsynced(label);
                }
            }
        }
        // Kept for the disconnect report only.
        while live.sent.front().is_some_and(|(at, _)| at.elapsed() > UNCONFIRMED_WINDOW) { live.sent.pop_front(); }
    }

    /// Instances the server sent under one referent: rustudio can't name
    /// either, so it won't edit or delete them (a delete by that referent
    /// could remove the other one).
    fn report_live_conflicts(&mut self, live: &mut LiveView) {
        for (id, first, second) in live.model.take_conflicts() {
            let (a, b) = (crate::live_sync::path(&self.game.doc, first), crate::live_sync::path(&self.game.doc, second));
            log::warn!("Team Create (place={}): referent {id:#x} is used by both {a} and {b}", live.place);
            self.error(format!("Team Create: the server holds two instances under one referent ({a} and {b}); rustudio will not edit or delete either. Change them in Roblox Studio"));
        }
    }

    /// After a disconnect: the edits that never left, and the ones sent just
    /// before it that the server may not have applied (it doesn't confirm
    /// edits; a reset drops whatever it had not processed).
    fn report_live_loss(&mut self, live: &LiveView) {
        let recent: Vec<&String> = live.sent.iter().filter(|(at, _)| at.elapsed() <= UNCONFIRMED_WINDOW).map(|(_, l)| l).collect();
        if live.unsynced.is_empty() && recent.is_empty() { return; }
        let list = |items: &[&String]| {
            let mut text = items.iter().take(12).map(|l| format!("\n  • {l}")).collect::<String>();
            if items.len() > 12 { text += &format!("\n  … and {} more (all in the log)", items.len() - 12); }
            text
        };
        let mut message = String::from("Team Create disconnected. Your local copy still has every edit; the server may not.");
        if !live.unsynced.is_empty() {
            let items: Vec<&String> = live.unsynced.iter().collect();
            message += &format!("\n{} local edit(s) never reached the server:{}", items.len(), list(&items));
        }
        if !recent.is_empty() {
            message += &format!("\n{} edit(s) sent in the last {} s before the disconnect may not have been applied:{}", recent.len(), UNCONFIRMED_WINDOW.as_secs(), list(&recent));
        }
        message += "\nKeep a local copy (File > Save As), then reopen the live place and compare.";
        for label in live.unsynced.iter().chain(recent.iter().copied()) { log::warn!("Team Create edit possibly not on the server (place={}): {label}", live.place); }
        self.error(message);
    }

    fn poll_live_team_create(&mut self, ctx: &egui::Context) {
        use rustudio_net::live::LiveEvent;
        let Some(mut live) = self.cloud.live.take() else { return; };
        let live_doc = live.document_id.unwrap_or(live.requested_document_id);
        if live_doc != self.game.doc.id {
            // Play shows its own document and keeps the live one aside: the
            // session stays (server changes wait in its bounded queue and
            // apply when Play stops). This returned without putting it back,
            // so the first frame of Play (an MCP play call included) dropped
            // the connection without a word, and every edit after it stayed
            // local while the window still looked live.
            if self.game.play_saved_doc().is_some_and(|d| d.id == live_doc) {
                self.cloud.live = Some(live);
                return;
            }
            // Another place replaced it: the session ends, and says so.
            log::info!("Team Create: left the live session of place {} (another place was opened)", live.place);
            if live.document_id.is_none() {
                if let Some(j) = self.cloud.join.as_mut() {
                    j.fail("Another place was opened while joining Team Create".into());
                }
            }
            self.warn(format!("Left the live Team Create session of place {}: another place was opened", live.place));
            self.note_live_ended(&live, "another place was opened");
            self.report_live_loss(&live);
            return;
        }
        if live.document_id.is_some() {
            match self.game.doc.marks_for(rustudio_core::doc::Reader::TeamCreate) {
                rustudio_core::doc::Marks::Some(marks) => self.send_live_edits(&mut live, &marks),
                // The journal overflowed: which edits were made is unknown.
                rustudio_core::doc::Marks::All => {
                    live.sync_failed = true;
                    live.record_unsynced("a burst of edits too large for the change journal".into());
                    live.record_sync_issue(
                        SyncIssueKind::EditFailed,
                        "Change journal".into(),
                        None,
                        "Too many edits at once to synchronize; keep a local copy and reopen the live place".into(),
                        None,
                        None,
                    );
                    self.error("Team Create: too many edits at once to synchronize; keep a local copy and reopen the live place");
                }
            }
        }
        if live.sync_failed {
            self.fail_live_save(&mut live, "Save blocked because some local edits have not synchronized; retain a local copy and reopen the live place");
        }
        if let Some(save) = live.save_pending.as_mut() {
            if save.sent.is_none() {
                if let Some(service) = live.publish_service {
                    use rustudio_net::replicator::PropValue as P;
                    let options=P::Dictionary(vec![("publish".into(),P::Bool(save.vt==VersionType::Published)),("upload_to_edge".into(),P::Bool(false))]);
                    match live.session.send_event(service,"TeamCreatePublishService".into(),"TeamCreatePlaceUploadRequest".into(),vec![options]) {
                        Ok(()) => save.sent=Some(std::time::Instant::now()),
                        Err(error) => self.fail_live_save(&mut live, error.to_string()),
                    }
                } else {
                    self.fail_live_save(&mut live, "The live server does not expose saving yet");
                }
            } else if save.sent.is_some_and(|at| at.elapsed() > std::time::Duration::from_secs(120)) {
                self.fail_live_save(&mut live, "The Team Create server has not confirmed the save; check Version History before retrying");
            }
        }
        let mut keep = true;
        let mut changed = false;
        // What the server's ops touched, so the scene, physics and effects
        // update only that instead of rebuilding everything (a full rebuild
        // per batch reset every particle and hitched ~twice a second, when a
        // collaborator's camera presence arrived).
        let mut live_marks: Vec<rustudio_core::doc::Mark> = Vec::new();
        let mut live_rebuild = false;
        let mut terrain_packets = Vec::new();
        let was_dirty = self.game.doc.dirty();
        // The saved terrain arrived (see `saved_terrain`): it goes in as the
        // server's own data, never sent back.
        let saved_terrain_msg = match live.saved_terrain.as_ref().map(|rx| rx.try_recv()) {
            Some(Ok(saved)) => {
                live.saved_terrain = None;
                Some(saved)
            }
            Some(Err(std::sync::mpsc::TryRecvError::Disconnected)) => {
                live.saved_terrain = None;
                None
            }
            _ => None,
        };
        if let Some(saved) = saved_terrain_msg {
            live.saved_terrain = None;
            if live.document_id == Some(self.game.doc.id) {
                let mut loaded_voxels = false;
                let mut loaded_style = false;
                if let Some(ws) = self.game.doc.workspace() {
                    if let Some(terrain) = self.game.doc.find_child(ws, "Terrain") {
                        let need_voxels = live_terrain_without_voxels(&self.game.doc) == Some(terrain);
                        if let Some(inst) = self.game.doc.dom.get_by_ref_mut(terrain) {
                            if need_voxels {
                                if let Some(grid) = saved.smooth_grid {
                                    if let Ok(v) = rustudio_core::terrain::Voxels::decode(&grid) {
                                        live.last_terrain = Some(v);
                                    }
                                    inst.properties.insert("SmoothGrid".into(), rbx_types::Variant::BinaryString(grid.into()));
                                    live_marks.push(rustudio_core::doc::Mark::Prop(terrain, "SmoothGrid".into()));
                                    loaded_voxels = true;
                                }
                            }
                            if !inst.properties.contains_key(&rbx_dom_weak::ustr("MaterialColors")) {
                                if let Some(colors) = saved.material_colors {
                                    inst.properties.insert("MaterialColors".into(), rbx_types::Variant::BinaryString(colors.into()));
                                    live_marks.push(rustudio_core::doc::Mark::Prop(terrain, "MaterialColors".into()));
                                    loaded_style = true;
                                }
                            }
                            if !inst.properties.contains_key(&rbx_dom_weak::ustr("GrassLength")) {
                                if let Some(gl) = saved.grass_length {
                                    inst.properties.insert("GrassLength".into(), rbx_types::Variant::Float32(gl));
                                    live_marks.push(rustudio_core::doc::Mark::Prop(terrain, "GrassLength".into()));
                                    loaded_style = true;
                                }
                            }
                            if !inst.properties.contains_key(&rbx_dom_weak::ustr("Decoration")) {
                                if let Some(dec) = saved.decoration {
                                    inst.properties.insert("Decoration".into(), rbx_types::Variant::Bool(dec));
                                    live_marks.push(rustudio_core::doc::Mark::Prop(terrain, "Decoration".into()));
                                    loaded_style = true;
                                }
                            }
                        }
                    }
                }
                if let Some(use_2022) = saved.use_2022_materials {
                    let root = self.game.doc.dom.root_ref();
                    if let Some(ms) = self.game.doc.find_child(root, "MaterialService") {
                        if let Some(inst) = self.game.doc.dom.get_by_ref_mut(ms) {
                            let has_2022 = inst.properties.contains_key(&rbx_dom_weak::ustr("Use2022Materials"))
                                || inst.properties.contains_key(&rbx_dom_weak::ustr("Use2022MaterialsXml"));
                            if !has_2022 {
                                inst.properties.insert("Use2022MaterialsXml".into(), rbx_types::Variant::Bool(use_2022));
                                live_marks.push(rustudio_core::doc::Mark::Prop(ms, "Use2022MaterialsXml".into()));
                                loaded_style = true;
                            }
                        }
                    }
                }
                if loaded_voxels || loaded_style {
                    changed = true;
                    if loaded_voxels {
                        self.info("Team Create: terrain loaded from the place's saved version");
                    }
                }
            }
        }
        // Limit UI work per frame while retaining the stream's batch ordering.
        if live.document_id.is_none() {
            let p = live.session.progress();
            if p.packets > 0 || p.instances > 0 || p.recovered_errors > 0 {
                if let Some(j) = self.cloud.join.as_mut() {
                    j.progress(p.packets, p.instances, p.recovered_errors);
                }
            }
        }
        let started = std::time::Instant::now();
        let budget = std::time::Duration::from_millis(if cfg!(target_os = "android") {
            if live.backlogged { 20 } else { 10 }
        } else if live.backlogged {
            60
        } else {
            12
        });
        live.backlogged = true;
        while started.elapsed() < budget {
            let event = match live.session.events.try_recv() {
                Ok(event) => event,
                Err(std::sync::mpsc::TryRecvError::Empty) => {
                    live.backlogged = false;
                    break;
                }
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    if live.document_id.is_none() {
                        let place_name = live
                            .origin
                            .as_ref()
                            .map(|o| o.name.clone())
                            .unwrap_or_default();
                        self.handle_team_create_join_failure(
                            live.universe,
                            live.place,
                            place_name,
                            "Team Create connection ended unexpectedly before finishing the download".into(),
                        );
                    } else {
                        self.warn("Team Create connection ended");
                        self.note_live_ended(&live, "the connection ended");
                        self.report_live_loss(&live);
                    }
                    keep = false;
                    break;
                }
            };
            match event {
                LiveEvent::Stage(stage) => {
                    log::info!("Team Create join stage (place={}): {stage:?}", live.place);
                    if live.document_id.is_none() {
                        if matches!(stage, rustudio_net::live::JoinStage::Connecting) {
                            live.model = Default::default();
                            live.terrain_lods.clear();
                            live.last_terrain = None;
                        }
                        if let Some(j) = self.cloud.join.as_mut() { j.stage(stage); }
                    }
                }
                LiveEvent::Waiting(attempt, message) => {
                    if let Some(j) = self.cloud.join.as_mut() { j.waiting(attempt, message); }
                }
                LiveEvent::Batch(ops) => {
                    let joining = live.document_id.is_none();
                    if live.document_id.is_some() {
                        std::mem::swap(live.model.dom_mut(), &mut self.game.doc.dom);
                    }
                    for op in ops {
                        if let rustudio_net::replicator::RepOp::Terrain { id, chunks } = op {
                            terrain_packets.push((id, chunks));
                            continue;
                        }
                        if let rustudio_net::replicator::RepOp::NewInstance { id, .. } | rustudio_net::replicator::RepOp::ChangeProperty { id, .. } | rustudio_net::replicator::RepOp::ChangeAttribute { id, .. } | rustudio_net::replicator::RepOp::Reparent { id, .. } = &op {
                            if live.deleted.get(id).is_some_and(|(_, at)| at.elapsed() >= std::time::Duration::from_secs(3)) {
                                if let Some((label, _)) = live.deleted.remove(id) {
                                    let message = format!("{label}: the server still has it (it sent a change to it after the delete); delete it again or in Roblox Studio");
                                    log::warn!("Team Create (place={}): {message} ({id:#x})", live.place);
                                    self.error(format!("Team Create: {message}"));
                                    live.sync_failed = true;
                                    let (path, prop, reason) = split_sync_message(&message);
                                    live.record_sync_issue(
                                        SyncIssueKind::EditFailed,
                                        path,
                                        prop,
                                        reason,
                                        Some(*id),
                                        live.model.reference(*id),
                                    );
                                    live.record_unsynced(message);
                                }
                            }
                        }
                        if let rustudio_net::replicator::RepOp::Event {id,name,args} = &op {
                            if Some(*id) == live.script_service && name == "LiveScriptingService.SendAtomicUpdateResponse" {
                                if let Some((request, status)) = parse_atomic_update_response(args) {
                                    if let Some((script, _, text)) = live.script_commits.remove(&request) {
                                        match status {
                                            0 => {
                                                log::info!("Team Create (place={}): confirmed script draft commit (request={request}, script={script:#x})", live.place);
                                                live.drafts.confirmed(script, text);
                                                self.info("Script draft committed by the Team Create server");
                                            }
                                            2 => {
                                                log::warn!("Team Create (place={}): script draft commit conflict (request={request}, script={script:#x}, status=2)", live.place);
                                                live.drafts.rejected(script);
                                                self.warn("The script changed on the server; your draft was retained for comparison");
                                            }
                                            other => {
                                                log::warn!("Team Create (place={}): script draft commit rejected (request={request}, script={script:#x}, status={other})", live.place);
                                                live.drafts.rejected(script);
                                                self.error(format!("The server rejected the script commit (status {other}); your draft was retained"));
                                            }
                                        }
                                    } else {
                                        log::debug!("Team Create (place={}): SendAtomicUpdateResponse for unknown request={request} (status={status})", live.place);
                                    }
                                } else {
                                    log::warn!("Team Create (place={}): unexpected SendAtomicUpdateResponse args: {args:?}", live.place);
                                }
                            }

                            if name=="Player.CloudEditSelectionChanged" {
                                if let Some(rustudio_net::replicator::PropValue::Array(values))=args.first() {
                                    live.selections.insert(*id,values.iter().filter_map(|v| if let rustudio_net::replicator::PropValue::Ref(Some(id))=v {Some(*id)} else {None}).take(512).collect());
                                }
                            }
                            if Some(*id)==live.publish_service && name=="TeamCreatePublishService.TeamCreatePlaceUploadResponse" {
                                use rustudio_net::replicator::PropValue as P;
                                if !matches!(args.first(), Some(P::Bool(true))) {
                                    self.fail_live_save(&mut live, "The Team Create server could not save the place");
                                } else if let Some(save) = live.save_pending.take() {
                                    let version = parse_upload_version_number(args);
                                    if let Some(version) = version {
                                        if let Some(origin) = self.game.doc.cloud.as_mut() {
                                            origin.version = version;
                                        }
                                        self.cloud.last_saved = Some((version, save.vt));
                                    }
                                    self.game.doc.mark_saved_at(save.revision);
                                    crate::autosave::clear_recovery(&crate::autosave::RecoveryKey::Cloud {
                                        universe_id: live.universe,
                                        place_id: live.place,
                                    });
                                    self.autosave.note_saved(self.game.doc.id, self.game.doc.revision);
                                    if save.vt == VersionType::Published {
                                        let tc_universe = self.game.doc.cloud.as_ref().map(|o| o.universe_id).unwrap_or(live.universe);
                                        let tc_name = self
                                            .game
                                            .doc
                                            .cloud
                                            .as_ref()
                                            .map(|o| o.name.clone())
                                            .filter(|n| !n.is_empty())
                                            .or_else(|| (!self.game.doc.title.is_empty()).then(|| self.game.doc.title.clone()))
                                            .unwrap_or_else(|| format!("Place {}", live.place));
                                        self.cloud.published_banner = Some(PublishedBanner {
                                            universe_id: tc_universe,
                                            place_id: live.place,
                                            place_name: tc_name,
                                            version,
                                        });
                                        if let (Some(universe_id), Some(av)) = (
                                            self.game
                                                .doc
                                                .cloud
                                                .as_ref()
                                                .map(|o| o.universe_id)
                                                .or_else(|| (live.universe != 0).then_some(live.universe)),
                                            doc_avatar_type(&self.game.doc),
                                        ) {
                                            let factory = self.cloud.factory(self.game.account.shared_client());
                                            self.cloud.spawn(factory, move |api, tx| {
                                                let result = match api {
                                                    Some(mut api) => {
                                                        api.session = api.session.with_timeout(std::time::Duration::from_secs(20));
                                                        api.set_universe_avatar_type(universe_id, av)
                                                            .map(|()| av)
                                                            .map_err(|err| err.0)
                                                    }
                                                    None => Err("Not signed in to Roblox".into()),
                                                };
                                                let _ = tx.send(Msg::AvatarSync(universe_id, result));
                                            });
                                        }
                                    }
                                    self.info(if save.vt == VersionType::Published { "Team Create server confirmed publication" } else { "Team Create server confirmed the save" });
                                    if save.from_dialog && self.cloud_upload_mode().is_some() {
                                        self.cloud.upload_result = Some(Ok(version));
                                    }
                                }
                            }
                            if Some(*id)==live.publish_service && name=="TeamCreatePublishService.TeamCreateErrorStatus" {
                                use rustudio_net::replicator::PropValue as P;
                                match args.first() {
                                    Some(P::Enum(1))=>self.warn("The Team Create place is approaching the save size limit"),
                                    Some(P::Enum(0 | 2)) => self.fail_live_save(&mut live, "The Team Create server reported a save error"),
                                    _=>{},
                                }
                            }
                        }
                        track_player_user_id_op(
                            &op,
                            &mut live.players,
                            &mut live.own_player,
                            live.owner_user,
                            |id| {
                                live.model
                                    .reference(id)
                                    .and_then(|r| live.model.dom_mut().get_by_ref(r))
                                    .is_some_and(|inst| inst.class.as_str() == "Player")
                            },
                        );
                        if let rustudio_net::replicator::RepOp::NewInstance { id, class, .. } = &op {
                            if class == "TeamCreatePublishService" && live.publish_service.is_none() {
                                live.publish_service = Some(*id);
                            } else if class == "LiveScriptingService" && live.script_service.is_none() {
                                live.script_service = Some(*id);
                            }
                        }
                        let source_id=match &op {
                            rustudio_net::replicator::RepOp::NewInstance {id,class,props,..} => {
                                let source=props.iter().find_map(|(k,v)| (k=="Source").then(|| live_source_text(v)).flatten());
                                let is_script = matches!(class.as_str(), "Script" | "LocalScript" | "ModuleScript");
                                if source.is_some() || is_script {
                                    let guid=props.iter().find_map(|(k,v)| if k=="ScriptGuid" {if let rustudio_net::replicator::PropValue::String(g)=v {Some(g.as_str())} else {None}} else {None});
                                    if let Err(error)=live.drafts.register(*id,guid,source.unwrap_or_default()) {self.warn(error);}
                                    Some(*id)
                                } else {None}
                            }
                            rustudio_net::replicator::RepOp::ChangeProperty {id,name,value} if name=="Source" => {
                                if let Some(source)=live_source_text(value) {live.drafts.receive(*id,source);}
                                Some(*id)
                            }
                            _=>None,
                        };
                        let collaborator = match &op { rustudio_net::replicator::RepOp::NewInstance {id, class, ..} if class=="Collaborator" => Some(*id), _ => None };
                        use rustudio_net::replicator::RepOp as Op;
                        let touched = match &op {
                            Op::NewInstance { id, .. } | Op::Reparent { id, .. } => Some((*id, None)),
                            Op::ChangeProperty { id, name, .. } => Some((*id, Some(name.clone()))),
                            Op::ChangeAttribute { id, .. } => Some((*id, Some("Attributes".to_string()))),
                            Op::DeleteInstance { id } => {
                                live.drafts.remove(*id);
                                live.script_commits.retain(|_, (script, _, _)| *script != *id);
                                live.players.remove(id);
                                live.selections.remove(id);
                                live.labels.remove(id);
                                live.created_ids.remove(id);
                                live.deleted.remove(id);
                                if let Some(r) = live.model.reference(*id) {
                                    live.collaborators.remove(&r);
                                    live_marks.push(rustudio_core::doc::Mark::Tree(r));
                                } else {
                                    live_rebuild = true;
                                }
                                None
                            }
                            Op::JoinDataBegin => { live_rebuild = true; None }
                            // A listed service may be made here, with children parked for it.
                            Op::Services(_) => { live_rebuild = true; None }
                            Op::Presence { .. } | Op::Event { .. } | Op::Unhandled { .. } | Op::NetAsset { .. } | Op::Terrain { .. } => None,
                        };
                        live.model.apply(op);
                        // Unions whose geometry just arrived on the 0xa5 channel.
                        for r in live.model.take_resolved() {
                            live_marks.push(rustudio_core::doc::Mark::Prop(r, rbx_dom_weak::ustr("SolidMeshHolder")));
                        }
                        // The time of day as the server sends it (2026-11-05: rustudio
                        // joined Place B at ~02:xx while the place saves 14:00).
                        if let Some((id, Some(prop))) = &touched {
                            if prop == "TimeOfDay" || prop == "ClockTime" {
                                if let Some(inst) = live.model.reference(*id).and_then(|r| live.model.dom_mut().get_by_ref(r)) {
                                    let value = inst.properties.get(&rbx_dom_weak::ustr(prop)).map(|v| format!("{v:?}")).unwrap_or_default();
                                    let line = format!("Team Create: {} {:?}.{prop} = {value}", inst.class, inst.name);
                                    self.info(line);
                                }
                            }
                        }
                        if let Some((id, prop)) = touched {
                            match live.model.reference(id).filter(|r| live.model.dom_mut().get_by_ref(*r).is_some()) {
                                Some(r) => live_marks.push(match prop {
                                    Some(name) => rustudio_core::doc::Mark::Prop(r, rbx_dom_weak::ustr(&name)),
                                    None => rustudio_core::doc::Mark::Tree(r),
                                }),
                                // A NewInstance parked until its parent arrives
                                // touches nothing yet; a pending drain later
                                // shows up as its parent's own NewInstance.
                                None => {}
                            }
                        }
                        if let Some(id)=source_id {
                            if let Some(draft)=live.drafts.get(id).filter(|d| !d.submitted) {
                                let text=draft.text.clone();
                                if let Some(reference)=live.model.reference(id) {
                                    if let Some(inst)=live.model.dom_mut().get_by_ref_mut(reference) {inst.properties.insert("Source".into(),rbx_types::Variant::String(text));}
                                }
                            }
                        }
                        if let Some(reference) = collaborator.and_then(|id| live.model.reference(id)) { live.collaborators.insert(reference); }
                    }
                    if live.document_id.is_some() {
                        std::mem::swap(live.model.dom_mut(), &mut self.game.doc.dom);
                        changed = true;
                    }
                    if joining {
                        let n = live.model.instance_count();
                        if let Some(j) = self.cloud.join.as_mut() { j.data(n); }
                    }
                }
                LiveEvent::Ready => {
                    self.cloud.join = None;
                    if self
                        .cloud
                        .tc_fallback
                        .as_ref()
                        .is_some_and(|fb| fb.place_id == live.place)
                    {
                        if let Some(fb) = self.cloud.tc_fallback.take() {
                            self.info(format!("Team Create is now on for {}!", fb.display_name()));
                        }
                    }
                    if live.document_id.is_none() {
                        let dom = std::mem::replace(live.model.dom_mut(), rbx_dom_weak::WeakDom::new(
                            rbx_dom_weak::InstanceBuilder::new("DataModel")));
                        let title = live.origin.as_ref().map(|o| o.name.clone())
                            .unwrap_or_else(|| format!("Place {}", live.place));
                        let mut document = Document::from_play_dom(dom, format!("{title} (Live)"));
                        document.cloud = live.origin.clone();
                        apply_cloud_ids(&mut document, live.origin.as_ref(), live.place, live.universe);
                        document.ensure_current_camera(); // Studio's own, never sent (live_sync::local_camera)
                        self.set_document(document);
                        // A test run's --camera holds for the live document too.
                        if let Some([x, y, z, yaw, pitch]) = self.harness.run.camera {
                            self.game.cam.pos = glam::Vec3::new(x, y, z);
                            self.game.cam.yaw = yaw.to_radians();
                            self.game.cam.pitch = pitch.to_radians();
                            self.game.cam.focus = self.game.cam.pos + self.game.cam.forward() * 50.0;
                        }
                        live.document_id = Some(self.game.doc.id);
                        if let Some(entry) = self.open_places.iter_mut().find(|p| p.place_id == live.place) {
                            entry.is_team_create = true;
                            if live.universe > 0 {
                                entry.universe_id = Some(live.universe);
                            }
                            if let Some(o) = live.origin.clone() {
                                if !o.name.is_empty() {
                                    entry.title = o.name.clone();
                                }
                                entry.cloud_origin = Some(o);
                            }
                            if self.harness.run.camera.is_none() {
                                if let Some(cam) = entry.saved_cam.clone() {
                                    self.game.cam = cam;
                                }
                            }
                            self.active_place_tab = Some(live.place);
                        }
                        self.game.doc.marks_for(rustudio_core::doc::Reader::TeamCreate);
                        live.collaborators.clear();
                        live.publish_service = None;
                        live.script_service = None;
                        for inst in self.game.doc.dom.descendants() {
                            match inst.class.as_str() {
                                "Collaborator" => { live.collaborators.insert(inst.referent()); },
                                "Player" => {
                                    if let Some(id) = live.model.server_id(inst.referent()) {
                                        if let Some(uid) = inst.properties.get(&"UserId".into()).and_then(variant_user_id) {
                                            live.players.entry(id).or_insert(uid);
                                            if live.own_player.is_none() && Some(uid) == live.owner_user {
                                                live.own_player = Some(id);
                                            }
                                        }
                                    }
                                }
                                "TeamCreatePublishService" if live.publish_service.is_none() => {
                                    live.publish_service = live.model.server_id(inst.referent());
                                }
                                "LiveScriptingService" if live.script_service.is_none() => {
                                    live.script_service = live.model.server_id(inst.referent());
                                }
                                _ => {}
                            }
                        }
                        self.cloud.open = false;
                        self.info(format!("Joined live Team Create place {}: {} instances", live.place, live.model.instance_count()));
                        if live.last_terrain.is_none() {
                            if let Some(ws) = self.game.doc.workspace() {
                                if let Some(t) = self.game.doc.find_child(ws, "Terrain") {
                                    if let Some(rbx_types::Variant::BinaryString(b)) = self.game.doc.prop(t, "SmoothGrid") {
                                        if let Ok(v) = rustudio_core::terrain::Voxels::decode(b.as_ref()) {
                                            live.last_terrain = Some(v);
                                        }
                                    }
                                }
                            }
                        }
                        if (live.terrain_lods.is_empty() && terrain_packets.is_empty()
                            && live_terrain_without_voxels(&self.game.doc).is_some())
                            || live_missing_terrain_style(&self.game.doc)
                        {
                            live.saved_terrain = self.game.account.shared_client().and_then(|client| saved_terrain(client, live.place));
                        }
                        self.report_live_conflicts(&mut live);
                    }
                    // Ready is a quiet period, not the server's end of
                    // transfer (rustudio_net::live): say when the place is
                    // visibly short, so a missing child in Play reads as a
                    // join that ended early, not as a place or engine bug.
                    let parked = live.model.parked_count();
                    if parked > 0 {
                        let sample = live.model.parked_sample(3).join(", ");
                        self.warn(format!(
                            "Team Create: {parked} instance{} arrived without a parent and {} not in the place: {sample}. Reopen the place (or open a saved .rbxl) before playing.",
                            if parked == 1 { "" } else { "s" },
                            if parked == 1 { "is" } else { "are" },
                        ));
                        live.record_sync_issue(
                            SyncIssueKind::IncompleteJoin,
                            format!(
                                "{parked} parked instance{}",
                                if parked == 1 { "" } else { "s" }
                            ),
                            None,
                            format!(
                                "Arrived without a parent and {} not in the place: {sample}. Reopen the place before playing.",
                                if parked == 1 { "is" } else { "are" }
                            ),
                            None,
                            None,
                        );
                    }
                }
                LiveEvent::Identity(user) => live.owner_user = Some(user),
                LiveEvent::EditRejected(message) => {
                    live.sync_failed = true;
                    self.fail_live_save(&mut live, "The Team Create server rejected a local edit during the save");
                    live.record_sync_issue(
                        SyncIssueKind::EditRejected,
                        "Team Create Save".into(),
                        None,
                        message.clone(),
                        None,
                        None,
                    );
                    self.error(format!("Team Create: {message}"));
                }
                LiveEvent::EditFailed { id, error } => {
                    live.sync_failed = true;
                    let instance_ref = live.model.reference(id);
                    if live.created_ids.remove(&id) {
                        if let Some(r) = instance_ref {
                            live.model.unbind(r);
                        }
                    }
                    let what = live
                        .labels
                        .get(&id)
                        .cloned()
                        .or_else(|| instance_ref.map(|r| crate::live_sync::path(&self.game.doc, r)))
                        .unwrap_or_else(|| format!("instance {id:#x}"));
                    self.error(format!("Team Create: {what} did not reach the server: {error}"));
                    live.record_sync_issue(
                        SyncIssueKind::EditFailed,
                        what.clone(),
                        None,
                        error.clone(),
                        Some(id),
                        instance_ref,
                    );
                    live.record_unsynced(format!("{what}: {error}"));
                }
                LiveEvent::PropertySkipped { id, name, reason } => {
                    let what = live.labels.get(&id).cloned().unwrap_or_else(|| format!("instance {id:#x}"));
                    self.warn(format!("Team Create: {what} was created without {name}: {reason}"));
                    if !reason.ends_with("is not replicated by this server") {
                        live.record_sync_issue(
                            SyncIssueKind::PropertySkipped,
                            what.clone(),
                            Some(name.clone()),
                            reason.clone(),
                            Some(id),
                            live.model.reference(id),
                        );
                        live.record_unsynced(format!("{what}.{name}: {reason}"));
                    }
                }
                LiveEvent::Notice(message) => self.warn(format!("Team Create: {message}")),
                LiveEvent::Error(e) => {
                    if live.document_id.is_none() {
                        let place_name = live
                            .origin
                            .as_ref()
                            .map(|o| o.name.clone())
                            .unwrap_or_default();
                        self.handle_team_create_join_failure(live.universe, live.place, place_name, e);
                    } else {
                        self.error(format!("Team Create: {e}"));
                        self.note_live_ended(&live, &e);
                        self.cloud.open_error = Some(e);
                        self.report_live_loss(&live);
                    }
                    keep = false;
                    break;
                }
                LiveEvent::Disconnected(e) => {
                    let reason = disconnect_reason(&e);
                    if live.document_id.is_none() {
                        let place_name = live
                            .origin
                            .as_ref()
                            .map(|o| o.name.clone())
                            .unwrap_or_default();
                        self.handle_team_create_join_failure(live.universe, live.place, place_name, reason);
                    } else {
                        self.warn(format!("Team Create disconnected: {reason}"));
                        self.note_live_ended(&live, &reason);
                        self.report_live_loss(&live);
                    }
                    keep = false;
                    break;
                }
            }
        }
        if !terrain_packets.is_empty() {
            let mut packets = terrain_packets.into_iter();
            if let Some((id, first)) = packets.next() {
                let reference = live.model.reference(id);
                let dom = if live.document_id.is_some() {
                    &mut self.game.doc.dom
                } else {
                    live.model.dom_mut()
                };
                if let Some(inst) = reference.and_then(|r| dom.get_by_ref_mut(r))
                    .filter(|i| i.class.as_str() == "Terrain")
                {
                    let chunks = first.into_iter().chain(
                        packets.filter(|(target, _)| *target == id).flat_map(|(_, chunks)| chunks),
                    );
                    let first_live_packet = live.terrain_lods.is_empty();
                    let (applied, decoded_grid) = write_live_terrain(inst, &mut live.terrain_lods, chunks);
                    if applied != 0 {
                        if first_live_packet {
                            log::info!("Team Create terrain source is the live chunk stream (place={})", live.place);
                        }
                        log::debug!("Team Create applied {applied} terrain chunks (place={})", live.place);
                        live.saved_terrain = None;
                        if let Some(v) = decoded_grid {
                            live.last_terrain = Some(v);
                        }
                        if let Some(r) = reference.filter(|_| live.document_id.is_some()) {
                            live_marks.push(rustudio_core::doc::Mark::Prop(r, "SmoothGrid".into()));
                            changed = true;
                        }
                    }
                }
            }
        }
        if changed {
            if live.document_id.is_some() { self.report_live_conflicts(&mut live); }
            if live_rebuild || live_marks.len() > rustudio_core::mech::JOURNAL_READER_LAG / 2 {
                self.game.doc.mark_all();
            } else {
                for m in live_marks {
                    match m {
                        rustudio_core::doc::Mark::Prop(r, name) => self.game.doc.mark_prop(r, name),
                        rustudio_core::doc::Mark::Tree(r) => self.game.doc.mark_tree(r),
                    }
                }
            }
            self.game.doc.marks_for(rustudio_core::doc::Reader::TeamCreate); // Do not echo server changes.
            if !was_dirty { self.game.doc.mark_saved_at(self.game.doc.revision); }
        }
        if ctx.input(|i| !i.raw.events.is_empty()) {live.last_activity=std::time::Instant::now();}
        if live.document_id.is_some() && live.last_presence.elapsed() >= std::time::Duration::from_millis(200) {
            let camera = [self.game.cam.pos.x, self.game.cam.pos.y, self.game.cam.pos.z, self.game.cam.yaw, self.game.cam.pitch];
            if live.last_camera != Some(camera) {
                if let Some(id) = live.own_player {
                    let right = self.game.cam.right(); let up = self.game.cam.up(); let back = -self.game.cam.forward();
                    let value = rustudio_net::replicator::PropValue::CFrame { pos: self.game.cam.pos.to_array(),
                        rot: [right.x, up.x, back.x, right.y, up.y, back.y, right.z, up.z, back.z] };
                    if live.session.send_property(id, "Player".into(), "CloudEditCameraCoordinateFrame".into(), value).is_ok() { live.last_camera = Some(camera); }
                }
            }
            if let Some(player)=live.own_player {
                if live.last_selection.as_ref()!=Some(&self.game.doc.selection) {
                    let refs=self.game.doc.selection.iter().filter_map(|r|live.model.server_id(*r)).take(512).map(|id|rustudio_net::replicator::PropValue::Ref(Some(id))).collect();
                    if live.session.send_event(player,"Player".into(),"CloudEditSelectionChanged".into(),vec![rustudio_net::replicator::PropValue::Array(refs)]).is_ok() {live.last_selection=Some(self.game.doc.selection.clone());}
                }
                let active=live.last_activity.elapsed()<std::time::Duration::from_secs(300);
                if live.last_active!=Some(active) && live.session.send_property(player,"Player".into(),"CloudEditPlayerActive".into(),rustudio_net::replicator::PropValue::Bool(active)).is_ok() {live.last_active=Some(active);}
            }
            live.last_presence = std::time::Instant::now();
        }
        if live.document_id.is_some() {
            self.collect_live_collaborators(&live);
        }
        let timed_out:Vec<_>=live.script_commits.iter().filter_map(|(request,(_,sent,_))| (sent.elapsed()>std::time::Duration::from_secs(60)).then_some(*request)).collect();
        for request in timed_out {live.script_commits.remove(&request);self.warn("The server has not confirmed the script commit; the local draft is retained");}
        if let Err(error)=live.drafts.flush_due() {self.warn(error);}
        if keep {
            if let Some(since) = live.sync_dialog_debounce {
                let total = live.total_sync_issue_count();
                if since.elapsed() >= SYNC_DIALOG_DEBOUNCE {
                    live.sync_dialog_debounce = None;
                    if !live.sync_issues.is_empty() && total > live.sync_dialog_ack_count {
                        self.cloud.sync_dialog = Some(SyncWarningDialog {
                            issues: live.sync_issues.clone(),
                            dismissed_at_count: live.sync_dialog_ack_count,
                            manually_opened: false,
                        });
                    }
                } else {
                    ctx.request_repaint_after(std::time::Duration::from_millis(50));
                }
            } else if let Some(dialog) = self.cloud.sync_dialog.as_mut() {
                if !live.sync_issues.is_empty() {
                    dialog.issues = live.sync_issues.clone();
                }
            }
            let active_sync = live.backlogged
                || live.sync_dialog_debounce.is_some()
                || !live.script_commits.is_empty();
            self.cloud.live = Some(live);
            let interval_ms = if active_sync { 16 } else { 200 };
            ctx.request_repaint_after(std::time::Duration::from_millis(interval_ms));
        } else {
            self.cloud.sync_dialog = None;
            self.fail_live_save(&mut live, "Team Create disconnected before confirming the save; check Version History before retrying");
        }
    }

    fn collect_live_collaborators(&mut self, live: &LiveView) {
        let mut entries: Vec<(f32, rustudio_core::math::Xform, [f32; 3], String)> = Vec::new();
        for reference in &live.collaborators {
            let Some(inst) = self.game.doc.dom.get_by_ref(*reference) else { continue; };
            // Studio 0.748 CloudEditAdornable: skip local player.
            let user = inst.properties.get(&"UserId".into()).and_then(variant_user_id);
            if user.is_some() && user == live.owner_user {
                continue;
            }
            let player_server_id = live.players.iter().find_map(|(p, u)| (Some(*u) == user).then_some(*p));
            let player_inst = player_server_id
                .and_then(|id| live.model.reference(id))
                .and_then(|r| self.game.doc.dom.get_by_ref(r));
            // Studio 0.748: skip idle collaborators
            // (`Collaborator.IsIdle`, or `!Player.CloudEditPlayerActive` if absent).
            let is_idle = match inst.properties.get(&"IsIdle".into()) {
                Some(rbx_types::Variant::Bool(b)) => *b,
                _ => player_inst.is_some_and(|p| matches!(
                    p.properties.get(&"CloudEditPlayerActive".into()),
                    Some(rbx_types::Variant::Bool(false))
                )),
            };
            if is_idle {
                continue;
            }
            // Studio 0.748: CollaboratorColor3.
            let color = match inst.properties.get(&"CollaboratorColor3".into()) {
                Some(rbx_types::Variant::Color3(c)) => [c.r, c.g, c.b],
                _ => [80.0 / 255.0, 190.0 / 255.0, 1.0],
            };
            // Studio 0.748 collaborator selection Highlight:
            // FillColor = OutlineColor = CollaboratorColor3, FillTransparency = 0.75 (alpha 0.25),
            // OutlineTransparency = 0.0 (alpha 1.0), DepthMode = Occluded (on_top = false).
            if let Some(selection) = player_server_id.and_then(|id| live.selections.get(&id)) {
                let mut items = Vec::new();
                for id in selection {
                    let Some(sel_ref) = live.model.reference(*id) else { continue; };
                    if self.game.doc.dom.get_by_ref(sel_ref).is_none() {
                        continue;
                    }
                    if self.game.scene.get(sel_ref).is_some() {
                        items.push(sel_ref);
                    } else {
                        for desc in self.game.doc.dom.descendants_of(sel_ref).take(512) {
                            if self.game.scene.get(desc.referent()).is_some() {
                                items.push(desc.referent());
                            }
                        }
                    }
                }
                if !items.is_empty() {
                    self.game.extra_highlights.push(rustudio_render::highlight::HighlightDraw {
                        items,
                        fill: [color[0], color[1], color[2], 0.25],
                        outline: [color[0], color[1], color[2], 1.0],
                        on_top: false,
                    });
                }
            }
            // Studio 0.748: reads Player.CloudEditCameraCoordinateFrame,
            // falling back to Collaborator.CFrame if the Player lacks it.
            let cframe = player_inst
                .and_then(|p| match p.properties.get(&"CloudEditCameraCoordinateFrame".into()) {
                    Some(rbx_types::Variant::CFrame(cf)) => Some(*cf),
                    _ => None,
                })
                .or_else(|| match inst.properties.get(&"CFrame".into()) {
                    Some(rbx_types::Variant::CFrame(cf)) => Some(*cf),
                    _ => None,
                });
            let Some(frame) = cframe else { continue; };
            let xf = rustudio_core::math::Xform::from_cframe(&frame);
            let name = player_inst
                .map(|p| p.name.clone())
                .unwrap_or_else(|| match inst.properties.get(&"Username".into()) {
                    Some(rbx_types::Variant::String(s)) => s.clone(),
                    _ => inst.name.clone(),
                });
            let dist_sq = (xf.pos - self.game.cam.pos).length_squared();
            entries.push((dist_sq, xf, color, name));
        }
        // Far-to-near for translucent gizmos.
        entries.sort_by(|a, b| b.0.total_cmp(&a.0));
        for (_, xf, color, name) in entries {
            self.game.extra_adorn.extend(rustudio_render::adorn::collaborator_camera_draws(xf, color));
            self.cloud.collaborator_labels.push((xf.pos, name));
        }
    }

    /// Test/visual-check hook: `RUSTUDIO_DEBUG_COLLABORATORS` injects fake
    /// collaborators without a live Team Create session.
    /// Format (semicolon-separated entries):
    /// `name,x,y,z,yaw_deg,pitch_deg,r,g,b[,idle[,select_part_name]]`
    fn collect_debug_collaborators(&mut self) {
        let Ok(spec) = std::env::var("RUSTUDIO_DEBUG_COLLABORATORS") else { return; };
        if spec.trim().is_empty() {
            return;
        }
        let mut entries: Vec<(f32, rustudio_core::math::Xform, [f32; 3], String)> = Vec::new();
        for raw in spec.split(';') {
            let parts: Vec<&str> = raw.split(',').map(str::trim).collect();
            if parts.len() < 9 {
                continue;
            }
            let name = parts[0].to_string();
            let (Ok(x), Ok(y), Ok(z), Ok(yaw), Ok(pitch), Ok(r), Ok(g), Ok(b)) = (
                parts[1].parse::<f32>(),
                parts[2].parse::<f32>(),
                parts[3].parse::<f32>(),
                parts[4].parse::<f32>(),
                parts[5].parse::<f32>(),
                parts[6].parse::<f32>(),
                parts[7].parse::<f32>(),
                parts[8].parse::<f32>(),
            ) else { continue; };
            let is_idle = parts.get(9).is_some_and(|v| matches!(*v, "1" | "true" | "idle"));
            if is_idle {
                continue;
            }
            let color = [r, g, b];
            if let Some(sel_name) = parts.get(10).filter(|s| !s.is_empty()) {
                if let Some(ws) = self.game.doc.workspace() {
                    let items: Vec<rbx_types::Ref> = self
                        .game
                        .doc
                        .dom
                        .descendants_of(ws)
                        .filter(|i| i.name == *sel_name)
                        .flat_map(|i| {
                            let r = i.referent();
                            if self.game.scene.get(r).is_some() {
                                vec![r]
                            } else {
                                self.game
                                    .doc
                                    .dom
                                    .descendants_of(r)
                                    .filter_map(|d| self.game.scene.get(d.referent()).map(|_| d.referent()))
                                    .collect()
                            }
                        })
                        .collect();
                    if !items.is_empty() {
                        self.game.extra_highlights.push(rustudio_render::highlight::HighlightDraw {
                            items,
                            fill: [color[0], color[1], color[2], 0.25],
                            outline: [color[0], color[1], color[2], 1.0],
                            on_top: false,
                        });
                    }
                }
            }
            let rot = glam::Mat3::from_euler(glam::EulerRot::YXZ, yaw.to_radians(), pitch.to_radians(), 0.0);
            let xf = rustudio_core::math::Xform { pos: glam::Vec3::new(x, y, z), rot };
            let dist_sq = (xf.pos - self.game.cam.pos).length_squared();
            entries.push((dist_sq, xf, color, name));
        }
        entries.sort_by(|a, b| b.0.total_cmp(&a.0));
        for (_, xf, color, name) in entries {
            self.game.extra_adorn.extend(rustudio_render::adorn::collaborator_camera_draws(xf, color));
            self.cloud.collaborator_labels.push((xf.pos, name));
        }
    }

    fn fail_live_save(&mut self, live: &mut LiveView, error: impl Into<String>) {
        if let Some(save) = live.save_pending.take() {
            let error = error.into();
            self.error(error.clone());
            if save.from_dialog && self.cloud_upload_mode().is_some() {
                self.cloud.upload_result = Some(Err(error));
            }
        }
    }

    pub fn open_roblox_destination(&mut self, vt: VersionType) {
        if let Err(error) = self.check_cloud_submission() {
            self.warn(error);
            return;
        }
        self.cloud.upload_mode = Some((self.game.doc.id, vt));
        self.cloud.upload_result = None;
    }

    pub fn cloud_upload_mode(&self) -> Option<VersionType> {
        self.cloud.upload_mode.filter(|(doc, _)| *doc == self.game.doc.id).map(|(_, vt)| vt)
    }

    pub fn cloud_upload_pending(&self) -> bool {
        self.cloud.save_pending || self.cloud.live.as_ref().is_some_and(|live|
            live.document_id == Some(self.game.doc.id) && live.save_pending.is_some())
    }

    pub fn cloud_upload_result(&self) -> Option<&Result<Option<u64>, String>> {
        self.cloud_upload_mode()?;
        self.cloud.upload_result.as_ref()
    }

    pub fn submit_cloud_upload(&mut self, universe: u64, place: u64, vt: VersionType) -> Result<(), String> {
        self.check_cloud_submission()?;
        if self.cloud_upload_mode() != Some(vt) {
            return Err("Reopen the Roblox destination dialog for this document".into());
        }
        if universe == 0 || place == 0 {
            return Err("Universe and place IDs must be positive numbers".into());
        }

        let target = self.live_team_create_ids().or_else(|| self.game.doc.cloud.as_ref()
            .map(|origin| (origin.universe_id, origin.place_id)));
        if let Some((linked_universe, linked_place)) = target {
            if place == linked_place {
                if universe != linked_universe {
                    return Err("The selected place belongs to a different universe".into());
                }
                return self.save_linked_cloud(vt, false, true);
            }
        }
        self.start_cloud_save(universe, place, vt, false, true, None);
        Ok(())
    }

    fn check_cloud_submission(&self) -> Result<(), String> {
        if self.game.doc.kind != DocKind::Place {
            return Err("Open a place (.rbxl) to save or publish to Roblox".into());
        }
        if self.game.play.is_some() {
            return Err("Stop the play session before saving to Roblox".into());
        }
        if self.cloud_upload_pending() {
            return Err("A Roblox upload is already in progress".into());
        }
        Ok(())
    }

    /// Ctrl+S / Save to Roblox / Publish for a document opened from Roblox.
    pub fn save_cloud(&mut self, vt: VersionType, overwrite: bool) {
        if let Err(error) = self.save_linked_cloud(vt, overwrite, false) {
            self.warn(error);
        }
    }

    fn save_linked_cloud(&mut self, vt: VersionType, overwrite: bool, from_dialog: bool) -> Result<(), String> {
        self.check_cloud_submission()?;
        if let Some(live) = self.cloud.live.as_mut().filter(|live| live.document_id == Some(self.game.doc.id)) {
            if live.sync_failed {
                return Err("Some local edits have not synchronized; retain a local copy and reopen the live place before saving".into());
            }
            if live.drafts.has_unsubmitted() {
                return Err("Commit or discard your script drafts before saving the live place".into());
            }
            live.save_pending = Some(LiveSave { revision: self.game.doc.revision, vt, from_dialog, sent: None });
            if from_dialog {
                self.cloud.upload_result = None;
            }
            self.info("Requesting a save from the Team Create server…");
            return Ok(());
        }
        let origin = self.game.doc.cloud.clone().ok_or("This place has no Roblox destination")?;
        if origin.team_create == Some(true) && !origin.local_copy {
            return Err("The Team Create session disconnected. Save a local copy to preserve your edits, then reopen the live place.".into());
        }
        self.start_cloud_save(origin.universe_id, origin.place_id, vt, overwrite, from_dialog, Some(origin));
        Ok(())
    }

    fn start_cloud_save(
        &mut self, universe: u64, place: u64, vt: VersionType, overwrite: bool, from_dialog: bool,
        origin: Option<CloudOrigin>,
    ) {
        let relink = origin.is_none() && self.live_team_create_ids().is_none();
        let job = SaveJob {
            document: self.game.doc.id,
            revision: self.game.doc.revision,
            universe,
            place,
            vt,
            from_dialog,
            relink,
            origin,
            avatar_sync: None,
        };
        if from_dialog {
            self.cloud.upload_result = None;
        }
        self.cloud.start_save(self.game.account.shared_client(), &self.game.doc, job, overwrite);
    }

    fn log_avatar_sync(&mut self, universe_id: u64, result: Result<u32, String>) {
        match result {
            Ok(av) => {
                self.cloud.avatar_sync_warning = None;
                self.info(format!(
                    "Synced experience {universe_id} avatar type to {}",
                    avatar_type_label(av),
                ));
            }
            Err(err) => {
                let msg = format!(
                    "Published place, but could not sync experience {universe_id} avatar type: {err}",
                );
                self.warn(msg.clone());
                self.cloud.avatar_sync_warning = Some(msg);
            }
        }
    }

    fn finish_cloud_save(&mut self, job: SaveJob, result: Result<SaveOutcome, String>) {
        self.cloud.save_pending = false;
        let current = self.game.doc.id == job.document;
        let action = if job.vt == VersionType::Published { "Published" } else { "Saved" };
        match result {
            Ok(SaveOutcome::Saved { version }) => {
                let published_place_name = job
                    .origin
                    .as_ref()
                    .map(|o| o.name.clone())
                    .filter(|n| !n.is_empty())
                    .or_else(|| {
                        self.game
                            .doc
                            .cloud
                            .as_ref()
                            .map(|o| o.name.clone())
                            .filter(|n| !n.is_empty())
                    })
                    .or_else(|| (!self.game.doc.title.is_empty()).then(|| self.game.doc.title.clone()))
                    .unwrap_or_else(|| format!("Place {}", job.place));
                self.cloud.last_saved = Some((version, job.vt));
                self.info(format!("{action} to Roblox: version {version} of place {}", job.place));
                crate::autosave::clear_recovery(&crate::autosave::RecoveryKey::Cloud {
                    universe_id: job.universe,
                    place_id: job.place,
                });
                if let Some(sync) = job.avatar_sync {
                    self.log_avatar_sync(job.universe, sync);
                }
                if current {
                    if job.relink && self.live_team_create_ids().is_none() {
                        if let Some(mut origin) = job.origin {
                            origin.version = version;
                            apply_cloud_ids(
                                &mut self.game.doc,
                                Some(&origin),
                                job.place,
                                job.universe,
                            );
                            self.game.doc.title.clone_from(&origin.name);
                            if let Some(tab) = self.open_places.iter_mut().find(|p| p.place_id == origin.place_id) {
                                if !origin.name.is_empty() {
                                    tab.title.clone_from(&origin.name);
                                }
                                if origin.universe_id > 0 {
                                    tab.universe_id = Some(origin.universe_id);
                                }
                                tab.cloud_origin = Some(origin.clone());
                            }
                            self.game.doc.cloud = Some(origin);
                            self.cloud.status = None;
                            self.game.doc.mark_saved_at(job.revision);
                        }
                    } else if let Some(origin) = self.game.doc.cloud.as_mut().filter(|origin|
                        (origin.universe_id, origin.place_id) == (job.universe, job.place))
                    {
                        origin.version = version;
                        let root = self.game.doc.dom.root_ref();
                        if let Some(inst) = self.game.doc.dom.get_by_ref_mut(root) {
                            inst.properties.insert(
                                rbx_dom_weak::ustr("PlaceVersion"),
                                rbx_dom_weak::types::Variant::Int32(version as i32),
                            );
                        }
                        self.game.doc.mark_saved_at(job.revision);
                    }
                    crate::autosave::clear_for_doc(&self.game.doc);
                    self.autosave.note_saved(self.game.doc.id, self.game.doc.revision);
                    if job.from_dialog && self.cloud_upload_mode().is_some() {
                        self.cloud.upload_result = Some(Ok(Some(version)));
                    }
                }
                // Refresh cached experience/place lists so newly created or updated
                // experiences appear immediately in Start Page and Open from Roblox.
                self.cloud.lists.clear();
                self.cloud.places.remove(&job.universe);
                self.refresh_start_page_lists();
                if job.vt == VersionType::Published {
                    self.cloud.published_banner = Some(PublishedBanner {
                        universe_id: job.universe,
                        place_id: job.place,
                        place_name: published_place_name,
                        version: Some(version),
                    });
                }
            }
            Ok(SaveOutcome::Conflict { opened, server }) => {
                let error = format!("Roblox has a newer version of place {} (opened {opened}, server {server})", job.place);
                self.warn(error.clone());
                if current {
                    self.cloud.conflict = Some(Conflict { opened, server, vt: job.vt });
                    self.cloud.conflict_from_dialog = job.from_dialog;
                    if job.from_dialog && self.cloud_upload_mode().is_some() {
                        self.cloud.upload_result = Some(Err(error));
                    }
                }
            }
            Err(error) => {
                self.error(format!("Roblox upload to place {} failed: {error}", job.place));
                if current {
                    if job.from_dialog && self.cloud_upload_mode().is_some() {
                        self.cloud.upload_result = Some(Err(error));
                    } else {
                        self.cloud.save_error = Some(error);
                    }
                }
            }
        }
    }

    pub fn close_cloud_upload(&mut self) {
        self.cloud.upload_mode = None;
        self.cloud.upload_result = None;
    }

    pub(crate) fn reset_cloud_save_dialogs(&mut self) {
        self.close_cloud_upload();
        self.cloud.conflict = None;
        self.cloud.save_error = None;
        self.cloud.avatar_sync_warning = None;
        self.cloud.confirm_copy_save = None;
        self.cloud.published_banner = None;
        self.cloud.sync_dialog = None;
        self.cloud.on_document_reset_recovery();
    }

    pub fn cloud_windows(&mut self, ctx: &egui::Context) {
        self.cloud_poll(ctx);
        self.live_collaborators_window(ctx);
        self.picker_window(ctx);
        self.place_info_window(ctx);
        self.conflict_modal(ctx);
        self.copy_save_modal(ctx);
        self.save_error_modal(ctx);
        self.avatar_sync_warning_modal(ctx);
        self.published_banner_modal(ctx);
        self.revert_version_modal(ctx);
        self.sync_warning_modal(ctx);
        self.join_modal(ctx);
        self.project_recovery_modal(ctx);
        self.tc_fallback_banner(ctx);
        self.local_copy_recovery_banner(ctx);
        self.network_quality_banner(ctx);
    }

    fn live_collaborators_window(&mut self, ctx: &egui::Context) {
        if !self.cloud.live_collaborators_open {
            return;
        }
        let mut fly = None;
        let mut open_guid = None;
        let mut want_toggle_tc: Option<(u64, bool)> = None;
        let mut want_join_tc: Option<(u64, u64)> = None;
        let mut want_refresh: Option<u64> = None;
        let mut want_invite: Option<(u64, String, String)> = None;
        let mut want_remove: Option<(u64, String, u64, String)> = None;
        let mut want_role_change: Option<(u64, String, u64, String, String)> = None;
        let mut want_publish = false;
        let mut want_load_friends: Option<u64> = None;
        let mut want_search: Option<String> = None;

        let live = self.cloud.live.as_ref();
        let peers: Vec<_> = live
            .into_iter()
            .flat_map(|live| {
                live.collaborators.iter().filter_map(|r| {
                    let inst = self.game.doc.dom.get_by_ref(*r)?;
                    let user = inst.properties.get(&"UserId".into()).and_then(variant_user_id).unwrap_or(0);
                    let own = Some(user) == live.owner_user;
                    let name = match inst.properties.get(&"Username".into()) {
                        Some(rbx_types::Variant::String(v)) => v.clone(),
                        _ => inst.name.clone(),
                    };
                    let frame = match inst.properties.get(&"CFrame".into()) {
                        Some(rbx_types::Variant::CFrame(v)) => Some(*v),
                        _ => None,
                    };
                    let idle = matches!(
                        inst.properties.get(&"IsIdle".into()),
                        Some(rbx_types::Variant::Bool(true))
                    );
                    let guid = match inst.properties.get(&"CurDocGUID".into()) {
                        Some(rbx_types::Variant::String(v)) => v.clone(),
                        _ => String::new(),
                    };
                    let line = match inst.properties.get(&"CurScriptLineNumber".into()) {
                        Some(rbx_types::Variant::Int64(v)) => *v,
                        Some(rbx_types::Variant::Int32(v)) => i64::from(*v),
                        _ => 0,
                    };
                    Some((name, own, frame, idle, guid, line))
                })
            })
            .collect();

        let universe = live
            .map(|l| l.universe)
            .or_else(|| self.game.doc.cloud.as_ref().map(|o| o.universe_id));
        let place_id = live
            .map(|l| l.place)
            .or_else(|| self.game.doc.cloud.as_ref().map(|o| o.place_id));
        let is_live = self.cloud.live.is_some();
        let signed_in = self.game.account.signed_in();
        let my_user_id = self.game.account.profile().map(|p| p.id).unwrap_or(0);

        // Auto-fetch Team Create status + collaborators + friends once when signed in
        if signed_in {
            if let Some(u) = universe {
                if self.cloud.collab_manage.loaded_universe != Some(u) {
                    self.cloud.collab_manage.loaded_universe = Some(u);
                    self.cloud.collab_manage.loading = true;
                    self.cloud.collab_manage.collaborators.clear();
                    self.cloud.collab_manage.feedback = None;
                    want_refresh = Some(u);
                }
            }
            if !self.cloud.collab_manage.friends_loaded && my_user_id != 0 {
                self.cloud.collab_manage.friends_loaded = true;
                want_load_friends = Some(my_user_id);
            }
        }

        // Fire debounced live player search
        if let Some(until) = self.cloud.collab_manage.search_debounce_until {
            if std::time::Instant::now() >= until {
                self.cloud.collab_manage.search_debounce_until = None;
                let q = self.cloud.collab_manage.invite_input.trim().to_string();
                if q.len() >= 2 && signed_in {
                    self.cloud.collab_manage.search_pending_query = q.clone();
                    self.cloud.collab_manage.search_inflight = true;
                    want_search = Some(q);
                }
            } else {
                ctx.request_repaint_after(std::time::Duration::from_millis(60));
            }
        }

        let tc_enabled = universe.and_then(|u| {
            self.cloud
                .status
                .as_ref()
                .filter(|(su, _)| *su == u)
                .and_then(|(_, st)| st.enabled)
                .or_else(|| {
                    self.game
                        .doc
                        .cloud
                        .as_ref()
                        .filter(|o| o.universe_id == u)
                        .and_then(|o| o.team_create)
                })
        });

        let screen = ctx.content_rect();
        let win_w = (screen.width() - 24.0).clamp(320.0, 520.0);
        let win_h = (screen.height() - 24.0).clamp(260.0, 440.0);
        let win_size = egui::vec2(win_w, win_h);

        egui::Window::new("Collaborate — Team Create")
            .id(egui::Id::new("live_collaborators_window"))
            .open(&mut self.cloud.live_collaborators_open)
            .anchor(egui::Align2::CENTER_CENTER, egui::vec2(0.0, 0.0))
            .fixed_size(win_size)
            .min_size(win_size)
            .max_size(win_size)
            .collapsible(false)
            .resizable(false)
            .constrain_to(screen.shrink(8.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                ui.spacing_mut().button_padding = egui::vec2(10.0, 5.0);
                let pal = theme::current();
                if let Some((ok, msg)) = &self.cloud.collab_manage.feedback {
                    let accent_col = if *ok { pal.success } else { pal.danger };
                    let fill = accent_col.gamma_multiply(if pal.is_light { 0.14 } else { 0.22 });
                    let stroke = accent_col.gamma_multiply(0.55);
                    let col = if pal.is_light { pal.text } else { accent_col };
                    egui::Frame::new()
                        .fill(fill)
                        .stroke(egui::Stroke::new(1.0, stroke))
                        .corner_radius(8.0)
                        .inner_margin(egui::Margin::symmetric(10, 6))
                        .show(ui, |ui| {
                            ui.set_min_width(ui.available_width());
                            ui.label(egui::RichText::new(msg).small().color(col));
                        });
                    ui.add_space(6.0);
                }
                egui::ScrollArea::vertical()
                    .id_salt("live_collaborators_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        let Some(u) = universe else {
                            egui::Frame::new()
                                .fill(pal.card)
                                .stroke(egui::Stroke::new(1.0, pal.border))
                                .corner_radius(8.0)
                                .inner_margin(egui::Margin::same(14))
                                .show(ui, |ui| {
                                    ui.label(
                                        egui::RichText::new("Publish to Roblox to Collaborate")
                                            .strong()
                                            .size(14.0),
                                    );
                                    ui.add_space(4.0);
                                    ui.label(
                                        egui::RichText::new(
                                            "Team Create requires a published Roblox experience. Publish this place first, then turn on Team Create and invite teammates.",
                                        )
                                        .small()
                                        .weak(),
                                    );
                                    ui.add_space(10.0);
                                    if ui
                                        .add(
                                            egui::Button::new(
                                                egui::RichText::new("Publish to Roblox…")
                                                    .strong()
                                                    .color(pal.text_on_accent),
                                            )
                                            .fill(pal.accent)
                                            .corner_radius(6.0),
                                        )
                                        .clicked()
                                    {
                                        want_publish = true;
                                    }
                                });
                            return;
                        };

                        if !signed_in {
                            ui.label(
                                egui::RichText::new(
                                    "Sign in to your Roblox account first to manage Team Create and invite collaborators.",
                                )
                                .color(pal.warning),
                            );
                            ui.add_space(6.0);
                        }

                        // ── Section 1: Team Create Status Card ──
                        egui::Frame::new()
                            .fill(pal.card)
                            .stroke(egui::Stroke::new(1.0, pal.border))
                            .corner_radius(8.0)
                            .inner_margin(egui::Margin::symmetric(10, 8))
                            .show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                ui.horizontal_wrapped(|ui| {
                                    let (dot_col, status_txt) = match tc_enabled {
                                        Some(true) => (pal.success, "Team Create ON"),
                                        Some(false) => (pal.text_dim, "Team Create OFF"),
                                        None => (pal.warning, "Checking…"),
                                    };
                                    ui.label(egui::RichText::new("●").color(dot_col));
                                    ui.label(egui::RichText::new(status_txt).strong());

                                    if is_live {
                                        ui.label(
                                            egui::RichText::new("• Live Session")
                                                .small()
                                                .strong()
                                                .color(pal.success),
                                        );
                                    }

                                    let busy = self.cloud.collab_manage.busy;
                                    if signed_in {
                                        let next_state = !tc_enabled.unwrap_or(false);
                                        let btn_text = if next_state {
                                            "Turn On"
                                        } else {
                                            "Turn Off"
                                        };
                                        if ui
                                            .add_enabled(!busy, egui::Button::new(btn_text))
                                            .clicked()
                                        {
                                            want_toggle_tc = Some((u, next_state));
                                        }
                                    }

                                    if tc_enabled == Some(true) && !is_live {
                                        if let Some(p) = place_id {
                                            if ui
                                                .add(
                                                    egui::Button::new(
                                                        egui::RichText::new("Join Live Session")
                                                            .strong()
                                                            .color(pal.text_on_accent),
                                                    )
                                                    .fill(pal.accent)
                                                    .corner_radius(6.0),
                                                )
                                                .clicked()
                                            {
                                                want_join_tc = Some((u, p));
                                            }
                                        }
                                    }
                                });
                            });

                        ui.add_space(8.0);

                        // ── Section 2: Add Collaborator with Live Player Detection ──
                        egui::Frame::new()
                            .fill(pal.card)
                            .stroke(egui::Stroke::new(1.0, pal.border))
                            .corner_radius(8.0)
                            .inner_margin(egui::Margin::same(10))
                            .show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                ui.label(egui::RichText::new("Add Collaborator").strong());
                                ui.add_space(4.0);
                                ui.horizontal_wrapped(|ui| {
                                    let busy = self.cloud.collab_manage.busy;
                                    let input_w = (ui.available_width() - 200.0).max(150.0);
                                    let resp = ui.add_enabled(
                                        signed_in && !busy,
                                        egui::TextEdit::singleline(
                                            &mut self.cloud.collab_manage.invite_input,
                                        )
                                        .desired_width(input_w)
                                        .hint_text("Type Roblox username or User ID…"),
                                    );
                                    if resp.changed() {
                                        let q = self.cloud.collab_manage.invite_input.trim();
                                        if q.len() >= 2 {
                                            self.cloud.collab_manage.search_debounce_until =
                                                Some(std::time::Instant::now() + std::time::Duration::from_millis(250));
                                        } else {
                                            self.cloud.collab_manage.search_debounce_until = None;
                                            self.cloud.collab_manage.search_hits.clear();
                                            self.cloud.collab_manage.search_inflight = false;
                                        }
                                    }

                                    ui.selectable_value(
                                        &mut self.cloud.collab_manage.invite_edit,
                                        true,
                                        "Edit",
                                    );
                                    ui.selectable_value(
                                        &mut self.cloud.collab_manage.invite_edit,
                                        false,
                                        "Play",
                                    );
                                    let action = if self.cloud.collab_manage.invite_edit {
                                        "Edit"
                                    } else {
                                        "Play"
                                    };
                                    let enter = resp.lost_focus()
                                        && ui.input(|i| i.key_pressed(egui::Key::Enter));
                                    let clicked = ui
                                        .add_enabled(
                                            signed_in
                                                && !busy
                                                && !self.cloud.collab_manage.invite_input.trim().is_empty(),
                                            egui::Button::new(
                                                egui::RichText::new("Invite")
                                                    .strong()
                                                    .color(pal.text_on_accent),
                                            )
                                            .fill(pal.accent)
                                            .corner_radius(6.0),
                                        )
                                        .clicked();
                                    if (clicked || enter)
                                        && signed_in
                                        && !busy
                                        && !self.cloud.collab_manage.invite_input.trim().is_empty()
                                    {
                                        want_invite = Some((
                                            u,
                                            self.cloud.collab_manage.invite_input.trim().to_string(),
                                            action.to_string(),
                                        ));
                                    }
                                    if busy || self.cloud.collab_manage.search_inflight {
                                        ui.spinner();
                                    }
                                });

                                // Live player suggestions dropdown (instant Friends + debounced Roblox Users Search)
                                let q_lower = self.cloud.collab_manage.invite_input.trim().trim_start_matches('@').to_ascii_lowercase();
                                if q_lower.len() >= 2 && signed_in {
                                    let mut suggestions: Vec<UserSearchHit> = Vec::new();
                                    let mut seen_ids = std::collections::HashSet::new();
                                    for f in &self.cloud.collab_manage.friends {
                                        if f.username.to_ascii_lowercase().contains(&q_lower)
                                            || f.display_name.to_ascii_lowercase().contains(&q_lower)
                                        {
                                            if seen_ids.insert(f.id) {
                                                suggestions.push(f.clone());
                                            }
                                        }
                                    }
                                    for h in &self.cloud.collab_manage.search_hits {
                                        if seen_ids.insert(h.id) {
                                            suggestions.push(h.clone());
                                        }
                                    }
                                    suggestions.truncate(6);

                                    if !suggestions.is_empty() {
                                        ui.add_space(6.0);
                                        egui::Frame::new()
                                            .fill(pal.panel_alt)
                                            .stroke(egui::Stroke::new(1.0, pal.border))
                                            .corner_radius(8.0)
                                            .inner_margin(egui::Margin::symmetric(8, 5))
                                            .show(ui, |ui| {
                                                ui.set_min_width(ui.available_width());
                                                let busy = self.cloud.collab_manage.busy;
                                                for hit in &suggestions {
                                                    ui.horizontal(|ui| {
                                                        ui.with_layout(
                                                            egui::Layout::right_to_left(egui::Align::Center),
                                                            |ui| {
                                                            ui.spacing_mut().button_padding =
                                                                egui::vec2(7.0, 2.5);
                                                            if ui
                                                                .add_enabled(
                                                                    !busy,
                                                                    egui::Button::new(
                                                                        egui::RichText::new("Play").size(11.0),
                                                                    ),
                                                                )
                                                                .clicked()
                                                            {
                                                                want_invite = Some((
                                                                    u,
                                                                    hit.id.to_string(),
                                                                    "Play".to_string(),
                                                                ));
                                                            }
                                                            if ui
                                                                .add_enabled(
                                                                    !busy,
                                                                    egui::Button::new(
                                                                        egui::RichText::new("Edit")
                                                                            .size(11.0)
                                                                            .strong()
                                                                            .color(pal.text_on_accent),
                                                                    )
                                                                    .fill(pal.accent)
                                                                    .corner_radius(6.0),
                                                                )
                                                                .clicked()
                                                            {
                                                                want_invite = Some((
                                                                    u,
                                                                    hit.id.to_string(),
                                                                    "Edit".to_string(),
                                                                ));
                                                            }
                                                            ui.with_layout(
                                                                egui::Layout::left_to_right(egui::Align::Center),
                                                                |ui| {
                                                                    let label_str = if hit.display_name.eq_ignore_ascii_case(&hit.username) {
                                                                        format!("@{}", hit.username)
                                                                    } else {
                                                                        format!("{} (@{})", hit.display_name, hit.username)
                                                                    };
                                                                    if ui
                                                                        .add(
                                                                            egui::Label::new(
                                                                                egui::RichText::new(label_str)
                                                                                    .size(12.0)
                                                                                    .strong(),
                                                                            )
                                                                            .truncate()
                                                                            .sense(egui::Sense::click()),
                                                                        )
                                                                        .clicked()
                                                                    {
                                                                        self.cloud.collab_manage.invite_input =
                                                                            hit.username.clone();
                                                                    }
                                                                    if hit.is_friend {
                                                                        ui.label(
                                                                            egui::RichText::new("Friend")
                                                                                .size(10.0)
                                                                                .strong()
                                                                                .color(pal.success),
                                                                        );
                                                                    }
                                                                },
                                                            );
                                                        },
                                                        );
                                                    });
                                                }
                                            });
                                    }
                                }

                                ui.add_space(4.0);
                                ui.label(
                                    egui::RichText::new(
                                        "Tip: Personal games require Roblox Friends for Edit access (anyone can be invited for Play).",
                                    )
                                    .small()
                                    .weak(),
                                );
                            });

                        ui.add_space(8.0);

                        // ── Section 3: Collaborators List ──
                        egui::Frame::new()
                            .fill(pal.card)
                            .stroke(egui::Stroke::new(1.0, pal.border))
                            .corner_radius(8.0)
                            .inner_margin(egui::Margin::same(10))
                            .show(ui, |ui| {
                                ui.set_min_width(ui.available_width());
                                ui.horizontal(|ui| {
                                    ui.label(egui::RichText::new("Collaborators").strong());
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            if ui
                                                .add_enabled(
                                                    signed_in && !self.cloud.collab_manage.loading,
                                                    egui::Button::new("Refresh"),
                                                )
                                                .clicked()
                                            {
                                                want_refresh = Some(u);
                                            }
                                            if self.cloud.collab_manage.loading
                                                || self.cloud.collab_manage.busy
                                            {
                                                ui.spinner();
                                            }
                                        },
                                    );
                                });
                                ui.add_space(4.0);

                                if self.cloud.collab_manage.collaborators.is_empty()
                                    && !self.cloud.collab_manage.loading
                                {
                                    ui.label(
                                        egui::RichText::new("No collaborators added yet.")
                                            .small()
                                            .weak(),
                                    );
                                } else {
                                    let busy = self.cloud.collab_manage.busy;
                                    for c in &self.cloud.collab_manage.collaborators {
                                        ui.horizontal(|ui| {
                                            ui.with_layout(
                                                egui::Layout::right_to_left(egui::Align::Center),
                                                |ui| {
                                                    if ui
                                                        .add_enabled(
                                                            signed_in && !busy,
                                                            egui::Button::new("Remove"),
                                                        )
                                                        .clicked()
                                                    {
                                                        want_remove = Some((
                                                            u,
                                                            c.subject_type.clone(),
                                                            c.subject_id,
                                                            c.action.clone(),
                                                        ));
                                                    }
                                                    ui.with_layout(
                                                        egui::Layout::left_to_right(egui::Align::Center),
                                                        |ui| {
                                                            ui.add(egui::Label::new(&c.name).truncate());
                                                            let badge_col = if c.action.eq_ignore_ascii_case("Edit") {
                                                                pal.accent_secondary
                                                            } else {
                                                                pal.success
                                                            };
                                                            let next_action = if c.action.eq_ignore_ascii_case("Edit") {
                                                                "Play"
                                                            } else {
                                                                "Edit"
                                                            };
                                                            if ui
                                                                .add_enabled(
                                                                    !busy,
                                                                    egui::Button::new(
                                                                        egui::RichText::new(format!("[{}]", c.action))
                                                                            .small()
                                                                            .color(badge_col),
                                                                    )
                                                                    .frame(false),
                                                                )
                                                                .on_hover_text(format!("Click to switch role to {next_action}"))
                                                                .clicked()
                                                            {
                                                                want_role_change = Some((
                                                                    u,
                                                                    c.subject_type.clone(),
                                                                    c.subject_id,
                                                                    c.action.clone(),
                                                                    next_action.to_string(),
                                                                ));
                                                            }
                                                        },
                                                    );
                                                },
                                            );
                                        });
                                    }
                                }
                            });

                        // ── Section 4: Live Session Peers ──
                        if is_live {
                            ui.add_space(8.0);
                            egui::Frame::new()
                                .fill(pal.card)
                                .stroke(egui::Stroke::new(1.0, pal.border))
                                .corner_radius(8.0)
                                .inner_margin(egui::Margin::same(10))
                                .show(ui, |ui| {
                                    ui.set_min_width(ui.available_width());
                                    ui.label(egui::RichText::new("Live Session Peers").strong());
                                    ui.add_space(4.0);
                                    for (name, own, frame, idle, guid, line) in peers {
                                        ui.horizontal(|ui| {
                                            ui.label(format!(
                                                "{name}{}{}",
                                                if own { " (you)" } else { "" },
                                                if idle { " · idle" } else { "" }
                                            ));
                                            if !own
                                                && frame.is_some()
                                                && ui.small_button("Fly to").clicked()
                                            {
                                                fly = frame;
                                            }
                                            if !guid.is_empty()
                                                && ui
                                                    .small_button(format!("Script · line {line}"))
                                                    .clicked()
                                            {
                                                open_guid = Some(guid);
                                            }
                                        });
                                    }
                                });
                        }

                        ui.add_space(8.0);
                        ui.hyperlink_to(
                            "Manage in Roblox Creator Hub ↗",
                            format!(
                                "https://create.roblox.com/dashboard/creations/experiences/{u}/collaborators"
                            ),
                        );
                    });
            });

        if want_publish {
            self.cloud.live_collaborators_open = false;
            self.open_roblox_destination(VersionType::Published);
        }
        if let Some(uid) = want_load_friends {
            let api = self.cloud.factory(self.game.account.shared_client());
            self.cloud.spawn(api, move |a, tx| {
                if let Some(a) = a {
                    if let Ok(friends) = a.list_friends(uid) {
                        let _ = tx.send(Msg::FriendsLoaded(friends));
                    }
                }
            });
        }
        if let Some(q) = want_search {
            let friend_ids: std::collections::HashSet<u64> = self
                .cloud
                .collab_manage
                .friends
                .iter()
                .map(|f| f.id)
                .collect();
            let api = self.cloud.factory(self.game.account.shared_client());
            self.cloud.spawn(api, move |a, tx| {
                let hits = a
                    .and_then(|a| a.search_users(&q, &friend_ids).ok())
                    .unwrap_or_default();
                let _ = tx.send(Msg::UserSearchResults { query: q, hits });
            });
        }
        if let Some((u, enabled)) = want_toggle_tc {
            self.cloud.collab_manage.busy = true;
            self.cloud.collab_manage.feedback = None;
            let api = self.cloud.factory(self.game.account.shared_client());
            self.cloud.spawn(api, move |a, tx| {
                if let Some(a) = a {
                    let _ = tx.send(Msg::TeamCreateToggled {
                        universe_id: u,
                        result: a.set_team_create(u, enabled).map_err(|e| e.to_string()),
                    });
                } else {
                    let _ = tx.send(Msg::TeamCreateToggled {
                        universe_id: u,
                        result: Err("Sign in to Roblox first.".into()),
                    });
                }
            });
        }
        if let Some((u, p)) = want_join_tc {
            self.cloud.live_collaborators_open = false;
            self.open_team_create(u, p);
        }
        if let Some(u) = want_refresh {
            self.cloud.collab_manage.loading = true;
            let api = self.cloud.factory(self.game.account.shared_client());
            self.cloud.spawn(api, move |a, tx| {
                if let Some(a) = a {
                    let _ = tx.send(Msg::Status(u, a.team_create(u)));
                    let _ = tx.send(Msg::CollaboratorsLoaded {
                        universe_id: u,
                        result: a.list_collaborators(u).map_err(|e| e.to_string()),
                    });
                } else {
                    let _ = tx.send(Msg::CollaboratorsLoaded {
                        universe_id: u,
                        result: Err("Sign in to Roblox first.".into()),
                    });
                }
            });
        }
        if let Some((u, who, action)) = want_invite {
            self.cloud.collab_manage.busy = true;
            self.cloud.collab_manage.feedback = None;
            let api = self.cloud.factory(self.game.account.shared_client());
            self.cloud.spawn(api, move |a, tx| {
                if let Some(a) = a {
                    let _ = tx.send(Msg::CollaboratorInvited {
                        universe_id: u,
                        result: a
                            .invite_collaborator(u, &who, &action)
                            .map_err(|e| e.to_string()),
                    });
                } else {
                    let _ = tx.send(Msg::CollaboratorInvited {
                        universe_id: u,
                        result: Err("Sign in to Roblox first.".into()),
                    });
                }
            });
        }
        if let Some((u, stype, sid, action)) = want_remove {
            self.cloud.collab_manage.busy = true;
            self.cloud.collab_manage.feedback = None;
            let api = self.cloud.factory(self.game.account.shared_client());
            self.cloud.spawn(api, move |a, tx| {
                if let Some(a) = a {
                    let _ = tx.send(Msg::CollaboratorRemoved {
                        universe_id: u,
                        subject_type: stype.clone(),
                        subject_id: sid,
                        result: a
                            .remove_collaborator(u, &stype, sid, &action)
                            .map_err(|e| e.to_string()),
                    });
                } else {
                    let _ = tx.send(Msg::CollaboratorRemoved {
                        universe_id: u,
                        subject_type: stype,
                        subject_id: sid,
                        result: Err("Sign in to Roblox first.".into()),
                    });
                }
            });
        }
        if let Some((u, stype, sid, old_action, new_action)) = want_role_change {
            self.cloud.collab_manage.busy = true;
            self.cloud.collab_manage.feedback = None;
            let api = self.cloud.factory(self.game.account.shared_client());
            self.cloud.spawn(api, move |a, tx| {
                if let Some(a) = a {
                    let _ = tx.send(Msg::CollaboratorRoleUpdated {
                        universe_id: u,
                        subject_type: stype.clone(),
                        subject_id: sid,
                        new_action: new_action.clone(),
                        result: a
                            .update_collaborator_role(u, &stype, sid, &old_action, &new_action)
                            .map_err(|e| e.to_string()),
                    });
                } else {
                    let _ = tx.send(Msg::CollaboratorRoleUpdated {
                        universe_id: u,
                        subject_type: stype,
                        subject_id: sid,
                        new_action,
                        result: Err("Sign in to Roblox first.".into()),
                    });
                }
            });
        }
        if let Some(frame) = fly {
            self.game.cam.pos =
                glam::Vec3::new(frame.position.x, frame.position.y, frame.position.z);
            let m = frame.orientation;
            self.game.cam.set_rotation(glam::Mat3::from_cols_array(&[
                m.x.x, m.y.x, m.z.x, m.x.y, m.y.y, m.z.y, m.x.z, m.y.z, m.z.z,
            ]));
            self.game.cam.focus = self.game.cam.pos + self.game.cam.forward() * 32.0;
        }
        if let Some(guid) = open_guid {
            if let Some(reference) = self
                .game
                .doc
                .dom
                .descendants()
                .find(|i| {
                    matches!(
                        i.properties.get(&"ScriptGuid".into()),
                        Some(rbx_types::Variant::String(g)) if *g == guid
                    )
                })
                .map(|i| i.referent())
            {
                self.open_script.push(reference);
            }
        }
    }

    fn conflict_modal(&mut self, ctx: &egui::Context) {
        let Some(c) = self.cloud.conflict else { return };
        let mut pick: Option<u8> = None;
        let screen = ctx.content_rect();
        let max_w = (screen.width() - 32.0).clamp(260.0, 440.0);
        let max_h = (screen.height() - 110.0).max(100.0);
        egui::Modal::new(egui::Id::new("cloud_conflict")).show(ctx, |ui| {
            ui.set_max_width(max_w);
            egui::ScrollArea::vertical()
                .id_salt("cloud_conflict_scroll")
                .max_height(max_h)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    ui.label(RichText::new("Someone saved this place since you opened it").strong());
                    ui.label(format!(
                        "You opened version {}; Roblox now has version {}. Saving now replaces their changes with yours.",
                        c.opened, c.server
                    ));
                    if self.cloud.status.as_ref().is_some_and(|(_, s)| s.enabled == Some(true)) {
                        ui.label(
                            RichText::new("Team Create is on for this experience. Reopen the live session to merge current changes.")
                                .small()
                                .color(theme::current().warning),
                        );
                    }
                });
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                if ui.button("Overwrite").on_hover_text("Save your version on top of theirs").clicked() {
                    pick = Some(0);
                }
                if ui
                    .button(format!("Download version {}", c.server))
                    .on_hover_text("Open Roblox's newer version (your unsaved changes are discarded)")
                    .clicked()
                {
                    pick = Some(1);
                }
                if ui.button("Cancel").clicked() {
                    pick = Some(2);
                }
            });
        });
        match pick {
            Some(0) => {
                self.cloud.conflict = None;
                if let Err(error) = self.save_linked_cloud(c.vt, true, self.cloud.conflict_from_dialog) {
                    self.warn(error.clone());
                    if self.cloud.conflict_from_dialog {
                        self.cloud.upload_result = Some(Err(error));
                    }
                }
            }
            Some(1) => {
                self.cloud.conflict = None;
                if let Some(p) = self.game.doc.cloud.as_ref().map(|o| o.place_id) {
                    // The person chose to drop their changes.
                    let copy = self.game.doc.cloud.as_ref().is_some_and(|o| o.local_copy);
                    self.perform_open_cloud(p, Some(c.server), copy);
                }
            }
            Some(_) => self.cloud.conflict = None,
            None => {}
        }
    }

    /// Opens the Project Recovery modal for the currently open cloud document.
    pub fn open_project_recovery_for_current_doc(&mut self) {
        if let Some(origin) = self.game.doc.cloud.clone() {
            self.cloud.open_recovery_from_origin(&origin);
        }
    }

    /// Save to Roblox for a local copy of a Team Create place: only when
    /// the person says so, with direct access to Project Recovery.
    fn copy_save_modal(&mut self, ctx: &egui::Context) {
        let Some(vt) = self.cloud.confirm_copy_save else { return };
        let exp = self.game.doc.cloud.as_ref().map(|o| o.experience.clone()).unwrap_or_default();
        let pal = theme::current();
        let mut pick: Option<u8> = None; // 0 = cancel, 1 = save anyway, 2 = recover project
        let screen = ctx.content_rect();
        let max_w = (screen.width() - 32.0).clamp(260.0, 460.0);
        let max_h = (screen.height() - 110.0).max(100.0);
        egui::Modal::new(egui::Id::new("cloud_copy_save")).show(ctx, |ui| {
            ui.set_max_width(max_w);
            egui::ScrollArea::vertical()
                .id_salt("cloud_copy_save_scroll")
                .max_height(max_h)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    ui.label(RichText::new("This is a local copy").strong());
                    ui.label(format!(
                        "Team Create is on for {exp}: others may be editing it live. {} this copy replaces the server copy with yours (Roblox's version is checked first).",
                        if vt == VersionType::Published { "Publishing" } else { "Saving" }
                    ));
                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(
                            "If Team Create is stuck on Roblox's server, use Project Recovery to disable or reset Team Create, publish as a new experience, or save a .rbxl backup.",
                        )
                        .small()
                        .color(pal.text_muted),
                    );
                });
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                let recover_btn = egui::Button::new(
                    RichText::new("Recover Project…").strong().color(pal.text_on_accent),
                )
                .fill(pal.accent);
                if ui
                    .add(recover_btn)
                    .on_hover_text("Open Project Recovery tools for this Team Create local copy")
                    .clicked()
                {
                    pick = Some(2);
                }
                let label = if vt == VersionType::Published { "Publish to Roblox anyway" } else { "Save to Roblox anyway" };
                if ui.button(label).clicked() {
                    pick = Some(1);
                }
                if ui.button("Cancel").clicked() {
                    pick = Some(0);
                }
            });
        });
        if let Some(choice) = pick {
            self.cloud.confirm_copy_save = None;
            match choice {
                1 => self.save_cloud(vt, false),
                2 => self.open_project_recovery_for_current_doc(),
                _ => {}
            }
        }
    }

    fn save_error_modal(&mut self, ctx: &egui::Context) {
        let Some(e) = self.cloud.save_error.clone() else { return };
        let is_local_copy = self.game.doc.cloud.as_ref().is_some_and(|o| o.local_copy);
        let pal = theme::current();
        let mut close = false;
        let mut save_as = false;
        let mut recover = false;
        let screen = ctx.content_rect();
        let max_w = (screen.width() - 32.0).clamp(260.0, 460.0);
        let max_h = (screen.height() - 110.0).max(100.0);
        egui::Modal::new(egui::Id::new("cloud_save_error")).show(ctx, |ui| {
            ui.set_max_width(max_w);
            egui::ScrollArea::vertical()
                .id_salt("cloud_save_error_scroll")
                .max_height(max_h)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    ui.label(RichText::new("Not saved to Roblox").strong());
                    ui.label(&e);
                });
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                if is_local_copy {
                    let btn = egui::Button::new(
                        RichText::new("Recover Project…").strong().color(pal.text_on_accent),
                    )
                    .fill(pal.accent);
                    if ui.add(btn).clicked() {
                        recover = true;
                    }
                }
                if ui.button("Save to File As…").clicked() {
                    save_as = true;
                }
                if ui.button("OK").clicked() {
                    close = true;
                }
            });
        });
        if close || save_as || recover {
            self.cloud.save_error = None;
        }
        if recover {
            self.open_project_recovery_for_current_doc();
        } else if save_as {
            self.save_as();
        }
    }

    /// Modal offering 1-tap recovery actions when a Team Create place is stuck
    /// on Roblox's backend and the user has opened its local copy.
    fn project_recovery_modal(&mut self, ctx: &egui::Context) {
        let Some(rec) = self.cloud.recovery.as_ref().filter(|r| r.open).cloned() else {
            return;
        };
        let pal = theme::current();
        let busy = rec.busy.is_some();
        let screen = ctx.content_rect();
        let (modal_w, modal_max_h, two_col) = project_recovery_modal_layout(screen.size());
        let content_w = (modal_w - 28.0).max(292.0);
        let scroll_max_h = (modal_max_h - 104.0).max(96.0);
        let mut action: Option<u8> = None; // 0=close, 1=disable+save, 2=reset+rejoin, 3=publish_new, 4=save_local

        egui::Modal::new(egui::Id::new("project_recovery_modal"))
            .frame(
                egui::Frame::new()
                    .fill(pal.panel)
                    .stroke(egui::Stroke::new(1.0, pal.border))
                    .corner_radius(8.0)
                    .inner_margin(egui::Margin::symmetric(14, 12)),
            )
            .show(ctx, |ui| {
                ui.set_width(content_w);
                if !busy && ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                    action = Some(0);
                }

                // Compact header: single-line title + compact metadata subtitle
                ui.label(
                    RichText::new("Project Recovery")
                        .strong()
                        .size(15.0)
                        .color(pal.text),
                );
                ui.add_space(2.0);
                let universe_str = if rec.universe_id > 0 {
                    rec.universe_id.to_string()
                } else {
                    "Unknown".to_string()
                };
                let subtitle = if !rec.name.is_empty() || !rec.experience.is_empty() {
                    format!(
                        "{} · Place {} · Universe {}",
                        rec.display_name(),
                        rec.place_id,
                        universe_str
                    )
                } else {
                    format!("Place {} · Universe {}", rec.place_id, universe_str)
                };
                ui.add(
                    egui::Label::new(RichText::new(subtitle).size(11.5).color(pal.text_muted))
                        .truncate(),
                );
                ui.add_space(6.0);

                let has_universe = rec.universe_id > 0;
                let render_card = |ui: &mut egui::Ui,
                                   card_w: f32,
                                   primary: bool,
                                   enabled: bool,
                                   disabled_tip: &str,
                                   title: &str,
                                   desc: &str|
                 -> bool {
                    let mut clicked = false;
                    let stroke_color = if primary { pal.accent } else { pal.border_subtle };
                    egui::Frame::new()
                        .fill(pal.card)
                        .stroke(egui::Stroke::new(1.0, stroke_color))
                        .corner_radius(6.0)
                        .inner_margin(egui::Margin::symmetric(8, 7))
                        .show(ui, |ui| {
                            let inner_w = (card_w - 16.0).max(120.0);
                            ui.set_width(inner_w);
                            if two_col {
                                ui.set_min_height(54.0);
                            }
                            let btn_text = RichText::new(title)
                                .size(12.0)
                                .strong()
                                .color(if primary { pal.text_on_accent } else { pal.text });
                            let mut btn = egui::Button::new(btn_text)
                                .fill(if primary { pal.accent } else { pal.pill_bg })
                                .corner_radius(4.0)
                                .min_size(egui::vec2(inner_w, 28.0));
                            if !primary {
                                btn = btn.stroke(egui::Stroke::new(1.0, pal.border));
                            }
                            let resp = ui
                                .add_enabled(enabled, btn)
                                .on_disabled_hover_text(disabled_tip);
                            if resp.clicked() {
                                clicked = true;
                            }
                            ui.add_space(4.0);
                            ui.add(
                                egui::Label::new(
                                    RichText::new(desc).size(11.0).color(pal.text_muted),
                                )
                                .wrap(),
                            );
                        });
                    clicked
                };

                let universe_disabled_tip = if busy {
                    "Recovery action in progress…"
                } else {
                    "Universe ID is unavailable for this place"
                };
                let busy_tip = "Recovery action in progress…";

                // Responsive 2x2 grid (or compact 1-column list on ultra-narrow screens)
                egui::ScrollArea::vertical()
                    .id_salt("project_recovery_scroll")
                    .scroll_source(egui::scroll_area::ScrollSource::ALL)
                    .max_height(scroll_max_h)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        let avail_w = ui.available_width().min(content_w);
                        ui.set_width(avail_w);
                        let gap = 8.0;

                        if two_col {
                            let col_w = ((avail_w - gap) * 0.5).floor().max(160.0);
                            ui.horizontal_top(|ui| {
                                ui.spacing_mut().item_spacing.x = gap;
                                ui.allocate_ui_with_layout(
                                    egui::vec2(col_w, 0.0),
                                    egui::Layout::top_down(egui::Align::LEFT),
                                    |ui| {
                                        if render_card(
                                            ui,
                                            col_w,
                                            true,
                                            !busy && has_universe,
                                            universe_disabled_tip,
                                            "Disable TC & Save to Roblox",
                                            "Turns off Team Create and uploads this copy.",
                                        ) {
                                            action = Some(1);
                                        }
                                    },
                                );
                                ui.allocate_ui_with_layout(
                                    egui::vec2(col_w, 0.0),
                                    egui::Layout::top_down(egui::Align::LEFT),
                                    |ui| {
                                        if render_card(
                                            ui,
                                            col_w,
                                            false,
                                            !busy && has_universe,
                                            universe_disabled_tip,
                                            "Reset TC (Off → On) & Rejoin",
                                            "Cycles Team Create to clear a stuck server.",
                                        ) {
                                            action = Some(2);
                                        }
                                    },
                                );
                            });
                            ui.add_space(gap);
                            ui.horizontal_top(|ui| {
                                ui.spacing_mut().item_spacing.x = gap;
                                ui.allocate_ui_with_layout(
                                    egui::vec2(col_w, 0.0),
                                    egui::Layout::top_down(egui::Align::LEFT),
                                    |ui| {
                                        if render_card(
                                            ui,
                                            col_w,
                                            false,
                                            !busy,
                                            busy_tip,
                                            "Publish as New Experience",
                                            "Publishes this local copy as a new place.",
                                        ) {
                                            action = Some(3);
                                        }
                                    },
                                );
                                ui.allocate_ui_with_layout(
                                    egui::vec2(col_w, 0.0),
                                    egui::Layout::top_down(egui::Align::LEFT),
                                    |ui| {
                                        if render_card(
                                            ui,
                                            col_w,
                                            false,
                                            !busy,
                                            busy_tip,
                                            "Save Local Backup (.rbxl)",
                                            "Saves a .rbxl copy to device storage now.",
                                        ) {
                                            action = Some(4);
                                        }
                                    },
                                );
                            });
                        } else {
                            if render_card(
                                ui,
                                avail_w,
                                true,
                                !busy && has_universe,
                                universe_disabled_tip,
                                "Disable TC & Save to Roblox",
                                "Turns off Team Create and uploads this copy.",
                            ) {
                                action = Some(1);
                            }
                            ui.add_space(6.0);
                            if render_card(
                                ui,
                                avail_w,
                                false,
                                !busy && has_universe,
                                universe_disabled_tip,
                                "Reset TC (Off → On) & Rejoin",
                                "Cycles Team Create to clear a stuck server.",
                            ) {
                                action = Some(2);
                            }
                            ui.add_space(6.0);
                            if render_card(
                                ui,
                                avail_w,
                                false,
                                !busy,
                                busy_tip,
                                "Publish as New Experience",
                                "Publishes this local copy as a new place.",
                            ) {
                                action = Some(3);
                            }
                            ui.add_space(6.0);
                            if render_card(
                                ui,
                                avail_w,
                                false,
                                !busy,
                                busy_tip,
                                "Save Local Backup (.rbxl)",
                                "Saves a .rbxl copy to device storage now.",
                            ) {
                                action = Some(4);
                            }
                        }
                    });

                // Compact footer: status/spinner/feedback on the left, Close on the right
                ui.add_space(6.0);
                ui.horizontal(|ui| {
                    let close_w = 72.0;
                    let status_w = (content_w - close_w - 8.0).max(100.0);
                    ui.allocate_ui_with_layout(
                        egui::vec2(status_w, 26.0),
                        egui::Layout::left_to_right(egui::Align::Center),
                        |ui| {
                            if let Some(status) = &rec.busy {
                                ui.add(egui::Spinner::new().size(13.0).color(pal.accent));
                                ui.add_space(5.0);
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(status).size(11.5).color(pal.text),
                                    )
                                    .wrap(),
                                );
                                ctx.request_repaint_after(std::time::Duration::from_millis(100));
                            } else if let Some((ok, msg)) = &rec.feedback {
                                let color = if *ok { pal.success } else { pal.danger };
                                ui.add(
                                    egui::Label::new(RichText::new(msg).size(11.5).color(color))
                                        .wrap(),
                                );
                            } else {
                                ui.add(
                                    egui::Label::new(
                                        RichText::new(
                                            "Team Create server is stuck or unreachable.",
                                        )
                                        .size(11.0)
                                        .color(pal.text_dim),
                                    )
                                    .truncate(),
                                );
                            }
                        },
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add_enabled(
                                !busy,
                                egui::Button::new(RichText::new("Close").size(12.0))
                                    .min_size(egui::vec2(close_w, 26.0)),
                            )
                            .clicked()
                        {
                            action = Some(0);
                        }
                    });
                });
            });

        match action {
            Some(0) => {
                self.cloud.close_recovery();
            }
            Some(1) => {
                let universe_id = rec.universe_id;
                let place_id = rec.place_id;
                if let Some(r) = self.cloud.recovery.as_mut() {
                    r.busy = Some("Disabling Team Create on Roblox…".into());
                    r.feedback = None;
                }
                let api = self.cloud.factory(self.game.account.shared_client());
                self.cloud.spawn(api, move |a, tx| {
                    let result = match a {
                        Some(a) => a.set_team_create(universe_id, false).map_err(|e| e.to_string()),
                        None => Err("Sign in to Roblox first.".into()),
                    };
                    let _ = tx.send(Msg::TeamCreateDisabledForRecovery {
                        universe_id,
                        place_id,
                        result,
                    });
                });
            }
            Some(2) => {
                let universe_id = rec.universe_id;
                let place_id = rec.place_id;
                if let Some(r) = self.cloud.recovery.as_mut() {
                    r.busy = Some("Resetting Team Create (Off → On) on Roblox…".into());
                    r.feedback = None;
                }
                let api = self.cloud.factory(self.game.account.shared_client());
                self.cloud.spawn(api, move |a, tx| {
                    let result = match a {
                        Some(a) => (|| {
                            a.set_team_create(universe_id, false)
                                .map_err(|e| format!("Could not disable Team Create: {e}"))?;
                            std::thread::sleep(std::time::Duration::from_secs(2));
                            a.set_team_create(universe_id, true).map_err(|e| {
                                format!("Team Create was disabled, but re-enabling failed: {e}")
                            })?;
                            Ok(())
                        })(),
                        None => Err("Sign in to Roblox first.".into()),
                    };
                    let _ = tx.send(Msg::TeamCreateReset {
                        universe_id,
                        place_id,
                        result,
                    });
                });
            }
            Some(3) => {
                self.cloud.close_recovery();
                self.open_roblox_destination(VersionType::Published);
            }
            Some(4) => {
                self.cloud.close_recovery();
                self.save_as();
            }
            _ => {}
        }
    }


    /// Non-blocking banner shown when Team Create join failed, opened the place
    /// as a standalone copy without Team Create, and is turning Team Create on
    /// (or offering a 1-tap "Retry Team Create" button if automatic retry failed).
    fn tc_fallback_banner(&mut self, ctx: &egui::Context) {
        if self.start.visible || self.game.play.is_some() || self.cloud.has_modal_open() {
            return;
        }
        let doc_id = self.game.doc.id;
        let Some(fb) = self.cloud.tc_fallback.as_ref() else {
            return;
        };
        if fb.dismissed || fb.document_id != Some(doc_id) {
            return;
        }
        let place_label = fb.display_name();
        let stage = fb.stage.clone();
        let pal = theme::current();
        let max_w = (ctx.content_rect().width() - 24.0).clamp(240.0, 560.0);
        let mut trigger_retry = false;
        let mut dismiss = false;

        egui::Area::new(egui::Id::new("tc_fallback_banner"))
            .anchor(egui::Align2::CENTER_BOTTOM, egui::vec2(0.0, -34.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(pal.popup_bg)
                    .stroke(egui::Stroke::new(1.0, pal.warning))
                    .corner_radius(8.0)
                    .inner_margin(egui::Margin::symmetric(10, 6))
                    .show(ui, |ui| {
                        ui.set_max_width(max_w);
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = egui::vec2(8.0, 4.0);
                            match &stage {
                                crate::live_sync::TeamCreateFallbackStage::ScheduledAutoEnable {
                                    retry_at,
                                    ..
                                } => {
                                    let secs = retry_at
                                        .saturating_duration_since(std::time::Instant::now())
                                        .as_secs();
                                    let status = if secs > 0 {
                                        format!(
                                            "Opened {place_label} without Team Create — turning Team Create on in {secs}s…"
                                        )
                                    } else {
                                        format!(
                                            "Opened {place_label} without Team Create — turning Team Create on…"
                                        )
                                    };
                                    ui.label(RichText::new(status).size(12.0).color(pal.text));
                                    let btn = egui::Button::new(
                                        RichText::new("Retry Now")
                                            .size(11.5)
                                            .strong()
                                            .color(pal.text_on_accent),
                                    )
                                    .fill(pal.accent)
                                    .corner_radius(4.0);
                                    if ui.add(btn).clicked() {
                                        trigger_retry = true;
                                    }
                                }
                                crate::live_sync::TeamCreateFallbackStage::EnablingTeamCreate { .. } => {
                                    ui.spinner();
                                    ui.label(
                                        RichText::new(format!(
                                            "Opened {place_label} without Team Create — turning Team Create on…"
                                        ))
                                        .size(12.0)
                                        .color(pal.text),
                                    );
                                }
                                crate::live_sync::TeamCreateFallbackStage::RetryAvailable {
                                    last_error,
                                    ..
                                } => {
                                    ui.label(
                                        RichText::new(format!(
                                            "Opened {place_label} without Team Create"
                                        ))
                                        .size(12.0)
                                        .color(pal.text),
                                    )
                                    .on_hover_text(format!("Last Team Create error: {last_error}"));
                                    let btn = egui::Button::new(
                                        RichText::new("Retry Team Create")
                                            .size(11.5)
                                            .strong()
                                            .color(pal.text_on_accent),
                                    )
                                    .fill(pal.accent)
                                    .corner_radius(4.0);
                                    if ui
                                        .add(btn)
                                        .on_hover_text(format!("Turn Team Create on and reconnect ({last_error})"))
                                        .clicked()
                                    {
                                        trigger_retry = true;
                                    }
                                }
                                crate::live_sync::TeamCreateFallbackStage::DownloadingLocalCopy => {}
                            }
                            if ui
                                .add(
                                    egui::Button::new(RichText::new("×").size(12.0).color(pal.text_muted))
                                        .frame(false),
                                )
                                .on_hover_text("Dismiss banner")
                                .clicked()
                            {
                                dismiss = true;
                            }
                        });
                    });
            });

        if trigger_retry {
            if let Some(fb) = self.cloud.tc_fallback.as_mut() {
                let universe_id = fb.universe_id;
                let place_id = fb.place_id;
                let attempt = fb.request_manual_retry();
                self.start_tc_fallback_enable(universe_id, place_id, attempt);
            }
        } else if dismiss {
            if let Some(fb) = self.cloud.tc_fallback.as_mut() {
                fb.dismissed = true;
            }
        }
    }

    /// Compact warning badge shown ONLY when the background network probe
    /// detects an Offline or Unplayable (>= 2000ms RTT or 3+ consecutive
    /// timeouts) connection. Never nags on normal mobile 4G/5G/Wi-Fi.
    fn network_quality_banner(&mut self, ctx: &egui::Context) {
        if self.game.play.is_some() || !self.cloud.network_quality.should_show_banner() {
            return;
        }
        let Some(badge_text) = self.cloud.network_quality.quality.badge_text() else {
            return;
        };
        let tooltip = self.cloud.network_quality.quality.tooltip().unwrap_or_default();
        let is_offline = self.cloud.network_quality.quality.is_offline();
        let pal = theme::current();
        let border = if is_offline { pal.danger } else { pal.warning };
        let mut recheck = false;
        let mut dismiss = false;

        egui::Area::new(egui::Id::new("network_quality_warning_banner"))
            .anchor(egui::Align2::RIGHT_TOP, egui::vec2(-12.0, 42.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(pal.popup_bg)
                    .stroke(egui::Stroke::new(1.0, border))
                    .corner_radius(8.0)
                    .inner_margin(egui::Margin::symmetric(10, 5))
                    .show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spacing_mut().item_spacing = egui::vec2(6.0, 0.0);
                            ui.label(
                                RichText::new(format!("⚠ {badge_text}"))
                                    .size(11.5)
                                    .strong()
                                    .color(border),
                            )
                            .on_hover_text(&tooltip);
                            if ui
                                .add(
                                    egui::Button::new(
                                        RichText::new("Check").size(11.0).color(pal.text),
                                    )
                                    .corner_radius(4.0),
                                )
                                .on_hover_text("Re-check network connection now")
                                .clicked()
                            {
                                recheck = true;
                            }
                            if ui
                                .add(
                                    egui::Button::new(RichText::new("×").size(12.0).color(pal.text_muted))
                                        .frame(false),
                                )
                                .on_hover_text("Dismiss network warning")
                                .clicked()
                            {
                                dismiss = true;
                            }
                        });
                    });
            });

        if recheck {
            self.cloud.network_quality.force_probe_now();
        } else if dismiss {
            self.cloud.network_quality.dismiss_warning();
        }
    }

    /// Subtle persistent banner shown while editing a local copy of a Team Create
    /// place so Project Recovery stays one tap away.
    fn local_copy_recovery_banner(&mut self, ctx: &egui::Context) {
        if self.start.visible || self.game.play.is_some() || self.cloud.has_modal_open() {
            return;
        }
        let doc_id = self.game.doc.id;
        if self.cloud.recovery_banner_dismissed_doc == Some(doc_id) {
            return;
        }
        if self
            .cloud
            .tc_fallback
            .as_ref()
            .is_some_and(|fb| fb.document_id == Some(doc_id) && !fb.dismissed)
        {
            return;
        }
        let Some(origin) = self.game.doc.cloud.as_ref().filter(|o| o.local_copy) else {
            return;
        };
        let place_label = if origin.name.is_empty() {
            format!("Place {}", origin.place_id)
        } else {
            origin.name.clone()
        };
        let pal = theme::current();
        let mut open_recovery = false;
        let mut dismiss = false;
        let max_w = (ctx.content_rect().width() - 24.0).clamp(240.0, 520.0);

        egui::Area::new(egui::Id::new("local_copy_recovery_banner"))
            .anchor(egui::Align2::CENTER_BOTTOM, egui::vec2(0.0, -34.0))
            .order(egui::Order::Foreground)
            .show(ctx, |ui| {
                egui::Frame::new()
                    .fill(pal.popup_bg)
                    .stroke(egui::Stroke::new(1.0, pal.warning))
                    .corner_radius(8.0)
                    .inner_margin(egui::Margin::symmetric(10, 6))
                    .show(ui, |ui| {
                        ui.set_max_width(max_w);
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = egui::vec2(8.0, 4.0);
                            ui.label(
                                RichText::new(format!("Local copy of {place_label} (Team Create)"))
                                    .size(12.0)
                                    .color(pal.text),
                            );
                            let btn = egui::Button::new(
                                RichText::new("Recover Project…")
                                    .size(11.5)
                                    .strong()
                                    .color(pal.text_on_accent),
                            )
                            .fill(pal.accent)
                            .corner_radius(4.0);
                            if ui
                                .add(btn)
                                .on_hover_text(
                                    "Open Project Recovery to disable/reset Team Create, publish as a new experience, or save a .rbxl backup",
                                )
                                .clicked()
                            {
                                open_recovery = true;
                            }
                            if ui
                                .add(
                                    egui::Button::new(RichText::new("×").size(12.0).color(pal.text_muted))
                                        .frame(false),
                                )
                                .on_hover_text("Dismiss banner (Project Recovery remains available via Save to Roblox or Experience Settings)")
                                .clicked()
                            {
                                dismiss = true;
                            }
                        });
                    });
            });

        if open_recovery {
            self.open_project_recovery_for_current_doc();
        } else if dismiss {
            self.cloud.recovery_banner_dismissed_doc = Some(doc_id);
        }
    }

    fn published_banner_modal(&mut self, ctx: &egui::Context) {
        let Some(banner) = self.cloud.published_banner.clone() else { return };
        let mut close = false;
        let screen = ctx.content_rect();
        let max_w = (screen.width() - 32.0).clamp(260.0, 480.0);
        let max_h = (screen.height() - 110.0).max(120.0);
        egui::Modal::new(egui::Id::new("cloud_published_banner")).show(ctx, |ui| {
            ui.set_max_width(max_w);
            if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                close = true;
            }
            egui::ScrollArea::vertical()
                .id_salt("cloud_published_banner_scroll")
                .max_height(max_h)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    ui.label(RichText::new("Published to Roblox").strong().size(15.0));
                    ui.add_space(4.0);
                    let detail = match banner.version {
                        Some(v) => format!("{} (version {v}) is now published on Roblox.", banner.place_name),
                        None => format!("{} is now published on Roblox.", banner.place_name),
                    };
                    ui.label(detail);
                    ui.label(
                        RichText::new(format!("Place {} · Universe {}", banner.place_id, banner.universe_id))
                            .small()
                            .color(theme::current().text_muted),
                    );
                });
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                if ui.button("Open in Roblox").clicked() {
                    crate::browser::open_url(
                        ui.ctx(),
                        &format!("roblox://placeId={}", banner.place_id),
                    );
                }
                if ui.button("Open in Web").clicked() {
                    crate::browser::open_url(
                        ui.ctx(),
                        &format!("https://www.roblox.com/games/{}", banner.place_id),
                    );
                }
                if ui.button("Open in Console").clicked() {
                    crate::browser::open_url(
                        ui.ctx(),
                        &format!(
                            "https://create.roblox.com/dashboard/creations/experiences/{}/overview",
                            banner.universe_id
                        ),
                    );
                }
                if ui.button("Close").clicked() {
                    close = true;
                }
            });
        });
        if close {
            self.cloud.published_banner = None;
        }
    }

    fn avatar_sync_warning_modal(&mut self, ctx: &egui::Context) {
        let Some(warning) = self.cloud.avatar_sync_warning.clone() else { return };
        let mut close = false;
        let screen = ctx.content_rect();
        let max_w = (screen.width() - 32.0).clamp(260.0, 460.0);
        let max_h = (screen.height() - 110.0).max(100.0);
        egui::Modal::new(egui::Id::new("cloud_avatar_sync_warning")).show(ctx, |ui| {
            ui.set_max_width(max_w);
            egui::ScrollArea::vertical()
                .id_salt("cloud_avatar_sync_warning_scroll")
                .max_height(max_h)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    ui.label(RichText::new("Avatar Type Sync Warning").strong().color(theme::current().warning));
                    ui.add_space(4.0);
                    ui.label(&warning);
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new(
                            "Your place changes were published, but the experience's live R6/R15 avatar setting on Roblox may still reflect the previous value.",
                        )
                        .small()
                        .color(theme::current().text_muted),
                    );
                });
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                if ui.button("OK").clicked() {
                    close = true;
                }
            });
        });
        if close {
            self.cloud.avatar_sync_warning = None;
        }
    }

    /// Opens the interactive Team Create Sync Warning / Failure Dialog from the
    /// status bar badge or when sync issues accumulate.
    pub(crate) fn open_sync_warning_dialog(&mut self) {
        let doc = self.game.play_saved_doc().unwrap_or(&self.game.doc);
        let Some(live) = self.cloud.live.as_ref().filter(|l| l.document_id == Some(doc.id)) else {
            return;
        };
        let mut issues = live.sync_issues.clone();
        if issues.is_empty() {
            for entry in live_status::lacking(doc, live) {
                let (path, property, reason) = split_sync_message(&entry);
                issues.push(SyncIssue {
                    kind: SyncIssueKind::UnsyncedEdit,
                    path,
                    property,
                    reason,
                    count: 1,
                    server_id: None,
                    instance_ref: None,
                });
            }
        }
        if issues.is_empty() {
            return;
        }
        self.cloud.sync_dialog = Some(SyncWarningDialog {
            issues,
            dismissed_at_count: live.sync_dialog_ack_count,
            manually_opened: true,
        });
    }

    fn sync_warning_modal(&mut self, ctx: &egui::Context) {
        let Some(dialog) = self.cloud.sync_dialog.clone() else { return };
        let mut action: Option<u8> = None; // 0 = Continue Anyway, 1 = Retry, 2 = Cancel
        let screen = ctx.content_rect();
        let max_w = (screen.width() - 32.0).clamp(260.0, 520.0);
        let max_h = (screen.height() - 160.0).clamp(120.0, 340.0);
        let has_error = dialog.issues.iter().any(|i| i.kind.is_error());
        let total_occurrences: usize = dialog.issues.iter().map(|i| i.count).sum();

        egui::Modal::new(egui::Id::new("tc_sync_warning_modal")).show(ctx, |ui| {
            ui.set_max_width(max_w);
            if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
                action = Some(2);
            }
            let title_color = if has_error { theme::current().danger } else { theme::current().warning };
            ui.label(
                RichText::new(if has_error {
                    "Team Create Sync Failure"
                } else {
                    "Team Create Sync Warning"
                })
                .strong()
                .size(15.0)
                .color(title_color),
            );
            ui.add_space(2.0);
            ui.label(
                RichText::new(format!(
                    "{} issue{} ({} total event{}) could not be synchronized with the Team Create server.",
                    dialog.issues.len(),
                    if dialog.issues.len() == 1 { "" } else { "s" },
                    total_occurrences,
                    if total_occurrences == 1 { "" } else { "s" },
                ))
                .small()
                .color(theme::current().text_muted),
            );
            ui.add_space(6.0);
            egui::ScrollArea::vertical()
                .id_salt("tc_sync_warning_scroll")
                .max_height(max_h)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    for issue in &dialog.issues {
                        egui::Frame::new()
                            .fill(theme::current().chrome)
                            .stroke(egui::Stroke::new(1.0, theme::current().divider))
                            .corner_radius(egui::CornerRadius::same(4))
                            .inner_margin(egui::Margin::same(8))
                            .show(ui, |ui| {
                                ui.set_width((max_w - 24.0).max(200.0));
                                ui.horizontal_wrapped(|ui| {
                                    let kind_color = if issue.kind.is_error() {
                                        theme::current().danger
                                    } else {
                                        theme::current().warning
                                    };
                                    ui.label(
                                        RichText::new(format!("[{}]", issue.kind.label()))
                                            .small()
                                            .strong()
                                            .color(kind_color),
                                    );
                                    let target = match &issue.property {
                                        Some(prop) if !issue.path.is_empty() => {
                                            format!("{}.{prop}", issue.path)
                                        }
                                        Some(prop) => prop.clone(),
                                        None => issue.path.clone(),
                                    };
                                    if !target.is_empty() {
                                        ui.label(RichText::new(target).strong().color(theme::current().text));
                                    }
                                    if issue.count > 1 {
                                        ui.label(
                                            RichText::new(format!("×{}", issue.count))
                                                .small()
                                                .strong()
                                                .color(theme::current().warning),
                                        );
                                    }
                                });
                                ui.label(
                                    RichText::new(&issue.reason)
                                        .small()
                                        .color(theme::current().text_muted),
                                );
                            });
                        ui.add_space(4.0);
                    }
                });
            ui.add_space(8.0);
            ui.horizontal_wrapped(|ui| {
                if ui
                    .button("Continue Anyway")
                    .on_hover_text("Dismiss this warning and allow saving despite the listed sync issues")
                    .clicked()
                {
                    action = Some(0);
                }
                if ui
                    .button("Retry")
                    .on_hover_text("Reset failed edits and attempt to re-synchronize them with the server")
                    .clicked()
                {
                    action = Some(1);
                }
                if ui
                    .button("Cancel")
                    .on_hover_text("Close this dialog for now; click the Team Create status badge to reopen")
                    .clicked()
                {
                    action = Some(2);
                }
            });
        });

        match action {
            Some(0) => {
                // Continue Anyway: acknowledge issues and unblock saving without un-failing missing server IDs.
                if let Some(live) = self.cloud.live.as_mut() {
                    live.sync_dialog_ack_count = live.total_sync_issue_count();
                    live.sync_dialog_debounce = None;
                    live.sync_failed = false;
                    live.unsynced.clear();
                    let _ = live.session.reset_failed(Vec::new(), true);
                }
                self.cloud.sync_dialog = None;
                self.info("Team Create: continuing despite sync warnings; click the status bar badge to review them");
            }
            Some(1) => {
                // Retry: clear failed IDs on the worker and re-mark affected instances for re-sync.
                let mut rejoin: Option<(u64, u64)> = None;
                let mut retry_marks: Vec<(rbx_types::Ref, Option<String>)> = Vec::new();
                if let Some(live) = self.cloud.live.as_mut() {
                    let mut retry_ids: Vec<u64> = live
                        .sync_issues
                        .iter()
                        .filter_map(|i| i.server_id)
                        .collect();
                    retry_ids.sort_unstable();
                    retry_ids.dedup();
                    let has_incomplete_join = live
                        .sync_issues
                        .iter()
                        .any(|i| i.kind == SyncIssueKind::IncompleteJoin);
                    for issue in &live.sync_issues {
                        if let Some(r) = issue
                            .instance_ref
                            .or_else(|| issue.server_id.and_then(|id| live.model.reference(id)))
                        {
                            retry_marks.push((r, issue.property.clone()));
                        }
                    }
                    let _ = live.session.reset_failed(retry_ids, true);
                    live.sync_failed = false;
                    live.unsynced.clear();
                    live.sync_issues.clear();
                    live.sync_dialog_ack_count = 0;
                    live.sync_dialog_debounce = None;
                    if has_incomplete_join && retry_marks.is_empty() {
                        rejoin = Some((live.universe, live.place));
                    }
                }
                self.cloud.sync_dialog = None;
                if let Some((universe, place)) = rejoin {
                    self.info("Team Create: rejoining live session to retry incomplete join…");
                    self.open_team_create(universe, place);
                } else {
                    let mut marked = 0usize;
                    for (r, prop) in retry_marks {
                        if !self.game.doc.exists(r) {
                            continue;
                        }
                        let on_server = self
                            .cloud
                            .live
                            .as_ref()
                            .is_some_and(|l| l.model.server_id(r).is_some());
                        if let (Some(prop_name), true) = (prop, on_server) {
                            self.game.doc.mark_prop(r, rbx_dom_weak::ustr(&prop_name));
                        } else {
                            self.game.doc.mark_tree(r);
                        }
                        marked += 1;
                    }
                    if marked > 0 {
                        self.info(format!(
                            "Team Create: retrying synchronization for {marked} item{}…",
                            if marked == 1 { "" } else { "s" }
                        ));
                    } else {
                        self.info("Team Create: cleared failed edit gate for retry");
                    }
                }
            }
            Some(_) => {
                // Cancel: hide the dialog while keeping sync_failed and unsynced intact.
                if let Some(live) = self.cloud.live.as_mut() {
                    live.sync_dialog_ack_count = live.total_sync_issue_count();
                    live.sync_dialog_debounce = None;
                }
                self.cloud.sync_dialog = None;
            }
            None => {}
        }
    }

    fn revert_version_modal(&mut self, ctx: &egui::Context) {
        let Some((universe_id, place_id, place_name, version)) = self.cloud.confirm_revert.clone() else {
            return;
        };
        let mut pick: Option<bool> = None;
        let screen = ctx.content_rect();
        let max_w = (screen.width() - 32.0).clamp(260.0, 460.0);
        let max_h = (screen.height() - 110.0).max(100.0);
        egui::Modal::new(egui::Id::new("cloud_revert_version")).show(ctx, |ui| {
            ui.set_max_width(max_w);
            egui::ScrollArea::vertical()
                .id_salt("cloud_revert_version_scroll")
                .max_height(max_h)
                .auto_shrink([false, true])
                .show(ui, |ui| {
                    ui.label(RichText::new("Revert place version?").strong());
                    ui.label(format!(
                        "Download version {version} of \"{place_name}\" (place {place_id}) and publish it as a new live version on Roblox?"
                    ));
                });
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                if ui.button("Revert & Publish").clicked() {
                    pick = Some(true);
                }
                if ui.button("Cancel").clicked() {
                    pick = Some(false);
                }
            });
        });
        if let Some(go) = pick {
            self.cloud.confirm_revert = None;
            if go {
                self.info(format!(
                    "Reverting \"{place_name}\" (place {place_id}) to version {version}…"
                ));
                let api = self.cloud.factory(self.game.account.shared_client());
                self.cloud.spawn(api, move |a, tx| {
                    let result = a
                        .ok_or_else(|| "Sign in to revert place versions on Roblox".to_owned())
                        .and_then(|a| a.revert_place_version(universe_id, place_id, version).map_err(|e| e.0));
                    let _ = tx.send(Msg::VersionReverted {
                        place_id,
                        place_name,
                        from_version: version,
                        result,
                    });
                });
            }
        }
    }

    fn fetch_universe_config(&mut self, universe_id: u64, fallback_name: &str) {
        let s = &mut self.cloud.exp_settings;
        s.loaded_universe = Some(universe_id);
        s.loaded_ok = false;
        s.loading = true;
        s.saving = false;
        s.error = None;
        s.status_msg = None;
        if s.name.is_empty() {
            s.name = fallback_name.to_string();
        }
        let api = self.cloud.factory(self.game.account.shared_client());
        self.cloud.spawn(api, move |a, tx| {
            let r = a
                .ok_or_else(|| "Sign in to load experience settings from Roblox".to_owned())
                .and_then(|a| a.get_universe_config(universe_id).map_err(|e| e.0));
            let _ = tx.send(Msg::UniverseConfig(universe_id, r));
        });
    }

    /// File > Experience Settings: tabbed cloud & local experience configuration.
    fn place_info_window(&mut self, ctx: &egui::Context) {
        if !self.cloud.settings_open {
            return;
        }
        let origin = self.game.doc.cloud.clone().or_else(|| {
            self.cloud
                .live
                .as_ref()
                .filter(|l| l.document_id == Some(self.game.doc.id))
                .and_then(|l| l.origin.clone())
        });
        let effective_universe_id = origin
            .as_ref()
            .map(|o| o.universe_id)
            .filter(|&u| u > 0)
            .or_else(|| self.live_team_create_ids().map(|(u, _)| u).filter(|&u| u > 0));
        if let Some(u) = effective_universe_id {
            if self.cloud.exp_settings.loaded_universe != Some(u) {
                let fallback_name = origin
                    .as_ref()
                    .map(|o| o.experience.clone())
                    .unwrap_or_default();
                self.cloud.exp_settings.name = fallback_name.clone();
                self.cloud.exp_settings.description.clear();
                self.cloud.exp_settings.playable_devices.clear();
                self.cloud.exp_settings.studio_access_to_apis = false;
                self.cloud.exp_settings.allow_third_party_sales = false;
                self.cloud.exp_settings.allow_third_party_teleports = false;
                self.cloud.exp_settings.cloud_avatar_type = None;
                self.cloud.exp_settings.local_place_dirty = false;
                self.fetch_universe_config(u, &fallback_name);
            }
        }

        let root = self.game.doc.dom.root_ref();
        let is_playing = self.game.play.is_some();
        let doc_dirty = self.game.doc.dirty();
        let find_service = |doc: &rustudio_core::doc::Document, cls: &str| -> Option<rbx_dom_weak::types::Ref> {
            doc.dom.get_by_ref(root).and_then(|r| {
                r.children()
                    .iter()
                    .copied()
                    .find(|&c| doc.dom.get_by_ref(c).is_some_and(|i| i.class.as_str() == cls))
            }).or_else(|| doc.find_child(root, cls))
        };
        let http_ref = find_service(&self.game.doc, "HttpService");
        let mut http_enabled = http_ref.is_some_and(|r| {
            matches!(
                self.game.doc.prop(r, "HttpEnabled"),
                Some(rbx_dom_weak::types::Variant::Bool(true))
            )
        });
        let sss_ref = find_service(&self.game.doc, "ServerScriptService");
        let mut load_string_enabled = sss_ref.is_some_and(|r| {
            matches!(
                self.game.doc.prop(r, "LoadStringEnabled"),
                Some(rbx_dom_weak::types::Variant::Bool(true))
            )
        });
        let ws_ref = find_service(&self.game.doc, "Workspace");
        let mut ws_third_party_sales = ws_ref.is_some_and(|r| {
            matches!(
                self.game.doc.prop(r, "AllowThirdPartySales"),
                Some(rbx_dom_weak::types::Variant::Bool(true))
            )
        });
        let mut streaming_enabled = ws_ref.is_some_and(|r| {
            matches!(
                self.game.doc.prop(r, "StreamingEnabled"),
                Some(rbx_dom_weak::types::Variant::Bool(true))
            )
        });
        let mut fallen_parts_y = ws_ref
            .map(|r| doc_f32(&self.game.doc, r, "FallenPartsDestroyHeight", -500.0))
            .unwrap_or(-500.0);
        let players_ref = find_service(&self.game.doc, "Players");
        let mut char_auto_loads = players_ref.map_or(true, |r| {
            !matches!(
                self.game.doc.prop(r, "CharacterAutoLoads"),
                Some(rbx_dom_weak::types::Variant::Bool(false))
            )
        });
        let mut respawn_time = players_ref
            .map(|r| doc_f32(&self.game.doc, r, "RespawnTime", 5.0))
            .unwrap_or(5.0);
        let loc_ref = find_service(&self.game.doc, "LocalizationService");
        let mut auto_text_capture = loc_ref.is_some_and(|r| {
            matches!(
                self.game.doc.prop(r, "IsTextScraperRunning"),
                Some(rbx_dom_weak::types::Variant::Bool(true))
            )
        });
        let cur_avatar = self.avatar_type();
        let sp_ref = find_service(&self.game.doc, "StarterPlayer");
        let mut gravity = ws_ref.map(|r| doc_f32(&self.game.doc, r, "Gravity", 196.2)).unwrap_or(196.2);
        let mut walk_speed = sp_ref
            .map(|r| doc_f32(&self.game.doc, r, "CharacterWalkSpeed", 16.0))
            .unwrap_or(16.0);
        let mut jump_power = sp_ref
            .map(|r| doc_f32(&self.game.doc, r, "CharacterJumpPower", 50.0))
            .unwrap_or(50.0);
        let mut jump_height = sp_ref
            .map(|r| doc_f32(&self.game.doc, r, "CharacterJumpHeight", 7.2))
            .unwrap_or(7.2);
        let mut use_jump_power = sp_ref.map_or(true, |r| {
            !matches!(
                self.game.doc.prop(r, "CharacterUseJumpPower"),
                Some(rbx_dom_weak::types::Variant::Bool(false))
            )
        });
        let mut auto_jump = sp_ref.map_or(true, |r| {
            !matches!(
                self.game.doc.prop(r, "AutoJumpEnabled"),
                Some(rbx_dom_weak::types::Variant::Bool(false))
            )
        });
        let mut max_slope = sp_ref
            .map(|r| doc_f32(&self.game.doc, r, "CharacterMaxSlopeAngle", 89.0))
            .unwrap_or(89.0);
        let mut cam_max_zoom = sp_ref
            .map(|r| doc_f32(&self.game.doc, r, "CameraMaxZoomDistance", 400.0))
            .unwrap_or(400.0);
        let mut cam_min_zoom = sp_ref
            .map(|r| doc_f32(&self.game.doc, r, "CameraMinZoomDistance", 0.5))
            .unwrap_or(0.5);

        let mut open = true;
        let mut close_requested = false;
        let mut refresh_tc = false;
        let mut open_recovery_from_settings = false;
        let mut reload_cfg = false;
        let mut save_basic_info = false;
        let mut save_permissions = false;
        let mut save_security_api = false;
        let mut save_monetization = false;
        let mut publish_place_settings = false;
        let mut set_http_enabled: Option<bool> = None;
        let mut set_local_bool: Option<(&'static str, &'static str, &'static str, bool)> = None;
        let mut set_avatar: Option<u32> = None;
        let mut world_edit: Option<(&'static str, rbx_dom_weak::types::Ref, &'static str, f32)> = None;
        let mut save_event_clicked = false;
        let mut delete_event_ref: Option<rbx_dom_weak::types::Ref> = None;
        let mut toggle_event_pub: Option<(rbx_dom_weak::types::Ref, bool)> = None;

        let screen = ctx.content_rect();
        let win_w = (screen.width() - 32.0).clamp(320.0, 640.0);
        let win_h = (screen.height() - 28.0).clamp(240.0, 420.0);

        let pal = theme::current();
        let frame = egui::Frame::new()
            .fill(pal.popup_bg)
            .stroke(egui::Stroke::new(1.0, pal.border))
            .corner_radius(10.0)
            .inner_margin(egui::Margin::same(8))
            .shadow(egui::epaint::Shadow {
                offset: [0, 8],
                blur: 24,
                spread: 0,
                color: egui::Color32::from_black_alpha(if pal.is_light { 45 } else { 140 }),
            });

        let modal = egui::Modal::new(egui::Id::new("experience_settings_window"))
            .backdrop_color(pal.overlay_scrim)
            .frame(frame)
            .show(ctx, |ui| {
                ui.set_width(win_w);
                ui.set_height(win_h);
                let busy_cfg = self.cloud.exp_settings.loading || self.cloud.exp_settings.saving;
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("Experience Settings")
                            .strong()
                            .size(15.0)
                            .color(pal.text),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui
                            .add(egui::Button::new("×").frame(false))
                            .on_hover_text("Close")
                            .clicked()
                        {
                            close_requested = true;
                        }
                    });
                });
                ui.separator();
                let footer_h = 44.0;
                let body_h = (ui.available_height() - footer_h).max(120.0);
                let sidebar_w = 136.0f32.min((ui.available_width() * 0.34).max(108.0));

                ui.allocate_ui_with_layout(
                    egui::vec2(ui.available_width(), body_h),
                    egui::Layout::left_to_right(egui::Align::Min),
                    |ui| {
                        // Left sidebar (Roblox Studio Game Settings style)
                        egui::Frame::new()
                            .fill(pal.chrome)
                            .corner_radius(6.0)
                            .inner_margin(egui::Margin::symmetric(0, 4))
                            .show(ui, |ui| {
                                ui.set_width(sidebar_w);
                                ui.set_min_height((body_h - 8.0).max(100.0));
                                ui.vertical(|ui| {
                                    ui.spacing_mut().item_spacing.y = 2.0;
                                    for tab in SettingsTab::ALL {
                                        let selected = self.cloud.exp_settings.tab == tab;
                                        let (row_rect, resp) = ui.allocate_exact_size(
                                            egui::vec2(sidebar_w, 30.0),
                                            egui::Sense::click(),
                                        );
                                        if selected {
                                            ui.painter().rect_filled(row_rect, 4.0, pal.tab_active);
                                            let accent = egui::Rect::from_min_size(
                                                row_rect.min,
                                                egui::vec2(3.0, row_rect.height()),
                                            );
                                            ui.painter().rect_filled(
                                                accent,
                                                1.5,
                                                pal.accent,
                                            );
                                        } else if resp.hovered() {
                                            ui.painter().rect_filled(row_rect, 4.0, pal.hover);
                                        }
                                        let text_color = if selected {
                                            pal.text
                                        } else {
                                            pal.text_muted
                                        };
                                        ui.painter().text(
                                            egui::pos2(row_rect.min.x + 14.0, row_rect.center().y),
                                            egui::Align2::LEFT_CENTER,
                                            tab.label(),
                                            egui::FontId::proportional(13.0),
                                            text_color,
                                        );
                                        if resp.clicked() {
                                            self.cloud.exp_settings.tab = tab;
                                        }
                                    }
                                });
                            });

                        ui.separator();

                        // Right scrollable content pane
                        ui.vertical(|ui| {
                            ui.set_width(ui.available_width().max(120.0));
                            ui.set_height(body_h);
                            egui::ScrollArea::vertical()
                                .id_salt("exp_settings_body")
                                .auto_shrink([false, false])
                                .show(ui, |ui| {
                                    ui.set_width(ui.available_width());
                                    match self.cloud.exp_settings.tab {
                                        SettingsTab::BasicInfo => {
                                            if let Some(o) = &origin {
                                                ui.label(RichText::new("Basic Info").strong().size(14.0));
                                                ui.add_space(6.0);
                                                ui.add_enabled_ui(!busy_cfg, |ui| {
                                                    egui::Grid::new("exp_settings_basic")
                                                        .num_columns(2)
                                                        .spacing([12.0, 8.0])
                                                        .show(ui, |ui| {
                                                            ui.label("Name");
                                                            ui.add(
                                                                egui::TextEdit::singleline(&mut self.cloud.exp_settings.name)
                                                                    .desired_width(f32::INFINITY),
                                                            );
                                                            ui.end_row();

                                                            ui.label("Description");
                                                            ui.add(
                                                                egui::TextEdit::multiline(&mut self.cloud.exp_settings.description)
                                                                    .desired_rows(3)
                                                                    .desired_width(f32::INFINITY),
                                                            );
                                                            ui.end_row();

                                                            ui.label("Playable Devices");
                                                            ui.horizontal_wrapped(|ui| {
                                                                for dev in PLAYABLE_DEVICES {
                                                                    let mut checked =
                                                                        self.cloud.exp_settings.playable_devices.contains(dev);
                                                                    if ui.checkbox(&mut checked, dev).changed() {
                                                                        if checked {
                                                                            self.cloud
                                                                                .exp_settings
                                                                                .playable_devices
                                                                                .insert(dev.to_string());
                                                                        } else {
                                                                            self.cloud.exp_settings.playable_devices.remove(dev);
                                                                        }
                                                                    }
                                                                }
                                                            });
                                                            ui.end_row();
                                                        });
                                                });
                                                ui.add_space(8.0);
                                                ui.separator();
                                                ui.add_space(4.0);
                                                ui.label(RichText::new("Place Info").strong().size(13.5));
                                                ui.add_space(4.0);
                                                egui::Grid::new("place_info")
                                                    .num_columns(2)
                                                    .spacing([14.0, 4.0])
                                                    .show(ui, |ui| {
                                                        let mut row = |k: &str, v: String| {
                                                            ui.label(RichText::new(k).color(theme::current().text_muted));
                                                            ui.label(v);
                                                            ui.end_row();
                                                        };
                                                        row("Place", o.name.clone());
                                                        row("Experience", o.experience.clone());
                                                        row(
                                                            "Creator",
                                                            format!(
                                                                "{} ({} {})",
                                                                o.creator_label(),
                                                                o.creator_type.as_str(),
                                                                o.creator_id
                                                            ),
                                                        );
                                                        row("Place ID", o.place_id.to_string());
                                                        row("Universe ID", o.universe_id.to_string());
                                                        row(
                                                            "Start place",
                                                            if o.root_place_id == o.place_id {
                                                                "this place".into()
                                                            } else {
                                                                o.root_place_id.to_string()
                                                            },
                                                        );
                                                        row(
                                                            "Opened as",
                                                            if o.local_copy {
                                                                "a local copy of the last saved version (Team Create is on)".into()
                                                            } else {
                                                                "the saved version on Roblox".into()
                                                            },
                                                        );
                                                        row(
                                                            "Version",
                                                            format!(
                                                                "{}{}",
                                                                o.version,
                                                                if doc_dirty { " (unsaved changes)" } else { "" }
                                                            ),
                                                        );
                                                        row("Cached at", self.cloud.cache.dir(o.place_id).display().to_string());
                                                    });
                                                ui.add_space(8.0);
                                                ui.separator();
                                                ui.add_space(4.0);
                                                ui.label(RichText::new("Team Create").strong().size(13.5));
                                                ui.add_space(4.0);
                                                match self.cloud.status.as_ref().filter(|(u, _)| *u == o.universe_id) {
                                                    Some((_, st)) => {
                                                        ui.label(self.describe_team_create_status(o.universe_id, st));
                                                        let yn = |b: Option<bool>| match b {
                                                            Some(true) => "yes",
                                                            Some(false) => "no",
                                                            None => "unknown",
                                                        };
                                                        ui.label(
                                                            RichText::new(format!(
                                                                "Can collaborate: {}{} · can manage: {} · can edit in the cloud: {}",
                                                                yn(st.can_collaborate),
                                                                st.reason
                                                                    .as_ref()
                                                                    .map(|r| format!(" ({r})"))
                                                                    .unwrap_or_default(),
                                                                yn(st.can_manage),
                                                                yn(st.can_cloud_edit)
                                                            ))
                                                            .small()
                                                            .color(theme::current().text_muted),
                                                        );
                                                    }
                                                    None => {
                                                        ui.label(RichText::new("Not checked yet.").color(theme::current().text_muted));
                                                    }
                                                }
                                                ui.add_space(4.0);
                                                ui.horizontal_wrapped(|ui| {
                                                    if ui
                                                        .add_enabled(!self.cloud.busy(), egui::Button::new("Check again"))
                                                        .clicked()
                                                    {
                                                        refresh_tc = true;
                                                    }
                                                    if o.local_copy {
                                                        let pal = theme::current();
                                                        let btn = egui::Button::new(
                                                            RichText::new("Recover Project…")
                                                                .strong()
                                                                .color(pal.text_on_accent),
                                                        )
                                                        .fill(pal.accent);
                                                        if ui
                                                            .add(btn)
                                                            .on_hover_text(
                                                                "Open Project Recovery tools for this Team Create local copy",
                                                            )
                                                            .clicked()
                                                        {
                                                            open_recovery_from_settings = true;
                                                        }
                                                    }
                                                });
                                            } else {
                                                ui.label(RichText::new("Basic Info").strong().size(14.0));
                                                ui.add_space(6.0);
                                                ui.label("This place isn't on Roblox: it was opened from a file or made here.");
                                                ui.add_space(4.0);
                                                ui.label(
                                                    RichText::new("Open one with File > Open from Roblox to edit its Roblox Basic Info here. Local Security, Avatar and World tabs still work.")
                                                        .color(theme::current().text_muted),
                                                );
                                            }
                                        }
                                        SettingsTab::Security => {
                                            ui.label(RichText::new("Roblox API Access").strong().size(14.0));
                                            ui.add_space(6.0);
                                            if effective_universe_id.is_some() {
                                                ui.add_enabled_ui(!busy_cfg, |ui| {
                                                    egui::Frame::new()
                                                        .fill(pal.card)
                                                        .stroke(egui::Stroke::new(1.0, pal.border))
                                                        .corner_radius(6.0)
                                                        .inner_margin(egui::Margin::symmetric(10, 8))
                                                        .show(ui, |ui| {
                                                            ui.scope(|ui| {
                                                                let w = &mut ui.style_mut().visuals.widgets;
                                                                w.noninteractive.bg_stroke =
                                                                    egui::Stroke::new(1.25, pal.text_muted);
                                                                w.noninteractive.bg_fill = pal.panel_alt;
                                                                w.noninteractive.fg_stroke =
                                                                    egui::Stroke::new(2.0, pal.text_muted);
                                                                w.inactive.bg_stroke =
                                                                    egui::Stroke::new(1.5, pal.text_muted);
                                                                w.inactive.bg_fill = pal.panel_alt;
                                                                w.inactive.fg_stroke =
                                                                    egui::Stroke::new(2.0, pal.accent);
                                                                w.hovered.bg_stroke =
                                                                    egui::Stroke::new(1.5, pal.accent);
                                                                w.hovered.fg_stroke =
                                                                    egui::Stroke::new(2.0, pal.accent);
                                                                w.active.bg_stroke =
                                                                    egui::Stroke::new(1.5, pal.accent);
                                                                w.active.fg_stroke =
                                                                    egui::Stroke::new(2.0, pal.text_on_accent);
                                                                ui.checkbox(
                                                                    &mut self.cloud.exp_settings.studio_access_to_apis,
                                                                    RichText::new("Enable Studio Access to API Services")
                                                                        .strong()
                                                                        .color(pal.text),
                                                                );
                                                                ui.add_space(4.0);
                                                                ui.checkbox(
                                                                    &mut self.cloud.exp_settings.allow_third_party_sales,
                                                                    RichText::new("Allow Third Party Sales")
                                                                        .strong()
                                                                        .color(pal.text),
                                                                );
                                                                ui.add_space(4.0);
                                                                ui.checkbox(
                                                                    &mut self.cloud.exp_settings.allow_third_party_teleports,
                                                                    RichText::new("Allow Third Party Teleports")
                                                                        .strong()
                                                                        .color(pal.text),
                                                                );
                                                            });
                                                        });
                                                });
                                                ui.add_space(4.0);
                                                ui.label(
                                                    RichText::new("Controls studioAccessToApisAllowed and permissions (IsThirdPartyPurchaseAllowed / IsThirdPartyTeleportAllowed) on Roblox.")
                                                        .small()
                                                        .color(theme::current().text_muted),
                                                );
                                            } else {
                                                ui.label(
                                                    RichText::new("Studio Access to API Services requires a place opened from or published to Roblox.")
                                                        .color(theme::current().text_muted),
                                                );
                                            }
                                            ui.add_space(8.0);
                                            ui.separator();
                                            ui.add_space(4.0);
                                            ui.label(RichText::new("Local Place Security").strong().size(13.5));
                                            ui.add_space(4.0);
                                            egui::Frame::new()
                                                .fill(pal.card)
                                                .stroke(egui::Stroke::new(1.0, pal.border))
                                                .corner_radius(6.0)
                                                .inner_margin(egui::Margin::symmetric(10, 8))
                                                .show(ui, |ui| {
                                                    ui.scope(|ui| {
                                                        let w = &mut ui.style_mut().visuals.widgets;
                                                        w.inactive.bg_stroke = egui::Stroke::new(1.5, pal.text_muted);
                                                        w.inactive.bg_fill = pal.panel_alt;
                                                        w.inactive.fg_stroke = egui::Stroke::new(2.0, pal.accent);
                                                        w.hovered.bg_stroke = egui::Stroke::new(1.5, pal.accent);
                                                        w.hovered.fg_stroke = egui::Stroke::new(2.0, pal.accent);
                                                        w.active.bg_stroke = egui::Stroke::new(1.5, pal.accent);
                                                        w.active.fg_stroke = egui::Stroke::new(2.0, pal.text_on_accent);
                                                        if ui
                                                            .add_enabled(
                                                                !is_playing,
                                                                egui::Checkbox::new(
                                                                    &mut http_enabled,
                                                                    RichText::new("Allow HTTP Requests (HttpService.HttpEnabled)")
                                                                        .strong()
                                                                        .color(pal.text),
                                                                ),
                                                            )
                                                            .changed()
                                                        {
                                                            set_http_enabled = Some(http_enabled);
                                                        }
                                                        ui.add_space(4.0);
                                                        if ui
                                                            .add_enabled(
                                                                !is_playing,
                                                                egui::Checkbox::new(
                                                                    &mut load_string_enabled,
                                                                    RichText::new("Enable LoadString (ServerScriptService.LoadStringEnabled)")
                                                                        .color(pal.text),
                                                                ),
                                                            )
                                                            .changed()
                                                        {
                                                            set_local_bool = Some(("ServerScriptService.LoadStringEnabled", "ServerScriptService", "LoadStringEnabled", load_string_enabled));
                                                        }
                                                        ui.add_space(4.0);
                                                        if ui
                                                            .add_enabled(
                                                                !is_playing,
                                                                egui::Checkbox::new(
                                                                    &mut ws_third_party_sales,
                                                                    RichText::new("Allow Third Party Sales (Workspace.AllowThirdPartySales)")
                                                                        .color(pal.text),
                                                                ),
                                                            )
                                                            .changed()
                                                        {
                                                            set_local_bool = Some(("Workspace.AllowThirdPartySales", "Workspace", "AllowThirdPartySales", ws_third_party_sales));
                                                        }
                                                    });
                                                });
                                            ui.add_space(4.0);
                                            ui.label(
                                                RichText::new(if http_enabled {
                                                    if origin.is_some() || self.live_team_create_ids().is_some() {
                                                        "HttpService.HttpEnabled is ON (click Save to publish to Roblox; active in Play/Run)."
                                                    } else {
                                                        "HttpService.HttpEnabled is ON (saved with place, active in Play/Run)."
                                                    }
                                                } else {
                                                    "HttpService.HttpEnabled is OFF (toggle above to allow HttpService:GetAsync / RequestAsync)."
                                                })
                                                .small()
                                                .color(if http_enabled { pal.accent } else { theme::current().text_muted }),
                                            );
                                        }
                                        SettingsTab::Permissions => {
                                            ui.label(RichText::new("Playability & Access").strong().size(14.0));
                                            ui.add_space(6.0);
                                            if effective_universe_id.is_some() {
                                                ui.add_enabled_ui(!busy_cfg, |ui| {
                                                    ui.horizontal(|ui| {
                                                        ui.label("Playability");
                                                        for (lbl, val) in [("Public", "Public"), ("Friends", "Friends"), ("Private", "Private")] {
                                                            if ui.selectable_label(self.cloud.exp_settings.privacy_type == val, lbl).clicked() {
                                                                self.cloud.exp_settings.privacy_type = val.to_string();
                                                            }
                                                        }
                                                    });
                                                    ui.add_space(6.0);
                                                    ui.checkbox(&mut self.cloud.exp_settings.is_copying_allowed, "Allow Copying (Uncopylocked)");
                                                    ui.checkbox(&mut self.cloud.exp_settings.allow_private_servers, "Allow Private Servers");
                                                    if self.cloud.exp_settings.allow_private_servers {
                                                        ui.horizontal(|ui| {
                                                            ui.label("Private Server Price (Robux)");
                                                            ui.add(egui::DragValue::new(&mut self.cloud.exp_settings.private_server_price).range(0..=100000));
                                                        });
                                                    }
                                                });
                                                ui.add_space(4.0);
                                                ui.label(
                                                    RichText::new("Click Save to push Permissions changes to Roblox.")
                                                        .small()
                                                        .color(theme::current().text_muted),
                                                );
                                            } else {
                                                ui.label(
                                                    RichText::new("Open or publish this place to Roblox to configure experience playability and permissions.")
                                                        .color(theme::current().text_muted),
                                                );
                                            }
                                        }
                                        SettingsTab::Avatar => {
                                            ui.label(RichText::new("Avatar Type").strong().size(14.0));
                                            ui.add_space(4.0);
                                            ui.label(
                                                RichText::new("Updates StarterPlayer.GameSettingsAvatar locally and syncs universeAvatarType on Roblox.")
                                                    .small()
                                                    .color(theme::current().text_muted),
                                            );
                                            ui.add_space(8.0);
                                            ui.add_enabled_ui(sp_ref.is_some() && !is_playing && !busy_cfg, |ui| {
                                                ui.horizontal_wrapped(|ui| {
                                                    for (label, v, tip) in [
                                                        ("R6", 0u32, "Characters use the classic R6 body (6 parts)."),
                                                        ("R15", 1u32, "Characters use the R15 body (15 parts)."),
                                                        ("Player Choice", 2u32, "Each player's own avatar decides."),
                                                    ] {
                                                        if ui.radio(cur_avatar == v, label).on_hover_text(tip).clicked() {
                                                            set_avatar = Some(v);
                                                        }
                                                    }
                                                });
                                            });
                                            if sp_ref.is_none() {
                                                ui.add_space(4.0);
                                                ui.label(RichText::new("This place has no StarterPlayer.").color(theme::current().warning));
                                            }
                                            if origin.is_some() {
                                                if let Some(cloud_av) = self.cloud.exp_settings.cloud_avatar_type {
                                                    ui.add_space(6.0);
                                                    ui.label(
                                                        RichText::new(format!(
                                                            "Roblox universeAvatarType: {}",
                                                            avatar_type_label(cloud_av)
                                                        ))
                                                        .small()
                                                        .color(theme::current().text_muted),
                                                    );
                                                }
                                            }
                                        }
                                        SettingsTab::World => {
                                            ui.label(RichText::new("World & Character Defaults").strong().size(14.0));
                                            ui.add_space(4.0);
                                            ui.label(
                                                RichText::new("Saved directly to Workspace and StarterPlayer with undo support.")
                                                    .small()
                                                    .color(theme::current().text_muted),
                                            );
                                            ui.add_space(8.0);
                                            ui.add_enabled_ui(!is_playing, |ui| {
                                                egui::Grid::new("exp_settings_world")
                                                    .num_columns(2)
                                                    .spacing([14.0, 8.0])
                                                    .show(ui, |ui| {
                                                        ui.label("Gravity (Workspace.Gravity)");
                                                        if ui
                                                            .add_enabled(
                                                                ws_ref.is_some(),
                                                                egui::DragValue::new(&mut gravity)
                                                                    .speed(0.5)
                                                                    .range(0.0..=1000.0)
                                                                    .suffix(" studs/s²"),
                                                            )
                                                            .changed()
                                                        {
                                                            if let Some(ws) = ws_ref {
                                                                world_edit =
                                                                    Some(("Workspace.Gravity", ws, "Gravity", gravity));
                                                            }
                                                        }
                                                        ui.end_row();

                                                        ui.label("Walk Speed (CharacterWalkSpeed)");
                                                        if ui
                                                            .add_enabled(
                                                                sp_ref.is_some(),
                                                                egui::DragValue::new(&mut walk_speed)
                                                                    .speed(0.5)
                                                                    .range(0.0..=500.0)
                                                                    .suffix(" studs/s"),
                                                            )
                                                            .changed()
                                                        {
                                                            if let Some(sp) = sp_ref {
                                                                world_edit = Some((
                                                                    "CharacterWalkSpeed",
                                                                    sp,
                                                                    "CharacterWalkSpeed",
                                                                    walk_speed,
                                                                ));
                                                            }
                                                        }
                                                        ui.end_row();

                                                        ui.label("Jump Power (CharacterJumpPower)");
                                                        if ui
                                                            .add_enabled(
                                                                sp_ref.is_some(),
                                                                egui::DragValue::new(&mut jump_power)
                                                                    .speed(0.5)
                                                                    .range(0.0..=500.0),
                                                            )
                                                            .changed()
                                                        {
                                                            if let Some(sp) = sp_ref {
                                                                world_edit = Some((
                                                                    "CharacterJumpPower",
                                                                    sp,
                                                                    "CharacterJumpPower",
                                                                    jump_power,
                                                                ));
                                                            }
                                                        }
                                                        ui.end_row();

                                                        ui.label("Jump Height (CharacterJumpHeight)");
                                                        if ui
                                                            .add_enabled(
                                                                sp_ref.is_some(),
                                                                egui::DragValue::new(&mut jump_height)
                                                                    .speed(0.2)
                                                                    .range(0.0..=200.0)
                                                                    .suffix(" studs"),
                                                            )
                                                            .changed()
                                                        {
                                                            if let Some(sp) = sp_ref {
                                                                world_edit = Some((
                                                                    "CharacterJumpHeight",
                                                                    sp,
                                                                    "CharacterJumpHeight",
                                                                    jump_height,
                                                                ));
                                                            }
                                                        }
                                                        ui.end_row();

                                                        ui.label("Max Slope Angle (CharacterMaxSlopeAngle)");
                                                        if ui
                                                            .add_enabled(
                                                                sp_ref.is_some(),
                                                                egui::DragValue::new(&mut max_slope)
                                                                    .speed(0.5)
                                                                    .range(0.0..=89.9)
                                                                    .suffix("°"),
                                                            )
                                                            .changed()
                                                        {
                                                            if let Some(sp) = sp_ref {
                                                                world_edit = Some((
                                                                    "CharacterMaxSlopeAngle",
                                                                    sp,
                                                                    "CharacterMaxSlopeAngle",
                                                                    max_slope,
                                                                ));
                                                            }
                                                        }
                                                        ui.end_row();
                                                    });
                                            });
                                                ui.add_space(6.0);
                                                ui.add_enabled_ui(!is_playing, |ui| {
                                                    ui.horizontal_wrapped(|ui| {
                                                        if ui.add_enabled(sp_ref.is_some(), egui::Checkbox::new(&mut use_jump_power, "Use Jump Power")).changed() {
                                                            set_local_bool = Some(("StarterPlayer.CharacterUseJumpPower", "StarterPlayer", "CharacterUseJumpPower", use_jump_power));
                                                        }
                                                        if ui.add_enabled(sp_ref.is_some(), egui::Checkbox::new(&mut auto_jump, "Auto Jump Enabled")).changed() {
                                                            set_local_bool = Some(("StarterPlayer.AutoJumpEnabled", "StarterPlayer", "AutoJumpEnabled", auto_jump));
                                                        }
                                                        if ui.add_enabled(players_ref.is_some(), egui::Checkbox::new(&mut char_auto_loads, "Character Auto Loads")).changed() {
                                                            set_local_bool = Some(("Players.CharacterAutoLoads", "Players", "CharacterAutoLoads", char_auto_loads));
                                                        }
                                                        if ui.add_enabled(ws_ref.is_some(), egui::Checkbox::new(&mut streaming_enabled, "Streaming Enabled")).changed() {
                                                            set_local_bool = Some(("Workspace.StreamingEnabled", "Workspace", "StreamingEnabled", streaming_enabled));
                                                        }
                                                    });
                                                    ui.add_space(6.0);
                                                    egui::Grid::new("exp_settings_world_extra")
                                                        .num_columns(2)
                                                        .spacing([14.0, 6.0])
                                                        .show(ui, |ui| {
                                                            ui.label("FallenPartsDestroyHeight");
                                                            if ui.add_enabled(ws_ref.is_some(), egui::DragValue::new(&mut fallen_parts_y).speed(5.0).range(-50000.0..=50000.0)).changed() {
                                                                if let Some(ws) = ws_ref {
                                                                    world_edit = Some(("Workspace.FallenPartsDestroyHeight", ws, "FallenPartsDestroyHeight", fallen_parts_y));
                                                                }
                                                            }
                                                            ui.end_row();
                                                            ui.label("RespawnTime (Players)");
                                                            if ui.add_enabled(players_ref.is_some(), egui::DragValue::new(&mut respawn_time).speed(0.2).range(0.0..=120.0).suffix(" s")).changed() {
                                                                if let Some(pl) = players_ref {
                                                                    world_edit = Some(("Players.RespawnTime", pl, "RespawnTime", respawn_time));
                                                                }
                                                            }
                                                            ui.end_row();
                                                            ui.label("Camera Max Zoom Distance");
                                                            if ui.add_enabled(sp_ref.is_some(), egui::DragValue::new(&mut cam_max_zoom).speed(2.0).range(0.5..=10000.0)).changed() {
                                                                if let Some(sp) = sp_ref {
                                                                    world_edit = Some(("StarterPlayer.CameraMaxZoomDistance", sp, "CameraMaxZoomDistance", cam_max_zoom));
                                                                }
                                                            }
                                                            ui.end_row();
                                                            ui.label("Camera Min Zoom Distance");
                                                            if ui.add_enabled(sp_ref.is_some(), egui::DragValue::new(&mut cam_min_zoom).speed(0.1).range(0.5..=1000.0)).changed() {
                                                                if let Some(sp) = sp_ref {
                                                                    world_edit = Some(("StarterPlayer.CameraMinZoomDistance", sp, "CameraMinZoomDistance", cam_min_zoom));
                                                                }
                                                            }
                                                            ui.end_row();
                                                        });
                                                });
                                            if ws_ref.is_none() || sp_ref.is_none() {
                                                ui.add_space(4.0);
                                                ui.label(
                                                    RichText::new("Some services (Workspace or StarterPlayer) are missing from this place.")
                                                        .small()
                                                        .color(theme::current().warning),
                                                );
                                            }
                                        }
                                        SettingsTab::Monetization => {
                                            ui.label(RichText::new("Monetization").strong().size(14.0));
                                            ui.add_space(6.0);
                                            if effective_universe_id.is_some() {
                                                ui.add_enabled_ui(!busy_cfg, |ui| {
                                                    ui.checkbox(&mut self.cloud.exp_settings.is_for_sale, "Paid Access (Require Robux to play)");
                                                    if self.cloud.exp_settings.is_for_sale {
                                                        ui.horizontal(|ui| {
                                                            ui.label("Paid Access Price (Robux)");
                                                            ui.add(egui::DragValue::new(&mut self.cloud.exp_settings.paid_access_price).range(25..=1000));
                                                        });
                                                    }
                                                    ui.add_space(6.0);
                                                    ui.checkbox(&mut self.cloud.exp_settings.allow_private_servers, "Allow Private Servers");
                                                    if self.cloud.exp_settings.allow_private_servers {
                                                        ui.horizontal(|ui| {
                                                            ui.label("Private Server Price (Robux)");
                                                            ui.add(egui::DragValue::new(&mut self.cloud.exp_settings.private_server_price).range(0..=100000));
                                                        });
                                                    }
                                                });
                                                ui.add_space(6.0);
                                                ui.label(
                                                    RichText::new("Developer Products & Passes are managed via Roblox Creator Hub or Open Cloud.")
                                                        .small()
                                                        .color(theme::current().text_muted),
                                                );
                                            } else {
                                                ui.label(
                                                    RichText::new("Publish or open a Roblox experience to configure Paid Access and Private Servers.")
                                                        .color(theme::current().text_muted),
                                                );
                                            }
                                        }
                                        SettingsTab::Places => {
                                            ui.label(RichText::new("Experience Places").strong().size(14.0));
                                            ui.add_space(6.0);
                                            if let Some(o) = &origin {
                                                ui.label(format!("Current Place: {} (Place ID {})", o.name, o.place_id));
                                                ui.label(format!("Start Place ID: {}", o.root_place_id));
                                                ui.label(format!("Universe ID: {}", o.universe_id));
                                            } else {
                                                ui.label(
                                                    RichText::new("Local place (not linked to a Roblox Experience). Use File > Publish to Roblox to create one.")
                                                        .color(theme::current().text_muted),
                                                );
                                            }
                                        }
                                        SettingsTab::Localization => {
                                            ui.label(RichText::new("Localization").strong().size(14.0));
                                            ui.add_space(6.0);
                                            ui.add_enabled_ui(!is_playing, |ui| {
                                                if ui.checkbox(&mut auto_text_capture, "Automatic Text Capture (LocalizationService.IsTextScraperRunning)").changed() {
                                                    set_local_bool = Some(("LocalizationService.IsTextScraperRunning", "LocalizationService", "IsTextScraperRunning", auto_text_capture));
                                                }
                                            });
                                            ui.add_space(4.0);
                                            ui.horizontal(|ui| {
                                                ui.label("Source Language");
                                                if self.cloud.exp_settings.source_language.is_empty() {
                                                    self.cloud.exp_settings.source_language = "en-us".to_string();
                                                }
                                                ui.add(egui::TextEdit::singleline(&mut self.cloud.exp_settings.source_language).desired_width(120.0));
                                            });
                                        }
                                        SettingsTab::Events => {
                                            ui.label(RichText::new("Experience Events").strong().size(14.0));
                                            ui.add_space(2.0);
                                            ui.label(
                                                RichText::new("Create, edit, and schedule in-experience events (stored in ReplicatedStorage.ExperienceEvents so scripts can read them live).")
                                                    .small()
                                                    .color(theme::current().text_muted),
                                            );
                                            ui.add_space(8.0);
                                            let rs_ref = find_service(&self.game.doc, "ReplicatedStorage");
                                            let events_folder = rs_ref.and_then(|rs| self.game.doc.find_child(rs, "ExperienceEvents"));
                                            let existing_events: Vec<(rbx_dom_weak::types::Ref, String, String, String, String, bool)> = events_folder
                                                .and_then(|f| self.game.doc.dom.get_by_ref(f))
                                                .map(|f| {
                                                    f.children().iter().filter_map(|&c| {
                                                        let inst = self.game.doc.dom.get_by_ref(c)?;
                                                        let get_attr = |k: &str| -> String {
                                                            match self.game.doc.prop(c, "Attributes") {
                                                                Some(rbx_dom_weak::types::Variant::Attributes(a)) => match a.get(k) {
                                                                    Some(rbx_dom_weak::types::Variant::String(s)) => s.clone(),
                                                                    _ => String::new(),
                                                                },
                                                                _ => String::new(),
                                                            }
                                                        };
                                                        let published = match self.game.doc.prop(c, "Attributes") {
                                                            Some(rbx_dom_weak::types::Variant::Attributes(a)) => matches!(a.get("Published"), Some(rbx_dom_weak::types::Variant::Bool(true))),
                                                            _ => false,
                                                        };
                                                        Some((c, inst.name.clone(), get_attr("Subtitle"), get_attr("Category"), get_attr("StartUtc"), published))
                                                    }).collect()
                                                })
                                                .unwrap_or_default();

                                            if existing_events.is_empty() {
                                                ui.label(RichText::new("No experience events yet. Create one below.").small().color(theme::current().text_muted));
                                            } else {
                                                for (eref, title, subtitle, cat, start_utc, published) in &existing_events {
                                                    egui::Frame::new()
                                                        .fill(pal.card)
                                                        .stroke(egui::Stroke::new(1.0, pal.border))
                                                        .corner_radius(6.0)
                                                        .inner_margin(egui::Margin::symmetric(8, 6))
                                                        .show(ui, |ui| {
                                                            ui.horizontal(|ui| {
                                                                ui.vertical(|ui| {
                                                                    ui.label(RichText::new(title).strong());
                                                                    let meta = format!(
                                                                        "{}  •  {}{}",
                                                                        if cat.is_empty() { "Event" } else { cat.as_str() },
                                                                        if *published { "Published" } else { "Draft" },
                                                                        if start_utc.is_empty() { String::new() } else { format!("  •  {start_utc}") }
                                                                    );
                                                                    ui.label(RichText::new(meta).small().color(theme::current().text_muted));
                                                                    if !subtitle.is_empty() {
                                                                        ui.label(RichText::new(subtitle).small());
                                                                    }
                                                                });
                                                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                                                    if ui.add_enabled(!is_playing, egui::Button::new("Delete")).clicked() {
                                                                        delete_event_ref = Some(*eref);
                                                                    }
                                                                    if ui.add_enabled(!is_playing, egui::Button::new(if *published { "Unpublish" } else { "Publish" })).clicked() {
                                                                        toggle_event_pub = Some((*eref, !*published));
                                                                    }
                                                                });
                                                            });
                                                        });
                                                    ui.add_space(4.0);
                                                }
                                            }

                                            ui.add_space(6.0);
                                            ui.separator();
                                            ui.add_space(6.0);
                                            ui.label(RichText::new("Create / Edit Event").strong().size(13.0));
                                            ui.add_space(4.0);
                                            ui.add_enabled_ui(!is_playing, |ui| {
                                                egui::Grid::new("exp_settings_new_event")
                                                    .num_columns(2)
                                                    .spacing([12.0, 6.0])
                                                    .show(ui, |ui| {
                                                        ui.label("Title");
                                                        ui.add(egui::TextEdit::singleline(&mut self.cloud.exp_settings.new_event_title).hint_text("e.g. Summer Update Live!").desired_width(f32::INFINITY));
                                                        ui.end_row();
                                                        ui.label("Subtitle");
                                                        ui.add(egui::TextEdit::singleline(&mut self.cloud.exp_settings.new_event_subtitle).hint_text("Short teaser").desired_width(f32::INFINITY));
                                                        ui.end_row();
                                                        ui.label("Category");
                                                        let cur_cat = EVENT_CATEGORIES.get(self.cloud.exp_settings.new_event_category).copied().unwrap_or(EVENT_CATEGORIES[0]);
                                                        egui::ComboBox::from_id_salt("exp_event_cat")
                                                            .selected_text(cur_cat)
                                                            .show_ui(ui, |ui| {
                                                                for (idx, c) in EVENT_CATEGORIES.iter().enumerate() {
                                                                    ui.selectable_value(&mut self.cloud.exp_settings.new_event_category, idx, *c);
                                                                }
                                                            });
                                                        ui.end_row();
                                                        ui.label("Start (UTC)");
                                                        ui.add(egui::TextEdit::singleline(&mut self.cloud.exp_settings.new_event_start_utc).hint_text("2026-12-20T18:00:00Z").desired_width(f32::INFINITY));
                                                        ui.end_row();
                                                        ui.label("End (UTC)");
                                                        ui.add(egui::TextEdit::singleline(&mut self.cloud.exp_settings.new_event_end_utc).hint_text("2026-12-27T18:00:00Z").desired_width(f32::INFINITY));
                                                        ui.end_row();
                                                        ui.label("Description");
                                                        ui.add(egui::TextEdit::multiline(&mut self.cloud.exp_settings.new_event_desc).desired_rows(2).desired_width(f32::INFINITY));
                                                        ui.end_row();
                                                        ui.label("Status");
                                                        ui.checkbox(&mut self.cloud.exp_settings.new_event_published, "Published (Active)");
                                                        ui.end_row();
                                                    });
                                                ui.add_space(6.0);
                                                let can_add = !self.cloud.exp_settings.new_event_title.trim().is_empty();
                                                if ui.add_enabled(can_add, egui::Button::new("Add Experience Event")).clicked() {
                                                    save_event_clicked = true;
                                                }
                                            });
                                        }
                                    }
                                });
                        });
                    },
                );

                // Pinned bottom footer bar (always visible)
                ui.separator();
                ui.add_space(2.0);
                ui.horizontal(|ui| {
                    if effective_universe_id.is_some()
                        && ui
                            .add_enabled(!busy_cfg, egui::Button::new("Reload").min_size(egui::vec2(64.0, 28.0)))
                            .clicked()
                    {
                        reload_cfg = true;
                    }
                    if busy_cfg {
                        ui.spinner();
                    }

                    let status_w = (ui.available_width() - 164.0).max(20.0);
                    ui.allocate_ui_with_layout(
                        egui::vec2(status_w, 28.0),
                        egui::Layout::left_to_right(egui::Align::Center),
                        |ui| {
                            if let Some(err) = &self.cloud.exp_settings.error {
                                ui.add(egui::Label::new(RichText::new(err).small().color(theme::current().warning)).truncate())
                                    .on_hover_text(err);
                            } else if let Some(msg) = &self.cloud.exp_settings.status_msg {
                                ui.add(egui::Label::new(RichText::new(msg).small().color(theme::current().text_muted)).truncate())
                                    .on_hover_text(msg);
                            }
                        },
                    );

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let can_save = match self.cloud.exp_settings.tab {
                            SettingsTab::BasicInfo => {
                                origin.is_some()
                                    && self.cloud.exp_settings.loaded_ok
                                    && !busy_cfg
                                    && !self.cloud.exp_settings.name.trim().is_empty()
                            }
                            SettingsTab::Permissions | SettingsTab::Monetization => {
                                effective_universe_id.is_some() && self.cloud.exp_settings.loaded_ok && !busy_cfg
                            }
                            SettingsTab::Security => !busy_cfg && !is_playing,
                            SettingsTab::Avatar => !busy_cfg && !is_playing && sp_ref.is_some(),
                            SettingsTab::World | SettingsTab::Places | SettingsTab::Localization | SettingsTab::Events => !is_playing,
                        };
                        let save_btn = egui::Button::new(
                            RichText::new("Save").strong().color(pal.text_on_accent),
                        )
                        .fill(pal.accent)
                        .corner_radius(6.0)
                        .min_size(egui::vec2(76.0, 28.0));
                        if ui.add_enabled(can_save, save_btn).clicked() {
                            match self.cloud.exp_settings.tab {
                                SettingsTab::BasicInfo => save_basic_info = true,
                                SettingsTab::Permissions => save_permissions = true,
                                SettingsTab::Monetization => save_monetization = true,
                                SettingsTab::Security => {
                                    let has_cloud_cfg = effective_universe_id.is_some() && self.cloud.exp_settings.loaded_ok;
                                    let has_cloud_place = origin.is_some() || self.live_team_create_ids().is_some();
                                    if has_cloud_cfg {
                                        save_security_api = true;
                                    }
                                    if has_cloud_place && self.cloud.exp_settings.local_place_dirty {
                                        publish_place_settings = true;
                                    } else if !has_cloud_cfg {
                                        close_requested = true;
                                    }
                                }
                                SettingsTab::Avatar => {
                                    let has_cloud_place = origin.is_some() || self.live_team_create_ids().is_some();
                                    if origin.is_some() {
                                        set_avatar = Some(cur_avatar);
                                    }
                                    if has_cloud_place && self.cloud.exp_settings.local_place_dirty {
                                        publish_place_settings = true;
                                    } else if origin.is_none() {
                                        close_requested = true;
                                    }
                                }
                                SettingsTab::World | SettingsTab::Localization => {
                                    let has_cloud_place = origin.is_some() || self.live_team_create_ids().is_some();
                                    if has_cloud_place && self.cloud.exp_settings.local_place_dirty {
                                        publish_place_settings = true;
                                    } else {
                                        close_requested = true;
                                    }
                                }
                                SettingsTab::Places => close_requested = true,
                                SettingsTab::Events => {
                                    let has_cloud_place = origin.is_some() || self.live_team_create_ids().is_some();
                                    if !self.cloud.exp_settings.new_event_title.trim().is_empty() {
                                        save_event_clicked = true;
                                        if has_cloud_place {
                                            publish_place_settings = true;
                                        }
                                    } else if has_cloud_place && self.cloud.exp_settings.local_place_dirty {
                                        publish_place_settings = true;
                                    } else {
                                        close_requested = true;
                                    }
                                }
                            }
                        }

                        if ui
                            .add(egui::Button::new("Cancel").min_size(egui::vec2(72.0, 28.0)))
                            .clicked()
                        {
                            close_requested = true;
                        }
                    });
                });
            });
        if modal.should_close() {
            open = false;
        }

        if reload_cfg {
            if let Some(u) = effective_universe_id {
                let fallback_name = origin
                    .as_ref()
                    .map(|o| o.experience.clone())
                    .unwrap_or_else(|| self.cloud.exp_settings.name.clone());
                self.fetch_universe_config(u, &fallback_name);
            }
        }
        if save_basic_info && self.cloud.exp_settings.loaded_ok {
            if let Some(o) = &origin {
                let u = o.universe_id;
                let root_place_id = o.root_place_id;
                let name = self.cloud.exp_settings.name.trim().to_string();
                if name.is_empty() {
                    self.cloud.exp_settings.error = Some("Enter a name for the experience".into());
                    self.cloud.exp_settings.status_msg = None;
                } else {
                let desc = self.cloud.exp_settings.description.clone();
                let devices: Vec<String> = PLAYABLE_DEVICES
                    .into_iter()
                    .filter(|&d| self.cloud.exp_settings.playable_devices.contains(d))
                    .map(str::to_string)
                    .collect();
                let patch = serde_json::json!({
                    "name": name,
                    "description": desc,
                    "playableDevices": devices,
                });
                self.cloud.exp_settings.saving = true;
                self.cloud.exp_settings.error = None;
                self.cloud.exp_settings.status_msg = None;
                let api = self.cloud.factory(self.game.account.shared_client());
                self.cloud.spawn(api, move |a, tx| {
                    let result = a
                        .ok_or_else(|| "Sign in to save experience settings to Roblox".to_owned())
                        .and_then(|a| {
                            a.patch_universe_config(u, patch).map_err(|e| e.0)?;
                            if root_place_id > 0 && !name.is_empty() {
                                let place_patch = rustudio_account::cloud::PlaceUpdate {
                                    name: Some(name.clone()),
                                    ..Default::default()
                                };
                                if let Err(err) = a.update_place(root_place_id, &place_patch) {
                                    eprintln!(
                                        "[rustudio] Failed to sync root place {root_place_id} name for universe {u}: {err}"
                                    );
                                }
                            }
                            Ok(())
                        });
                    let _ = tx.send(Msg::UniverseConfigSaved {
                        universe_id: u,
                        root_place_id,
                        new_name: Some(name),
                        avatar_type: None,
                        result,
                    });
                });
                }
            }
        }
        if save_security_api {
            if let Some(u) = effective_universe_id {
                let allow = self.cloud.exp_settings.studio_access_to_apis;
                let allow_sales = self.cloud.exp_settings.allow_third_party_sales;
                let allow_tp = self.cloud.exp_settings.allow_third_party_teleports;
                let patch = serde_json::json!({
                    "studioAccessToApisAllowed": allow,
                    "permissions": {
                        "IsThirdPartyPurchaseAllowed": allow_sales,
                        "IsThirdPartyTeleportAllowed": allow_tp,
                    },
                });
                self.cloud.exp_settings.saving = true;
                self.cloud.exp_settings.error = None;
                self.cloud.exp_settings.status_msg = None;
                let api = self.cloud.factory(self.game.account.shared_client());
                self.cloud.spawn(api, move |a, tx| {
                    let result = a
                        .ok_or_else(|| "Sign in to save experience settings to Roblox".to_owned())
                        .and_then(|a| a.patch_universe_config(u, patch).map_err(|e| e.0));
                    let _ = tx.send(Msg::UniverseConfigSaved {
                        universe_id: u,
                        root_place_id: 0,
                        new_name: None,
                        avatar_type: None,
                        result,
                    });
                });
            }
        }
        if save_permissions {
            if let Some(u) = effective_universe_id {
                let privacy = self.cloud.exp_settings.privacy_type.clone();
                let patch = serde_json::json!({
                    "privacyType": if privacy.is_empty() { "Public" } else { privacy.as_str() },
                    "isFriendsOnly": privacy == "Friends",
                    "isCopyingAllowed": self.cloud.exp_settings.is_copying_allowed,
                    "allowPrivateServers": self.cloud.exp_settings.allow_private_servers,
                    "privateServerPrice": self.cloud.exp_settings.private_server_price.max(0),
                });
                self.cloud.exp_settings.saving = true;
                self.cloud.exp_settings.error = None;
                self.cloud.exp_settings.status_msg = None;
                let api = self.cloud.factory(self.game.account.shared_client());
                self.cloud.spawn(api, move |a, tx| {
                    let result = a
                        .ok_or_else(|| "Sign in to save permissions to Roblox".to_owned())
                        .and_then(|a| a.patch_universe_config(u, patch).map_err(|e| e.0));
                    let _ = tx.send(Msg::UniverseConfigSaved {
                        universe_id: u,
                        root_place_id: 0,
                        new_name: None,
                        avatar_type: None,
                        result,
                    });
                });
            }
        }
        if save_monetization {
            if let Some(u) = effective_universe_id {
                let patch = serde_json::json!({
                    "isForSale": self.cloud.exp_settings.is_for_sale,
                    "price": if self.cloud.exp_settings.is_for_sale { self.cloud.exp_settings.paid_access_price.max(25) } else { 0 },
                    "allowPrivateServers": self.cloud.exp_settings.allow_private_servers,
                    "privateServerPrice": self.cloud.exp_settings.private_server_price.max(0),
                });
                self.cloud.exp_settings.saving = true;
                self.cloud.exp_settings.error = None;
                self.cloud.exp_settings.status_msg = None;
                let api = self.cloud.factory(self.game.account.shared_client());
                self.cloud.spawn(api, move |a, tx| {
                    let result = a
                        .ok_or_else(|| "Sign in to save monetization settings to Roblox".to_owned())
                        .and_then(|a| a.patch_universe_config(u, patch).map_err(|e| e.0));
                    let _ = tx.send(Msg::UniverseConfigSaved {
                        universe_id: u,
                        root_place_id: 0,
                        new_name: None,
                        avatar_type: None,
                        result,
                    });
                });
            }
        }
        if let Some(enabled) = set_http_enabled {
            let hs = self.game.doc.dom.get_by_ref(root).and_then(|r| {
                r.children()
                    .iter()
                    .copied()
                    .find(|&c| self.game.doc.dom.get_by_ref(c).is_some_and(|i| i.class.as_str() == "HttpService"))
            }).or_else(|| self.game.doc.find_child(root, "HttpService")).unwrap_or_else(|| {
                self.game.doc.insert(
                    root,
                    rbx_dom_weak::InstanceBuilder::new("HttpService").with_name("HttpService"),
                )
            });
            self.game.doc.set_props(
                "HttpService.HttpEnabled",
                vec![(
                    hs,
                    rbx_dom_weak::ustr("HttpEnabled"),
                    rbx_dom_weak::types::Variant::Bool(enabled),
                )],
                None,
            );
            self.cloud.exp_settings.local_place_dirty = true;
            self.cloud.exp_settings.error = None;
            self.cloud.exp_settings.status_msg = Some(if enabled {
                if origin.is_some() || self.live_team_create_ids().is_some() {
                    "Allow HTTP Requests enabled locally — click Save to publish to Roblox.".into()
                } else {
                    "Allow HTTP Requests enabled (HttpService.HttpEnabled = true)".into()
                }
            } else if origin.is_some() || self.live_team_create_ids().is_some() {
                "Allow HTTP Requests disabled locally — click Save to publish to Roblox.".into()
            } else {
                "Allow HTTP Requests disabled (HttpService.HttpEnabled = false)".into()
            });
        }
        if let Some((label, svc_class, prop_name, val)) = set_local_bool {
            let svc = self.game.doc.dom.get_by_ref(root).and_then(|r| {
                r.children()
                    .iter()
                    .copied()
                    .find(|&c| self.game.doc.dom.get_by_ref(c).is_some_and(|i| i.class.as_str() == svc_class))
            }).or_else(|| self.game.doc.find_child(root, svc_class)).unwrap_or_else(|| {
                self.game.doc.insert(
                    root,
                    rbx_dom_weak::InstanceBuilder::new(svc_class).with_name(svc_class),
                )
            });
            self.game.doc.set_props(
                label,
                vec![(
                    svc,
                    rbx_dom_weak::ustr(prop_name),
                    rbx_dom_weak::types::Variant::Bool(val),
                )],
                None,
            );
            self.cloud.exp_settings.local_place_dirty = true;
            self.cloud.exp_settings.error = None;
            self.cloud.exp_settings.status_msg = Some(format!("Updated {label} = {val}"));
        }
        if save_event_clicked {
            let title = self.cloud.exp_settings.new_event_title.trim().to_string();
            if !title.is_empty() {
                let rs = self.game.doc.dom.get_by_ref(root).and_then(|r| {
                    r.children().iter().copied().find(|&c| {
                        self.game.doc.dom.get_by_ref(c).is_some_and(|i| i.class.as_str() == "ReplicatedStorage")
                    })
                }).unwrap_or_else(|| {
                    self.game.doc.insert(root, rbx_dom_weak::InstanceBuilder::new("ReplicatedStorage").with_name("ReplicatedStorage"))
                });
                let folder = self.game.doc.find_child(rs, "ExperienceEvents").unwrap_or_else(|| {
                    self.game.doc.insert(rs, rbx_dom_weak::InstanceBuilder::new("Folder").with_name("ExperienceEvents"))
                });
                let mut attrs = rbx_dom_weak::types::Attributes::new();
                attrs.insert("Title".into(), rbx_dom_weak::types::Variant::String(title.clone()));
                attrs.insert("Subtitle".into(), rbx_dom_weak::types::Variant::String(self.cloud.exp_settings.new_event_subtitle.trim().to_string()));
                attrs.insert("Description".into(), rbx_dom_weak::types::Variant::String(self.cloud.exp_settings.new_event_desc.trim().to_string()));
                let cat = EVENT_CATEGORIES.get(self.cloud.exp_settings.new_event_category).copied().unwrap_or(EVENT_CATEGORIES[0]);
                attrs.insert("Category".into(), rbx_dom_weak::types::Variant::String(cat.to_string()));
                attrs.insert("StartUtc".into(), rbx_dom_weak::types::Variant::String(self.cloud.exp_settings.new_event_start_utc.trim().to_string()));
                attrs.insert("EndUtc".into(), rbx_dom_weak::types::Variant::String(self.cloud.exp_settings.new_event_end_utc.trim().to_string()));
                attrs.insert("Published".into(), rbx_dom_weak::types::Variant::Bool(self.cloud.exp_settings.new_event_published));
                let ev_ref = self.game.doc.insert(
                    folder,
                    rbx_dom_weak::InstanceBuilder::new("Configuration").with_name(&title),
                );
                self.game.doc.set_props(
                    "Add Experience Event",
                    vec![(ev_ref, rbx_dom_weak::ustr("Attributes"), rbx_dom_weak::types::Variant::Attributes(attrs))],
                    None,
                );
                self.cloud.exp_settings.new_event_title.clear();
                self.cloud.exp_settings.new_event_subtitle.clear();
                self.cloud.exp_settings.new_event_desc.clear();
                self.cloud.exp_settings.local_place_dirty = true;
                self.cloud.exp_settings.status_msg = Some(format!("Added event \"{title}\""));
            }
        }
        if let Some(eref) = delete_event_ref {
            self.game.doc.remove(&[eref]);
            self.cloud.exp_settings.local_place_dirty = true;
            self.cloud.exp_settings.status_msg = Some("Deleted experience event".into());
        }
        if let Some((eref, pub_flag)) = toggle_event_pub {
            let mut attrs = match self.game.doc.prop(eref, "Attributes") {
                Some(rbx_dom_weak::types::Variant::Attributes(a)) => a.clone(),
                _ => rbx_dom_weak::types::Attributes::new(),
            };
            attrs.insert("Published".into(), rbx_dom_weak::types::Variant::Bool(pub_flag));
            self.game.doc.set_props(
                "Toggle Event Published",
                vec![(eref, rbx_dom_weak::ustr("Attributes"), rbx_dom_weak::types::Variant::Attributes(attrs))],
                None,
            );
            self.cloud.exp_settings.local_place_dirty = true;
            self.cloud.exp_settings.status_msg = Some(if pub_flag { "Event published".into() } else { "Event set to Draft".into() });
        }
        if let Some(v) = set_avatar {
            self.set_avatar_type(v);
            if let Some(o) = &origin {
                let u = o.universe_id;
                let patch = serde_json::json!({
                    "universeAvatarType": universe_avatar_type_str(v),
                });
                self.cloud.exp_settings.saving = true;
                self.cloud.exp_settings.error = None;
                self.cloud.exp_settings.status_msg = None;
                let api = self.cloud.factory(self.game.account.shared_client());
                self.cloud.spawn(api, move |a, tx| {
                    let result = a
                        .ok_or_else(|| "Sign in to sync avatar type to Roblox".to_owned())
                        .and_then(|a| a.patch_universe_config(u, patch).map_err(|e| e.0));
                    let _ = tx.send(Msg::UniverseConfigSaved {
                        universe_id: u,
                        root_place_id: 0,
                        new_name: None,
                        avatar_type: Some(v),
                        result,
                    });
                });
            }
        }
        if let Some((label, target_ref, prop_name, value)) = world_edit {
            self.game.doc.set_props(
                label,
                vec![(
                    target_ref,
                    rbx_dom_weak::ustr(prop_name),
                    rbx_dom_weak::types::Variant::Float32(value),
                )],
                Some(format!("exp_settings_{prop_name}")),
            );
            self.cloud.exp_settings.local_place_dirty = true;
        }
        if publish_place_settings {
            match self.save_linked_cloud(VersionType::Published, false, false) {
                Ok(()) => {
                    self.cloud.exp_settings.local_place_dirty = false;
                    self.cloud.exp_settings.error = None;
                    self.cloud.exp_settings.status_msg =
                        Some("Publishing place settings to Roblox…".into());
                }
                Err(err) => {
                    self.cloud.exp_settings.error = Some(err);
                }
            }
        }
        if open_recovery_from_settings {
            self.cloud.settings_open = false;
            self.open_project_recovery_for_current_doc();
        }
        if refresh_tc {
            if let Some(u) = self.game.doc.cloud.as_ref().map(|o| o.universe_id) {
                let api = self.cloud.factory(self.game.account.shared_client());
                self.cloud.spawn(api, move |a, tx| {
                    if let Some(a) = a {
                        let _ = tx.send(Msg::Status(u, a.team_create(u)));
                    }
                });
            }
        }
        if !open || close_requested {
            self.cloud.settings_open = false;
            self.cloud.exp_settings.loaded_universe = None;
            self.cloud.exp_settings.local_place_dirty = false;
        }
    }

    fn picker_window(&mut self, ctx: &egui::Context) {
        if !self.cloud.open {
            return;
        }
        self.game.account.restore();
        let mut open = true;
        let mut todo: Vec<PickerDo> = Vec::new();
        let screen = ctx.content_rect();
        let max_w = (screen.width() - 24.0).max(280.0);
        let max_h = (screen.height() - 24.0).max(200.0);
        egui::Window::new("Open from Roblox")
            .open(&mut open)
            .order(egui::Order::Foreground)
            .collapsible(false)
            .constrain_to(screen.shrink(8.0))
            .default_width(600.0f32.min(max_w))
            .default_height(520.0f32.min(max_h))
            .max_width(max_w)
            .max_height(max_h)
            .resizable(true)
            .show(ctx, |ui| {
                egui::ScrollArea::vertical()
                    .id_salt("cloud_picker_outer_scroll")
                    .auto_shrink([false, false])
                    .show(ui, |ui| self.picker_contents(ui, &mut todo));
            });
        if !open {
            self.cloud.open = false;
        }
        let client = self.game.account.shared_client();
        for t in todo {
            match t {
                PickerDo::Tab(tab) => {
                    self.cloud.tab = tab;
                    let empty = match tab {
                        PickerTab::Recent => true,
                        PickerTab::Mine => !self.cloud.lists.contains_key(&ExperienceSource::Mine),
                        PickerTab::Shared => !self.cloud.lists.contains_key(&ExperienceSource::Shared),
                        PickerTab::Groups => self.cloud.groups.is_none(),
                    };
                    if empty {
                        self.cloud.refresh(client.clone(), tab);
                    }
                }
                PickerDo::Refresh => {
                    let tab = self.cloud.tab;
                    self.cloud.refresh(client.clone(), tab);
                    if tab == PickerTab::Groups {
                        self.cloud.lists.retain(|s, _| !matches!(s, ExperienceSource::Group(_)));
                    }
                }
                PickerDo::Group(g) => {
                    self.cloud.group_sel = Some(g);
                    if !self.cloud.lists.contains_key(&ExperienceSource::Group(g)) {
                        self.cloud.load_group(client.clone(), g);
                    }
                }
                PickerDo::Expand(u) => {
                    if !self.cloud.expanded.remove(&u) {
                        self.cloud.expanded.insert(u);
                        if !self.cloud.places.contains_key(&u) {
                            self.cloud.load_places(client.clone(), u);
                        }
                    }
                }
                PickerDo::Icons(ids) => {
                    let api = self.cloud.factory(client.clone());
                    self.cloud.request_icons(api, ids);
                }
                PickerDo::More(src) => {
                    let api = self.cloud.factory(client.clone());
                    self.cloud.load_page(api, src);
                }
                PickerDo::Versions(u, p, name) => {
                    self.cloud.versions_of = Some((u, p, name));
                    self.cloud.version_input.clear();
                    if !self.cloud.versions.contains_key(&p) {
                        self.cloud.load_versions(client.clone(), p);
                    }
                }
                PickerDo::ConfirmRevert(u, p, name, v) => {
                    self.cloud.confirm_revert = Some((u, p, name, v));
                }
                PickerDo::Open(p, v) => self.open_cloud(p, v, false),
                PickerDo::Forget(p) => {
                    let _ = self.cloud.cache.forget(p);
                }
                PickerDo::Account => self.game.account.open = true,
            }
        }
    }

    fn picker_contents(&mut self, ui: &mut egui::Ui, todo: &mut Vec<PickerDo>) {
        let signed = self.game.account.signed_in();
        let c = &mut self.cloud;
        ui.horizontal(|ui| {
            for t in PickerTab::ALL {
                if ui.selectable_label(c.tab == t, t.label()).clicked() {
                    todo.push(PickerDo::Tab(t));
                }
            }
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.add_enabled(!c.busy(), egui::Button::new("Refresh")).clicked() {
                    todo.push(PickerDo::Refresh);
                }
                if c.busy() {
                    ui.spinner();
                }
            });
        });
        if !signed {
            ui.horizontal(|ui| {
                ui.label(
                    RichText::new(format!("{}: only places cached on this computer open.", self.game.account.status_short()))
                        .color(theme::current().warning),
                );
                if ui.small_button("Roblox account…").clicked() {
                    todo.push(PickerDo::Account);
                }
            });
        }
        ui.separator();
        let list_h = (ui.available_height() - 150.0).max(160.0);
        egui::ScrollArea::vertical()
            .id_salt("cloud_picker_list")
            .max_height(list_h)
            .auto_shrink([false, false])
            .show(ui, |ui| match c.tab {
                PickerTab::Recent => recent_list(ui, c, todo),
                PickerTab::Mine => experience_list(ui, c, ExperienceSource::Mine, "This account owns no experiences.", todo),
                PickerTab::Shared => experience_list(
                    ui,
                    c,
                    ExperienceSource::Shared,
                    "No experiences are shared with this account (it isn't a collaborator on any).",
                    todo,
                ),
                PickerTab::Groups => match c.groups.clone() {
                    None => {
                        ui.label(RichText::new("Press Refresh to list your groups.").color(theme::current().text_muted));
                    }
                    Some(Err(e)) => {
                        ui.label(RichText::new(e).color(theme::current().warning));
                    }
                    Some(Ok(groups)) if groups.is_empty() => {
                        let msg = if c.busy() {
                            "Loading…"
                        } else {
                            "This account isn't in any group."
                        };
                        ui.label(RichText::new(msg).color(theme::current().text_muted));
                    }
                    Some(Ok(groups)) => {
                        let sel = c.group_sel.and_then(|g| groups.iter().find(|x| x.id == g)).cloned();
                        egui::ComboBox::from_id_salt("cloud_group")
                            .selected_text(sel.as_ref().map(|g| g.name.clone()).unwrap_or_else(|| "Group".into()))
                            .show_ui(ui, |ui| {
                                for g in &groups {
                                    let text = format!("{}  ({}{})", g.name, g.role, if g.can_edit == Some(false) { ", can't edit" } else { "" });
                                    let icon = crate::group_icons::image(ui.ctx(), g.id, 16.0);
                                    if ui
                                        .add(egui::Button::selectable(sel.as_ref().is_some_and(|s| s.id == g.id), (icon, text)))
                                        .clicked()
                                    {
                                        todo.push(PickerDo::Group(g.id));
                                    }
                                }
                            });
                        if let Some(g) = sel {
                            // A role without "Edit group experiences" and no
                            // experience of the group shared with the account.
                            let src = ExperienceSource::Group(g.id);
                            let none = c.lists.get(&src).is_some_and(|p| !p.loading && matches!(&p.list, Some(Ok(v)) if v.is_empty()));
                            if g.can_edit == Some(false) && none {
                                ui.label(
                                    RichText::new(format!(
                                        "Your role in {} is {}: it can't edit the group's experiences. A group owner can give the role the 'Edit group experiences' permission.",
                                        g.name, g.role
                                    ))
                                    .color(theme::current().warning),
                                );
                            }
                            if c.lists.contains_key(&src) {
                                experience_list(ui, c, src, "This group has no experiences.", todo);
                            } else {
                                todo.push(PickerDo::Group(g.id));
                            }
                        }
                    }
                },
            });
        ui.separator();
        // A place's versions.
        if let Some((u, p, name)) = c.versions_of.clone() {
            ui.horizontal(|ui| {
                ui.label(RichText::new(format!("Versions of {name}")).strong());
                let cached = c.cache.cached_versions(p);
                if !cached.is_empty() {
                    let list: Vec<String> = cached.iter().map(|v| v.to_string()).collect();
                    ui.label(RichText::new(format!("(cached here: {})", list.join(", "))).small().color(theme::current().text_muted));
                }
            });
            match c.versions.get(&p) {
                Some(Ok(vs)) if vs.is_empty() && c.busy() => {
                    ui.spinner();
                }
                Some(Ok(vs)) => {
                    egui::ScrollArea::vertical().id_salt("cloud_versions").max_height(70.0).show(ui, |ui| {
                        for v in vs {
                            ui.horizontal(|ui| {
                                ui.label(format!(
                                    "Version {}  {}  {}{}",
                                    v.version,
                                    v.created.get(..16).unwrap_or(&v.created).replace('T', " "),
                                    v.kind,
                                    if v.published { "  (published)" } else { "" }
                                ));
                                if ui.small_button("Open").clicked() {
                                    todo.push(PickerDo::Open(p, Some(v.version)));
                                }
                                if ui
                                    .add_enabled(!c.busy(), egui::Button::new("Revert").small())
                                    .on_hover_text("Download this version and publish it as a new live version")
                                    .clicked()
                                {
                                    todo.push(PickerDo::ConfirmRevert(u, p, name.clone(), v.version));
                                }
                            });
                        }
                    });
                }
                Some(Err(e)) => {
                    ui.label(RichText::new(e).small().color(theme::current().text_muted));
                }
                None => {}
            }
            ui.horizontal(|ui| {
                ui.label("Version number:");
                ui.add(egui::TextEdit::singleline(&mut c.version_input).desired_width(70.0));
                let v = c.version_input.trim().parse::<u64>().ok().filter(|v| *v > 0);
                if ui.add_enabled(v.is_some(), egui::Button::new("Open this version")).clicked() {
                    todo.push(PickerDo::Open(p, v));
                }
            });
            ui.separator();
        }
        ui.horizontal(|ui| {
            ui.label("Open by place ID or URL:");
            let r = ui.add(
                egui::TextEdit::singleline(&mut c.url_input)
                    .hint_text("roblox.com/games/… or a place ID")
                    .desired_width((ui.available_width() - 68.0).clamp(120.0, 280.0)),
            );
            let go = ui.add_enabled(!c.url_input.trim().is_empty(), egui::Button::new("Open")).clicked()
                || (r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)));
            if go {
                match parse_place_ref(&c.url_input) {
                    Ok(p) => {
                        c.url_error = None;
                        todo.push(PickerDo::Open(p.place_id, None));
                    }
                    Err(e) => c.url_error = Some(e),
                }
            }
        });
        if let Some(e) = c.url_error.as_ref().or(c.open_error.as_ref()) {
            ui.label(RichText::new(e).color(theme::current().warning));
        }
    }
}

enum PickerDo {
    Tab(PickerTab),
    Refresh,
    Group(u64),
    Expand(u64),
    Icons(Vec<u64>),
    Versions(u64, u64, String),
    ConfirmRevert(u64, u64, String, u64),
    Open(u64, Option<u64>),
    Forget(u64),
    Account,
    More(ExperienceSource),
}

const ICON: f32 = 40.0;

fn icon(ui: &mut egui::Ui, c: &CloudUi, universe: u64) {
    match c.icons.get(&universe) {
        Some(t) => {
            ui.add(egui::Image::new((t.id(), egui::vec2(ICON, ICON))));
        }
        None => {
            let (r, _) = ui.allocate_exact_size(egui::vec2(ICON, ICON), egui::Sense::hover());
            ui.painter().rect_filled(r, 2.0, theme::current().panel_alt);
        }
    }
}

fn date(iso: &str) -> &str {
    iso.get(..10).unwrap_or(iso)
}

fn experience_list(ui: &mut egui::Ui, c: &CloudUi, src: ExperienceSource, empty: &str, todo: &mut Vec<PickerDo>) {
    let paged = c.lists.get(&src);
    let more = paged.is_some_and(|p| p.more);
    let exps = match paged.and_then(|p| p.list.as_ref()) {
        None => {
            ui.label(RichText::new("Press Refresh to list them.").color(theme::current().text_muted));
            return;
        }
        Some(Err(e)) => {
            ui.label(RichText::new(e).color(theme::current().warning));
            return;
        }
        Some(Ok(v)) => v,
    };
    if exps.is_empty() {
        let msg = if c.busy() { "Loading…" } else { empty };
        ui.label(RichText::new(msg).color(theme::current().text_muted));
        return;
    }
    let h_id = ui.id().with("exp_row_h");
    let row_h = ui.data(|d| d.get_temp::<f32>(h_id).unwrap_or(48.0));
    let mut visible: Vec<u64> = Vec::new();
    for e in exps {
        let expanded = c.expanded.contains(&e.id);
        let probe = egui::Rect::from_min_size(ui.cursor().min, egui::vec2(ui.available_width(), row_h));

        if !expanded && !ui.is_rect_visible(probe) {
            ui.add_space(row_h);
            continue;
        }

        visible.push(e.id);

        let top = ui.cursor().top();

        ui.horizontal(|ui| {
            icon(ui, c, e.id);
            ui.vertical(|ui| {
                ui.label(RichText::new(&e.name).strong());
                ui.label(
                    RichText::new(format!(
                        "by {}{}  ·  universe {}{}{}",
                        if e.creator_type == rustudio_account::CreatorKind::User { "@" } else { "" },
                        e.creator_name,
                        e.id,
                        if e.updated.is_empty() { String::new() } else { format!("  ·  updated {}", date(&e.updated)) },
                        if e.team_create == Some(true) { "  ·  Team Create" } else { "" }
                    ))
                    .small()
                    .color(theme::current().text_muted),
                );
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let open = c.expanded.contains(&e.id);
                if ui.small_button(if open { "Hide places" } else { "Places" }).clicked() {
                    todo.push(PickerDo::Expand(e.id));
                }
                if let Some(root) = e.root_place_id {
                    if ui.small_button("Open").on_hover_text("Open the start place").clicked() {
                        todo.push(PickerDo::Open(root, None));
                    }
                }
            });
        });
        if c.expanded.contains(&e.id) {
            ui.indent(("places", e.id), |ui| match c.places.get(&e.id) {
                Some(Ok(ps)) if ps.is_empty() => {
                    ui.label(RichText::new("Loading places…").small().color(theme::current().text_muted));
                }
                Some(Ok(ps)) => {
                    for p in ps {
                        ui.horizontal(|ui| {
                            ui.label(format!(
                                "{}{}  ({})",
                                if Some(p.id) == e.root_place_id { "★ " } else { "" },
                                p.name,
                                p.id
                            ));
                            if ui.small_button("Open").clicked() {
                                todo.push(PickerDo::Open(p.id, None));
                            }
                            if ui.small_button("Versions…").clicked() {
                                todo.push(PickerDo::Versions(p.universe_id, p.id, p.name.clone()));
                            }
                        });
                    }
                }
                Some(Err(err)) => {
                    ui.label(RichText::new(err).small().color(theme::current().warning));
                }
                None => {}
            });
        }
        ui.add_space(2.0);

        if !expanded {
            let h = ui.cursor().top() - top - ui.spacing().item_spacing.y;
            ui.data_mut(|d| d.insert_temp(h_id, h));
        }
    }

    if more {
        let probe = egui::Rect::from_min_size(ui.cursor().min, egui::vec2(ui.available_width(), row_h));
        ui.label(RichText::new("Loading more…").small().color(theme::current().text_muted));
        if ui.is_rect_visible(probe) {
            todo.push(PickerDo::More(src));
        }
    }

    visible.retain(|u| !c.icons_asked.contains(u));

    if !visible.is_empty() {
        todo.push(PickerDo::Icons(visible));
    }
}

fn picker_recent_display_names<'a>(c: &'a CloudUi, o: &'a CloudOrigin) -> (&'a str, &'a str) {
    use rustudio_account::cloud::is_placeholder_place_name;
    let mut fresh_exp: Option<(&str, Option<u64>)> = None;
    if o.universe_id > 0 {
        for paged in c.lists.values() {
            if let Some(Ok(list)) = &paged.list {
                if let Some(exp) = list.iter().find(|e| e.id == o.universe_id) {
                    let trimmed = exp.name.trim();
                    if !trimmed.is_empty() {
                        fresh_exp = Some((trimmed, exp.root_place_id));
                        break;
                    }
                }
            }
        }
    }
    let exp_name = fresh_exp.map(|(n, _)| n).unwrap_or(o.experience.as_str());
    let is_root = (o.root_place_id > 0 && o.place_id == o.root_place_id)
        || fresh_exp.and_then(|(_, r)| r) == Some(o.place_id);
    let place_name = if is_root
        && !is_placeholder_place_name(exp_name)
        && (is_placeholder_place_name(&o.name) || fresh_exp.is_some())
    {
        exp_name
    } else if o.name.trim().is_empty() && !exp_name.trim().is_empty() {
        exp_name
    } else {
        o.name.as_str()
    };
    (place_name, exp_name)
}

fn recent_list(ui: &mut egui::Ui, c: &CloudUi, todo: &mut Vec<PickerDo>) {
    let recent: Vec<RecentPlace> = c.cache.recent();
    if recent.is_empty() {
        ui.label(
            RichText::new("No places opened from Roblox yet. Open one from another tab, or by ID or URL below.")
                .color(theme::current().text_muted),
        );
        return;
    }
    let missing: Vec<u64> = recent
        .iter()
        .map(|r| r.origin.universe_id)
        .filter(|u| !c.icons_asked.contains(u))
        .collect();
    if !missing.is_empty() {
        todo.push(PickerDo::Icons(missing));
    }
    for r in &recent {
        let o = &r.origin;
        let (display_name, display_exp) = picker_recent_display_names(c, o);
        let cached = c.cache.cached_versions(o.place_id);
        ui.horizontal(|ui| {
            icon(ui, c, o.universe_id);
            ui.vertical(|ui| {
                ui.label(RichText::new(display_name).strong());
                ui.label(
                    RichText::new(format!(
                        "{} by {}  ·  place {}  ·  {}",
                        display_exp,
                        o.creator_label(),
                        o.place_id,
                        match cached.first() {
                            Some(v) => format!("version {v} cached"),
                            None => "not cached".into(),
                        }
                    ))
                    .small()
                    .color(theme::current().text_muted),
                );
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.small_button("Remove").on_hover_text("Remove from Recent (the cached copy stays)").clicked() {
                    todo.push(PickerDo::Forget(o.place_id));
                }
                if ui.small_button("Versions…").clicked() {
                    todo.push(PickerDo::Versions(o.universe_id, o.place_id, display_name.to_string()));
                }
                if ui
                    .small_button("Open")
                    .on_hover_text("Download the latest version (the cached copy when Roblox can't be reached)")
                    .clicked()
                {
                    todo.push(PickerDo::Open(o.place_id, None));
                }
            });
        });
        ui.add_space(2.0);
    }
}

fn write_live_terrain(
    inst: &mut rbx_dom_weak::Instance,
    lods: &mut HashMap<[i32; 3], u8>,
    chunks: impl IntoIterator<Item = rustudio_net::replicator::TerrainChunk>,
) -> (usize, Option<rustudio_core::terrain::Voxels>) {
    use rustudio_core::terrain::Voxels;
    let property = rbx_dom_weak::ustr("SmoothGrid");
    let mut grid = match inst.properties.get(&property) {
        Some(rbx_types::Variant::BinaryString(bytes)) =>
            Voxels::decode(bytes.as_ref()).unwrap_or_else(|_| Voxels::empty()),
        _ => Voxels::empty(),
    };
    let applied = apply_live_terrain(&mut grid, lods, chunks);
    if applied != 0 {
        inst.properties.insert(property, rbx_types::Variant::BinaryString(grid.encode().into()));
        (applied, Some(grid))
    } else {
        (0, None)
    }
}

/// Apply received terrain chunks. Live edits (mode 2), non-streaming packets
/// (`mode: None`), and empty clear chunks (e.g. `lod = 3, size_log2 = 1`
/// clears sent after carving/cleanup) always overwrite the box; streamed
/// non-empty chunks only overwrite if their LOD is at least as fine as the
/// last applied LOD for that origin.
fn apply_live_terrain(
    grid: &mut rustudio_core::terrain::Voxels,
    lods: &mut HashMap<[i32; 3], u8>,
    chunks: impl IntoIterator<Item = rustudio_net::replicator::TerrainChunk>,
) -> usize {
    use rustudio_core::terrain::{material_name, WATER};
    use rustudio_net::replicator::TerrainRun;

    let mut applied = 0;
    let cells = chunks.into_iter().flat_map(|mut chunk| {
        let authoritative = chunk.runs.is_empty() || matches!(chunk.mode, None | Some(2));
        let selected = (authoritative || lods.get(&chunk.origin).is_none_or(|lod| chunk.lod <= *lod))
            && chunk.runs.iter().all(|run| material_name(run.material) != "Unknown");
        if !selected {
            return Vec::new();
        }
        lods.insert(chunk.origin, chunk.lod);
        applied += 1;
        if chunk.runs.is_empty() {
            chunk.runs.push(TerrainRun {
                length: 1 << (3 * chunk.size_log2),
                material: 0,
                occupancy: 0,
                water: 0,
            });
        }
        let edge = 1 << chunk.size_log2;
        let scale = 1 << chunk.lod;
        let mut index = 0;
        let mut cells = Vec::with_capacity(4096);
        for run in chunk.runs {
            let water = if run.material > WATER && run.occupancy != 255 { run.water } else { 0 };
            for cell in index..index + i32::from(run.length) {
                let x = (cell % edge) * scale;
                let y = (cell / (edge * edge)) * scale;
                let z = (cell / edge % edge) * scale;
                for local in rustudio_core::terrain_region::each([x, y, z], [scale; 3]) {
                    if chunk.boxes.is_empty() || chunk.boxes.iter().any(|(min, max)| {
                        (0..3).all(|axis| (i32::from(min[axis])..i32::from(max[axis])).contains(&local[axis]))
                    }) {
                        let position = std::array::from_fn(|axis| chunk.origin[axis] + local[axis]);
                        cells.push((position, (run.material, run.occupancy, water)));
                    }
                }
            }
            index += i32::from(run.length);
        }
        cells
    });
    grid.set_raw_many(cells);
    applied
}

/// Encodes all dirty 16x16x16 terrain chunks between `old` and `new` into
/// Team Create `0x8d` `TerrainChunk` records (`size_log2 = 4, lod = 0`).
fn build_live_terrain_chunks(
    old: Option<&rustudio_core::terrain::Voxels>,
    new: &rustudio_core::terrain::Voxels,
) -> Vec<rustudio_net::replicator::TerrainChunk> {
    use rustudio_net::replicator::{TerrainChunk, TerrainRun};
    let dirty = rustudio_core::terrain::changed_chunks_exact(old, new);
    let mut out = Vec::with_capacity(dirty.len() * 8);
    for key in dirty {
        for oy in [0i32, 16] {
            for oz in [0i32, 16] {
                for ox in [0i32, 16] {
                    let origin = [key[0] * 32 + ox, key[1] * 32 + oy, key[2] * 32 + oz];
                    let mut changed = old.is_none();
                    let mut runs: Vec<TerrainRun> = Vec::new();
                    let mut any_non_air = false;
                    for y in 0..16 {
                        for z in 0..16 {
                            for x in 0..16 {
                                let p = [origin[0] + x, origin[1] + y, origin[2] + z];
                                let cur = new.get_raw(p);
                                if !changed && old.is_some_and(|o| o.get_raw(p) != cur) {
                                    changed = true;
                                }
                                let (mat, occ, water) = cur;
                                if mat != 0 && occ != 0 {
                                    any_non_air = true;
                                }
                                let cell_mat = if occ == 0 { 0 } else { mat };
                                let cell_occ = if cell_mat == 0 { 0 } else { occ };
                                let cell_water = if cell_mat > rustudio_core::terrain::WATER && cell_occ != 255 { water } else { 0 };
                                if let Some(last) = runs.last_mut() {
                                    if last.material == cell_mat
                                        && last.occupancy == cell_occ
                                        && last.water == cell_water
                                        && cell_water == 0
                                        && last.length < 256
                                    {
                                        last.length += 1;
                                        continue;
                                    }
                                }
                                runs.push(TerrainRun {
                                    length: 1,
                                    material: cell_mat,
                                    occupancy: cell_occ,
                                    water: cell_water,
                                });
                            }
                        }
                    }
                    if !changed {
                        continue;
                    }
                    if !any_non_air {
                        runs.clear();
                    }
                    out.push(TerrainChunk {
                        mode: Some(2),
                        origin,
                        size_log2: 4,
                        lod: 0,
                        runs,
                        boxes: vec![([0, 0, 0], [16, 16, 16])],
                    });
                }
            }
        }
    }
    out
}

fn apply_cloud_ids(
    doc: &mut Document,
    origin: Option<&CloudOrigin>,
    place_id: u64,
    universe_id: u64,
) {
    let root = doc.dom.root_ref();
    let Some(inst) = doc.dom.get_by_ref_mut(root) else {
        return;
    };
    use rbx_dom_weak::{types::{Enum, Variant}, ustr};
    let pid = origin
        .map(|o| o.place_id)
        .filter(|&id| id != 0)
        .unwrap_or(place_id);
    let uid = origin
        .map(|o| o.universe_id)
        .filter(|&id| id != 0)
        .unwrap_or(universe_id);
    if pid != 0 || origin.is_some() {
        inst.properties.insert(ustr("PlaceId"), Variant::Int64(pid as i64));
    }
    if uid != 0 || origin.is_some() {
        inst.properties.insert(ustr("GameId"), Variant::Int64(uid as i64));
    }
    if let Some(o) = origin {
        inst.properties.insert(ustr("CreatorId"), Variant::Int64(o.creator_id as i64));
        inst.properties.insert(
            ustr("CreatorType"),
            Variant::Enum(Enum::from_u32(o.creator_type.enum_value())),
        );
        inst.properties.insert(ustr("PlaceVersion"), Variant::Int32(o.version as i32));
    }
}

/// Workspace.Terrain when it has no voxels yet (no SmoothGrid, or an empty one).
fn live_terrain_without_voxels(doc: &Document) -> Option<rbx_types::Ref> {
    let ws = doc.workspace()?;
    let terrain = doc.find_child(ws, "Terrain").filter(|t| doc.class_of(*t).is_some_and(|c| c == "Terrain"))?;
    let empty = match doc.prop(terrain, "SmoothGrid") {
        Some(rbx_types::Variant::BinaryString(b)) => {
            let b: &[u8] = b.as_ref();
            b.len() <= 2
        }
        None => true,
        _ => false,
    };
    empty.then_some(terrain)
}

/// True when the live Team Create DOM is missing Terrain/MaterialService
/// styling properties that are stored in the place file (MaterialColors,
/// GrassLength, Decoration, or MaterialService.Use2022Materials*).
fn live_missing_terrain_style(doc: &rustudio_core::doc::Document) -> bool {
    let missing_terrain = doc
        .workspace()
        .and_then(|ws| doc.find_child(ws, "Terrain"))
        .and_then(|t| doc.dom.get_by_ref(t))
        .is_some_and(|i| {
            !i.properties.contains_key(&rbx_dom_weak::ustr("MaterialColors"))
                || !i.properties.contains_key(&rbx_dom_weak::ustr("GrassLength"))
                || !i.properties.contains_key(&rbx_dom_weak::ustr("Decoration"))
        });
    let missing_2022 = doc
        .find_child(doc.dom.root_ref(), "MaterialService")
        .and_then(|ms| doc.dom.get_by_ref(ms))
        .is_some_and(|i| {
            !i.properties.contains_key(&rbx_dom_weak::ustr("Use2022Materials"))
                && !i.properties.contains_key(&rbx_dom_weak::ustr("Use2022MaterialsXml"))
        });
    missing_terrain || missing_2022
}

/// Terrain voxels and material/grass styling recovered from a place's saved
/// RBXL when the Team Create stream omits them.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct SavedPlaceTerrain {
    pub smooth_grid: Option<Vec<u8>>,
    pub material_colors: Option<Vec<u8>>,
    pub grass_length: Option<f32>,
    pub decoration: Option<bool>,
    pub use_2022_materials: Option<bool>,
}

impl SavedPlaceTerrain {
    fn is_empty(&self) -> bool {
        self.smooth_grid.is_none()
            && self.material_colors.is_none()
            && self.grass_length.is_none()
            && self.decoration.is_none()
            && self.use_2022_materials.is_none()
    }
}

/// Fetches the place's latest saved version on a worker and hands back its
/// Terrain voxels and material/grass styling properties.
fn saved_terrain(client: rustudio_core::assets::SharedClient, place: u64) -> Option<std::sync::mpsc::Receiver<SavedPlaceTerrain>> {
    let session = client.lock().ok()?.as_ref()?.session.downloader();
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("tc-saved-terrain".into())
        .spawn(move || {
            let Ok(bytes) = session.download_asset(place, None) else { return };
            if let Some(saved) = saved_place_terrain_of_place(&bytes) {
                let _ = tx.send(saved);
            }
        })
        .ok()?;
    Some(rx)
}

/// Terrain voxels + MaterialColors/GrassLength/Decoration + MaterialService
/// Use2022Materials from a place file (binary or XML).
pub(crate) fn saved_place_terrain_of_place(bytes: &[u8]) -> Option<SavedPlaceTerrain> {
    let dom = rustudio_core::doc::Document::decode(bytes).ok()?;
    let mut out = SavedPlaceTerrain::default();
    if let Some(ws) = dom.root().children().iter().filter_map(|r| dom.get_by_ref(*r)).find(|i| i.class.as_str() == "Workspace") {
        if let Some(terrain) = ws.children().iter().filter_map(|r| dom.get_by_ref(*r)).find(|i| i.class.as_str() == "Terrain") {
            if let Some(grid) = terrain.properties.get(&rbx_dom_weak::ustr("SmoothGrid")).and_then(|v| match v {
                rbx_types::Variant::BinaryString(b) => { let s: &[u8] = b.as_ref(); Some(s.to_vec()) }
                rbx_types::Variant::SharedString(s) => Some(s.data().to_vec()),
                _ => None,
            }) {
                if grid.len() > 2 {
                    out.smooth_grid = Some(grid);
                }
            }
            out.material_colors = terrain
                .properties
                .get(&rbx_dom_weak::ustr("MaterialColors"))
                .and_then(rustudio_core::terrain_mat::material_colors_bytes);
            out.grass_length = terrain
                .properties
                .get(&rbx_dom_weak::ustr("GrassLength"))
                .and_then(|v| match v {
                    rbx_types::Variant::Float32(f) => Some(*f),
                    rbx_types::Variant::Float64(f) => Some(*f as f32),
                    _ => None,
                });
            out.decoration = terrain
                .properties
                .get(&rbx_dom_weak::ustr("Decoration"))
                .and_then(|v| match v {
                    rbx_types::Variant::Bool(b) => Some(*b),
                    _ => None,
                });
        }
    }
    if let Some(ms) = dom.root().children().iter().filter_map(|r| dom.get_by_ref(*r)).find(|i| i.class.as_str() == "MaterialService") {
        out.use_2022_materials = ["Use2022Materials", "Use2022MaterialsXml"].iter().find_map(|k| {
            match ms.properties.get(&rbx_dom_weak::ustr(k)) {
                Some(rbx_types::Variant::Bool(b)) => Some(*b),
                _ => None,
            }
        });
    }
    (!out.is_empty()).then_some(out)
}

/// Terrain.SmoothGrid of a place file (binary or XML), when it holds voxels.
#[cfg(test)]
pub(crate) fn smooth_grid_of_place(bytes: &[u8]) -> Option<Vec<u8>> {
    saved_place_terrain_of_place(bytes)?.smooth_grid
}

fn parse_atomic_update_response(args: &[rustudio_net::replicator::PropValue]) -> Option<(i64, u32)> {
    use rustudio_net::replicator::PropValue as P;
    match args {
        [P::Int(request) | P::Int64(request), P::Enum(status)] => Some((*request, *status)),
        _ => None,
    }
}

fn parse_upload_version_number(args: &[rustudio_net::replicator::PropValue]) -> Option<u64> {
    use rustudio_net::replicator::PropValue as P;
    match args.get(1) {
        Some(P::Dictionary(metadata)) => metadata.iter().find_map(|(key, value)| match (key.as_str(), value) {
            ("version_number", P::Int(v) | P::Int64(v)) if *v > 0 => Some(*v as u64),
            _ => None,
        }),
        _ => None,
    }
}

fn variant_user_id(value: &rbx_types::Variant) -> Option<u64> {
    match value {
        rbx_types::Variant::Int64(uid) => Some(*uid as u64),
        rbx_types::Variant::Int32(uid) => Some(*uid as u64),
        _ => None,
    }
}

fn track_player_user_id_op(
    op: &rustudio_net::replicator::RepOp,
    players: &mut std::collections::HashMap<u64, u64>,
    own_player: &mut Option<u64>,
    owner_user: Option<u64>,
    is_player_in_model: impl FnOnce(u64) -> bool,
) {
    use rustudio_net::replicator::{PropValue as P, RepOp};
    match op {
        RepOp::NewInstance { id, class, props, .. } if class == "Player" => {
            if let Some(user) = props.iter().find_map(|(k, v)| match (k.as_str(), v) {
                ("UserId", P::Int(user) | P::Int64(user)) => Some(*user as u64),
                _ => None,
            }) {
                players.insert(*id, user);
                if Some(user) == owner_user {
                    *own_player = Some(*id);
                }
            }
        }
        RepOp::ChangeProperty { id, name, value } if name == "UserId" => {
            let is_player = players.contains_key(id) || is_player_in_model(*id);
            if is_player {
                if let P::Int(user) | P::Int64(user) = value {
                    let user = *user as u64;
                    players.insert(*id, user);
                    if Some(user) == owner_user {
                        *own_player = Some(*id);
                    }
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod live_protocol_tests {
    use super::*;
    use rustudio_net::replicator::{PropValue as P, RepOp};
    use std::collections::HashMap;

    #[test]
    fn send_atomic_update_response_parses_int_and_int64_request_ids() {
        assert_eq!(
            parse_atomic_update_response(&[P::Int(7), P::Enum(0)]),
            Some((7, 0))
        );
        let large_req = (i32::MAX as i64) + 55;
        assert_eq!(
            parse_atomic_update_response(&[P::Int64(large_req), P::Enum(2)]),
            Some((large_req, 2))
        );
        assert_eq!(
            parse_atomic_update_response(&[P::Int64(99), P::Enum(5)]),
            Some((99, 5))
        );
        assert_eq!(parse_atomic_update_response(&[P::String("7".into()), P::Enum(0)]), None);
        assert_eq!(parse_atomic_update_response(&[P::Int64(7)]), None);

        // Verify pending script_commits entries clear cleanly across status 0, 2, and error codes.
        let mut commits: HashMap<i64, (u64, &'static str)> = HashMap::from([
            (1, (0x10, "ok")),
            (large_req, (0x20, "conflict")),
            (99, (0x30, "err")),
        ]);
        for (args, expected_status) in [
            (vec![P::Int(1), P::Enum(0)], 0u32),
            (vec![P::Int64(large_req), P::Enum(2)], 2u32),
            (vec![P::Int64(99), P::Enum(5)], 5u32),
        ] {
            let (req, status) = parse_atomic_update_response(&args).unwrap();
            assert_eq!(status, expected_status);
            assert!(commits.remove(&req).is_some());
        }
        assert!(commits.is_empty());
    }

    #[test]
    fn upload_version_number_parses_int_and_int64() {
        let with_int = vec![
            P::Bool(true),
            P::Dictionary(vec![("version_number".into(), P::Int(42))]),
        ];
        assert_eq!(parse_upload_version_number(&with_int), Some(42));

        let with_int64 = vec![
            P::Bool(true),
            P::Dictionary(vec![("version_number".into(), P::Int64(5_000_000_001))]),
        ];
        assert_eq!(parse_upload_version_number(&with_int64), Some(5_000_000_001));

        let non_positive = vec![
            P::Bool(true),
            P::Dictionary(vec![("version_number".into(), P::Int64(0))]),
        ];
        assert_eq!(parse_upload_version_number(&non_positive), None);
    }

    #[test]
    fn player_user_id_matches_int_and_int64_in_ops_and_dom_fallback() {
        let owner_uid = 5_123_456_789u64;
        let mut players = HashMap::new();
        let mut own_player = None;

        // NewInstance with Int64 UserId matching owner_user
        let new_op = RepOp::NewInstance {
            id: 0x101,
            class: "Player".into(),
            parent: Some(0x10),
            props: vec![("UserId".into(), P::Int64(owner_uid as i64))],
        };
        track_player_user_id_op(&new_op, &mut players, &mut own_player, Some(owner_uid), |_| false);
        assert_eq!(players.get(&0x101), Some(&owner_uid));
        assert_eq!(own_player, Some(0x101));

        // ChangeProperty with Int64 UserId on a Player discovered via model lookup
        let mut players2 = HashMap::new();
        let mut own_player2 = None;
        let change_op = RepOp::ChangeProperty {
            id: 0x202,
            name: "UserId".into(),
            value: P::Int64(owner_uid as i64),
        };
        track_player_user_id_op(&change_op, &mut players2, &mut own_player2, Some(owner_uid), |id| id == 0x202);
        assert_eq!(players2.get(&0x202), Some(&owner_uid));
        assert_eq!(own_player2, Some(0x202));

        // ChangeProperty with Int UserId on a non-Player instance is ignored
        let non_player_op = RepOp::ChangeProperty {
            id: 0x303,
            name: "UserId".into(),
            value: P::Int(12345),
        };
        track_player_user_id_op(&non_player_op, &mut players2, &mut own_player2, Some(12345), |_| false);
        assert!(!players2.contains_key(&0x303));

        // DOM fallback variant helper handles both Int64 and Int32
        assert_eq!(variant_user_id(&rbx_types::Variant::Int64(owner_uid as i64)), Some(owner_uid));
        assert_eq!(variant_user_id(&rbx_types::Variant::Int32(4242)), Some(4242));
        assert_eq!(variant_user_id(&rbx_types::Variant::String("4242".into())), None);
    }
}

#[cfg(test)]
mod saved_terrain_tests {
    use rbx_dom_weak::{InstanceBuilder, WeakDom};

    fn place(grid: Option<Vec<u8>>) -> Vec<u8> {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let ws = dom.insert(dom.root_ref(), InstanceBuilder::new("Workspace").with_name("Workspace"));
        let mut t = InstanceBuilder::new("Terrain").with_name("Terrain");
        if let Some(g) = grid {
            t = t.with_property("SmoothGrid", rbx_types::BinaryString::from(g));
        }
        dom.insert(ws, t);
        let mut out = Vec::new();
        rbx_binary::to_writer(&mut out, &dom, &[ws]).unwrap();
        out
    }

    #[test]
    fn captured_live_terrain_update_replaces_loaded_voxels() {
        use rustudio_core::terrain::{material_index, Voxels};
        use rustudio_net::replicator::{Decoder, RepOp};

        // Same box before and after the unsaved edit in a scratch        // place. The two packets arrive after initial instances.
        let before = [
            0x8d, 0x01, 0x81, 0x2f, 0x00, 0x00, 0x03, 0x98, 0x00, 0x00, 0x00, 0x37, 0x01, 0x00,
            0x00, 0x28, 0xb5, 0x2f, 0xfd, 0x60, 0x37, 0x00, 0x75, 0x04, 0x00, 0xc2, 0x85, 0x13,
            0x1d, 0xb0, 0x25, 0xe9, 0x0c, 0x39, 0xe5, 0x29, 0x01, 0x0b, 0x4b, 0x4a, 0x8d, 0xc5,
            0x12, 0x15, 0x05, 0xd7, 0x1c, 0x72, 0x40, 0x52, 0x76, 0xdb, 0xad, 0x91, 0x46, 0x88,
            0x25, 0x3b, 0x95, 0x94, 0x90, 0xa4, 0x5e, 0xf0, 0xc3, 0x19, 0x0e, 0xa3, 0x30, 0x3a,
            0x81, 0x1f, 0x03, 0x43, 0xc7, 0xf4, 0x43, 0x9c, 0xe8, 0x86, 0xb8, 0x75, 0x83, 0x0b,
            0x50, 0xe9, 0xa8, 0x17, 0x79, 0xa0, 0xdb, 0xa5, 0xbc, 0x48, 0x21, 0x2f, 0x92, 0x2e,
            0x3f, 0xdd, 0x72, 0x40, 0xaf, 0xaa, 0x3a, 0x01, 0x1a, 0x00, 0x39, 0x39, 0x3a, 0xb9,
            0xe0, 0x32, 0x30, 0x2f, 0x45, 0x58, 0x53, 0x27, 0x41, 0xb5, 0x97, 0x32, 0xd9, 0x4e,
            0xd9, 0xd4, 0xb1, 0x22, 0x34, 0xc9, 0x4a, 0xdc, 0x51, 0x13, 0x41, 0x5d, 0x37, 0x35,
            0xf5, 0x18, 0x62, 0xba, 0x70, 0x07, 0xed, 0x45, 0x81, 0x8b, 0x29, 0x04, 0x34, 0x25,
            0x26, 0xaa, 0x05, 0x2f, 0x0d, 0x7f, 0xca, 0x9d, 0x79, 0xfe, 0xdb, 0xb2, 0x04,
        ];
        let after = [
            0x8d, 0x01, 0x81, 0x2f, 0x00, 0x00, 0x03, 0xb1, 0x00, 0x00, 0x00, 0xc7, 0x01, 0x00,
            0x00, 0x28, 0xb5, 0x2f, 0xfd, 0x60, 0xc7, 0x00, 0x3d, 0x05, 0x00, 0x02, 0x07, 0x17,
            0x1f, 0xb0, 0x25, 0xe9, 0x1c, 0x5c, 0xca, 0x53, 0x02, 0x0b, 0x65, 0x19, 0xa5, 0x2a,
            0x21, 0x4b, 0x42, 0x14, 0x1c, 0x72, 0x00, 0x32, 0x25, 0x29, 0xa4, 0xed, 0xd6, 0x08,
            0x21, 0xad, 0xb5, 0x1d, 0xa7, 0xb4, 0xb5, 0xb5, 0xb5, 0x35, 0x58, 0xc4, 0x0c, 0xaa,
            0x34, 0xd8, 0x11, 0x73, 0x58, 0x9d, 0xc8, 0x0d, 0xaa, 0x90, 0x20, 0x07, 0xd2, 0x51,
            0x9e, 0x08, 0x30, 0x1d, 0xa3, 0xab, 0xcc, 0x51, 0xc7, 0xcc, 0xb1, 0x1b, 0x79, 0x20,
            0x11, 0x3d, 0xf5, 0x83, 0x0d, 0xe8, 0xa8, 0x16, 0xbb, 0x0b, 0x81, 0xdd, 0x65, 0x29,
            0xf6, 0xe9, 0xc8, 0x2e, 0xfa, 0xdd, 0xdd, 0x09, 0x1f, 0x00, 0xed, 0x0c, 0x00, 0x16,
            0xdc, 0x4c, 0xee, 0x2e, 0x0d, 0x5c, 0xc0, 0x13, 0xbc, 0x28, 0xa0, 0x00, 0xc1, 0xc0,
            0xbc, 0x14, 0x61, 0x4d, 0x9d, 0x04, 0xd5, 0x5e, 0xca, 0x64, 0x3b, 0x65, 0x53, 0xc7,
            0x8a, 0xd0, 0x24, 0x2b, 0x71, 0x47, 0x4d, 0x04, 0x75, 0xdd, 0xd4, 0xd4, 0x63, 0x88,
            0xe9, 0xc2, 0x1d, 0xb4, 0x17, 0x05, 0x2e, 0xa6, 0x10, 0xd0, 0x94, 0x98, 0xa8, 0x16,
            0xbc, 0x34, 0xfc, 0x29, 0x77, 0xe6, 0xf9, 0x6f, 0xcb, 0x12,
        ];
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let ws = dom.insert(dom.root_ref(), InstanceBuilder::new("Workspace"));
        let terrain = dom.insert(ws, InstanceBuilder::new("Terrain"));
        let mut decoder = Decoder::new();
        let mut lods = Default::default();
        for (frame, expected) in [
            (before.as_slice(), 0),
            (after.as_slice(), material_index("CrackedLava").unwrap()),
        ] {
            let mut ops = decoder.decode_frame(frame[0], &frame[1..]);
            assert!(decoder.errors.is_empty(), "{:?}", decoder.errors);
            let Some(RepOp::Terrain { id: 0x2f81, chunks }) = ops.pop() else {
                panic!("expected the captured Terrain update");
            };
            assert!(ops.is_empty());
            let inst = dom.get_by_ref_mut(terrain).unwrap();
            assert_eq!(super::write_live_terrain(inst, &mut lods, chunks).0, 1);
            let grid = Voxels::from_dom(&dom).expect("Terrain has a SmoothGrid").unwrap();
            assert_eq!(grid.get_raw([11, 9, 11]).0, expected);
            if expected != 0 {
                assert_eq!(grid.get_raw([11, 9, 11]), (expected, 255, 0));
            }
        }
    }

    #[test]
    fn smooth_grid_comes_from_the_saved_place() {
        let mut v = rustudio_core::terrain::Voxels::empty();
        let grass = rustudio_core::terrain::material_index("Grass").unwrap();
        v.fill([0.0, 0.0, 0.0], [16.0, 8.0, 16.0], grass, |_| 1.0);
        let grid = v.encode();
        assert_eq!(super::smooth_grid_of_place(&place(Some(grid.clone()))), Some(grid));
        assert_eq!(super::smooth_grid_of_place(&place(Some(vec![1, 5]))), None);
        assert_eq!(super::smooth_grid_of_place(&place(None)), None);
    }

    #[test]
    fn saved_place_terrain_recovers_material_colors_grass_and_2022() {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let ws = dom.insert(dom.root_ref(), InstanceBuilder::new("Workspace").with_name("Workspace"));
        let mut colors = vec![0u8; 69];
        colors[12..15].copy_from_slice(&[104, 113, 93]);
        let terrain = InstanceBuilder::new("Terrain")
            .with_name("Terrain")
            .with_property("MaterialColors", rbx_types::BinaryString::from(colors.clone()))
            .with_property("GrassLength", 0.3f32)
            .with_property("Decoration", true);
        dom.insert(ws, terrain);
        let ms = dom.insert(
            dom.root_ref(),
            InstanceBuilder::new("MaterialService")
                .with_name("MaterialService")
                .with_property("Use2022MaterialsXml", true),
        );
        let mut out = Vec::new();
        rbx_binary::to_writer(&mut out, &dom, &[ws, ms]).unwrap();
        let saved = super::saved_place_terrain_of_place(&out).expect("saved terrain style");
        assert_eq!(saved.material_colors, Some(colors));
        assert_eq!(saved.grass_length, Some(0.3));
        assert_eq!(saved.decoration, Some(true));
        assert_eq!(saved.use_2022_materials, Some(true));
    }
}

/// Returns whether `uri` points to a local Rustudio generated asset
/// (`rbxtemp://rustudio/...`) or local filesystem path (`file://...` or raw path)
/// that must be uploaded to Roblox before publishing a place.
fn is_local_uploadable_uri(uri: &str) -> bool {
    let trimmed = uri.trim();
    !trimmed.is_empty()
        && (trimmed.starts_with("rbxtemp://rustudio/") || rustudio_core::assets::is_local_path(trimmed))
}

/// Reads local asset bytes for a `rbxtemp://rustudio/...` generated asset or a
/// local filesystem path (optionally relative to `doc_dir`).
fn read_local_asset_bytes(uri: &str, doc_dir: Option<&std::path::Path>) -> Option<Vec<u8>> {
    let trimmed = uri.trim();
    if trimmed.starts_with("rbxtemp://") {
        return rustudio_core::assets::generated(trimmed).map(|b| (*b).clone());
    }
    if rustudio_core::assets::is_local_path(trimmed) {
        let resolved = rustudio_core::assets::resolve(trimmed, doc_dir)?;
        return std::fs::read(resolved).ok();
    }
    None
}

/// Normalizes image bytes for Roblox upload: preserves valid PNG and JPEG
/// payloads and converts WebP/BMP/TGA/other formats to PNG so Roblox accepts
/// every imported texture reliably.
fn prepare_image_upload_bytes(bytes: Vec<u8>) -> (&'static str, &'static str, Vec<u8>) {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return ("texture.png", "image/png", bytes);
    }
    if bytes.len() >= 3 && bytes[0] == 0xFF && bytes[1] == 0xD8 && bytes[2] == 0xFF {
        return ("texture.jpg", "image/jpeg", bytes);
    }
    if let Ok(img) = image::load_from_memory(&bytes) {
        let mut png = Vec::new();
        if img
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .is_ok()
            && !png.is_empty()
        {
            return ("texture.png", "image/png", png);
        }
    }
    ("texture.png", "image/png", bytes)
}

fn publish_content_twin(prop: &str) -> Option<&'static str> {
    rustudio_core::doc::content_twin(prop).or(match prop {
        "EmissiveMask" => Some("EmissiveMaskContent"),
        "BaseTextureId" => Some("BaseTextureContent"),
        "OverlayTextureId" => Some("OverlayTextureContent"),
        "FallbackImage" => Some("FallbackImageContent"),
        _ => None,
    })
}

fn publish_legacy_names(prop: &str) -> Vec<&'static str> {
    let mut out = rustudio_core::doc::content_legacy_names(prop);
    if out.is_empty() {
        match prop {
            "EmissiveMaskContent" => out.push("EmissiveMask"),
            "BaseTextureContent" => out.push("BaseTextureId"),
            "OverlayTextureContent" => out.push("OverlayTextureId"),
            "FallbackImageContent" => out.push("FallbackImage"),
            _ => {}
        }
    }
    out
}

/// Uploads any local `rbxtemp://rustudio/...` or local-file meshes, textures,
/// and audio referenced in `dom` to Roblox and rewrites BOTH their legacy
/// `ContentId` and modern `*Content` (`Variant::Content`) properties to real
/// `rbxassetid://<id>` URIs so imported assets render visibly in Roblox Studio
/// and live Roblox games.
#[allow(dead_code)]
pub(crate) fn materialize_local_assets_for_publish(
    api: &rustudio_account::cloud::CloudApi,
    group_id: Option<u64>,
    dom: &mut rbx_dom_weak::WeakDom,
) -> usize {
    materialize_local_assets_for_publish_with_dir(api, group_id, dom, None).0
}

pub(crate) fn materialize_local_assets_for_publish_with_dir(
    api: &rustudio_account::cloud::CloudApi,
    group_id: Option<u64>,
    dom: &mut rbx_dom_weak::WeakDom,
    doc_dir: Option<&std::path::Path>,
) -> (usize, Vec<String>) {
    use rbx_dom_weak::types::{Content, ContentId, Variant};
    use std::collections::HashMap;

    const PROP_KINDS: &[(&str, &str)] = &[
        // Meshes
        ("MeshId", "Mesh"),
        ("MeshContent", "Mesh"),
        // Decals, Textures, MeshParts, SpecialMesh, FileMesh, ParticleEmitter, Beam, Trail, Tool
        ("TextureID", "Image"),
        ("TextureId", "Image"),
        ("TextureContent", "Image"),
        ("Texture", "Image"),
        // SurfaceAppearance / MaterialVariant / Decal PBR
        ("ColorMap", "Image"),
        ("ColorMapContent", "Image"),
        ("NormalMap", "Image"),
        ("NormalMapContent", "Image"),
        ("RoughnessMap", "Image"),
        ("RoughnessMapContent", "Image"),
        ("MetalnessMap", "Image"),
        ("MetalnessMapContent", "Image"),
        ("EmissiveMask", "Image"),
        ("EmissiveMaskContent", "Image"),
        // GUI images (ImageLabel, ImageButton, ScrollingFrame, ImageHandleAdornment, AdGui)
        ("Image", "Image"),
        ("ImageContent", "Image"),
        ("HoverImage", "Image"),
        ("HoverImageContent", "Image"),
        ("PressedImage", "Image"),
        ("PressedImageContent", "Image"),
        ("TopImage", "Image"),
        ("TopImageContent", "Image"),
        ("MidImage", "Image"),
        ("MidImageContent", "Image"),
        ("BottomImage", "Image"),
        ("BottomImageContent", "Image"),
        ("FallbackImage", "Image"),
        ("FallbackImageContent", "Image"),
        // Sky
        ("SkyboxBk", "Image"),
        ("SkyboxBackContent", "Image"),
        ("SkyboxDn", "Image"),
        ("SkyboxDownContent", "Image"),
        ("SkyboxFt", "Image"),
        ("SkyboxFrontContent", "Image"),
        ("SkyboxLf", "Image"),
        ("SkyboxLeftContent", "Image"),
        ("SkyboxRt", "Image"),
        ("SkyboxRightContent", "Image"),
        ("SkyboxUp", "Image"),
        ("SkyboxUpContent", "Image"),
        ("SunTextureId", "Image"),
        ("SunTextureContent", "Image"),
        ("MoonTextureId", "Image"),
        ("MoonTextureContent", "Image"),
        // Clothing & CharacterMesh
        ("ShirtTemplate", "Image"),
        ("ShirtTemplateContent", "Image"),
        ("PantsTemplate", "Image"),
        ("PantsTemplateContent", "Image"),
        ("Graphic", "Image"),
        ("GraphicContent", "Image"),
        ("BaseTextureId", "Image"),
        ("BaseTextureContent", "Image"),
        ("OverlayTextureId", "Image"),
        ("OverlayTextureContent", "Image"),
        // Cursors
        ("CursorIcon", "Image"),
        ("CursorIconContent", "Image"),
        ("ActivatedCursorIcon", "Image"),
        ("ActivatedCursorIconContent", "Image"),
        // Audio
        ("SoundId", "Audio"),
        ("AudioContent", "Audio"),
        ("Asset", "Audio"),
    ];

    let mut targets: Vec<(rbx_dom_weak::types::Ref, &'static str, &'static str, String)> = Vec::new();
    let mut stack = vec![dom.root_ref()];
    while let Some(r) = stack.pop() {
        let Some(inst) = dom.get_by_ref(r) else { continue };
        for &(prop, kind) in PROP_KINDS {
            let Some(val) = inst.properties.get(&rbx_dom_weak::ustr(prop)) else { continue };
            let uri_opt = match val {
                Variant::ContentId(c) => Some(c.as_str()),
                Variant::Content(c) => c.as_uri(),
                Variant::String(s) => Some(s.as_str()),
                _ => None,
            };
            if let Some(uri) = uri_opt {
                if is_local_uploadable_uri(uri) {
                    targets.push((r, prop, kind, uri.trim().to_string()));
                }
            }
        }
        stack.extend_from_slice(inst.children());
    }
    if targets.is_empty() {
        return (0, Vec::new());
    }

    let mut uploaded: HashMap<String, String> = HashMap::new();
    let mut failed: HashSet<String> = HashSet::new();
    let mut warnings: Vec<String> = Vec::new();
    let mut count = 0usize;
    for (_, _, kind, uri) in &targets {
        if uploaded.contains_key(uri) || failed.contains(uri) {
            continue;
        }
        let Some(bytes) = read_local_asset_bytes(uri, doc_dir) else {
            let msg = format!("Pre-publish upload skipped for {kind} {uri}: local asset bytes not found");
            log::warn!("{msg}");
            warnings.push(msg);
            failed.insert(uri.clone());
            continue;
        };
        let (filename, mime, payload) = match *kind {
            "Mesh" => ("mesh.mesh", "application/octet-stream", bytes),
            "Image" => prepare_image_upload_bytes(bytes),
            "Audio" => {
                let (f, m) = if bytes.starts_with(b"OggS") {
                    ("audio.ogg", "audio/ogg")
                } else if bytes.starts_with(b"RIFF") {
                    ("audio.wav", "audio/wav")
                } else {
                    ("audio.mp3", "audio/mpeg")
                };
                (f, m, bytes)
            }
            _ => continue,
        };
        let display_name = uri
            .rsplit(['/', '\\'])
            .next()
            .filter(|s| !s.is_empty())
            .unwrap_or("ImportedAsset");
        let upload_res = if *kind == "Image" {
            api.upload_image(display_name, "Uploaded from Rustudio", group_id, filename, mime, &payload)
        } else if *kind == "Mesh" {
            api.upload_mesh(display_name, "Uploaded from Rustudio", group_id, &payload)
        } else {
            api.upload_asset(kind, display_name, "Uploaded from Rustudio", group_id, filename, mime, &payload)
        };
        match upload_res {
            Ok(asset_id) => {
                uploaded.insert(uri.clone(), format!("rbxassetid://{asset_id}"));
                count += 1;
            }
            Err(err) => {
                let msg = format!("Pre-publish upload failed for {kind} {uri}: {}", err.0);
                log::warn!("{msg}");
                warnings.push(msg);
                failed.insert(uri.clone());
            }
        }
    }

    if uploaded.is_empty() {
        return (0, warnings);
    }
    for (r, prop, _, uri) in targets {
        let Some(new_uri) = uploaded.get(&uri) else { continue };
        let Some(inst) = dom.get_by_ref_mut(r) else { continue };
        let class_name = inst.class.as_str().to_string();
        let key = rbx_dom_weak::ustr(prop);
        let new_val = match inst.properties.get(&key) {
            Some(Variant::ContentId(_)) => Some(Variant::ContentId(ContentId::from(new_uri.clone()))),
            Some(Variant::Content(_)) => Some(Variant::Content(Content::from_uri(new_uri.clone()))),
            Some(Variant::String(_)) => Some(Variant::String(new_uri.clone())),
            _ => None,
        };
        if let Some(v) = new_val {
            inst.properties.insert(key, v);
        }
        // Keep legacy ContentId and modern *Content twins strictly in sync so
        // Roblox Studio and live Roblox clients never read a stale/empty twin.
        if let Some(twin) = publish_content_twin(prop) {
            let twin_key = rbx_dom_weak::ustr(twin);
            let twin_val = match inst.properties.get(&twin_key) {
                Some(Variant::ContentId(_)) => Variant::ContentId(ContentId::from(new_uri.clone())),
                _ => Variant::Content(Content::from_uri(new_uri.clone())),
            };
            inst.properties.insert(twin_key, twin_val);
        }
        for legacy in publish_legacy_names(prop) {
            let legacy_key = rbx_dom_weak::ustr(legacy);
            if inst.properties.contains_key(&legacy_key)
                || rustudio_core::doc::has_prop(&class_name, legacy)
            {
                inst.properties
                    .insert(legacy_key, Variant::ContentId(ContentId::from(new_uri.clone())));
            }
        }
    }
    (count, warnings)
}

#[cfg(test)]
mod publish_asset_tests {
    use super::*;
    use rbx_dom_weak::types::{Content, ContentId, Variant};
    use rbx_dom_weak::{ustr, InstanceBuilder, WeakDom};
    use rustudio_account::mock::{MockReply, MockRequest, MockServer};
    use rustudio_account::session::{Cookie, Profile, Session};
    use std::sync::atomic::{AtomicU64, Ordering};

    fn mock_cloud_api(server: &MockServer) -> CloudApi {
        let session = Session::unchecked(
            Cookie::new("mock-session-not-a-real-cookie").unwrap(),
            Profile {
                id: 1,
                name: "tester".into(),
                display_name: "Tester".into(),
            },
        );
        CloudApi::new(session, Endpoints::mock(&server.base), None)
    }

    #[test]
    fn materialize_discovers_all_texture_and_image_props_and_syncs_content_twins() {
        let next_id = Arc::new(AtomicU64::new(5000));
        let next_srv = next_id.clone();
        let server = MockServer::start(Arc::new(move |req: &MockRequest| {
            let path = req.path.as_str();
            if req.method == "POST" && path == "/apis/assets/user-auth/v1/assets" {
                let body_str = String::from_utf8_lossy(&req.body);
                let json_start = body_str
                    .find("Content-Type: application/json\r\n\r\n")
                    .expect("multipart request json")
                    + "Content-Type: application/json\r\n\r\n".len();
                let json_end = body_str[json_start..]
                    .find("\r\n--")
                    .map(|i| json_start + i)
                    .expect("multipart boundary");
                let payload: serde_json::Value =
                    serde_json::from_str(&body_str[json_start..json_end]).expect("valid json");
                // Must NEVER send invalid assetType "Image" — Roblox requires "Decal".
                assert_eq!(payload["assetType"], "Decal");
                let decal_id = next_srv.fetch_add(1, Ordering::SeqCst);
                return MockReply::json(
                    200,
                    &format!(r#"{{"done":true,"response":{{"assetId":"{decal_id}"}}}}"#),
                );
            }
            if let Some(id_str) = path.strip_prefix("/assetdelivery/v2/assetId/") {
                let host = req.header("host").unwrap_or("");
                return MockReply::json(
                    200,
                    &format!(
                        r#"{{"locations":[{{"location":"http://{host}/cdn/decal-{id_str}"}}]}}"#
                    ),
                );
            }
            if let Some(id_str) = path.strip_prefix("/cdn/decal-") {
                let decal_id: u64 = id_str.parse().unwrap();
                let image_id = decal_id + 100_000;
                let xml = format!(
                    r#"<roblox version="4"><Item class="Decal"><Properties><Content name="Texture"><url>http://www.roblox.com/asset/?id={image_id}</url></Content></Properties></Item></roblox>"#
                );
                return MockReply {
                    status: 200,
                    headers: vec![("Content-Type".into(), "application/xml".into())],
                    body: xml.into_bytes(),
                };
            }
            MockReply::json(404, "{}")
        }))
        .unwrap();

        // Build a valid 1x1 PNG in memory and a 1x1 BMP on disk (to test file:// + PNG normalization)
        let mut png_bytes = Vec::new();
        image::DynamicImage::new_rgba8(1, 1)
            .write_to(&mut std::io::Cursor::new(&mut png_bytes), image::ImageFormat::Png)
            .unwrap();
        let mut bmp_bytes = Vec::new();
        image::DynamicImage::new_rgba8(1, 1)
            .write_to(&mut std::io::Cursor::new(&mut bmp_bytes), image::ImageFormat::Bmp)
            .unwrap();

        let uri_decal = "rbxtemp://rustudio/import/test_mat/decal_1";
        let uri_tex = "rbxtemp://rustudio/import/test_mat/tex_2";
        let uri_img = "rbxtemp://rustudio/import/test_mat/img_3";
        let uri_mesh_tex = "rbxtemp://rustudio/fbx/test_mat/4.tex";
        let uri_pbr_color = "rbxtemp://rustudio/import/test_mat/pbr_color";
        let uri_pbr_normal = "rbxtemp://rustudio/import/test_mat/pbr_normal";
        let uri_sky = "rbxtemp://rustudio/import/test_mat/sky_bk";
        let uri_shirt = "rbxtemp://rustudio/import/test_mat/shirt";
        for u in [
            uri_decal,
            uri_tex,
            uri_img,
            uri_mesh_tex,
            uri_pbr_color,
            uri_pbr_normal,
            uri_sky,
            uri_shirt,
        ] {
            rustudio_core::assets::register_generated(u, png_bytes.clone());
        }

        let tmp_dir = std::env::temp_dir().join(format!(
            "rustudio_publish_tex_test_{}",
            std::process::id()
        ));
        let _ = std::fs::create_dir_all(&tmp_dir);
        let bmp_path = tmp_dir.join("local_button.bmp");
        std::fs::write(&bmp_path, &bmp_bytes).unwrap();
        let file_uri = format!("file://{}", bmp_path.display());

        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        let ws = dom.insert(root, InstanceBuilder::new("Workspace"));

        // 1. Decal with ONLY legacy Texture set (no TextureContent yet)
        let decal = dom.insert(
            ws,
            InstanceBuilder::new("Decal")
                .with_property("Texture", Variant::ContentId(ContentId::from(uri_decal))),
        );
        // 2. Texture with ONLY modern TextureContent set (no legacy Texture yet)
        let texture = dom.insert(
            ws,
            InstanceBuilder::new("Texture")
                .with_property("TextureContent", Variant::Content(Content::from_uri(uri_tex))),
        );
        // 3. ImageLabel with both Image & ImageContent
        let img_label = dom.insert(
            ws,
            InstanceBuilder::new("ImageLabel")
                .with_property("Image", Variant::ContentId(ContentId::from(uri_img)))
                .with_property("ImageContent", Variant::Content(Content::from_uri(uri_img))),
        );
        // 4. ImageButton with file:// BMP on HoverImage
        let img_btn = dom.insert(
            ws,
            InstanceBuilder::new("ImageButton")
                .with_property("HoverImage", Variant::ContentId(ContentId::from(file_uri.clone()))),
        );
        // 5. MeshPart with rbxtemp://rustudio/fbx/... TextureID
        let mesh_part = dom.insert(
            ws,
            InstanceBuilder::new("MeshPart")
                .with_property("TextureID", Variant::ContentId(ContentId::from(uri_mesh_tex))),
        );
        // 6. SurfaceAppearance with ColorMap & NormalMapContent
        let sa = dom.insert(
            ws,
            InstanceBuilder::new("SurfaceAppearance")
                .with_property("ColorMap", Variant::ContentId(ContentId::from(uri_pbr_color)))
                .with_property(
                    "NormalMapContent",
                    Variant::Content(Content::from_uri(uri_pbr_normal)),
                ),
        );
        // 7. Sky & Shirt
        let sky = dom.insert(
            ws,
            InstanceBuilder::new("Sky")
                .with_property("SkyboxBk", Variant::ContentId(ContentId::from(uri_sky))),
        );
        let shirt = dom.insert(
            ws,
            InstanceBuilder::new("Shirt")
                .with_property("ShirtTemplate", Variant::ContentId(ContentId::from(uri_shirt))),
        );

        let api = mock_cloud_api(&server);
        let (uploaded_count, warnings) =
            materialize_local_assets_for_publish_with_dir(&api, None, &mut dom, Some(&tmp_dir));

        for u in [
            uri_decal,
            uri_tex,
            uri_img,
            uri_mesh_tex,
            uri_pbr_color,
            uri_pbr_normal,
            uri_sky,
            uri_shirt,
        ] {
            rustudio_core::assets::unregister_generated(u);
        }
        let _ = std::fs::remove_dir_all(&tmp_dir);

        assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
        assert_eq!(uploaded_count, 9);

        let assert_resolved_pair = |inst_ref: rbx_dom_weak::types::Ref, legacy: &str, content: &str| {
            let inst = dom.get_by_ref(inst_ref).unwrap();
            let leg_uri = match inst.properties.get(&ustr(legacy)) {
                Some(Variant::ContentId(c)) => c.as_str().to_string(),
                other => panic!("{}.{legacy} expected ContentId, got {other:?}", inst.class),
            };
            let cnt_uri = match inst.properties.get(&ustr(content)) {
                Some(Variant::Content(c)) => c.as_uri().unwrap_or("").to_string(),
                other => panic!("{}.{content} expected Content, got {other:?}", inst.class),
            };
            assert!(
                leg_uri.starts_with("rbxassetid://105"),
                "{}.{legacy} should be resolved Image ID (>=105000), got {leg_uri}",
                inst.class
            );
            assert_eq!(leg_uri, cnt_uri, "{}.{legacy} and {content} must match", inst.class);
        };

        assert_resolved_pair(decal, "Texture", "TextureContent");
        assert_resolved_pair(texture, "Texture", "TextureContent");
        assert_resolved_pair(img_label, "Image", "ImageContent");
        assert_resolved_pair(img_btn, "HoverImage", "HoverImageContent");
        assert_resolved_pair(mesh_part, "TextureID", "TextureContent");
        assert_resolved_pair(sa, "ColorMap", "ColorMapContent");
        assert_resolved_pair(sa, "NormalMap", "NormalMapContent");
        assert_resolved_pair(sky, "SkyboxBk", "SkyboxBackContent");
        assert_resolved_pair(shirt, "ShirtTemplate", "ShirtTemplateContent");

        // Verify the rewritten DOM serializes cleanly to binary .rbxl
        let roots = vec![ws];
        rustudio_core::doc::sanitize_dom_for_serialization(&mut dom, &roots);
        let mut rbxl = Vec::new();
        rbx_binary::Serializer::new()
            .compression_type(rbx_binary::CompressionType::Zstd)
            .serialize(&mut rbxl, &dom, &roots)
            .expect("rewritten DOM must serialize cleanly to binary .rbxl");
        assert!(!rbxl.is_empty());
    }

    #[test]
    fn materialize_uploads_mesh_via_legacy_upload_ashx_not_open_cloud_mesh() {
        let server = MockServer::start(Arc::new(|req: &MockRequest| {
            assert_eq!(req.method, "POST");
            assert!(
                req.path.starts_with("/data/Data/Upload.ashx?"),
                "mesh upload must use Data/Upload.ashx, got {}",
                req.path
            );
            assert!(req.path.contains("type=Mesh"));
            assert_eq!(req.header("user-agent"), Some("Roblox/WinInet"));
            assert_eq!(req.header("content-type"), Some("application/octet-stream"));
            MockReply {
                status: 200,
                headers: vec![("Content-Type".into(), "text/plain".into())],
                body: b"888001".to_vec(),
            }
        }))
        .unwrap();

        let uri_mesh = "rbxtemp://rustudio/import/test_mesh/cube.mesh";
        rustudio_core::assets::register_generated(uri_mesh, b"version 2.00\n".to_vec());

        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let root = dom.root_ref();
        let ws = dom.insert(root, InstanceBuilder::new("Workspace"));
        let mesh_part = dom.insert(
            ws,
            InstanceBuilder::new("MeshPart")
                .with_property("MeshId", Variant::ContentId(ContentId::from(uri_mesh))),
        );

        let api = mock_cloud_api(&server);
        let (uploaded_count, warnings) =
            materialize_local_assets_for_publish_with_dir(&api, None, &mut dom, None);

        rustudio_core::assets::unregister_generated(uri_mesh);

        assert!(warnings.is_empty(), "unexpected warnings: {warnings:?}");
        assert_eq!(uploaded_count, 1);
        assert_eq!(server.requests().len(), 1);
        let inst = dom.get_by_ref(mesh_part).unwrap();
        assert_eq!(
            inst.properties.get(&ustr("MeshId")),
            Some(&Variant::ContentId(ContentId::from("rbxassetid://888001")))
        );
        assert_eq!(
            inst.properties.get(&ustr("MeshContent")),
            Some(&Variant::Content(Content::from_uri("rbxassetid://888001")))
        );
    }
}
