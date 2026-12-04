//! Conversations on disk: one JSONL file of messages per conversation, in
//! hex's state folder (`chat/<id>.jsonl`), so `--session <id>` picks one up
//! again (hex passes the same id when it brings a session back).

use serde_json::Value;
use std::io::Write;
use std::path::PathBuf;

pub struct Store {
    path: PathBuf,
}

impl Store {
    pub fn open(id: &str) -> Result<Self, String> {
        if id.is_empty()
            || !id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return Err(format!(
                "{id:?} isn't a conversation id (letters, digits, - and _)"
            ));
        }
        let dir = hex_git::settings::state_dir()
            .ok_or("no folder to keep conversations in")?
            .join("chat");
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        Ok(Self {
            path: dir.join(format!("{id}.jsonl")),
        })
    }

    /// The conversation so far (empty for a new one). A line that doesn't
    /// parse (a write cut short) is skipped.
    pub fn load(&self) -> Result<Vec<Value>, String> {
        match std::fs::read_to_string(&self.path) {
            Ok(text) => Ok(text
                .lines()
                .filter_map(|l| serde_json::from_str(l).ok())
                .collect()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(format!("{}: {e}", self.path.display())),
        }
    }

    pub fn append(&self, message: &Value) -> Result<(), String> {
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
            .map_err(|e| format!("{}: {e}", self.path.display()))?;
        writeln!(f, "{message}").map_err(|e| e.to_string())
    }

    pub fn clear(&self) -> Result<(), String> {
        match std::fs::remove_file(&self.path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
            _ => Ok(()),
        }
    }
}
