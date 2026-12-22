//! The REST matchmaker for a Team Create join (docs/TEAMCREATE.md §3).
//!
//! The call order is: `GetCanCollaborate` (with a
//! `robloxctx-authenticated-userid` header), then `POST
//! gamejoin.roblox.com/v1/team-create {gameJoinAttemptId, placeId}`, polled
//! until ready, yielding a join script.
//!
//! **Every call here changes server state** (it can start an RCC server), so
//! callers explicitly request a live join. [`Matchmaker::join`] requires
//! [`LiveJoinConsent`]; the live-session entry point supplies it for that request.

use crate::error::{NetError, Result};
use crate::joinscript::JoinScript;
use rustudio_account::Session;

/// `POST gamejoin.roblox.com/v1/team-create` — the matchmaker.
pub const GAMEJOIN_TEAM_CREATE: &str = "https://gamejoin.roblox.com/v1/team-create";
/// `POST .../team-create-service/v1/GetCanCollaborate`. Needs a
/// `robloxctx-authenticated-userid` header, supplied by the matchmaker.
pub const CAN_COLLABORATE: &str =
    "https://apis.roblox.com/team-create-service/v1/GetCanCollaborate";

/// The matchmaker request body (`TeamCreateRequest`). Only the two required
/// fields; the optional ones (gamerTag, joinOrigin, …) are omitted.
#[derive(Debug, Clone, serde::Serialize)]
pub struct TeamCreateRequest {
    #[serde(rename = "gameJoinAttemptId")]
    pub game_join_attempt_id: String,
    #[serde(rename = "placeId")]
    pub place_id: u64,
}

impl TeamCreateRequest {
    pub fn new(place_id: u64, game_join_attempt_id: impl Into<String>) -> Self {
        TeamCreateRequest {
            game_join_attempt_id: game_join_attempt_id.into(),
            place_id,
        }
    }
    pub fn to_json(&self) -> String {
        serde_json::to_string(self).expect("TeamCreateRequest serializes")
    }
}

/// The matchmaker reply (`GameJoinResponse`). `status`: by Studio's game-join
/// convention, 0/1/22 mean wait-and-poll and 2 means ready (docs/TEAMCREATE.md §3.4).
/// `join_script` is the inner `JoinInformation` JSON (or fetched from
/// `join_script_url`).
#[derive(Debug, Clone, serde::Deserialize)]
pub struct GameJoinResponse {
    #[serde(default, rename = "status", alias = "Status")]
    pub status: Option<i64>,
    #[serde(default, rename = "message", alias = "Message")]
    pub message: Option<String>,
    #[serde(default, rename = "jobId", alias = "JobId")]
    pub job_id: Option<String>,
    #[serde(
        default,
        rename = "authenticationTicket",
        alias = "AuthenticationTicket"
    )]
    pub authentication_ticket: Option<String>,
    #[serde(
        default,
        rename = "joinScript",
        alias = "settings",
        alias = "JoinScript",
        alias = "Settings"
    )]
    pub join_script: Option<serde_json::Value>,
    #[serde(default, rename = "joinScriptUrl", alias = "JoinScriptUrl")]
    pub join_script_url: Option<String>,
    #[serde(default, rename = "queuePosition", alias = "QueuePosition")]
    pub queue_position: Option<i64>,
    #[serde(default, rename = "statusData", alias = "StatusData")]
    pub status_data: Option<serde_json::Value>,
}

impl GameJoinResponse {
    /// Returns true if a non-empty inline `joinScript` or `joinScriptUrl` was
    /// returned.
    pub fn has_join_payload(&self) -> bool {
        let has_script = match self.join_script.as_ref() {
            Some(serde_json::Value::String(s)) => !s.trim().is_empty(),
            Some(serde_json::Value::Object(map)) => !map.is_empty(),
            _ => false,
        };
        let has_url = self
            .join_script_url
            .as_deref()
            .is_some_and(|u| !u.trim().is_empty());
        has_script || has_url
    }

    /// Returns true when the server has returned a usable join payload,
    /// regardless of whether `status` is `2` or another code.
    pub fn is_ready(&self) -> bool {
        self.has_join_payload()
    }

    pub fn is_waiting(&self) -> bool {
        !self.is_ready() && matches!(self.status, Some(0 | 1 | 22))
    }

    /// Returns true if `jobId` is a non-empty, non-zero server job identifier.
    pub fn has_allocated_job(&self) -> bool {
        self.job_id.as_deref().map(str::trim).is_some_and(|id| {
            !id.is_empty() && !id.chars().all(|c| c == '0' || c == '-')
        })
    }

    /// Returns true if the response includes a non-empty `authenticationTicket`.
    pub fn has_authentication_ticket(&self) -> bool {
        self.authentication_ticket
            .as_deref()
            .is_some_and(|t| !t.trim().is_empty())
    }

    /// Concise, non-secret summary of `statusData`, if any useful detail is present.
    pub fn status_data_summary(&self) -> Option<String> {
        self.status_data.as_ref().and_then(summarize_status_data)
    }

    /// Parse the inner join script, if present inline.
    pub fn parse_join_script(&self) -> Result<JoinScript> {
        let v = self
            .join_script
            .as_ref()
            .ok_or_else(|| NetError::JoinScript("no inline joinScript".into()))?;
        // The joinScript can be an object or a JSON string holding an object.
        let text = match v {
            serde_json::Value::String(s) => s.clone(),
            other => other.to_string(),
        };
        JoinScript::parse(&text).map_err(NetError::JoinScript)
    }
}

/// `GetCanCollaborate` request body.
#[derive(Debug, Clone, serde::Serialize)]
pub struct CanCollaborateRequest {
    #[serde(rename = "universeId")]
    pub universe_id: u64,
}

impl CanCollaborateRequest {
    pub fn to_json(universe_id: u64) -> String {
        serde_json::to_string(&CanCollaborateRequest { universe_id })
            .expect("CanCollaborateRequest serializes")
    }
}

/// A capability token proving the caller means to open a live session (which
/// can start an RCC server). Construct it only at a real user action.
pub struct LiveJoinConsent(());
impl LiveJoinConsent {
    /// The caller affirms the user asked to join this live Team Create
    /// session and understands it contacts Roblox and may start a server.
    pub fn user_requested_live_join() -> Self {
        LiveJoinConsent(())
    }
}

/// Polling budget: Studio uses `FIntStudioTeamCreateGamejoinRequestTimeoutMs`
/// = 10000 per attempt (docs/TEAMCREATE.md §3.3).
#[derive(Debug, Clone, Copy)]
pub struct PollBudget {
    pub attempts: u32,
    pub delay_ms: u64,
}
impl Default for PollBudget {
    fn default() -> Self {
        PollBudget {
            // A cold Team Create server (nobody in the place) commonly takes
            // 25-55 s to boot; keep polling up to ~120 s total.
            attempts: 80,
            delay_ms: 1500,
        }
    }
}

pub struct Matchmaker<'a> {
    session: &'a Session,
}

/// `POST gamejoin.roblox.com/v1/team-create-preemptive`: optional warm-up endpoint
/// (not called synchronously before `/v1/team-create` to avoid conflicting on the
/// same `gameJoinAttemptId`).
pub const GAMEJOIN_TEAM_CREATE_PREEMPTIVE: &str =
    "https://gamejoin.roblox.com/v1/team-create-preemptive";

/// What the matchmaker handed back: the join script plus the raw JSON (a
/// secret: it holds the tickets and tokens; never log or persist it except
/// to a 0600 research file the caller shreds).
pub struct JoinResult {
    pub join: JoinScript,
    pub raw: crate::Redacted,
}

fn team_create_headers(
    user_id: u64,
    universe_id: u64,
    place_id: Option<u64>,
) -> Vec<(&'static str, String)> {
    let mut headers = vec![
        ("robloxctx-authenticated-userid", user_id.to_string()),
        // gamejoin answers a browser user agent with HTTP 500
        // InternalServerError [verified: live 2026-11-05].
        ("User-Agent", "RobloxStudio/WinInet".to_string()),
        ("Accept", "application/json".to_string()),
    ];
    if let Some(pid) = place_id.filter(|&id| id != 0) {
        headers.push(("Roblox-Place-Id", pid.to_string()));
    }
    if universe_id != 0 {
        headers.push(("Roblox-Universe-Id", universe_id.to_string()));
    }
    headers
}

impl<'a> Matchmaker<'a> {
    pub fn new(session: &'a Session) -> Self {
        Matchmaker { session }
    }

    fn post_timeout(
        &self,
        url: &str,
        body: &str,
        universe_id: u64,
        place_id: Option<u64>,
        timeout: std::time::Duration,
    ) -> Result<(u16, String)> {
        let owned = team_create_headers(self.session.profile.id, universe_id, place_id);
        let borrowed: Vec<(&str, &str)> = owned.iter().map(|(k, v)| (*k, v.as_str())).collect();
        Ok(self.session.post_csrf_with_timeout(
            url,
            "application/json",
            body.as_bytes(),
            &borrowed,
            Some(timeout),
        )?)
    }

    /// `GetCanCollaborate` for a universe. Read-only on Roblox's side.
    pub fn can_collaborate(&self, universe_id: u64) -> Result<()> {
        let (status, text) = self.post_timeout(
            CAN_COLLABORATE,
            &CanCollaborateRequest::to_json(universe_id),
            universe_id,
            None,
            std::time::Duration::from_secs(10),
        )?;
        if status != 200 {
            return Err(NetError::Http { what: "GetCanCollaborate".into(), status });
        }
        let v: serde_json::Value = serde_json::from_str(&text)?;
        if v.get("CanCollaborate").and_then(|b| b.as_bool()) == Some(true) {
            Ok(())
        } else {
            Err(NetError::CannotCollaborate(
                v.get("Error").and_then(|e| e.as_str()).unwrap_or("unknown").to_string(),
            ))
        }
    }

    /// The whole Studio open sequence (docs/TEAMCREATE.md §3): `GetCanCollaborate`,
    /// then `/v1/team-create` polled until ready.
    /// **State-changing** (it can start an RCC): requires [`LiveJoinConsent`].
    pub fn join(
        &self,
        universe_id: u64,
        place_id: u64,
        consent: LiveJoinConsent,
        budget: PollBudget,
    ) -> Result<JoinResult> {
        self.join_with_progress(universe_id, place_id, consent, budget, &mut |_, _| {})
    }

    /// [`Self::join`], reporting each poll: (attempt, Roblox's message).
    pub fn join_with_progress(
        &self,
        universe_id: u64,
        place_id: u64,
        consent: LiveJoinConsent,
        budget: PollBudget,
        progress: &mut dyn FnMut(u32, &str),
    ) -> Result<JoinResult> {
        let never = std::sync::atomic::AtomicBool::new(false);
        self.join_with_progress_cancel(universe_id, place_id, consent, budget, &never, progress)
    }

    /// Cancellable [`Self::join_with_progress`]: checks `cancel` before every
    /// request and during sleeps so cancelling stops polling immediately,
    /// keeps the same `gameJoinAttemptId` across cold RCC spin-ups for at least
    /// 60 s (rotating at most once), and polls at a steady non-spammy cadence
    /// (1000 ms for the first 3 polls, 1500 ms for polls 3..15, 2000 ms after).
    pub fn join_with_progress_cancel(
        &self,
        universe_id: u64,
        place_id: u64,
        consent: LiveJoinConsent,
        budget: PollBudget,
        cancel: &std::sync::atomic::AtomicBool,
        progress: &mut dyn FnMut(u32, &str),
    ) -> Result<JoinResult> {
        self.join_with_progress_cancel_log(universe_id, place_id, consent, budget, cancel, progress, None)
    }

    /// Like [`Self::join_with_progress_cancel`], emitting redacted per-poll
    /// diagnostics to `diag`.
    pub fn join_with_progress_cancel_log(
        &self,
        universe_id: u64,
        place_id: u64,
        _consent: LiveJoinConsent,
        budget: PollBudget,
        cancel: &std::sync::atomic::AtomicBool,
        progress: &mut dyn FnMut(u32, &str),
        diag: Option<&crate::live::DiagLog>,
    ) -> Result<JoinResult> {
        use std::sync::atomic::Ordering;
        let log_diag = |msg: String| {
            if let Some(d) = diag {
                d.log_line(msg);
            }
        };
        let sleep_cancellable = |dur: std::time::Duration| -> bool {
            let end = std::time::Instant::now() + dur;
            while std::time::Instant::now() < end {
                if cancel.load(Ordering::Acquire) {
                    return true;
                }
                let step = end
                    .saturating_duration_since(std::time::Instant::now())
                    .min(std::time::Duration::from_millis(100));
                if !step.is_zero() {
                    std::thread::sleep(step);
                }
            }
            cancel.load(Ordering::Acquire)
        };
        let started = std::time::Instant::now();
        let total = std::time::Duration::from_secs(120);
        if cancel.load(Ordering::Acquire) {
            return Err(NetError::Other("Cancelled".into()));
        }
        let collab_started = std::time::Instant::now();
        log_diag(format!("Matchmaker: checking GetCanCollaborate(universe={universe_id})"));
        if let Err(e) = self.can_collaborate(universe_id) {
            log_diag(format!(
                "Matchmaker: GetCanCollaborate failed ({}ms): {e}",
                collab_started.elapsed().as_millis()
            ));
            return Err(e);
        }
        log_diag(format!(
            "Matchmaker: GetCanCollaborate OK ({}ms)",
            collab_started.elapsed().as_millis()
        ));
        if cancel.load(Ordering::Acquire) {
            return Err(NetError::Other("Cancelled".into()));
        }
        let mut attempt_id = new_attempt_id();
        let mut body = TeamCreateRequest::new(place_id, attempt_id.clone()).to_json();
        let mut attempt_started = std::time::Instant::now();
        let mut attempt_rotations: u32 = 0;
        let mut last = String::new();
        let mut last_logged_status: Option<Option<i64>> = None;
        let mut last_logged_keys: Option<String> = None;
        log_diag(format!(
            "Matchmaker: polling /v1/team-create place={place_id} attempt_id={}",
            &attempt_id[..8.min(attempt_id.len())]
        ));
        for attempt in 0..budget.attempts {
            if cancel.load(Ordering::Acquire) {
                return Err(NetError::Other("Cancelled".into()));
            }
            progress(attempt + 1, &last);
            let remaining = total.saturating_sub(started.elapsed());
            if remaining.is_zero() { break; }
            let req_started = std::time::Instant::now();
            let reply = self.post_timeout(
                GAMEJOIN_TEAM_CREATE,
                &body,
                universe_id,
                Some(place_id),
                remaining.min(std::time::Duration::from_secs(10)),
            );
            let req_ms = req_started.elapsed().as_millis();
            if cancel.load(Ordering::Acquire) {
                return Err(NetError::Other("Cancelled".into()));
            }
            let (status, text) = match reply {
                Ok((status, _)) if retryable_http(status) => {
                    let delay = poll_delay_for(attempt, budget).min(total.saturating_sub(started.elapsed()));
                    last = format!("Temporary server error (HTTP {status}); retrying");
                    log::warn!("team-create place {place_id} check {}: HTTP {status}", attempt + 1);
                    log_diag(format!(
                        "Matchmaker poll #{}: HTTP {status} ({req_ms}ms) -> retryable, backoff {}ms",
                        attempt + 1,
                        delay.as_millis()
                    ));
                    progress(attempt + 1, &last);
                    if sleep_cancellable(delay) {
                        return Err(NetError::Other("Cancelled".into()));
                    }
                    continue;
                }
                Ok(reply) => reply,
                Err(err) => {
                    let delay = poll_delay_for(attempt, budget).min(total.saturating_sub(started.elapsed()));
                    last = "Request timed out or connection failed; retrying".into();
                    log::warn!("team-create place {place_id} check {}: transport error: {err}", attempt + 1);
                    log_diag(format!(
                        "Matchmaker poll #{}: transport error ({req_ms}ms): {err}; backoff {}ms",
                        attempt + 1,
                        delay.as_millis()
                    ));
                    progress(attempt + 1, &last);
                    if sleep_cancellable(delay) {
                        return Err(NetError::Other("Cancelled".into()));
                    }
                    continue;
                }
            };
            if status != 200 {
                log_diag(format!(
                    "Matchmaker poll #{}: fatal HTTP {status} ({req_ms}ms)",
                    attempt + 1
                ));
                return Err(NetError::Http { what: "Team Create request".into(), status });
            }
            let resp: GameJoinResponse = match serde_json::from_str(&text) {
                Ok(r) => r,
                Err(err) => {
                    log_diag(format!(
                        "Matchmaker poll #{}: HTTP 200 JSON parse error ({req_ms}ms): {err}",
                        attempt + 1
                    ));
                    return Err(err.into());
                }
            };
            let status_data_info = resp.status_data_summary();
            let job_tag = if resp.has_allocated_job() {
                let raw_id = resp.job_id.as_deref().unwrap_or("").trim();
                let short = &raw_id[..8.min(raw_id.len())];
                format!("yes({short})")
            } else {
                "none".to_string()
            };
            let has_inline_script = resp.join_script.as_ref().is_some_and(|v| match v {
                serde_json::Value::String(s) => !s.trim().is_empty(),
                serde_json::Value::Object(m) => !m.is_empty(),
                _ => false,
            });
            let has_url = resp.join_script_url.as_deref().is_some_and(|u| !u.trim().is_empty());
            let resp_keys = serde_json::from_str::<serde_json::Value>(&text)
                .ok()
                .and_then(|v| {
                    v.as_object().map(|o| {
                        let mut ks: Vec<&str> = o.keys().map(String::as_str).collect();
                        ks.sort_unstable();
                        ks.join(",")
                    })
                });
            let keys_suffix = if resp_keys != last_logged_keys {
                last_logged_keys = resp_keys.clone();
                resp_keys
                    .as_deref()
                    .map(|k| format!(" keys=[{k}]"))
                    .unwrap_or_default()
            } else {
                String::new()
            };
            log_diag(format!(
                "Matchmaker poll #{}: HTTP 200 ({req_ms}ms) status={:?} job={job_tag} queue={:?} script={has_inline_script} url={has_url} msg={:?} statusData={:?}{keys_suffix}",
                attempt + 1,
                resp.status,
                resp.queue_position,
                resp.message.as_deref().unwrap_or(""),
                status_data_info.as_deref().unwrap_or("")
            ));
            if attempt == 0 || last_logged_status != Some(resp.status) || (attempt + 1) % 5 == 0 {
                last_logged_status = Some(resp.status);
                log::info!(
                    "team-create place {place_id} check {}: status={:?} job={} auth_ticket={} queue={:?} has_script={} has_url={} msg={:?} status_data={:?}",
                    attempt + 1,
                    resp.status,
                    resp.has_allocated_job(),
                    resp.has_authentication_ticket(),
                    resp.queue_position,
                    resp.join_script.is_some(),
                    resp.join_script_url.is_some(),
                    resp.message.as_deref().unwrap_or(""),
                    status_data_info.as_deref().unwrap_or("")
                );
            }
            // Accept a join payload whenever present, even if `status` differs from 2
            // or was omitted.
            if resp.is_ready() {
                if has_inline_script {
                    let js = resp.join_script.as_ref().unwrap();
                    let raw = match js {
                        serde_json::Value::String(s) => s.clone(),
                        other => other.to_string(),
                    };
                    let join = resp.parse_join_script().map_err(|e| {
                        log_diag(format!("Matchmaker poll #{}: inline joinScript parse failed: {e}", attempt + 1));
                        e
                    })?;
                    log_diag(format!("Matchmaker poll #{}: parsed inline joinScript", attempt + 1));
                    return Ok(JoinResult { join, raw: crate::Redacted::new(raw) });
                }
                if let Some(url) = resp.join_script_url.as_deref().map(str::trim).filter(|u| !u.is_empty()) {
                    if cancel.load(Ordering::Acquire) {
                        return Err(NetError::Other("Cancelled".into()));
                    }
                    let safe_url = url.split('?').next().unwrap_or(url);
                    let fetch_started = std::time::Instant::now();
                    log_diag(format!("Matchmaker poll #{}: fetching joinScriptUrl {safe_url}", attempt + 1));
                    let owned = team_create_headers(self.session.profile.id, universe_id, Some(place_id));
                    let borrowed: Vec<(&str, &str)> = owned.iter().map(|(k, v)| (*k, v.as_str())).collect();
                    let (st, fetched) = self.session.get_with_headers(url, &borrowed).map_err(|e| {
                        log_diag(format!(
                            "Matchmaker poll #{}: joinScriptUrl fetch error ({}ms): {e}",
                            attempt + 1,
                            fetch_started.elapsed().as_millis()
                        ));
                        e
                    })?;
                    let fetch_ms = fetch_started.elapsed().as_millis();
                    if cancel.load(Ordering::Acquire) {
                        return Err(NetError::Other("Cancelled".into()));
                    }
                    if st == 200 {
                        let join = JoinScript::parse(&fetched).map_err(|e| {
                            log_diag(format!("Matchmaker poll #{}: joinScriptUrl parse failed ({fetch_ms}ms): {e}", attempt + 1));
                            NetError::JoinScript(e)
                        })?;
                        log_diag(format!("Matchmaker poll #{}: fetched & parsed joinScriptUrl HTTP 200 ({fetch_ms}ms)", attempt + 1));
                        return Ok(JoinResult { join, raw: crate::Redacted::new(fetched) });
                    }
                    log_diag(format!("Matchmaker poll #{}: joinScriptUrl returned HTTP {st} ({fetch_ms}ms)", attempt + 1));
                    return Err(NetError::JoinScript(format!(
                        "joinScriptUrl returned HTTP {st}"
                    )));
                }
                return Err(NetError::JoinScript("no inline joinScript".into()));
            }
            let Some(code) = resp.status else {
                let keys = serde_json::from_str::<serde_json::Value>(&text)
                    .ok()
                    .and_then(|v| {
                        v.as_object().map(|o| {
                            let mut ks: Vec<&str> = o.keys().map(String::as_str).collect();
                            ks.sort_unstable();
                            ks.join(", ")
                        })
                    })
                    .unwrap_or_else(|| "non-object".into());
                log::warn!(
                    "team-create place {place_id} check {}: HTTP 200 missing status field (keys: {keys})",
                    attempt + 1
                );
                log_diag(format!(
                    "Matchmaker poll #{}: HTTP 200 missing status field (keys: {keys})",
                    attempt + 1
                ));
                return Err(NetError::Other(format!(
                    "Unexpected Team Create response (missing status; keys: {keys})"
                )));
            };
            if !resp.is_waiting() {
                let reason = describe_matchmaker_status(
                    code,
                    resp.message.as_deref(),
                    status_data_info.as_deref(),
                );
                log_diag(format!("Matchmaker poll #{}: rejected -> {reason}", attempt + 1));
                return Err(NetError::Other(reason));
            }
            // Keep the same gameJoinAttemptId while a cold RCC server boots (commonly
            // 25-55 s). Only rotate once after 60 s if Roblox has still not assigned
            // a real jobId or queuePosition.
            if code == 0
                && !resp.has_allocated_job()
                && resp.queue_position.unwrap_or(0) <= 0
                && attempt_started.elapsed() >= std::time::Duration::from_secs(60)
                && attempt_rotations < 1
            {
                attempt_rotations += 1;
                attempt_id = new_attempt_id();
                body = TeamCreateRequest::new(place_id, attempt_id.clone()).to_json();
                attempt_started = std::time::Instant::now();
                log::warn!(
                    "team-create place {place_id} stuck at status=0 for 60s without jobId; rotating gameJoinAttemptId (retry {attempt_rotations})"
                );
                log_diag(format!(
                    "Matchmaker poll #{}: stuck at status=0 for 60s without jobId; rotated gameJoinAttemptId -> {} (rotation #{attempt_rotations})",
                    attempt + 1,
                    &attempt_id[..8.min(attempt_id.len())]
                ));
                last = format!("Retrying Team Create server request (attempt {})", attempt_rotations + 1);
            } else {
                last = describe_waiting_status(code, &resp);
            }
            progress(attempt + 1, &last);
            let delay = poll_delay_for(attempt, budget).min(total.saturating_sub(started.elapsed()));
            if sleep_cancellable(delay) {
                return Err(NetError::Other("Cancelled".into()));
            }
        }
        if !last.is_empty() {
            log::warn!("team-create place {place_id} timed out: {last}");
        }
        log_diag(format!(
            "Matchmaker timed out after {}ms (last={last:?})",
            started.elapsed().as_millis()
        ));
        Err(NetError::MatchmakerTimeout(String::new()))
    }
}

fn poll_delay_for(attempt: u32, budget: PollBudget) -> std::time::Duration {
    let ms = if attempt < 3 {
        budget.delay_ms.min(1000)
    } else if attempt < 15 {
        budget.delay_ms
    } else {
        budget.delay_ms.max(2000)
    };
    std::time::Duration::from_millis(ms)
}

fn is_sensitive_status_key(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    lower.contains("token")
        || lower.contains("ticket")
        || lower.contains("secret")
        || lower.contains("cookie")
        || lower.contains("auth")
        || lower.contains("password")
        || lower.contains("signature")
        || lower.contains("key")
}

fn summarize_status_data(val: &serde_json::Value) -> Option<String> {
    const MAX_LEN: usize = 120;
    let truncate = |s: String| -> String {
        if s.chars().count() <= MAX_LEN {
            s
        } else {
            let mut out: String = s.chars().take(MAX_LEN - 1).collect();
            out.push('…');
            out
        }
    };
    match val {
        serde_json::Value::Null => None,
        serde_json::Value::String(s) => {
            let t = s.trim();
            (!t.is_empty()).then(|| truncate(t.to_string()))
        }
        serde_json::Value::Bool(b) => Some(b.to_string()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        serde_json::Value::Array(arr) => {
            if arr.is_empty() {
                None
            } else {
                let items: Vec<String> = arr
                    .iter()
                    .filter_map(summarize_status_data)
                    .take(3)
                    .collect();
                (!items.is_empty()).then(|| truncate(items.join(", ")))
            }
        }
        serde_json::Value::Object(map) => {
            if map.is_empty() {
                return None;
            }
            for preferred in [
                "message",
                "Message",
                "creatorMessage",
                "CreatorMessage",
                "statusMessage",
                "StatusMessage",
                "reason",
                "Reason",
                "errorMessage",
                "ErrorMessage",
                "creatorStatus",
                "CreatorStatus",
            ] {
                if let Some(s) = map
                    .get(preferred)
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    return Some(truncate(s.to_string()));
                }
            }
            let mut pairs: Vec<String> = Vec::new();
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort_unstable();
            for k in keys {
                if is_sensitive_status_key(k) {
                    continue;
                }
                let Some(v) = map.get(k) else { continue };
                let formatted = match v {
                    serde_json::Value::Null => continue,
                    serde_json::Value::String(s) => {
                        let t = s.trim();
                        if t.is_empty() {
                            continue;
                        }
                        t.to_string()
                    }
                    serde_json::Value::Bool(b) => b.to_string(),
                    serde_json::Value::Number(n) => n.to_string(),
                    _ => continue,
                };
                pairs.push(format!("{k}={formatted}"));
                if pairs.len() >= 3 {
                    break;
                }
            }
            (!pairs.is_empty()).then(|| truncate(pairs.join(", ")))
        }
    }
}

fn describe_waiting_status(code: i64, resp: &GameJoinResponse) -> String {
    let detail = resp.status_data_summary();
    if let Some(m) = resp.message.as_deref().map(str::trim).filter(|m| !m.is_empty()) {
        return match detail {
            Some(d) if !m.contains(&d) => format!("{m} (status {code}: {d})"),
            _ => m.to_string(),
        };
    }
    let base: String = match (code, resp.queue_position) {
        (_, Some(q)) if q > 0 => format!("Queued for server (position {q})"),
        (22, _) => "Waiting in Roblox server queue".into(),
        (1, _) => "Roblox server is loading the place".into(),
        (0, _) if resp.has_allocated_job() => {
            "Roblox allocated a server; waiting for it to finish starting".into()
        }
        (0, _) if resp.has_authentication_ticket() => {
            "Roblox issued an auth ticket; waiting for server join info".into()
        }
        _ => "Waiting for Roblox to start the server".into(),
    };
    match detail {
        Some(d) => format!("{base} (status {code}: {d})"),
        None => base,
    }
}

fn retryable_http(status: u16) -> bool {
    matches!(status, 408 | 429 | 500..=599)
}

fn describe_matchmaker_status(
    status: i64,
    message: Option<&str>,
    status_data: Option<&str>,
) -> String {
    let reason = match status {
        2 => "Team Create server reported ready without join information",
        3 => "Team Create is disabled for this place",
        4 => "Roblox server error starting Team Create",
        5 => "Team Create session ended",
        6 => "Team Create server is full",
        10 => "Session disconnected before join",
        11 => "Access to this place is restricted",
        12 => "Account is not authorized to edit this place",
        18 => "Too many join requests; please wait a moment",
        _ => "Roblox rejected the Team Create request",
    };
    let msg = message.map(str::trim).filter(|m| !m.is_empty());
    let data = status_data.map(str::trim).filter(|d| !d.is_empty());
    match (msg, data) {
        (Some(m), Some(d)) if !m.contains(d) => format!("{reason} (status {status}: {m}; {d})"),
        (Some(m), _) => format!("{reason} (status {status}: {m})"),
        (None, Some(d)) => format!("{reason} (status {status}: {d})"),
        (None, None) => format!("{reason} (status {status})"),
    }
}

/// A strictly valid RFC 4122 v4 UUID for `gameJoinAttemptId`.
fn new_attempt_id() -> String {
    use std::collections::hash_map::RandomState;
    use std::hash::{BuildHasher, Hasher};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static COUNTER: AtomicU64 = AtomicU64::new(1);
    let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let pid = std::process::id() as u64;
    let stack_addr = (&seq as *const u64) as usize as u64;

    let mix = |salt: u64| -> u64 {
        let mut h = RandomState::new().build_hasher();
        h.write_u64(seq);
        h.write_u128(nanos);
        h.write_u64(pid);
        h.write_u64(stack_addr);
        h.write_u64(salt);
        let mut z = h.finish().wrapping_add(0x9e37_79b9_7f4a_7c15);
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    };

    let hi = mix(0x243f_6a88_85a3_08d3);
    let lo = mix(0x1319_8a2e_0370_7344);
    let mut bytes = [0u8; 16];
    bytes[..8].copy_from_slice(&hi.to_be_bytes());
    bytes[8..].copy_from_slice(&lo.to_be_bytes());
    // RFC 4122 §4.4: version 4 (0100) and variant 1 (10xx).
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;

    format!(
        "{:02x}{:02x}{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        bytes[0], bytes[1], bytes[2], bytes[3],
        bytes[4], bytes[5],
        bytes[6], bytes[7],
        bytes[8], bytes[9],
        bytes[10], bytes[11], bytes[12], bytes[13], bytes[14], bytes[15],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retries_temporary_failures_but_not_permission_denials() {
        for status in [408, 429, 500, 502, 503, 504] { assert!(retryable_http(status)); }
        for status in [200, 400, 401, 403, 404] { assert!(!retryable_http(status)); }
    }

    #[test]
    fn request_body_shape() {
        let r = TeamCreateRequest::new(100000000000004, "ABC-123");
        let v: serde_json::Value = serde_json::from_str(&r.to_json()).unwrap();
        assert_eq!(v["placeId"], 100000000000004u64);
        assert_eq!(v["gameJoinAttemptId"], "ABC-123");
        assert_eq!(v.as_object().unwrap().len(), 2);
    }

    #[test]
    fn team_create_headers_include_studio_place_and_universe_context() {
        let hdrs = team_create_headers(42, 9001, Some(123456));
        let find = |name: &str| hdrs.iter().find(|(k, _)| *k == name).map(|(_, v)| v.as_str());
        assert_eq!(find("robloxctx-authenticated-userid"), Some("42"));
        assert_eq!(find("User-Agent"), Some("RobloxStudio/WinInet"));
        assert_eq!(find("Accept"), Some("application/json"));
        assert_eq!(find("Roblox-Place-Id"), Some("123456"));
        assert_eq!(find("Roblox-Universe-Id"), Some("9001"));

        let collab_hdrs = team_create_headers(42, 9001, None);
        assert!(collab_hdrs.iter().all(|(k, _)| *k != "Roblox-Place-Id"));
        assert!(collab_hdrs.iter().any(|(k, v)| *k == "Roblox-Universe-Id" && v == "9001"));
    }

    #[test]
    fn can_collaborate_body() {
        let v: serde_json::Value =
            serde_json::from_str(&CanCollaborateRequest::to_json(10000000003)).unwrap();
        assert_eq!(v["universeId"], 10000000003u64);
    }

    #[test]
    fn response_ready_and_waiting() {
        let ready: GameJoinResponse = serde_json::from_str(
            r#"{"status":2,"joinScript":{"MachineAddress":"1.2.3.4","ServerPort":5}}"#,
        )
        .unwrap();
        assert!(ready.is_ready());
        let js = ready.parse_join_script().unwrap();
        assert_eq!(js.machine_address, "1.2.3.4");

        let ready_url: GameJoinResponse = serde_json::from_str(
            r#"{"status":2,"joinScriptUrl":"https://gamejoin.roblox.com/join-script"}"#,
        )
        .unwrap();
        assert!(ready_url.is_ready());
        assert!(!ready_url.is_waiting());

        // Ready even if status differs from 2 or is omitted, as long as a join payload is present.
        let ready_status_zero: GameJoinResponse = serde_json::from_str(
            r#"{"status":0,"joinScript":{"MachineAddress":"1.2.3.4","ServerPort":5}}"#,
        )
        .unwrap();
        assert!(ready_status_zero.is_ready());
        assert!(!ready_status_zero.is_waiting());

        let ready_no_status: GameJoinResponse = serde_json::from_str(
            r#"{"joinScriptUrl":"https://gamejoin.roblox.com/join-script"}"#,
        )
        .unwrap();
        assert!(ready_no_status.is_ready());

        // Empty payloads must not be treated as ready.
        let empty_script: GameJoinResponse =
            serde_json::from_str(r#"{"status":0,"joinScript":{},"joinScriptUrl":"  "}"#).unwrap();
        assert!(!empty_script.is_ready());
        assert!(empty_script.is_waiting());

        let ready_missing_payload: GameJoinResponse =
            serde_json::from_str(r#"{"status":2}"#).unwrap();
        assert!(!ready_missing_payload.is_ready());

        let waiting: GameJoinResponse = serde_json::from_str(r#"{"status":0}"#).unwrap();
        assert!(waiting.is_waiting() && !waiting.is_ready());
    }

    #[test]
    fn poll_budget_default_and_cadence() {
        let budget = PollBudget::default();
        assert_eq!(budget.attempts, 80);
        assert_eq!(budget.delay_ms, 1500);

        for attempt in 0..3 {
            assert_eq!(
                poll_delay_for(attempt, budget),
                std::time::Duration::from_millis(1000)
            );
        }
        for attempt in 3..15 {
            assert_eq!(
                poll_delay_for(attempt, budget),
                std::time::Duration::from_millis(1500)
            );
        }
        for attempt in [15, 20, 79] {
            assert_eq!(
                poll_delay_for(attempt, budget),
                std::time::Duration::from_millis(2000)
            );
        }
    }

    #[test]
    fn waiting_status_zero_with_job_id_and_status_data() {
        let allocated: GameJoinResponse =
            serde_json::from_str(r#"{"status":0,"jobId":"abc-job-123"}"#).unwrap();
        assert!(allocated.is_waiting());
        assert!(!allocated.is_ready());
        assert!(allocated.has_allocated_job());
        assert_eq!(allocated.job_id.as_deref(), Some("abc-job-123"));
        assert_eq!(
            describe_waiting_status(0, &allocated),
            "Roblox allocated a server; waiting for it to finish starting"
        );

        // Empty or all-zero GUID jobId must not count as an allocated server.
        let zero_job: GameJoinResponse = serde_json::from_str(
            r#"{"status":0,"jobId":"00000000-0000-0000-0000-000000000000"}"#,
        )
        .unwrap();
        assert!(!zero_job.has_allocated_job());
        assert_eq!(
            describe_waiting_status(0, &zero_job),
            "Waiting for Roblox to start the server"
        );

        let with_status_data: GameJoinResponse = serde_json::from_str(
            r#"{"status":0,"statusData":{"creatorStatus":"StartingInstance","authToken":"secret"}}"#,
        )
        .unwrap();
        assert_eq!(
            describe_waiting_status(0, &with_status_data),
            "Waiting for Roblox to start the server (status 0: StartingInstance)"
        );

        let with_ticket: GameJoinResponse = serde_json::from_str(
            r#"{"status":0,"authenticationTicket":"opaque-ticket-value"}"#,
        )
        .unwrap();
        let ticket_desc = describe_waiting_status(0, &with_ticket);
        assert!(ticket_desc.contains("auth ticket"));
        assert!(!ticket_desc.contains("opaque-ticket-value"));

        let cold: GameJoinResponse = serde_json::from_str(r#"{"status":0}"#).unwrap();
        assert_eq!(
            describe_waiting_status(0, &cold),
            "Waiting for Roblox to start the server"
        );

        let loading: GameJoinResponse = serde_json::from_str(r#"{"status":1}"#).unwrap();
        assert_eq!(
            describe_waiting_status(1, &loading),
            "Roblox server is loading the place"
        );

        let queued: GameJoinResponse =
            serde_json::from_str(r#"{"status":22,"queuePosition":4}"#).unwrap();
        assert_eq!(
            describe_waiting_status(22, &queued),
            "Queued for server (position 4)"
        );
    }

    #[test]
    fn describe_matchmaker_status_formats_known_and_unknown_codes() {
        assert_eq!(
            describe_matchmaker_status(3, None, None),
            "Team Create is disabled for this place (status 3)"
        );
        assert_eq!(
            describe_matchmaker_status(12, Some("Edit permission required"), None),
            "Account is not authorized to edit this place (status 12: Edit permission required)"
        );
        assert_eq!(
            describe_matchmaker_status(18, Some("   "), Some("retryAfter=5")),
            "Too many join requests; please wait a moment (status 18: retryAfter=5)"
        );
        assert_eq!(
            describe_matchmaker_status(2, None, None),
            "Team Create server reported ready without join information (status 2)"
        );
        assert_eq!(
            describe_matchmaker_status(99, None, None),
            "Roblox rejected the Team Create request (status 99)"
        );
    }

    #[test]
    fn non_object_join_script_values_are_not_treated_as_ready() {
        for raw in [
            r#"{"status":0,"joinScript":false}"#,
            r#"{"status":0,"joinScript":0}"#,
            r#"{"status":0,"joinScript":[]}"#,
            r#"{"status":0,"joinScript":null}"#,
            r#"{"status":0,"joinScript":"   "}"#,
        ] {
            let resp: GameJoinResponse = serde_json::from_str(raw).unwrap();
            assert!(!resp.is_ready(), "must not treat {raw} as ready");
            assert!(resp.is_waiting(), "must keep polling for {raw}");
        }
    }

    #[test]
    fn attempt_id_is_valid_unique_rfc4122_v4_uuid() {
        let mut seen = std::collections::HashSet::new();
        for _ in 0..100 {
            let id = new_attempt_id();
            let parts: Vec<&str> = id.split('-').collect();
            assert_eq!(parts.len(), 5);
            assert_eq!(parts[0].len(), 8);
            assert_eq!(parts[1].len(), 4);
            assert_eq!(parts[2].len(), 4);
            assert_eq!(parts[3].len(), 4);
            assert_eq!(parts[4].len(), 12);
            assert!(parts.iter().all(|p| p.chars().all(|c| c.is_ascii_hexdigit())));
            // RFC 4122 v4: version nibble is '4', variant nibble is '8', '9', 'a', or 'b'.
            assert!(parts[2].starts_with('4'), "expected v4 UUID, got {id}");
            assert!(
                matches!(parts[3].chars().next(), Some('8' | '9' | 'a' | 'b')),
                "expected RFC 4122 variant, got {id}"
            );
            assert!(seen.insert(id), "duplicate UUID generated in rapid succession");
        }
    }
}
