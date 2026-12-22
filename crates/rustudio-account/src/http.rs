//! The HTTP agents rustudio makes, built one way: ureq with a resolver
//! that puts a host's IPv4 addresses before its IPv6 ones, plus mobile-safe
//! connection pool defaults and bounded transient retry helpers.
//!
//! ureq tries a host's addresses one after the other, each with a share of
//! the connect timeout (none set: the kernel's, about two minutes). A
//! resolver lists IPv6 first, and a network whose IPv6 is advertised but
//! doesn't route — some phones' Wi-Fi and mobile networks — makes every
//! new connection wait that share out before IPv4 is tried: an app that
//! "works, but is very slow". With IPv4 first such a network costs nothing;
//! an IPv6-only network (its DNS64 giving no A records) is served by the
//! IPv6 addresses that remain. (`ureq::unversioned` is ureq's "may change
//! in a minor release" API; Cargo.lock pins the version.)

use std::io;
use std::time::{Duration, Instant};

use ureq::config::Config;
use ureq::unversioned::resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver};
use ureq::unversioned::transport::{DefaultConnector, NextTimeout};
use ureq::Agent;

/// Default TCP/TLS connect timeout.
///
/// Android cellular/Wi-Fi handshakes and CGNAT path switches can take longer
/// than desktop links, so Android gets a slightly wider connect budget.
#[cfg(target_os = "android")]
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
#[cfg(not(target_os = "android"))]
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Default per-host idle keep-alive pool limit.
///
/// On Android, mobile CGNAT gateways and Wi-Fi/cellular handovers silently
/// half-close idle pooled sockets, causing `Peer disconnected` / `UnexpectedEof`
/// on the next request. Disabling idle pooling on Android avoids reusing dead
/// sockets while keeping connection reuse on desktop.
#[cfg(target_os = "android")]
pub const MAX_IDLE_CONNECTIONS_PER_HOST: usize = 0;
#[cfg(not(target_os = "android"))]
pub const MAX_IDLE_CONNECTIONS_PER_HOST: usize = 8;

/// Default total idle keep-alive pool limit across all hosts.
#[cfg(target_os = "android")]
pub const MAX_IDLE_CONNECTIONS: usize = 0;
#[cfg(not(target_os = "android"))]
pub const MAX_IDLE_CONNECTIONS: usize = 24;

/// Maximum total attempts for bounded automatic retry on transient failures
/// (1 initial attempt + 2 retries).
pub const MAX_ATTEMPTS: usize = 3;

/// Short backoff delays between retries: 350ms after attempt 1, 900ms after attempt 2.
pub const RETRY_BACKOFFS: [Duration; 2] = [
    Duration::from_millis(350),
    Duration::from_millis(900),
];

/// Returns the backoff delay for a given zero-based retry index.
pub fn retry_backoff(retry_index: usize) -> Duration {
    RETRY_BACKOFFS
        .get(retry_index)
        .copied()
        .unwrap_or(*RETRY_BACKOFFS.last().unwrap())
}

/// Returns `true` for HTTP methods that are safe to retry automatically on
/// transient transport or server failures.
pub fn is_idempotent_method(method: &str) -> bool {
    matches!(
        method.to_ascii_uppercase().as_str(),
        "GET" | "HEAD" | "OPTIONS" | "TRACE"
    )
}

/// Returns `true` for transient HTTP status codes that warrant a bounded retry:
/// `408 Request Timeout`, `429 Too Many Requests`, and `5xx` server errors.
///
/// Auth and client errors (`401`, `403`, `404`, etc.) return `false`.
pub fn is_transient_status(status: u16) -> bool {
    matches!(status, 408 | 429 | 500..=599)
}

/// Returns `true` when an `io::Error` indicates a transient network/socket drop
/// (such as `Peer disconnected` / `UnexpectedEof`, `ConnectionReset`, or timeouts).
pub fn is_transient_io_error(err: &io::Error) -> bool {
    if matches!(
        err.kind(),
        io::ErrorKind::UnexpectedEof
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::BrokenPipe
            | io::ErrorKind::TimedOut
            | io::ErrorKind::Interrupted
            | io::ErrorKind::WouldBlock
            | io::ErrorKind::NotConnected
            | io::ErrorKind::ConnectionRefused
    ) {
        return true;
    }
    err.to_string()
        .to_ascii_lowercase()
        .contains("peer disconnected")
}

/// Returns `true` when a `ureq::Error` is clearly a stale/dropped socket error
/// (`UnexpectedEof` / `Peer disconnected`, `ConnectionReset`, `ConnectionAborted`,
/// or `BrokenPipe`) where a non-idempotent request can safely reconnect once.
pub fn is_stale_socket_disconnect(err: &ureq::Error) -> bool {
    match err {
        ureq::Error::Io(io_err) => {
            matches!(
                io_err.kind(),
                io::ErrorKind::UnexpectedEof
                    | io::ErrorKind::ConnectionReset
                    | io::ErrorKind::ConnectionAborted
                    | io::ErrorKind::BrokenPipe
            ) || io_err
                .to_string()
                .to_ascii_lowercase()
                .contains("peer disconnected")
        }
        _ => false,
    }
}

/// Returns `true` when a `ureq::Error` represents a transient transport, DNS,
/// TLS hiccup, timeout, or transient HTTP status error (`408`, `429`, `5xx`).
pub fn is_transient_ureq_error(err: &ureq::Error) -> bool {
    match err {
        ureq::Error::Io(_)
        | ureq::Error::Timeout(_)
        | ureq::Error::ConnectionFailed
        | ureq::Error::HostNotFound
        | ureq::Error::Tls(_)
        | ureq::Error::BodyStalled => true,
        ureq::Error::StatusCode(code) => is_transient_status(*code),
        ureq::Error::Decompress(_, io_err) => is_transient_io_error(io_err),
        ureq::Error::Rustls(tls_err) => {
            let msg = tls_err.to_string().to_ascii_lowercase();
            // Do not retry permanent certificate validation failures.
            !msg.contains("invalid peer certificate") && !msg.contains("certificate")
        }
        _ => false,
    }
}

/// Executes an idempotent HTTP operation with up to [`MAX_ATTEMPTS`] attempts
/// and short exponential-style backoff (`350ms`, `900ms`).
///
/// Retries when `op` returns a transient `ureq::Error` or when `status_of`
/// reports a transient HTTP status (`408`, `429`, `5xx`). Immediately returns
/// on non-transient statuses (`2xx`, `3xx`, `401`, `403`, `404`, etc.) or
/// non-transient errors.
pub fn retry_idempotent<T, F, P>(
    deadline: Option<Instant>,
    op: F,
    status_of: P,
) -> Result<T, ureq::Error>
where
    F: FnMut(usize) -> Result<T, ureq::Error>,
    P: FnMut(&T) -> Option<u16>,
{
    retry_idempotent_with_sleep(MAX_ATTEMPTS, deadline, op, status_of, std::thread::sleep)
}

/// Testable core of [`retry_idempotent`] with an injectable sleep function.
pub fn retry_idempotent_with_sleep<T, F, P, S>(
    max_attempts: usize,
    deadline: Option<Instant>,
    mut op: F,
    mut status_of: P,
    mut sleep: S,
) -> Result<T, ureq::Error>
where
    F: FnMut(usize) -> Result<T, ureq::Error>,
    P: FnMut(&T) -> Option<u16>,
    S: FnMut(Duration),
{
    let attempts = max_attempts.max(1);
    for attempt in 0..attempts {
        match op(attempt) {
            Ok(value) => {
                let retryable = attempt + 1 < attempts
                    && status_of(&value).is_some_and(is_transient_status);
                if !retryable {
                    return Ok(value);
                }
                if !sleep_before_retry(attempt, deadline, &mut sleep) {
                    return Ok(value);
                }
            }
            Err(err) => {
                let retryable = attempt + 1 < attempts && is_transient_ureq_error(&err);
                if !retryable {
                    return Err(err);
                }
                if !sleep_before_retry(attempt, deadline, &mut sleep) {
                    return Err(err);
                }
            }
        }
    }
    unreachable!("retry loop always returns on the final attempt")
}

/// Executes a non-idempotent HTTP operation, retrying at most once ONLY if it
/// fails with a clear stale-socket disconnect ([`is_stale_socket_disconnect`]).
pub fn retry_stale_socket<T, F>(deadline: Option<Instant>, op: F) -> Result<T, ureq::Error>
where
    F: FnMut(usize) -> Result<T, ureq::Error>,
{
    retry_stale_socket_with_sleep(2, deadline, op, std::thread::sleep)
}

/// Testable core of [`retry_stale_socket`] with an injectable sleep function.
pub fn retry_stale_socket_with_sleep<T, F, S>(
    max_attempts: usize,
    deadline: Option<Instant>,
    mut op: F,
    mut sleep: S,
) -> Result<T, ureq::Error>
where
    F: FnMut(usize) -> Result<T, ureq::Error>,
    S: FnMut(Duration),
{
    let attempts = max_attempts.max(1);
    for attempt in 0..attempts {
        match op(attempt) {
            Ok(value) => return Ok(value),
            Err(err) => {
                let retryable = attempt + 1 < attempts && is_stale_socket_disconnect(&err);
                if !retryable {
                    return Err(err);
                }
                if !sleep_before_retry(attempt, deadline, &mut sleep) {
                    return Err(err);
                }
            }
        }
    }
    unreachable!("retry loop always returns on the final attempt")
}

fn sleep_before_retry<S: FnMut(Duration)>(
    attempt: usize,
    deadline: Option<Instant>,
    sleep: &mut S,
) -> bool {
    let mut delay = retry_backoff(attempt);
    if let Some(deadline) = deadline {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return false;
        }
        delay = delay.min(remaining);
    }
    sleep(delay);
    true
}

#[derive(Debug, Default)]
struct V4First(DefaultResolver);

impl Resolver for V4First {
    fn resolve(&self, uri: &ureq::http::Uri, config: &Config, timeout: NextTimeout) -> Result<ResolvedSocketAddrs, ureq::Error> {
        let mut addrs = self.0.resolve(uri, config, timeout)?;
        // (stable: each family keeps the resolver's order)
        addrs.sort_by_key(|a| a.is_ipv6());
        Ok(addrs)
    }
}

/// An agent for `config` (`ureq::Agent::config_builder()…build()`), with
/// the resolver above. In place of `Agent::from(config)`.
pub fn agent(config: Config) -> Agent {
    Agent::with_parts(config, DefaultConnector::default(), V4First::default())
}

/// One line on how `url`'s host is reached, phase by phase — DNS, a TCP
/// connect to its first IPv4 and its first IPv6 address (5 s each), then
/// an HTTPS GET with the agent above — with the time each took. For the
/// log of a device where the network "works, but slowly": it tells a slow
/// DNS from an address family that doesn't route from a slow server.
/// Takes up to ~40 s; call it on a thread of its own.
pub fn probe(url: &str) -> Result<String, String> {
    use std::fmt::Write as _;
    use std::net::{TcpStream, ToSocketAddrs};

    let uri: ureq::http::Uri = url.parse().map_err(|e| format!("{url}: {e}"))?;
    let host = uri.host().ok_or_else(|| format!("{url}: no host"))?.to_string();
    let port = uri.port_u16().unwrap_or(443);
    let mut out = format!("{host}:");

    let t = Instant::now();
    let addrs: Vec<_> = match (host.as_str(), port).to_socket_addrs() {
        Ok(a) => a.collect(),
        Err(e) => return Err(format!("{host}: DNS failed after {} ms: {e}", t.elapsed().as_millis())),
    };
    let v4 = addrs.iter().find(|a| a.is_ipv4()).copied();
    let v6 = addrs.iter().find(|a| a.is_ipv6()).copied();
    let _ = write!(
        out,
        " DNS {} ms ({} IPv4, {} IPv6{})",
        t.elapsed().as_millis(),
        addrs.iter().filter(|a| a.is_ipv4()).count(),
        addrs.iter().filter(|a| a.is_ipv6()).count(),
        if addrs.first().map_or(false, |a| a.is_ipv6()) { ", IPv6 listed first" } else { "" }
    );

    for (name, addr) in [("IPv4", v4), ("IPv6", v6)] {
        let Some(addr) = addr else { continue };
        let t = Instant::now();
        match TcpStream::connect_timeout(&addr, Duration::from_secs(5)) {
            Ok(_) => { let _ = write!(out, "; {name} TCP connect {} ms", t.elapsed().as_millis()); }
            Err(e) => { let _ = write!(out, "; {name} TCP connect FAILED after {} ms ({e})", t.elapsed().as_millis()); }
        }
    }

    let config = Agent::config_builder()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(30)))
        .timeout_resolve(Some(Duration::from_secs(15)))
        .timeout_connect(Some(CONNECT_TIMEOUT))
        .max_idle_connections_per_host(MAX_IDLE_CONNECTIONS_PER_HOST)
        .max_idle_connections(MAX_IDLE_CONNECTIONS)
        .user_agent(concat!("rustudio/", env!("CARGO_PKG_VERSION")))
        .build();
    let t = Instant::now();
    match agent(config).get(url).call() {
        Ok(mut r) => {
            let headers_ms = t.elapsed().as_millis();
            let status = r.status().as_u16();
            let bytes = r.body_mut().read_to_vec().map(|v| v.len()).unwrap_or(0);
            let _ = write!(out, "; HTTPS GET {status}: headers in {headers_ms} ms, {bytes} bytes in {} ms", t.elapsed().as_millis());
            Ok(out)
        }
        Err(e) => Err(format!("{out}; HTTPS GET FAILED after {} ms: {e}", t.elapsed().as_millis())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v4_before_v6() {
        // A name every resolver answers with both families, in its own
        // order; localhost's are "::1" and "127.0.0.1".
        let r = V4First::default();
        let config = Agent::config_builder().build();
        let uri: ureq::http::Uri = "http://localhost:80".parse().unwrap();
        let addrs = r.resolve(&uri, &config, NextTimeout::default()).unwrap();
        let first_v6 = addrs.iter().position(|a| a.is_ipv6());
        let last_v4 = addrs.iter().rposition(|a| a.is_ipv4());
        if let (Some(v6), Some(v4)) = (first_v6, last_v4) {
            assert!(v4 < v6, "{addrs:?}");
        }
    }

    #[test]
    fn transient_status_classification() {
        for status in [408, 429, 500, 502, 503, 504, 599] {
            assert!(is_transient_status(status), "expected {status} to be transient");
        }
        for status in [200, 204, 301, 302, 400, 401, 403, 404, 405, 422] {
            assert!(!is_transient_status(status), "expected {status} not to be transient");
        }
    }

    #[test]
    fn transient_error_classification() {
        let peer_disconnected = ureq::Error::Io(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "Peer disconnected",
        ));
        let conn_reset = ureq::Error::Io(io::Error::new(
            io::ErrorKind::ConnectionReset,
            "connection reset by peer",
        ));
        let broken_pipe = ureq::Error::Io(io::Error::new(
            io::ErrorKind::BrokenPipe,
            "broken pipe",
        ));

        assert!(is_transient_ureq_error(&peer_disconnected));
        assert!(is_transient_ureq_error(&conn_reset));
        assert!(is_transient_ureq_error(&broken_pipe));
        assert!(is_transient_ureq_error(&ureq::Error::ConnectionFailed));
        assert!(is_transient_ureq_error(&ureq::Error::HostNotFound));
        assert!(is_transient_ureq_error(&ureq::Error::Timeout(ureq::Timeout::Connect)));
        assert!(is_transient_ureq_error(&ureq::Error::StatusCode(408)));
        assert!(is_transient_ureq_error(&ureq::Error::StatusCode(429)));
        assert!(is_transient_ureq_error(&ureq::Error::StatusCode(502)));
        assert!(is_transient_ureq_error(&ureq::Error::StatusCode(503)));

        assert!(!is_transient_ureq_error(&ureq::Error::StatusCode(401)));
        assert!(!is_transient_ureq_error(&ureq::Error::StatusCode(403)));
        assert!(!is_transient_ureq_error(&ureq::Error::StatusCode(404)));
        assert!(!is_transient_ureq_error(&ureq::Error::BadUri("bad".into())));
        assert!(!is_transient_ureq_error(&ureq::Error::TooManyRedirects));

        assert!(is_stale_socket_disconnect(&peer_disconnected));
        assert!(is_stale_socket_disconnect(&conn_reset));
        assert!(is_stale_socket_disconnect(&broken_pipe));
        assert!(!is_stale_socket_disconnect(&ureq::Error::Timeout(ureq::Timeout::Global)));
        assert!(!is_stale_socket_disconnect(&ureq::Error::StatusCode(503)));
        assert!(!is_stale_socket_disconnect(&ureq::Error::HostNotFound));
    }

    #[test]
    fn retry_idempotent_backs_off_and_recovers() {
        let mut sleeps = Vec::new();
        let mut attempts = 0usize;
        let result = retry_idempotent_with_sleep(
            MAX_ATTEMPTS,
            None,
            |attempt| {
                attempts += 1;
                match attempt {
                    0 => Err(ureq::Error::Io(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "Peer disconnected",
                    ))),
                    1 => Ok((503u16, "busy")),
                    _ => Ok((200u16, "ok")),
                }
            },
            |(status, _)| Some(*status),
            |d| sleeps.push(d),
        )
        .unwrap();

        assert_eq!(result, (200, "ok"));
        assert_eq!(attempts, 3);
        assert_eq!(
            sleeps,
            vec![Duration::from_millis(350), Duration::from_millis(900)]
        );
    }

    #[test]
    fn retry_idempotent_does_not_retry_auth_or_not_found() {
        for status in [401u16, 403, 404] {
            let mut sleeps = Vec::new();
            let mut attempts = 0usize;
            let result = retry_idempotent_with_sleep(
                MAX_ATTEMPTS,
                None,
                |_| {
                    attempts += 1;
                    Ok((status, "denied"))
                },
                |(s, _)| Some(*s),
                |d| sleeps.push(d),
            )
            .unwrap();
            assert_eq!(result, (status, "denied"));
            assert_eq!(attempts, 1);
            assert!(sleeps.is_empty());
        }
    }

    #[test]
    fn retry_stale_socket_retries_disconnect_only_not_timeout() {
        let mut sleeps = Vec::new();
        let mut attempts = 0usize;
        let recovered = retry_stale_socket_with_sleep(
            2,
            None,
            |attempt| {
                attempts += 1;
                if attempt == 0 {
                    Err(ureq::Error::Io(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "Peer disconnected",
                    )))
                } else {
                    Ok("sent")
                }
            },
            |d| sleeps.push(d),
        )
        .unwrap();
        assert_eq!(recovered, "sent");
        assert_eq!(attempts, 2);
        assert_eq!(sleeps, vec![Duration::from_millis(350)]);

        let mut timeout_sleeps = Vec::new();
        let mut timeout_attempts = 0usize;
        let err = retry_stale_socket_with_sleep(
            2,
            None,
            |_| -> Result<&str, ureq::Error> {
                timeout_attempts += 1;
                Err(ureq::Error::Timeout(ureq::Timeout::RecvResponse))
            },
            |d| timeout_sleeps.push(d),
        );
        assert!(err.is_err());
        assert_eq!(timeout_attempts, 1);
        assert!(timeout_sleeps.is_empty());
    }

    #[test]
    #[ignore = "needs the network"]
    fn probe_line() {
        let line = probe("https://clientsettingscdn.roblox.com/v2/client-version/WindowsStudio64");
        eprintln!("{line:?}");
        let line = line.unwrap();
        assert!(line.contains("DNS") && line.contains("HTTPS GET 200"), "{line}");
    }
}
