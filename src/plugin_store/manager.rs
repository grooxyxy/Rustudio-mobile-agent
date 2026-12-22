//! The editor's plugin manager: the store, the runtime it feeds, the
//! folder watcher, and the Roblox jobs (sync, install, update, search,
//! Get, publish) on background threads.
//!
//! Startup (Studio's order, from its log): plugins already on disk are
//! handed to the runtime one per frame from the second frame on, so the
//! first frame never waits on them; when the session is signed in, one
//! background sync reads the account's plugin permissions, its installed
//! list and the plugins' details and versions (batches of 50), installs
//! what is missing, and runs auto-updates. Nothing else touches the
//! network unless the person asks.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::mpsc::{channel, Receiver, Sender};

use rustudio_account::plugins::{self as rp, Failure};
use rustudio_account::session::Session;

use super::permissions;
use super::runtime::{NoRuntime, PluginRuntime};
use super::watcher::{self, Watcher};
use super::{InstalledMeta, PluginKind, PluginSource, Store};
use rustudio_core::assets::SharedClient;

pub struct Synced {
    pub user_id: u64,
    pub rows: Vec<rp::CloudPlugin>,
    pub info: HashMap<u64, rp::PluginInfo>,
    pub details: HashMap<u64, rp::ItemDetails>,
    pub perms: Vec<rp::CloudPermission>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    Install,
    Update,
    Fetch,
    Repair,
}

pub enum Msg {
    Synced(Result<Box<Synced>, Failure>),
    Downloaded { meta: InstalledMeta, bytes: Vec<u8>, why: Why },
    Failed { id: String, what: &'static str, failure: Failure },
    Search { query: String, result: Result<rp::SearchPage, Failure> },
    Icon { asset_id: u64, png: Vec<u8> },
    Published { result: Result<u64, Failure>, overwrite: Option<u64>, name: String },
    CloudMetaSynced { user_id: u64, asset_ids: Vec<u64>, result: Result<(), Failure> },
    CloudMetaDeleted { user_id: u64, asset_id: u64, result: Result<(), Failure> },
    Note(String),
}

/// A line for Output.
pub struct Line {
    pub level: watcher::Level,
    pub text: String,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
struct BootGuard {
    loading_id: String,
    loading_name: String,
}

#[cfg(target_os = "android")]
fn plugin_mime_type(file_name: &str) -> &'static str {
    let lower = file_name.to_ascii_lowercase();
    if lower.ends_with(".lua") || lower.ends_with(".luau") {
        "text/plain"
    } else if lower.ends_with(".rbxmx") {
        "application/xml"
    } else {
        "application/octet-stream"
    }
}

/// Persists a user-survivable copy of a local plugin into
/// `Download/Rustudio/Plugins/` on Android (in the background so the UI never
/// stalls). On desktop this is a no-op unless explicit backup is invoked.
pub fn backup_plugin_bytes_async(file_name: String, bytes: Vec<u8>) {
    #[cfg(target_os = "android")]
    {
        let mime = plugin_mime_type(&file_name);
        let _ = std::thread::Builder::new()
            .name("plugin-backup".into())
            .spawn(move || {
                if let Err(e) = crate::android::crash_export::save_bytes_to_downloads(
                    "Download/Rustudio/Plugins/",
                    &file_name,
                    mime,
                    &bytes,
                ) {
                    log::warn!("plugin_store: background backup of {file_name} failed: {e}");
                }
            });
    }
    #[cfg(not(target_os = "android"))]
    {
        let _ = (file_name, bytes);
    }
}

fn anr_flag_paths(store_root: &std::path::Path) -> Vec<std::path::PathBuf> {
    #[allow(unused_mut)]
    let mut paths = vec![store_root.join("crashes").join("last_anr_flag.txt")];
    #[cfg(target_os = "android")]
    {
        let android_flag = crate::android::files_dir()
            .join("crashes")
            .join("last_anr_flag.txt");
        if !paths.contains(&android_flag) {
            paths.push(android_flag);
        }
    }
    paths
}

pub struct PluginManager {
    pub store: Store,
    pub runtime: Box<dyn PluginRuntime>,
    pub watcher: Option<Watcher>,
    pub tx: Sender<Msg>,
    rx: Receiver<Msg>,
    started: bool,
    check_repairs_on_tick: bool,
    startup: VecDeque<PluginSource>,
    pub synced: Option<Result<(), String>>,
    sync_requested_for: Option<u64>,
    /// Plugin ids with a job running (install / update / fetch).
    pub busy: HashSet<String>,
    /// Last failure per plugin id (shown on its card).
    pub errors: HashMap<String, String>,
    pub search: Option<(String, Result<rp::SearchPage, String>)>,
    pub searching: bool,
    pub icons: HashMap<u64, Vec<u8>>,
    icons_requested: HashSet<u64>,
    pub published: Vec<(String, Result<u64, String>)>,
    pub publishing: bool,
    /// Signed in (as of the last tick).
    pub signed_in: bool,
    last_user_check: Option<std::time::Instant>,
    pub lines: Vec<Line>,
    pub ui: super::ui::ManageUi,
    /// True when the prior session froze/ANR'd so auto-loading plugins is paused.
    pub safe_mode: bool,
    /// Display name of the plugin whose load was interrupted on the prior launch.
    pub safe_mode_suspect: Option<String>,
    boot_guard_frames: u8,
    boot_guard_active: bool,
}

impl Default for PluginManager {
    fn default() -> Self {
        PluginManager::new(Store::open_default(), Box::new(NoRuntime::default()))
    }
}

/// The session for a background job (a copy that doesn't hold the
/// account's lock) and the account id.
pub fn session_of(client: &SharedClient) -> Option<(Session, u64)> {
    let g = client.lock().ok()?;
    let c = g.as_ref()?;
    Some((c.session.downloader(), c.user_id()))
}

impl PluginManager {
    pub fn new(mut store: Store, runtime: Box<dyn PluginRuntime>) -> PluginManager {
        permissions::init(store.installed_dir().join("PluginPermissions.json"));
        let safe_mode = false;
        let mut safe_mode_suspect = None;
        let mut startup_lines = Vec::new();

        let guard_path = store.root.join("plugin_boot_guard.json");
        if guard_path.exists() {
            let parsed = std::fs::read(&guard_path)
                .ok()
                .and_then(|b| serde_json::from_slice::<BootGuard>(&b).ok());
            let _ = std::fs::remove_file(&guard_path);
            if let Some(guard) = parsed {
                // Disable ONLY the suspect plugin; NEVER delete the plugin file.
                let _ = store.set_enabled(&guard.loading_id, false);
                safe_mode_suspect = Some(guard.loading_name.clone());
                startup_lines.push(Line {
                    level: watcher::Level::Info,
                    text: format!(
                        "Plugin Safe Mode: disabled '{}' ({}) after interrupted load (file preserved).",
                        guard.loading_name, guard.loading_id
                    ),
                });
            }
        }

        // Consume any Android ANR exit flag without disabling all plugins.
        // Actual plugin-induced crashes/ANRs during load are already isolated to the
        // single offending plugin by `plugin_boot_guard.json` above.
        for flag_path in anr_flag_paths(&store.root) {
            if flag_path.exists() {
                let _ = std::fs::remove_file(&flag_path);
                startup_lines.push(Line {
                    level: watcher::Level::Info,
                    text: "Previous session exited with an ANR; crash log saved and plugins preserved.".into(),
                });
            }
        }

        let (tx, rx) = channel();
        PluginManager {
            store,
            runtime,
            watcher: None,
            tx,
            rx,
            started: false,
            check_repairs_on_tick: true,
            startup: VecDeque::new(),
            synced: None,
            sync_requested_for: None,
            busy: HashSet::new(),
            errors: HashMap::new(),
            search: None,
            searching: false,
            icons: HashMap::new(),
            icons_requested: HashSet::new(),
            published: Vec::new(),
            publishing: false,
            signed_in: false,
            last_user_check: None,
            lines: startup_lines,
            ui: Default::default(),
            safe_mode,
            safe_mode_suspect,
            boot_guard_frames: 0,
            boot_guard_active: false,
        }
    }

    fn boot_guard_path(&self) -> std::path::PathBuf {
        self.store.root.join("plugin_boot_guard.json")
    }

    fn arm_boot_guard(&mut self, p: &PluginSource) {
        let guard = BootGuard {
            loading_id: p.id.clone(),
            loading_name: p.name.clone(),
        };
        if let Ok(bytes) = serde_json::to_vec(&guard) {
            let _ = std::fs::write(self.boot_guard_path(), &bytes);
        }
        self.boot_guard_active = true;
        self.boot_guard_frames = 0;
    }

    fn clear_boot_guard(&mut self) {
        let _ = std::fs::remove_file(self.boot_guard_path());
        self.boot_guard_active = false;
        self.boot_guard_frames = 0;
    }

    /// Exits Plugin Safe Mode and queues all enabled plugins for loading.
    pub fn exit_safe_mode_and_load_all(&mut self) {
        self.safe_mode = false;
        self.safe_mode_suspect = None;
        self.queue_startup();
    }

    fn info(&mut self, t: impl Into<String>) {
        self.lines.push(Line { level: watcher::Level::Info, text: t.into() });
    }
    fn error(&mut self, t: impl Into<String>) {
        self.lines.push(Line { level: watcher::Level::Error, text: t.into() });
    }

    /// Plugins load in this process (the runtime's switch).
    pub fn loading_on(&self) -> bool {
        // RUSTUDIO_NO_INSTALLED_PLUGINS=1 (checks): the account's installed
        // plugins and the Plugins folder stay out; --plugin / --plugins-dir
        // still load, the session still serves assets.
        self.runtime.enabled() && std::env::var_os("RUSTUDIO_NO_INSTALLED_PLUGINS").is_none_or(|v| v.is_empty() || v == "0")
    }

    /// Queues every enabled plugin on disk for loading (start, place open).
    pub fn queue_startup(&mut self) {
        if !self.loading_on() || self.safe_mode {
            return;
        }
        self.startup = self.store.enabled().into_iter().collect();
    }

    /// Queues any enabled, present plugin that is neither loaded in the runtime
    /// nor already queued in `self.startup`.
    pub fn queue_unloaded_enabled(&mut self) {
        if !self.loading_on() || self.safe_mode {
            return;
        }
        let loaded: HashSet<String> = self.runtime.loaded().into_iter().collect();
        let queued: HashSet<String> = self.startup.iter().map(|p| p.id.clone()).collect();
        for p in self.store.enabled() {
            if !loaded.contains(&p.id) && !queued.contains(&p.id) {
                self.startup.push_back(p);
            }
        }
    }

    /// Asset ids of enabled installed plugins whose local `.rbxm` payload is
    /// missing or damaged and not already being downloaded or failed.
    pub fn missing_enabled_asset_ids(&self) -> Vec<u64> {
        self.store
            .list()
            .into_iter()
            .filter(|p| {
                p.kind == PluginKind::Installed
                    && p.enabled
                    && !p.present
                    && !self.busy.contains(&p.id)
                    && !self.errors.contains_key(&p.id)
            })
            .filter_map(|p| p.asset_id)
            .collect()
    }

    /// Queues background re-downloads for any enabled installed plugins whose
    /// local `.rbxm` payload is missing or corrupted. Returns how many were
    /// queued.
    pub fn queue_missing_repairs(&mut self, client: Option<SharedClient>) -> usize {
        if client.is_none() || !self.loading_on() {
            return 0;
        }
        let ids = self.missing_enabled_asset_ids();
        if ids.is_empty() {
            return 0;
        }
        let count = ids.len();
        self.info(format!("Plugins: repairing/downloading {count} missing installed plugin(s)"));
        self.fetch_all(client, ids);
        count
    }

    /// A place was opened: plugins run again in the new place (Studio
    /// unloads them with the old DataModel and loads them for the new one).
    pub fn on_place_opened(&mut self) {
        self.check_repairs_on_tick = true;
        if self.runtime.follows_documents() {
            self.queue_unloaded_enabled();
            return;
        }
        for id in self.runtime.loaded() {
            self.runtime.unload(&id);
        }
        self.queue_startup();
    }

    /// Switches to another account's installed plugins (sign in / out).
    fn switch_user(&mut self, user_id: u64) {
        if user_id == self.store.user_id {
            return;
        }
        // RUSTUDIO_PLUGIN_USER names the account whose installed plugins
        // load: signing in doesn't swap them for the session's.
        if std::env::var("RUSTUDIO_PLUGIN_USER").ok().and_then(|v| v.parse::<u64>().ok()).is_some() {
            return;
        }
        for p in self.store.list().into_iter().filter(|p| p.kind == PluginKind::Installed) {
            if self.runtime.loaded().contains(&p.id) {
                self.runtime.unload(&p.id);
            }
        }
        self.startup.retain(|p| p.kind != PluginKind::Installed);
        self.store = Store::open(self.store.root.clone(), self.store.plugins_dir.clone(), user_id);
        permissions::init(self.store.installed_dir().join("PluginPermissions.json"));
        self.synced = None;
        self.check_repairs_on_tick = true;
        if self.loading_on() && !self.safe_mode {
            for p in self.store.enabled().into_iter().filter(|p| p.kind == PluginKind::Installed) {
                self.startup.push_back(p);
            }
            if user_id != 0 {
                let loaded = self.runtime.loaded();
                for p in self.store.enabled().into_iter().filter(|p| p.kind == PluginKind::Local && loaded.contains(&p.id)) {
                    match self.runtime.reload(&p) {
                        Ok(()) => {
                            self.errors.remove(&p.id);
                        }
                        Err(e) => {
                            self.errors.insert(p.id.clone(), e.clone());
                            self.error(format!("Plugin {} failed to reload: {e}", p.id));
                        }
                    }
                }
            }
        }
    }

    /// Once a frame.
    pub fn tick(&mut self, client: Option<SharedClient>, frame_no: u64, can_execute_plugins: bool) {
        if !self.started && self.loading_on() && can_execute_plugins {
            self.started = true;
            self.queue_startup();
            self.watcher = Some(Watcher::new(&self.store.plugins_dir));
        }
        let mut armed_this_tick = false;
        if frame_no >= 2 && can_execute_plugins {
            if let Some(p) = self.startup.pop_front() {
                if !self.runtime.loaded().contains(&p.id) {
                    if p.kind == PluginKind::Installed && !super::is_valid_model_file(&p.path) {
                        let _ = std::fs::remove_file(&p.path);
                        self.info(format!("Plugin {} payload was damaged; queuing repair", p.name));
                        if let Some(aid) = p.asset_id {
                            if client.is_some() {
                                self.repair(client.clone(), aid);
                            } else {
                                self.errors.insert(p.id.clone(), "Plugin file damaged — sign in and click Repair.".into());
                            }
                        }
                    } else {
                        self.arm_boot_guard(&p);
                        armed_this_tick = true;
                        match self.runtime.load(&p) {
                            Ok(()) => {
                                self.errors.remove(&p.id);
                            }
                            Err(e) => {
                                self.errors.insert(p.id.clone(), e.clone());
                                self.error(format!("Plugin {} failed to load: {e}", p.id));
                            }
                        }
                    }
                }
            }
        }
        if self.boot_guard_active && !armed_this_tick && can_execute_plugins {
            self.boot_guard_frames = self.boot_guard_frames.saturating_add(1);
            if self.boot_guard_frames >= 5 {
                self.clear_boot_guard();
            }
        }
        let reload_on_change = watcher::reload_on_change_setting();
        if reload_on_change {
        if let Some(w) = self.watcher.as_mut() {
            let changes = w.tick();
            if !changes.is_empty() {
                let lines = watcher::apply(&self.store, self.runtime.as_mut(), &changes, reload_on_change);
                for (level, text) in lines {
                    self.lines.push(Line { level, text });
                }
            }
        }
        }
        // The account: check who is signed in about once a second.
        let check = self.last_user_check.is_none_or(|t| t.elapsed().as_millis() > 1000);
        if check {
            self.last_user_check = Some(std::time::Instant::now());
            // Account workers can be using the session during a network request.
            // Keep the last sign-in state until the next tick if the lock is busy.
            let who = match client.as_ref() {
                None => Some(None),
                Some(client) => client.try_lock().ok().map(|g| g.as_ref().map(|c| c.user_id())),
            };
            if let Some(current) = who {
                self.signed_in = current.is_some();
            }
            if let Some(Some(uid)) = who {
                self.switch_user(uid);
                if self.sync_requested_for != Some(uid) && self.loading_on() {
                    self.sync_requested_for = Some(uid);
                    if let Some(c) = client.clone() {
                        self.sync(c);
                    }
                }
            }
        }
        if self.signed_in && self.check_repairs_on_tick && self.loading_on() {
            self.check_repairs_on_tick = false;
            self.queue_missing_repairs(client.clone());
        }
        while let Ok(m) = self.rx.try_recv() {
            self.handle(m, client.clone());
        }
    }

    fn spawn(&self, f: impl FnOnce(Sender<Msg>) + Send + 'static) {
        let tx = self.tx.clone();
        std::thread::Builder::new().name("plugins".into()).spawn(move || f(tx)).ok();
    }

    /// Reads the account's plugins from Roblox (background).
    pub fn sync(&mut self, client: SharedClient) {
        self.synced = None;
        self.spawn(move |tx| {
            let r = (|| {
                let (s, user_id) = session_of(&client).ok_or(Failure::SignedOut)?;
                let perms = rp::permissions(&s).unwrap_or_default();
                let rows = rp::installed(&s)?;
                let ids: Vec<u64> = rows.iter().map(|r| r.plugin_asset_id).collect();
                let details = rp::item_details(&s, &ids).unwrap_or_default();
                let info = rp::plugin_info(&s, &ids).unwrap_or_default();
                Ok(Box::new(Synced { user_id, rows, info, details, perms }))
            })();
            let _ = tx.send(Msg::Synced(r));
        });
    }

    /// Downloads and installs a plugin (Find Plugins > Install, `--install-plugin`):
    /// takes a free one into the inventory first when the account doesn't
    /// own it.
    pub fn install(&mut self, client: Option<SharedClient>, asset_id: u64) {
        let id = super::cloud_id(asset_id);
        let Some(client) = client else {
            self.errors.insert(id, Failure::SignedOut.describe());
            return;
        };
        if !self.busy.insert(id.clone()) {
            return;
        }
        self.errors.remove(&id);
        self.spawn(move |tx| {
            let r = (|| {
                let (s, uid) = session_of(&client).ok_or(Failure::SignedOut)?;
                fetch_for_install(&s, uid, asset_id, true)
            })();
            let _ = tx.send(match r {
                Ok((meta, bytes)) => Msg::Downloaded { meta, bytes, why: Why::Install },
                Err(failure) => Msg::Failed { id, what: "install", failure },
            });
        });
    }

    /// Updates an installed plugin to its newest version (Update button).
    pub fn update(&mut self, client: Option<SharedClient>, asset_id: u64) {
        self.download_current(client, asset_id, Why::Update);
    }

    /// Re-downloads and repairs an installed plugin (Reinstall / Repair button
    /// or automatic recovery after a damaged/missing `.rbxm` payload).
    pub fn repair(&mut self, client: Option<SharedClient>, asset_id: u64) {
        let id = super::cloud_id(asset_id);
        if self.runtime.loaded().contains(&id) {
            self.runtime.unload(&id);
        }
        self.errors.remove(&id);
        self.download_current(client, asset_id, Why::Repair);
    }

    fn download_current(&mut self, client: Option<SharedClient>, asset_id: u64, why: Why) {
        let id = super::cloud_id(asset_id);
        let Some(client) = client else {
            self.errors.insert(id, Failure::SignedOut.describe());
            return;
        };
        if !self.busy.insert(id.clone()) {
            return;
        }
        self.errors.remove(&id);
        let known = self.store.meta.plugin_metadata.iter().find(|m| m.plugin_asset_id == asset_id).cloned();
        self.spawn(move |tx| {
            let r = (|| {
                let (s, _) = session_of(&client).ok_or(Failure::SignedOut)?;
                let mut meta = known.unwrap_or(InstalledMeta { plugin_asset_id: asset_id, enabled: true, ..Default::default() });
                // Fetch: the version the account installed; Update / Repair: the newest.
                let want = if why == Why::Fetch && meta.asset_version_id != 0 {
                    meta.asset_version_id
                } else {
                    let info = rp::plugin_info(&s, &[asset_id])?;
                    let i = info.get(&asset_id).ok_or(Failure::NotFound)?;
                    meta.latest_version = i.version_id;
                    meta.updated = i.updated.clone();
                    if meta.plugin_name.is_empty() && !i.name.is_empty() {
                        meta.plugin_name = i.name.clone();
                    }
                    i.version_id
                };
                // The newest version comes by asset id (asset delivery's
                // assetVersionId route refuses some current versions with 429).
                let bytes = match rp::download(&s, asset_id, if why == Why::Fetch { Some(want) } else { None }) {
                    Ok(b) => b,
                    Err(_) if why == Why::Fetch => {
                        if let Ok(info) = rp::plugin_info(&s, &[asset_id]) {
                            if let Some(i) = info.get(&asset_id) {
                                meta.latest_version = i.version_id;
                                meta.asset_version_id = i.version_id;
                                meta.updated = i.updated.clone();
                            }
                        }
                        rp::download(&s, asset_id, None)?
                    }
                    Err(e) => return Err(e),
                };
                if meta.asset_version_id == 0 || why != Why::Fetch {
                    meta.asset_version_id = if want != 0 { want } else if meta.latest_version != 0 { meta.latest_version } else { 1 };
                }
                Ok((meta, bytes))
            })();
            let what = match why {
                Why::Update => "update",
                Why::Repair => "repair",
                _ => "download",
            };
            let _ = tx.send(match r {
                Ok((meta, bytes)) => Msg::Downloaded { meta, bytes, why },
                Err(failure) => Msg::Failed { id, what, failure },
            });
        });
    }

    /// Downloads the account's installed plugins that aren't on disk yet,
    /// one after another on one thread (as Studio does; a burst of parallel
    /// requests gets HTTP 429 from asset delivery).
    pub fn fetch_all(&mut self, client: Option<SharedClient>, ids: Vec<u64>) {
        let Some(client) = client else { return };
        let metas: Vec<InstalledMeta> = ids
            .iter()
            .filter(|a| self.busy.insert(super::cloud_id(**a)))
            .map(|a| self.store.meta.plugin_metadata.iter().find(|m| m.plugin_asset_id == *a).cloned().unwrap_or(InstalledMeta { plugin_asset_id: *a, enabled: true, ..Default::default() }))
            .collect();
        if metas.is_empty() {
            return;
        }
        self.spawn(move |tx| {
            for mut meta in metas {
                let id = super::cloud_id(meta.plugin_asset_id);
                let r = session_of(&client).ok_or(Failure::SignedOut).and_then(|(s, _)| {
                    if meta.asset_version_id == 0 && meta.latest_version == 0 {
                        if let Ok(info) = rp::plugin_info(&s, &[meta.plugin_asset_id]) {
                            if let Some(i) = info.get(&meta.plugin_asset_id) {
                                meta.latest_version = i.version_id;
                                if meta.updated.is_empty() {
                                    meta.updated = i.updated.clone();
                                }
                                if meta.plugin_name.is_empty() && !i.name.is_empty() {
                                    meta.plugin_name = i.name.clone();
                                }
                            }
                        }
                    }
                    let want = meta.asset_version_id;
                    // The account's version; by asset id when that is the newest.
                    let by_id = want == 0 || meta.latest_version == want;
                    let bytes = match rp::download(&s, meta.plugin_asset_id, if by_id { None } else { Some(want) }) {
                        Ok(b) => b,
                        Err(_) if !by_id => {
                            if let Ok(info) = rp::plugin_info(&s, &[meta.plugin_asset_id]) {
                                if let Some(i) = info.get(&meta.plugin_asset_id) {
                                    meta.latest_version = i.version_id;
                                    meta.asset_version_id = i.version_id;
                                    meta.updated = i.updated.clone();
                                }
                            }
                            rp::download(&s, meta.plugin_asset_id, None)?
                        }
                        Err(e) => return Err(e),
                    };
                    if meta.asset_version_id == 0 {
                        meta.asset_version_id = if meta.latest_version != 0 { meta.latest_version } else { 1 };
                    }
                    Ok(bytes)
                });
                let _ = tx.send(match r {
                    Ok(bytes) => Msg::Downloaded { meta, bytes, why: Why::Fetch },
                    Err(failure) => Msg::Failed { id, what: "download", failure },
                });
            }
        });
    }

    /// Updates every installed plugin that has one (Update All).
    pub fn update_all(&mut self, client: Option<SharedClient>) {
        let ids: Vec<u64> = self.store.list().iter().filter(|p| p.has_update()).filter_map(|p| p.asset_id).collect();
        for a in ids {
            self.update(client.clone(), a);
        }
    }

    /// Turns a plugin on or off, live: loads or unloads it now.
    pub fn set_enabled(&mut self, client: Option<SharedClient>, id: &str, on: bool) {
        match self.store.set_enabled(id, on) {
            Ok(p) => {
                let loaded = self.runtime.loaded().contains(&p.id);
                if on && !loaded && self.loading_on() {
                    if p.present {
                        match self.runtime.load(&p) {
                            Ok(()) => {
                                self.errors.remove(&p.id);
                            }
                            Err(e) => {
                                self.errors.insert(p.id.clone(), e.clone());
                                self.error(format!("Plugin {} failed to load: {e}", p.id));
                            }
                        }
                    } else if let Some(a) = p.asset_id {
                        self.download_current(client.clone(), a, Why::Fetch);
                    }
                } else if !on && loaded {
                    self.runtime.unload(&p.id);
                    self.errors.remove(&p.id);
                }
                if let Some(a) = p.asset_id {
                    if let Some(row) = self.store.cloud_row(a) {
                        self.push_cloud_row(client, row, false);
                    }
                }
            }
            Err(e) => self.error(e),
        }
    }

    fn push_cloud_row(&self, client: Option<SharedClient>, row: rp::CloudPlugin, create: bool) {
        let Some(client) = client else { return };
        let expected_user = self.store.user_id;
        if expected_user == 0 {
            return;
        }
        let asset_id = row.plugin_asset_id;
        self.spawn(move |tx| {
            let Some((s, user_id)) = session_of(&client) else { return };
            if user_id != expected_user {
                return;
            }
            let result = if create {
                rp::create_metadata(&s, &row)
            } else {
                rp::upsert_metadata(&s, &row)
            };
            let _ = tx.send(Msg::CloudMetaSynced {
                user_id,
                asset_ids: vec![asset_id],
                result,
            });
        });
    }

    fn delete_cloud_row(&self, client: Option<SharedClient>, asset_id: u64) {
        let Some(client) = client else { return };
        let expected_user = self.store.user_id;
        if expected_user == 0 {
            return;
        }
        self.spawn(move |tx| {
            let Some((s, user_id)) = session_of(&client) else { return };
            if user_id != expected_user {
                return;
            }
            let result = rp::delete_metadata(&s, asset_id);
            let _ = tx.send(Msg::CloudMetaDeleted {
                user_id,
                asset_id,
                result,
            });
        });
    }

    /// Removes an installed plugin and deletes its cloud metadata row if signed in.
    pub fn remove_with_sync(&mut self, client: Option<SharedClient>, asset_id: u64) {
        self.remove(asset_id);
        self.delete_cloud_row(client, asset_id);
    }

    /// Removes an installed plugin (… > Remove).
    pub fn remove(&mut self, asset_id: u64) {
        let id = super::cloud_id(asset_id);
        if self.runtime.loaded().contains(&id) {
            self.runtime.unload(&id);
        }
        match self.store.uninstall(asset_id) {
            Ok(()) => {
                if let Ok(mut g) = permissions::global().lock() {
                    g.forget(&id);
                }
                self.info(format!("Removed plugin {id}"));
            }
            Err(e) => self.error(e),
        }
    }

    /// Reloads a plugin from disk (unloads and runs it again).
    pub fn reload(&mut self, id: &str) {
        let Some(p) = self.store.resolve(id) else {
            self.error(format!("Plugin {id} not found"));
            return;
        };
        if !self.loading_on() {
            return;
        }
        if !p.present {
            let msg = format!("Plugin {} file is missing or damaged — click Repair to re-download.", p.name);
            self.errors.insert(p.id.clone(), msg.clone());
            self.error(msg);
            return;
        }
        if p.kind == PluginKind::Installed && super::verify_model_file(&p.path).is_err() {
            let _ = std::fs::remove_file(&p.path);
            let msg = format!("Plugin {} payload is corrupted — click Repair to re-download.", p.name);
            self.errors.insert(p.id.clone(), msg.clone());
            self.error(msg);
            return;
        }
        let r = if self.runtime.loaded().contains(&p.id) {
            self.runtime.reload(&p)
        } else {
            self.runtime.load(&p)
        };
        match r {
            Ok(()) => {
                self.errors.remove(&p.id);
                self.info(format!("Reloaded plugin {}", p.name));
            }
            Err(e) => {
                self.errors.insert(p.id.clone(), e.clone());
                self.error(format!("Plugin {} failed to reload: {e}", p.id));
            }
        }
    }

    /// Removes a plugin by store id: uninstalls an installed plugin or deletes
    /// a local plugin file, unloading it and clearing permissions.
    pub fn remove_by_id(&mut self, id: &str) {
        let Some(p) = self.store.resolve(id) else {
            self.error(format!("Plugin {id} not found"));
            return;
        };
        match (p.kind, p.asset_id) {
            (PluginKind::Installed, Some(aid)) => self.remove(aid),
            (PluginKind::Local, _) => {
                if self.runtime.loaded().contains(&p.id) {
                    self.runtime.unload(&p.id);
                }
                match self.store.remove_local(&p.id) {
                    Ok(()) => {
                        if let Ok(mut g) = permissions::global().lock() {
                            g.forget(&p.id);
                        }
                        if let Some(w) = self.watcher.as_mut() {
                            let _ = w.poll();
                            let _ = w.poll();
                        }
                        self.info(format!("Deleted local plugin {}", p.name));
                    }
                    Err(e) => self.error(e),
                }
            }
            _ => self.error(format!("Cannot remove plugin {}", p.id)),
        }
    }

    pub fn search(&mut self, client: Option<SharedClient>, query: String) {
        let Some(client) = client else {
            self.search = Some((query, Err(Failure::SignedOut.describe())));
            return;
        };
        self.searching = true;
        self.spawn(move |tx| {
            let result = session_of(&client).ok_or(Failure::SignedOut).and_then(|(s, _)| rp::search(&s, &query, None));
            let _ = tx.send(Msg::Search { query, result });
        });
    }

    /// Plugin icons (Manage Plugins cards), once per plugin.
    pub fn want_icons(&mut self, client: Option<SharedClient>, ids: &[u64]) {
        let Some(client) = client else { return };
        let ids: Vec<u64> = ids.iter().copied().filter(|i| self.icons_requested.insert(*i)).collect();
        if ids.is_empty() {
            return;
        }
        self.spawn(move |tx| {
            let Some((s, _)) = session_of(&client) else { return };
            for chunk in ids.chunks(50) {
                let list = chunk.iter().map(u64::to_string).collect::<Vec<_>>().join(",");
                let url = format!("https://thumbnails.roblox.com/v1/assets?assetIds={list}&returnPolicy=PlaceHolder&size=150x150&format=Png&isCircular=false");
                let Ok((200, t)) = s.get(&url) else { continue };
                let Ok(v) = serde_json::from_str::<serde_json::Value>(&t) else { continue };
                for e in v.get("data").and_then(|d| d.as_array()).into_iter().flatten() {
                    let (Some(id), Some(u)) = (e.get("targetId").and_then(|x| x.as_u64()), e.get("imageUrl").and_then(|x| x.as_str())) else { continue };
                    if let Ok((200, png)) = s.fetch_bytes(u, false) {
                        let _ = tx.send(Msg::Icon { asset_id: id, png });
                    }
                }
            }
        });
    }

    /// Publish as Plugin (background): uploads `rbxm` as a new plugin or a
    /// new version of `req.overwrite`.
    pub fn publish(&mut self, client: Option<SharedClient>, req: rp::PublishRequest, rbxm: Vec<u8>) {
        let Some(client) = client else {
            self.published.push((req.name, Err(Failure::SignedOut.describe())));
            return;
        };
        self.publishing = true;
        self.spawn(move |tx| {
            let result = session_of(&client).ok_or(Failure::SignedOut).and_then(|(s, _)| rp::publish(&s, &req, &rbxm));
            let _ = tx.send(Msg::Published { result, overwrite: req.overwrite, name: req.name });
        });
    }

    fn handle(&mut self, m: Msg, client: Option<SharedClient>) {
        match m {
            Msg::Synced(Ok(s)) => {
                if s.user_id != self.store.user_id {
                    return;
                }
                self.store.merge_cloud(&s.rows);
                self.store.merge_details(&s.info, &s.details);
                self.store.repair_disk_state();
                let _ = self.store.save();
                if let Ok(mut g) = permissions::global().lock() {
                    g.merge_cloud(&s.perms);
                }
                self.synced = Some(Ok(()));
                // Ensure any enabled plugins already present on disk load dynamically.
                self.queue_unloaded_enabled();
                // Missing/damaged enabled plugins download; auto-update ones update.
                let list = self.store.list();
                let fetch: Vec<u64> = list.iter().filter(|p| p.kind == PluginKind::Installed && p.enabled && !p.present).filter_map(|p| p.asset_id).collect();
                let auto: Vec<u64> = list.iter().filter(|p| p.auto_update && p.present && p.has_update()).filter_map(|p| p.asset_id).collect();
                if !fetch.is_empty() {
                    self.info(format!("Plugins: downloading {} installed plugin(s)", fetch.len()));
                }
                self.fetch_all(client.clone(), fetch);
                if !auto.is_empty() {
                    self.info(format!("Plugins: auto-updating {} plugin(s)", auto.len()));
                }
                for a in auto {
                    self.update(client.clone(), a);
                }
            }
            Msg::Synced(Err(f)) => {
                let d = f.describe();
                self.synced = Some(Err(d.clone()));
                self.error(format!("Plugins: couldn't read your installed plugins: {d}"));
            }
            Msg::Downloaded { meta, bytes, why } => {
                let id = super::cloud_id(meta.plugin_asset_id);
                self.busy.remove(&id);
                let was_loaded = self.runtime.loaded().contains(&id);
                match self.store.install_bytes(meta, &bytes) {
                    Ok(mut p) => {
                        self.errors.remove(&id);
                        self.startup.retain(|q| q.id != id);
                        if matches!(why, Why::Install) && !p.enabled && !p.moderated {
                            if let Ok(enabled_p) = self.store.set_enabled(&id, true) {
                                p = enabled_p;
                            }
                        }
                        match why {
                            Why::Install => self.info(format!("Installed plugin {} ({id})", p.name)),
                            Why::Update => self.info(format!("Updated plugin {} ({id})", p.name)),
                            Why::Repair => self.info(format!("Repaired plugin {} ({id})", p.name)),
                            Why::Fetch => {}
                        }
                        if p.enabled && self.loading_on() && !self.safe_mode {
                            self.arm_boot_guard(&p);
                            let r = if was_loaded { self.runtime.reload(&p) } else { self.runtime.load(&p) };
                            if let Err(e) = r {
                                self.errors.insert(id.clone(), e.clone());
                                self.error(format!("Plugin {id} failed to load: {e}"));
                            }
                        }
                    }
                    Err(e) => {
                        self.errors.insert(id.clone(), e.clone());
                        self.error(format!("Plugin {id}: {e}"));
                    }
                }
            }
            Msg::Failed { id, what, failure } => {
                self.busy.remove(&id);
                let d = failure.describe();
                self.error(format!("Plugin {id} {what} failed: {d}"));
                self.errors.insert(id, d);
            }
            Msg::Search { query, result } => {
                self.searching = false;
                self.search = Some((query, result.map_err(|f| f.describe())));
            }
            Msg::Icon { asset_id, png } => {
                self.icons.insert(asset_id, png);
            }
            Msg::Published { result, overwrite, name } => {
                self.publishing = false;
                match &result {
                    Ok(id) if overwrite.is_some() => self.info(format!("Published a new version of plugin {name} ({id})")),
                    Ok(id) => self.info(format!("Published plugin {name} as asset {id}")),
                    Err(f) => self.error(format!("Publish as Plugin failed: {}", f.describe())),
                }
                self.published.push((name, result.map_err(|f| f.describe())));
            }
            Msg::CloudMetaSynced { user_id, asset_ids, result } => {
                if user_id == self.store.user_id {
                    match result {
                        Ok(()) => {
                            for a in asset_ids {
                                self.store.mark_cloud_synced(a);
                            }
                        }
                        Err(e) => {
                            self.error(format!("Cloud plugin sync failed: {e:?}"));
                        }
                    }
                }
            }
            Msg::CloudMetaDeleted { user_id, asset_id, result } => {
                if user_id == self.store.user_id {
                    if let Err(e) = result {
                        self.error(format!("Cloud plugin delete ({asset_id}) failed: {e:?}"));
                    }
                }
            }
            Msg::Note(t) => self.info(t),
        }
    }

    /// Writes a model as a local plugin file and loads it now (Save as
    /// Local Plugin).
    pub fn save_local(&mut self, path: &std::path::Path, bytes: &[u8]) -> Result<PluginSource, String> {
        super::atomic_write(path, bytes).map_err(|e| format!("{}: {e}", path.display()))?;
        if let Some(fname) = path.file_name().and_then(|n| n.to_str()) {
            backup_plugin_bytes_async(fname.to_string(), bytes.to_vec());
        }
        let id = super::local_id(&self.store.plugins_dir, path);
        let p = self.store.get(&id).ok_or_else(|| format!("{} is not in the Plugins folder", path.display()))?;
        // The watcher would see it as new: tell it it's known.
        if let Some(w) = self.watcher.as_mut() {
            let _ = w.poll();
            let _ = w.poll();
        }
        if p.enabled && self.loading_on() {
            let r = if self.runtime.loaded().contains(&p.id) { self.runtime.reload(&p) } else { self.runtime.load(&p) };
            r.map_err(|e| format!("saved, but it failed to load: {e}"))?;
        }
        self.info(format!("Saved local plugin {} ({})", p.name, path.display()));
        Ok(p)
    }

    /// Imports a local plugin file (`.rbxm`, `.rbxmx`, `.lua`, or `.luau`) into
    /// the local Plugins folder, ensures it is enabled, and loads/reloads it
    /// immediately. Returns `(plugin, updated)`.
    pub fn import_local_file(&mut self, src_path: &std::path::Path) -> Result<(PluginSource, bool), String> {
        let raw_ext = src_path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let bytes = std::fs::read(src_path).map_err(|e| format!("{}: {e}", src_path.display()))?;
        let mut head = bytes.as_slice();
        if let Some(rest) = head.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
            head = rest;
        }
        while let Some((&b, rest)) = head.split_first() {
            if b.is_ascii_whitespace() {
                head = rest;
            } else {
                break;
            }
        }
        let target_ext = match raw_ext.as_str() {
            "rbxm" => "rbxm",
            "rbxmx" => "rbxmx",
            "lua" | "luau" => "lua",
            "" | "bin" | "xml" | "txt" | "dat" => {
                if head.starts_with(b"<roblox!") {
                    "rbxm"
                } else if head.starts_with(b"<roblox") || head.starts_with(b"<?xml") || head.starts_with(b"<!--") {
                    "rbxmx"
                } else {
                    return Err(format!(
                        "Unsupported plugin file type '.{raw_ext}' (expected .rbxm, .rbxmx, .lua, or .luau)"
                    ));
                }
            }
            _ => {
                return Err(format!(
                    "Unsupported plugin file type '.{raw_ext}' (expected .rbxm, .rbxmx, .lua, or .luau)"
                ));
            }
        };
        if matches!(target_ext, "rbxm" | "rbxmx") {
            super::check_model_bytes(&bytes)?;
        }
        self.store.ensure_plugins_dir().map_err(|e| format!("Plugins folder: {e}"))?;
        let stem = src_path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| "Plugin".to_string());
        let dest = self.store.local_save_path(&stem, target_ext);
        let updated = dest.exists();
        super::atomic_write(&dest, &bytes).map_err(|e| format!("{}: {e}", dest.display()))?;
        if let Some(fname) = dest.file_name().and_then(|n| n.to_str()) {
            backup_plugin_bytes_async(fname.to_string(), bytes);
        }
        let id = super::local_id(&self.store.plugins_dir, &dest);
        if self.store.meta.local.remove(&id).is_some() {
            let _ = self.store.save();
        }
        let p = self
            .store
            .get(&id)
            .ok_or_else(|| format!("{} is not in the Plugins folder", dest.display()))?;
        if let Some(w) = self.watcher.as_mut() {
            let _ = w.poll();
            let _ = w.poll();
        }
        if p.enabled && self.loading_on() {
            let r = if self.runtime.loaded().contains(&p.id) {
                self.runtime.reload(&p)
            } else {
                self.runtime.load(&p)
            };
            r.map_err(|e| format!("imported, but it failed to load: {e}"))?;
        }
        let verb = if updated { "Updated" } else { "Imported" };
        self.info(format!("{verb} local plugin {} ({})", p.name, dest.display()));
        Ok((p, updated))
    }

    /// Backs up all local plugins to `Download/Rustudio/Plugins/` on Android
    /// (or `<root>/PluginBackups/` on desktop) and returns a status summary.
    pub fn backup_all_local_plugins(&mut self) -> String {
        let local_files = super::scan_local(&self.store.plugins_dir);
        if local_files.is_empty() {
            return "No local plugins found to back up.".into();
        }
        let mut ok_count = 0usize;
        let mut err_count = 0usize;
        let mut last_err = String::new();

        #[cfg(target_os = "android")]
        {
            for path in local_files {
                let Some(fname) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                match std::fs::read(&path) {
                    Ok(bytes) => {
                        let mime = plugin_mime_type(fname);
                        match crate::android::crash_export::save_bytes_to_downloads(
                            "Download/Rustudio/Plugins/",
                            fname,
                            mime,
                            &bytes,
                        ) {
                            Ok(_) => ok_count += 1,
                            Err(e) => {
                                err_count += 1;
                                last_err = e;
                            }
                        }
                    }
                    Err(e) => {
                        err_count += 1;
                        last_err = e.to_string();
                    }
                }
            }
            let msg = if err_count == 0 {
                format!("Backed up {ok_count} local plugin(s) to Download/Rustudio/Plugins/.")
            } else {
                format!("Backed up {ok_count} plugin(s), {err_count} failed ({last_err}).")
            };
            self.info(msg.clone());
            msg
        }

        #[cfg(not(target_os = "android"))]
        {
            let backup_dir = self.store.root.join("PluginBackups");
            if let Err(e) = std::fs::create_dir_all(&backup_dir) {
                let msg = format!("Backup failed: {e}");
                self.error(msg.clone());
                return msg;
            }
            for path in local_files {
                let Some(fname) = path.file_name().and_then(|n| n.to_str()) else {
                    continue;
                };
                let dst = backup_dir.join(fname);
                match std::fs::read(&path).and_then(|bytes| super::atomic_write(&dst, &bytes)) {
                    Ok(()) => ok_count += 1,
                    Err(e) => {
                        err_count += 1;
                        last_err = e.to_string();
                    }
                }
            }
            let msg = if err_count == 0 {
                format!("Backed up {ok_count} local plugin(s) to {}.", backup_dir.display())
            } else {
                format!("Backed up {ok_count} plugin(s), {err_count} failed ({last_err}).")
            };
            self.info(msg.clone());
            msg
        }
    }

    /// Restores local plugins (`.rbxm`, `.rbxmx`, `.lua`, `.luau`) from the
    /// user-survivable backup folder (`/storage/emulated/0/Download/Rustudio/Plugins/`
    /// on Android, or `<root>/PluginBackups/` on desktop).
    pub fn restore_local_plugins_from_backup(&mut self) -> Result<usize, String> {
        #[cfg(target_os = "android")]
        let backup_dir = std::path::PathBuf::from("/storage/emulated/0/Download/Rustudio/Plugins");
        #[cfg(not(target_os = "android"))]
        let backup_dir = self.store.root.join("PluginBackups");

        let entries = match std::fs::read_dir(&backup_dir) {
            Ok(rd) => rd,
            Err(_) => {
                #[cfg(target_os = "android")]
                {
                    return Err(
                        "Cannot read Download/Rustudio/Plugins/ directly under Android Scoped Storage (or folder is empty). Use Import Plugin… > Browse File to pick your backed-up plugins from Download/Rustudio/Plugins/.".into(),
                    );
                }
                #[cfg(not(target_os = "android"))]
                {
                    return Err(format!(
                        "Backup folder not found ({}). Click Backup first.",
                        backup_dir.display()
                    ));
                }
            }
        };

        let mut candidates: Vec<std::path::PathBuf> = entries
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.is_file()
                    && p.extension()
                        .and_then(|e| e.to_str())
                        .is_some_and(|ext| {
                            matches!(
                                ext.to_ascii_lowercase().as_str(),
                                "rbxm" | "rbxmx" | "lua" | "luau"
                            )
                        })
            })
            .collect();
        candidates.sort();

        if candidates.is_empty() {
            #[cfg(target_os = "android")]
            {
                return Err(
                    "No readable .rbxm/.rbxmx/.lua files found in Download/Rustudio/Plugins/. Under Android Scoped Storage, pick files manually via Import Plugin… > Browse File.".into(),
                );
            }
            #[cfg(not(target_os = "android"))]
            {
                return Err(format!(
                    "No plugin files (.rbxm/.rbxmx/.lua) found in {}.",
                    backup_dir.display()
                ));
            }
        }

        let mut restored = 0usize;
        let mut last_err: Option<String> = None;
        for src in candidates {
            match self.import_local_file(&src) {
                Ok(_) => restored += 1,
                Err(e) => {
                    self.error(format!("Restore skipped {}: {e}", src.display()));
                    last_err = Some(e);
                }
            }
        }
        if restored == 0 {
            return Err(last_err.unwrap_or_else(|| "Failed to restore plugins from backup.".into()));
        }
        self.info(format!("Restored {restored} local plugin(s) from backup."));
        Ok(restored)
    }
}

/// Install steps on a background thread: check it's a plugin, Get it when
/// free and not owned, download its current version.
pub fn fetch_for_install(s: &Session, user_id: u64, asset_id: u64, acquire: bool) -> Result<(InstalledMeta, Vec<u8>), Failure> {
    let det = rp::item_details(s, &[asset_id])?;
    let d = det.get(&asset_id).cloned().ok_or(Failure::NotFound)?;
    if d.type_id != rp::PLUGIN_ASSET_TYPE {
        return Err(Failure::NotAPlugin);
    }
    if !rp::owns(s, user_id, asset_id).unwrap_or(false) {
        if acquire && d.is_free == Some(true) {
            rp::acquire_free(s, asset_id)?;
        } else {
            return Err(Failure::NotOwned);
        }
    }
    let info = rp::plugin_info(s, &[asset_id])?;
    let i = info.get(&asset_id).cloned().unwrap_or_default();
    let bytes = rp::download(s, asset_id, None)?;
    let meta = InstalledMeta {
        plugin_asset_id: asset_id,
        asset_version_id: i.version_id,
        latest_version: i.version_id,
        enabled: true,
        plugin_name: if i.name.is_empty() { d.name.clone() } else { i.name.clone() },
        creator_name: d.creator_name.clone(),
        updated: i.updated.clone(),
        description: d.description.clone(),
        local_only: true,
        ..Default::default()
    };
    Ok((meta, bytes))
}

#[cfg(test)]
mod tests {
    use super::super::tests::{tiny_rbxm, tmp};
    use super::*;

    #[test]
    fn frame_keeps_account_state_while_session_is_busy() {
        let root = tmp("busy-session");
        let store = Store::open(root.clone(), root.join("Plugins"), 0);
        let mut manager = PluginManager::new(store, Box::new(NoRuntime::default()));
        manager.signed_in = true;
        let client = SharedClient::default();
        let held = client.clone();
        let (ready, locked) = channel();
        let (done, release) = channel();
        let worker = std::thread::spawn(move || {
            let _guard = held.lock().unwrap();
            ready.send(()).unwrap();
            let _ = release.recv_timeout(std::time::Duration::from_secs(3));
        });
        locked.recv().unwrap();
        manager.tick(Some(client), 1, true);
        let _ = done.send(());
        worker.join().unwrap();
        assert!(manager.signed_in);
    }

    #[test]
    fn startup_loads_one_per_frame_in_order_and_toggles_live() {
        let root = tmp("mgr");
        let dir = root.join("Plugins");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("b.lua"), "print(2)").unwrap();
        std::fs::write(dir.join("a.lua"), "print(1)").unwrap();
        std::fs::write(dir.join("off.lua"), "print(0)").unwrap();
        let mut store = Store::open(root.clone(), dir.clone(), 0);
        store.set_enabled("off.lua", false).unwrap();
        store.install_bytes(InstalledMeta { plugin_asset_id: 9, asset_version_id: 90, enabled: true, ..Default::default() }, &tiny_rbxm()).unwrap();
        let mut m = PluginManager::new(store, Box::new(NoRuntime::default()));
        m.tick(None, 1, true);
        assert!(m.runtime.loaded().is_empty(), "nothing on the first frame");
        for f in 2..10 {
            m.tick(None, f, true);
        }
        assert_eq!(m.runtime.loaded(), ["user_a.lua", "user_b.lua", "cloud_9"]);
        m.set_enabled(None, "user_b.lua", false);
        assert_eq!(m.runtime.loaded(), ["user_a.lua", "cloud_9"]);
        m.set_enabled(None, "user_off.lua", true);
        assert!(m.runtime.loaded().contains(&"user_off.lua".to_string()));
        m.remove(9);
        assert!(!m.runtime.loaded().contains(&"cloud_9".to_string()));
        // Save as Local Plugin: written and loaded at once.
        let p = m.save_local(&dir.join("Saved.rbxmx"), &tiny_rbxm()).unwrap();
        assert_eq!(p.id, "user_Saved.rbxmx");
        assert!(m.runtime.loaded().contains(&p.id));
        // Place open: everything runs again in the new place.
        m.on_place_opened();
        assert!(m.runtime.loaded().is_empty());
        for f in 10..20 {
            m.tick(None, f, true);
        }
        // a, off (turned on), Saved; b is off and 9 was removed.
        assert_eq!(m.runtime.loaded(), ["user_a.lua", "user_off.lua", "user_Saved.rbxmx"]);
    }

    #[test]
    fn reload_and_remove_by_id_handle_local_and_installed() {
        let root = tmp("reload-remove-by-id");
        let dir = root.join("Plugins");
        std::fs::create_dir_all(&dir).unwrap();
        let local_path = dir.join("helper.lua");
        std::fs::write(&local_path, "print('v1')").unwrap();
        let mut store = Store::open(root.clone(), dir.clone(), 0);
        store
            .install_bytes(
                InstalledMeta { plugin_asset_id: 12, asset_version_id: 120, enabled: true, ..Default::default() },
                &tiny_rbxm(),
            )
            .unwrap();
        let mut m = PluginManager::new(store, Box::new(NoRuntime::default()));
        for f in 1..6 {
            m.tick(None, f, true);
        }
        assert_eq!(m.runtime.loaded(), ["user_helper.lua", "cloud_12"]);

        // Reload keeps both loaded and logs info.
        m.lines.clear();
        m.reload("user_helper.lua");
        m.reload("cloud_12");
        assert_eq!(m.runtime.loaded(), ["user_helper.lua", "cloud_12"]);
        assert!(m.lines.iter().any(|l| l.text.contains("Reloaded plugin helper")));

        // remove_by_id on local unloads, deletes file, and drops from store.
        m.remove_by_id("user_helper.lua");
        assert!(!m.runtime.loaded().contains(&"user_helper.lua".to_string()));
        assert!(!local_path.exists());
        assert!(m.store.get("user_helper.lua").is_none());

        // remove_by_id on installed delegates to uninstall.
        m.remove_by_id("cloud_12");
        assert!(!m.runtime.loaded().contains(&"cloud_12".to_string()));
        assert!(m.store.get("cloud_12").is_none());
    }

    #[test]
    fn missing_enabled_payload_detected_and_repaired_dynamically() {
        let root = tmp("mgr-repair");
        let dir = root.join("Plugins");
        let mut store = Store::open(root.clone(), dir.clone(), 5);
        let p = store
            .install_bytes(
                InstalledMeta {
                    plugin_asset_id: 404,
                    asset_version_id: 4040,
                    plugin_name: "Emitter2D".into(),
                    enabled: true,
                    local_only: true,
                    ..Default::default()
                },
                &tiny_rbxm(),
            )
            .unwrap();
        // Simulate missing/0-byte payload on disk after sudden shutdown.
        std::fs::write(&p.path, b"").unwrap();
        let reopened = Store::open(root, dir, 5);
        assert!(!reopened.is_installed(404));
        let mut m = PluginManager::new(reopened, Box::new(NoRuntime::default()));
        assert_eq!(m.missing_enabled_asset_ids(), vec![404]);

        // Simulate repair download arriving via channel.
        m.tx.send(Msg::Downloaded {
            meta: InstalledMeta {
                plugin_asset_id: 404,
                asset_version_id: 4041,
                latest_version: 4041,
                plugin_name: "Emitter2D".into(),
                enabled: true,
                local_only: true,
                ..Default::default()
            },
            bytes: tiny_rbxm(),
            why: Why::Repair,
        })
        .unwrap();
        m.tick(None, 2, true);
        assert!(m.store.is_installed(404));
        assert!(m.runtime.loaded().contains(&"cloud_404".to_string()));
        assert!(m.missing_enabled_asset_ids().is_empty());
        assert!(!m.errors.contains_key("cloud_404"));
    }

    #[test]
    fn synced_and_on_place_opened_load_unloaded_plugins_dynamically() {
        #[derive(Default)]
        struct DocFollowingRuntime {
            enabled: bool,
            loaded: Vec<String>,
        }
        impl PluginRuntime for DocFollowingRuntime {
            fn load(&mut self, src: &PluginSource) -> Result<(), String> {
                if !self.loaded.contains(&src.id) {
                    self.loaded.push(src.id.clone());
                }
                Ok(())
            }
            fn unload(&mut self, id: &str) {
                self.loaded.retain(|x| x != id);
            }
            fn loaded(&self) -> Vec<String> {
                self.loaded.clone()
            }
            fn enabled(&self) -> bool {
                self.enabled
            }
            fn follows_documents(&self) -> bool {
                true
            }
        }

        let root = tmp("mgr-dynamic-open");
        let dir = root.join("Plugins");
        let mut store = Store::open(root.clone(), dir.clone(), 10);
        store
            .install_bytes(
                InstalledMeta {
                    plugin_asset_id: 808,
                    asset_version_id: 8080,
                    plugin_name: "Emitter2D".into(),
                    enabled: true,
                    local_only: true,
                    ..Default::default()
                },
                &tiny_rbxm(),
            )
            .unwrap();

        // Start with runtime disabled on frame 1 (like HostBridge before host_enabled flips).
        let mut m = PluginManager::new(store, Box::new(DocFollowingRuntime { enabled: false, loaded: Vec::new() }));
        m.tick(None, 1, true);
        assert!(m.runtime.loaded().is_empty());

        // Enable runtime and open place: on_place_opened must still queue unloaded enabled plugins.
        m.runtime = Box::new(DocFollowingRuntime { enabled: true, loaded: Vec::new() });
        m.on_place_opened();
        m.tick(None, 2, true);
        assert!(m.runtime.loaded().contains(&"cloud_808".to_string()));

        // Reload works dynamically and clears any prior error.
        m.errors.insert("cloud_808".into(), "stale error".into());
        m.reload("cloud_808");
        assert!(!m.errors.contains_key("cloud_808"));
        assert!(m.runtime.loaded().contains(&"cloud_808".to_string()));

        // Disable then re-enable loads immediately.
        m.set_enabled(None, "cloud_808", false);
        assert!(!m.runtime.loaded().contains(&"cloud_808".to_string()));
        m.set_enabled(None, "cloud_808", true);
        assert!(m.runtime.loaded().contains(&"cloud_808".to_string()));
    }

    #[test]
    fn synced_message_queues_already_present_plugin() {
        let root = tmp("mgr-synced-loads");
        let dir = root.join("Plugins");
        let mut store = Store::open(root.clone(), dir.clone(), 22);
        // Install plugin disabled initially, then cloud sync enables it.
        store
            .install_bytes(
                InstalledMeta {
                    plugin_asset_id: 909,
                    asset_version_id: 9090,
                    plugin_name: "SyncedPlug".into(),
                    enabled: false,
                    local_only: true,
                    ..Default::default()
                },
                &tiny_rbxm(),
            )
            .unwrap();
        let mut m = PluginManager::new(store, Box::new(NoRuntime::default()));
        m.tick(None, 1, true);
        m.tick(None, 2, true);
        assert!(m.runtime.loaded().is_empty());

        m.tx.send(Msg::Synced(Ok(Box::new(Synced {
            user_id: 22,
            rows: vec![rp::CloudPlugin {
                plugin_asset_id: 909,
                asset_version_id: 9090,
                latest_version: 9090,
                enabled: true,
                moderated: false,
                plugin_name: "SyncedPlug".into(),
                auto_update_enabled: false,
            }],
            info: HashMap::new(),
            details: HashMap::new(),
            perms: Vec::new(),
        }))))
        .unwrap();
        m.tick(None, 3, true);
        m.tick(None, 4, true);
        assert!(m.runtime.loaded().contains(&"cloud_909".to_string()));
    }

    #[test]
    fn boot_guard_auto_disables_suspect_without_deleting_file() {
        let root = tmp("boot-guard-suspect");
        let dir = root.join("Plugins");
        std::fs::create_dir_all(&dir).unwrap();
        let bad_file = dir.join("bad.lua");
        let good_file = dir.join("good.lua");
        std::fs::write(&bad_file, "while true do end").unwrap();
        std::fs::write(&good_file, "print('ok')").unwrap();

        let guard_path = root.join("plugin_boot_guard.json");
        std::fs::write(
            &guard_path,
            r#"{"loading_id":"user_bad.lua","loading_name":"bad"}"#,
        )
        .unwrap();

        let store = Store::open(root.clone(), dir.clone(), 0);
        let mut m = PluginManager::new(store, Box::new(NoRuntime::default()));
        assert_eq!(m.safe_mode_suspect.as_deref(), Some("bad"));
        assert!(!guard_path.exists(), "boot guard marker should be consumed on startup");
        assert!(bad_file.exists(), "suspect plugin file must NEVER be deleted");
        assert!(
            !m.store.get("user_bad.lua").unwrap().enabled,
            "suspect plugin should be auto-disabled"
        );
        assert!(
            m.store.get("user_good.lua").unwrap().enabled,
            "unrelated plugin should remain enabled"
        );

        for f in 1..12 {
            m.tick(None, f, true);
        }
        assert_eq!(m.runtime.loaded(), ["user_good.lua"]);
        assert!(
            !guard_path.exists(),
            "boot guard should clear after 5 clean ticks"
        );
    }

    #[test]
    fn generic_anr_flag_without_boot_guard_preserves_and_loads_plugins() {
        let root = tmp("anr-preserves-plugins");
        let dir = root.join("Plugins");
        std::fs::create_dir_all(&dir).unwrap();
        let alpha = dir.join("alpha.lua");
        let beta = dir.join("beta.lua");
        std::fs::write(&alpha, "print('a')").unwrap();
        std::fs::write(&beta, "print('b')").unwrap();

        let crash_dir = root.join("crashes");
        std::fs::create_dir_all(&crash_dir).unwrap();
        let anr_flag = crash_dir.join("last_anr_flag.txt");
        std::fs::write(&anr_flag, "1700000000000\n6\n").unwrap();

        let store = Store::open(root.clone(), dir.clone(), 0);
        let mut m = PluginManager::new(store, Box::new(NoRuntime::default()));
        assert!(
            !m.safe_mode,
            "generic ANR without plugin_boot_guard must not hide/disable all plugins"
        );
        assert!(!anr_flag.exists(), "ANR flag should be consumed on startup");

        for f in 1..15 {
            m.tick(None, f, true);
        }
        assert_eq!(m.runtime.loaded(), ["user_alpha.lua", "user_beta.lua"]);
        assert!(alpha.exists() && beta.exists());
    }
}
