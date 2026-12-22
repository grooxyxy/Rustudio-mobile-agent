use std::io;
use std::net::TcpStream;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use super::settings::normalize_relay_url;

const RELAY_REREGISTER_INTERVAL: Duration = Duration::from_secs(30 * 60);
const RELAY_TIMEOUT: Duration = Duration::from_secs(10);
const RELAY_DELETE_TIMEOUT: Duration = Duration::from_secs(5);
const RELAY_BACKOFF_SECS: [u64; 4] = [5, 10, 30, 60];
const HEALTH_PROBE_INTERVAL: Duration = Duration::from_secs(45);
const HEALTH_PROBE_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_CONSECUTIVE_CONNECT_FAILURES: usize = 3;
const MAX_CONSECUTIVE_PROBE_FAILURES: usize = 2;

#[derive(Clone, Debug, Default)]
pub struct TunnelState {
    pub running: bool,
    pub connecting: bool,
    pub public_url: Option<String>,
    pub error: Option<String>,
    pub permanent_url: Option<String>,
    pub relay_registered: bool,
    pub relay_error: Option<String>,
}

#[derive(Clone, Debug)]
struct RelayConfig {
    relay_url: String,
    connect_code: String,
    bearer_token: String,
}

impl RelayConfig {
    fn permanent_url(&self) -> String {
        let base = normalize_relay_url(&self.relay_url);
        format!("{}/api/mcp/{}", base.trim_end_matches('/'), self.connect_code)
    }

    fn register_endpoint(&self) -> String {
        let base = normalize_relay_url(&self.relay_url);
        format!("{}/api/register", base.trim_end_matches('/'))
    }
}

pub struct PublicTunnel {
    stop: Arc<AtomicBool>,
    unregistered: Arc<AtomicBool>,
    reregister_now: Arc<AtomicBool>,
    state: Arc<Mutex<TunnelState>>,
    relay: Arc<Mutex<RelayConfig>>,
    local_port: u16,
}

impl PublicTunnel {
    pub fn start(
        local_port: u16,
        relay_url: String,
        connect_code: String,
        bearer_token: String,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let unregistered = Arc::new(AtomicBool::new(false));
        let reregister_now = Arc::new(AtomicBool::new(false));
        let cfg = RelayConfig {
            relay_url: normalize_relay_url(&relay_url),
            connect_code,
            bearer_token,
        };
        let permanent_url = Some(cfg.permanent_url());
        let state = Arc::new(Mutex::new(TunnelState {
            running: true,
            connecting: true,
            public_url: None,
            error: None,
            permanent_url,
            relay_registered: false,
            relay_error: None,
        }));
        let relay = Arc::new(Mutex::new(cfg));

        let stop_bg = stop.clone();
        let rereg_bg = reregister_now.clone();
        let state_bg = state.clone();
        let relay_bg = relay.clone();
        thread::Builder::new()
            .name("mcp-public-tunnel".into())
            .spawn(move || run_tunnel(local_port, stop_bg, rereg_bg, state_bg, relay_bg))
            .ok();

        Self {
            stop,
            unregistered,
            reregister_now,
            state,
            relay,
            local_port,
        }
    }

    pub fn local_port(&self) -> u16 {
        self.local_port
    }

    pub fn snapshot(&self) -> TunnelState {
        self.state.lock().map(|g| g.clone()).unwrap_or_default()
    }

    pub fn update_relay(&self, relay_url: String, connect_code: String, bearer_token: String) {
        let new_cfg = RelayConfig {
            relay_url: normalize_relay_url(&relay_url),
            connect_code,
            bearer_token,
        };
        let old_cfg = if let Ok(mut guard) = self.relay.lock() {
            let prev = guard.clone();
            *guard = new_cfg.clone();
            Some(prev)
        } else {
            None
        };

        let was_registered = if let Ok(mut g) = self.state.lock() {
            let prev_reg = g.relay_registered;
            g.permanent_url = Some(new_cfg.permanent_url());
            g.relay_registered = false;
            g.relay_error = None;
            prev_reg
        } else {
            false
        };

        if was_registered {
            if let Some(old) = old_cfg {
                if old.connect_code != new_cfg.connect_code || old.relay_url != new_cfg.relay_url {
                    spawn_unregister(old);
                }
            }
        }

        self.reregister_now.store(true, Ordering::Relaxed);
    }

    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        let was_registered = if let Ok(mut g) = self.state.lock() {
            let prev = g.relay_registered;
            g.running = false;
            g.connecting = false;
            g.relay_registered = false;
            prev
        } else {
            false
        };
        if !self.unregistered.swap(true, Ordering::Relaxed) && was_registered {
            if let Ok(cfg) = self.relay.lock() {
                spawn_unregister(cfg.clone());
            }
        }
    }
}

impl Drop for PublicTunnel {
    fn drop(&mut self) {
        self.stop();
    }
}

fn enable_tcp_keepalive(stream: &TcpStream) {
    #[cfg(unix)]
    {
        use std::os::unix::io::AsRawFd;
        let fd = stream.as_raw_fd();
        let one: libc::c_int = 1;
        unsafe {
            libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                libc::SO_KEEPALIVE,
                (&one as *const libc::c_int).cast(),
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            );
            #[cfg(any(target_os = "linux", target_os = "android"))]
            {
                let idle: libc::c_int = 20;
                let intvl: libc::c_int = 10;
                let cnt: libc::c_int = 3;
                libc::setsockopt(
                    fd,
                    libc::IPPROTO_TCP,
                    libc::TCP_KEEPIDLE,
                    (&idle as *const libc::c_int).cast(),
                    std::mem::size_of::<libc::c_int>() as libc::socklen_t,
                );
                libc::setsockopt(
                    fd,
                    libc::IPPROTO_TCP,
                    libc::TCP_KEEPINTVL,
                    (&intvl as *const libc::c_int).cast(),
                    std::mem::size_of::<libc::c_int>() as libc::socklen_t,
                );
                libc::setsockopt(
                    fd,
                    libc::IPPROTO_TCP,
                    libc::TCP_KEEPCNT,
                    (&cnt as *const libc::c_int).cast(),
                    std::mem::size_of::<libc::c_int>() as libc::socklen_t,
                );
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = stream;
    }
}

fn probe_tunnel_health(base_url: &str) -> bool {
    let url = format!("{}/mcp", base_url.trim_end_matches('/'));
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(HEALTH_PROBE_TIMEOUT))
        .http_status_as_error(false)
        .build()
        .into();
    match agent
        .get(&url)
        .header("bypass-tunnel-reminder", "true")
        .call()
    {
        Ok(resp) => {
            let status = resp.status().as_u16();
            !matches!(status, 502 | 503 | 504)
        }
        Err(_) => false,
    }
}

fn run_tunnel(
    local_port: u16,
    stop: Arc<AtomicBool>,
    reregister_now: Arc<AtomicBool>,
    state: Arc<Mutex<TunnelState>>,
    relay: Arc<Mutex<RelayConfig>>,
) {
    let current_mcp_url = Arc::new(Mutex::new(String::new()));
    let stop_relay = stop.clone();
    let rereg_relay = reregister_now.clone();
    let state_relay = state.clone();
    let relay_cfg = relay.clone();
    let url_relay = current_mcp_url.clone();
    let relay_handle = thread::Builder::new()
        .name("mcp-relay-keeper".into())
        .spawn(move || {
            run_relay_keeper(&url_relay, &stop_relay, &rereg_relay, &state_relay, &relay_cfg)
        })
        .ok();

    let mut reg_backoff_idx = 0usize;

    while !stop.load(Ordering::Relaxed) {
        if let Ok(mut g) = state.lock() {
            g.connecting = true;
        }
        let (host, remote_port, url, max_conn) = match register_tunnel() {
            Ok(v) => {
                reg_backoff_idx = 0;
                v
            }
            Err(e) => {
                if let Ok(mut g) = state.lock() {
                    g.connecting = false;
                    g.error = Some(e);
                }
                let wait = Duration::from_secs(RELAY_BACKOFF_SECS[reg_backoff_idx.min(RELAY_BACKOFF_SECS.len() - 1)]);
                reg_backoff_idx = (reg_backoff_idx + 1).min(RELAY_BACKOFF_SECS.len() - 1);
                let deadline = Instant::now() + wait;
                while !stop.load(Ordering::Relaxed) && Instant::now() < deadline {
                    thread::sleep(Duration::from_millis(250));
                }
                continue;
            }
        };

        let mcp_url = format!("{}/mcp", url.trim_end_matches('/'));
        if let Ok(mut u) = current_mcp_url.lock() {
            *u = mcp_url.clone();
        }
        let perm_url = relay.lock().ok().map(|c| c.permanent_url());
        if let Ok(mut g) = state.lock() {
            g.connecting = false;
            g.public_url = Some(mcp_url.clone());
            g.permanent_url = perm_url;
            g.error = None;
        }
        reregister_now.store(true, Ordering::Release);

        let gen_stop = Arc::new(AtomicBool::new(false));
        let consecutive_failures = Arc::new(AtomicUsize::new(0));
        let pool_size = max_conn.clamp(1, 6);
        let mut workers = Vec::with_capacity(pool_size);
        for _ in 0..pool_size {
            let stop_w = stop.clone();
            let gen_stop_w = gen_stop.clone();
            let fail_w = consecutive_failures.clone();
            let host_w = host.clone();
            workers.push(thread::spawn(move || {
                while !stop_w.load(Ordering::Relaxed) && !gen_stop_w.load(Ordering::Relaxed) {
                    match TcpStream::connect((host_w.as_str(), remote_port)) {
                        Ok(remote) => {
                            fail_w.store(0, Ordering::Relaxed);
                            let _ = remote.set_nodelay(true);
                            enable_tcp_keepalive(&remote);
                            if bridge_once(remote, local_port, &stop_w, &gen_stop_w).is_err() {
                                thread::sleep(Duration::from_millis(250));
                            }
                        }
                        Err(_) => {
                            let fails = fail_w.fetch_add(1, Ordering::Relaxed) + 1;
                            if fails >= MAX_CONSECUTIVE_CONNECT_FAILURES {
                                gen_stop_w.store(true, Ordering::Relaxed);
                                break;
                            }
                            thread::sleep(Duration::from_millis(600));
                        }
                    }
                }
            }));
        }

        let mut last_probe = Instant::now();
        let mut probe_failures = 0usize;
        while !stop.load(Ordering::Relaxed) && !gen_stop.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(500));
            if stop.load(Ordering::Relaxed) || gen_stop.load(Ordering::Relaxed) {
                break;
            }
            if last_probe.elapsed() >= HEALTH_PROBE_INTERVAL {
                last_probe = Instant::now();
                if probe_tunnel_health(&url) {
                    probe_failures = 0;
                } else {
                    probe_failures += 1;
                    if probe_failures >= MAX_CONSECUTIVE_PROBE_FAILURES {
                        gen_stop.store(true, Ordering::Relaxed);
                        break;
                    }
                }
            }
        }

        gen_stop.store(true, Ordering::Relaxed);
        for w in workers {
            let _ = w.join();
        }
    }

    if let Some(h) = relay_handle {
        let _ = h.join();
    }
}

fn run_relay_keeper(
    current_mcp_url: &Mutex<String>,
    stop: &AtomicBool,
    reregister_now: &AtomicBool,
    state: &Mutex<TunnelState>,
    relay: &Mutex<RelayConfig>,
) {
    let mut last_success: Option<Instant> = None;
    let mut next_retry: Option<Instant> = None;
    let mut backoff_idx = 0usize;
    while !stop.load(Ordering::Relaxed) {
        let forced = reregister_now.swap(false, Ordering::AcqRel);
        let due_refresh = last_success.is_some_and(|t| t.elapsed() >= RELAY_REREGISTER_INTERVAL);
        let due_retry = next_retry.is_some_and(|t| Instant::now() >= t);
        if forced || due_refresh || due_retry {
            let mcp_url = match current_mcp_url.lock() {
                Ok(g) => g.clone(),
                Err(_) => break,
            };
            if mcp_url.is_empty() {
                thread::sleep(Duration::from_millis(250));
                continue;
            }
            let cfg = match relay.lock() {
                Ok(g) => g.clone(),
                Err(_) => break,
            };
            let res = register_with_relay(&cfg, &mcp_url);
            if !stop.load(Ordering::Relaxed) {
                if let Ok(mut g) = state.lock() {
                    g.permanent_url = Some(cfg.permanent_url());
                    match &res {
                        Ok(()) => {
                            g.relay_registered = true;
                            g.relay_error = None;
                        }
                        Err(e) => {
                            g.relay_registered = false;
                            g.relay_error = Some(e.clone());
                        }
                    }
                }
            }
            match res {
                Ok(()) => {
                    last_success = Some(Instant::now());
                    next_retry = None;
                    backoff_idx = 0;
                }
                Err(err_msg) => {
                    let delay = if err_msg.contains("quota") || err_msg.contains("max requests limit") {
                        Duration::from_secs(300)
                    } else {
                        Duration::from_secs(
                            RELAY_BACKOFF_SECS[backoff_idx.min(RELAY_BACKOFF_SECS.len() - 1)],
                        )
                    };
                    backoff_idx = (backoff_idx + 1).min(RELAY_BACKOFF_SECS.len() - 1);
                    next_retry = Some(Instant::now() + delay);
                }
            }
        }
        thread::sleep(Duration::from_millis(250));
    }
}

fn register_with_relay(cfg: &RelayConfig, mcp_url: &str) -> Result<(), String> {
    if cfg.connect_code.is_empty() {
        return Err("Connect code is empty".into());
    }
    let endpoint = cfg.register_endpoint();
    let payload = serde_json::json!({
        "key": cfg.connect_code,
        "tunnelUrl": mcp_url,
        "token": cfg.bearer_token,
    });
    let body = serde_json::to_string(&payload).map_err(|e| format!("JSON encode error: {e}"))?;
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(RELAY_TIMEOUT))
        .http_status_as_error(false)
        .build()
        .into();
    let mut resp = agent
        .post(&endpoint)
        .header("Content-Type", "application/json")
        .send(body)
        .map_err(|e| format!("Relay unreachable ({endpoint}): {e}"))?;
    let status = resp.status().as_u16();
    if (200..300).contains(&status) {
        Ok(())
    } else {
        let detail = resp
            .body_mut()
            .read_to_string()
            .ok()
            .and_then(|s| {
                serde_json::from_str::<serde_json::Value>(&s)
                    .ok()
                    .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_string))
                    .or_else(|| (!s.trim().is_empty()).then_some(s))
            })
            .unwrap_or_default();
        let compact = detail.split_whitespace().collect::<Vec<_>>().join(" ");
        if status == 402
            || compact.contains("DEPLOYMENT_DISABLED")
            || compact.contains("max requests limit exceeded")
        {
            Err(
                "Cloud relay temporarily unavailable (host quota reached). Use the Direct Tunnel URL below or set a custom Relay URL in Settings."
                    .to_string(),
            )
        } else if !compact.is_empty() {
            let short: String = compact.chars().take(160).collect();
            Err(format!("Relay HTTP {status} ({endpoint}): {short}"))
        } else {
            Err(format!("Relay returned HTTP {status} ({endpoint})"))
        }
    }
}

fn spawn_unregister(cfg: RelayConfig) {
    if cfg.connect_code.is_empty() {
        return;
    }
    thread::Builder::new()
        .name("mcp-relay-unregister".into())
        .spawn(move || {
            let endpoint = format!("{}?key={}", cfg.register_endpoint(), cfg.connect_code);
            let body = serde_json::json!({ "key": cfg.connect_code }).to_string();
            let agent: ureq::Agent = ureq::Agent::config_builder()
                .timeout_global(Some(RELAY_DELETE_TIMEOUT))
                .http_status_as_error(false)
                .build()
                .into();
            if let Ok(req) = ureq::http::Request::builder()
                .method("DELETE")
                .uri(&endpoint)
                .header("Content-Type", "application/json")
                .body(body)
            {
                let _ = agent.run(req);
            }
        })
        .ok();
}

fn register_tunnel() -> Result<(String, u16, String, usize), String> {
    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(12)))
        .http_status_as_error(false)
        .build()
        .into();
    let mut last_err = String::new();
    for (host, endpoint) in [
        ("localtunnel.me", "https://localtunnel.me/?new"),
        ("loca.lt", "https://loca.lt/?new"),
    ] {
        match agent.get(endpoint).call() {
            Ok(mut resp) => {
                let status = resp.status().as_u16();
                if !(200..300).contains(&status) {
                    last_err = format!("{endpoint}: HTTP {status}");
                    continue;
                }
                let body: serde_json::Value = match resp.body_mut().read_json() {
                    Ok(v) => v,
                    Err(e) => {
                        last_err = format!("{endpoint}: invalid JSON ({e})");
                        continue;
                    }
                };
                let url = body
                    .get("url")
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| "Tunnel response missing url".to_string())?
                    .to_string();
                let port = body
                    .get("port")
                    .and_then(|v| v.as_u64())
                    .and_then(|p| u16::try_from(p).ok())
                    .ok_or_else(|| "Tunnel response missing port".to_string())?;
                let max_conn = body
                    .get("max_conn_count")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(4) as usize;
                return Ok((host.to_string(), port, url, max_conn));
            }
            Err(e) => {
                last_err = format!("{endpoint}: {e}");
            }
        }
    }
    Err(format!("Could not open public tunnel ({last_err})"))
}

fn bridge_once(
    mut remote: TcpStream,
    local_port: u16,
    stop: &Arc<AtomicBool>,
    gen_stop: &Arc<AtomicBool>,
) -> io::Result<()> {
    use std::io::{Read, Write};
    let _ = remote.set_read_timeout(Some(Duration::from_millis(500)));
    let mut first = [0u8; 4096];
    let first_n = loop {
        if stop.load(Ordering::Relaxed) || gen_stop.load(Ordering::Relaxed) {
            return Ok(());
        }
        match remote.read(&mut first) {
            Ok(0) => return Ok(()),
            Ok(n) => break n,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock || e.kind() == io::ErrorKind::TimedOut => continue,
            Err(e) => return Err(e),
        }
    };
    let _ = remote.set_read_timeout(Some(Duration::from_secs(1)));
    let mut local = TcpStream::connect(("127.0.0.1", local_port))?;
    let _ = local.set_nodelay(true);
    let _ = local.set_read_timeout(Some(Duration::from_secs(1)));
    local.write_all(&first[..first_n])?;
    let mut r_in = remote.try_clone()?;
    let mut l_out = local.try_clone()?;
    let mut l_in = local;
    let mut r_out = remote;
    let done = Arc::new(AtomicBool::new(false));
    let done_t = done.clone();
    let stop_t = stop.clone();
    let gen_t = gen_stop.clone();
    let t = thread::spawn(move || {
        copy_interruptible(&mut r_in, &mut l_out, &stop_t, &gen_t, &done_t);
        done_t.store(true, Ordering::Relaxed);
        let _ = l_out.shutdown(std::net::Shutdown::Write);
    });
    copy_interruptible(&mut l_in, &mut r_out, stop, gen_stop, &done);
    done.store(true, Ordering::Relaxed);
    let _ = r_out.shutdown(std::net::Shutdown::Write);
    let _ = t.join();
    Ok(())
}

fn copy_interruptible(
    reader: &mut TcpStream,
    writer: &mut TcpStream,
    stop: &AtomicBool,
    gen_stop: &AtomicBool,
    peer_done: &AtomicBool,
) {
    use std::io::{Read, Write};
    let mut buf = [0u8; 8192];
    loop {
        if stop.load(Ordering::Relaxed)
            || gen_stop.load(Ordering::Relaxed)
            || peer_done.load(Ordering::Relaxed)
        {
            break;
        }
        match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                if writer.write_all(&buf[..n]).is_err() {
                    break;
                }
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock || e.kind() == io::ErrorKind::TimedOut => {
                continue;
            }
            Err(_) => break,
        }
    }
}
