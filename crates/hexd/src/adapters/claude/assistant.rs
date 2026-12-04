//! hex's assistant on Claude Code: one `claude -p` process holds the
//! conversation, fed questions as stream-json, with none of Claude Code's
//! tools, only hex's, the assistant's system prompt in place of Claude
//! Code's, and no saved session (so it stays out of `~/.claude/projects`
//! and hex's search).

use super::Claude;
use crate::adapters::{Ask, Assistant, Line};
use hex_protocol::{SessionInfo, assistant};
use serde_json::{Value, json};

const MCP_PREFIX: &str = "mcp__hex__";

/// What every run shares: the model, the system prompt, no built-in tools,
/// no MCP servers but hex's, no saved session.
fn base(model: &str, system: &str) -> Vec<String> {
    let mut args = vec!["-p".to_owned()];
    if !model.is_empty() {
        args.extend(["--model".to_owned(), model.to_owned()]);
    }
    args.extend(
        [
            "--system-prompt",
            system,
            "--tools",
            "",
            "--strict-mcp-config",
            "--no-session-persistence",
        ]
        .map(str::to_owned),
    );
    args
}

impl Assistant for Claude {
    fn persistent(&self) -> bool {
        true
    }

    fn default_model(&self) -> &'static str {
        "haiku"
    }

    fn ask_args(
        &self,
        ask: &Ask,
        _conversation: Option<&str>,
        _question: Option<&str>,
    ) -> Vec<String> {
        let mcp = json!({"mcpServers": {"hex": {
            "type": "stdio",
            "command": ask.hexd,
            "args": ["mcp"],
            "env": {"HEX_SOCKET": ask.socket, "HEX_MCP_CALLER": "Ask hex (Claude Code)"},
        }}});
        let mut args = base(ask.model, ask.system);
        args.extend(
            [
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--verbose",
                "--include-partial-messages",
                "--mcp-config",
                &mcp.to_string(),
                "--allowedTools",
                "mcp__hex",
            ]
            .map(str::to_owned),
        );
        args
    }

    fn question(&self, text: &str) -> String {
        let message = json!({"type": "user", "message": {"role": "user", "content": text}});
        format!("{message}\n")
    }

    fn parse(&self, line: &str, sessions: &[SessionInfo]) -> Vec<Line> {
        parse(line, sessions)
    }

    fn test_args(&self, model: &str) -> Vec<String> {
        let mut args = base(
            model,
            "You are a connection test. Follow the instruction exactly.",
        );
        args.extend(["--output-format".to_owned(), "json".to_owned()]);
        args
    }

    fn test_answer(&self, stdout: &str) -> Result<String, String> {
        match parse(stdout.trim(), &[]).pop() {
            Some(Line::Result(Ok(_))) => Ok(serde_json::from_str::<Value>(stdout.trim())
                .ok()
                .and_then(|v| v["result"].as_str().map(str::to_owned))
                .unwrap_or_default()),
            Some(Line::Result(Err(e))) => Err(e),
            _ => Err("Claude Code didn't answer".into()),
        }
    }
}

fn parse(line: &str, sessions: &[SessionInfo]) -> Vec<Line> {
    let Ok(v) = serde_json::from_str::<Value>(line) else {
        return vec![];
    };
    match v["type"].as_str().unwrap_or_default() {
        "stream_event" => {
            let e = &v["event"];
            if e["type"] == "content_block_delta" && e["delta"]["type"] == "text_delta" {
                let text = e["delta"]["text"].as_str().unwrap_or_default();
                return vec![Line::Event(json!({"kind": "text", "text": text}))];
            }
            vec![]
        }
        // Whole messages: tool calls from Claude, tool results back to it.
        "assistant" | "user" => v["message"]["content"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|block| match block["type"].as_str().unwrap_or_default() {
                "tool_use" => {
                    let name = block["name"].as_str().unwrap_or_default();
                    let name = name.strip_prefix(MCP_PREFIX).unwrap_or(name);
                    Line::Event(json!({
                        "kind": "tool",
                        "id": block["id"],
                        "summary": assistant::describe(name, &block["input"], sessions),
                    }))
                }
                "tool_result" => Line::Event(json!({
                    "kind": "tool_done",
                    "id": block["tool_use_id"],
                    "failed": block["is_error"] == true,
                })),
                _ => Line::Nothing,
            })
            .collect(),
        // Without hex's tools Claude would answer blind; stop instead.
        "system" if v["subtype"] == "init" => {
            let hex = v["mcp_servers"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|s| s["name"] == "hex");
            match hex.and_then(|s| s["status"].as_str()) {
                Some("connected" | "pending") => vec![],
                status => vec![Line::Result(Err(format!(
                    "Claude Code couldn't start hex's tools ({}). Restart hexd and try again.",
                    status.unwrap_or("not loaded")
                )))],
            }
        }
        "result" => {
            let ok = v["is_error"] != true && v["subtype"] == "success";
            vec![Line::Result(if ok {
                Ok(match v["stop_reason"].as_str() {
                    Some("max_tokens") => "length",
                    Some("refusal") => "refused",
                    _ => "done",
                }
                .to_owned())
            } else {
                let why = v["result"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(|| {
                        v["subtype"]
                            .as_str()
                            .unwrap_or("unknown error")
                            .replace('_', " ")
                    });
                Err(format!("Claude Code: {why}"))
            })]
        }
        _ => vec![],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_claude_code_stream_json() {
        let text = r#"{"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Two"}}}"#;
        assert_eq!(
            parse(text, &[]),
            vec![Line::Event(json!({"kind": "text", "text": "Two"}))]
        );

        let call = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"t1","name":"mcp__hex__search","input":{"query":"lunachron"}}]}}"#;
        assert_eq!(
            parse(call, &[]),
            vec![Line::Event(
                json!({"kind": "tool", "id": "t1", "summary": "Searched “lunachron”"})
            )]
        );
        let done = r#"{"type":"user","message":{"content":[{"tool_use_id":"t1","type":"tool_result","content":[]}]}}"#;
        assert_eq!(
            parse(done, &[]),
            vec![Line::Event(
                json!({"kind": "tool_done", "id": "t1", "failed": false})
            )]
        );

        let ok = r#"{"type":"result","subtype":"success","is_error":false,"stop_reason":"end_turn","result":"Two."}"#;
        assert_eq!(parse(ok, &[]), vec![Line::Result(Ok("done".into()))]);
        let err = r#"{"type":"result","subtype":"success","is_error":true,"result":"Not logged in · Please run /login"}"#;
        assert_eq!(
            parse(err, &[]),
            vec![Line::Result(Err(
                "Claude Code: Not logged in · Please run /login".into()
            ))]
        );
        // Partial assistant text arrives as stream events; the whole message is skipped.
        let whole = r#"{"type":"assistant","message":{"content":[{"type":"text","text":"Two"}]}}"#;
        assert_eq!(parse(whole, &[]), vec![Line::Nothing]);
        assert!(parse("not json", &[]).is_empty());

        let init = |status: &str| {
            format!(
                r#"{{"type":"system","subtype":"init","mcp_servers":[{{"name":"hex","status":"{status}"}}]}}"#
            )
        };
        assert!(parse(&init("connected"), &[]).is_empty());
        assert!(matches!(
            parse(&init("failed"), &[])[..],
            [Line::Result(Err(_))]
        ));
    }
}
