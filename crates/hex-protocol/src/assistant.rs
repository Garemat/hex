//! What the hex assistant can look at, shared by everything that runs it:
//! the tool definitions, and how sessions are described to the model.
//! hexd runs the tools (see `crates/hexd/src/tools.rs`); the app's model
//! loop and `hexd mcp` (for Claude Code) both call them through hexd.
//!
//! Sessions are named to the model by the first 8 characters of their id,
//! which is short enough to cite and still unique in practice.

use crate::{AgentState, HitSource, SessionId, SessionInfo};
use serde_json::{Value, json};
use std::fmt::Write;

const ID_LEN: usize = 8;
/// Upper bounds on what one call returns, to keep the context small.
pub const MAX_SEARCH: u64 = 80;
pub const MAX_MESSAGES: u64 = 40;
pub const MAX_LINES: u64 = 400;

/// Tools that change something; they wait for the user's approval.
pub const WRITE_TOOLS: &[&str] = &["cast_session", "send_prompt", "build_from_plan"];

/// hex's tools for a team session (`hexd mcp --team`), and for a checker
/// (`--review`). hexd only runs them for sessions started with them.
pub const TEAM_TOOLS: &[&str] = &["save_plan", "second_opinion", "finish_build"];
pub const REVIEW_TOOLS: &[&str] = &["save_review"];

/// Whether `name` changes something (and so needs approval).
pub fn is_write(name: &str) -> bool {
    WRITE_TOOLS.contains(&name)
}

/// Tools for agents in a team session (hexd mcp --team).
pub fn team_specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "save_plan",
            description: "Save the plan for this session's work. hex writes it to PLAN.md in the session's folder (it works even when your own workspace is read-only) and keeps each revision, so the next session (a builder) can start from it. Send the whole plan each time: goal, decisions and why, steps, risks, open questions. Then point to PLAN.md instead of repeating it.",
            schema: json!({
                "type": "object",
                "properties": {
                    "plan": {"type": "string", "description": "The full plan, in markdown."},
                    "kind": {"type": "string", "enum": crate::PLAN_KINDS, "description": "What kind of change it is, as in Conventional Commits (feat for something new, fix for a bug, refactor, docs, chore…). The branch it's built on is named from this and the plan's title."},
                },
                "required": ["plan"],
            }),
        },
        ToolSpec {
            name: "finish_build",
            description: "Tell hex you've finished building: call it once, at the end, after committing, with the summary you give the user (what's built, where the work is, e.g. branch or worktree, what's left, what differs from the plan). hex may have the build verified and send you findings to fix; after fixing them, call it again. Where the repo has hex's git workflow on, hex then publishes it (checks, push, draft PR) from `pr`; don't push or open the PR yourself.",
            schema: json!({
                "type": "object",
                "properties": {
                    "summary": {"type": "string", "description": "What's built, where, what's left, what differs from the plan."},
                    "pr": {"type": "string", "description": "The pull request's description, in markdown under the headings `## Summary` and `## Testing` (and any the repo's PR template has). Prose only: hex adds the commits, changes and verification itself."},
                },
                "required": ["summary"],
            }),
        },
        ToolSpec {
            name: "second_opinion",
            description: "Have a second model from another provider look at the plan last saved with save_plan, to catch gotchas one model misses. Call it once, after saving a plan worth checking; it can take a few minutes. Give it a brief: the goal, constraints and what's decided, and the files that matter, so it doesn't rediscover them. It returns the review (also saved to REVIEW.md); then reconcile: update the plan with save_plan where it's right, and say where you disagree and why.",
            schema: json!({
                "type": "object",
                "properties": {
                    "brief": {"type": "string", "description": "What the reviewer needs to know: goal, constraints, what's decided."},
                    "files": {"type": "array", "items": {"type": "string"}, "description": "The few files worth reading (paths in the project), if any."},
                },
                "required": ["brief"],
            }),
        },
    ]
}

/// The one tool for a second-opinion reviewer (hexd mcp --review).
pub fn review_specs() -> Vec<ToolSpec> {
    vec![ToolSpec {
        name: "save_review",
        description: "Hand your finished review back to the planner. Send the whole review once, when you're done; hex then closes this session.",
        schema: json!({
            "type": "object",
            "properties": {"review": {"type": "string", "description": "The full review, in markdown."}},
            "required": ["review"],
        }),
    }]
}

/// Tools that only read sessions.
pub fn is_read(name: &str) -> bool {
    matches!(
        name,
        "list_sessions" | "search" | "read_conversation" | "read_terminal"
    )
}

/// A tool the model may call.
pub struct ToolSpec {
    pub name: &'static str,
    pub description: &'static str,
    /// JSON Schema for the tool's input.
    pub schema: Value,
}

pub fn specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "list_sessions",
            description: "List every session open in hex: id, project, branch, folder, program, state (working, idle, waiting on the user, exited), how long it has been in that state, the model and how full its context is. The list in the user's message may be a few minutes old; call this for fresh state.",
            schema: json!({"type": "object", "properties": {}}),
        },
        ToolSpec {
            name: "search",
            description: "Find text across all sessions at once (case-insensitive substring, not semantic); the cheapest way to locate where something was discussed before reading anything. Searches the user's prompts and the agent's replies in Claude Code conversations, and terminal output. Returns matching lines grouped by session, newest first. Use short distinctive keywords; try variants if nothing matches.",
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
            description: "Read a Claude Code session's conversation: the user's prompts and the agent's replies (tool calls left out), oldest first, numbered. Without query: the newest messages (skip pages further back). With query: only messages containing that text, each with its neighbours, which is the cheap way to find what was said about something. Long messages are shortened.",
            schema: json!({
                "type": "object",
                "properties": {
                    "session": {"type": "string", "description": "Session id."},
                    "query": {"type": "string", "description": "Only messages containing this text (case-insensitive), with one message either side."},
                    "last": {"type": "integer", "description": "How many of the newest messages (default 10, max 40)."},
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
        ToolSpec {
            name: "show_session",
            description: "Bring a session into view in hex, so the user can look at it. Doesn't change the session.",
            schema: json!({
                "type": "object",
                "properties": {"session": {"type": "string", "description": "Session id."}},
                "required": ["session"],
            }),
        },
        ToolSpec {
            name: "cast_session",
            description: "Start a new session (an agent such as Claude Code or Codex, or a shell). The user is shown exactly what will start and may refuse. Pick the folder: an existing one, a project by name (its main clone), or new_project for an empty git folder under hex's work folder. Only give model, effort and prompt when they matter.",
            schema: json!({
                "type": "object",
                "properties": {
                    "spell": {"type": "string", "description": "What to run: a spell name such as 'claude', 'codex' or 'shell'. Leave out for the user's default agent tool."},
                    "agent": {"type": "string", "description": "Start it as one of hex's agents (e.g. 'builder'), which picks its model and effort for whichever tool runs it. For a routing rule that names an agent."},
                    "folder": {"type": "string", "description": "Folder to start in (absolute, or starting with ~)."},
                    "project": {"type": "string", "description": "Instead of folder: the name of a project open in hex; starts in its main clone."},
                    "new_project": {"type": "string", "description": "Instead of folder: a short name for a new, empty git folder for new work."},
                    "branch": {"type": "string", "description": "Start in a worktree on this branch (in a git project)."},
                    "new_branch": {"type": "boolean", "description": "Create the branch (default false: it must exist)."},
                    "model": {"type": "string", "description": "Model for the agent, as its CLI names it (e.g. 'opus', 'sonnet', 'haiku' for Claude Code)."},
                    "effort": {"type": "string", "description": "Effort level for the agent (low, medium, high, xhigh, max)."},
                    "prompt": {"type": "string", "description": "First message for the agent: a complete brief (goal, constraints, what's decided)."},
                    "reason": {"type": "string", "description": "Why this setup, in a few words: the routing rule that fits (e.g. 'planning a new project → plan team'). Shown to the user."},
                    "second_opinion": {"type": "boolean", "description": "For a planning team: whether its plan gets a second opinion from another provider. Leave out to let the user choose on the approval card."},
                    "team": {"type": "string", "description": "Start as a team (Claude Code or Codex): 'plan' to plan work before building it (a strong model plans and saves PLAN.md, a cheap researcher does lookups), or 'build' to build with a planning agent on hand. A team sets its own model and effort; leave those out."},
                },
            }),
        },
        ToolSpec {
            name: "build_from_plan",
            description: "Start a builder from a saved plan (PLAN.md): a fresh session in the plan's folder, as the 'build' team when the agent supports it, told to build from that revision, keep to its decisions and ask before settling open questions. A plan on the main clone is built on a new branch in a worktree of its own, named from the plan's kind and title unless you give `branch`. The user sees it first and may refuse. Use when the user is happy with a plan and wants it built.",
            schema: json!({
                "type": "object",
                "properties": {
                    "session": {"type": "string", "description": "The planning session's id (its folder holds the plan)."},
                    "folder": {"type": "string", "description": "Instead of session: the plan's folder."},
                    "project": {"type": "string", "description": "Instead: a project open in hex (its main clone)."},
                    "revision": {"type": "integer", "description": "Plan revision to build from (default: the latest)."},
                    "spell": {"type": "string", "description": "What runs the build (default: the user's default agent tool)."},
                    "team": {"type": "string", "description": "Team for the builder (default 'build' for Claude Code and Codex)."},
                    "branch": {"type": "string", "description": "For a plan on the main clone: the new branch to build on, as type/kebab-name (default: from the plan's kind and title)."},
                },
            }),
        },
        ToolSpec {
            name: "send_prompt",
            description: "Send a message to an agent session that is waiting for its next prompt, as if the user typed it and pressed Enter. The user sees the exact text first and may refuse. Only works on sessions whose agent reports its state (Claude Code) and is idle.",
            schema: json!({
                "type": "object",
                "properties": {
                    "session": {"type": "string", "description": "Session id."},
                    "text": {"type": "string", "description": "The message to send: plain text. Newlines and tabs are fine; other control characters (escape sequences, carriage returns) are refused."},
                },
                "required": ["session", "text"],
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
        "read_conversation" => match input["query"].as_str() {
            Some(q) => format!("Looked for “{q}” in {}", session()),
            None => format!("Read the conversation in {}", session()),
        },
        "read_terminal" => format!("Read the terminal of {}", session()),
        "show_session" => format!("Showed {}", session()),
        "cast_session" => {
            let what = input["spell"].as_str().unwrap_or("claude");
            let place = ["new_project", "project", "folder"]
                .iter()
                .find_map(|k| input[*k].as_str())
                .unwrap_or("a folder");
            format!("Asked to start {what} in {place}")
        }
        "send_prompt" => format!("Asked to send a message to {}", session()),
        "save_plan" => "Saved the plan".into(),
        "save_review" => "Saved the review".into(),
        "finish_build" => "Finished the build".into(),
        "build_from_plan" => "Asked to start building from the plan".into(),
        "second_opinion" => "Asked for a second opinion on the plan".into(),
        other => format!("Used {other}"),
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
pub fn resolve(id: &str, sessions: &[SessionInfo]) -> Result<SessionInfo, String> {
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

pub fn source_name(source: HitSource) -> &'static str {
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
    use crate::RepoInfo;

    fn session(branch: &str) -> SessionInfo {
        SessionInfo {
            sandbox: None,
            cloud: false,
            paused: false,
            keep_awake: false,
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
            name: None,
            summary: None,
            work: None,
            limit: None,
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
