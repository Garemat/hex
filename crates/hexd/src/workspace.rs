//! The GUI workspace (tabs and layouts), kept on disk as JSON so it survives
//! restarts of both the GUI and hexd.

use hex_protocol::Workspace;
use parking_lot::Mutex;
use std::path::{Path, PathBuf};

/// Overrides where hexd keeps its state (used by tests).
pub const ENV_STATE_DIR: &str = "HEX_STATE_DIR";

pub struct Store {
    path: Option<PathBuf>,
    current: Mutex<Workspace>,
}

pub fn state_dir() -> Option<PathBuf> {
    match std::env::var_os(ENV_STATE_DIR) {
        Some(dir) if !dir.is_empty() => Some(dir.into()),
        _ => dirs::data_local_dir().map(|d| d.join(hex_protocol::profile::named("hex"))),
    }
}

impl Store {
    pub fn load() -> Self {
        Self::at(state_dir().map(|d| d.join("workspace.json")))
    }

    fn at(path: Option<PathBuf>) -> Self {
        let current = path.as_deref().map(read).unwrap_or_default();
        Self {
            path,
            current: Mutex::new(current),
        }
    }

    pub fn get(&self) -> Workspace {
        self.current.lock().clone()
    }

    pub fn set(&self, workspace: Workspace) {
        let mut current = self.current.lock();
        *current = workspace;
        if let Some(path) = &self.path
            && let Err(e) = write(path, &current)
        {
            tracing::warn!("saving {}: {e:#}", path.display());
        }
    }
}

fn read(path: &Path) -> Workspace {
    match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|e| {
            tracing::warn!("ignoring unreadable {}: {e}", path.display());
            Workspace::default()
        }),
        Err(_) => Workspace::default(),
    }
}

/// Write via a temp file and rename, so a crash never leaves half a file.
fn write(path: &Path, workspace: &Workspace) -> anyhow::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(workspace)?)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use hex_protocol::{Layout, Tab};

    #[test]
    fn survives_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("nested/workspace.json");
        let ws = Workspace {
            tabs: vec![Tab {
                id: "t1".into(),
                name: "Side projects".into(),
                layout: Some(Layout::Pane {
                    id: "p1".into(),
                    session: None,
                    doc: None,
                    work: None,
                }),
                focused: Some("p1".into()),
            }],
            active: 0,
        };
        Store::at(Some(path.clone())).set(ws.clone());
        assert_eq!(Store::at(Some(path.clone())).get(), ws);

        std::fs::write(&path, b"{ not json").unwrap();
        assert_eq!(Store::at(Some(path)).get(), Workspace::default());
    }
}
