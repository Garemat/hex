//! Maps Claude Code hook payloads onto [`AgentState`].
//!
//! Event names and fields: <https://code.claude.com/docs/en/hooks>.

use hex_protocol::{AgentState, SessionInfo};
use serde_json::Value;

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    /// The visible session info changed.
    pub changed: bool,
    /// The git branch may have changed (turn ended, cwd moved): re-check it.
    pub recheck_repo: bool,
}

/// Update `info` from one hook payload.
pub fn apply(info: &mut SessionInfo, payload: &Value, now: u64) -> Outcome {
    let before = info.clone();
    let str_field = |k: &str| payload.get(k).and_then(Value::as_str);

    if let Some(sid) = str_field("session_id") {
        info.agent_session_id = Some(sid.to_owned());
    }
    if let Some(cwd) = str_field("cwd") {
        info.cwd = Some(cwd.into());
    }

    let attention = |reason: Option<String>| Some(AgentState::NeedsAttention { reason });
    let event = str_field("hook_event_name").unwrap_or_default();
    let recheck_repo =
        info.cwd != before.cwd || matches!(event, "SessionStart" | "Stop" | "CwdChanged");
    let next = match event {
        // Each of these brackets a model API call, so they refresh the cache timer.
        "UserPromptSubmit" | "PreToolUse" | "PostToolUse" | "PostToolUseFailure"
        | "PostToolBatch" | "SubagentStart" | "PreCompact" => {
            info.last_activity_ms = Some(now);
            Some(AgentState::Working)
        }
        "PermissionRequest" => attention(Some(match str_field("tool_name") {
            Some(tool) => format!("permission: {tool}"),
            None => "permission".to_owned(),
        })),
        "Notification" => {
            let message = str_field("message").map(str::to_owned);
            match str_field("notification_type").unwrap_or_default() {
                "permission_prompt" => attention(message.or(Some("permission".into()))),
                "idle_prompt" => Some(AgentState::Idle),
                t if t.starts_with("elicitation") || t == "agent_needs_input" => {
                    attention(message.or(Some("input".into())))
                }
                _ => None,
            }
        }
        "Stop" => {
            info.last_activity_ms = Some(now);
            Some(AgentState::Idle)
        }
        "StopFailure" => attention(Some("error".into())),
        "SessionStart" => Some(AgentState::Idle),
        _ => None,
    };

    if let Some(state) = next
        && info.state != state
    {
        info.state = state;
        info.state_since_ms = now;
    }
    Outcome {
        changed: *info != before,
        recheck_repo,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hex_protocol::SessionId;
    use serde_json::json;

    fn info() -> SessionInfo {
        SessionInfo {
            sandbox: None,
            cloud: false,
            paused: false,
            keep_awake: false,
            id: SessionId::new(),
            spell: "claude".into(),
            title: "claude".into(),
            cwd: None,
            state: AgentState::Starting,
            state_since_ms: 0,
            last_activity_ms: None,
            agent_session_id: None,
            created_ms: 0,
            repo: None,
            usage: None,
            name: None,
            summary: None,
            work: None,
            limit: None,
        }
    }

    #[test]
    fn walks_a_turn() {
        let mut i = info();
        assert_eq!(
            apply(
                &mut i,
                &json!({"hook_event_name": "SessionStart", "session_id": "abc", "cwd": "/w"}),
                1
            ),
            Outcome {
                changed: true,
                recheck_repo: true
            }
        );
        assert_eq!(i.state, AgentState::Idle);
        assert_eq!(i.agent_session_id.as_deref(), Some("abc"));

        let out = apply(&mut i, &json!({"hook_event_name": "UserPromptSubmit"}), 2);
        assert!(!out.recheck_repo);
        assert_eq!(i.state, AgentState::Working);
        assert_eq!(i.last_activity_ms, Some(2));

        apply(
            &mut i,
            &json!({"hook_event_name": "PermissionRequest", "tool_name": "Bash"}),
            3,
        );
        assert_eq!(
            i.state,
            AgentState::NeedsAttention {
                reason: Some("permission: Bash".into())
            }
        );
        assert_eq!(i.state_since_ms, 3);

        apply(&mut i, &json!({"hook_event_name": "PostToolUse"}), 4);
        assert_eq!(i.state, AgentState::Working);

        assert!(apply(&mut i, &json!({"hook_event_name": "Stop"}), 5).recheck_repo);
        assert_eq!(i.state, AgentState::Idle);
        assert_eq!(i.last_activity_ms, Some(5));
    }

    #[test]
    fn unknown_events_change_nothing() {
        let mut i = info();
        assert_eq!(
            apply(&mut i, &json!({"hook_event_name": "FileChanged"}), 1),
            Outcome::default()
        );
        assert_eq!(i.state, AgentState::Starting);
    }
}
