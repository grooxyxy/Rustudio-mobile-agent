//! System keyring entries for the signed-in session and saved accounts.
//! Legacy publishing-key entries remain accessible for older clients.

use crate::{Error, Result};

/// The keyring's error type (keyring-core's on every platform).
pub(crate) type KeyringError = keyring::Error;

/// Android: the `keyring` crate has no store here (its `Entry::new` answers
/// NoDefaultStore), so entries go through keyring-core with
/// android-native-keyring-store: secrets in a SharedPreferences file of the
/// app's own, encrypted with a key the Android Keystore holds. The store is
/// installed as keyring-core's default on first use; it needs the
/// application context ndk-context carries, which android-activity sets
/// before `android_main`.
#[cfg(target_os = "android")]
mod keyring {
    pub use keyring_core::Error;

    pub struct Entry(keyring_core::Entry);

    fn init() -> keyring_core::Result<()> {
        static STORE: std::sync::OnceLock<std::result::Result<(), String>> =
            std::sync::OnceLock::new();
        let r = STORE.get_or_init(|| {
            android_native_keyring_store::Store::new()
                .map(|store| keyring_core::set_default_store(store))
                .map_err(|e| e.to_string())
        });
        match r {
            Ok(()) => Ok(()),
            Err(e) => Err(Error::Invalid("Android keystore".to_string(), e.clone())),
        }
    }

    impl Entry {
        pub fn new(service: &str, user: &str) -> keyring_core::Result<Self> {
            init()?;
            keyring_core::Entry::new(service, user).map(Self)
        }

        pub fn get_secret(&self) -> keyring_core::Result<Vec<u8>> {
            self.0.get_secret()
        }

        pub fn set_secret(&self, secret: &[u8]) -> keyring_core::Result<()> {
            self.0.set_secret(secret)
        }

        pub fn get_password(&self) -> keyring_core::Result<String> {
            self.0.get_password()
        }

        pub fn set_password(&self, password: &str) -> keyring_core::Result<()> {
            self.0.set_password(password)
        }

        pub fn delete_credential(&self) -> keyring_core::Result<()> {
            self.0.delete_credential()
        }
    }
}

const SERVICE: &str = "rustudio";
const API_KEY_USER: &str = "roblox-open-cloud-api-key";
const AI_PROVIDER_KEY_USER: &str = "openai-compatible-chat-api-key";
/// Left behind by OAuth sign-in before the cookie session; removed on sight.
const OLD_OAUTH_USER: &str = "roblox-oauth-tokens";

fn entry(user: &str) -> Result<keyring::Entry> {
    keyring::Entry::new(SERVICE, user)
        .map_err(|e| Error(format!("system keyring unavailable: {e}")))
}

/// The secret stored for `user` under service `rustudio`, if any. Raw
/// bytes, so Windows (which stores a password as UTF-16) fits twice as much.
#[cfg(not(test))]
pub(crate) fn load(user: &str) -> Result<Option<Vec<u8>>> {
    match entry(user)?.get_secret() {
        Ok(v) => Ok(Some(v)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

#[cfg(not(test))]
pub(crate) fn save(user: &str, secret: &[u8]) -> Result<()> {
    entry(user)?.set_secret(secret)?;
    Ok(())
}

#[cfg(not(test))]
pub(crate) fn delete(user: &str) -> Result<()> {
    match entry(user)?.delete_credential() {
        Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
        Err(e) => Err(e.into()),
    }
}

#[cfg(test)]
thread_local! {
    /// Tests keep the entries in memory (per test thread) instead of the
    /// person's keyring.
    static MEMORY: std::cell::RefCell<std::collections::HashMap<String, Vec<u8>>> =
        Default::default();
}

#[cfg(test)]
pub(crate) fn load(user: &str) -> Result<Option<Vec<u8>>> {
    Ok(MEMORY.with(|m| m.borrow().get(user).cloned()))
}

#[cfg(test)]
pub(crate) fn save(user: &str, secret: &[u8]) -> Result<()> {
    MEMORY.with(|m| m.borrow_mut().insert(user.to_string(), secret.to_vec()));
    Ok(())
}

#[cfg(test)]
pub(crate) fn delete(user: &str) -> Result<()> {
    MEMORY.with(|m| m.borrow_mut().remove(user));
    Ok(())
}

pub struct PublishKeyStore;

impl PublishKeyStore {
    fn entry(user: &str) -> Result<keyring::Entry> {
        entry(user)
    }

    pub fn save(key: &str) -> Result<()> {
        Self::entry(API_KEY_USER)?.set_password(key.trim())?;
        Ok(())
    }

    /// The saved publishing key, if any.
    pub fn load() -> Result<Option<String>> {
        match Self::entry(API_KEY_USER)?.get_password() {
            Ok(s) => Ok(Some(s).filter(|k| !k.trim().is_empty())),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    pub fn clear() -> Result<()> {
        match Self::entry(API_KEY_USER)?.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(e.into()),
        }
    }

    /// Deletes the OAuth tokens an older rustudio saved.
    pub fn forget_oauth_tokens() {
        if let Ok(e) = Self::entry(OLD_OAUTH_USER) {
            let _ = e.delete_credential();
        }
    }
}

/// The OpenAI-compatible AI provider key, stored in the platform keyring.
/// On Android the keyring backend encrypts it with Android Keystore.
pub struct AiProviderKeyStore;

impl AiProviderKeyStore {
    pub fn save(key: &str) -> Result<()> {
        let key = key.trim();
        if key.is_empty() {
            return Err(Error("AI provider API key must not be empty".into()));
        }
        save(AI_PROVIDER_KEY_USER, key.as_bytes())?;
        Ok(())
    }

    pub fn load() -> Result<Option<String>> {
        let Some(key) = load(AI_PROVIDER_KEY_USER)? else {
            return Ok(None);
        };
        String::from_utf8(key)
            .map(Some)
            .map_err(|e| Error(format!("AI provider key is not UTF-8: {e}")))
    }

    pub fn clear() -> Result<()> {
        delete(AI_PROVIDER_KEY_USER)
    }
}

#[cfg(test)]
mod tests {
    use super::AiProviderKeyStore;

    #[test]
    fn ai_provider_key_store_round_trips_and_clears_credentials() {
        AiProviderKeyStore::clear().expect("clear before test");
        assert_eq!(AiProviderKeyStore::load().expect("load empty key"), None);
        AiProviderKeyStore::save("test-provider-key").expect("save key");
        assert_eq!(
            AiProviderKeyStore::load()
                .expect("load saved key")
                .as_deref(),
            Some("test-provider-key")
        );
        AiProviderKeyStore::clear().expect("clear saved key");
        assert_eq!(AiProviderKeyStore::load().expect("load after clear"), None);
    }

    #[test]
    fn ai_provider_key_store_rejects_blank_key() {
        assert!(AiProviderKeyStore::save("  \n").is_err());
    }
}
