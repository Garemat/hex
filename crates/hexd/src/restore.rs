//! Session restore. hexd keeps a manifest of its live sessions so that after
//! a reboot (or any hexd restart) they come back under the same ids, which
//! keeps the GUI's tabs and grids pointing at them.
//!
//! Sessions that exit on their own drop out of the manifest after
//! [`EXIT_GRACE_MS`]. A reboot kills hexd within moments of its children, so
//! sessions that die *with* hexd are still listed and come back.

use crate::workspace::state_dir;
use hex_protocol::{AgentState, SessionId, SessionInfo};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// How long an exited session stays in the manifest.
pub const EXIT_GRACE_MS: u64 = 3_000;

/// One session as saved for restore.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Saved {
    pub id: SessionId,
    pub spell: String,
    pub cwd: Option<PathBuf>,
    pub created_ms: u64,
    /// The agent's own conversation id, when known.
    #[serde(default)]
    pub conversation: Option<String>,
    /// Where the agent had moved to from `cwd` (Claude Code's worktrees):
    /// its conversation is kept, and resumes, there.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_cwd: Option<PathBuf>,
    pub cols: u16,
    pub rows: u16,
    /// Model and effort it was started with.
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default)]
    pub team: Option<String>,
    #[serde(default)]
    pub second_opinion: Option<bool>,
    /// Where it ran, and its sandbox if it was in one.
    #[serde(default)]
    pub runtime: hex_protocol::Runtime,
    #[serde(default)]
    pub sandbox: Option<String>,
    /// Kept running while idle (cloud).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub keep_awake: bool,
}

impl Saved {
    pub fn of(
        info: &SessionInfo,
        agent_cwd: Option<PathBuf>,
        (cols, rows): (u16, u16),
        options: &crate::spells::Options,
    ) -> Self {
        Self {
            id: info.id,
            spell: info.spell.clone(),
            cwd: info.cwd.clone(),
            created_ms: info.created_ms,
            conversation: info.agent_session_id.clone(),
            agent_cwd,
            cols,
            rows,
            model: options.model.clone(),
            effort: options.effort.clone(),
            team: options.team.clone(),
            second_opinion: options.second_opinion,
            runtime: info.runtime(),
            sandbox: info.sandbox.clone(),
            keep_awake: info.keep_awake,
        }
    }
}

impl Saved {
    /// The folder a restored agent resumes from, and under whose project its
    /// conversation is kept: where it had moved to, if that is still there,
    /// else where it started.
    pub fn resume_dir(&self) -> Option<&Path> {
        self.agent_cwd
            .as_deref()
            .filter(|d| d.is_dir())
            .or(self.cwd.as_deref())
    }
}

/// Whether a session belongs in the manifest at `now`.
pub fn keep(info: &SessionInfo, now: u64) -> bool {
    !matches!(info.state, AgentState::Exited { .. })
        || now.saturating_sub(info.state_since_ms) < EXIT_GRACE_MS
}

pub struct Manifest {
    path: Option<PathBuf>,
    /// What's on disk, so unchanged saves are skipped.
    written: Mutex<Vec<u8>>,
}

impl Manifest {
    /// Open the manifest and take what the previous hexd left in it.
    pub fn load() -> (Self, Vec<Saved>) {
        Self::at(state_dir().map(|d| d.join("sessions.json")))
    }

    fn at(path: Option<PathBuf>) -> (Self, Vec<Saved>) {
        let bytes = path
            .as_deref()
            .and_then(|p| std::fs::read(p).ok())
            .unwrap_or_default();
        let saved = if bytes.is_empty() {
            Vec::new()
        } else {
            serde_json::from_slice(&bytes).unwrap_or_else(|e| {
                tracing::warn!("ignoring unreadable session manifest: {e}");
                Vec::new()
            })
        };
        let manifest = Self {
            path,
            written: Mutex::new(bytes),
        };
        (manifest, saved)
    }

    pub fn save(&self, sessions: &[Saved]) {
        let Some(path) = &self.path else { return };
        let Ok(bytes) = serde_json::to_vec_pretty(sessions) else {
            return;
        };
        let mut written = self.written.lock();
        if *written == bytes {
            return;
        }
        if let Err(e) = write(path, &bytes) {
            tracing::warn!("saving {}: {e:#}", path.display());
            return;
        }
        *written = bytes;
    }
}

fn write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, bytes)?;
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn saved(cwd: &Path, created_ms: u64, conversation: Option<&str>) -> Saved {
        Saved {
            id: SessionId::new(),
            spell: "claude".into(),
            cwd: Some(cwd.to_path_buf()),
            created_ms,
            conversation: conversation.map(str::to_owned),
            agent_cwd: None,
            cols: 80,
            rows: 24,
            model: None,
            effort: None,
            team: None,
            second_opinion: None,
            runtime: Default::default(),
            sandbox: None,
            keep_awake: false,
        }
    }

    #[test]
    fn resumes_from_where_the_agent_moved_to() {
        let start = tempfile::tempdir().unwrap();
        let moved = tempfile::tempdir().unwrap();
        let mut s = saved(start.path(), 1, Some("c"));
        assert_eq!(s.resume_dir(), Some(start.path()));

        s.agent_cwd = Some(moved.path().to_path_buf());
        assert_eq!(s.resume_dir(), Some(moved.path()));

        // Its folder is gone (a removed worktree): back to where it started.
        let gone = moved.path().to_path_buf();
        drop(moved);
        s.agent_cwd = Some(gone);
        assert_eq!(s.resume_dir(), Some(start.path()));
    }

    #[test]
    fn a_manifest_from_before_agent_cwd_still_loads() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sessions.json");
        let id = SessionId::new();
        std::fs::write(
            &path,
            format!(
                r#"[{{"id":"{id}","spell":"claude","cwd":"/w","created_ms":1,"conversation":"c","cols":80,"rows":24}}]"#
            ),
        )
        .unwrap();
        let (_, back) = Manifest::at(Some(path));
        assert_eq!(back.len(), 1);
        assert_eq!(back[0].agent_cwd, None);
        assert_eq!(back[0].conversation.as_deref(), Some("c"));
    }

    #[test]
    fn manifest_round_trips_and_skips_unchanged_writes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("state/sessions.json");
        let (m, saved_before) = Manifest::at(Some(path.clone()));
        assert!(saved_before.is_empty());
        let one = saved(dir.path(), 5, None);
        m.save(std::slice::from_ref(&one));
        let modified = std::fs::metadata(&path).unwrap().modified().unwrap();
        m.save(std::slice::from_ref(&one));
        assert_eq!(
            std::fs::metadata(&path).unwrap().modified().unwrap(),
            modified
        );
        let (_, back) = Manifest::at(Some(path));
        assert_eq!(back, [one]);
    }
}
