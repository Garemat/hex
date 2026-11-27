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
}

impl Saved {
    pub fn of(
        info: &SessionInfo,
        (cols, rows): (u16, u16),
        options: &crate::spells::Options,
    ) -> Self {
        Self {
            id: info.id,
            spell: info.spell.clone(),
            cwd: info.cwd.clone(),
            created_ms: info.created_ms,
            conversation: info.agent_session_id.clone(),
            cols,
            rows,
            model: options.model.clone(),
            effort: options.effort.clone(),
            team: options.team.clone(),
            second_opinion: options.second_opinion,
        }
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

/* ---------- Claude Code conversations ---------- */

/// Where Claude Code keeps transcripts: `$CLAUDE_CONFIG_DIR` or `~/.claude`.
pub fn claude_dir() -> Option<PathBuf> {
    match std::env::var_os("CLAUDE_CONFIG_DIR") {
        Some(dir) if !dir.is_empty() => Some(dir.into()),
        _ => dirs::home_dir().map(|h| h.join(".claude")),
    }
}

/// Claude's folder name for a project: the real path with every
/// non-alphanumeric character replaced by `-`.
fn project_key(cwd: &Path) -> String {
    let real = dunce::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    real.to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// Where Claude keeps conversation `id` for a session run in `cwd`.
pub fn transcript_path(cwd: &Path, id: &str) -> Option<PathBuf> {
    Some(
        claude_dir()?
            .join("projects")
            .join(project_key(cwd))
            .join(format!("{id}.jsonl")),
    )
}

/// The conversation a running Claude process is on right now. Claude keeps
/// `sessions/<pid>.json` up to date, including after `/clear`.
pub fn live_conversation(pid: u32) -> Option<String> {
    live_conversation_in(&claude_dir()?, pid)
}

fn live_conversation_in(root: &Path, pid: u32) -> Option<String> {
    let text = std::fs::read_to_string(root.join("sessions").join(format!("{pid}.json"))).ok()?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    (v["pid"].as_u64() == Some(u64::from(pid)))
        .then(|| v["sessionId"].as_str().map(str::to_owned))
        .flatten()
}

/// The conversation to resume for `session`, or `None` to start fresh (it
/// never got as far as a transcript).
pub fn claude_conversation(session: &Saved) -> Option<String> {
    claude_conversation_in(&claude_dir()?, session)
}

fn claude_conversation_in(root: &Path, session: &Saved) -> Option<String> {
    let cwd = session.cwd.as_deref()?;
    let id = session
        .conversation
        .clone()
        .unwrap_or_else(|| session.id.to_string());
    let path = root
        .join("projects")
        .join(project_key(cwd))
        .join(format!("{id}.jsonl"));
    path.is_file().then_some(id)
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
            cols: 80,
            rows: 24,
            model: None,
            effort: None,
            team: None,
            second_opinion: None,
        }
    }

    fn transcript(root: &Path, cwd: &Path, id: &str) {
        let dir = root.join("projects").join(project_key(cwd));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("{id}.jsonl")), "{}\n").unwrap();
    }

    #[test]
    fn project_keys_match_claude() {
        assert_eq!(
            project_key(Path::new("/no/such/hex.app/x_y")),
            "-no-such-hex-app-x-y"
        );
    }

    #[test]
    fn resumes_its_own_conversation_if_it_has_one() {
        let root = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let s = saved(work.path(), 0, Some("c0"));
        assert_eq!(claude_conversation_in(root.path(), &s), None);
        transcript(root.path(), work.path(), "c0");
        assert_eq!(
            claude_conversation_in(root.path(), &s).as_deref(),
            Some("c0")
        );
        // A neighbour's newer conversation in the same folder isn't ours.
        transcript(root.path(), work.path(), "c1");
        assert_eq!(
            claude_conversation_in(root.path(), &s).as_deref(),
            Some("c0")
        );
    }

    #[test]
    fn reads_the_live_conversation_by_pid() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("sessions")).unwrap();
        std::fs::write(
            root.path().join("sessions/42.json"),
            r#"{"pid":42,"sessionId":"abc","cwd":"/x"}"#,
        )
        .unwrap();
        std::fs::write(
            root.path().join("sessions/43.json"),
            r#"{"pid":7,"sessionId":"stale"}"#,
        )
        .unwrap();
        assert_eq!(
            live_conversation_in(root.path(), 42).as_deref(),
            Some("abc")
        );
        assert_eq!(live_conversation_in(root.path(), 43), None);
        assert_eq!(live_conversation_in(root.path(), 44), None);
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
