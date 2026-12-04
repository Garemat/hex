//! hex-chat (docs/CHAT.md): hex's own terminal client for a hosted agent
//! behind an OpenAI-compatible endpoint. It reports state through OSC 7501,
//! takes the conversation id hex picks (`--session`) so a session comes
//! back in the same conversation, and reads the endpoint from the OPENAI_*
//! variables (the default wiring). It isn't a provider for teams or
//! routing: the hosted agent decides how it works.

use super::{Catalog, Opt, Tool};
use crate::spells::{Adapter, Launch, Resume};

pub struct HexChat;

impl Tool for HexChat {
    fn id(&self) -> &'static str {
        "hex-chat"
    }
    fn vendor(&self) -> &'static str {
        "hex"
    }
    fn name(&self) -> &'static str {
        "hex chat"
    }
    fn program(&self) -> &'static str {
        "hex-chat"
    }
    fn option(&self, option: Opt) -> Option<&'static [&'static str]> {
        match option {
            Opt::Model => Some(&["--model", "{model}"]),
            Opt::Prompt => Some(&["{prompt}"]),
            Opt::Effort => None,
        }
    }
    fn state(&self) -> Adapter {
        Adapter::ClaudeHooks
    }
    fn resume(&self) -> Resume {
        Resume::Native
    }
    /// Picked up front, the same for a new session and one coming back.
    fn conversation_args(&self, launch: Launch, own: &[String]) -> Vec<String> {
        if own.iter().any(|a| a == "--session") {
            return Vec::new();
        }
        let (Launch::New { id } | Launch::Resume { id }) = launch;
        vec!["--session".into(), id.into()]
    }
    /// Its conversations (`chat/` in hex's state folder, inside).
    fn guest_folders(&self, _cwd: &std::path::Path) -> Vec<std::path::PathBuf> {
        vec![".local/share/hex/chat".into()]
    }
    fn catalog(&self) -> Catalog {
        Catalog {
            models: Vec::new(),
            efforts: Vec::new(),
            source: "the endpoint's".into(),
        }
    }
}
