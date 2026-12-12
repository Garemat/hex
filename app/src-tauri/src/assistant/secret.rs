//! The assistant's API keys, kept in the system keychain (Keychain on
//! macOS, Credential Manager on Windows, the Secret Service on Linux), never
//! in settings.toml. An environment variable works as a fallback for the
//! provider's own server only: the variable is the vendor's key, and a custom
//! server (a gateway, a local model) must not be sent it.

use super::llm;
use crate::config::{AssistantSettings, Provider};
use serde::Serialize;

const SERVICE: &str = "hex assistant";

/// One key per provider and server, so a local server and OpenAI can each
/// have their own.
fn account(s: &AssistantSettings) -> String {
    match s.provider {
        Provider::Anthropic | Provider::Agent => "anthropic".into(),
        Provider::Openai => format!("openai {}", llm::base_url(s)),
    }
}

fn env_var(s: &AssistantSettings) -> &'static str {
    match s.provider {
        Provider::Anthropic | Provider::Agent => "ANTHROPIC_API_KEY",
        Provider::Openai => "OPENAI_API_KEY",
    }
}

/// Whether this is the provider's own server (no custom base URL), the only
/// one the vendor's key in the environment is for.
fn default_server(s: &AssistantSettings) -> bool {
    s.base_url.trim().is_empty()
}

fn entry(s: &AssistantSettings) -> Result<keyring::Entry, String> {
    keyring::Entry::new(SERVICE, &account(s))
        .map_err(|e| format!("The keychain isn't available: {e}"))
}

#[derive(Debug, Serialize)]
pub struct KeyStatus {
    /// A key is saved in the keychain for this provider and server.
    pub saved: bool,
    /// The environment variable that would be used instead, if it is set.
    pub env: Option<&'static str>,
    /// Why the keychain couldn't be read, if it couldn't.
    pub problem: Option<String>,
}

fn stored(s: &AssistantSettings) -> Result<Option<String>, String> {
    match entry(s)?.get_password() {
        Ok(key) => Ok(Some(key)),
        Err(keyring::Error::NoEntry) => Ok(None),
        Err(e) => Err(format!("Couldn't read the keychain: {e}")),
    }
}

/// The key to use: the saved one, else (for the provider's own server) the
/// environment variable.
pub fn get(s: &AssistantSettings) -> Option<String> {
    stored(s)
        .ok()
        .flatten()
        .or_else(|| {
            default_server(s)
                .then(|| std::env::var(env_var(s)).ok())
                .flatten()
        })
        .filter(|k| !k.trim().is_empty())
}

pub fn status(s: &AssistantSettings) -> KeyStatus {
    let (saved, problem) = match stored(s) {
        Ok(key) => (key.is_some(), None),
        Err(e) => (false, Some(e)),
    };
    KeyStatus {
        saved,
        env: (default_server(s) && std::env::var(env_var(s)).is_ok_and(|v| !v.trim().is_empty()))
            .then(|| env_var(s)),
        problem,
    }
}

/// Save `key`, or forget the saved key when `None`.
pub fn set(s: &AssistantSettings, key: Option<&str>) -> Result<(), String> {
    let entry = entry(s)?;
    match key.map(str::trim).filter(|k| !k.is_empty()) {
        Some(key) => entry
            .set_password(key)
            .map_err(|e| format!("Couldn't save the key to the keychain: {e}")),
        None => match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(format!("Couldn't remove the key from the keychain: {e}")),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_vendors_env_key_is_for_the_vendors_server_only() {
        let own = AssistantSettings {
            provider: Provider::Openai,
            ..AssistantSettings::default()
        };
        let custom = AssistantSettings {
            provider: Provider::Openai,
            base_url: "http://gateway.example/v1".into(),
            ..AssistantSettings::default()
        };
        assert!(default_server(&own));
        assert!(!default_server(&custom));
        assert!(default_server(&AssistantSettings {
            base_url: "  ".into(),
            ..own.clone()
        }));
    }

    /// Touches the real keychain, so run by hand:
    /// `cargo test -p hex-app keychain -- --ignored`.
    #[test]
    #[ignore]
    fn keychain_round_trip() {
        let s = AssistantSettings {
            provider: Provider::Openai,
            base_url: "http://hex-keychain-test.invalid".into(),
            ..AssistantSettings::default()
        };
        set(&s, Some("sk-hex-test")).unwrap();
        assert!(status(&s).saved);
        assert_eq!(stored(&s).unwrap().as_deref(), Some("sk-hex-test"));
        set(&s, None).unwrap();
        assert!(!status(&s).saved);
    }
}
