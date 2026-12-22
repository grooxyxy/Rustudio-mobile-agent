//! HttpService's real requests. Each request runs on its own thread (ureq);
//! the calling script yields on the task scheduler until the answer is in
//! (services.luau polls `poll` once a frame), as Studio's *Async calls yield.
//! Studio's rules, checked in a Run test (Studio 0.744, an offline Studio):
//! - HttpEnabled off: "HTTP requests are not enabled. Enable via Experience
//!   Settings", with "Go to Experience Settings and turn on Allow HTTP
//!   requests." printed once first (blue).
//! - Roblox's own domains: "HttpService is not allowed to access that Roblox
//!   resource"; not http(s): "URL must be http"; a GET / HEAD with a Body:
//!   "Invalid request options, Body should be empty for 'GET' or 'HEAD'
//!   method"; RequestAsync without Url: "Invalid request options".
//! - Get/PostAsync on a non-2xx answer: "HTTP 404 (Not Found)" over
//!   HTTP/1.1, "HTTP 404" over HTTP/2; transport failures "HttpError:
//!   ConnectFail" / "DnsResolve"; lower-case or unknown methods "HttpError:
//!   Aborted". Restricted headers, header and URL types, Body checks and
//!   the scheme are checked before HttpEnabled. (Measured in the real,
//!   signed-in Studio 0.746 against httpbin.org.)

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

pub struct Request {
    pub method: String,
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
}

pub struct Response {
    pub status: u16,
    pub status_message: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

type Done = HashMap<u64, Result<Response, String>>;

fn done() -> &'static Mutex<Done> {
    static D: OnceLock<Mutex<Done>> = OnceLock::new();
    D.get_or_init(|| Mutex::new(HashMap::new()))
}

static NEXT: AtomicU64 = AtomicU64::new(1);

/// Whether `url` targets `roblox.com` or any `*.roblox.com` subdomain.
pub fn is_roblox_domain(url: &str) -> bool {
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = host.rsplit_once('@').map(|(_, h)| h).unwrap_or(host);
    let host = host.split(':').next().unwrap_or("").to_ascii_lowercase();
    // (rbxcdn.com is reachable: Studio fetched tr.rbxcdn.com, 404.)
    host == "roblox.com" || host.ends_with(".roblox.com")
}

/// Roblox allows `HttpService` to call Open Cloud endpoints under
/// `https://apis.roblox.com/cloud/...` (HTTPS only, without `..` traversal).
pub fn is_open_cloud_url(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let (authority, path_and_more) = match rest.find(['/', '?', '#']) {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    let host = authority.rsplit_once('@').map(|(_, h)| h).unwrap_or(authority);
    let host = host.split(':').next().unwrap_or("").to_ascii_lowercase();
    if host != "apis.roblox.com" {
        return false;
    }
    let path = path_and_more.split(['?', '#']).next().unwrap_or("");
    if !(path == "/cloud" || path.starts_with("/cloud/")) {
        return false;
    }
    !path.split('/').any(|seg| seg == "..")
}

/// Roblox's own web services are off limits to `HttpService`, except for
/// supported Open Cloud endpoints (`https://apis.roblox.com/cloud/...`).
pub fn is_blocked_roblox_url(url: &str) -> bool {
    is_roblox_domain(url) && !is_open_cloud_url(url)
}

/// Headers scripts may not set (Studio 0.746: 'Header "Host" is not
/// allowed!'); Cookie, Origin, Authorization… are allowed.
pub fn restricted_header(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    n.starts_with("roblox-")
        || matches!(n.as_str(), "user-agent" | "content-length" | "host" | "connection" | "accept-encoding" | "x-forwarded-for")
}

/// The script's headers plus what Studio adds to every request (seen at
/// httpbin.org/headers): Accept */*, Cache-Control no-cache, Roblox-Id (the
/// place id), a W3C Traceparent and Studio's User-Agent. (Studio also asks
/// for deflate / zstd; here only gzip, which the client decodes.)
pub fn studio_headers(mut h: Vec<(String, String)>, place_id: i64) -> Vec<(String, String)> {
    let has = |h: &[(String, String)], k: &str| h.iter().any(|(n, _)| n.eq_ignore_ascii_case(k));
    if !has(&h, "Accept") {
        h.push(("Accept".into(), "*/*".into()));
    }
    if !has(&h, "Cache-Control") {
        h.push(("Cache-Control".into(), "no-cache".into()));
    }
    h.push(("Roblox-Id".into(), place_id.to_string()));
    let r = |n: usize| -> String {
        let mut x = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0) as u64
            ^ NEXT.load(Ordering::Relaxed).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        (0..n)
            .map(|i| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                format!("{:x}", (x >> (i % 8)) & 0xf)
            })
            .collect()
    };
    h.push(("Traceparent".into(), format!("00-{}-{}-00", r(32), r(16))));
    h
}

pub fn start(req: Request) -> u64 {
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let spawned = std::thread::Builder::new()
        .name("rustudio-http".into())
        .spawn(move || {
            let r = {
                let _p = rustudio_core::profiler::scope("http_request", rustudio_core::profiler::Cat::Network);
                run(req)
            };
            done().lock().unwrap().insert(id, r);
        });
    if let Err(e) = spawned {
        done().lock().unwrap().insert(id, Err(format!("HttpError: Unknown ({e})")));
    }
    id
}

/// Starts an internal Studio/CoreScript HTTP request (`HttpService:RequestInternal`,
/// `HttpRbxApiService`). Uses the signed-in Roblox session (cookie + CSRF) for
/// `*.roblox.com` URLs when signed in, falling back to unauthenticated HTTP.
pub fn start_internal(req: Request) -> u64 {
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let spawned = std::thread::Builder::new()
        .name("rustudio-http-internal".into())
        .spawn(move || {
            let r = {
                let _p = rustudio_core::profiler::scope("http_internal", rustudio_core::profiler::Cat::Network);
                run_internal(req)
            };
            done().lock().unwrap().insert(id, r);
        });
    if let Err(e) = spawned {
        done().lock().unwrap().insert(id, Err(format!("HttpError: Unknown ({e})")));
    }
    id
}

fn run_internal(req: Request) -> Result<Response, String> {
    let dbg = std::env::var_os("RUSTUDIO_HTTP_DEBUG").is_some();
    let method = req.method.clone();
    let url = req.url.clone();
    let res = if is_roblox_domain(&req.url) {
        let _ = rustudio_core::assets::wait_for_session(Duration::from_secs(10));
        let session = rustudio_core::assets::session_client()
            .and_then(|c| c.lock().ok().and_then(|g| g.as_ref().map(|c| c.session.downloader())));
        if let Some(s) = session {
            let (status, status_message, headers, body) = s
                .raw_request(&req.method, &req.url, &req.headers, req.body.as_deref())
                .map_err(|e| format!("HttpError: ConnectFail ({e})"))?;
            Ok(Response { status, status_message, headers, body })
        } else {
            run(req)
        }
    } else {
        run(req)
    };
    if dbg {
        match &res {
            Ok(r) => {
                let preview: String = String::from_utf8_lossy(&r.body).chars().take(180).collect();
                eprintln!("[HTTP-INT] {method} {url} -> {} ({}B) {}", r.status, r.body.len(), preview);
            }
            Err(e) => eprintln!("[HTTP-INT] {method} {url} -> ERR {e}"),
        }
    }
    res
}

pub fn poll(id: u64) -> Option<Result<Response, String>> {
    done().lock().unwrap().remove(&id)
}

fn http_agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| {
        rustudio_account::http::agent(
            ureq::Agent::config_builder()
                .timeout_global(Some(Duration::from_secs(120)))
                .timeout_connect(Some(rustudio_account::http::CONNECT_TIMEOUT))
                .max_idle_connections_per_host(rustudio_account::http::MAX_IDLE_CONNECTIONS_PER_HOST)
                .max_idle_connections(rustudio_account::http::MAX_IDLE_CONNECTIONS)
                .http_status_as_error(false)
                .redirect_auth_headers(ureq::config::RedirectAuthHeaders::SameHost)
                .user_agent("RobloxStudio/WinInet RobloxApp/0.746.0.7461269 (GlobalDist; RobloxDirectDownload)")
                .build(),
        )
    })
}

/// Deduplicates `Content-Type` case-insensitively (keeping the first / script-provided
/// value) so lowercase `content-type` headers passed to `PostAsync` never emit two
/// `Content-Type` headers on the wire.
fn normalize_request_headers(headers: &[(String, String)]) -> Vec<(&str, &str)> {
    let mut out = Vec::with_capacity(headers.len());
    let mut seen_content_type = false;
    for (k, v) in headers {
        if k.eq_ignore_ascii_case("content-type") {
            if seen_content_type {
                continue;
            }
            seen_content_type = true;
        }
        out.push((k.as_str(), v.as_str()));
    }
    out
}

/// Joins duplicate response headers (such as multiple `set-cookie` headers during
/// login) with `", "` so the Lua `Headers` dictionary does not overwrite earlier values.
fn collect_response_headers(map: &ureq::http::HeaderMap) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut index: HashMap<String, usize> = HashMap::new();
    for (k, v) in map.iter() {
        let key = k.as_str().to_string();
        let val = String::from_utf8_lossy(v.as_bytes()).into_owned();
        if let Some(&i) = index.get(&key) {
            if !out[i].1.is_empty() && !val.is_empty() {
                out[i].1.push_str(", ");
            }
            out[i].1.push_str(&val);
        } else {
            index.insert(key.clone(), out.len());
            out.push((key, val));
        }
    }
    out
}

/// Body-bearing HTTP methods that should send `Content-Length: 0` when no body
/// was supplied, preventing `411 Length Required` from strict reverse proxies.
fn needs_empty_body(method: &str) -> bool {
    matches!(method, "POST" | "PUT" | "PATCH")
}

fn run(req: Request) -> Result<Response, String> {
    // Studio talks HTTP/2 over TLS where the server offers it, and HTTP/2
    // has no reason phrase (StatusMessage "", "HTTP 404"); plain http is
    // HTTP/1.1 ("Not Found"). This client is HTTP/1.1 only, so https
    // answers are given HTTP/2's empty message.
    let req_https = req.url.starts_with("https://");
    let agent = http_agent();
    let normalized_headers = normalize_request_headers(&req.headers);
    let send_empty_body = req.body.is_none() && needs_empty_body(&req.method);
    let mut resp = rustudio_account::http::retry_stale_socket(None, |_| {
        let mut b = ureq::http::Request::builder().method(req.method.as_str()).uri(&req.url);
        for (k, v) in &normalized_headers {
            b = b.header(*k, *v);
        }
        match &req.body {
            Some(body) => {
                let r = b
                    .body(body.clone())
                    .map_err(|e| ureq::Error::Io(std::io::Error::new(std::io::ErrorKind::InvalidInput, e.to_string())))?;
                agent.run(r)
            }
            None if send_empty_body => {
                let r = b
                    .body(Vec::<u8>::new())
                    .map_err(|e| ureq::Error::Io(std::io::Error::new(std::io::ErrorKind::InvalidInput, e.to_string())))?;
                agent.run(r)
            }
            None => {
                let r = b
                    .body(())
                    .map_err(|e| ureq::Error::Io(std::io::Error::new(std::io::ErrorKind::InvalidInput, e.to_string())))?;
                agent.run(r)
            }
        }
    })
    .map_err(describe)?;
    let https = req_https;
    let status = resp.status();
    let headers = collect_response_headers(resp.headers());
    let body = resp
        .body_mut()
        .with_config()
        .limit(1 << 30)
        .read_to_vec()
        .map_err(describe)?;
    Ok(Response {
        status: status.as_u16(),
        status_message: if https { String::new() } else { status.canonical_reason().unwrap_or("").to_string() },
        headers,
        body,
    })
}

/// Studio's wording for transport failures.
pub(super) fn describe(e: ureq::Error) -> String {
    match e {
        ureq::Error::HostNotFound => "HttpError: DnsResolve".into(),
        ureq::Error::Timeout(_) => "HttpError: Timedout".into(),
        ureq::Error::ConnectionFailed => "HttpError: ConnectFail".into(),
        ureq::Error::Io(e)
            if matches!(
                e.kind(),
                std::io::ErrorKind::ConnectionRefused
                    | std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::ConnectionAborted
                    | std::io::ErrorKind::NotConnected
                    | std::io::ErrorKind::AddrNotAvailable
            ) =>
        {
            "HttpError: ConnectFail".into()
        }
        ureq::Error::Io(e) if e.kind() == std::io::ErrorKind::TimedOut => "HttpError: Timedout".into(),
        // getaddrinfo failures come back as plain io errors.
        ureq::Error::Io(e) if e.to_string().contains("lookup address") || e.to_string().contains("Name or service not known") => {
            "HttpError: DnsResolve".into()
        }
        ureq::Error::Tls(_) | ureq::Error::Rustls(_) => "HttpError: SslConnectFail".into(),
        ureq::Error::BadUri(_) => "HttpError: InvalidUrl".into(),
        other => format!("HttpError: Unknown ({other})"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn roblox_domains() {
        assert!(is_roblox_domain("https://users.roblox.com/v1/users/1"));
        assert!(is_roblox_domain("https://www.ROBLOX.com"));
        assert!(!is_roblox_domain("https://tr.rbxcdn.com/"));
        assert!(restricted_header("roblox-place-id") && restricted_header("Host") && !restricted_header("Cookie"));
        assert!(!is_roblox_domain("https://roproxy.com/x"));
        assert!(!is_roblox_domain("https://example.com/roblox.com"));
        // Open Cloud under https://apis.roblox.com/cloud/... is allowed for HttpService;
        // other roblox.com hosts, plain http, and `..` path traversal remain blocked.
        assert!(is_open_cloud_url("https://apis.roblox.com/cloud/v2/users/1"));
        assert!(!is_blocked_roblox_url("https://apis.roblox.com/cloud/v2/users/1"));
        assert!(!is_open_cloud_url("http://apis.roblox.com/cloud/v2/users/1"));
        assert!(is_blocked_roblox_url("http://apis.roblox.com/cloud/v2/users/1"));
        assert!(!is_open_cloud_url("https://apis.roblox.com/cloud/v2/../secret"));
        assert!(is_blocked_roblox_url("https://apis.roblox.com/cloud/v2/../secret"));
        assert!(is_blocked_roblox_url("https://users.roblox.com/v1/users/1"));
        assert!(is_blocked_roblox_url("https://www.ROBLOX.com"));
        assert!(!is_blocked_roblox_url("https://example.com/api"));
    }
    #[test]
    fn studio_adds_its_headers() {
        let h = studio_headers(vec![("Accept".into(), "text/html".into())], 7);
        let get = |k: &str| h.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
        assert_eq!(get("Accept").as_deref(), Some("text/html"));
        assert_eq!(get("Roblox-Id").as_deref(), Some("7"));
        assert_eq!(get("Cache-Control").as_deref(), Some("no-cache"));
        let tp = get("Traceparent").unwrap();
        assert_eq!(tp.len(), 55);
        assert!(tp.starts_with("00-") && tp.ends_with("-00"));
    }

    #[test]
    fn dedups_content_type_and_joins_duplicate_response_headers() {
        let req_h = vec![
            ("content-type".into(), "application/json".into()),
            ("Authorization".into(), "Bearer tok".into()),
            ("Content-Type".into(), "text/plain".into()),
        ];
        let norm = normalize_request_headers(&req_h);
        assert_eq!(norm, vec![("content-type", "application/json"), ("Authorization", "Bearer tok")]);

        let mut map = ureq::http::HeaderMap::new();
        map.append("set-cookie", "sid=abc; Path=/".parse().unwrap());
        map.append("set-cookie", "csrf=xyz; Path=/".parse().unwrap());
        map.append("content-type", "application/json".parse().unwrap());
        let collected = collect_response_headers(&map);
        let cookies = collected.iter().find(|(k, _)| k == "set-cookie").map(|(_, v)| v.as_str());
        assert_eq!(cookies, Some("sid=abc; Path=/, csrf=xyz; Path=/"));
    }

    #[test]
    fn bodyless_post_sends_content_length_zero_and_non_2xx_returns_ok() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            for idx in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap();
                let raw = String::from_utf8_lossy(&buf[..n]).to_string();
                if idx == 0 {
                    assert!(raw.starts_with("POST /login-empty HTTP/1.1"), "got: {raw}");
                    assert!(
                        raw.to_ascii_lowercase().contains("content-length: 0"),
                        "bodyless POST must send Content-Length: 0, got: {raw}"
                    );
                    let resp = concat!(
                        "HTTP/1.1 200 OK\r\n",
                        "Content-Type: application/json\r\n",
                        "Set-Cookie: a=1\r\n",
                        "Set-Cookie: b=2\r\n",
                        "Content-Length: 11\r\n",
                        "Connection: close\r\n\r\n",
                        "{\"ok\":true}"
                    );
                    stream.write_all(resp.as_bytes()).unwrap();
                } else {
                    let body = "{\"error\":\"unauthorized\"}";
                    let resp = format!(
                        "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    );
                    stream.write_all(resp.as_bytes()).unwrap();
                }
            }
        });

        let r1 = run(Request {
            method: "POST".into(),
            url: format!("http://{addr}/login-empty"),
            headers: studio_headers(vec![("Authorization".into(), "Bearer revix".into())], 0),
            body: None,
        })
        .unwrap();
        assert_eq!(r1.status, 200);
        assert_eq!(r1.body, b"{\"ok\":true}");
        let sc = r1.headers.iter().find(|(k, _)| k == "set-cookie").map(|(_, v)| v.as_str());
        assert_eq!(sc, Some("a=1, b=2"));

        let r2 = run(Request {
            method: "GET".into(),
            url: format!("http://{addr}/me"),
            headers: studio_headers(vec![], 0),
            body: None,
        })
        .unwrap();
        assert_eq!(r2.status, 401);
        assert_eq!(r2.body, b"{\"error\":\"unauthorized\"}");

        server.join().unwrap();
    }
}
