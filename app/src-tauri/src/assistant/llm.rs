//! The assistant's model connection: hex's settings mapped onto the shared
//! `hex-llm` client.

use crate::config::{AssistantSettings, Provider};
pub use hex_llm::{Api, Client, Stop};

/// The server to use: the configured one, or the provider's own.
pub fn base_url(s: &AssistantSettings) -> String {
    match s.provider {
        Provider::Anthropic => hex_llm::anthropic_base(&s.base_url),
        Provider::Openai => hex_llm::openai_base(&s.base_url),
        Provider::Agent => String::new(),
    }
}

/// A client for the configured provider.
pub fn client(settings: &AssistantSettings, key: Option<String>) -> Result<Client, String> {
    if settings.model.trim().is_empty() {
        return Err("Choose a model for the assistant in Settings.".into());
    }
    let api = match settings.provider {
        Provider::Anthropic => Api::Anthropic,
        Provider::Openai => Api::Openai,
        Provider::Agent => return Err("An agent tool runs through hexd, not an API.".into()),
    };
    if api == Api::Anthropic && key.is_none() {
        return Err("Add a Claude API key for the assistant in Settings.".into());
    }
    Client::new(api, base_url(settings), &settings.model, key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_addresses() {
        let mut s = AssistantSettings {
            provider: Provider::Anthropic,
            ..AssistantSettings::default()
        };
        assert_eq!(base_url(&s), hex_llm::ANTHROPIC_URL);
        s.provider = Provider::Openai;
        assert_eq!(base_url(&s), hex_llm::OPENAI_URL);
        s.base_url = "http://10.0.0.5:11434/".into();
        assert_eq!(base_url(&s), "http://10.0.0.5:11434/v1");
    }
}
