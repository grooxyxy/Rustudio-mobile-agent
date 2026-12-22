//! Roblox Studio's built-in content, downloaded on demand.
//!
//! rustudio ships no Roblox files. When this machine has no Studio install
//! (no `RUSTUDIO_STUDIO_DIR`, no `~/.local/share/rustudio/content` link),
//! rustudio downloads the parts of Studio it reads from Roblox's own
//! deployment CDN (`setup.rbxcdn.com`), the same packages the Studio
//! installer and Linux launchers such as Vinegar fetch, and unpacks them in
//! Studio's folder layout under `~/.local/share/rustudio/studio`:
//!
//! - `content/{avatar,fonts,sky,sounds,textures,models,configs}`: default
//!   characters, fonts, sky, sounds and `rbxasset://` textures,
//! - `PlatformContent/pc/{textures,terrain,fonts}`: studs, terrain colours,
//! - `ExtraContent/{scripts,models,textures}`: the default PlayerModule
//!   (camera + controls), character sounds and other built-in scripts,
//! - `ReflectionMetadata.xml`, taken alone out of `RobloxStudio.zip` with
//!   HTTP range requests (about 30 KB instead of the 120 MB package).
//!
//! About 70 MB to download, a few packages at a time. `rustudio
//! --install-studio-content` does it in the terminal; a normal launch does
//! it in the background the first time (`RUSTUDIO_NO_STUDIO_FETCH=1` turns
//! that off). The install counts as complete — Play uses it — once the
//! packages and ReflectionMetadata.xml are there; the retired textures and
//! the View Selector follow, and are made good at a later start if they
//! don't.

use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::Duration;

/// (package, folder it unpacks into, relative to the Studio root).
const PACKAGES: &[(&str, &str)] = &[
    ("content-avatar.zip", "content/avatar"),
    ("content-configs.zip", "content/configs"),
    ("content-fonts.zip", "content/fonts"),
    ("content-models.zip", "content/models"),
    ("content-sky.zip", "content/sky"),
    ("content-sounds.zip", "content/sounds"),
    ("content-textures2.zip", "content/textures"),
    ("content-textures3.zip", "PlatformContent/pc/textures"),
    ("content-terrain.zip", "PlatformContent/pc/terrain"),
    ("content-platform-fonts.zip", "PlatformContent/pc/fonts"),
    ("extracontent-scripts.zip", "ExtraContent/scripts"),
    ("extracontent-models.zip", "ExtraContent/models"),
    ("extracontent-textures.zip", "ExtraContent/textures"),
    ("BuiltInPlugins.zip", "BuiltInPlugins"),
];
/// Single files pulled out of a big package by range requests.
const SINGLE_FILES: &[(&str, &str)] = &[("RobloxStudio.zip", "ReflectionMetadata.xml")];

const VERSION_URL: &str = "https://clientsettingscdn.roblox.com/v2/client-version/WindowsStudio64";
const CDN: &str = "https://setup.rbxcdn.com";
const MARKER: &str = ".rustudio-studio-version";
// Bump when the installed content layout changes, even within one CDN version.
const CONTENT_REVISION: &str = "legacy-textures-1";

/// Where the downloaded content lives.
pub fn install_dir() -> PathBuf {
    if let Ok(p) = std::env::var("RUSTUDIO_STUDIO_DOWNLOAD_DIR") {
        if !p.is_empty() {
            return PathBuf::from(p);
        }
    }
    crate::paths::data().join("rustudio/studio")
}

/// The downloaded Studio root, when a complete download is there.
pub fn installed() -> Option<PathBuf> {
    let d = install_dir();
    d.join(MARKER).is_file().then_some(d)
}

/// The packages an installed download lacks (one made before they were
/// listed): fetched into it as they are, nothing else touched.
fn missing_packages(root: &Path) -> Vec<(&'static str, &'static str)> {
    PACKAGES.iter().copied().filter(|(_, sub)| !root.join(sub).is_dir()).collect()
}

/// Fetches `missing_packages` into an installed `root` of `version`.
fn install_missing_packages(agent: &ureq::Agent, version: &str, root: &Path, progress: &(dyn Fn(&str) + Sync)) -> Result<(), String> {
    let missing = missing_packages(root);
    let total = missing.len();
    if total > 0 && PACKAGES_TOTAL.load(Ordering::Relaxed) == 0 {
        reset_progress(total as u32);
    }
    for (i, (pkg, sub)) in missing.into_iter().enumerate() {
        progress(&format!("downloading {pkg} ({}/{total})", i + 1));
        let done = root.join(format!(".done-{pkg}"));
        install_package(agent, version, pkg, &root.join(sub), &done, progress)?;
        let _ = std::fs::remove_file(done);
        PACKAGES_DONE.fetch_add(1, Ordering::Relaxed);
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DownloadUiStatus {
    Idle,
    Downloading(String),
    Ready,
    OfflineError(String),
}

#[derive(Clone, Debug, Default)]
pub struct DownloadProgress {
    pub stage: String,
    pub packages_done: u32,
    pub packages_total: u32,
    pub bytes_done: u64,
    pub bytes_total: u64,
}

static DOWNLOAD_STATUS: Mutex<DownloadUiStatus> = Mutex::new(DownloadUiStatus::Idle);
static INSTALL_GENERATION: AtomicU64 = AtomicU64::new(0);
static PACKAGES_DONE: AtomicU32 = AtomicU32::new(0);
static PACKAGES_TOTAL: AtomicU32 = AtomicU32::new(0);
static BYTES_DONE: AtomicU64 = AtomicU64::new(0);
static BYTES_TOTAL: AtomicU64 = AtomicU64::new(0);

/// Snapshot of live Studio content download progress for splash/bootstrapper UI.
pub fn download_progress() -> DownloadProgress {
    let stage = match download_ui_status() {
        DownloadUiStatus::Downloading(s) => s,
        DownloadUiStatus::Ready => "Studio assets ready".into(),
        DownloadUiStatus::OfflineError(e) => e,
        DownloadUiStatus::Idle => String::new(),
    };
    DownloadProgress {
        stage,
        packages_done: PACKAGES_DONE.load(Ordering::Relaxed),
        packages_total: PACKAGES_TOTAL.load(Ordering::Relaxed),
        bytes_done: BYTES_DONE.load(Ordering::Relaxed),
        bytes_total: BYTES_TOTAL.load(Ordering::Relaxed),
    }
}

/// True when Roblox Studio's built-in content (all packages & ReflectionMetadata.xml)
/// is already cached locally so the app can run offline with zero downloads.
pub fn is_fully_cached() -> bool {
    let Some(root) = crate::default_scripts::studio_dir() else {
        return false;
    };
    if root != install_dir() {
        return true;
    }
    if !root.join(MARKER).is_file() {
        return false;
    }
    if !missing_packages(&root).is_empty() {
        return false;
    }
    if !has_view_selector(&root) || !has_lua_package_assets(&root) || !has_studio_ui_textures(&root) {
        return false;
    }
    SINGLE_FILES.iter().all(|(_, f)| root.join(f).is_file())
}

fn reset_progress(total_pkgs: u32) {
    PACKAGES_DONE.store(0, Ordering::Relaxed);
    PACKAGES_TOTAL.store(total_pkgs, Ordering::Relaxed);
    BYTES_DONE.store(0, Ordering::Relaxed);
    BYTES_TOTAL.store(0, Ordering::Relaxed);
}

/// Monotonic generation bumped whenever Studio content finishes installing or upgrading.
pub fn install_generation() -> u64 {
    INSTALL_GENERATION.load(Ordering::Acquire)
}

fn bump_install_generation() {
    INSTALL_GENERATION.fetch_add(1, Ordering::AcqRel);
}

pub fn download_ui_status() -> DownloadUiStatus {
    DOWNLOAD_STATUS.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

fn set_download_status(st: DownloadUiStatus) {
    *DOWNLOAD_STATUS.lock().unwrap_or_else(|e| e.into_inner()) = st;
}

/// Surfaces an explicit offline/network error to the top-level Studio Content dialog.
pub fn set_offline_error(msg: impl Into<String>) {
    set_download_status(DownloadUiStatus::OfflineError(msg.into()));
}

/// True when Roblox Studio's official BuiltInPlugins folder is present on disk.
pub fn builtin_plugins_installed() -> bool {
    crate::default_scripts::studio_dir()
        .map(|r| r.join("BuiltInPlugins").is_dir())
        .unwrap_or(false)
}

static IN_FLIGHT: AtomicBool = AtomicBool::new(false);

struct InFlightGuard;

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        IN_FLIGHT.store(false, Ordering::Release);
    }
}

/// Retry downloading Studio content & official BuiltInPlugins in the background.
pub fn retry_background_install() {
    if IN_FLIGHT.load(Ordering::Acquire) {
        return;
    }
    set_download_status(DownloadUiStatus::Downloading("Checking Roblox Studio packages…".into()));
    spawn_background_install_if_missing();
}

static MESSAGES: Mutex<Vec<(bool, String)>> = Mutex::new(Vec::new());

/// Messages for Output from the background download: (is_error, text).
pub fn take_messages() -> Vec<(bool, String)> {
    MESSAGES.lock().map(|mut m| std::mem::take(&mut *m)).unwrap_or_default()
}
fn post(err: bool, t: String) {
    if let Ok(mut m) = MESSAGES.lock() {
        m.push((err, t));
    }
}
/// A line for Output from another start-up check (the Android entry
/// point's network check), shown with the download's messages.
pub fn note(err: bool, text: String) {
    post(err, text);
}

/// On a normal launch with no Studio content anywhere, download it in the
/// background and report to Output.
pub fn spawn_background_install_if_missing() {
    fetch_classic_oof_once();
    if std::env::var_os("RUSTUDIO_NO_STUDIO_FETCH").is_some() {
        return;
    }
    if IN_FLIGHT.swap(true, Ordering::AcqRel) {
        return;
    }
    let guard = InFlightGuard;
    if let Some(root) = crate::default_scripts::studio_dir() {
        // Upgrade older rustudio downloads without replacing the rest of
        // their content: packages listed since, the View Selector, the
        // LuaPackages assets and the Studio UI textures.
        let packages = if root == install_dir() { missing_packages(&root) } else { Vec::new() };
        let need_vs = !has_view_selector(&root);
        let need_lp = !has_lua_package_assets(&root);
        let need_ui = !has_studio_ui_textures(&root);
        let missing_single: Vec<(&'static str, &'static str)> = SINGLE_FILES
            .iter()
            .copied()
            .filter(|(_, f)| !root.join(f).is_file())
            .collect();
        if root == install_dir() && (need_vs || need_lp || need_ui || !packages.is_empty() || !missing_single.is_empty()) {
            if let Some(marker) = std::fs::read_to_string(root.join(MARKER)).ok() {
                if let Some(version) = marker.split_whitespace().next().and_then(studio_version) {
                    let version = version.to_owned();
                    let _ = std::thread::Builder::new().name("studio-content-upgrade".into()).spawn(move || {
                        let _guard = guard;
                        let a = agent();
                        let mut first_err: Option<String> = None;
                        if !packages.is_empty() {
                            let names: Vec<&str> = packages.iter().map(|(p, _)| *p).collect();
                            set_download_status(DownloadUiStatus::Downloading(format!("Downloading {}…", names.join(", "))));
                            post(false, format!("Studio content: downloading {} (new in this version of rustudio)…", names.join(", ")));
                            match install_missing_packages(&a, &version, &root, &|msg| {
                                set_download_status(DownloadUiStatus::Downloading(msg.to_string()));
                            }) {
                                Ok(()) => {
                                    post(false, "Studio content: downloaded".into());
                                }
                                Err(e) => {
                                    post(true, format!("Couldn't download Studio content: {e}"));
                                    first_err.get_or_insert(e);
                                }
                            }
                        }
                        let upgrade_progress = |msg: &str| {
                            set_download_status(DownloadUiStatus::Downloading(msg.to_string()));
                        };
                        if need_ui {
                            upgrade_progress("Downloading Studio UI textures…");
                            if let Err(e) = install_studio_ui_textures(&a, &version, &root, &upgrade_progress) {
                                post(true, format!("Couldn't download Studio's UI textures: {e}"));
                                first_err.get_or_insert(e);
                            }
                        }
                        if need_vs {
                            upgrade_progress("Downloading Studio View Selector…");
                            if let Err(e) = install_view_selector(&a, &version, &root, &upgrade_progress) {
                                post(true, format!("Couldn't download Studio's View Selector: {e}"));
                                first_err.get_or_insert(e);
                            }
                        }
                        if need_lp {
                            upgrade_progress("Downloading Studio LuaPackages assets…");
                            if let Err(e) = install_lua_package_assets(&a, &version, &root, &upgrade_progress) {
                                post(true, format!("Couldn't download Studio's LuaPackages assets: {e}"));
                                first_err.get_or_insert(e);
                            }
                        }
                        for (zip, file) in missing_single {
                            let url = format!("{CDN}/{version}-{zip}");
                            match fetch_one(&a, &url, file) {
                                Ok(bytes) => {
                                    let _ = write_file(&root, file, &bytes);
                                }
                                Err(e) => {
                                    first_err.get_or_insert(e);
                                }
                            }
                        }
                        if let Some(err) = first_err {
                            set_download_status(DownloadUiStatus::OfflineError(err));
                        } else {
                            bump_install_generation();
                            set_download_status(DownloadUiStatus::Ready);
                        }
                    });
                    return;
                }
            }
        }
        // Already installed and complete (or external Studio dir): clear any "Checking…" status.
        bump_install_generation();
        set_download_status(DownloadUiStatus::Ready);
        return;
    }
    let _ = std::thread::Builder::new().name("studio-content".into()).spawn(move || {
        let _guard = guard;
        set_download_status(DownloadUiStatus::Downloading("Connecting to Roblox CDN…".into()));
        post(false, "No Roblox Studio install found: downloading Studio's built-in content (default character, player scripts, fonts, textures, sounds, the CoreScripts' icon font; about 70 MB) from Roblox's CDN…".into());
        let step = |s: &str| {
            let ui_text = if s.starts_with("Retrying ") || s.starts_with("Resuming ") {
                s.to_string()
            } else {
                format!("Studio content: {s}")
            };
            set_download_status(DownloadUiStatus::Downloading(ui_text));
            if s.starts_with("downloading ")
                || s.starts_with("Retrying ")
                || s.starts_with("Resuming ")
                || (s.starts_with("fetching ") && !s.starts_with("fetching legacy "))
            {
                post(false, format!("Studio content: {s}"));
            } else if s.starts_with("ready") || s.starts_with("couldn't ") {
                post(false, format!("Studio content: {s}"));
            }
        };
        // A connection that drops gets a few more tries here (the download
        // goes on where it stopped), and again at the next start.
        const TRIES: u32 = 3;
        for attempt in 1..=TRIES {
            match install(&step) {
                Ok(v) => {
                    bump_install_generation();
                    set_download_status(DownloadUiStatus::Ready);
                    post(false, format!(
                        "Studio content {v} installed in {}. Play now uses Roblox's default character and player scripts; restart rustudio to use Studio's fonts everywhere.",
                        install_dir().display()
                    ));
                    break;
                }
                Err(e) if attempt < TRIES => {
                    set_download_status(DownloadUiStatus::Downloading(format!(
                        "Network error ({e}); retrying ({}/{TRIES})…",
                        attempt + 1
                    )));
                    post(false, format!("Studio content: {e}; trying again in 10 s"));
                    std::thread::sleep(std::time::Duration::from_secs(10));
                }
                Err(e) => {
                    set_download_status(DownloadUiStatus::OfflineError(e.clone()));
                    post(true, format!(
                        "Couldn't download Studio's built-in content: {e}. It continues where it stopped at the next start; `rustudio --install-studio-content` retries now, or point RUSTUDIO_STUDIO_DIR at a Studio install."
                    ));
                }
            }
        }
    });
}

const MAX_PACKAGE_ATTEMPTS: u32 = 5;
const STREAM_BUF_SIZE: usize = 64 * 1024;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(45);
const READ_CHUNK_TIMEOUT: Duration = Duration::from_secs(60);

fn agent() -> ureq::Agent {
    // Streaming download agent tuned for slow/flaky mobile networks:
    // - No global/body timeout so large packages like BuiltInPlugins.zip are
    //   never killed mid-transfer on slow cellular links.
    // - Generous connect (20s), response-header (45s), and per-read (60s)
    //   timeouts to tolerate mobile stalls while still catching dead sockets.
    // - max_idle_connections_per_host(0) prevents reusing stale half-closed
    //   keep-alive sockets across CDN zip downloads (a common trigger of
    //   "Peer disconnected" on mobile CGNAT and CDNs).
    static AGENT: std::sync::LazyLock<ureq::Agent> = std::sync::LazyLock::new(|| {
        let config = ureq::Agent::config_builder()
            .timeout_resolve(Some(CONNECT_TIMEOUT))
            .timeout_connect(Some(CONNECT_TIMEOUT))
            .timeout_recv_response(Some(RESPONSE_TIMEOUT))
            .timeout_per_read(Some(READ_CHUNK_TIMEOUT))
            .timeout_recv_body(None)
            .timeout_global(None)
            .max_idle_connections_per_host(0)
            .user_agent(concat!("rustudio/", env!("CARGO_PKG_VERSION")))
            .build();
        rustudio_account::http::agent(config)
    });
    AGENT.clone()
}

/// Short-timeout agent for small metadata/version/HEAD requests.
fn meta_agent() -> ureq::Agent {
    static META_AGENT: std::sync::LazyLock<ureq::Agent> = std::sync::LazyLock::new(|| {
        let config = ureq::Agent::config_builder()
            .timeout_resolve(Some(CONNECT_TIMEOUT))
            .timeout_connect(Some(CONNECT_TIMEOUT))
            .timeout_recv_response(Some(Duration::from_secs(30)))
            .timeout_per_read(Some(Duration::from_secs(30)))
            .timeout_global(Some(Duration::from_secs(45)))
            .max_idle_connections_per_host(0)
            .user_agent(concat!("rustudio/", env!("CARGO_PKG_VERSION")))
            .build();
        rustudio_account::http::agent(config)
    });
    META_AGENT.clone()
}

fn sub_atomic_u64(counter: &AtomicU64, delta: u64) {
    if delta == 0 {
        return;
    }
    let mut cur = counter.load(Ordering::Relaxed);
    loop {
        let next = cur.saturating_sub(delta);
        match counter.compare_exchange_weak(cur, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => break,
            Err(actual) => cur = actual,
        }
    }
}

fn sub_bytes_done(delta: u64) {
    sub_atomic_u64(&BYTES_DONE, delta);
}

fn sub_bytes_total(delta: u64) {
    sub_atomic_u64(&BYTES_TOTAL, delta);
}

/// Deterministic exponential backoff schedule: 1s, 2s, 4s, 8s (capped at 8s).
fn retry_backoff_base(attempt: u32) -> Duration {
    let shift = attempt.saturating_sub(1).min(3);
    Duration::from_secs(1u64 << shift)
}

fn retry_backoff_delay(attempt: u32) -> Duration {
    retry_backoff_base(attempt)
}

#[derive(Debug, Clone)]
struct DownloadError {
    message: String,
    retryable: bool,
}

impl DownloadError {
    fn retryable(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            retryable: true,
        }
    }

    fn fatal(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            retryable: false,
        }
    }
}

fn is_transient_status(code: u16) -> bool {
    matches!(code, 408 | 416 | 429 | 500..=599)
}

fn is_transient_ureq_error(err: &ureq::Error) -> bool {
    match err {
        ureq::Error::Io(_)
        | ureq::Error::Timeout(_)
        | ureq::Error::ConnectionFailed
        | ureq::Error::HostNotFound
        | ureq::Error::Protocol(_) => true,
        ureq::Error::StatusCode(code) => is_transient_status(*code),
        _ => false,
    }
}

fn write_marker_atomic(path: &Path, content: &str) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let tmp = path.with_extension("rustudio_tmp");
    std::fs::write(&tmp, content).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("{}: {e}", path.display())
    })
}

fn parse_content_range_total(header: &str, expected_start: u64) -> Option<Option<u64>> {
    let prefix = format!("bytes {expected_start}-");
    if !header.starts_with(&prefix) {
        return None;
    }
    let total = header
        .rsplit_once('/')
        .and_then(|(_, t)| t.trim().parse::<u64>().ok());
    Some(total)
}

fn download_to_part_once(
    agent: &ureq::Agent,
    url: &str,
    part_path: &Path,
    force_close: bool,
    total_registered: &mut u64,
    bytes_counted: &mut u64,
) -> Result<(), DownloadError> {
    if let Some(dir) = part_path.parent() {
        std::fs::create_dir_all(dir)
            .map_err(|e| DownloadError::fatal(format!("{}: {e}", dir.display())))?;
    }
    let existing = std::fs::metadata(part_path).map(|m| m.len()).unwrap_or(0);
    let mut req = agent.get(url);
    if force_close {
        req = req.header("Connection", "close");
    }
    if existing > 0 {
        req = req.header("Range", &format!("bytes={existing}-"));
    }
    let mut resp = match req.call() {
        Ok(r) => r,
        Err(ureq::Error::StatusCode(416)) => {
            if existing > 0 {
                if let Ok(total) = content_length_once(agent, url) {
                    if existing == total {
                        return Ok(());
                    }
                }
            }
            let _ = std::fs::remove_file(part_path);
            sub_bytes_done(*bytes_counted);
            *bytes_counted = 0;
            sub_bytes_total(*total_registered);
            *total_registered = 0;
            return Err(DownloadError::retryable(format!(
                "{url}: HTTP 416 Range Not Satisfiable"
            )));
        }
        Err(e) => {
            let retryable = is_transient_ureq_error(&e);
            return Err(DownloadError {
                message: format!("{url}: {e}"),
                retryable,
            });
        }
    };

    let status = resp.status().as_u16();
    let resp_content_len = resp
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());

    let (file, mut cur_len, expected_total) = match status {
        206 if existing > 0 => {
            let cr = resp
                .headers()
                .get("content-range")
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| {
                    let _ = std::fs::remove_file(part_path);
                    sub_bytes_done(*bytes_counted);
                    *bytes_counted = 0;
                    sub_bytes_total(*total_registered);
                    *total_registered = 0;
                    DownloadError::retryable(format!("{url}: HTTP 206 missing Content-Range"))
                })?;
            let Some(range_total) = parse_content_range_total(cr, existing) else {
                let _ = std::fs::remove_file(part_path);
                sub_bytes_done(*bytes_counted);
                *bytes_counted = 0;
                sub_bytes_total(*total_registered);
                *total_registered = 0;
                return Err(DownloadError::retryable(format!(
                    "{url}: unexpected Content-Range '{cr}' (expected 'bytes {existing}-...')"
                )));
            };
            let expected_total = range_total
                .or_else(|| resp_content_len.map(|cl| existing.saturating_add(cl)));
            if *total_registered == 0 {
                if let Some(rem) = expected_total
                    .map(|t| t.saturating_sub(existing))
                    .or(resp_content_len)
                {
                    BYTES_TOTAL.fetch_add(rem, Ordering::Relaxed);
                    *total_registered = rem;
                }
            }
            let file = OpenOptions::new()
                .create(true)
                .append(true)
                .open(part_path)
                .map_err(|e| DownloadError::fatal(format!("{}: {e}", part_path.display())))?;
            (file, existing, expected_total)
        }
        200 => {
            if existing > 0 {
                sub_bytes_done(*bytes_counted);
                *bytes_counted = 0;
                sub_bytes_total(*total_registered);
                *total_registered = 0;
            }
            if *total_registered == 0 {
                if let Some(len) = resp_content_len {
                    BYTES_TOTAL.fetch_add(len, Ordering::Relaxed);
                    *total_registered = len;
                }
            }
            let file = OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(part_path)
                .map_err(|e| DownloadError::fatal(format!("{}: {e}", part_path.display())))?;
            (file, 0u64, resp_content_len)
        }
        other => {
            return Err(DownloadError {
                message: format!("{url}: unexpected HTTP {other}"),
                retryable: is_transient_status(other),
            });
        }
    };

    let mut writer = BufWriter::with_capacity(STREAM_BUF_SIZE, file);
    let mut reader = resp.body_mut().as_reader();
    let mut buf = vec![0u8; STREAM_BUF_SIZE];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                writer
                    .write_all(&buf[..n])
                    .map_err(|e| DownloadError::fatal(format!("{}: {e}", part_path.display())))?;
                cur_len += n as u64;
                BYTES_DONE.fetch_add(n as u64, Ordering::Relaxed);
                *bytes_counted += n as u64;
                if cur_len > (1 << 30) {
                    let _ = writer.flush();
                    return Err(DownloadError::fatal(format!(
                        "{url}: response exceeded 1 GiB limit"
                    )));
                }
            }
            Err(e) => {
                let _ = writer.flush();
                return Err(DownloadError::retryable(format!("{url}: {e}")));
            }
        }
    }
    writer
        .flush()
        .map_err(|e| DownloadError::fatal(format!("{}: {e}", part_path.display())))?;
    if let Some(expected) = expected_total {
        if cur_len < expected {
            return Err(DownloadError::retryable(format!(
                "{url}: premature EOF ({cur_len}/{expected} bytes)"
            )));
        }
    }
    Ok(())
}

fn format_retry_progress(label: &str, next_attempt: u32, partial_bytes: u64) -> String {
    if partial_bytes > 0 {
        format!(
            "Retrying {label} ({next_attempt}/{MAX_PACKAGE_ATTEMPTS}, {:.1} MB)…",
            partial_bytes as f64 / 1_048_576.0
        )
    } else {
        format!("Retrying {label} ({next_attempt}/{MAX_PACKAGE_ATTEMPTS})…")
    }
}

fn download_and_unpack_with_retry_impl<F, S>(
    agent: &ureq::Agent,
    url: &str,
    label: &str,
    part_path: &Path,
    progress: &(dyn Fn(&str) + Sync),
    mut sleep_fn: S,
    mut unpack: F,
) -> Result<(), String>
where
    F: FnMut(&mut File) -> Result<(), String>,
    S: FnMut(Duration),
{
    let mut total_registered = 0u64;
    let mut bytes_counted = 0u64;
    let mut last_err = String::new();
    for attempt in 1..=MAX_PACKAGE_ATTEMPTS {
        let force_close = true;
        if attempt > 1 {
            let existing = std::fs::metadata(part_path).map(|m| m.len()).unwrap_or(0);
            if existing > 0 {
                progress(&format!(
                    "Resuming {label} ({attempt}/{MAX_PACKAGE_ATTEMPTS}, {:.1} MB)…",
                    existing as f64 / 1_048_576.0
                ));
            }
        }
        if let Err(err) = download_to_part_once(
            agent,
            url,
            part_path,
            force_close,
            &mut total_registered,
            &mut bytes_counted,
        ) {
            // Preserve .part file across transient network failures so the next
            // attempt resumes via HTTP Range.
            last_err = err.message;
            if err.retryable && attempt < MAX_PACKAGE_ATTEMPTS {
                let partial_bytes = std::fs::metadata(part_path).map(|m| m.len()).unwrap_or(0);
                progress(&format_retry_progress(label, attempt + 1, partial_bytes));
                sleep_fn(retry_backoff_delay(attempt));
                continue;
            }
            return Err(last_err);
        }

        let unpack_res = File::open(part_path)
            .map_err(|e| format!("{}: {e}", part_path.display()))
            .and_then(|mut file| unpack(&mut file));
        match unpack_res {
            Ok(()) => return Ok(()),
            Err(e) => {
                // Corrupt or truncated archive on disk: discard .part before retrying.
                let _ = std::fs::remove_file(part_path);
                sub_bytes_done(bytes_counted);
                bytes_counted = 0;
                sub_bytes_total(total_registered);
                total_registered = 0;
                last_err = e;
                if attempt < MAX_PACKAGE_ATTEMPTS {
                    progress(&format_retry_progress(label, attempt + 1, 0));
                    sleep_fn(retry_backoff_delay(attempt));
                    continue;
                }
                return Err(last_err);
            }
        }
    }
    Err(last_err)
}

fn download_and_unpack_with_retry<F>(
    agent: &ureq::Agent,
    url: &str,
    label: &str,
    part_path: &Path,
    progress: &(dyn Fn(&str) + Sync),
    unpack: F,
) -> Result<(), String>
where
    F: FnMut(&mut File) -> Result<(), String>,
{
    download_and_unpack_with_retry_impl(
        agent,
        url,
        label,
        part_path,
        progress,
        std::thread::sleep,
        unpack,
    )
}

fn get_once(
    agent: &ureq::Agent,
    url: &str,
    range: Option<(u64, u64)>,
) -> Result<Vec<u8>, DownloadError> {
    let mut req = agent.get(url).header("Connection", "close");
    if let Some((a, b)) = range {
        req = req.header("Range", &format!("bytes={a}-{b}"));
    }
    let mut resp = req.call().map_err(|e| DownloadError {
        retryable: is_transient_ureq_error(&e),
        message: format!("{url}: {e}"),
    })?;
    if range.is_some() && resp.status().as_u16() != 206 {
        let code = resp.status().as_u16();
        return Err(DownloadError {
            message: format!("{url}: no range support (HTTP {code})"),
            retryable: is_transient_status(code),
        });
    }
    let expected_len = resp
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    if let Some(len) = expected_len {
        BYTES_TOTAL.fetch_add(len, Ordering::Relaxed);
    }
    let mut reader = resp.body_mut().as_reader();
    let mut out = Vec::new();
    let mut buf = [0u8; 32 * 1024];
    loop {
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                out.extend_from_slice(&buf[..n]);
                BYTES_DONE.fetch_add(n as u64, Ordering::Relaxed);
                if out.len() > (1 << 30) {
                    return Err(DownloadError::fatal(format!(
                        "{url}: response exceeded 1 GiB limit"
                    )));
                }
            }
            Err(e) => {
                sub_bytes_done(out.len() as u64);
                if let Some(len) = expected_len {
                    sub_bytes_total(len);
                }
                return Err(DownloadError::retryable(format!("{url}: {e}")));
            }
        }
    }
    if let Some(expected) = expected_len {
        if (out.len() as u64) < expected {
            sub_bytes_done(out.len() as u64);
            sub_bytes_total(expected);
            return Err(DownloadError::retryable(format!(
                "{url}: premature EOF ({}/{expected} bytes)",
                out.len()
            )));
        }
    }
    Ok(out)
}

fn get(agent: &ureq::Agent, url: &str, range: Option<(u64, u64)>) -> Result<Vec<u8>, String> {
    let mut last_err = String::new();
    for attempt in 1..=MAX_PACKAGE_ATTEMPTS {
        match get_once(agent, url, range) {
            Ok(bytes) => return Ok(bytes),
            Err(err) => {
                last_err = err.message;
                if err.retryable && attempt < MAX_PACKAGE_ATTEMPTS {
                    std::thread::sleep(retry_backoff_delay(attempt));
                    continue;
                }
                return Err(last_err);
            }
        }
    }
    Err(last_err)
}

fn content_length_once(agent: &ureq::Agent, url: &str) -> Result<u64, DownloadError> {
    let resp = agent
        .head(url)
        .header("Connection", "close")
        .call()
        .map_err(|e| DownloadError {
            retryable: is_transient_ureq_error(&e),
            message: format!("{url}: {e}"),
        })?;
    resp.headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse().ok())
        .ok_or_else(|| DownloadError::fatal(format!("{url}: no Content-Length")))
}

fn content_length(agent: &ureq::Agent, url: &str) -> Result<u64, String> {
    let mut last_err = String::new();
    for attempt in 1..=MAX_PACKAGE_ATTEMPTS {
        match content_length_once(agent, url) {
            Ok(len) => return Ok(len),
            Err(err) => {
                last_err = err.message;
                if err.retryable && attempt < MAX_PACKAGE_ATTEMPTS {
                    std::thread::sleep(retry_backoff_delay(attempt));
                    continue;
                }
                return Err(last_err);
            }
        }
    }
    Err(last_err)
}

/// Download and unpack everything. Returns the Studio version installed.
/// `progress` gets one line per step.
/// Studio 0.533 (June 2022), the last build whose sounds package has the
/// classic death sound `uuhhh.mp3` ("Oof"); later Studios play a replacement.
const CLASSIC_OOF_PKG: &str = "version-58ed123c874e44c1-content-sounds.zip";

/// Where rustudio keeps the classic Oof it fetched from Roblox's CDN (its own
/// data folder: never inside a Studio install, never in the repo).
pub fn classic_oof() -> PathBuf {
    crate::paths::data().join("rustudio/classic-sounds/uuhhh.mp3")
}

/// Fetch the classic Oof in the background, once, unless it is already here.
pub fn fetch_classic_oof_once() {
    static STARTED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    // (RUSTUDIO_NO_STUDIO_FETCH or the rustudio option turns it off)
    if cfg!(test)
        || !crate::rustudio_settings::classic_death_sound_fetch()
        || classic_oof().is_file()
        || STARTED.swap(true, std::sync::atomic::Ordering::AcqRel)
    {
        return;
    }
    let _ = std::thread::Builder::new().name("classic-oof".into()).spawn(|| {
        let dest = classic_oof();
        let got = fetch_one(&agent(), &format!("{CDN}/{CLASSIC_OOF_PKG}"), "uuhhh.mp3").and_then(|data| {
            let dir = dest.parent().ok_or("bad data dir")?;
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
            let tmp = dir.join(".uuhhh.mp3.part");
            std::fs::write(&tmp, &data).map_err(|e| e.to_string())?;
            std::fs::rename(&tmp, &dest).map_err(|e| e.to_string())
        });
        if let Err(e) = got {
            post(true, format!("Couldn't fetch the classic death sound (Studio plays its replacement meanwhile): {e}"));
        }
    });
}

fn studio_version(version: &str) -> Option<&str> {
    version.strip_prefix("version-")
        .filter(|suffix| !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_alphanumeric()))
        .map(|_| version)
}

fn has_view_selector(root: &Path) -> bool {
    root.join("StudioContent/models/ViewSelector/Basic.mesh").is_file()
        && ["back", "bottom", "front", "left", "right", "top"].iter().all(|face| {
            ["", "_hover"].iter().all(|suffix| {
                root.join(format!("StudioContent/textures/ViewSelector/{face}{suffix}.png")).is_file()
            })
        })
}

fn install_view_selector(agent: &ureq::Agent, version: &str, root: &Path, progress: &(dyn Fn(&str) + Sync)) -> Result<(), String> {
    // Publish the body last so the renderer can pick up the complete cube.
    let vs_textures_ready = ["front", "back", "left", "right", "top", "bottom"].iter().all(|face| {
        ["", "_hover"].iter().all(|suffix| {
            root.join(format!("StudioContent/textures/ViewSelector/{face}{suffix}.png")).is_file()
        })
    });
    for kind in ["textures", "models"] {
        if kind == "textures" && vs_textures_ready {
            continue;
        }
        let pkg = format!("studiocontent-{kind}.zip");
        let url = format!("{CDN}/{version}-{pkg}");
        let part_path = root.join(format!(".part-{pkg}"));
        let dest_dir = root.join("StudioContent").join(kind);
        download_and_unpack_with_retry(agent, &url, &pkg, &part_path, progress, |file| {
            let zip = Zip::parse_file(file).map_err(|e| format!("{url}: {e}"))?;
            for entry in &zip.entries {
                let Some((dir, name)) = entry.name.split_once(['\\', '/']) else { continue };
                if dir != "ViewSelector" || name.is_empty() || name.contains(['\\', '/']) {
                    continue;
                }
                let data = Zip::read_entry_file(file, entry)
                    .map_err(|e| format!("{url} {}: {e}", entry.name))?;
                write_file(&dest_dir, &entry.name, &data)?;
            }
            Ok(())
        })?;
        let _ = std::fs::remove_file(&part_path);
    }
    has_view_selector(root).then_some(()).ok_or_else(|| "Studio packages are missing View Selector files".into())
}

const LUA_PACKAGE_REQUIRED_FILES: &[&str] = &[
    "Packages/_Index/BuilderIcons/BuilderIcons/BuilderIcons.json",
    "Packages/_Index/BuilderIcons/BuilderIcons/Font/BuilderIcons-Regular.ttf",
    "Packages/_Index/BuilderIcons/BuilderIcons/Font/BuilderIcons-Filled.ttf",
    "Packages/_Index/FoundationImages/FoundationImages/SpriteSheets/img_set_1x_4.png",
];

fn is_lua_package_asset(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.ends_with(".png")
        || lower.ends_with(".ttf")
        || lower.ends_with(".otf")
        || lower.ends_with(".dds")
        || lower.ends_with(".webp")
        || lower.ends_with("buildericons.json")
}

fn has_lua_package_assets(root: &Path) -> bool {
    LUA_PACKAGE_REQUIRED_FILES
        .iter()
        .all(|rel| root.join("ExtraContent/LuaPackages").join(rel).is_file())
}

fn install_lua_package_assets(agent: &ureq::Agent, version: &str, root: &Path, progress: &(dyn Fn(&str) + Sync)) -> Result<(), String> {
    let pkg = "extracontent-luapackages.zip";
    let url = format!("{CDN}/{version}-{pkg}");
    let part_path = root.join(format!(".part-{pkg}"));
    let base = root.join("ExtraContent/LuaPackages");
    download_and_unpack_with_retry(agent, &url, pkg, &part_path, progress, |file| {
        let zip = Zip::parse_file(file).map_err(|e| format!("{url}: {e}"))?;
        for e in &zip.entries {
            if e.name.ends_with(['/', '\\']) || !is_lua_package_asset(&e.name) {
                continue;
            }
            let data = Zip::read_entry_file(file, e)
                .map_err(|err| format!("{url} {}: {err}", e.name))?;
            write_file(&base, &e.name, &data)?;
        }
        Ok(())
    })?;
    let _ = std::fs::remove_file(&part_path);
    has_lua_package_assets(root)
        .then_some(())
        .ok_or_else(|| "Studio packages are missing LuaPackages UI assets".into())
}

fn has_studio_ui_textures(root: &Path) -> bool {
    root.join("content/studio_svg_textures/Shared/Utility/Dark/Standard/RadioOn.png").is_file()
        && root.join("StudioContent/textures/StudioToolbox/RoundedBackground.png").is_file()
}

fn install_studio_ui_textures(agent: &ureq::Agent, version: &str, root: &Path, progress: &(dyn Fn(&str) + Sync)) -> Result<(), String> {
    for (pkg, sub) in [
        ("content-studio_svg_textures.zip", "content/studio_svg_textures"),
        ("studiocontent-textures.zip", "StudioContent/textures"),
    ] {
        let url = format!("{CDN}/{version}-{pkg}");
        let part_path = root.join(format!(".part-{pkg}"));
        let base = root.join(sub);
        download_and_unpack_with_retry(agent, &url, pkg, &part_path, progress, |file| {
            let zip = Zip::parse_file(file).map_err(|e| format!("{url}: {e}"))?;
            for e in &zip.entries {
                if e.name.ends_with(['/', '\\']) {
                    continue;
                }
                let data = Zip::read_entry_file(file, e)
                    .map_err(|err| format!("{url} {}: {err}", e.name))?;
                write_file(&base, &e.name, &data)?;
            }
            Ok(())
        })?;
        let _ = std::fs::remove_file(&part_path);
    }
    has_studio_ui_textures(root)
        .then_some(())
        .ok_or_else(|| "Studio packages are missing Studio UI textures".into())
}

/// If `.studio-partial/.version` already contains a valid `version-*` stamp
/// and at least one `.done-*` marker is present, pin to that in-progress
/// version so retries never wipe completed packages 1–13/14 when Roblox
/// publishes a newer Studio build mid-download.
fn pinned_partial_version(partial: &Path) -> Option<(String, String)> {
    let raw = std::fs::read_to_string(partial.join(".version")).ok()?;
    let trimmed = raw.trim();
    let mut parts = trimmed.split_whitespace();
    let ver = parts.next().and_then(studio_version)?;
    let rev = parts.next();
    if let Some(r) = rev {
        if r != CONTENT_REVISION {
            return None;
        }
    }
    let has_done = std::fs::read_dir(partial)
        .ok()?
        .flatten()
        .any(|e| e.file_name().to_string_lossy().starts_with(".done-"));
    if has_done {
        Some((ver.to_owned(), format!("{ver} {CONTENT_REVISION}")))
    } else {
        None
    }
}

pub fn install(progress: &(dyn Fn(&str) + Sync)) -> Result<String, String> {
    let agent = agent();
    let meta = meta_agent();
    let dest = install_dir();
    let parent = dest.parent().ok_or("bad install dir")?;
    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let partial = parent.join(".studio-partial");

    let (version, stamp, resuming_partial) = if let Some((pinned_ver, pinned_stamp)) = pinned_partial_version(&partial) {
        progress(&format!("Resuming Studio ({pinned_ver})"));
        (pinned_ver, pinned_stamp, true)
    } else {
        let v: serde_json::Value = serde_json::from_slice(&get(&meta, VERSION_URL, None)?)
            .map_err(|e| format!("version answer: {e}"))?;
        let version = v["clientVersionUpload"]
            .as_str()
            .and_then(studio_version)
            .ok_or("version answer has no clientVersionUpload")?
            .to_string();
        progress(&format!("Studio {} ({version})", v["version"].as_str().unwrap_or("?")));

        let stamp = format!("{version} {CONTENT_REVISION}");
        if std::fs::read_to_string(dest.join(MARKER)).is_ok_and(|s| s.trim() == stamp) {
            install_missing_packages(&agent, &version, &dest, progress)?;
            if !has_view_selector(&dest) {
                progress("downloading Studio View Selector");
                install_view_selector(&agent, &version, &dest, progress)?;
            }
            if !has_lua_package_assets(&dest) {
                progress("downloading Studio LuaPackages UI assets");
                install_lua_package_assets(&agent, &version, &dest, progress)?;
            }
            if !has_studio_ui_textures(&dest) {
                progress("downloading Studio UI textures");
                install_studio_ui_textures(&agent, &version, &dest, progress)?;
            }
            progress("already installed");
            return Ok(version);
        }

        // The download goes on where an earlier run stopped (a phone's app is
        // killed when it leaves the screen for a while; a flaky connection): the
        // unpacked packages stay in one partial folder, each marked when whole,
        // until the whole content is there. Another Studio version starts over
        // only when no packages have completed yet.
        let same_partial = std::fs::read_to_string(partial.join(".version"))
            .is_ok_and(|s| s.trim() == stamp);
        if !same_partial {
            let _ = std::fs::remove_dir_all(&partial);
        }
        (version, stamp, same_partial)
    };

    std::fs::create_dir_all(&partial).map_err(|e| e.to_string())?;
    write_marker_atomic(&partial.join(".version"), &format!("{stamp}\n"))?;

    // The packages a few at a time (each streams directly to disk via .part-{pkg}
    // so three in flight stay well within memory even for large packages).
    let result = (|| -> Result<(), String> {
        let total = PACKAGES.len();
        if resuming_partial {
            PACKAGES_DONE.store(0, Ordering::Relaxed);
            PACKAGES_TOTAL.store(total as u32, Ordering::Relaxed);
        } else {
            reset_progress(total as u32);
        }
        let next = std::sync::atomic::AtomicUsize::new(0);
        let failed: Mutex<Option<String>> = Mutex::new(None);
        std::thread::scope(|scope| {
            for _ in 0..PARALLEL_PACKAGES.min(total) {
                scope.spawn(|| loop {
                    let n = next.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let Some((pkg, sub)) = PACKAGES.get(n) else { return };
                    if failed.lock().map(|f| f.is_some()).unwrap_or(true) {
                        return;
                    }
                    let done = partial.join(format!(".done-{pkg}"));
                    if done.is_file() {
                        PACKAGES_DONE.fetch_add(1, Ordering::Relaxed);
                        continue;
                    }
                    progress(&format!("downloading {pkg} ({}/{total})", n + 1));
                    if let Err(e) = install_package(&agent, &version, pkg, &partial.join(sub), &done, progress) {
                        if let Ok(mut f) = failed.lock() {
                            f.get_or_insert(e);
                        }
                        return;
                    }
                    PACKAGES_DONE.fetch_add(1, Ordering::Relaxed);
                });
            }
        });
        if let Some(e) = failed.lock().ok().and_then(|mut f| f.take()) {
            return Err(e);
        }
        // (the retired textures and the View Selector come after the
        // install: `install_extras`)
        if !has_lua_package_assets(&partial) {
            progress("downloading Studio LuaPackages UI assets");
            install_lua_package_assets(&agent, &version, &partial, progress)?;
        }
        if !has_studio_ui_textures(&partial) {
            progress("downloading Studio UI textures");
            install_studio_ui_textures(&agent, &version, &partial, progress)?;
        }
        for (pkg, file) in SINGLE_FILES {
            if partial.join(file).is_file() {
                continue;
            }
            progress(&format!("fetching {file} from {pkg}"));
            let url = format!("{CDN}/{version}-{pkg}");
            let data = fetch_one(&agent, &url, file)?;
            write_file(&partial, file, &data)?;
        }
        std::fs::write(partial.join(MARKER), format!("{stamp}\n")).map_err(|e| e.to_string())
    })();
    // (An error leaves the partial folder for the next attempt.)
    result?;
    if let Ok(rd) = std::fs::read_dir(&partial) {
        for e in rd.flatten() {
            let n = e.file_name();
            let lossy = n.to_string_lossy();
            if n == ".version" || lossy.starts_with(".done-") || lossy.starts_with(".part-") {
                let _ = std::fs::remove_file(e.path());
            }
        }
    }
    let _ = std::fs::remove_dir_all(&dest);
    std::fs::rename(&partial, &dest).map_err(|e| format!("{}: {e}", dest.display()))?;
    progress(&format!("installed in {}", dest.display()));
    // Play has what it needs from here (character, player scripts, fonts,
    // textures). What follows is the editor's finish, which may take a
    // while on a slow connection and a hundred requests: it mustn't keep
    // Play waiting, and a failure in it is made good at the next start
    // (`spawn_background_install_if_missing` for the View Selector; a
    // retired texture is fetched by id when a place asks for it,
    // assets.rs `legacy_content`).
    progress("ready: Play now uses Roblox's default character and player scripts; the rest (retired textures, the View Selector) is fetched in the background");
    install_extras(&agent, &version, &dest, progress);
    Ok(version)
}

/// How many packages are downloaded at once (fewer on Android to avoid
/// starving sockets on slow cellular networks).
#[cfg(target_os = "android")]
const PARALLEL_PACKAGES: usize = 2;
#[cfg(not(target_os = "android"))]
const PARALLEL_PACKAGES: usize = 3;
/// How many retired textures are fetched at once.
const PARALLEL_LEGACY: usize = 2;

/// One package: streamed to `.part-{pkg}` with Range resume and retries,
/// unpacked directly from `File`, `done` written atomically, then `.part-{pkg}` removed.
fn install_package(
    agent: &ureq::Agent,
    version: &str,
    pkg: &str,
    into: &Path,
    done: &Path,
    progress: &(dyn Fn(&str) + Sync),
) -> Result<(), String> {
    let url = format!("{CDN}/{version}-{pkg}");
    let part_path = done.parent().unwrap_or(into).join(format!(".part-{pkg}"));
    download_and_unpack_with_retry(agent, &url, pkg, &part_path, progress, |file| {
        let zip = Zip::parse_file(file).map_err(|e| format!("{pkg}: {e}"))?;
        for e in &zip.entries {
            if e.name.ends_with(['/', '\\']) {
                continue;
            }
            let data = Zip::read_entry_file(file, e)
                .map_err(|err| format!("{pkg} {}: {err}", e.name))?;
            write_file(into, &e.name, &data)?;
        }
        Ok(())
    })?;
    write_marker_atomic(done, "")?;
    let _ = std::fs::remove_file(&part_path);
    Ok(())
}

/// The editor's extras, into an installed `root`: the retired textures
/// Studio resolves through LegacyContentTable (materialized so file-based
/// consumers find them), and the View Selector cube. Best effort: what
/// fails is said and left for the next start.
fn install_extras(agent: &ureq::Agent, version: &str, root: &Path, progress: &(dyn Fn(&str) + Sync)) {
    let legacy: Vec<(&str, &str)> = include_str!("../../../assets/legacy-content.tsv")
        .lines()
        .filter_map(|line| line.split_once('\t'))
        .filter(|(path, _)| path.starts_with("textures/") && !root.join("content").join(path).is_file())
        .collect();
    if !legacy.is_empty() {
        progress(&format!("fetching {} retired textures", legacy.len()));
        let next = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..PARALLEL_LEGACY.min(legacy.len()) {
                scope.spawn(|| loop {
                    let n = next.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    let Some((path, id)) = legacy.get(n) else { return };
                    progress(&format!("fetching legacy {path}"));
                    let Ok(id) = id.trim().parse::<u64>() else {
                        progress(&format!("legacy texture {path}: bad id"));
                        continue;
                    };
                    match crate::assets::remote_cached(id) {
                        Ok(bytes) => {
                            if let Err(e) = write_file(&root.join("content"), path, &bytes) {
                                progress(&format!("legacy {path}: {e}"));
                            }
                        }
                        // Some retired entries have also been removed from
                        // asset delivery; a place that wants one asks by id.
                        Err(e) => progress(&format!("legacy {path} unavailable: {e}")),
                    }
                });
            }
        });
    }
    if !has_view_selector(root) {
        progress("downloading Studio View Selector");
        if let Err(e) = install_view_selector(agent, version, root, progress) {
            progress(&format!("couldn't download Studio's View Selector ({e}); the next start tries again"));
        }
    }
}

/// Write `name` (a zip path, `\` or `/` separated) under `root`, refusing
/// anything that would land outside it.
fn write_file(root: &Path, name: &str, data: &[u8]) -> Result<(), String> {
    let mut path = root.to_path_buf();
    for part in name.split(['\\', '/']) {
        match part {
            "" | "." => {}
            ".." => return Err(format!("unsafe path in package: {name}")),
            p if p.contains(':') => return Err(format!("unsafe path in package: {name}")),
            p => path.push(p),
        }
    }
    if path == root {
        return Ok(());
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    let tmp = path.with_extension("rustudio_tmp");
    std::fs::write(&tmp, data).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("{}: {e}", path.display())
    })
}

/// One file out of a remote zip: the end record, the central directory and
/// that one entry, by range requests.
fn fetch_one(agent: &ureq::Agent, url: &str, file: &str) -> Result<Vec<u8>, String> {
    let mut out = fetch_many(agent, url, &[file])?;
    Ok(out.remove(0).1)
}

/// Several files out of a remote zip, reading the central directory once.
fn fetch_many<'a>(agent: &ureq::Agent, url: &str, files: &[&'a str]) -> Result<Vec<(&'a str, Vec<u8>)>, String> {
    let size = content_length(&meta_agent(), url)?;
    let tail_len = size.min(65_536 + 22);
    let tail = get(agent, url, Some((size - tail_len, size - 1)))?;
    let (cd_off, cd_len) = Zip::end_record(&tail).map_err(|e| format!("{url}: {e}"))?;
    let cd = get(agent, url, Some((cd_off, cd_off + cd_len - 1)))?;
    let entries = Zip::central(&cd).map_err(|e| format!("{url}: {e}"))?;
    let mut out = Vec::with_capacity(files.len());
    for &file in files {
        let want = file.trim_start_matches(['\\', '/']).replace('\\', "/");
        let e = entries
            .iter()
            .find(|e| {
                e.name
                    .trim_start_matches(['\\', '/'])
                    .replace('\\', "/")
                    .eq_ignore_ascii_case(&want)
            })
            .ok_or_else(|| format!("{file} not in {url}"))?;
        // Local header (30 bytes + name + extra) then the data; read generously.
        let span = 30 + 1024 + e.comp_size;
        let chunk = get(agent, url, Some((e.offset, (e.offset + span).min(size) - 1)))?;
        let mut local = e.clone();
        local.offset = 0;
        out.push((file, Zip::read_entry(&chunk, &local)?));
    }
    Ok(out)
}

#[derive(Clone, Debug)]
struct Entry {
    name: String,
    method: u16,
    crc: u32,
    comp_size: u64,
    size: u64,
    offset: u64,
}

/// A minimal zip reader (stored + deflate, no zip64): enough for Roblox's
/// deployment packages.
struct Zip {
    entries: Vec<Entry>,
}

fn u16_at(b: &[u8], i: usize) -> Result<u16, String> {
    b.get(i..i + 2).map(|s| u16::from_le_bytes([s[0], s[1]])).ok_or_else(|| "truncated zip".into())
}
fn u32_at(b: &[u8], i: usize) -> Result<u32, String> {
    b.get(i..i + 4)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
        .ok_or_else(|| "truncated zip".into())
}

impl Zip {
    #[allow(dead_code)]
    fn parse(bytes: &[u8]) -> Result<Zip, String> {
        let (off, len) = Self::end_record(bytes)?;
        let cd = bytes
            .get(off as usize..(off + len) as usize)
            .ok_or("central directory out of range")?;
        Ok(Zip { entries: Self::central(cd)? })
    }

    fn parse_file(file: &mut File) -> Result<Zip, String> {
        let size = file
            .seek(SeekFrom::End(0))
            .map_err(|e| format!("seek zip: {e}"))?;
        let tail_len = size.min(65_536 + 22);
        file.seek(SeekFrom::Start(size - tail_len))
            .map_err(|e| format!("seek zip tail: {e}"))?;
        let mut tail = vec![0u8; tail_len as usize];
        file.read_exact(&mut tail)
            .map_err(|e| format!("read zip tail: {e}"))?;
        let (off, len) = Self::end_record(&tail)?;
        if off.checked_add(len).is_none_or(|end| end > size) {
            return Err("central directory out of range".into());
        }
        file.seek(SeekFrom::Start(off))
            .map_err(|e| format!("seek central directory: {e}"))?;
        let mut cd = vec![0u8; len as usize];
        file.read_exact(&mut cd)
            .map_err(|e| format!("read central directory: {e}"))?;
        Ok(Zip { entries: Self::central(&cd)? })
    }

    /// (central directory offset, length) from the tail of a zip.
    fn end_record(tail: &[u8]) -> Result<(u64, u64), String> {
        let pos = tail
            .windows(4)
            .rposition(|w| w == b"PK\x05\x06")
            .ok_or("no zip end record")?;
        let len = u32_at(tail, pos + 12)? as u64;
        let off = u32_at(tail, pos + 16)? as u64;
        if len == 0xFFFF_FFFF || off == 0xFFFF_FFFF {
            return Err("zip64 not supported".into());
        }
        Ok((off, len))
    }

    fn central(cd: &[u8]) -> Result<Vec<Entry>, String> {
        let mut out = Vec::new();
        let mut p = 0;
        while p + 46 <= cd.len() && &cd[p..p + 4] == b"PK\x01\x02" {
            let method = u16_at(cd, p + 10)?;
            let crc = u32_at(cd, p + 16)?;
            let comp_size = u32_at(cd, p + 20)? as u64;
            let size = u32_at(cd, p + 24)? as u64;
            let nl = u16_at(cd, p + 28)? as usize;
            let el = u16_at(cd, p + 30)? as usize;
            let cl = u16_at(cd, p + 32)? as usize;
            let offset = u32_at(cd, p + 42)? as u64;
            let name = cd.get(p + 46..p + 46 + nl).ok_or("truncated zip")?;
            out.push(Entry {
                name: String::from_utf8_lossy(name).into_owned(),
                method,
                crc,
                comp_size,
                size,
                offset,
            });
            p += 46 + nl + el + cl;
        }
        Ok(out)
    }

    #[allow(dead_code)]
    fn read(&self, bytes: &[u8], e: &Entry) -> Result<Vec<u8>, String> {
        Self::read_entry(bytes, e)
    }

    fn read_entry_file(file: &mut File, e: &Entry) -> Result<Vec<u8>, String> {
        file.seek(SeekFrom::Start(e.offset))
            .map_err(|err| format!("seek local header: {err}"))?;
        let mut hdr = [0u8; 30];
        file.read_exact(&mut hdr)
            .map_err(|err| format!("read local header: {err}"))?;
        if &hdr[0..4] != b"PK\x03\x04" {
            return Err("bad local header".into());
        }
        let nl = u16_at(&hdr, 26)? as u64;
        let el = u16_at(&hdr, 28)? as u64;
        let start = e
            .offset
            .checked_add(30)
            .and_then(|v| v.checked_add(nl))
            .and_then(|v| v.checked_add(el))
            .ok_or("entry data out of range")?;
        file.seek(SeekFrom::Start(start))
            .map_err(|err| format!("seek entry data: {err}"))?;
        let mut limited = Read::take(file, e.comp_size);
        let cap = (e.size as usize).min(64 * 1024 * 1024);
        let data = match e.method {
            0 => {
                let mut out = Vec::with_capacity(cap);
                limited
                    .read_to_end(&mut out)
                    .map_err(|err| format!("read stored entry: {err}"))?;
                if out.len() as u64 != e.comp_size {
                    return Err("entry data out of range".into());
                }
                out
            }
            8 => {
                let mut out = Vec::with_capacity(cap);
                flate2::read::DeflateDecoder::new(limited)
                    .read_to_end(&mut out)
                    .map_err(|err| format!("inflate: {err}"))?;
                out
            }
            m => return Err(format!("compression method {m} not supported")),
        };
        let mut crc = flate2::Crc::new();
        crc.update(&data);
        if data.len() as u64 != e.size || crc.sum() != e.crc {
            return Err("checksum mismatch".into());
        }
        Ok(data)
    }

    /// The entry's data, given bytes where its local header starts at `e.offset`.
    fn read_entry(bytes: &[u8], e: &Entry) -> Result<Vec<u8>, String> {
        let h = e.offset as usize;
        if bytes.get(h..h + 4) != Some(b"PK\x03\x04") {
            return Err("bad local header".into());
        }
        let nl = u16_at(bytes, h + 26)? as usize;
        let el = u16_at(bytes, h + 28)? as usize;
        let start = h + 30 + nl + el;
        let comp = bytes
            .get(start..start + e.comp_size as usize)
            .ok_or("entry data out of range")?;
        let data = match e.method {
            0 => comp.to_vec(),
            8 => {
                let mut out = Vec::with_capacity(e.size as usize);
                flate2::read::DeflateDecoder::new(comp)
                    .read_to_end(&mut out)
                    .map_err(|err| format!("inflate: {err}"))?;
                out
            }
            m => return Err(format!("compression method {m} not supported")),
        };
        let mut crc = flate2::Crc::new();
        crc.update(&data);
        if data.len() as u64 != e.size || crc.sum() != e.crc {
            return Err("checksum mismatch".into());
        }
        Ok(data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn refuses_escaping_paths() {
        let d = std::env::temp_dir().join(format!("rs-sc-test-{}", std::process::id()));
        assert!(write_file(&d, "..\\evil.txt", b"x").is_err());
        assert!(write_file(&d, "a/../../evil.txt", b"x").is_err());
        assert!(write_file(&d, "C:\\evil.txt", b"x").is_err());
        assert!(write_file(&d, "\\sub\\ok.txt", b"x").is_ok());
        assert!(d.join("sub/ok.txt").is_file());
        let _ = std::fs::remove_dir_all(&d);
    }

    fn build_stored_zip(entry_name: &str, content: &[u8]) -> Vec<u8> {
        let mut crc = flate2::Crc::new();
        crc.update(content);
        let crc_val = crc.sum();
        let name_bytes = entry_name.as_bytes();
        let size = content.len() as u32;

        let mut out = Vec::new();
        // Local file header
        out.extend_from_slice(b"PK\x03\x04");
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0u16.to_le_bytes()); // flags
        out.extend_from_slice(&0u16.to_le_bytes()); // method: stored
        out.extend_from_slice(&0u16.to_le_bytes()); // mod time
        out.extend_from_slice(&0u16.to_le_bytes()); // mod date
        out.extend_from_slice(&crc_val.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend_from_slice(name_bytes);
        out.extend_from_slice(content);

        let cd_offset = out.len() as u32;
        // Central directory header
        out.extend_from_slice(b"PK\x01\x02");
        out.extend_from_slice(&20u16.to_le_bytes()); // version made by
        out.extend_from_slice(&20u16.to_le_bytes()); // version needed
        out.extend_from_slice(&0u16.to_le_bytes()); // flags
        out.extend_from_slice(&0u16.to_le_bytes()); // method: stored
        out.extend_from_slice(&0u16.to_le_bytes()); // mod time
        out.extend_from_slice(&0u16.to_le_bytes()); // mod date
        out.extend_from_slice(&crc_val.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // extra len
        out.extend_from_slice(&0u16.to_le_bytes()); // comment len
        out.extend_from_slice(&0u16.to_le_bytes()); // disk start
        out.extend_from_slice(&0u16.to_le_bytes()); // internal attr
        out.extend_from_slice(&0u32.to_le_bytes()); // external attr
        out.extend_from_slice(&0u32.to_le_bytes()); // local header offset
        out.extend_from_slice(name_bytes);
        let cd_len = (out.len() as u32) - cd_offset;

        // End of central directory
        out.extend_from_slice(b"PK\x05\x06");
        out.extend_from_slice(&0u16.to_le_bytes()); // disk
        out.extend_from_slice(&0u16.to_le_bytes()); // cd disk
        out.extend_from_slice(&1u16.to_le_bytes()); // entries on disk
        out.extend_from_slice(&1u16.to_le_bytes()); // total entries
        out.extend_from_slice(&cd_len.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes()); // comment len
        out
    }

    fn read_http_request(stream: &mut std::net::TcpStream) -> String {
        let mut req = Vec::new();
        let mut buf = [0u8; 1024];
        loop {
            match stream.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    req.extend_from_slice(&buf[..n]);
                    if req.windows(4).any(|w| w == b"\r\n\r\n") {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        String::from_utf8_lossy(&req).into_owned()
    }

    fn extract_range_start(req: &str) -> Option<u64> {
        for line in req.lines() {
            let lower = line.to_ascii_lowercase();
            if let Some(rest) = lower.strip_prefix("range:") {
                let val = rest.trim();
                if let Some(bytes_spec) = val.strip_prefix("bytes=") {
                    if let Some((start, _)) = bytes_spec.split_once('-') {
                        return start.trim().parse::<u64>().ok();
                    }
                }
            }
        }
        None
    }

    fn test_agent() -> ureq::Agent {
        ureq::Agent::config_builder()
            .timeout_connect(Some(Duration::from_secs(5)))
            .timeout_recv_response(Some(Duration::from_secs(5)))
            .timeout_per_read(Some(Duration::from_secs(5)))
            .max_idle_connections_per_host(0)
            .build()
            .into()
    }

    fn unique_temp_part(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        std::env::temp_dir().join(format!("rs-sc-{tag}-{}-{nanos}.part", std::process::id()))
    }

    #[test]
    fn retry_backoff_schedule_is_exponential() {
        assert_eq!(retry_backoff_base(1), Duration::from_secs(1));
        assert_eq!(retry_backoff_base(2), Duration::from_secs(2));
        assert_eq!(retry_backoff_base(3), Duration::from_secs(4));
        assert_eq!(retry_backoff_base(4), Duration::from_secs(8));
        assert_eq!(retry_backoff_base(5), Duration::from_secs(8));
    }

    #[test]
    fn transient_error_classification_matches_network_and_5xx() {
        let peer_disc = ureq::Error::Io(std::io::Error::new(
            std::io::ErrorKind::UnexpectedEof,
            "Peer disconnected",
        ));
        let reset = ureq::Error::Io(std::io::Error::new(
            std::io::ErrorKind::ConnectionReset,
            "connection reset",
        ));
        assert!(is_transient_ureq_error(&peer_disc));
        assert!(is_transient_ureq_error(&reset));
        assert!(is_transient_ureq_error(&ureq::Error::ConnectionFailed));
        assert!(is_transient_ureq_error(&ureq::Error::HostNotFound));
        assert!(is_transient_ureq_error(&ureq::Error::StatusCode(500)));
        assert!(is_transient_ureq_error(&ureq::Error::StatusCode(502)));
        assert!(is_transient_ureq_error(&ureq::Error::StatusCode(503)));
        assert!(is_transient_ureq_error(&ureq::Error::StatusCode(408)));
        assert!(is_transient_ureq_error(&ureq::Error::StatusCode(416)));
        assert!(is_transient_ureq_error(&ureq::Error::StatusCode(429)));
        assert!(!is_transient_ureq_error(&ureq::Error::StatusCode(404)));
        assert!(!is_transient_ureq_error(&ureq::Error::StatusCode(403)));
        assert!(!is_transient_ureq_error(&ureq::Error::StatusCode(400)));
    }

    #[test]
    fn range_resume_recovers_from_mid_stream_peer_disconnect() {
        let payload = b"hello rustudio mobile range resume payload!".repeat(256);
        let zip_bytes = build_stored_zip("plugin.lua", &payload);
        let total = zip_bytes.len();
        let cut1 = total / 3;
        let cut2 = (total * 2) / 3;

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server_zip = zip_bytes.clone();

        let handle = std::thread::spawn(move || {
            let mut ranges_seen = Vec::new();
            for req_idx in 0..3 {
                let (mut stream, _) = listener.accept().unwrap();
                let req = read_http_request(&mut stream);
                let range_start = extract_range_start(&req);
                ranges_seen.push(range_start);
                match req_idx {
                    0 => {
                        let hdr = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n"
                        );
                        let _ = stream.write_all(hdr.as_bytes());
                        let _ = stream.write_all(&server_zip[..cut1]);
                        let _ = stream.flush();
                        // Abruptly drop socket to simulate Peer disconnected mid-download
                    }
                    1 => {
                        let start = range_start.unwrap() as usize;
                        let rem = total - start;
                        let hdr = format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{}/{total}\r\nContent-Length: {rem}\r\nConnection: close\r\n\r\n",
                            total - 1
                        );
                        let _ = stream.write_all(hdr.as_bytes());
                        let _ = stream.write_all(&server_zip[start..cut2]);
                        let _ = stream.flush();
                        // Drop a second time mid-resume
                    }
                    2 => {
                        let start = range_start.unwrap() as usize;
                        let rem = total - start;
                        let hdr = format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{}/{total}\r\nContent-Length: {rem}\r\nConnection: close\r\n\r\n",
                            total - 1
                        );
                        let _ = stream.write_all(hdr.as_bytes());
                        let _ = stream.write_all(&server_zip[start..]);
                        let _ = stream.flush();
                    }
                    _ => unreachable!(),
                }
            }
            ranges_seen
        });

        let part_path = unique_temp_part("resume");
        let url = format!("http://{addr}/BuiltInPlugins.zip");
        let progress_msgs: Mutex<Vec<String>> = Mutex::new(Vec::new());
        let mut sleeps = Vec::new();
        let mut unpacked = Vec::new();

        let res = download_and_unpack_with_retry_impl(
            &test_agent(),
            &url,
            "BuiltInPlugins.zip",
            &part_path,
            &|msg| progress_msgs.lock().unwrap().push(msg.to_string()),
            |d| sleeps.push(d),
            |file| {
                let zip = Zip::parse_file(file)?;
                assert_eq!(zip.entries.len(), 1);
                unpacked = Zip::read_entry_file(file, &zip.entries[0])?;
                Ok(())
            },
        );

        let _ = std::fs::remove_file(&part_path);
        let ranges_seen = handle.join().unwrap();

        assert!(res.is_ok(), "expected resume to succeed, got: {res:?}");
        assert_eq!(unpacked, payload);
        assert_eq!(ranges_seen, vec![None, Some(cut1 as u64), Some(cut2 as u64)]);
        assert_eq!(sleeps, vec![Duration::from_secs(1), Duration::from_secs(2)]);

        let msgs = progress_msgs.lock().unwrap();
        assert!(
            msgs.iter().any(|m| m.starts_with("Retrying BuiltInPlugins.zip (2/5")),
            "expected retry (2/5) status message, got: {msgs:?}"
        );
        assert!(
            msgs.iter().any(|m| m.starts_with("Retrying BuiltInPlugins.zip (3/5")),
            "expected retry (3/5) status message, got: {msgs:?}"
        );
    }

    #[test]
    fn range_resume_restarts_cleanly_on_200_ok() {
        let payload = b"full restart payload when server ignores Range".repeat(64);
        let zip_bytes = build_stored_zip("ok.txt", &payload);
        let total = zip_bytes.len();
        let cut = total / 2;

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server_zip = zip_bytes.clone();

        let handle = std::thread::spawn(move || {
            for req_idx in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let req = read_http_request(&mut stream);
                if req_idx == 0 {
                    assert_eq!(extract_range_start(&req), None);
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n"
                    );
                    let _ = stream.write_all(hdr.as_bytes());
                    let _ = stream.write_all(&server_zip[..cut]);
                } else {
                    // Client requests Range, server replies 200 OK with full file
                    assert_eq!(extract_range_start(&req), Some(cut as u64));
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n"
                    );
                    let _ = stream.write_all(hdr.as_bytes());
                    let _ = stream.write_all(&server_zip);
                }
                let _ = stream.flush();
            }
        });

        let part_path = unique_temp_part("fallback200");
        let url = format!("http://{addr}/pkg.zip");
        let mut unpacked = Vec::new();
        let res = download_and_unpack_with_retry_impl(
            &test_agent(),
            &url,
            "pkg.zip",
            &part_path,
            &|_| {},
            |_| {},
            |file| {
                let zip = Zip::parse_file(file)?;
                unpacked = Zip::read_entry_file(file, &zip.entries[0])?;
                Ok(())
            },
        );
        let _ = std::fs::remove_file(&part_path);
        handle.join().unwrap();

        assert!(res.is_ok(), "expected 200 fallback to succeed, got: {res:?}");
        assert_eq!(unpacked, payload);
    }

    #[test]
    fn range_resume_resets_partial_on_416() {
        let payload = b"recovered after 416 range not satisfiable".repeat(32);
        let zip_bytes = build_stored_zip("fresh.txt", &payload);
        let total = zip_bytes.len();

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server_zip = zip_bytes.clone();

        let handle = std::thread::spawn(move || {
            // Request 1: GET with stale Range -> 416
            {
                let (mut stream, _) = listener.accept().unwrap();
                let req = read_http_request(&mut stream);
                assert!(extract_range_start(&req).is_some());
                let hdr = "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                let _ = stream.write_all(hdr.as_bytes());
                let _ = stream.flush();
            }
            // Request 2: HEAD check for content_length -> returns real smaller size
            {
                let (mut stream, _) = listener.accept().unwrap();
                let req = read_http_request(&mut stream);
                assert!(req.starts_with("HEAD "));
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n"
                );
                let _ = stream.write_all(hdr.as_bytes());
                let _ = stream.flush();
            }
            // Request 3: GET from byte 0 (no Range header) -> 200 OK with full zip
            {
                let (mut stream, _) = listener.accept().unwrap();
                let req = read_http_request(&mut stream);
                assert_eq!(extract_range_start(&req), None);
                let hdr = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n"
                );
                let _ = stream.write_all(hdr.as_bytes());
                let _ = stream.write_all(&server_zip);
                let _ = stream.flush();
            }
        });

        let part_path = unique_temp_part("reset416");
        // Write oversized stale partial file so server rejects Range with 416
        std::fs::write(&part_path, vec![0xAA; total + 500]).unwrap();

        let url = format!("http://{addr}/stale.zip");
        let mut unpacked = Vec::new();
        let res = download_and_unpack_with_retry_impl(
            &test_agent(),
            &url,
            "stale.zip",
            &part_path,
            &|_| {},
            |_| {},
            |file| {
                let zip = Zip::parse_file(file)?;
                unpacked = Zip::read_entry_file(file, &zip.entries[0])?;
                Ok(())
            },
        );
        let _ = std::fs::remove_file(&part_path);
        handle.join().unwrap();

        assert!(res.is_ok(), "expected 416 reset to succeed, got: {res:?}");
        assert_eq!(unpacked, payload);
    }

    #[test]
    fn retries_5xx_up_to_five_attempts_with_exponential_backoff() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let handle = std::thread::spawn(move || {
            let mut count = 0u32;
            for _ in 0..MAX_PACKAGE_ATTEMPTS {
                let (mut stream, _) = listener.accept().unwrap();
                let _ = read_http_request(&mut stream);
                count += 1;
                let hdr = "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                let _ = stream.write_all(hdr.as_bytes());
                let _ = stream.flush();
            }
            count
        });

        let part_path = unique_temp_part("err503");
        let url = format!("http://{addr}/down.zip");
        let mut sleeps = Vec::new();
        let res = download_and_unpack_with_retry_impl(
            &test_agent(),
            &url,
            "down.zip",
            &part_path,
            &|_| {},
            |d| sleeps.push(d),
            |_| Ok(()),
        );
        let _ = std::fs::remove_file(&part_path);
        let count = handle.join().unwrap();

        assert!(res.is_err());
        assert_eq!(count, 5);
        assert_eq!(
            sleeps,
            vec![
                Duration::from_secs(1),
                Duration::from_secs(2),
                Duration::from_secs(4),
                Duration::from_secs(8),
            ]
        );
    }

    #[test]
    fn fails_fast_on_non_retryable_404() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();

        let handle = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = read_http_request(&mut stream);
            let hdr = "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
            let _ = stream.write_all(hdr.as_bytes());
            let _ = stream.flush();
        });

        let part_path = unique_temp_part("err404");
        let url = format!("http://{addr}/missing.zip");
        let mut sleeps = Vec::new();
        let res = download_and_unpack_with_retry_impl(
            &test_agent(),
            &url,
            "missing.zip",
            &part_path,
            &|_| {},
            |d| sleeps.push(d),
            |_| Ok(()),
        );
        let _ = std::fs::remove_file(&part_path);
        handle.join().unwrap();

        assert!(res.is_err());
        assert!(sleeps.is_empty(), "404 should not retry/sleep");
    }
}
