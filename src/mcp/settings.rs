//! The MCP server's settings: on/off, port, token, permanent connect code,
//! relay URL, the tool groups an agent may use and which calls wait for the
//! person's OK. Kept in `$XDG_CONFIG_HOME/rustudio/mcp.json` (mode 0600: it
//! holds secrets) for runs a person drives, like the Studio settings
//! (`layout_store::enabled`); `RUSTUDIO_MCP_SETTINGS=<file>` picks the file
//! for any run. Test and harness runs start from the defaults and only listen
//! when `RUSTUDIO_MCP=<port>` asks them to.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};

pub const DEFAULT_PORT: u16 = 44755;
/// Ports tried after the configured one when it is taken (another rustudio
/// window listens there).
pub const PORT_TRIES: u16 = 20;
/// Default public relay base URL used for permanent MCP links and ChatGPT Connect Codes.
pub const DEFAULT_RELAY_URL: &str = "https://rustudio-mcp.vercel.app";
/// Exact character length of a generated permanent connect code (`rs_` + 97 alphanumeric chars).
pub const CONNECT_CODE_LEN: usize = 100;
/// Prefix for generated permanent connect codes.
pub const CONNECT_CODE_PREFIX: &str = "rs_";

const CONNECT_CODE_ALPHABET: &[u8; 62] =
    b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789";

/// What a tool does, for the panel's permission switches.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Group {
    /// Reads the place, Output, screenshots, Team Create status.
    Read,
    /// Changes the edit DataModel: properties, scripts, instances, Luau in
    /// edit, projects and models applied, plugins, undo.
    Edit,
    /// Play / Run / Stop, Luau in a Play DataModel, input, the camera.
    Play,
    /// Opens places (files, Roblox, Team Create) and saves copies.
    Places,
    /// Writes that reach a live Team Create server: any edit while the open
    /// place is live, committing / discarding script drafts.
    Live,
}

impl Group {
    pub const ALL: [Group; 5] = [Group::Read, Group::Edit, Group::Play, Group::Places, Group::Live];

    pub fn key(self) -> &'static str {
        match self {
            Group::Read => "read",
            Group::Edit => "edit",
            Group::Play => "play",
            Group::Places => "places",
            Group::Live => "live",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Group::Read => "Read the place",
            Group::Edit => "Edit the place",
            Group::Play => "Play and input",
            Group::Places => "Open and save places",
            Group::Live => "Live Team Create writes",
        }
    }

    pub fn hint(self) -> &'static str {
        match self {
            Group::Read => "Explorer tree, properties, script source, Output, screenshots, Team Create status",
            Group::Edit => "Properties, scripts, instances, Luau in the edit DataModel, project folders and models, plugins, undo",
            Group::Play => "Play / Run / Stop, Luau on the Play server or client, keys and clicks, the camera",
            Group::Places => "Open a place file, a Roblox place or a Team Create session; save copies to files",
            Group::Live => "Edits while the open place is a live Team Create session reach every collaborator; committing and discarding script drafts",
        }
    }
}

/// Which calls wait for the person to allow them in the editor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Confirm {
    /// Nothing asks.
    Never,
    /// Writes to a live Team Create place ask.
    Live,
    /// Every call that changes something asks.
    Writes,
}

impl Confirm {
    pub fn label(self) -> &'static str {
        match self {
            Confirm::Never => "Never",
            Confirm::Live => "Live Team Create writes",
            Confirm::Writes => "Every write",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Groups {
    pub read: bool,
    pub edit: bool,
    pub play: bool,
    pub places: bool,
    pub live: bool,
}

impl Default for Groups {
    fn default() -> Self {
        // Live writes are off until the person turns them on.
        Groups { read: true, edit: true, play: true, places: true, live: false }
    }
}

impl Groups {
    pub fn allows(&self, g: Group) -> bool {
        match g {
            Group::Read => self.read,
            Group::Edit => self.edit,
            Group::Play => self.play,
            Group::Places => self.places,
            Group::Live => self.live,
        }
    }

    pub fn get_mut(&mut self, g: Group) -> &mut bool {
        match g {
            Group::Read => &mut self.read,
            Group::Edit => &mut self.edit,
            Group::Play => &mut self.play,
            Group::Places => &mut self.places,
            Group::Live => &mut self.live,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct McpSettings {
    pub enabled: bool,
    pub port: u16,
    /// Calls must carry `Authorization: Bearer <token>`.
    pub require_token: bool,
    pub token: String,
    /// Permanent 100-character URL-safe connect code (`rs_` + 97 random alphanumeric chars).
    #[serde(default)]
    pub connect_code: String,
    /// Base URL of the Rustudio MCP relay (e.g. `https://rustudio-mcp.vercel.app`).
    #[serde(default = "default_relay_url")]
    pub relay_url: String,
    pub groups: Groups,
    pub confirm: Confirm,
}

fn default_relay_url() -> String {
    DEFAULT_RELAY_URL.to_string()
}

impl Default for McpSettings {
    fn default() -> Self {
        McpSettings {
            enabled: false,
            port: DEFAULT_PORT,
            require_token: true,
            token: String::new(),
            connect_code: String::new(),
            relay_url: default_relay_url(),
            groups: Groups::default(),
            confirm: Confirm::Live,
        }
    }
}

/// The settings file, when this run keeps settings.
pub fn path() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("RUSTUDIO_MCP_SETTINGS") {
        return Some(PathBuf::from(p));
    }
    Some(dirs::config_dir()?.join("rustudio").join("mcp.json"))
}

impl McpSettings {
    /// The saved settings (defaults when there are none), with a token and
    /// permanent connect code generated if missing or invalid.
    pub fn load(file: Option<&std::path::Path>) -> McpSettings {
        let mut s = file
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|t| match serde_json::from_str::<McpSettings>(&t) {
                Ok(s) => Some(s),
                Err(e) => {
                    eprintln!("rustudio: ignoring the MCP settings ({e})");
                    None
                }
            })
            .unwrap_or_default();
        if s.token.len() < 16 {
            s.token = new_token();
        }
        if !is_valid_connect_code(&s.connect_code) {
            s.connect_code = new_connect_code();
        }
        s.relay_url = normalize_relay_url(&s.relay_url);
        s
    }

    pub fn save(&self, file: &std::path::Path) -> Result<(), String> {
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        let tmp = file.with_extension("json.tmp");
        std::fs::write(&tmp, text).map_err(|e| format!("{}: {e}", tmp.display()))?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
        }
        std::fs::rename(&tmp, file).map_err(|e| format!("{}: {e}", file.display()))
    }

    /// Generates a brand-new 100-character permanent connect code.
    pub fn regenerate_connect_code(&mut self) {
        self.connect_code = new_connect_code();
    }

    /// Returns the permanent MCP endpoint URL served by the configured relay.
    pub fn permanent_mcp_url(&self) -> String {
        let base = normalize_relay_url(&self.relay_url);
        format!("{}/api/mcp/{}", base.trim_end_matches('/'), self.connect_code)
    }
}

/// Trims whitespace and trailing slashes from a relay URL, falling back to
/// `DEFAULT_RELAY_URL` if empty.
pub fn normalize_relay_url(raw: &str) -> String {
    let trimmed = raw.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        DEFAULT_RELAY_URL.to_string()
    } else {
        trimmed.to_string()
    }
}

fn is_valid_connect_code(code: &str) -> bool {
    !code.is_empty()
        && code.len() >= 16
        && code.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Fills `buf` with cryptographically strong random bytes from `/dev/urandom`,
/// falling back to a counter-seeded SHA-256 stream where `/dev/urandom` is
/// unavailable.
fn fill_random_bytes(buf: &mut [u8]) {
    use std::io::Read;
    if std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(buf))
        .is_ok()
    {
        return;
    }
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    use sha2::Digest;
    let mut offset = 0;
    while offset < buf.len() {
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let seed = format!(
            "{:?}:{}:{:p}:{}:{}",
            std::time::SystemTime::now(),
            std::process::id(),
            buf.as_ptr(),
            seq,
            offset
        );
        let digest = sha2::Sha256::digest(seed.as_bytes());
        let take = (buf.len() - offset).min(digest.len());
        buf[offset..offset + take].copy_from_slice(&digest[..take]);
        offset += take;
    }
}

/// 32 hex digits from the system's random source (a hash of the time and
/// process where there is none).
pub fn new_token() -> String {
    let mut bytes = [0u8; 16];
    fill_random_bytes(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Generates a 100-character URL-safe permanent connect code (`rs_` followed by
/// 97 uniformly sampled ASCII alphanumeric characters).
pub fn new_connect_code() -> String {
    let mut out = String::with_capacity(CONNECT_CODE_LEN);
    out.push_str(CONNECT_CODE_PREFIX);
    // 62 * 4 = 248: reject bytes >= 248 so every character in the 62-char
    // alphabet has an exact uniform probability (no modulo bias).
    const LIMIT: u8 = 248;
    let mut buf = [0u8; 128];
    while out.len() < CONNECT_CODE_LEN {
        fill_random_bytes(&mut buf);
        for &b in &buf {
            if b < LIMIT {
                out.push(CONNECT_CODE_ALPHABET[(b % 62) as usize] as char);
                if out.len() == CONNECT_CODE_LEN {
                    break;
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_keep_live_writes_off_and_make_a_token() {
        let s = McpSettings::load(None);
        assert!(!s.enabled);
        assert!(s.groups.read && s.groups.edit && !s.groups.live);
        assert_eq!(s.confirm, Confirm::Live);
        assert_eq!(s.token.len(), 32);
        assert_ne!(s.token, new_token());
        assert_eq!(s.connect_code.len(), CONNECT_CODE_LEN);
        assert!(s.connect_code.starts_with(CONNECT_CODE_PREFIX));
        assert_eq!(s.relay_url, DEFAULT_RELAY_URL);
    }

    #[test]
    fn connect_code_generation_is_exact_length_url_safe_and_unique() {
        let a = new_connect_code();
        let b = new_connect_code();
        assert_eq!(a.len(), 100);
        assert_eq!(b.len(), 100);
        assert!(a.starts_with("rs_"));
        assert!(b.starts_with("rs_"));
        assert!(a[3..].chars().all(|c| c.is_ascii_alphanumeric()));
        assert!(a.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'));
        assert_ne!(a, b);
    }

    #[test]
    fn permanent_mcp_url_formats_cleanly() {
        let mut s = McpSettings::load(None);
        assert_eq!(
            s.permanent_mcp_url(),
            format!("{DEFAULT_RELAY_URL}/api/mcp/{}", s.connect_code)
        );
        s.relay_url = "  https://my-relay.vercel.app///  ".into();
        assert_eq!(
            s.permanent_mcp_url(),
            format!("https://my-relay.vercel.app/api/mcp/{}", s.connect_code)
        );
        s.relay_url = "   ".into();
        assert_eq!(
            s.permanent_mcp_url(),
            format!("{DEFAULT_RELAY_URL}/api/mcp/{}", s.connect_code)
        );
    }

    #[test]
    fn settings_round_trip_through_the_file() {
        let dir = std::env::temp_dir().join(format!("rustudio-mcp-settings-{}", std::process::id()));
        let file = dir.join("mcp.json");
        let mut s = McpSettings::load(None);
        s.enabled = true;
        s.port = 45000;
        s.groups.live = true;
        s.confirm = Confirm::Writes;
        s.relay_url = "https://custom-relay.vercel.app".into();
        let old_code = s.connect_code.clone();
        s.regenerate_connect_code();
        assert_eq!(s.connect_code.len(), 100);
        assert_ne!(s.connect_code, old_code);
        s.save(&file).unwrap();
        let back = McpSettings::load(Some(&file));
        assert_eq!(back, s);
        assert_eq!(back.connect_code, s.connect_code);
        assert_eq!(back.relay_url, "https://custom-relay.vercel.app");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&file).unwrap().permissions().mode() & 0o777, 0o600);
        }
        // Unknown or missing keys (legacy mcp.json) fall back to defaults and generate connect_code.
        std::fs::write(&file, r#"{"enabled": true, "future": 1}"#).unwrap();
        let partial = McpSettings::load(Some(&file));
        assert!(partial.enabled && partial.port == DEFAULT_PORT && partial.token.len() == 32);
        assert_eq!(partial.connect_code.len(), 100);
        assert!(partial.connect_code.starts_with("rs_"));
        assert_eq!(partial.relay_url, DEFAULT_RELAY_URL);
        let _ = std::fs::remove_dir_all(dir);
    }
}
