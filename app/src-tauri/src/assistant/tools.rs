//! What the assistant can look at: the session list, search across
//! sessions, a session's conversation, and its terminal. All read-only.
//!
//! Sessions are named to the model by the first 8 characters of their id,
//! which is short enough to cite and still unique in practice.

use super::llm::ToolSpec;
use crate::daemon::DaemonClient;
use hex_protocol::{AgentState, HitSource, ReadWhat, SessionId, SessionInfo};
use serde_json::{Value, json};
use std::fmt::Write;

const ID_LEN: usize = 8;
/// Upper bounds on what one call returns, to keep the context small.
const MAX_SEARCH: u64 = 80;
const MAX_MESSAGES: u64 = 60;
const MAX_LINES: u64 = 400;

pub fn specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "list_sessions",
            description: "List every session open in hex: id, project, branch, folder, program, state (working, idle, waiting on the user, exited), how long it has been in that state, the model and how full its context is. The list in the user's message may be a few minutes old; call this for fresh state.",
            schema: json!({"type": "object", "properties": {}}),
        },
        ToolSpec {
            name: "search",
            description: "Find text across sessions (case-insensitive substring, not semantic). Searches the user's prompts and the agent's replies in Claude Code conversations, and terminal output. Returns matching lines grouped by session, newest first. Use short distinctive keywords; try variants if nothing matches.",
            schema: json!({
                "type": "object",
                "properties": {
                    "query": {"type": "string", "description": "Text to find, e.g. a feature name, file name or error message."},
                    "sources": {
                        "type": "array",
                        "items": {"type": "string", "enum": ["you", "agent", "terminal"]},
                        "description": "Only these kinds of text: 'you' (the user's prompts), 'agent' (the agent's replies), 'terminal' (terminal output). Default: all.",
                    },
                    "sessions": {"type": "array", "items": {"type": "string"}, "description": "Only these session ids. Default: all sessions."},
                    "limit": {"type": "integer", "description": "Most matches to return (default 40, max 80)."},
                },
                "required": ["query"],
            }),
        },
        ToolSpec {
            name: "read_conversation",
            description: "Read a Claude Code session's conversation: the user's prompts and the agent's replies (tool calls left out), oldest first. Returns the newest messages by default; use skip to page further back. The best way to learn what a session worked on and how far it got.",
            schema: json!({
                "type": "object",
                "properties": {
                    "session": {"type": "string", "description": "Session id."},
                    "last": {"type": "integer", "description": "How many messages (default 20, max 60)."},
                    "skip": {"type": "integer", "description": "Skip this many of the newest messages first (default 0)."},
                },
                "required": ["session"],
            }),
        },
        ToolSpec {
            name: "read_terminal",
            description: "Read the text in a session's terminal (scrollback and screen), oldest line first, ending at the bottom of the screen. Use it for sessions that aren't Claude Code, or to see what is on screen right now (a prompt, an error).",
            schema: json!({
                "type": "object",
                "properties": {
                    "session": {"type": "string", "description": "Session id."},
                    "lines": {"type": "integer", "description": "How many lines (default 80, max 400)."},
                    "skip": {"type": "integer", "description": "Skip this many of the newest lines first (default 0)."},
                },
                "required": ["session"],
            }),
        },
    ]
}

/// A one-line summary of a call, for the panel ("Searched “lunachron”").
pub fn describe(name: &str, input: &Value, sessions: &[SessionInfo]) -> String {
    let session = || {
        input["session"]
            .as_str()
            .and_then(|id| resolve(id, sessions).ok())
            .map_or_else(|| "a session".to_owned(), |s| label(&s))
    };
    match name {
        "list_sessions" => "Listed sessions".into(),
        "search" => format!("Searched “{}”", input["query"].as_str().unwrap_or_default()),
        "read_conversation" => format!("Read the conversation in {}", session()),
        "read_terminal" => format!("Read the terminal of {}", session()),
        other => format!("Used {other}"),
    }
}

/// Run a tool; `Err` is shown to the model as a failed call.
pub async fn run(
    client: &DaemonClient,
    name: &str,
    input: &Value,
    now_ms: u64,
) -> Result<String, String> {
    let sessions = client.sessions();
    let num = |key: &str, default: u64, max: u64| {
        input[key].as_u64().unwrap_or(default).clamp(1, max) as u32
    };
    let skip = input["skip"].as_u64().unwrap_or(0) as u32;
    match name {
        "list_sessions" => Ok(session_list(&sessions, now_ms)),
        "search" => {
            let query = input["query"]
                .as_str()
                .unwrap_or_default()
                .trim()
                .to_owned();
            if query.chars().count() < 2 {
                return Err("query needs at least 2 characters".into());
            }
            let sources: Vec<HitSource> = input["sources"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|s| serde_json::from_value(s.clone()).ok())
                .collect();
            let only = input["sessions"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(|id| resolve(id, &sessions).map(|s| s.id))
                .collect::<Result<Vec<_>, _>>()?;
            let limit = num("limit", 40, MAX_SEARCH);
            let hits = client.search(query.clone(), limit, sources, only).await?;
            if hits.is_empty() {
                return Ok(format!("No matches for “{query}”."));
            }
            let mut out = String::new();
            let mut current: Option<SessionId> = None;
            for hit in &hits {
                if current != Some(hit.session) {
                    current = Some(hit.session);
                    let head = sessions.iter().find(|s| s.id == hit.session).map_or_else(
                        || short(hit.session),
                        |s| format!("{} ({})", label(s), short(s.id)),
                    );
                    let _ = write!(out, "\n## {head}\n");
                }
                let when = hit
                    .time_ms
                    .map(|t| format!(", {}", ago(now_ms, t)))
                    .unwrap_or_default();
                let _ = writeln!(
                    out,
                    "- [{}{when}] {}",
                    source_name(hit.source),
                    hit.text.trim()
                );
            }
            Ok(format!("{} matches, newest first:\n{out}", hits.len()))
        }
        "read_conversation" | "read_terminal" => {
            let s = resolve(input["session"].as_str().unwrap_or_default(), &sessions)?;
            let (what, count) = if name == "read_conversation" {
                (ReadWhat::Conversation, num("last", 20, MAX_MESSAGES))
            } else {
                (ReadWhat::Terminal, num("lines", 80, MAX_LINES))
            };
            let (total, entries) = client.read_session(s.id, what, count, skip).await?;
            let end = total.saturating_sub(skip);
            let start = end.saturating_sub(entries.len() as u32);
            let mut out = String::new();
            match what {
                ReadWhat::Conversation => {
                    if total == 0 {
                        return Ok(format!("{} has no messages yet.", label(&s)));
                    }
                    let _ = writeln!(
                        out,
                        "Messages {}–{end} of {total} in {} (oldest first{}):",
                        start + 1,
                        label(&s),
                        if start > 0 {
                            "; skip more to read earlier ones"
                        } else {
                            ""
                        }
                    );
                    for e in entries {
                        let when = e
                            .time_ms
                            .map(|t| format!(", {}", ago(now_ms, t)))
                            .unwrap_or_default();
                        let _ = write!(
                            out,
                            "\n[{}{when}]\n{}\n",
                            source_name(e.source),
                            e.text.trim()
                        );
                    }
                }
                ReadWhat::Terminal => {
                    let _ = writeln!(
                        out,
                        "Lines {}–{end} of {total} in {}'s terminal:\n",
                        start + 1,
                        label(&s)
                    );
                    for e in entries {
                        out.push_str(e.text.trim_end());
                        out.push('\n');
                    }
                }
            }
            Ok(out)
        }
        other => Err(format!("there is no tool called {other}")),
    }
}

/// Every session, one line each, for the model.
pub fn session_list(sessions: &[SessionInfo], now_ms: u64) -> String {
    if sessions.is_empty() {
        return "No sessions are open.".into();
    }
    let mut sorted: Vec<&SessionInfo> = sessions.iter().collect();
    sorted.sort_by_key(|s| (label(s), s.created_ms));
    let mut out = String::new();
    for s in sorted {
        let state = match &s.state {
            AgentState::Starting => "starting".to_owned(),
            AgentState::Untracked => "running (state unknown)".to_owned(),
            AgentState::Working => "working".to_owned(),
            AgentState::NeedsAttention { reason } => match reason {
                Some(r) => format!("waiting on the user ({r})"),
                None => "waiting on the user".to_owned(),
            },
            AgentState::Idle => "idle, finished its turn".to_owned(),
            AgentState::Exited { code } => match code {
                Some(c) => format!("exited (code {c})"),
                None => "exited".to_owned(),
            },
        };
        let _ = write!(
            out,
            "- {} {}: {} in {}, {state} for {}",
            short(s.id),
            label(s),
            s.spell,
            s.cwd
                .as_ref()
                .map_or_else(|| "?".to_owned(), |p| p.display().to_string()),
            ago(now_ms, s.state_since_ms).trim_end_matches(" ago"),
        );
        if let Some(u) = &s.usage {
            if let Some(model) = &u.model {
                let _ = write!(out, ", model {model}");
            }
            if u.context_tokens > 0 {
                let _ = write!(out, ", {}k tokens of context", u.context_tokens / 1000);
            }
        }
        let _ = writeln!(out, ", opened {}", ago(now_ms, s.created_ms));
    }
    out
}

/// "hex · feat/search", or the folder (or title) outside a repo.
pub fn label(s: &SessionInfo) -> String {
    match &s.repo {
        Some(r) => format!("{} · {}", r.name, r.branch.as_deref().unwrap_or("detached")),
        None => s
            .cwd
            .as_ref()
            .and_then(|p| p.file_name())
            .map_or_else(|| s.title.clone(), |n| n.to_string_lossy().into_owned()),
    }
}

pub fn short(id: SessionId) -> String {
    id.to_string().chars().take(ID_LEN).collect()
}

/// The session `id` names (a full id or its start).
fn resolve(id: &str, sessions: &[SessionInfo]) -> Result<SessionInfo, String> {
    let id = id.trim().to_lowercase();
    let found: Vec<&SessionInfo> = sessions
        .iter()
        .filter(|s| id.len() >= 4 && s.id.to_string().starts_with(&id))
        .collect();
    match found.as_slice() {
        [s] => Ok((*s).clone()),
        [] => Err(format!(
            "no session with id {id}; call list_sessions for the ids"
        )),
        _ => Err(format!(
            "{id} matches more than one session; use more of the id"
        )),
    }
}

fn source_name(source: HitSource) -> &'static str {
    match source {
        HitSource::You => "user",
        HitSource::Agent => "agent",
        HitSource::Terminal => "terminal",
    }
}

/// "5m ago", "3h ago", "2d ago".
pub fn ago(now_ms: u64, then_ms: u64) -> String {
    let s = now_ms.saturating_sub(then_ms) / 1000;
    match s {
        0..60 => "just now".into(),
        60..3600 => format!("{}m ago", s / 60),
        3600..86_400 => format!("{}h ago", s / 3600),
        _ => format!("{}d ago", s / 86_400),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hex_protocol::RepoInfo;

    fn session(branch: &str) -> SessionInfo {
        SessionInfo {
            id: SessionId::new(),
            spell: "claude".into(),
            title: "claude".into(),
            cwd: Some("/home/me/hex".into()),
            state: AgentState::NeedsAttention {
                reason: Some("permission: Bash".into()),
            },
            state_since_ms: 10_000_000 - 120_000,
            last_activity_ms: None,
            agent_session_id: None,
            created_ms: 10_000_000 - 7_200_000,
            repo: Some(RepoInfo {
                root: "/home/me/hex".into(),
                name: "hex".into(),
                worktree: "/home/me/hex".into(),
                branch: Some(branch.into()),
            }),
            usage: None,
        }
    }

    #[test]
    fn lists_sessions_for_the_model() {
        let s = session("main");
        let text = session_list(std::slice::from_ref(&s), 10_000_000);
        assert!(
            text.starts_with(&format!(
                "- {} hex · main: claude in /home/me/hex",
                short(s.id)
            )),
            "{text}"
        );
        assert!(
            text.contains("waiting on the user (permission: Bash) for 2m"),
            "{text}"
        );
        assert!(text.contains("opened 2h ago"), "{text}");
    }

    #[test]
    fn resolves_short_ids() {
        let a = session("a");
        let b = session("b");
        let list = vec![a.clone(), b];
        assert_eq!(resolve(&short(a.id), &list).unwrap().id, a.id);
        assert_eq!(
            resolve(&a.id.to_string().to_uppercase(), &list).unwrap().id,
            a.id
        );
        assert!(resolve("zzzzzzzz", &list).is_err());
        assert!(resolve("", &list).is_err());
    }
}
