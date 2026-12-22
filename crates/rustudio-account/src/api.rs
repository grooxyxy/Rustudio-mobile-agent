//! Account calls over the session: who is signed in, the experiences they
//! own, downloading places and assets, and publishing a place version.

use std::io::Read;

use serde::Serialize;

use crate::config::AccountConfig;
use crate::session::{self, Cookie, CookieSource, ProfileCache, Session};
use crate::{Error, Result};

/// Public develop endpoints used for experience and place names.
pub const DEVELOP_URL: &str = "https://develop.roblox.com/v1/universes";

/// Public asset delivery (no authentication; see docs/MATERIALS.md): replies
/// with JSON `locations`, each a CDN URL whose body is often gzip.
pub const PUBLIC_ASSET_DELIVERY_URL: &str = "https://assetdelivery.roblox.com/v2/assetId";
/// Asset delivery's redirecting endpoint: GET `{url}?id={assetId}` answers
/// 302 to the CDN copy (or a JSON refusal: 401 private, 404 unknown).
/// Anonymous requests to it are allowed 3000 a minute per address
/// (`x-ratelimit-limit` in its replies, measured 2026-11) against 20 for
/// the v2 descriptor: a place that preloads its ~2000 animations and sounds
/// exhausts v2 in a second and then waits out 429s for an hour.
pub const PUBLIC_ASSET_V1_URL: &str = "https://assetdelivery.roblox.com/v1/asset/";

/// An asset delivery failure with retry information from the HTTP response.
#[derive(Debug)]
pub enum AssetDownloadError {
    Transient {
        status: u16,
        retry_after: Option<ureq::http::HeaderValue>,
        error: Error,
    },
    /// Asset delivery answered, and said no: private to its owner
    /// ("Authentication required to access Asset."), deleted, moderated.
    /// Asking again this session gets the same answer (and costs a
    /// request); a login session may change it.
    Refused(Error),
    Other(Error),
}

impl AssetDownloadError {
    pub(crate) fn from_ureq(asset_id: u64, stage: &str, err: ureq::Error) -> Self {
        let transient = crate::http::is_transient_ureq_error(&err);
        let wrapped = Error(format!("asset {asset_id}: {stage}: {err}"));
        if transient {
            Self::Transient { status: 0, retry_after: None, error: wrapped }
        } else {
            Self::Other(wrapped)
        }
    }

    pub(crate) fn transient_response(
        asset_id: u64,
        stage: &str,
        response: &ureq::http::Response<ureq::Body>,
    ) -> Option<Self> {
        let status = response.status().as_u16();
        if !crate::http::is_transient_status(status) {
            return None;
        }
        let retry_after = response.headers().get("retry-after").cloned();
        Some(Self::Transient {
            status,
            retry_after,
            error: Error(format!("asset {asset_id}: {stage} returned HTTP {status}")),
        })
    }
}

impl std::fmt::Display for AssetDownloadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Transient { error, .. } | Self::Refused(error) | Self::Other(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for AssetDownloadError {}

impl From<Error> for AssetDownloadError {
    fn from(error: Error) -> Self {
        Self::Other(error)
    }
}

impl From<AssetDownloadError> for Error {
    fn from(error: AssetDownloadError) -> Self {
        match error {
            AssetDownloadError::Transient { error, .. }
            | AssetDownloadError::Refused(error)
            | AssetDownloadError::Other(error) => error,
        }
    }
}

/// Downloads a public asset anonymously: GET the v1 redirect (else the v2
/// descriptor), then the CDN location it names; gzip bodies are inflated.
/// No cookie, key or token is sent, so only assets Roblox serves to anyone
/// come back.
pub fn public_asset(asset_id: u64) -> Result<Vec<u8>> {
    public_asset_typed(asset_id).map_err(Error::from)
}

enum PublicAssetSource {
    Locations(Vec<String>),
    Bytes(Vec<u8>),
}

/// Like [`public_asset`], with HTTP retry information for download scheduling.
pub fn public_asset_typed(asset_id: u64) -> std::result::Result<Vec<u8>, AssetDownloadError> {
    let a = agent();
    match public_asset_source(&a, asset_id)? {
        PublicAssetSource::Bytes(bytes) => Ok(bytes),
        PublicAssetSource::Locations(locations) => {
            let mut last_err = None;
            for location in locations {
                match download_location(&a, asset_id, &location) {
                    Ok(bytes) => return Ok(bytes),
                    Err(e) => last_err = Some(e),
                }
            }
            Err(last_err.unwrap_or_else(|| {
                Error(format!("asset {asset_id}: public asset delivery: no download location")).into()
            }))
        }
    }
}

/// The CDN URL(s) (or direct 200 OK bytes) of a public asset: the v1 redirect,
/// else (an answer that is neither a redirect nor a refusal) the v2 descriptor's
/// locations.
fn public_asset_source(a: &ureq::Agent, asset_id: u64) -> std::result::Result<PublicAssetSource, AssetDownloadError> {
    let url = format!("{PUBLIC_ASSET_V1_URL}?id={asset_id}");
    let place = crate::session::PLACE_CONTEXT.load(std::sync::atomic::Ordering::Relaxed);
    let mut r = crate::http::retry_idempotent(
        None,
        |_| {
            let mut req = a.get(&url);
            if place != 0 {
                req = req.header("Roblox-Place-Id", &place.to_string());
            }
            req.config()
                .max_redirects(0)
                .max_redirects_will_error(false)
                .build()
                .call()
        },
        |_| None,
    )
    .map_err(|e| AssetDownloadError::from_ureq(asset_id, "public asset delivery", e))?;
    if let Some(error) = AssetDownloadError::transient_response(asset_id, "public asset delivery", &r) {
        return Err(error);
    }
    if r.status().is_redirection() {
        if let Some(location) = r.headers().get("location").and_then(|l| l.to_str().ok()) {
            return Ok(PublicAssetSource::Locations(vec![location.to_string()]));
        }
    }
    let ok_status = r.status().is_success();
    let mut bytes = Vec::new();
    let _ = r.body_mut().with_config().limit(256 << 20).reader().read_to_end(&mut bytes);
    if bytes.starts_with(&[0x1f, 0x8b]) {
        let mut out = Vec::new();
        if flate2::read::GzDecoder::new(&bytes[..]).read_to_end(&mut out).is_ok() {
            bytes = out;
        }
    }
    if let Ok(text) = std::str::from_utf8(&bytes) {
        if let Some(why) = refusal(text) {
            return Err(AssetDownloadError::Refused(Error(format!(
                "asset {asset_id}: public asset delivery: {why}"
            ))));
        }
    }
    // Some regional mirrors/proxies serve the asset body directly on v1 with HTTP 200.
    if ok_status && !bytes.is_empty() && !bytes.trim_ascii_start().starts_with(b"{") {
        return Ok(PublicAssetSource::Bytes(bytes));
    }
    public_asset_locations_v2(a, asset_id).map(PublicAssetSource::Locations)
}

/// The message of a JSON `errors` answer (`{"errors":[{"code":11,"message":"…"}]}`).
fn refusal(text: &str) -> Option<String> {
    let v: serde_json::Value = serde_json::from_str(text).ok()?;
    v.pointer("/errors/0/message")
        .and_then(|m| m.as_str())
        .filter(|m| !m.is_empty())
        .map(str::to_string)
}

/// All CDN locations from the v2 descriptor (`locations[*].location`).
fn public_asset_locations_v2(a: &ureq::Agent, asset_id: u64) -> std::result::Result<Vec<String>, AssetDownloadError> {
    let url = format!("{PUBLIC_ASSET_DELIVERY_URL}/{asset_id}");
    let place = crate::session::PLACE_CONTEXT.load(std::sync::atomic::Ordering::Relaxed);
    let (status, text, transient_err) = crate::http::retry_idempotent(
        None,
        |_| {
            let mut req = a.get(&url);
            if place != 0 {
                req = req.header("Roblox-Place-Id", &place.to_string());
            }
            let mut r = req.call()?;
            if let Some(error) = AssetDownloadError::transient_response(asset_id, "public asset delivery", &r) {
                return Ok((r.status().as_u16(), String::new(), Some(error)));
            }
            let status = r.status().as_u16();
            let text = r.body_mut().read_to_string()?;
            Ok((status, text, None))
        },
        |_| None,
    )
    .map_err(|e| AssetDownloadError::from_ureq(asset_id, "public asset delivery", e))?;
    if let Some(error) = transient_err {
        return Err(error);
    }
    let v: serde_json::Value = serde_json::from_str(&text).map_err(|_| {
        Error(format!(
            "asset {asset_id}: public asset delivery returned HTTP {status}"
        ))
    })?;
    let locations: Vec<String> = v
        .get("locations")
        .and_then(|l| l.as_array())
        .into_iter()
        .flatten()
        .filter_map(|l| l.get("location").and_then(|u| u.as_str()))
        .filter(|u| !u.is_empty())
        .map(str::to_string)
        .collect();
    if locations.is_empty() {
        let why = v.pointer("/errors/0/message").and_then(|m| m.as_str());
        // v2 answers 200 with the refusal in the body: naming that status
        // only reads as a contradiction.
        let http = if status == 200 { String::new() } else { format!(" (HTTP {status})") };
        let error = Error(format!(
            "asset {asset_id}: public asset delivery: {}{http}",
            why.unwrap_or("no download location")
        ));
        return Err(match why {
            Some(_) => AssetDownloadError::Refused(error),
            None => AssetDownloadError::Other(error),
        });
    }
    Ok(locations)
}

/// An asset's bytes from its CDN location; gzip bodies are inflated.
fn download_location(a: &ureq::Agent, asset_id: u64, location: &str) -> std::result::Result<Vec<u8>, AssetDownloadError> {
    let (status, bytes, transient_err) = crate::http::retry_idempotent(
        None,
        |_| {
            let mut r = a.get(location)
                .header("Accept-Encoding", "gzip")
                .call()?;
            if let Some(error) = AssetDownloadError::transient_response(asset_id, "download", &r) {
                return Ok((r.status().as_u16(), Vec::new(), Some(error)));
            }
            let status = r.status().as_u16();
            if !r.status().is_success() {
                return Ok((status, Vec::new(), None));
            }
            let mut bytes = Vec::new();
            r.body_mut()
                .with_config()
                .limit(256 << 20)
                .reader()
                .read_to_end(&mut bytes)
                .map_err(ureq::Error::Io)?;
            if bytes.starts_with(&[0x1f, 0x8b]) {
                let mut out = Vec::new();
                flate2::read::GzDecoder::new(&bytes[..])
                    .read_to_end(&mut out)
                    .map_err(ureq::Error::Io)?;
                bytes = out;
            }
            Ok((status, bytes, None))
        },
        |_| None,
    )
    .map_err(|e| AssetDownloadError::from_ureq(asset_id, "download", e))?;
    if let Some(error) = transient_err {
        return Err(error);
    }
    if !(200..300).contains(&status) {
        return Err(Error(format!(
            "asset {asset_id}: download returned HTTP {status}"
        )).into());
    }
    Ok(bytes)
}

#[cfg(test)]
mod asset_tests {
    use super::*;

    #[test]
    fn asset_delivery_refusals_are_the_json_error_message() {
        assert_eq!(
            refusal(r#"{"errors":[{"code":11,"message":"Authentication required to access Asset."}]}"#).as_deref(),
            Some("Authentication required to access Asset.")
        );
        assert_eq!(refusal(r#"{"errors":[{"code":0,"message":""}]}"#), None);
        assert_eq!(refusal("<html>"), None);
        assert_eq!(refusal(r#"{"locations":[]}"#), None);
    }

    #[test]
    fn asset_delivery_classifies_transient_http_responses() {
        for status in [401, 404, 429, 502, 503] {
            let response = ureq::http::Response::builder()
                .status(status)
                .header("retry-after", "9")
                .body(ureq::Body::builder().data(Vec::new()))
                .unwrap();
            let error = AssetDownloadError::transient_response(42, "asset delivery", &response);
            if matches!(status, 429 | 502 | 503) {
                assert!(matches!(
                    error,
                    Some(AssetDownloadError::Transient {
                        status: code,
                        retry_after: Some(header),
                        ..
                    }) if code == status && header == "9"
                ));
            } else {
                assert!(error.is_none());
            }
        }
    }
}

/// The anonymous agent, one for the process: an agent is its connection
/// pool, and a fresh one per asset paid DNS, TCP and TLS twice per asset
/// (descriptor, then CDN) — most of an asset's time on a long-latency
/// mobile link. Clones share the pool.
pub fn agent() -> ureq::Agent {
    static AGENT: std::sync::LazyLock<ureq::Agent> = std::sync::LazyLock::new(|| {
        let config = ureq::Agent::config_builder()
            .http_status_as_error(false)
            .timeout_resolve(Some(std::time::Duration::from_secs(15)))
            .timeout_connect(Some(crate::http::CONNECT_TIMEOUT))
            .timeout_recv_response(Some(std::time::Duration::from_secs(60)))
            .timeout_per_read(Some(std::time::Duration::from_secs(60)))
            .max_idle_connections_per_host(crate::http::MAX_IDLE_CONNECTIONS_PER_HOST)
            .max_idle_connections(crate::http::MAX_IDLE_CONNECTIONS)
            .user_agent(concat!("rustudio/", env!("CARGO_PKG_VERSION")))
            .build();
        crate::http::agent(config)
    });
    AGENT.clone()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VersionType {
    Saved,
    Published,
}

impl VersionType {
    pub fn as_str(self) -> &'static str {
        match self {
            VersionType::Saved => "Saved",
            VersionType::Published => "Published",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct PlaceInfo {
    pub id: u64,
    pub name: String,
    pub is_root: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct UniverseInfo {
    pub id: u64,
    pub name: String,
    pub root_place_id: Option<u64>,
    pub places: Vec<PlaceInfo>,
}

#[derive(Debug, Clone)]
pub struct PublishResult {
    pub version_number: u64,
    /// The authentication method used ("session").
    pub via: &'static str,
}

/// Why there is no session (always shown as "signed out").
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SignedOut {
    /// No cookie in the keyring or the import file (or the person signed out).
    NoCookie,
    /// Roblox didn't accept the cookie, or couldn't be asked.
    Rejected(String),
}

impl SignedOut {
    pub fn describe(&self) -> String {
        match self {
            SignedOut::NoCookie => format!(
                "signed out (no session: put the .ROBLOSECURITY value in {} with mode 600)",
                session::cookie_file().display()
            ),
            SignedOut::Rejected(why) => why.clone(),
        }
    }
}

/// The signed-in account: one session cookie, validated with Roblox.
pub struct Client {
    pub config: AccountConfig,
    pub session: Session,
    pub source: CookieSource,
}

impl Client {
    /// Opens the session: the cookie from the keyring (or the import file
    /// unless the person signed out), validated against
    /// users.roblox.com/v1/users/authenticated. The profile and the avatar
    /// description are cached for display, keyed to the cookie.
    pub fn open(config: AccountConfig) -> std::result::Result<Client, SignedOut> {
        let loaded = session::load_cookie(!config.signed_out)
            .map_err(|e| SignedOut::Rejected(format!("{} ({e})", session::SIGNED_OUT)))?;
        let Some((cookie, source)) = loaded else {
            return Err(SignedOut::NoCookie);
        };
        Self::open_with(config, cookie, source)
    }

    /// Validates a given cookie (tests use a made-up one).
    pub fn open_with(
        config: AccountConfig,
        cookie: Cookie,
        source: CookieSource,
    ) -> std::result::Result<Client, SignedOut> {
        let session = Session::validate(cookie).map_err(|e| SignedOut::Rejected(e.0))?;
        let avatar = session.avatar_json().ok();
        let _ = ProfileCache {
            key: session.cookie().cache_key(),
            profile: session.profile.clone(),
            avatar,
        }
        .save();
        Ok(Client {
            config,
            session,
            source,
        })
    }

    /// The display cache of the cookie the keyring holds now, if it is the
    /// cached one (shown while the session is being checked).
    pub fn cached_profile() -> Option<ProfileCache> {
        ProfileCache::load(&session::keyring_cookie()?)
    }

    pub fn who(&self) -> String {
        self.session.profile.display()
    }

    pub fn user_id(&self) -> u64 {
        self.session.profile.id
    }

    /// The signed-in person's avatar description (avatar.roblox.com/v1/avatar),
    /// from the cache when it belongs to this cookie.
    pub fn avatar_json(&self) -> Result<serde_json::Value> {
        if let Some(v) = ProfileCache::load(&self.session.cookie()).and_then(|c| c.avatar) {
            return Ok(v);
        }
        self.session.avatar_json()
    }

    /// The experiences the account owns, plus bookmarked ones.
    pub fn list_universes(&self) -> Result<Vec<UniverseInfo>> {
        let mut ids: Vec<u64> = self
            .session
            .my_universe_ids()?
            .into_iter()
            .map(|(id, _)| id)
            .collect();
        for b in &self.config.bookmarks {
            if !ids.contains(&b.universe_id) {
                ids.push(b.universe_id);
            }
        }
        let mut out = Vec::new();
        for id in ids {
            out.push(self.universe(id)?);
        }
        Ok(out)
    }

    /// Name and places of one universe (develop endpoints, with the session).
    pub fn universe(&self, universe_id: u64) -> Result<UniverseInfo> {
        let mut info = UniverseInfo {
            id: universe_id,
            name: format!("Experience {universe_id}"),
            root_place_id: None,
            places: Vec::new(),
        };
        let (status, text) = self.session.get(&format!("{DEVELOP_URL}/{universe_id}"))?;
        if status == 200 {
            let v: serde_json::Value = serde_json::from_str(&text)?;
            if let Some(n) = v.get("name").and_then(|v| v.as_str()) {
                info.name = n.to_string();
            }
            info.root_place_id = v.get("rootPlaceId").and_then(|v| v.as_u64());
        }
        let mut cursor = String::new();
        loop {
            let mut url = format!("{DEVELOP_URL}/{universe_id}/places?limit=100&sortOrder=Asc");
            if !cursor.is_empty() {
                url.push_str(&format!("&cursor={cursor}"));
            }
            let (status, text) = self.session.get(&url)?;
            if status != 200 {
                break;
            }
            let v: serde_json::Value = serde_json::from_str(&text)?;
            for p in v
                .get("data")
                .and_then(|d| d.as_array())
                .into_iter()
                .flatten()
            {
                let Some(id) = p.get("id").and_then(|v| v.as_u64()) else {
                    continue;
                };
                info.places.push(PlaceInfo {
                    id,
                    name: p
                        .get("name")
                        .and_then(|v| v.as_str())
                        .unwrap_or("Place")
                        .to_string(),
                    is_root: Some(id) == info.root_place_id,
                });
            }
            match v.get("nextPageCursor").and_then(|c| c.as_str()) {
                Some(c) if !c.is_empty() => cursor = c.to_string(),
                _ => break,
            }
        }
        if info.places.is_empty() {
            if let Some(root) = info.root_place_id {
                info.places.push(PlaceInfo {
                    id: root,
                    name: info.name.clone(),
                    is_root: true,
                });
            }
        }
        for b in self
            .config
            .bookmarks
            .iter()
            .filter(|b| b.universe_id == universe_id)
        {
            if !info.places.iter().any(|p| p.id == b.place_id) {
                info.places.push(PlaceInfo {
                    id: b.place_id,
                    name: if b.name.is_empty() {
                        format!("Place {}", b.place_id)
                    } else {
                        b.name.clone()
                    },
                    is_root: Some(b.place_id) == info.root_place_id,
                });
            }
        }
        Ok(info)
    }

    /// The latest version of a place (`.rbxl` bytes) through asset delivery
    /// with the session.
    pub fn download_place(&self, place_id: u64) -> Result<Vec<u8>> {
        self.session.download_asset(place_id, None)
    }

    /// Any asset the account may read (meshes, images, clothing, accessory
    /// and dynamic-head models) through asset delivery with the session.
    pub fn download_asset(&self, asset_id: u64, version: Option<u64>) -> Result<Vec<u8>> {
        self.session.download_asset(asset_id, version)
    }

    /// Creates a personal or group experience and returns its universe
    /// ID and start place ID.
    /// A configuration error after creation includes both IDs.
    pub fn create_experience(&self, name: &str, description: &str, group: Option<u64>) -> Result<(u64, u64)> {
        crate::cloud::create_experience(
            &self.session,
            &crate::Endpoints::default(),
            name,
            description,
            group,
        )
    }

    /// Adds a place to an experience this account can edit and returns its ID.
    /// A configuration error after creation includes the new place ID.
    pub fn create_place(&self, universe: u64, name: &str) -> Result<u64> {
        crate::cloud::create_place(&self.session, &crate::Endpoints::default(), universe, name)
    }

    /// Saves or publishes a place through the signed-in session and returns
    /// the confirmed revision number. The place ID identifies the upload target.
    pub fn publish_place(
        &self,
        _universe_id: u64,
        place_id: u64,
        version_type: VersionType,
        rbxl: &[u8],
        is_xml: bool,
    ) -> Result<PublishResult> {
        let version_number = crate::cloud::upload_place(
            &self.session,
            &crate::Endpoints::default().apis,
            place_id,
            rbxl,
            is_xml,
            version_type,
        )?;
        Ok(PublishResult { version_number, via: "session" })
    }

    /// Keeps this session as a saved account (account switching).
    pub fn remember_account(&self) -> Result<()> {
        session::account_store(self.session.profile.id, &self.session.cookie())
    }

    /// Signs in with a pasted `.ROBLOSECURITY` value: validated first, then
    /// made the active session and saved for switching.
    pub fn sign_in_with(config: AccountConfig, raw: &str) -> std::result::Result<Client, SignedOut> {
        let cookie = Cookie::new(raw).ok_or(SignedOut::NoCookie)?;
        let c = Self::open_with(config, cookie, CookieSource::Keyring)?;
        session::mark_file_seen();
        if let Err(e) = session::keyring_store(&c.session.cookie()) {
            // Android: the Keystore-backed store failing mustn't lose a
            // session Roblox just accepted; it lasts until the app closes
            // and the report says why it won't be there next time.
            #[cfg(target_os = "android")]
            eprintln!("[Warn] Roblox: signed in, but {e}; the session isn't kept for next time");
            #[cfg(not(target_os = "android"))]
            return Err(SignedOut::Rejected(format!("signed in, but {e}")));
        }
        let _ = c.remember_account();
        Ok(c)
    }

    /// Switches to a saved account: its session becomes the active one and
    /// is checked with Roblox.
    pub fn switch_to(config: AccountConfig, user_id: u64) -> std::result::Result<Client, SignedOut> {
        let cookie = session::account_cookie(user_id).ok_or_else(|| {
            SignedOut::Rejected("that account's saved session is gone from the login keyring; sign in to it again".into())
        })?;
        let c = Self::open_with(config, cookie, CookieSource::Keyring)?;
        if c.session.profile.id != user_id {
            return Err(SignedOut::Rejected("the saved session belongs to another account".into()));
        }
        session::mark_file_seen();
        session::keyring_store(&c.session.cookie())
            .map_err(|e| SignedOut::Rejected(format!("signed in, but {e}")))?;
        Ok(c)
    }

    /// Removes a saved account (its keyring entry).
    pub fn forget_account(user_id: u64) {
        session::account_forget(user_id);
    }

    /// Signs out: the keyring copy and the display cache go, and the import
    /// file isn't read again until the person signs in.
    pub fn sign_out(mut config: AccountConfig) -> Result<()> {
        session::keyring_clear()?;
        ProfileCache::clear();
        config.signed_out = true;
        config.save()
    }
}

/// Avatar headshots (thumbnails `v1/users/avatar-headshot`, 150x150 PNG) for
/// the account list. Public: no cookie is sent.
pub fn headshots(user_ids: &[u64]) -> Result<Vec<(u64, Vec<u8>)>> {
    if user_ids.is_empty() {
        return Ok(Vec::new());
    }
    let agent = session::session_agent();
    let ids: Vec<String> = user_ids.iter().map(|i| i.to_string()).collect();
    let url = format!(
        "https://thumbnails.roblox.com/v1/users/avatar-headshot?userIds={}&size=150x150&format=Png&isCircular=false",
        ids.join(",")
    );
    let (_, text) = crate::http::retry_idempotent(
        None,
        |_| {
            let mut r = agent.get(&url).call()?;
            let status = r.status().as_u16();
            let text = r.body_mut().read_to_string()?;
            Ok((status, text))
        },
        |(status, _)| Some(*status),
    )?;
    let v: serde_json::Value = serde_json::from_str(&text)?;
    let mut out = Vec::new();
    for t in v.get("data").and_then(|d| d.as_array()).into_iter().flatten() {
        let (Some(id), Some(img)) = (
            t.get("targetId").and_then(|x| x.as_u64()),
            t.get("imageUrl").and_then(|x| x.as_str()),
        ) else {
            continue;
        };
        if let Ok((200, bytes)) = crate::http::retry_idempotent(
            None,
            |_| {
                let mut r = agent.get(img).call()?;
                let status = r.status().as_u16();
                if status != 200 {
                    return Ok((status, Vec::new()));
                }
                let bytes = r.body_mut().with_config().limit(4 << 20).read_to_vec()?;
                Ok((status, bytes))
            },
            |(status, _)| Some(*status),
        ) {
            out.push((id, bytes));
        }
    }
    Ok(out)
}
