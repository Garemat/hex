//! What hex's git steps did, one JSON line each, in
//! `<state dir>/git-events.jsonl`. hexd reads it to show failures on the
//! session's pane and in the work's ledger; hooks run without hexd, so
//! this file is how they reach it.

use crate::settings::state_dir;
use serde::{Deserialize, Serialize};
use std::{io::Write, path::PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Event {
    pub ts: u64,
    /// The repo's top folder.
    pub repo: PathBuf,
    /// The step: "pre-commit", "commit-msg", "push", "pre-push", "publish".
    pub step: String,
    pub ok: bool,
    /// One line: what happened.
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// The hex session the git command ran in, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
}

pub fn path() -> Option<PathBuf> {
    state_dir().map(|d| d.join("git-events.jsonl"))
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Append `event` (best effort: a hook never fails for this).
pub fn record(event: &Event) {
    let Some(path) = path() else { return };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let Ok(line) = serde_json::to_string(event) else {
        return;
    };
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        // One write per line, so lines from parallel hooks don't interleave.
        let _ = f.write_all(format!("{line}\n").as_bytes());
    }
}

/// Events after byte `offset`, and the new offset. A file that shrank
/// (rotated) is read from the start.
pub fn read_from(offset: u64) -> (Vec<Event>, u64) {
    let Some(path) = path() else {
        return (vec![], offset);
    };
    let Ok(bytes) = std::fs::read(&path) else {
        return (vec![], 0);
    };
    let len = bytes.len() as u64;
    let start = if offset > len { 0 } else { offset };
    let text = String::from_utf8_lossy(&bytes[start as usize..]);
    // Only whole lines; a half-written last line waits for next time.
    let end = text.rfind('\n').map(|i| i + 1).unwrap_or(0);
    let events = text[..end]
        .lines()
        .filter_map(|l| serde_json::from_str(l).ok())
        .collect();
    (events, start + end as u64)
}

/// Keep the file small: when it's over 1 MB, keep the newest half.
pub fn trim() {
    let Some(path) = path() else { return };
    let Ok(bytes) = std::fs::read(&path) else {
        return;
    };
    if bytes.len() < 1 << 20 {
        return;
    }
    let half = &bytes[bytes.len() / 2..];
    let from = half
        .iter()
        .position(|b| *b == b'\n')
        .map(|i| i + 1)
        .unwrap_or(0);
    let tmp = path.with_extension("jsonl.tmp");
    if std::fs::write(&tmp, &half[from..]).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    }
}
