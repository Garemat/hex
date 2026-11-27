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
}

impl Saved {
    pub fn of(info: &SessionInfo, (cols, rows): (u16, u16)) -> Self {
        Self {
            id: info.id,
            spell: info.spell.clone(),
            cwd: info.cwd.clone(),
            created_ms: info.created_ms,
            conversation: info.agent_session_id.clone(),
            cols,
            rows,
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
    let real = cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf());
    real.to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// Transcripts (conversation id, modified ms) for sessions run in `cwd`.
fn transcripts(root: &Path, cwd: &Path) -> Vec<(String, u64)> {
    let Ok(dir) = std::fs::read_dir(root.join("projects").join(project_key(cwd))) else {
        return Vec::new();
    };
    dir.flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if path.extension()? != "jsonl" {
                return None;
            }
            let id = path.file_stem()?.to_str()?.to_owned();
            let modified = entry.metadata().ok()?.modified().ok()?;
            let ms = modified
                .duration_since(std::time::UNIX_EPOCH)
                .ok()?
                .as_millis() as u64;
            Some((id, ms))
        })
        .collect()
}

/// The conversation to resume for `session`, or `None` to start fresh (it
/// never got as far as a transcript). `all` is every saved session, so that
/// sessions sharing a folder don't take each other's conversations.
pub fn claude_conversation(session: &Saved, all: &[Saved]) -> Option<String> {
    claude_conversation_in(&claude_dir()?, session, all)
}

fn claude_conversation_in(root: &Path, session: &Saved, all: &[Saved]) -> Option<String> {
    let cwd = session.cwd.as_deref()?;
    let own = session
        .conversation
        .clone()
        .unwrap_or_else(|| session.id.to_string());
    let found = transcripts(root, cwd);
    let neighbours: Vec<&Saved> = all
        .iter()
        .filter(|s| {
            s.id != session.id && s.cwd.as_deref().map(project_key) == Some(project_key(cwd))
        })
        .collect();
    // Alone in its folder: a newer transcript since it started means the
    // conversation moved on (`/clear` starts a new one), so follow it.
    if neighbours.is_empty() {
        let latest = found
            .iter()
            .filter(|(_, ms)| *ms + 1_000 >= session.created_ms)
            .max_by_key(|(_, ms)| *ms);
        if let Some((id, _)) = latest {
            return Some(id.clone());
        }
    }
    found.iter().any(|(id, _)| *id == own).then_some(own)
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
    fn picks_the_right_conversation() {
        let root = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let (a, b) = (work.path().join("a"), work.path().join("b"));
        std::fs::create_dir_all(&a).unwrap();
        std::fs::create_dir_all(&b).unwrap();

        // Never wrote a transcript: start fresh.
        let fresh = saved(&a, 0, Some("c0"));
        assert_eq!(
            claude_conversation_in(root.path(), &fresh, std::slice::from_ref(&fresh)),
            None
        );

        // Its own transcript.
        transcript(root.path(), &a, "c0");
        assert_eq!(
            claude_conversation_in(root.path(), &fresh, std::slice::from_ref(&fresh)).as_deref(),
            Some("c0")
        );

        // Alone in the folder, it follows a newer conversation (after /clear)...
        let later = saved(&a, 0, Some("c0"));
        std::thread::sleep(std::time::Duration::from_millis(20));
        transcript(root.path(), &a, "c1");
        assert_eq!(
            claude_conversation_in(root.path(), &later, std::slice::from_ref(&later)).as_deref(),
            Some("c1")
        );

        // ...but with a neighbour in the same folder it keeps its own.
        let other = saved(&a, 0, Some("c1"));
        let both = [later.clone(), other.clone()];
        assert_eq!(
            claude_conversation_in(root.path(), &later, &both).as_deref(),
            Some("c0")
        );
        assert_eq!(
            claude_conversation_in(root.path(), &other, &both).as_deref(),
            Some("c1")
        );

        // Transcripts from before the session started aren't its own.
        let newer = saved(&a, u64::MAX / 2, Some("zz"));
        assert_eq!(
            claude_conversation_in(root.path(), &newer, std::slice::from_ref(&newer)),
            None
        );

        // Another folder's transcripts don't count.
        let elsewhere = saved(&b, 0, None);
        assert_eq!(
            claude_conversation_in(root.path(), &elsewhere, std::slice::from_ref(&elsewhere)),
            None
        );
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
