//! Codex's record of a conversation ("rollout"):
//! `~/.codex/sessions/YYYY/MM/DD/rollout-<time>-<id>.jsonl`, one JSON event
//! per line. The first is `session_meta` (id, cwd, who started it); then
//! `response_item` messages, `turn_context` (the model) and `event_msg`
//! `token_count` (usage so far, and the model's context window).
//!
//! Codex picks the id, and its background app server writes the file, not
//! the terminal's process. So hex finds a session's conversation by the
//! first new rollout in its folder after it started that no other session
//! has claimed (they appear as the session starts).

use crate::adapters::{Hit, Message, Speaker, parse_time_ms};
use hex_protocol::{ModelUsage, Usage};
use serde_json::Value;
use std::{
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

/// How far before a session's start its rollout may be stamped (clocks,
/// and the TUI starting the thread before hexd notes the session).
const SLACK_MS: u64 = 3_000;

pub fn sessions_dir() -> Option<PathBuf> {
    super::codex_home().map(|h| h.join("sessions"))
}

/// The day folders (`YYYY/MM/DD`), newest first.
fn days(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let list = |dir: &Path| -> Vec<PathBuf> {
        let mut v: Vec<PathBuf> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            // The entry's own type: a link isn't followed (a sandbox
            // writes these folders, docs/SANDBOX.md).
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .map(|e| e.path())
            .collect();
        v.sort();
        v.reverse();
        v
    };
    for y in list(root) {
        for m in list(&y) {
            out.extend(list(&m));
        }
    }
    out
}

fn rollouts(day: &Path) -> impl Iterator<Item = PathBuf> {
    std::fs::read_dir(day)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("rollout-") && n.ends_with(".jsonl"))
        })
}

struct Meta {
    id: String,
    cwd: PathBuf,
    started_ms: u64,
}

fn meta(path: &Path) -> Option<Meta> {
    let mut first = String::new();
    // The first line only, and not without end.
    std::io::BufRead::read_line(
        &mut std::io::BufReader::new(std::fs::File::open(path).ok()?.take(1 << 20)),
        &mut first,
    )
    .ok()?;
    let v: Value = serde_json::from_str(&first).ok()?;
    if v["type"] != "session_meta" {
        return None;
    }
    let p = &v["payload"];
    Some(Meta {
        id: p["id"].as_str()?.to_owned(),
        cwd: PathBuf::from(p["cwd"].as_str()?),
        started_ms: p["timestamp"]
            .as_str()
            .or(v["timestamp"].as_str())
            .and_then(parse_time_ms)?,
    })
}

/// The conversation a session started in `cwd` at `since_ms` is on.
pub fn discover_in(root: &Path, cwd: &Path, since_ms: u64, taken: &[String]) -> Option<String> {
    let cwd = dunce::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    // A session started today or yesterday (around midnight).
    days(root)
        .into_iter()
        .take(2)
        .flat_map(|d| rollouts(&d).collect::<Vec<_>>())
        .filter_map(|p| meta(&p))
        .filter(|m| {
            m.started_ms + SLACK_MS >= since_ms
                && !taken.contains(&m.id)
                && dunce::canonicalize(&m.cwd).unwrap_or_else(|_| m.cwd.clone()) == cwd
        })
        .min_by_key(|m| m.started_ms)
        .map(|m| m.id)
}

/// The rollout of conversation `id`.
pub fn find_in(root: &Path, id: &str) -> Option<PathBuf> {
    let suffix = format!("-{id}.jsonl");
    days(root).into_iter().find_map(|d| {
        rollouts(&d).find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.ends_with(&suffix))
        })
    })
}

/// Follows a rollout as it grows: the latest token count is the usage.
#[derive(Default)]
pub struct Tracker {
    path: Option<PathBuf>,
    offset: u64,
    partial: Vec<u8>,
    model: Option<String>,
    usage: Option<Usage>,
}

impl crate::adapters::Tracker for Tracker {
    fn poll(&mut self, path: &Path) -> Option<Usage> {
        if self.path.as_deref() != Some(path) {
            *self = Self {
                path: Some(path.to_path_buf()),
                ..Self::default()
            };
        }
        if let Ok(mut file) = std::fs::File::open(path) {
            let len = file.metadata().map(|m| m.len()).unwrap_or(0);
            if len < self.offset {
                *self = Self {
                    path: Some(path.to_path_buf()),
                    ..Self::default()
                };
            }
            let mut fresh = Vec::new();
            if file.seek(SeekFrom::Start(self.offset)).is_ok()
                && file.read_to_end(&mut fresh).is_ok()
            {
                self.offset += fresh.len() as u64;
                self.feed(&fresh);
            }
        }
        self.usage.clone()
    }

    fn name(&self) -> Option<String> {
        None
    }

    fn summary(&self) -> Option<String> {
        None
    }
}

impl Tracker {
    fn feed(&mut self, bytes: &[u8]) {
        self.partial.extend_from_slice(bytes);
        let Some(end) = self.partial.iter().rposition(|&b| b == b'\n') else {
            return;
        };
        let complete: Vec<u8> = self.partial.drain(..=end).collect();
        for line in complete.split(|&b| b == b'\n') {
            let model = line.windows(14).any(|w| w == b"\"turn_context\"");
            let count = line.windows(13).any(|w| w == b"\"token_count\"");
            if !model && !count {
                continue;
            }
            let Ok(v) = serde_json::from_slice::<Value>(line) else {
                continue;
            };
            if v["type"] == "turn_context" {
                if let Some(m) = v["payload"]["model"].as_str() {
                    self.model = Some(m.to_owned());
                }
            } else if v["payload"]["type"] == "token_count" {
                self.count(&v);
            }
        }
    }

    fn count(&mut self, v: &Value) {
        let info = &v["payload"]["info"];
        if !info.is_object() {
            return;
        }
        let n = |u: &Value, k: &str| u[k].as_u64().unwrap_or(0);
        let total = &info["total_token_usage"];
        let last = &info["last_token_usage"];
        let cached = n(total, "cached_input_tokens");
        let input = n(total, "input_tokens").saturating_sub(cached);
        let output = n(total, "output_tokens");
        let write = n(total, "cache_write_input_tokens");
        let requests = self.usage.as_ref().map_or(0, |u| u.requests) + 1;
        let model = self.model.clone();
        self.usage = Some(Usage {
            model: model.clone(),
            context_tokens: n(last, "input_tokens"),
            input_tokens: input,
            output_tokens: output,
            cache_read_tokens: cached,
            cache_write_tokens: write,
            requests,
            by_model: vec![ModelUsage {
                model: model.unwrap_or_default(),
                requests,
                input_tokens: input,
                output_tokens: output,
                cache_read_tokens: cached,
                cache_write_5m_tokens: write,
                cache_write_1h_tokens: 0,
            }],
            last_request_ms: v["timestamp"].as_str().and_then(parse_time_ms).unwrap_or(0),
            // OpenAI doesn't say how long its prompt cache lives.
            cache_ttl_ms: 0,
            context_window: info["model_context_window"].as_u64(),
        });
    }
}

/// Every prompt and reply, oldest first (Codex's own context, which it
/// sends as user messages in `<…>` wrappers, left out).
pub fn messages(path: &Path) -> Vec<Message> {
    let Ok(bytes) = std::fs::read(path) else {
        return Vec::new();
    };
    bytes
        .split(|&b| b == b'\n')
        .filter(|l| l.windows(15).any(|w| w == b"\"response_item\""))
        .filter_map(|l| serde_json::from_slice::<Value>(l).ok())
        .filter_map(|v| {
            let p = &v["payload"];
            if p["type"] != "message" {
                return None;
            }
            let role = match p["role"].as_str()? {
                "user" => Speaker::You,
                "assistant" => Speaker::Agent,
                _ => return None,
            };
            let text: Vec<&str> = p["content"]
                .as_array()?
                .iter()
                .filter_map(|c| c["text"].as_str())
                .collect();
            let text = text.join("\n").trim().to_owned();
            if text.is_empty() || (role == Speaker::You && text.starts_with('<')) {
                return None;
            }
            Some(Message {
                role,
                text,
                time_ms: v["timestamp"].as_str().and_then(parse_time_ms),
            })
        })
        .collect()
}

/// Messages containing `query` (case-insensitive), newest first.
pub fn search(path: &Path, query: &str, limit: usize, (you, agent): (bool, bool)) -> Vec<Hit> {
    let needle = query.to_lowercase();
    if needle.is_empty() {
        return Vec::new();
    }
    messages(path)
        .into_iter()
        .rev()
        .filter(|m| match m.role {
            Speaker::You => you,
            Speaker::Agent => agent,
        })
        .filter_map(|m| {
            let lower = m.text.to_lowercase();
            let at = lower.find(&needle)?;
            Some(Hit {
                role: m.role,
                at: lower[..at].chars().count() as u32,
                text: m.text,
                time_ms: m.time_ms,
            })
        })
        .take(limit)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::Tracker as _;

    fn write(root: &Path, day: &str, id: &str, cwd: &Path, at: &str, rest: &str) -> PathBuf {
        let dir = root.join(day);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join(format!("rollout-x-{id}.jsonl"));
        let meta = serde_json::json!({"timestamp": at, "type": "session_meta",
            "payload": {"id": id, "cwd": cwd, "timestamp": at, "originator": "codex-tui"}});
        std::fs::write(&path, format!("{meta}\n{rest}")).unwrap();
        path
    }

    #[test]
    fn finds_the_new_unclaimed_conversation_in_the_folder() {
        let root = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        let since = parse_time_ms("2026-11-28T10:00:00.000Z").unwrap();
        write(
            root.path(),
            "2026/11/28",
            "old",
            work.path(),
            "2026-11-28T09:00:00.000Z",
            "",
        );
        write(
            root.path(),
            "2026/11/28",
            "other",
            elsewhere.path(),
            "2026-11-28T10:00:01.000Z",
            "",
        );
        write(
            root.path(),
            "2026/11/28",
            "mine",
            work.path(),
            "2026-11-28T10:00:02.000Z",
            "",
        );
        write(
            root.path(),
            "2026/11/28",
            "next",
            work.path(),
            "2026-11-28T10:00:05.000Z",
            "",
        );
        let found = |taken: &[String]| discover_in(root.path(), work.path(), since, taken);
        assert_eq!(found(&[]).as_deref(), Some("mine"));
        // Claimed by another session: the next one.
        assert_eq!(found(&["mine".into()]).as_deref(), Some("next"));
        assert_eq!(
            find_in(root.path(), "mine").unwrap().file_name().unwrap(),
            "rollout-x-mine.jsonl"
        );
        assert_eq!(find_in(root.path(), "nope"), None);
    }

    #[test]
    fn usage_and_messages_from_a_rollout() {
        let root = tempfile::tempdir().unwrap();
        let rest = [
            r#"{"timestamp":"2026-11-28T10:00:03.000Z","type":"turn_context","payload":{"model":"gpt-6.2-sol"}}"#,
            r#"{"timestamp":"2026-11-28T10:00:03.000Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"<environment_context>x</environment_context>"}]}}"#,
            r#"{"timestamp":"2026-11-28T10:00:03.000Z","type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Count the words"}]}}"#,
            r#"{"timestamp":"2026-11-28T10:00:04.000Z","type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Done: 42 words."}]}}"#,
            r#"{"timestamp":"2026-11-28T10:00:04.500Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":17491,"cached_input_tokens":13696,"output_tokens":5},"last_token_usage":{"input_tokens":17491},"model_context_window":475000}}}"#,
        ]
        .join("\n")
            + "\n";
        let path = write(
            root.path(),
            "2026/11/28",
            "c",
            Path::new("/w"),
            "2026-11-28T10:00:02.000Z",
            &rest,
        );
        let mut t = Tracker::default();
        let u = t.poll(&path).unwrap();
        assert_eq!(u.model.as_deref(), Some("gpt-6.2-sol"));
        assert_eq!(
            (u.context_tokens, u.input_tokens, u.cache_read_tokens),
            (17491, 3795, 13696)
        );
        assert_eq!(u.context_window, Some(475000));
        let m = messages(&path);
        assert_eq!(m.len(), 2, "{m:?}");
        assert_eq!(m[0].text, "Count the words");
        assert_eq!(
            search(&path, "42 WORDS", 5, (true, true))[0].role,
            Speaker::Agent
        );
    }
}
