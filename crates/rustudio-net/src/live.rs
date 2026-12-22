//! A cancellable Team Create connection for the editor.
//!
//! Call `LiveSession::connect` only in response to the user's live-open action.
//! The four embedded Studio 0.746 templates contain flag names/build constants,
//! never player JSON, tickets, cookies, or a captured shared-string cache.
//!
//! `Ready` waits for the initial place data's end marker and a 1.5-second
//! settle period for follow-up instances. Updates continue after `Ready`;
//! callers must continue draining `events`.

use crate::error::{NetError, Result};
use crate::handshake::{self, ProtocolSyncTemplate, TicketTemplate};
use crate::matchmaker::{LiveJoinConsent, Matchmaker, PollBudget};
use crate::replicator::{packet_id, Decoder, PropValue, RepOp, Schema};
use crate::rtcio::{self, lane_tag, CH_CONTROL0, CH_PING, CH_REPLICATION, TAG_CTRL};
use crate::sessioncrypto::Hello;
use crate::transport::{connect_quic_with_timeout_log, QuicTarget, QUIC_CONNECT_TIMEOUT};
use std::collections::{HashMap, VecDeque};
use std::sync::{
    atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering},
    mpsc, Arc, Mutex,
};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const REP_CONTROL: [u8; 7] = [0x83, 0x23, 0, 0, 0, 0, 0];
// Studio grants an initial instance quota when the streaming join completes.
// A smaller radius on later quota reports limits the incremental stream.
const INITIAL_STREAM_QUOTA: i32 = 10_000;
const EDITOR_STREAM_REGION_RADIUS: i64 = 65_536;

fn stream_credit(instances: i32, radius: i16) -> [u8; 10] {
    let mut frame = [0x83, 0x1c, 0, 0, 0, 0, 0, 0, 0, 0];
    frame[3..7].copy_from_slice(&instances.to_le_bytes());
    frame[7..9].copy_from_slice(&radius.to_le_bytes());
    frame
}

fn initial_stream_request(schema: &Schema, player: u64) -> std::result::Result<Vec<u8>, String> {
    let mut frame = crate::writer::property(
        schema, player, "Player", "ChararacterRegionId", &PropValue::Vector3([0.0; 3]),
    )?;
    let radius = PropValue::Int(EDITOR_STREAM_REGION_RADIUS);
    let override_radii = crate::writer::event(
        schema, player, "Player", "OverrideStreamRadii", &[radius.clone(), radius],
    )?;
    frame.pop();
    frame.extend_from_slice(&stream_credit(INITIAL_STREAM_QUOTA, i16::MAX)[1..9]);
    frame.extend_from_slice(&override_radii[1..]);
    Ok(frame)
}

#[cfg(target_os = "android")]
const BATCH_SIZE: usize = 128;
#[cfg(not(target_os = "android"))]
const BATCH_SIZE: usize = 512;
const MAX_FRAME_SIZE: usize = 64 << 20;
const QUIET_PERIOD: Duration = Duration::from_millis(1500);
/// Bounded timeout for opening QUIC channels and sending the initial handshake.
const LANE_SETUP_TIMEOUT: Duration = Duration::from_secs(15);
/// Bounded timeout for reading a new incoming QUIC stream's channel header.
const HEADER_READ_TIMEOUT: Duration = Duration::from_secs(15);
/// Bounded timeout waiting for the server to send NEW_SCHEMA after handshake.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(25);
/// If schema + instances/services arrived and no new instances or substantive
/// initial data arrive for this long without a completion tag (even if pings /
/// heartbeats / non-instance packets keep arriving), enter the place cleanly
/// instead of hanging forever on "Downloading...".
const RECEIVING_STALL_COMPLETE: Duration = Duration::from_secs(10);
/// Hard stall timeout when schema arrived but zero instances/services arrived.
const RECEIVING_HARD_STALL: Duration = Duration::from_secs(30);
/// Hard cap after Tag(13) arrives so continuous live edits/properties cannot
/// keep resetting `QUIET_PERIOD` and hang the join modal forever.
const TAG13_MAX_SETTLE: Duration = Duration::from_secs(5);
/// Emit a diagnostic milestone every N instances during initial download.
const DIAG_INSTANCE_MILESTONE: usize = 500;
/// Emit a periodic diagnostic heartbeat every N seconds while waiting/stalled before Ready.
const DIAG_STALL_LOG_INTERVAL: Duration = Duration::from_secs(5);
/// Maximum lines retained in the Team Create diagnostic ring buffer.
pub const DIAG_LOG_CAPACITY: usize = 400;
/// Maximum total connection attempts for transient connect/handshake stalls.
const MAX_JOIN_ATTEMPTS: u32 = 3;
/// Edits written to the replication stream per 20 ms tick, at most: a
/// plugin's burst (hundreds of creates, megabytes of Source) goes out over
/// several ticks, so pings and replication control keep their turn.
const EDITS_PER_TICK: usize = 64;
const BYTES_PER_TICK: usize = 1 << 20;
/// Written edits kept for the log line a server-ended session prints.
const RECENT_EDITS: usize = 32;

#[derive(Debug)]
pub enum LiveEvent {
    /// Join progress, for the joining dialog: a step starting.
    Stage(JoinStage),
    /// The matchmaker is still preparing the server: (attempt, its message).
    Waiting(u32, String),
    Batch(Vec<RepOp>),
    Ready,
    Identity(u64),
    Notice(String),
    /// A persistent document edit was not transmitted; saving must stay blocked.
    EditRejected(String),
    /// The edit of instance `id` (its referent as sent) was not transmitted:
    /// it could not be encoded, or it depends on an instance that was not
    /// created. Saving stays blocked, as for `EditRejected`.
    EditFailed { id: u64, error: String },
    /// Instance `id` was created without property `name`, which this server
    /// cannot take from rustudio (`reason`). The rest of it was sent.
    PropertySkipped { id: u64, name: String, reason: String },
    Error(String),
    Disconnected(String),
}

/// The steps of a join, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum JoinStage {
    SignIn,
    Matchmaking,
    Connecting,
    Handshake,
    Receiving,
}

impl JoinStage {
    pub const ALL: [JoinStage; 5] = [
        JoinStage::SignIn,
        JoinStage::Matchmaking,
        JoinStage::Connecting,
        JoinStage::Handshake,
        JoinStage::Receiving,
    ];
    pub fn label(self) -> &'static str {
        match self {
            JoinStage::SignIn => "Checking your sign-in",
            JoinStage::Matchmaking => "Asking Roblox for the Team Create server",
            JoinStage::Connecting => "Connecting to the server",
            JoinStage::Handshake => "Joining the session",
            JoinStage::Receiving => "Downloading the place",
        }
    }
}

/// Owns the lifetime of the live connection. Dropping it cancels the
/// worker; drop never joins a network thread or blocks the UI. An already
/// running synchronous account/matchmaker request can finish before noticing
/// cancellation, but cancellation prevents subsequent connection work.
enum LiveEdit {
    Event {id: u64, class: String, name: String, args: Vec<PropValue>},
    Property {
        id: u64,
        class: String,
        name: String,
        value: PropValue,
    },
    Create {
        id: u64,
        class: String,
        parent: u64,
        props: Vec<(String, PropValue)>,
    },
    Delete(u64),
    Reparent {
        id: u64,
        parent: u64,
    },
    Terrain {
        id: u64,
        chunks: Vec<crate::replicator::TerrainChunk>,
    },
    ResetFailed {
        ids: Vec<u64>,
        clear_rejected: bool,
    },
}

impl LiveEdit {
    /// One line for the log: kind, class, referent and property names.
    fn describe(&self) -> String {
        match self {
            LiveEdit::Event { id, class, name, .. } => format!("event {class}.{name} on {id:#x}"),
            LiveEdit::Property { id, class, name, .. } => format!("set {class}.{name} on {id:#x}"),
            LiveEdit::Create { id, class, parent, props } => format!(
                "create {class} {id:#x} under {parent:#x} [{}]",
                props.iter().map(|(n, _)| n.as_str()).collect::<Vec<_>>().join(", ")
            ),
            LiveEdit::Delete(id) => format!("delete {id:#x}"),
            LiveEdit::Reparent { id, parent } => format!("move {id:#x} under {parent:#x}"),
            LiveEdit::Terrain { id, chunks } => format!("terrain {} chunk(s) on {id:#x}", chunks.len()),
            LiveEdit::ResetFailed { ids, clear_rejected } => {
                format!("reset failed ({} id(s), clear_rejected={clear_rejected})", ids.len())
            }
        }
    }
}


/// Thread-safe, bounded, secret-redacting timestamped diagnostic log shared
/// across cloud place resolution, matchmaking, QUIC transport, replication,
/// and the join UI modal.
#[derive(Clone)]
pub struct DiagLog {
    inner: Arc<DiagLogInner>,
}

struct DiagLogInner {
    started: Instant,
    lines: Mutex<VecDeque<String>>,
    dropped: AtomicUsize,
}

impl Default for DiagLog {
    fn default() -> Self {
        Self::new()
    }
}

impl DiagLog {
    pub fn new() -> Self {
        Self::with_started(Instant::now())
    }

    pub fn with_started(started: Instant) -> Self {
        Self {
            inner: Arc::new(DiagLogInner {
                started,
                lines: Mutex::new(VecDeque::with_capacity(DIAG_LOG_CAPACITY)),
                dropped: AtomicUsize::new(0),
            }),
        }
    }

    /// Appends a single timestamped (`[+MM:SS.mmm] <msg>`) line after redacting
    /// cookies, auth tickets, session tokens, and private keys.
    pub fn log_line(&self, msg: impl AsRef<str>) {
        self.log_line_at(Instant::now(), msg.as_ref());
    }

    fn log_line_at(&self, now: Instant, raw: &str) {
        let elapsed = now.saturating_duration_since(self.inner.started);
        let total_ms = elapsed.as_millis();
        let mins = total_ms / 60_000;
        let secs = (total_ms / 1_000) % 60;
        let ms = total_ms % 1_000;
        let clean = redact_sensitive(raw);
        let entry = format!("[+{mins:02}:{secs:02}.{ms:03}] {clean}");
        let mut guard = self.inner.lines.lock().unwrap_or_else(|e| e.into_inner());
        if guard.len() >= DIAG_LOG_CAPACITY {
            guard.pop_front();
            self.inner.dropped.fetch_add(1, Ordering::Relaxed);
        }
        guard.push_back(entry);
    }

    pub fn lines(&self) -> Vec<String> {
        let guard = self.inner.lines.lock().unwrap_or_else(|e| e.into_inner());
        guard.iter().cloned().collect()
    }

    pub fn len(&self) -> usize {
        self.inner.lines.lock().unwrap_or_else(|e| e.into_inner()).len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn dropped(&self) -> usize {
        self.inner.dropped.load(Ordering::Relaxed)
    }

    pub fn format_text(&self) -> String {
        let lines = self.lines();
        let dropped = self.dropped();
        let mut out = String::new();
        if dropped > 0 {
            out.push_str(&format!("... ({dropped} earlier log line(s) truncated) ...\n"));
        }
        for (i, line) in lines.iter().enumerate() {
            if i > 0 {
                out.push('\n');
            }
            out.push_str(line);
        }
        out
    }
}

/// Scrubs cookies, Roblox security warnings, auth/client/session tickets,
/// bearer/CSRF tokens, and private keys from a diagnostic log line.
pub fn redact_sensitive(input: &str) -> String {
    // Collapse newlines so each entry stays a single log line.
    let mut text: String = input
        .chars()
        .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
        .collect();

    // 1. Redact raw Roblox cookie warning tokens (_|WARNING:-DO-NOT-SHARE-THIS...).
    while let Some(pos) = text.find("_|WARNING:") {
        let rest = &text[pos..];
        let end = rest
            .find(|c: char| c.is_whitespace() || matches!(c, ';' | '\"' | '\'' | ',' | ')' | '}'))
            .unwrap_or(rest.len());
        text.replace_range(pos..pos + end, "<redacted>");
    }

    // 2. Redact PEM private key blocks if ever encountered.
    if text.contains("PRIVATE KEY") {
        return "<redacted-private-key>".to_string();
    }

    // 3. Redact Bearer <token> sequences (case-insensitive).
    loop {
        let lower = text.to_ascii_lowercase();
        let Some(pos) = lower.find("bearer ") else { break };
        let val_start = pos + 7;
        let rest = &text[val_start..];
        if rest.starts_with("<redacted>") {
            break;
        }
        let end = rest
            .find(|c: char| c.is_whitespace() || matches!(c, ';' | '"' | '\'' | ',' | '}'))
            .unwrap_or(rest.len());
        if end == 0 {
            break;
        }
        text.replace_range(val_start..val_start + end, "<redacted>");
    }

    // 4. Redact sensitive key=value / key:value / "key":"value" pairs.
    const SENSITIVE_KEYS: &[&str] = &[
        ".roblosecurity",
        "roblosecurity",
        "authenticationticket",
        "clientticket",
        "sessionticket",
        "netstacktokenvalue",
        "sessiontoken",
        "authticket",
        "x-csrf-token",
        "authorization",
        "set-cookie",
        "cookie",
        "private_key",
        "privatekey",
        "secret",
        "password",
        "token",
        "ticket",
    ];

    let mut search_from = 0usize;
    while search_from < text.len() {
        let lower = text.to_ascii_lowercase();
        let mut next_hit: Option<(usize, usize)> = None;
        for &key in SENSITIVE_KEYS {
            if let Some(rel) = lower[search_from..].find(key) {
                let abs = search_from + rel;
                // Ensure the match is not inside "<redacted>" and starts at a boundary.
                let prev_ok = abs == 0
                    || !text.as_bytes()[abs - 1].is_ascii_alphanumeric();
                if !prev_ok {
                    continue;
                }
                if next_hit.is_none_or(|(best_pos, best_len)| abs < best_pos || (abs == best_pos && key.len() > best_len)) {
                    next_hit = Some((abs, key.len()));
                }
            }
        }
        let Some((pos, key_len)) = next_hit else { break };
        let mut idx = pos + key_len;
        // Skip optional closing quote after JSON key.
        if text.as_bytes().get(idx) == Some(&b'"') || text.as_bytes().get(idx) == Some(&b'\'') {
            idx += 1;
        }
        // Skip whitespace before separator.
        while text.as_bytes().get(idx).is_some_and(|b| b.is_ascii_whitespace()) {
            idx += 1;
        }
        // Must be followed by '=' or ':'.
        if !matches!(text.as_bytes().get(idx), Some(b'=' | b':')) {
            search_from = pos + key_len;
            continue;
        }
        idx += 1;
        // Skip whitespace after separator.
        while text.as_bytes().get(idx).is_some_and(|b| b.is_ascii_whitespace()) {
            idx += 1;
        }
        let quoted = matches!(text.as_bytes().get(idx), Some(b'\"' | b'\''));
        let quote_ch = if quoted { text.as_bytes()[idx] as char } else { '\0' };
        let val_start = if quoted { idx + 1 } else { idx };
        if val_start >= text.len() {
            break;
        }
        let rest = &text[val_start..];
        if rest.starts_with("<redacted>") {
            search_from = val_start + "<redacted>".len();
            continue;
        }
        let val_end = if quoted {
            rest.find(quote_ch).unwrap_or(rest.len())
        } else {
            rest.find(|c: char| c.is_whitespace() || matches!(c, ';' | ',' | ')' | '}' | ']'))
                .unwrap_or(rest.len())
        };
        if val_end > 0 {
            text.replace_range(val_start..val_start + val_end, "<redacted>");
            search_from = val_start + "<redacted>".len();
        } else {
            search_from = val_start;
        }
    }

    const MAX_LINE_CHARS: usize = 512;
    if text.chars().count() > MAX_LINE_CHARS {
        let mut truncated: String = text.chars().take(MAX_LINE_CHARS - 1).collect();
        truncated.push('…');
        truncated
    } else {
        text
    }
}

/// Live download counters exposed via [`LiveSession::progress`] without
/// altering [`LiveEvent`] exhaustiveness.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DownloadProgress {
    pub packets: usize,
    pub instances: usize,
    pub recovered_errors: usize,
}

#[derive(Default)]
struct SharedProgress {
    packets: AtomicUsize,
    instances: AtomicUsize,
    recovered_errors: AtomicUsize,
}

pub struct LiveSession {
    pub events: mpsc::Receiver<LiveEvent>,
    cancel: Arc<AtomicBool>,
    commands: mpsc::Sender<LiveEdit>,
    next_id: Arc<AtomicU64>,
    progress: Arc<SharedProgress>,
    diag: DiagLog,
}

impl LiveSession {
    pub fn connect(universe: u64, place: u64) -> Result<Self> {
        Self::connect_as_with_log(universe, place, None, DiagLog::new())
    }

    /// [`LiveSession::connect`] sharing an existing [`DiagLog`] buffer with the UI.
    pub fn connect_with_log(universe: u64, place: u64, diag: DiagLog) -> Result<Self> {
        Self::connect_as_with_log(universe, place, None, diag)
    }

    /// [`LiveSession::connect`] as a saved account (account switching's
    /// `roblox-account-<id>` keyring entry) instead of the active session.
    pub fn connect_as(universe: u64, place: u64, account: Option<u64>) -> Result<Self> {
        Self::connect_as_with_log(universe, place, account, DiagLog::new())
    }

    /// [`LiveSession::connect_as`] sharing an existing [`DiagLog`] buffer.
    pub fn connect_as_with_log(
        universe: u64,
        place: u64,
        account: Option<u64>,
        diag: DiagLog,
    ) -> Result<Self> {
        if universe == 0 || place == 0 {
            diag.log_line(format!("LiveSession rejected: invalid ids (universe={universe}, place={place})"));
            return Err(NetError::Other("A universe and place are required".into()));
        }
        // Bound pending model work: a large place cannot enqueue its entire
        // DataModel while the editor is applying a previous batch.
        let (tx, events) = mpsc::sync_channel(256);
        // Unbounded: every queued edit must reach the worker in order (a
        // dropped one leaves the server half-edited); the worker paces them.
        let (commands, command_rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let worker_cancel = cancel.clone();
        let next_id = Arc::new(AtomicU64::new(0));
        let worker_id = next_id.clone();
        let progress = Arc::new(SharedProgress::default());
        let worker_progress = progress.clone();
        let worker_diag = diag.clone();
        std::thread::Builder::new()
            .name("rustudio-team-create".into())
            .spawn(move || {
                log::info!("Team Create join started (place={place}, universe={universe})");
                worker_diag.log_line(format!(
                    "Live worker started (place={place}, universe={universe})"
                ));
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    prepare_and_run(
                        universe,
                        place,
                        account,
                        &tx,
                        worker_cancel.clone(),
                        command_rx,
                        worker_id,
                        worker_progress,
                        worker_diag.clone(),
                    )
                }));
                match outcome {
                    Ok(Ok(())) => {
                        worker_diag.log_line("Live worker exited cleanly");
                    }
                    Ok(Err(error)) => {
                        if !worker_cancel.load(Ordering::Acquire) {
                            // Errors created by this module contain fixed context,
                            // never response bodies or secret-bearing packet bytes.
                            log::error!("Team Create worker failed (place={place}): {error}");
                            worker_diag.log_line(format!("Live worker error: {error}"));
                            let _ = tx.send(LiveEvent::Error(error.to_string()));
                        } else {
                            worker_diag.log_line("Live worker stopped (cancelled)");
                        }
                    }
                    Err(_) => {
                        if !worker_cancel.load(Ordering::Acquire) {
                            log::error!("Team Create worker panicked (place={place})");
                            worker_diag.log_line("Live worker panicked unexpectedly");
                            let _ = tx.send(LiveEvent::Error(
                                "Team Create background worker stopped unexpectedly; click Retry to reconnect".into(),
                            ));
                        }
                    }
                }
            })
            .map_err(|_| NetError::Other("Could not start Team Create worker".into()))?;
        Ok(Self {
            events,
            cancel,
            commands,
            next_id,
            progress,
            diag,
        })
    }

    /// Returns the shared timestamped diagnostic log for this session.
    pub fn diag_log(&self) -> &DiagLog {
        &self.diag
    }

    /// Snapshot of packets/instances received and corrupt items recovered.
    pub fn progress(&self) -> DownloadProgress {
        DownloadProgress {
            packets: self.progress.packets.load(Ordering::Relaxed),
            instances: self.progress.instances.load(Ordering::Relaxed),
            recovered_errors: self.progress.recovered_errors.load(Ordering::Relaxed),
        }
    }
    pub fn send_property(
        &self,
        id: u64,
        class: String,
        name: String,
        value: PropValue,
    ) -> Result<()> {
        self.send_edit(LiveEdit::Property {
            id,
            class,
            name,
            value,
        })
    }
    pub fn send_event(&self, id: u64, class: String, name: String, args: Vec<PropValue>) -> Result<()> {
        self.send_edit(LiveEdit::Event {id,class,name,args})
    }
    pub fn send_terrain(&self, id: u64, chunks: Vec<crate::replicator::TerrainChunk>) -> Result<()> {
        self.send_edit(LiveEdit::Terrain { id, chunks })
    }
    pub fn allocate_id(&self) -> Result<u64> {
        self.next_id
            .try_update(Ordering::AcqRel, Ordering::Acquire, |id| {
                (id != 0 && id as u32 != u32::MAX).then_some(id + 1)
            })
            .map_err(|_| NetError::Other("Team Create instance namespace is unavailable".into()))
    }
    fn send_edit(&self, edit: LiveEdit) -> Result<()> {
        self.commands
            .send(edit)
            .map_err(|_| NetError::Other("Team Create edit queue is unavailable".into()))
    }
    pub fn send_create(
        &self,
        id: u64,
        class: String,
        parent: u64,
        props: Vec<(String, PropValue)>,
    ) -> Result<()> {
        self.send_edit(LiveEdit::Create {
            id,
            class,
            parent,
            props,
        })
    }
    pub fn send_delete(&self, id: u64) -> Result<()> {
        self.send_edit(LiveEdit::Delete(id))
    }
    pub fn send_reparent(&self, id: u64, parent: u64) -> Result<()> {
        self.send_edit(LiveEdit::Reparent { id, parent })
    }
    pub fn reset_failed(&self, ids: Vec<u64>, clear_rejected: bool) -> Result<()> {
        self.send_edit(LiveEdit::ResetFailed { ids, clear_rejected })
    }
}

impl Drop for LiveSession {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Release);
    }
}

fn templates() -> (ProtocolSyncTemplate, TicketTemplate) {
    (
        ProtocolSyncTemplate {
            head: include_bytes!("templates/studio_0746_sync_head.bin").to_vec(),
            tail: include_bytes!("templates/studio_0746_sync_tail.bin").to_vec(),
        },
        TicketTemplate {
            middle: include_bytes!("templates/studio_0746_ticket_middle.bin").to_vec(),
            tail: include_bytes!("templates/studio_0746_ticket_tail.bin").to_vec(),
        },
    )
}

fn prepare_and_run(
    universe: u64,
    place: u64,
    account: Option<u64>,
    tx: &mpsc::SyncSender<LiveEvent>,
    cancel: Arc<AtomicBool>,
    commands: mpsc::Receiver<LiveEdit>,
    next_id: Arc<AtomicU64>,
    progress: Arc<SharedProgress>,
    diag: DiagLog,
) -> Result<()> {
    if cancel.load(Ordering::Acquire) {
        return Ok(());
    }
    let _ = tx.send(LiveEvent::Stage(JoinStage::SignIn));
    let auth_started = Instant::now();
    diag.log_line("SignIn: loading Roblox session credentials");
    let cookie = match account {
        Some(id) => rustudio_account::session::account_cookie(id)
            .ok_or_else(|| {
                diag.log_line(format!("SignIn: no saved credentials for account {id}"));
                NetError::Other(format!("No saved sign-in for account {id}"))
            })?,
        // The same sign-in the editor uses (Client::open): the cookie file is
        // read too unless the person signed out (it is the only copy where no
        // keyring exists).
        None => rustudio_account::session::load_cookie(
            !rustudio_account::AccountConfig::load().map(|c| c.signed_out).unwrap_or(false),
        )
            .map_err(|_| {
                diag.log_line("SignIn: failed to read saved Roblox sign-in");
                NetError::Other("Could not load your Roblox sign-in".into())
            })?
            .ok_or_else(|| {
                diag.log_line("SignIn: not signed in");
                NetError::Other("Sign in to Roblox before joining Team Create".into())
            })?
            .0,
    };
    let session = rustudio_account::Session::validate(cookie)
        .map_err(|_| {
            diag.log_line(format!(
                "SignIn: session validation failed ({}ms)",
                auth_started.elapsed().as_millis()
            ));
            NetError::Other("Your Roblox sign-in could not be validated".into())
        })?
        // Bound subsequent REST requests (e.g. joinScriptUrl fetch) so they can never hang indefinitely.
        .with_timeout(Duration::from_secs(15));
    diag.log_line(format!(
        "SignIn: validated user_id={} ({}ms)",
        session.profile.id,
        auth_started.elapsed().as_millis()
    ));
    if cancel.load(Ordering::Acquire) {
        return Ok(());
    }
    let _ = tx.send(LiveEvent::Identity(session.profile.id));
    let _ = tx.send(LiveEvent::Stage(JoinStage::Matchmaking));
    let joined = Matchmaker::new(&session)
        .join_with_progress_cancel_log(
            universe,
            place,
            LiveJoinConsent::user_requested_live_join(),
            PollBudget::default(),
            &cancel,
            &mut |attempt, message| {
                if attempt > 1 {
                    let _ = tx.send(LiveEvent::Waiting(attempt, message.to_string()));
                }
            },
            Some(&diag),
        )
        .map_err(|error| match error {
            NetError::Http { status, .. } => {
                NetError::Other(format!("Team Create request returned HTTP {status}"))
            }
            NetError::CannotCollaborate(reason) => {
                if reason.is_empty() || reason == "unknown" {
                    NetError::Other("This account cannot collaborate on this universe".into())
                } else {
                    NetError::Other(format!("Cannot collaborate on this universe: {reason}"))
                }
            }
            NetError::MatchmakerTimeout(d) => NetError::MatchmakerTimeout(d),
            NetError::Other(msg) => NetError::Other(msg),
            NetError::JoinScript(msg) => {
                NetError::Other(format!("Invalid Team Create join script: {msg}"))
            }
            other => NetError::Other(format!(
                "Roblox could not prepare this Team Create session ({other})"
            )),
        })?;
    if cancel.load(Ordering::Acquire) {
        return Ok(());
    }
    // Which server instance this is: a place left by its last editor saves
    // and shuts down, and the next join may land on a new server loaded from
    // that save (edits of the last moments can be missing there for a while).
    log::info!(
        "Team Create server for place {place}: job {}",
        joined.join.game_id.as_deref().unwrap_or("unknown")
    );
    let raw: serde_json::Value = serde_json::from_str(joined.raw.expose())
        .map_err(|_| NetError::Other("Roblox returned invalid join information".into()))?;
    let targets = QuicTarget::all_from_join(&joined.join)
        .map_err(|e| {
            diag.log_line(format!("Transport target parse failed: {e}"));
            NetError::Other(format!("Roblox returned unsupported transport information ({e})"))
        })?;
    let relay_list = targets
        .iter()
        .map(|t| t.relay.to_string())
        .collect::<Vec<_>>()
        .join(", ");
    diag.log_line(format!(
        "Matchmaker ready: job={} relays=[{relay_list}]",
        joined.join.game_id.as_deref().unwrap_or("unknown")
    ));
    let (sync, ticket) = templates();
    let hello_bytes = Hello::from_client_ticket(joined.join.client_ticket.expose())
        .and_then(|hello| hello.encode())
        .map_err(|_| NetError::Other("Roblox returned an unsupported session ticket".into()))?;
    let shared_cache = handshake::shared_string_cache_message(&[])?;
    let sync_bytes = handshake::protocol_sync(&sync, &raw);
    let ticket_bytes = handshake::submit_ticket(&ticket, &joined.join, &raw);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|_| NetError::Other("Could not start Team Create network runtime".into()))?;

    let mut commands = commands;
    let mut last_error: Option<NetError> = None;
    for attempt in 1..=MAX_JOIN_ATTEMPTS {
        if cancel.load(Ordering::Acquire) {
            return Ok(());
        }
        let opening = vec![
            hello_bytes.clone(),
            shared_cache.clone(),
            sync_bytes.clone(),
            handshake::fresh_place_verification()?,
            ticket_bytes.clone(),
            vec![0x8f, 0],
        ];
        diag.log_line(format!(
            "Session attempt {attempt}/{MAX_JOIN_ATTEMPTS} starting"
        ));
        match runtime.block_on(run(
            place,
            &targets,
            opening,
            tx.clone(),
            cancel.clone(),
            &mut commands,
            next_id.clone(),
            progress.clone(),
            session.profile.id,
            diag.clone(),
        )) {
            Ok(RunOutcome::Finished) => return Ok(()),
            Ok(RunOutcome::RetryableBeforeReady(err)) if attempt < MAX_JOIN_ATTEMPTS => {
                let backoff_secs = 1u64 << (attempt - 1);
                log::warn!(
                    "Team Create join attempt {attempt}/{MAX_JOIN_ATTEMPTS} stalled/failed (place={place}): {err}; retrying in {backoff_secs}s"
                );
                diag.log_line(format!(
                    "Session attempt {attempt}/{MAX_JOIN_ATTEMPTS} stalled/failed: {err}; retrying in {backoff_secs}s"
                ));
                let _ = tx.send(LiveEvent::Waiting(
                    attempt + 1,
                    format!("Connection stalled ({err}); retrying in {backoff_secs}s (attempt {}/{MAX_JOIN_ATTEMPTS})…", attempt + 1),
                ));
                last_error = Some(NetError::Other(err));
                let wait_end = Instant::now() + Duration::from_secs(backoff_secs);
                while Instant::now() < wait_end {
                    if cancel.load(Ordering::Acquire) {
                        return Ok(());
                    }
                    std::thread::sleep(Duration::from_millis(50));
                }
            }
            Ok(RunOutcome::RetryableBeforeReady(err)) => {
                return Err(NetError::Other(err));
            }
            Err(err) => {
                return Err(err);
            }
        }
    }
    Err(last_error.unwrap_or_else(|| NetError::Other("The Team Create network session failed".into())))
}

enum RunOutcome {
    Finished,
    RetryableBeforeReady(String),
}

/// Returns true when `ops` contains substantive initial-download place data
/// (`NewInstance`, `ChangeProperty` on non-collaborator instances,
/// `ChangeAttribute`, `Reparent`, `Terrain`, `NetAsset`, `JoinDataBegin`, or
/// `Services`). Pings, stream-info metadata, collaborator presence updates,
/// events, and empty frames return `false` so continuous keepalive traffic
/// cannot reset the download-completion timers.
fn has_substantive_initial_data(ops: &[RepOp]) -> bool {
    // Only structural initial-download payloads count as place-download growth.
    // Continuous live `ChangeProperty` / `ChangeAttribute` traffic (e.g. clock,
    // collaborator camera/selection properties, or running server scripts)
    // must NOT reset `last_instance_at` or `last_batch` indefinitely.
    ops.iter().any(|op| {
        matches!(
            op,
            RepOp::JoinDataBegin
                | RepOp::NewInstance { .. }
                | RepOp::Reparent { .. }
                | RepOp::Terrain { .. }
                | RepOp::NetAsset { .. }
                | RepOp::Services(_)
        )
    })
}

struct InitialState {
    streaming: bool,
    local_user: u64,
    local_player: Option<u64>,
    schema: bool,
    schema_at: Option<Instant>,
    marker: bool,
    instances: bool,
    services: bool,
    initial_data_complete: bool,
    initial_data_complete_at: Option<Instant>,
    lane_error: Option<String>,
    last_batch: Option<Instant>,
    /// Timestamp of the last packet that increased `instances_count` or
    /// carried structural initial place data (never refreshed by pings,
    /// acks, stats, presence, property updates, or empty frames).
    last_instance_at: Option<Instant>,
    last_activity: Option<Instant>,
    handshake_at: Instant,
    packets: usize,
    instances_count: usize,
    recovered_errors: usize,
    compressed_ok: usize,
    compressed_err: usize,
    packet_counts: HashMap<u8, usize>,
    skipped_items: HashMap<u8, usize>,
    last_milestone_instances: usize,
    delivering: bool,
}

impl Default for InitialState {
    fn default() -> Self {
        Self {
            streaming: false,
            local_user: 0,
            local_player: None,
            schema: false,
            schema_at: None,
            marker: false,
            instances: false,
            services: false,
            initial_data_complete: false,
            initial_data_complete_at: None,
            lane_error: None,
            last_batch: None,
            last_instance_at: None,
            last_activity: None,
            handshake_at: Instant::now(),
            packets: 0,
            instances_count: 0,
            recovered_errors: 0,
            compressed_ok: 0,
            compressed_err: 0,
            packet_counts: HashMap::new(),
            skipped_items: HashMap::new(),
            last_milestone_instances: 0,
            delivering: false,
        }
    }
}

impl InitialState {
    /// Formats the top `limit` packet IDs seen so far (e.g. `0x83(DATA)=42, 0x8d(TERRAIN)=5`).
    fn top_packets_summary(&self, limit: usize) -> String {
        if self.packet_counts.is_empty() {
            return "none".into();
        }
        let mut entries: Vec<(u8, usize)> = self.packet_counts.iter().map(|(&k, &v)| (k, v)).collect();
        entries.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        entries
            .into_iter()
            .take(limit)
            .map(|(id, count)| format!("{id:#04x}({})={count}", crate::replicator::packet_id_name(id)))
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn skipped_items_summary(&self) -> String {
        if self.skipped_items.is_empty() {
            return "none".into();
        }
        let mut entries: Vec<(u8, usize)> = self.skipped_items.iter().map(|(&k, &v)| (k, v)).collect();
        entries.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        entries
            .into_iter()
            .take(5)
            .map(|(k, c)| format!("{k:#04x}x{c}"))
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn diagnostic_snapshot(&self, now: Instant) -> String {
        let last_inst_age = self
            .last_instance_at
            .map(|t| format!("{:.1}s", now.saturating_duration_since(t).as_secs_f32()))
            .unwrap_or_else(|| "never".into());
        format!(
            "pkts={} inst={} schema={} marker={} tag13={} last_inst_age={} 0xa9_ok={} 0xa9_err={} rec_err={} top=[{}] skipped=[{}]",
            self.packets,
            self.instances_count,
            self.schema,
            self.marker,
            self.initial_data_complete,
            last_inst_age,
            self.compressed_ok,
            self.compressed_err,
            self.recovered_errors,
            self.top_packets_summary(4),
            self.skipped_items_summary(),
        )
    }

    /// Records one decoded frame's effect on initial-download progress.
    /// Pings, presence updates, stats, property updates, and empty frames
    /// increment `packets` and `last_activity` without refreshing
    /// `last_instance_at` or `last_batch`, preventing live keepalive traffic
    /// from stalling join completion indefinitely.
    fn record_frame(
        &mut self,
        now: Instant,
        packet_kind: u8,
        new_instances: usize,
        substantive: bool,
        services: bool,
        has_schema: bool,
        decoder_initial_complete: bool,
        decoder_seen_marker: bool,
    ) {
        let became_schema = has_schema && !self.schema;
        let became_complete = decoder_initial_complete && !self.initial_data_complete;
        let is_marker = packet_kind == packet_id::MARKER || (decoder_seen_marker && !self.marker);

        self.packets += 1;
        *self.packet_counts.entry(packet_kind).or_insert(0) += 1;
        self.instances_count += new_instances;
        self.last_activity = Some(now);
        self.schema |= has_schema;
        if became_schema {
            self.schema_at = Some(now);
        }
        self.marker |= is_marker;
        if new_instances > 0 || substantive {
            self.last_instance_at = Some(now);
        }
        if new_instances > 0 || substantive || is_marker || became_complete {
            self.last_batch = Some(now);
        }
        self.instances |= new_instances > 0;
        self.services |= services;
        self.initial_data_complete |= decoder_initial_complete;
        if became_complete {
            self.initial_data_complete_at = Some(now);
        }
    }

    /// Normal completion: schema + Tag(13) initial_data_complete arrived and
    /// substantive initial data has settled for QUIET_PERIOD (or TAG13_MAX_SETTLE
    /// has elapsed since Tag(13) arrived under continuous live edits).
    /// Graceful stall completion: schema + at least some instances/services
    /// arrived, and `last_instance_at` has been quiet for
    /// RECEIVING_STALL_COMPLETE (10s) without Tag(13) — even if pings,
    /// property changes, or keepalive packets keep arriving.
    fn can_finish(&self, now: Instant) -> bool {
        if !self.schema || self.delivering {
            return false;
        }
        if self.initial_data_complete {
            if self
                .initial_data_complete_at
                .is_some_and(|at| now.saturating_duration_since(at) >= TAG13_MAX_SETTLE)
            {
                return true;
            }
            let settled_at = self
                .last_batch
                .or(self.last_instance_at)
                .or(self.last_activity);
            return settled_at
                .is_some_and(|at| now.saturating_duration_since(at) >= QUIET_PERIOD);
        }
        if self.instances_count > 0 || self.instances || self.services {
            let instance_settled_at = self
                .last_instance_at
                .or(self.last_batch)
                .or(self.last_activity);
            return instance_settled_at.is_some_and(|at| {
                now.saturating_duration_since(at) >= RECEIVING_STALL_COMPLETE
            });
        }
        false
    }

    /// Returns a bounded timeout error when the join stalls before receiving
    /// usable place data, so the caller can retry or surface an error instead
    /// of trapping the user on "Downloading...".
    fn stall_error(&self, now: Instant) -> Option<String> {
        if self.delivering {
            return None;
        }
        if !self.schema {
            if now.saturating_duration_since(self.handshake_at) >= HANDSHAKE_TIMEOUT {
                return Some(format!(
                    "Timed out waiting for the Team Create server to send the place schema ({}s; pkts={}, 0xa9_err={})",
                    HANDSHAKE_TIMEOUT.as_secs(),
                    self.packets,
                    self.compressed_err,
                ));
            }
            return None;
        }
        if !self.instances && !self.services && !self.initial_data_complete {
            let since = self
                .last_instance_at
                .or(self.schema_at)
                .unwrap_or(self.handshake_at);
            if now.saturating_duration_since(since) >= RECEIVING_HARD_STALL {
                return Some(format!(
                    "Timed out waiting for place data from the Team Create server ({}s; pkts={}, 0xa9_err={}, top=[{}])",
                    RECEIVING_HARD_STALL.as_secs(),
                    self.packets,
                    self.compressed_err,
                    self.top_packets_summary(3),
                ));
            }
        }
        None
    }
}

async fn emit(tx: &mpsc::SyncSender<LiveEvent>, cancel: &AtomicBool, mut event: LiveEvent) -> bool {
    loop {
        if cancel.load(Ordering::Acquire) {
            return false;
        }
        match tx.try_send(event) {
            Ok(()) => return true,
            Err(mpsc::TrySendError::Disconnected(_)) => return false,
            Err(mpsc::TrySendError::Full(value)) => event = value,
        }
        // Yield so QUIC keeps servicing ACKs while the UI catches up.
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

async fn read_frame(stream: &mut quinn::RecvStream) -> Result<Vec<u8>> {
    let mut length = [0; 4];
    stream
        .read_exact(&mut length)
        .await
        .map_err(|e| NetError::Other(format!("The replication stream ended: {e}")))?;
    let word = u32::from_be_bytes(length);
    let size = (word & 0x7fff_ffff) as usize;
    if word & 0x8000_0000 == 0 || size > MAX_FRAME_SIZE {
        return Err(NetError::Other(
            "The server sent an unsupported replication frame".into(),
        ));
    }
    let mut frame = vec![0; size];
    stream
        .read_exact(&mut frame)
        .await
        .map_err(|_| NetError::Other("The replication stream ended during a frame".into()))?;
    Ok(frame)
}

async fn receive_lane(
    place: u64,
    mut stream: quinn::RecvStream,
    tx: mpsc::SyncSender<LiveEvent>,
    cancel: Arc<AtomicBool>,
    seen_sync: Arc<AtomicBool>,
    initial: Arc<Mutex<InitialState>>,
    lane_ended: Arc<AtomicBool>,
    shared_schema: Arc<Mutex<Option<Schema>>>,
    next_id: Arc<AtomicU64>,
    progress: Arc<SharedProgress>,
    diag: DiagLog,
) {
    let header = match tokio::time::timeout(HEADER_READ_TIMEOUT, rtcio::read_header(&mut stream)).await {
        Ok(Some(h)) => h,
        Ok(None) => {
            diag.log_line("Incoming QUIC lane closed before channel header");
            return;
        }
        Err(_) => {
            diag.log_line(format!(
                "Incoming QUIC lane header timed out after {}s",
                HEADER_READ_TIMEOUT.as_secs()
            ));
            return;
        }
    };
    let (channel, tag) = header;
    let primary = channel == CH_REPLICATION && tag == lane_tag(1);
    let tag_hex = format!("{:02x}{:02x}{:02x}{:02x}", tag[0], tag[1], tag[2], tag[3]);
    diag.log_line(format!(
        "Incoming lane opened: ch={channel} tag=0x{tag_hex} primary={primary}"
    ));
    let mut decoder = Decoder::new();
    let mut schema_frame = Vec::new();
    let mut warned_terrain = false;
    let mut capture = if primary {
        std::env::var("RUSTUDIO_TC_STREAM_OUT")
            .ok()
            .and_then(|path| {
                use std::io::Write;
                let mut options = std::fs::OpenOptions::new();
                options.write(true).create(true).truncate(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    options.mode(0o600);
                }
                let mut f = options.open(path).ok()?;
                f.write_all(&[6, 1, 4, 0, 0, 0, 1]).ok()?;
                Some(f)
            })
    } else {
        None
    };
    // RUSTUDIO_TC_LANES_OUT=DIR: every other lane's frames too, one file per
    // channel and lane (same format), for offline decoding.
    let mut lane_capture = if primary {
        None
    } else {
        std::env::var("RUSTUDIO_TC_LANES_OUT").ok().and_then(|dir| {
            use std::io::Write;
            let name = format!("ch{channel}-{}.stream", tag.iter().map(|b| format!("{b:02x}")).collect::<String>());
            let mut options = std::fs::OpenOptions::new();
            options.write(true).create(true).truncate(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options.mode(0o600);
            }
            let mut f = options.open(std::path::Path::new(&dir).join(name)).ok()?;
            f.write_all(&[6, 1, channel, tag[0], tag[1], tag[2], tag[3]]).ok()?;
            Some(f)
        })
    };
    loop {
        let frame = match read_frame(&mut stream).await {
            Ok(frame) => frame,
            Err(error) => {
                if primary {
                    diag.log_line(format!("Primary replication lane ended: {error}"));
                    initial.lock().unwrap_or_else(|e| e.into_inner()).lane_error = Some(error.to_string());
                    lane_ended.store(true, Ordering::Release);
                }
                return;
            }
        };
        if cancel.load(Ordering::Acquire) {
            return;
        }
        if let Some(file) = lane_capture.as_mut() {
            use std::io::Write;
            let _ = file.write_all(&rtcio::frame(&frame));
        }
        if !primary || frame.is_empty() {
            continue;
        }
        if let Some(file) = capture.as_mut() {
            use std::io::Write;
            let _ = file.write_all(&rtcio::frame(&frame));
        }
        let unwrapped_frames: Vec<std::borrow::Cow<'_, [u8]>> = if frame[0] == packet_id::COMPRESSED {
            match crate::replicator::unwrap_compressed_frames(&frame[1..]) {
                Ok(inner_frames) => {
                    let mut st = initial.lock().unwrap_or_else(|e| e.into_inner());
                    st.compressed_ok += 1;
                    inner_frames.into_iter().map(std::borrow::Cow::Owned).collect()
                }
                Err(reason) => {
                    let (total_recovered, comp_err) = {
                        let mut st = initial.lock().unwrap_or_else(|e| e.into_inner());
                        st.recovered_errors += 1;
                        st.compressed_err += 1;
                        *st.packet_counts.entry(packet_id::COMPRESSED).or_insert(0) += 1;
                        st.packets += 1;
                        st.last_activity = Some(Instant::now());
                        progress.packets.store(st.packets, Ordering::Relaxed);
                        progress.recovered_errors.store(st.recovered_errors, Ordering::Relaxed);
                        (st.recovered_errors, st.compressed_err)
                    };
                    if comp_err <= 5 || comp_err % 50 == 0 {
                        let prefix = crate::replicator::hex_prefix_16(&frame[1..]);
                        log::warn!(
                            "Team Create failed to unwrap compressed 0xa9 packet (place={place}, bytes={}, prefix=[{prefix}], total_recovered={total_recovered}): {reason}",
                            frame.len(),
                        );
                        diag.log_line(format!(
                            "0xa9 unwrap error #{comp_err}: bytes={} prefix=[{prefix}] reason={reason}",
                            frame.len()
                        ));
                    }
                    continue;
                }
            }
        } else {
            vec![std::borrow::Cow::Borrowed(frame.as_slice())]
        };
        for frame in unwrapped_frames {
            if frame.is_empty() {
                continue;
            }
            if frame[0] == packet_id::SET_GLOBALS {
                let streaming = frame.get(1).is_some_and(|&b| b != 0);
                initial.lock().unwrap_or_else(|e| e.into_inner()).streaming = streaming;
                match crate::replicator::assigned_peer_scope(&frame[1..]) {
                    Ok(scope) => {
                        next_id.store((u64::from(scope) << 32) | 1, Ordering::Release);
                        diag.log_line(format!(
                            "SET_GLOBALS received: streaming={streaming} peer_scope={scope}"
                        ));
                    }
                    Err(err) => {
                        diag.log_line(format!(
                            "SET_GLOBALS received: streaming={streaming} peer_scope_err={err}"
                        ));
                        emit(
                            &tx,
                            &cancel,
                            LiveEvent::Notice(
                                "Instance creation is unavailable for this server configuration".into(),
                            ),
                        )
                        .await;
                    }
                }
            }
            if frame[0] == packet_id::PROTOCOL_SYNC {
                seen_sync.store(true, Ordering::Release);
                diag.log_line(format!("PROTOCOL_SYNC received ({} bytes)", frame.len()));
            }
            initial.lock().unwrap_or_else(|e| e.into_inner()).delivering = true;
            if frame[0] == packet_id::NEW_SCHEMA {
                schema_frame = frame.to_vec();
            }
            let errors = decoder.errors.len();
            let ops = decoder.decode_frame(frame[0], &frame[1..]);
            if !decoder.skipped.is_empty() {
                let raw_kinds: Vec<u8> = decoder.skipped.drain(..).collect();
                {
                    let mut st = initial.lock().unwrap_or_else(|e| e.into_inner());
                    for &k in &raw_kinds {
                        *st.skipped_items.entry(k).or_insert(0) += 1;
                    }
                }
                let kinds: Vec<String> = raw_kinds.iter().map(|k| format!("{k:#04x}")).collect();
                diag.log_line(format!(
                    "Skipped unknown replicator item(s) [{}] in packet {:#04x} ({} bytes)",
                    kinds.join(", "),
                    frame[0],
                    frame.len()
                ));
                let saved = save_unknown_frame(&schema_frame, &frame, &kinds.join("-"));
                log::warn!(
                    "Team Create skipped unknown item {} (place={place}, packet={:#04x}, bytes={}){}",
                    kinds.join(", "),
                    frame[0],
                    frame.len(),
                    saved.as_ref().map(|p| format!(", saved to {}", p.display())).unwrap_or_default()
                );
                emit(
                    &tx,
                    &cancel,
                    LiveEvent::Notice(format!(
                        "skipped a live update rustudio can't read yet (item {}); the session continues, but a change from a collaborator may be missing",
                        kinds.join(", ")
                    )),
                )
                .await;
            }
            if decoder.errors.len() != errors {
                let new_err_count = decoder.errors.len() - errors;
                // Only an unreadable initial schema is genuinely fatal because no
                // subsequent class or property indices can be interpreted without it.
                if frame[0] == packet_id::NEW_SCHEMA && decoder.schema.is_none() {
                    let err_text = decoder
                        .errors
                        .last()
                        .cloned()
                        .unwrap_or_else(|| "corrupt schema".into());
                    log::error!("Team Create fatal schema decode error (place={place}): {err_text}");
                    initial.lock().unwrap_or_else(|e| e.into_inner()).delivering = false;
                    emit(
                        &tx,
                        &cancel,
                        LiveEvent::Error(format!(
                            "Could not decode the Team Create place schema: {err_text}"
                        )),
                    )
                    .await;
                    lane_ended.store(true, Ordering::Release);
                    return;
                }
                if frame[0] == packet_id::TERRAIN {
                    if !warned_terrain {
                        let error = decoder.errors.last().unwrap();
                        log::warn!("Team Create skipped an unreadable terrain packet (place={place}): {error}");
                        warned_terrain = true;
                    }
                } else {
                    let total_recovered = {
                        let mut st = initial.lock().unwrap_or_else(|e| e.into_inner());
                        st.recovered_errors += new_err_count;
                        st.recovered_errors
                    };
                    if total_recovered <= 5 {
                        if let Some(error) = decoder.errors.last() {
                            log::warn!(
                                "Team Create recovered corrupt packet (place={place}, packet={:#04x}, bytes={}, ops_kept={}, total_recovered={total_recovered}): {error}",
                                frame[0],
                                frame.len(),
                                ops.len()
                            );
                        }
                    }
                    if let Ok(path) = std::env::var("RUSTUDIO_TC_BAD_FRAME") {
                        use std::io::Write;
                        let mut options = std::fs::OpenOptions::new();
                        options.write(true).create(true).truncate(true);
                        #[cfg(unix)]
                        {
                            use std::os::unix::fs::OpenOptionsExt;
                            options.mode(0o600);
                        }
                        if let Ok(mut file) = options.open(path) {
                            let _ = file.write_all(&[6, 1, 4, 0, 0, 0, 1]);
                            let _ = file.write_all(&rtcio::frame(&schema_frame));
                            let _ = file.write_all(&rtcio::frame(&frame));
                        }
                    }
                }
                decoder.errors.truncate(errors);
            }
            if frame[0] == packet_id::NEW_SCHEMA {
                *shared_schema.lock().unwrap_or_else(|e| e.into_inner()) = decoder.schema.clone();
                if let Some(sc) = decoder.schema.as_ref() {
                    diag.log_line(format!(
                        "NEW_SCHEMA received: {} classes, {} props, {} events ({} bytes)",
                        sc.classes.len(),
                        sc.global_props.len(),
                        sc.global_events.len(),
                        frame.len()
                    ));
                    emit(&tx, &cancel, LiveEvent::Stage(JoinStage::Receiving)).await;
                }
            }
            reserve_seen_ids(&next_id, &ops);
            let new_instances = ops.iter().filter(|op| matches!(op, RepOp::NewInstance { .. })).count();
            let substantive = has_substantive_initial_data(&ops);
            let services = ops.iter().any(|op| matches!(op, RepOp::Services(_)));
            {
                let mut state = initial.lock().unwrap_or_else(|e| e.into_inner());
                if state.local_player.is_none() {
                    state.local_player = ops.iter().find_map(|op| match op {
                        RepOp::NewInstance { id, class, props, .. }
                            if class == "Player" && props.iter().any(|(name, value)| {
                                name == "UserId" && matches!(value, PropValue::Int(user) | PropValue::Int64(user) if *user as u64 == state.local_user)
                            }) => Some(*id),
                        _ => None,
                    });
                }
            }
            let mut pending = Vec::with_capacity(BATCH_SIZE);
            for op in ops {
                pending.push(op);
                if pending.len() == BATCH_SIZE {
                    if !emit(
                        &tx,
                        &cancel,
                        LiveEvent::Batch(std::mem::replace(
                            &mut pending,
                            Vec::with_capacity(BATCH_SIZE),
                        )),
                    )
                    .await
                    {
                        return;
                    }
                }
            }
            if !pending.is_empty() && !emit(&tx, &cancel, LiveEvent::Batch(pending)).await {
                return;
            }
            let milestone_msg = {
                let mut state = initial.lock().unwrap_or_else(|e| e.into_inner());
                let now = Instant::now();
                let had_marker = state.marker;
                let had_complete = state.initial_data_complete;
                state.record_frame(
                    now,
                    frame[0],
                    new_instances,
                    substantive,
                    services,
                    decoder.schema.is_some(),
                    decoder.initial_data_complete,
                    decoder.seen_marker,
                );
                state.delivering = false;
                progress.packets.store(state.packets, Ordering::Relaxed);
                progress.instances.store(state.instances_count, Ordering::Relaxed);
                progress.recovered_errors.store(state.recovered_errors, Ordering::Relaxed);

                let mut msg = None;
                if state.marker && !had_marker {
                    msg = Some(format!("MARKER arrived ({})", state.diagnostic_snapshot(now)));
                } else if state.initial_data_complete && !had_complete {
                    msg = Some(format!("Tag(13) initial_data_complete arrived ({})", state.diagnostic_snapshot(now)));
                } else if state.instances_count >= state.last_milestone_instances + DIAG_INSTANCE_MILESTONE {
                    state.last_milestone_instances = (state.instances_count / DIAG_INSTANCE_MILESTONE) * DIAG_INSTANCE_MILESTONE;
                    msg = Some(format!("Download milestone: {}", state.diagnostic_snapshot(now)));
                }
                msg
            };
            if let Some(msg) = milestone_msg {
                diag.log_line(msg);
            }
        }
    }
}

/// Keeps this session's next instance referent past every referent in its
/// scope the server has: scopes are a per-server-run counter, and instances
/// a peer made keep their scoped referents in the saved place (Place A holds 765
/// scope-5 instances while its session got scope 8; a game's first
/// session got 5, later ones 13 and 16 alongside 1462 scope-5 instances).
/// A later server run can hand the same scope out again; allocating from
/// index 1 then reused a saved instance's referent, so a new script took
/// LocalMapAssets' referent and its Destroy() was never sent.
fn reserve_seen_ids(next_id: &AtomicU64, ops: &[RepOp]) {
    let scope = next_id.load(Ordering::Acquire) >> 32;
    if scope <= 1 {
        return;
    }
    let highest = ops
        .iter()
        .filter_map(|op| match op {
            RepOp::NewInstance { id, .. } => Some(*id),
            _ => None,
        })
        .filter(|id| id >> 32 == scope && *id as u32 != u32::MAX)
        .max();
    if let Some(id) = highest {
        next_id.fetch_max(id + 1, Ordering::AcqRel);
    }
}

async fn wait_cancelled(cancel: &AtomicBool) {
    while !cancel.load(Ordering::Acquire) {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

async fn run(
    place: u64,
    targets: &[QuicTarget],
    opening: Vec<Vec<u8>>,
    tx: mpsc::SyncSender<LiveEvent>,
    cancel: Arc<AtomicBool>,
    commands: &mut mpsc::Receiver<LiveEdit>,
    next_id: Arc<AtomicU64>,
    progress: Arc<SharedProgress>,
    local_user: u64,
    diag: DiagLog,
) -> Result<RunOutcome> {
    progress.packets.store(0, Ordering::Relaxed);
    progress.instances.store(0, Ordering::Relaxed);
    progress.recovered_errors.store(0, Ordering::Relaxed);
    emit(&tx, &cancel, LiveEvent::Stage(JoinStage::Connecting)).await;
    let mut connected_pair = None;
    let mut connect_err = String::from("Could not connect to the Team Create server");
    for (idx, target) in targets.iter().enumerate() {
        let attempt = tokio::select! {
            connected = connect_quic_with_timeout_log(target, QUIC_CONNECT_TIMEOUT, Some(&diag)) => connected,
            _ = wait_cancelled(&cancel) => return Ok(RunOutcome::Finished),
        };
        match attempt {
            Ok(pair) => {
                connected_pair = Some(pair);
                break;
            }
            Err(e) => {
                log::warn!("Team Create QUIC connect to {} failed: {e}", target.relay);
                connect_err = e.to_string();
                if idx + 1 < targets.len() {
                    diag.log_line(format!(
                        "Failing over to next relay ({}/{}: {})",
                        idx + 2,
                        targets.len(),
                        targets[idx + 1].relay
                    ));
                }
            }
        }
    }
    let Some((_endpoint, connection, _socket)) = connected_pair else {
        return Ok(RunOutcome::RetryableBeforeReady(connect_err));
    };
    if cancel.load(Ordering::Acquire) {
        connection.close(0u32.into(), b"cancelled");
        return Ok(RunOutcome::Finished);
    }
    let shared_schema = Arc::new(Mutex::new(None::<Schema>));
    let seen_sync = Arc::new(AtomicBool::new(false));
    let lane_ended = Arc::new(AtomicBool::new(false));
    let initial = Arc::new(Mutex::new(InitialState { local_user, ..InitialState::default() }));

    let setup = async {
        let mut held_lanes = vec![rtcio::open_lane(&connection, CH_REPLICATION, lane_tag(0)).await?];
        let mut replication = rtcio::open_lane(&connection, CH_REPLICATION, lane_tag(1)).await?;
        for seq in [2, 4, 7, 8, 9, 10, 12, 13] {
            held_lanes.push(rtcio::open_lane(&connection, CH_REPLICATION, lane_tag(seq)).await?);
        }
        let mut replication_control = rtcio::open_lane(&connection, CH_REPLICATION, TAG_CTRL).await?;
        rtcio::send(&mut replication_control, &[0, 0]).await?;
        for (lane, stream) in [(3u32, 2u32), (5, 4), (6, 6), (11, 8)] {
            let mut msg = vec![2, CH_REPLICATION];
            msg.extend_from_slice(&lane.to_be_bytes());
            msg.extend_from_slice(&stream.to_be_bytes());
            rtcio::send(&mut replication_control, &msg).await?;
        }
        let mut ping_control = rtcio::open_lane(&connection, CH_PING, TAG_CTRL).await?;
        rtcio::send(&mut ping_control, &[0, 0]).await?;
        for (lane, stream) in [(2u32, 10u32), (3, 12)] {
            let mut msg = vec![2, CH_PING];
            msg.extend_from_slice(&lane.to_be_bytes());
            msg.extend_from_slice(&stream.to_be_bytes());
            rtcio::send(&mut ping_control, &msg).await?;
        }
        let mut zero_control = rtcio::open_lane(&connection, CH_CONTROL0, TAG_CTRL).await?;
        rtcio::send(&mut zero_control, &[0, 0]).await?;
        let ping = rtcio::open_lane(&connection, CH_PING, lane_tag(1)).await?;
        let opening_count = opening.len();
        let opening_bytes: usize = opening.iter().map(Vec::len).sum();
        emit(&tx, &cancel, LiveEvent::Stage(JoinStage::Handshake)).await;
        for message in opening {
            rtcio::send(&mut replication, &message).await?;
        }
        Ok::<_, NetError>((held_lanes, replication, replication_control, ping_control, zero_control, ping, opening_count, opening_bytes))
    };
    let setup_started = Instant::now();
    diag.log_line("Opening QUIC lanes and sending handshake");
    let setup_result = tokio::select! {
        res = tokio::time::timeout(LANE_SETUP_TIMEOUT, setup) => res,
        _ = wait_cancelled(&cancel) => {
            connection.close(0u32.into(), b"cancelled");
            return Ok(RunOutcome::Finished);
        }
    };
    let (_held_lanes, mut replication, _replication_control, _ping_control, _zero_control, mut ping) = match setup_result {
        Ok(Ok((held, rep, rep_ctrl, ping_ctrl, zero_ctrl, ping, opening_count, opening_bytes))) => {
            diag.log_line(format!(
                "Lanes opened and handshake sent ({opening_count} msgs, {opening_bytes} bytes, {}ms)",
                setup_started.elapsed().as_millis()
            ));
            (held, rep, rep_ctrl, ping_ctrl, zero_ctrl, ping)
        }
        Ok(Err(e)) => {
            diag.log_line(format!("Lane setup/handshake failed ({}ms): {e}", setup_started.elapsed().as_millis()));
            connection.close(0u32.into(), b"setup failed");
            return Ok(RunOutcome::RetryableBeforeReady(format!("Team Create handshake failed: {e}")));
        }
        Err(_) => {
            diag.log_line(format!(
                "Lane setup/handshake timed out after {}s",
                LANE_SETUP_TIMEOUT.as_secs()
            ));
            connection.close(0u32.into(), b"setup timeout");
            return Ok(RunOutcome::RetryableBeforeReady(format!(
                "Team Create handshake timed out after {}s",
                LANE_SETUP_TIMEOUT.as_secs()
            )));
        }
    };
    initial.lock().unwrap_or_else(|e| e.into_inner()).handshake_at = Instant::now();
    let mut interval = tokio::time::interval(Duration::from_millis(20));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut last_ping = Instant::now();
    let mut last_diag_tick = Instant::now();
    let mut control_started = false;
    let mut ready = false;
    let mut sent_stream_request = false;
    let mut rejected_document_edit = false;
    let mut gate = EditGate::default();
    // The last edits written, logged if the server ends the session, so a
    // reset ("Error while receiving data") can be traced to an item.
    let mut recent: std::collections::VecDeque<(Instant, String)> = Default::default();
    let mut dgram_capture = std::env::var("RUSTUDIO_TC_LANES_OUT").ok().and_then(|dir| {
        std::fs::File::create(std::path::Path::new(&dir).join("datagrams.bin")).ok()
    });
    let mut dgram_open = true;
    loop {
        tokio::select! {
            dgram = connection.read_datagram(), if dgram_open => {
                match dgram {
                    Ok(d) => {
                        if let Some(f) = dgram_capture.as_mut() {
                            use std::io::Write;
                            let _ = f.write_all(&rtcio::frame(&d));
                        }
                    }
                    Err(_) => {
                        dgram_open = false;
                        dgram_capture = None;
                    }
                }
            }
            incoming = connection.accept_uni() => {
                match incoming {
                    Ok(stream) => {
                        tokio::spawn(receive_lane(place, stream, tx.clone(), cancel.clone(), seen_sync.clone(), initial.clone(), lane_ended.clone(), shared_schema.clone(), next_id.clone(), progress.clone(), diag.clone()));
                    }
                    Err(e) => {
                        let msg = format!("The Team Create connection ended: {e}");
                        diag.log_line(format!("QUIC connection ended (accept_uni): {e}"));
                        if !ready && !cancel.load(Ordering::Acquire) {
                            connection.close(0u32.into(), b"retry");
                            return Ok(RunOutcome::RetryableBeforeReady(msg));
                        }
                        emit(&tx, &cancel, LiveEvent::Disconnected(msg)).await;
                        break;
                    }
                }
            }
            _ = interval.tick() => {
                if cancel.load(Ordering::Acquire) { break; }
                if lane_ended.load(Ordering::Acquire) {
                    let err = initial.lock().unwrap_or_else(|e| e.into_inner()).lane_error.take()
                        .unwrap_or_else(|| "Primary replication lane ended".into());
                    if !ready {
                        connection.close(0u32.into(), b"retry");
                        return Ok(RunOutcome::RetryableBeforeReady(err));
                    }
                    emit(&tx, &cancel, LiveEvent::Disconnected(err)).await;
                    break;
                }
                let mut send_err: Option<String> = None;
                if seen_sync.swap(false, Ordering::AcqRel) {
                    match tokio::time::timeout(Duration::from_secs(10), rtcio::send(&mut replication, &REP_CONTROL)).await {
                        Ok(Ok(())) => control_started = true,
                        Ok(Err(e)) => send_err = Some(format!("The Team Create connection ended while sending control: {e}")),
                        Err(_) => send_err = Some("Team Create send timed out".into()),
                    }
                }
                if send_err.is_none() {
                    let streaming_player = {
                        let state = initial.lock().unwrap_or_else(|e| e.into_inner());
                        if !sent_stream_request && state.streaming && (state.initial_data_complete || ready) {
                            state.local_player
                        } else {
                            None
                        }
                    };
                    if let Some(player) = streaming_player {
                        let request = shared_schema.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
                            .map(|schema| initial_stream_request(schema, player));
                        match request {
                            Some(Ok(frame)) => {
                                match tokio::time::timeout(Duration::from_secs(10), rtcio::send(&mut replication, &frame)).await {
                                    Ok(Ok(())) => log::info!("Team Create requested initial terrain streaming (place={place})"),
                                    Ok(Err(e)) => send_err = Some(format!("The Team Create connection ended while requesting terrain: {e}")),
                                    Err(_) => send_err = Some("Team Create send timed out".into()),
                                }
                            }
                            Some(Err(error)) => log::warn!("Team Create initial streaming request: {error}"),
                            None => {}
                        }
                        sent_stream_request = true;
                    }
                }
                if send_err.is_none() && last_ping.elapsed() >= Duration::from_secs(1) {
                    let timestamp = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_micros() as u64;
                    match tokio::time::timeout(Duration::from_secs(10), rtcio::send(&mut ping, &rtcio::ping_message(timestamp))).await {
                        Ok(Ok(())) => {}
                        Ok(Err(e)) => send_err = Some(format!("The Team Create connection ended during keepalive: {e}")),
                        Err(_) => send_err = Some("Team Create keepalive timed out".into()),
                    }
                    if send_err.is_none() && control_started {
                        match tokio::time::timeout(Duration::from_secs(10), rtcio::send(&mut replication, &REP_CONTROL)).await {
                            Ok(Ok(())) => {}
                            Ok(Err(e)) => send_err = Some(format!("The Team Create connection ended during replication keepalive: {e}")),
                            Err(_) => send_err = Some("Team Create keepalive timed out".into()),
                        }
                    }
                    last_ping = Instant::now();
                }
                let mut written = 0;
                for _ in 0..EDITS_PER_TICK {
                    if send_err.is_some() || written >= BYTES_PER_TICK { break; }
                    let Ok(edit) = commands.try_recv() else { break; };
                    if let LiveEdit::ResetFailed { ids, clear_rejected } = edit {
                        gate.reset_failed(&ids);
                        if clear_rejected {
                            rejected_document_edit = false;
                        }
                        continue;
                    }
                    if let LiveEdit::Terrain { id, chunks } = edit {
                        let what = format!("terrain {} chunk(s) on {id:#x}", chunks.len());
                        let is_streaming = initial.lock().unwrap_or_else(|e| e.into_inner()).streaming;
                        match crate::writer::terrain(id, is_streaming, &chunks) {
                            Ok(frame) => {
                                written += frame.len();
                                if recent.len() == RECENT_EDITS { recent.pop_front(); }
                                recent.push_back((Instant::now(), format!("{what} ({} bytes)", frame.len())));
                                log::debug!("Team Create wrote {what} ({} bytes)", frame.len());
                                match tokio::time::timeout(Duration::from_secs(10), rtcio::send(&mut replication, &frame)).await {
                                    Ok(Ok(())) => {}
                                    Ok(Err(e)) => {
                                        send_err = Some(format!("The Team Create connection ended while sending terrain: {e}"));
                                        break;
                                    }
                                    Err(_) => {
                                        send_err = Some("Team Create terrain send timed out".into());
                                        break;
                                    }
                                }
                            }
                            Err(error) => {
                                rejected_document_edit = true;
                                emit(&tx, &cancel, LiveEvent::EditFailed { id, error }).await;
                            }
                        }
                        continue;
                    }
                    if rejected_document_edit && matches!(&edit,LiveEdit::Event {class,name,..} if class=="TeamCreatePublishService" && name=="TeamCreatePlaceUploadRequest") {
                        emit(&tx,&cancel,LiveEvent::EditRejected("Save blocked because a local edit could not be synchronized; retain a local copy and reopen the live place".into())).await;
                        continue;
                    }
                    let what = edit.describe();
                    let outcomes = {
                        let schema = shared_schema.lock().unwrap_or_else(|e| e.into_inner());
                        gate.encode(schema.as_ref(), edit)
                    };
                    for outcome in outcomes {
                        match outcome {
                            Outcome::Frame(frame) => {
                                written += frame.len();
                                if recent.len() == RECENT_EDITS { recent.pop_front(); }
                                recent.push_back((Instant::now(), format!("{what} ({} bytes)", frame.len())));
                                log::debug!("Team Create wrote {what} ({} bytes)", frame.len());
                                match tokio::time::timeout(Duration::from_secs(10), rtcio::send(&mut replication, &frame)).await {
                                    Ok(Ok(())) => {}
                                    Ok(Err(e)) => {
                                        send_err = Some(format!("The Team Create connection ended while sending edits: {e}"));
                                        break;
                                    }
                                    Err(_) => {
                                        send_err = Some("Team Create send timed out".into());
                                        break;
                                    }
                                }
                            }
                            Outcome::Failed { id, error } => {
                                rejected_document_edit = true;
                                emit(&tx, &cancel, LiveEvent::EditFailed { id, error }).await;
                            }
                            Outcome::Skipped { id, name, reason } => {
                                emit(&tx, &cancel, LiveEvent::PropertySkipped { id, name, reason }).await;
                            }
                            Outcome::Notice(message) => {
                                emit(&tx, &cancel, LiveEvent::Notice(message)).await;
                            }
                        }
                    }
                }
                if let Some(err) = send_err {
                    if !ready {
                        connection.close(0u32.into(), b"send failed before ready");
                        return Ok(RunOutcome::RetryableBeforeReady(err));
                    }
                    emit(&tx, &cancel, LiveEvent::Disconnected(err)).await;
                    break;
                }
                if !ready {
                    let now = Instant::now();
                    let (can_finish, stall_err, incomplete_stall, recovered_errors, inst_count, pkt_count, snapshot) = {
                        let st = initial.lock().unwrap_or_else(|e| e.into_inner());
                        let snap = if last_diag_tick.elapsed() >= DIAG_STALL_LOG_INTERVAL {
                            Some(st.diagnostic_snapshot(now))
                        } else {
                            None
                        };
                        (
                            st.can_finish(now),
                            st.stall_error(now),
                            !st.initial_data_complete,
                            st.recovered_errors,
                            st.instances_count,
                            st.packets,
                            snap,
                        )
                    };
                    if let Some(snap) = snapshot {
                        last_diag_tick = now;
                        diag.log_line(format!("Waiting for ready: {snap}"));
                    }
                    if let Some(err) = stall_err {
                        log::warn!("Team Create join stalled (place={place}): {err}");
                        diag.log_line(format!("Join stall timeout: {err}"));
                        connection.close(0u32.into(), b"join stall timeout");
                        return Ok(RunOutcome::RetryableBeforeReady(err));
                    }
                    if can_finish {
                        let trigger = if incomplete_stall {
                            format!("stall-complete ({}s quiet without Tag(13))", RECEIVING_STALL_COMPLETE.as_secs())
                        } else {
                            "Tag(13) settled".to_string()
                        };
                        diag.log_line(format!(
                            "Join Ready ({trigger}): instances={inst_count} packets={pkt_count} recovered_errors={recovered_errors}"
                        ));
                        if incomplete_stall {
                            log::warn!(
                                "Team Create initial download quiet for {}s with no new instances (place={place}, instances={inst_count}, packets={pkt_count}); entering live session",
                                RECEIVING_STALL_COMPLETE.as_secs()
                            );
                            emit(
                                &tx,
                                &cancel,
                                LiveEvent::Notice(format!(
                                    "Initial download settled without completion marker; entered place with {inst_count} received instance(s)"
                                )),
                            )
                            .await;
                        }
                        if recovered_errors > 0 {
                            log::warn!(
                                "Team Create recovered broken experience (place={place}): skipped {recovered_errors} corrupt item(s)"
                            );
                            emit(
                                &tx,
                                &cancel,
                                LiveEvent::Notice(format!(
                                    "Recovered broken experience: skipped {recovered_errors} corrupt item(s)"
                                )),
                            )
                            .await;
                        }
                        if !emit(&tx, &cancel, LiveEvent::Ready).await { break; }
                        ready = true;
                    }
                }
            }
        }
    }
    if !cancel.load(Ordering::Acquire) && !recent.is_empty() {
        log::warn!("Team Create session ended (place={place}); the last {} edit(s) written, oldest first:", recent.len());
        for (at, what) in &recent {
            log::warn!("  {:.1} s before the end: {what}", at.elapsed().as_secs_f32());
        }
    }
    connection.close(0u32.into(), b"editor closed session");
    Ok(RunOutcome::Finished)
}

/// What one queued edit turns into on the wire.
#[derive(Debug)]
enum Outcome {
    Frame(Vec<u8>),
    /// A document edit that was not sent.
    Failed { id: u64, error: String },
    /// A created instance's property that was left out.
    Skipped { id: u64, name: String, reason: String },
    /// A non-document message (presence, events) that could not be sent.
    Notice(String),
}

/// Encodes queued edits against the server schema and keeps the stream
/// causally valid: an instance whose create was not sent never has a child
/// created under it, a reparent into or of it, a property change or a
/// reference to it written, since the server drops the whole session on an
/// item naming an instance it doesn't have ("Error while receiving data").
#[derive(Default)]
struct EditGate {
    failed: std::collections::HashSet<u64>,
    /// Client-only / non-replicated instance IDs (e.g. `Camera` / `ThumbnailCamera`)
    /// that must never be sent to the server and never block Team Create saving.
    non_replicated: std::collections::HashSet<u64>,
    /// Shared strings (script Source) already sent on this connection.
    shared: crate::writer::SharedSent,
    /// `(class, prop)` pairs whose non-replicated notice was already emitted this session.
    seen_non_replicated: std::collections::HashSet<(String, String)>,
    /// Non-replicated class names already noticed this session.
    seen_non_replicated_classes: std::collections::HashSet<String>,
}

/// Returns true when `class` is present in the negotiated server schema
/// but `name` (and its wire alias) is absent from that class's replicated
/// property list. Such properties are benign editor-only/non-replicated
/// state rather than a synchronization failure.
fn is_known_non_replicated_class(class: &str) -> bool {
    matches!(
        class,
        "Camera"
            | "ViewportCamera"
            | "Plugin"
            | "PluginAction"
            | "StudioAttachment"
            | "StudioCallout"
            | "ExplorerFilter"
            | "Breakpoint"
            | "DockWidgetPluginGui"
            | "QWidgetPluginGui"
            | "PluginGui"
            | "RelativeGui"
            | "Noise"
    )
}

fn is_non_replicated_prop(schema: &Schema, class: &str, name: &str) -> bool {
    let Some(cls) = schema.classes.iter().find(|c| c.name == class) else {
        return false;
    };
    let wire = crate::writer::wire_name_for(class, name);
    !cls.props.iter().any(|p| p.name == wire || p.name == name)
}

impl EditGate {
    fn reset_failed(&mut self, ids: &[u64]) {
        for id in ids {
            self.failed.remove(id);
        }
    }

    fn record_non_replicated_notice(&mut self, class: &str, name: &str, message: String) -> Option<Outcome> {
        self.seen_non_replicated
            .insert((class.to_string(), name.to_string()))
            .then_some(Outcome::Notice(message))
    }

    fn encode(&mut self, schema: Option<&Schema>, edit: LiveEdit) -> Vec<Outcome> {
        if let LiveEdit::ResetFailed { ids, .. } = edit {
            self.reset_failed(&ids);
            return Vec::new();
        }
        let Some(schema) = schema else {
            let error = "The live schema is not ready".to_string();
            return vec![match edit {
                LiveEdit::Event { .. } => Outcome::Notice(error),
                LiveEdit::Property { class, .. } if class == "Player" => Outcome::Notice(error),
                LiveEdit::Delete(id) => Outcome::Failed { id, error },
                LiveEdit::Property { id, .. } | LiveEdit::Create { id, .. } | LiveEdit::Reparent { id, .. } => {
                    self.failed.insert(id);
                    Outcome::Failed { id, error }
                }
                LiveEdit::Terrain { .. } | LiveEdit::ResetFailed { .. } => unreachable!(),
            }];
        };
        fn contains_ref_in(set: &std::collections::HashSet<u64>, value: &PropValue) -> bool {
            match value {
                PropValue::Ref(Some(target)) => set.contains(target),
                PropValue::Array(items) => items.iter().any(|v| contains_ref_in(set, v)),
                PropValue::Dictionary(entries) => entries.iter().any(|(_, v)| contains_ref_in(set, v)),
                _ => false,
            }
        }
        let failed_ref = |failed: &std::collections::HashSet<u64>, value: &PropValue| {
            contains_ref_in(failed, value)
        };
        match edit {
            LiveEdit::Event { id, class, name, args } => {
                if self.non_replicated.contains(&id) || args.iter().any(|a| contains_ref_in(&self.non_replicated, a)) {
                    return Vec::new();
                }
                if self.failed.contains(&id) || args.iter().any(|a| failed_ref(&self.failed, a)) {
                    return vec![Outcome::Notice(format!(
                        "{class}.{name} refers to an instance that was not created on the server"
                    ))];
                }
                vec![match crate::writer::event(schema, id, &class, &name, &args) {
                    Ok(frame) => Outcome::Frame(frame),
                    Err(error) => Outcome::Notice(error),
                }]
            }
            LiveEdit::Property { id, class, name, value } => {
                if self.non_replicated.contains(&id) || contains_ref_in(&self.non_replicated, &value) {
                    return Vec::new();
                }
                let document = class != "Player";
                if self.failed.contains(&id) || failed_ref(&self.failed, &value) {
                    return vec![Outcome::Failed { id, error: format!("{class}.{name} refers to an instance that was not created on the server") }];
                }
                match crate::writer::property_with(schema, id, &class, &name, &value, &mut self.shared) {
                    Ok(frame) => vec![Outcome::Frame(frame)],
                    Err(error) if !document => vec![Outcome::Notice(error)],
                    Err(error) if is_non_replicated_prop(schema, &class, &name) => {
                        self.record_non_replicated_notice(&class, &name, error).into_iter().collect()
                    }
                    Err(error) => vec![Outcome::Failed { id, error }],
                }
            }
            LiveEdit::Create { id, class, parent, mut props } => {
                if self.non_replicated.contains(&parent) || (!crate::writer::has_class(schema, &class) && is_known_non_replicated_class(&class)) {
                    self.non_replicated.insert(id);
                    if self.seen_non_replicated_classes.insert(class.clone()) {
                        return vec![Outcome::Notice(format!("Skipped local-only class {class} (not replicated by Team Create server)"))];
                    }
                    return Vec::new();
                }
                if self.failed.contains(&parent) {
                    self.failed.insert(id);
                    return vec![Outcome::Failed { id, error: format!("{class} was not created because its parent was not") }];
                }
                let mut out = Vec::new();
                props.retain(|(name, value)| {
                    if contains_ref_in(&self.non_replicated, value) {
                        return false;
                    }
                    let keep = !failed_ref(&self.failed, value);
                    if !keep {
                        out.push(Outcome::Skipped { id, name: name.clone(), reason: "it refers to an instance that was not created".into() });
                    }
                    keep
                });
                match crate::writer::create_partial_with(schema, id, &class, parent, &props, &mut self.shared) {
                    Ok((frame, skipped)) => {
                        for (name, reason) in skipped {
                            if is_non_replicated_prop(schema, &class, &name) {
                                if let Some(notice) = self.record_non_replicated_notice(&class, &name, reason) {
                                    out.push(notice);
                                }
                            } else {
                                out.push(Outcome::Skipped { id, name, reason });
                            }
                        }
                        out.insert(0, Outcome::Frame(frame));
                    }
                    Err(error) => {
                        self.failed.insert(id);
                        out = vec![Outcome::Failed { id, error }];
                    }
                }
                out
            }
            // Never created there: nothing to delete.
            LiveEdit::Delete(id) if self.non_replicated.remove(&id) || self.failed.contains(&id) => Vec::new(),
            LiveEdit::Delete(id) => vec![Outcome::Frame(crate::writer::delete(id))],
            LiveEdit::Reparent { id, parent } => {
                if self.non_replicated.contains(&id) {
                    return Vec::new();
                }
                if self.non_replicated.contains(&parent) {
                    return vec![Outcome::Frame(crate::writer::delete(id))];
                }
                if self.failed.contains(&id) || self.failed.contains(&parent) {
                    return vec![Outcome::Failed { id, error: "The move was not sent because the instance or its new parent was not created on the server".into() }];
                }
                vec![match crate::writer::reparent(schema, id, parent) {
                    Ok(frame) => Outcome::Frame(frame),
                    Err(error) => Outcome::Failed { id, error },
                }]
            }
            LiveEdit::Terrain { .. } | LiveEdit::ResetFailed { .. } => unreachable!(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::replicator::{SchemaClass, SchemaProp};

    #[test]
    fn initial_stream_request_matches_studio() {
        use crate::replicator::SchemaEvent;
        let mut schema = Schema {
            classes: vec![SchemaClass {
                name: "Player".into(),
                props: vec![SchemaProp { name: "ChararacterRegionId".into(), ty: 0x16 }],
                events: vec![SchemaEvent {
                    name: "OverrideStreamRadii".into(), arg_types: vec![0x0a, 0x0a],
                }],
            }],
            ..Schema::default()
        };
        schema.global_props.resize(0x1c96, (0, 1));
        schema.global_props[0x1c95] = (0, 0);
        schema.global_events.resize(0x104f, (0, 1));
        schema.global_events[0x104e] = (0, 0);
        // Reserve the preceding indices for other descriptors.
        schema.classes[0].props.push(SchemaProp { name: "Name".into(), ty: 0x31 });
        schema.classes[0].events.push(SchemaEvent { name: "Other".into(), arg_types: vec![] });
        let frame = initial_stream_request(&schema, 0x30aa).unwrap();
        assert_eq!(frame, [
            0x83, 0x03, 0x01, 0xaa, 0x30, 0, 0, 0x95, 0x1c, 0,
            0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            0x1c, 0, 0x10, 0x27, 0, 0, 0xff, 0x7f,
            0x07, 0x01, 0xaa, 0x30, 0, 0, 0x4e, 0x10,
            0x80, 0x80, 0x08, 0x80, 0x80, 0x08, 0,
        ]);
    }

    fn schema() -> Schema {
        let prop = |name: &str, ty| SchemaProp { name: name.into(), ty };
        Schema {
            classes: vec![
                SchemaClass { name: "Folder".into(), props: vec![prop("Name", 0x31), prop("Capabilities", 0x37)], events: vec![] },
                SchemaClass { name: "ModuleScript".into(), props: vec![prop("Name", 0x31), prop("Source", 0x06)], events: vec![] },
                SchemaClass { name: "ObjectValue".into(), props: vec![prop("Name", 0x31), prop("Value", 0x1c)], events: vec![] },
            ],
            global_props: vec![(0, 0), (0, 1), (1, 0), (1, 1), (2, 0), (2, 1)],
            ..Default::default()
        }
    }

    fn create(id: u64, class: &str, parent: u64, props: Vec<(&str, PropValue)>) -> LiveEdit {
        LiveEdit::Create { id, class: class.into(), parent, props: props.into_iter().map(|(n, v)| (n.into(), v)).collect() }
    }

    /// A reused scope: new referents start past the saved instances' ones.
    #[test]
    fn allocation_skips_referents_the_server_already_has() {
        let next = AtomicU64::new((5 << 32) | 1);
        let new = |id: u64| RepOp::NewInstance { id, class: "Folder".into(), parent: Some(1), props: vec![] };
        reserve_seen_ids(&next, &[new((5 << 32) | 0xa709e), new((5 << 32) | 0x10), new(0x3d6d), new((7 << 32) | 0xffff_fff0)]);
        assert_eq!(next.load(Ordering::Acquire), (5 << 32) | 0xa709f);
        reserve_seen_ids(&next, &[new((5 << 32) | 3)]);
        assert_eq!(next.load(Ordering::Acquire), (5 << 32) | 0xa709f, "never goes back");
        let unassigned = AtomicU64::new(0);
        reserve_seen_ids(&unassigned, &[new((5 << 32) | 3)]);
        assert_eq!(unassigned.load(Ordering::Acquire), 0);
    }

    fn frames(out: &[Outcome]) -> usize {
        out.iter().filter(|o| matches!(o, Outcome::Frame(_))).count()
    }

    /// A create that can't be sent takes down every edit that names it:
    /// children, moves into it, property changes and references.
    #[test]
    fn a_failed_create_blocks_every_edit_that_names_it() {
        let s = schema();
        let mut gate = EditGate::default();
        let out = gate.encode(Some(&s), create(10, "NotAClass", 1, vec![]));
        assert!(matches!(out[..], [Outcome::Failed { id: 10, .. }]));
        let out = gate.encode(Some(&s), create(11, "Folder", 10, vec![("Name", PropValue::String("Child".into()))]));
        assert!(matches!(out[..], [Outcome::Failed { id: 11, .. }]), "{out:?}");
        let out = gate.encode(Some(&s), create(12, "ModuleScript", 11, vec![]));
        assert!(matches!(out[..], [Outcome::Failed { id: 12, .. }]), "grandchildren too");
        let out = gate.encode(Some(&s), LiveEdit::Reparent { id: 5, parent: 11 });
        assert!(matches!(out[..], [Outcome::Failed { id: 5, .. }]));
        let out = gate.encode(Some(&s), LiveEdit::Property { id: 6, class: "ObjectValue".into(), name: "Value".into(), value: PropValue::Ref(Some(12)) });
        assert!(matches!(out[..], [Outcome::Failed { id: 6, .. }]));
        assert!(gate.encode(Some(&s), LiveEdit::Delete(10)).is_empty(), "nothing to delete on the server");
        // Unrelated edits still go out.
        assert_eq!(frames(&gate.encode(Some(&s), create(13, "Folder", 1, vec![]))), 1);
        assert_eq!(frames(&gate.encode(Some(&s), LiveEdit::Delete(7))), 1);
    }

    /// One property the server can't take drops only itself.
    #[test]
    fn unsupported_properties_are_skipped_not_the_instance() {
        let s = schema();
        let mut gate = EditGate::default();
        let out = gate.encode(Some(&s), create(20, "Folder", 1, vec![
            ("Name", PropValue::String("Kit".into())),
            ("Capabilities", PropValue::Bool(true)),
            ("NotReplicated", PropValue::Bool(true)),
        ]));
        assert!(matches!(out[0], Outcome::Frame(_)), "{out:?}");
        let skipped: Vec<_> = out.iter().filter_map(|o| match o { Outcome::Skipped { name, .. } => Some(name.as_str()), _ => None }).collect();
        assert_eq!(skipped, ["Capabilities"]);
        let notices: Vec<_> = out.iter().filter_map(|o| match o { Outcome::Notice(msg) => Some(msg.as_str()), _ => None }).collect();
        assert!(notices.iter().any(|m| m.contains("NotReplicated")), "{out:?}");
        let Outcome::Frame(frame) = &out[0] else { unreachable!() };
        let mut dec = crate::replicator::Decoder::new();
        dec.schema = Some(s.clone());
        let ops = dec.decode_frame(frame[0], &frame[1..]);
        assert!(dec.errors.is_empty(), "{:?}", dec.errors);
        assert!(matches!(&ops[0], RepOp::NewInstance { id: 20, props, .. } if props.len() == 1));
        // A reference to an instance that wasn't created is dropped too.
        gate.encode(Some(&s), create(21, "Nope", 1, vec![]));
        let out = gate.encode(Some(&s), create(22, "ObjectValue", 1, vec![("Value", PropValue::Ref(Some(21)))]));
        assert!(matches!(out[..], [Outcome::Frame(_), Outcome::Skipped { id: 22, .. }]), "{out:?}");
    }

    #[test]
    fn non_replicated_props_are_benign_notices_while_real_errors_still_fail() {
        let s = schema();
        let mut gate = EditGate::default();
        // Property absent from a known class's schema props -> Outcome::Notice (not Failed).
        let out = gate.encode(Some(&s), LiveEdit::Property {
            id: 5,
            class: "Folder".into(),
            name: "HistoryId".into(),
            value: PropValue::String("abc".into()),
        });
        assert!(matches!(out.as_slice(), [Outcome::Notice(m)] if m.contains("HistoryId")), "{out:?}");

        // Real wire-encoding error on a property present in the class's schema -> Outcome::Failed.
        let out = gate.encode(Some(&s), LiveEdit::Property {
            id: 5,
            class: "Folder".into(),
            name: "Capabilities".into(),
            value: PropValue::Bool(true),
        });
        assert!(matches!(out.as_slice(), [Outcome::Failed { id: 5, .. }]), "{out:?}");

        // Unknown class -> Outcome::Failed.
        let out = gate.encode(Some(&s), LiveEdit::Property {
            id: 5,
            class: "NoSuchClass".into(),
            name: "Name".into(),
            value: PropValue::String("x".into()),
        });
        assert!(matches!(out.as_slice(), [Outcome::Failed { id: 5, .. }]), "{out:?}");

        // Missing target instance -> Outcome::Failed even for a non-replicated prop name.
        let _ = gate.encode(Some(&s), create(30, "NotAClass", 1, vec![]));
        let out = gate.encode(Some(&s), LiveEdit::Property {
            id: 30,
            class: "Folder".into(),
            name: "HistoryId".into(),
            value: PropValue::String("abc".into()),
        });
        assert!(matches!(out.as_slice(), [Outcome::Failed { id: 30, .. }]), "{out:?}");
    }

    #[test]
    fn non_replicated_prop_notices_are_deduplicated_per_session() {
        let s = schema();
        let mut gate = EditGate::default();
        let first = gate.encode(Some(&s), LiveEdit::Property {
            id: 5,
            class: "Folder".into(),
            name: "HistoryId".into(),
            value: PropValue::String("a".into()),
        });
        assert!(matches!(first.as_slice(), [Outcome::Notice(m)] if m.contains("HistoryId")), "{first:?}");

        // Second occurrence on Property or Create is suppressed.
        let second = gate.encode(Some(&s), LiveEdit::Property {
            id: 6,
            class: "Folder".into(),
            name: "HistoryId".into(),
            value: PropValue::String("b".into()),
        });
        assert!(second.is_empty(), "{second:?}");

        let third = gate.encode(Some(&s), create(7, "Folder", 1, vec![
            ("Name", PropValue::String("F".into())),
            ("HistoryId", PropValue::String("c".into())),
        ]));
        assert!(matches!(third.as_slice(), [Outcome::Frame(_)]), "{third:?}");

        // A distinct non-replicated property still emits one notice.
        let other = gate.encode(Some(&s), LiveEdit::Property {
            id: 5,
            class: "Folder".into(),
            name: "OtherLocalProp".into(),
            value: PropValue::Bool(true),
        });
        assert!(matches!(other.as_slice(), [Outcome::Notice(m)] if m.contains("OtherLocalProp")), "{other:?}");
    }

    #[test]
    fn reset_failed_removes_only_specified_ids() {
        let s = schema();
        let mut gate = EditGate::default();
        let _ = gate.encode(Some(&s), create(40, "NotAClass", 1, vec![]));
        let _ = gate.encode(Some(&s), create(41, "NotAClass", 1, vec![]));
        assert!(gate.failed.contains(&40));
        assert!(gate.failed.contains(&41));

        let out = gate.encode(Some(&s), LiveEdit::ResetFailed {
            ids: vec![40],
            clear_rejected: true,
        });
        assert!(out.is_empty(), "{out:?}");
        assert!(!gate.failed.contains(&40));
        assert!(gate.failed.contains(&41));

        // ID 40 can now be created cleanly; ID 41 remains blocked.
        assert_eq!(frames(&gate.encode(Some(&s), create(40, "Folder", 1, vec![("Name", PropValue::String("Retry".into()))]))), 1);
        let blocked = gate.encode(Some(&s), create(42, "Folder", 41, vec![]));
        assert!(matches!(blocked.as_slice(), [Outcome::Failed { id: 42, .. }]), "{blocked:?}");
    }

    #[test]
    fn quiet_gap_before_the_end_of_initial_data_cannot_finish_a_join() {
        let start = Instant::now();
        let mut state = InitialState {
            schema: true,
            marker: true,
            instances: true,
            last_batch: Some(start),
            ..InitialState::default()
        };
        let mut decoder = Decoder::new();
        decoder.decode_frame(packet_id::DATA, &[0x10, 12, 0, 0, 0, 0]);
        state.initial_data_complete = decoder.initial_data_complete;
        assert!(!state.can_finish(start + QUIET_PERIOD));

        decoder.decode_frame(packet_id::DATA, &[0x10, 13, 0, 0, 0, 0]);
        assert!(decoder.errors.is_empty());
        state.initial_data_complete = decoder.initial_data_complete;
        let finished_at = start + QUIET_PERIOD * 2;
        state.last_batch = Some(finished_at);
        assert!(!state.can_finish(finished_at));
        assert!(state.can_finish(finished_at + QUIET_PERIOD));
    }

    #[test]
    fn initial_state_gracefully_completes_on_stall_after_instances_arrive() {
        let start = Instant::now();
        let state = InitialState {
            schema: true,
            instances: true,
            initial_data_complete: false,
            last_batch: Some(start),
            last_activity: Some(start),
            handshake_at: start,
            ..InitialState::default()
        };
        // Short quiet gap must not finish before Tag(13).
        assert!(!state.can_finish(start + QUIET_PERIOD));
        // Prolonged stall after instances arrived finishes cleanly instead of hanging forever.
        assert!(state.can_finish(start + RECEIVING_STALL_COMPLETE));
        assert!(state.stall_error(start + RECEIVING_HARD_STALL).is_none());
    }

    #[test]
    fn initial_state_reports_handshake_and_receiving_stall_timeouts() {
        let start = Instant::now();
        let handshake_stalled = InitialState {
            schema: false,
            handshake_at: start,
            ..InitialState::default()
        };
        assert!(handshake_stalled.stall_error(start + Duration::from_secs(5)).is_none());
        assert!(handshake_stalled
            .stall_error(start + HANDSHAKE_TIMEOUT)
            .is_some_and(|m| m.contains("schema")));

        let receiving_stalled = InitialState {
            schema: true,
            instances: false,
            services: false,
            initial_data_complete: false,
            last_activity: Some(start),
            handshake_at: start,
            ..InitialState::default()
        };
        assert!(receiving_stalled.stall_error(start + Duration::from_secs(10)).is_none());
        assert!(receiving_stalled
            .stall_error(start + RECEIVING_HARD_STALL)
            .is_some_and(|m| m.contains("place data")));
    }

    #[test]
    fn initial_state_completes_empty_place_once_initial_data_complete() {
        let start = Instant::now();
        let state = InitialState {
            schema: true,
            instances: false,
            initial_data_complete: true,
            last_activity: Some(start),
            handshake_at: start,
            ..InitialState::default()
        };
        assert!(!state.can_finish(start));
        assert!(state.can_finish(start + QUIET_PERIOD));
    }

    #[test]
    fn compressed_tag_13_and_marker_unwrap_and_trigger_can_finish() {
        let start = Instant::now();
        let mut state = InitialState {
            schema: true,
            instances: true,
            last_batch: Some(start),
            last_activity: Some(start),
            handshake_at: start,
            ..InitialState::default()
        };
        let mut decoder = Decoder::new();

        // Wrap 0x84 MARKER inside 0xa9 with u32 LE uncompressed length + literal LZ4 block
        let inner_marker = [packet_id::MARKER, 0x01, 0x00, 0x00, 0x00];
        let mut compressed_marker = vec![packet_id::COMPRESSED];
        compressed_marker.extend_from_slice(&(inner_marker.len() as u32).to_le_bytes());
        compressed_marker.push((inner_marker.len() as u8) << 4);
        compressed_marker.extend_from_slice(&inner_marker);
        let unwrapped_marker = crate::replicator::unwrap_frame(&compressed_marker).unwrap();
        assert_eq!(unwrapped_marker[0], packet_id::MARKER);
        state.marker |= unwrapped_marker[0] == packet_id::MARKER;
        assert!(state.marker);

        // Wrap 0x83 Tag(13) inside 0xa9
        let inner_tag13 = [packet_id::DATA, 0x10, 13, 0, 0, 0, 0];
        let mut compressed_tag13 = vec![packet_id::COMPRESSED];
        compressed_tag13.extend_from_slice(&(inner_tag13.len() as u32).to_le_bytes());
        compressed_tag13.push((inner_tag13.len() as u8) << 4);
        compressed_tag13.extend_from_slice(&inner_tag13);
        let unwrapped_tag13 = crate::replicator::unwrap_frame(&compressed_tag13).unwrap();
        assert_eq!(unwrapped_tag13[0], packet_id::DATA);
        decoder.decode_frame(unwrapped_tag13[0], &unwrapped_tag13[1..]);
        assert!(decoder.errors.is_empty());
        assert!(decoder.initial_data_complete);

        let completed_at = start + QUIET_PERIOD;
        state.initial_data_complete = decoder.initial_data_complete;
        state.last_batch = Some(completed_at);
        assert!(!state.can_finish(completed_at));
        assert!(state.can_finish(completed_at + QUIET_PERIOD));
    }

    #[test]
    fn initial_state_completes_after_5000_instances_despite_continuous_pings() {
        use crate::replicator::ItemKind;

        let start = Instant::now();
        let mut state = InitialState {
            schema: true,
            handshake_at: start,
            ..InitialState::default()
        };

        // 5,000 instances arrive in batches over 2 seconds
        for batch in 0..50 {
            let t = start + Duration::from_millis(batch * 40);
            state.record_frame(t, packet_id::DATA, 100, true, false, true, false, false);
        }
        let last_inst = start + Duration::from_millis(49 * 40);
        assert_eq!(state.instances_count, 5_000);
        assert_eq!(state.last_instance_at, Some(last_inst));
        assert!(!state.can_finish(last_inst + Duration::from_secs(9)));

        // Continuous pings, stream metadata, presence updates, and empty frames
        // keep arriving every 100ms for 12+ seconds (simulating 1,000+ packets
        // with "last data 0.0s ago" and no Tag 13).
        let ping_ops = [RepOp::Unhandled { kind: ItemKind::Ping }];
        let presence_ops = [
            RepOp::Presence { user_id: 99 },
            RepOp::ChangeProperty {
                id: 99,
                name: "CFrame".into(),
                value: PropValue::Bool(false),
            },
        ];
        assert!(!has_substantive_initial_data(&ping_ops));
        assert!(!has_substantive_initial_data(&presence_ops));

        for i in 1..=120 {
            let t = last_inst + Duration::from_millis(i * 100);
            let ops: &[RepOp] = match i % 3 {
                0 => &ping_ops,
                1 => &presence_ops,
                _ => &[],
            };
            state.record_frame(
                t,
                packet_id::DATA,
                0,
                has_substantive_initial_data(ops),
                false,
                true,
                false,
                false,
            );
            // last_activity keeps advancing, but last_instance_at stays anchored
            assert_eq!(state.last_activity, Some(t));
            assert_eq!(state.last_instance_at, Some(last_inst));
            if t.saturating_duration_since(last_inst) < RECEIVING_STALL_COMPLETE {
                assert!(!state.can_finish(t), "finished too early at {:?}", t - last_inst);
            } else {
                assert!(state.can_finish(t), "must finish at {:?} despite pings", t - last_inst);
            }
        }
        assert_eq!(state.instances_count, 5_000);
        assert_eq!(state.packets, 170);
    }

    #[test]
    fn initial_state_completes_after_tag13_despite_continuous_pings() {
        use crate::replicator::ItemKind;

        let start = Instant::now();
        let mut state = InitialState {
            schema: true,
            handshake_at: start,
            ..InitialState::default()
        };
        state.record_frame(start, packet_id::DATA, 100, true, false, true, false, false);
        let tag_at = start + Duration::from_millis(500);
        state.record_frame(tag_at, packet_id::DATA, 0, false, false, true, true, false);
        assert!(state.initial_data_complete);

        // Pings arriving every 100ms must not push out QUIET_PERIOD
        let ping_ops = [RepOp::Unhandled { kind: ItemKind::Ping }];
        for i in 1..=20 {
            let t = tag_at + Duration::from_millis(i * 100);
            state.record_frame(
                t,
                packet_id::DATA,
                0,
                has_substantive_initial_data(&ping_ops),
                false,
                true,
                true,
                false,
            );
        }
        assert!(state.can_finish(tag_at + QUIET_PERIOD));
    }

    #[test]
    fn large_place_brief_network_pause_does_not_prematurely_finish() {
        let start = Instant::now();
        let mut state = InitialState {
            schema: true,
            handshake_at: start,
            ..InitialState::default()
        };

        // First 6,000 instances arrive over 3s.
        for batch in 0..60 {
            let t = start + Duration::from_millis(batch * 50);
            state.record_frame(t, packet_id::DATA, 100, true, false, true, false, false);
        }
        let pause_start = start + Duration::from_millis(59 * 50);
        assert_eq!(state.instances_count, 6_000);

        // Brief 2s (and even 5s) network pause mid-download must NOT trigger can_finish.
        assert!(!state.can_finish(pause_start + Duration::from_secs(2)));
        assert!(!state.can_finish(pause_start + Duration::from_secs(5)));

        // Stream resumes with another 6,000 instances (total 12,000 > 10,000).
        let resume = pause_start + Duration::from_secs(5);
        for batch in 0..60 {
            let t = resume + Duration::from_millis(batch * 50);
            state.record_frame(t, packet_id::DATA, 100, true, false, true, false, false);
        }
        let last_inst = resume + Duration::from_millis(59 * 50);
        assert_eq!(state.instances_count, 12_000);
        assert!(!state.can_finish(last_inst + Duration::from_secs(9)));
        assert!(state.can_finish(last_inst + RECEIVING_STALL_COMPLETE));
    }

    #[test]
    fn failed_instance_blocks_live_event() {
        let s = schema();
        let mut gate = EditGate::default();
        let _ = gate.encode(Some(&s), create(50, "NotAClass", 1, vec![]));
        let out = gate.encode(Some(&s), LiveEdit::Event {
            id: 50,
            class: "Folder".into(),
            name: "SomeEvent".into(),
            args: vec![],
        });
        assert!(matches!(out.as_slice(), [Outcome::Notice(m)] if m.contains("not created")), "{out:?}");
        let out_arg = gate.encode(Some(&s), LiveEdit::Event {
            id: 1,
            class: "Folder".into(),
            name: "SomeEvent".into(),
            args: vec![PropValue::Ref(Some(50))],
        });
        assert!(matches!(out_arg.as_slice(), [Outcome::Notice(m)] if m.contains("not created")), "{out_arg:?}");
    }

    #[test]
    fn diag_log_redacts_secrets_formats_timestamps_and_caps_ring_buffer() {
        let base = Instant::now();
        let log = DiagLog::with_started(base);

        // Redaction of Roblox cookie warning, cookies, tickets, bearer/CSRF tokens, and private keys.
        log.log_line_at(
            base + Duration::from_millis(65_432),
            "Cookie: .ROBLOSECURITY=_|WARNING:-DO-NOT-SHARE-THIS.--abc123; authenticationTicket=\"secret-ticket-99\" NetStackTokenValue=deadbeef Authorization: Bearer eyJhbGciOi",
        );
        let lines = log.lines();
        assert_eq!(lines.len(), 1);
        assert!(lines[0].starts_with("[+01:05.432] "), "got {}", lines[0]);
        assert!(!lines[0].contains("DO-NOT-SHARE-THIS"), "cookie leaked: {}", lines[0]);
        assert!(!lines[0].contains("abc123"), "cookie value leaked: {}", lines[0]);
        assert!(!lines[0].contains("secret-ticket-99"), "ticket leaked: {}", lines[0]);
        assert!(!lines[0].contains("deadbeef"), "netstack token leaked: {}", lines[0]);
        assert!(!lines[0].contains("eyJhbGciOi"), "bearer token leaked: {}", lines[0]);
        assert!(lines[0].contains("<redacted>"), "missing redaction marker: {}", lines[0]);

        let pem = redact_sensitive("-----BEGIN PRIVATE KEY----- MIIEvQIBADANBg");
        assert!(!pem.contains("MIIEvQIBADANBg"));
        assert!(pem.contains("redacted"));

        // Ring buffer cap at DIAG_LOG_CAPACITY (400).
        let cap_log = DiagLog::with_started(base);
        for i in 0..(DIAG_LOG_CAPACITY + 25) {
            cap_log.log_line_at(base + Duration::from_millis(i as u64), &format!("entry #{i}"));
        }
        assert_eq!(cap_log.len(), DIAG_LOG_CAPACITY);
        assert_eq!(cap_log.dropped(), 25);
        let all = cap_log.lines();
        assert!(all.first().unwrap().contains("entry #25"), "oldest kept should be #25: {}", all[0]);
        assert!(all.last().unwrap().contains(&format!("entry #{}", DIAG_LOG_CAPACITY + 24)));
        let formatted = cap_log.format_text();
        assert!(formatted.contains("25 earlier log line(s) truncated"));
    }

    #[test]
    fn continuous_change_property_does_not_hang_initial_download_or_tag13_settle() {
        let start = Instant::now();
        let mut state = InitialState {
            schema: true,
            schema_at: Some(start),
            handshake_at: start,
            ..InitialState::default()
        };
        // Initial batch of instances arrives.
        state.record_frame(start, packet_id::DATA, 250, true, false, true, false, false);
        assert_eq!(state.instances_count, 250);

        // Non-collaborator ChangeProperty & ChangeAttribute flood every 500ms must NOT
        // reset last_instance_at or prevent RECEIVING_STALL_COMPLETE.
        let prop_ops = [
            RepOp::ChangeProperty {
                id: 42,
                name: "ClockTime".into(),
                value: PropValue::Float32(14.0),
            },
            RepOp::ChangeAttribute {
                id: 42,
                name: "Tick".into(),
                value: vec![1, 2, 3],
            },
        ];
        assert!(!has_substantive_initial_data(&prop_ops));
        for i in 1..=22 {
            let t = start + Duration::from_millis(i * 500);
            state.record_frame(
                t,
                packet_id::DATA,
                0,
                has_substantive_initial_data(&prop_ops),
                false,
                true,
                false,
                false,
            );
        }
        assert!(state.can_finish(start + RECEIVING_STALL_COMPLETE));

        // Even if continuous NewInstances arrive AFTER Tag(13), TAG13_MAX_SETTLE bounds Ready.
        let mut tag_state = InitialState {
            schema: true,
            schema_at: Some(start),
            handshake_at: start,
            ..InitialState::default()
        };
        tag_state.record_frame(start, packet_id::DATA, 100, true, false, true, true, false);
        assert!(tag_state.initial_data_complete);
        for i in 1..=12 {
            let t = start + Duration::from_millis(i * 500);
            tag_state.record_frame(t, packet_id::DATA, 1, true, false, true, true, false);
        }
        assert!(tag_state.can_finish(start + TAG13_MAX_SETTLE));
    }

    #[test]
    fn compressed_errors_with_zero_instances_trigger_hard_stall_with_diagnostics() {
        let start = Instant::now();
        let mut state = InitialState {
            schema: true,
            schema_at: Some(start + Duration::from_secs(2)),
            handshake_at: start,
            compressed_err: 7,
            packets: 12,
            ..InitialState::default()
        };
        state.packet_counts.insert(packet_id::COMPRESSED, 7);
        state.packet_counts.insert(packet_id::DATA, 5);
        // Not stalled yet at schema_at + 29s
        assert!(state.stall_error(start + Duration::from_secs(31)).is_none());
        // Stalled at schema_at + 30s with diagnostic counts
        let err = state
            .stall_error(start + Duration::from_secs(32))
            .expect("must report hard stall");
        assert!(err.contains("0xa9_err=7"), "{err}");
        assert!(err.contains("0xa9(COMPRESSED)=7"), "{err}");
    }
}

/// Writes a message with an unknown item (after its schema message, in the
/// `RUSTUDIO_TC_BAD_FRAME` format) to `<cache>/rustudio/tc-unknown/` so the
/// item can be decoded later. Keeps the newest 20.
fn save_unknown_frame(schema: &[u8], frame: &[u8], kinds: &str) -> Option<std::path::PathBuf> {
    use std::io::Write;
    let dir = std::env::var("RUSTUDIO_CACHE_DIR")
        .ok()
        .filter(|s| !s.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(|| {
            std::env::var_os("XDG_CACHE_HOME")
                .filter(|s| !s.is_empty())
                .map(std::path::PathBuf::from)
                .or_else(|| std::env::var_os("HOME").map(|h| std::path::PathBuf::from(h).join(".cache")))
                .map(|d| d.join("rustudio"))
        })?
        .join("tc-unknown");
    std::fs::create_dir_all(&dir).ok()?;
    if let Ok(entries) = std::fs::read_dir(&dir) {
        let mut files: Vec<_> = entries.flatten().map(|e| e.path()).collect();
        if files.len() >= 20 {
            files.sort();
            for old in &files[..files.len() - 19] {
                let _ = std::fs::remove_file(old);
            }
        }
    }
    let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis()).unwrap_or(0);
    let path = dir.join(format!("{stamp}-item-{kinds}.stream"));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&path).ok()?;
    file.write_all(&[6, 1, 4, 0, 0, 0, 1]).ok()?;
    file.write_all(&rtcio::frame(schema)).ok()?;
    file.write_all(&rtcio::frame(frame)).ok()?;
    Some(path)
}
