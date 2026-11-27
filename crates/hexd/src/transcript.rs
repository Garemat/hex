//! Search a Claude Code conversation's transcript: what you asked and what
//! Claude replied. Claude draws full-screen, so its terminal has no useful
//! scrollback; the transcript is where the conversation lives.

use crate::{usage::parse_time_ms, vt};
use serde_json::Value;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    You,
    Agent,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub role: Role,
    pub text: String,
    /// Where the match starts in `text`, in characters.
    pub at: u32,
    pub time_ms: Option<u64>,
}

/// Messages in the transcript at `path` that contain `query`
/// (case-insensitive), newest first, at most `limit`. `(you, agent)` picks
/// whose messages to include.
pub fn search(path: &Path, query: &str, limit: usize, (you, agent): (bool, bool)) -> Vec<Hit> {
    let Ok(bytes) = std::fs::read(path) else {
        return Vec::new();
    };
    let needle = query.to_lowercase();
    if needle.is_empty() {
        return Vec::new();
    }
    let mut hits = Vec::new();
    for line in bytes.split(|&b| b == b'\n').rev() {
        if hits.len() >= limit {
            break;
        }
        // Cheap test on the raw line before parsing it.
        if !String::from_utf8_lossy(line)
            .to_lowercase()
            .contains(&needle)
        {
            continue;
        }
        let Ok(v) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        let Some((role, text)) = message_text(&v) else {
            continue;
        };
        if !match role {
            Role::You => you,
            Role::Agent => agent,
        } {
            continue;
        }
        let lines: Vec<String> = text.lines().map(str::to_owned).collect();
        // The first matching line of the message.
        if let Some((_, snippet, at)) = vt::find(&lines, query, usize::MAX, 200).pop() {
            hits.push(Hit {
                role,
                text: snippet,
                at,
                time_ms: v["timestamp"].as_str().and_then(parse_time_ms),
            });
        }
    }
    hits
}

/// A message from [`messages`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub role: Role,
    pub text: String,
    pub time_ms: Option<u64>,
}

/// Every prompt and reply in the transcript at `path`, oldest first.
pub fn messages(path: &Path) -> Vec<Message> {
    let Ok(bytes) = std::fs::read(path) else {
        return Vec::new();
    };
    bytes
        .split(|&b| b == b'\n')
        .filter_map(|line| serde_json::from_slice::<Value>(line).ok())
        .filter_map(|v| {
            let (role, text) = message_text(&v)?;
            Some(Message {
                role,
                text,
                time_ms: v["timestamp"].as_str().and_then(parse_time_ms),
            })
        })
        .collect()
}

/// The readable text of a user prompt or an assistant reply; `None` for
/// everything else (tool calls and results, subagents, metadata).
fn message_text(v: &Value) -> Option<(Role, String)> {
    if v["isSidechain"] == true || v["isMeta"] == true {
        return None;
    }
    let role = match v["type"].as_str()? {
        "user" => Role::You,
        "assistant" => Role::Agent,
        _ => return None,
    };
    let content = &v["message"]["content"];
    let text = match content {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .filter(|b| b["type"] == "text")
            .filter_map(|b| b["text"].as_str())
            .collect::<Vec<_>>()
            .join("\n"),
        _ => return None,
    };
    (!text.trim().is_empty()).then_some((role, text))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_prompts_and_replies_not_tool_noise() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("c.jsonl");
        let lines = [
            r#"{"type":"user","timestamp":"2026-11-27T10:00:00.000Z","message":{"role":"user","content":"Build the Lunachron calendar view"}}"#,
            r#"{"type":"assistant","timestamp":"2026-11-27T10:01:00.000Z","message":{"content":[{"type":"thinking","thinking":"lunachron secret"},{"type":"text","text":"Done.\nThe lunachron view now shows weeks."}]}}"#,
            r#"{"type":"user","message":{"content":[{"type":"tool_result","content":"lunachron.rs: 40 lines"}]}}"#,
            r#"{"type":"assistant","isSidechain":true,"message":{"content":[{"type":"text","text":"lunachron (subagent)"}]}}"#,
        ];
        std::fs::write(&path, lines.join("\n")).unwrap();

        let hits = search(&path, "LUNACHRON", 10, (true, true));
        assert_eq!(hits.len(), 2, "{hits:?}");
        assert_eq!(hits[0].role, Role::Agent);
        assert_eq!(hits[0].text, "The lunachron view now shows weeks.");
        assert_eq!(hits[0].at, 4);
        assert_eq!(hits[1].role, Role::You);
        assert!(hits[1].time_ms.is_some());
        assert_eq!(search(&path, "lunachron", 1, (true, true)).len(), 1);
        // Only your prompts, or only replies.
        let mine = search(&path, "lunachron", 10, (true, false));
        assert_eq!(mine.len(), 1);
        assert_eq!(mine[0].role, Role::You);
        assert_eq!(
            search(&path, "lunachron", 10, (false, true))[0].role,
            Role::Agent
        );
        assert!(search(&dir.path().join("missing.jsonl"), "x", 5, (true, true)).is_empty());

        let all = messages(&path);
        assert_eq!(all.len(), 2, "tool results and subagents are left out");
        assert_eq!(all[0].role, Role::You);
        assert_eq!(all[1].text, "Done.\nThe lunachron view now shows weeks.");
    }
}
