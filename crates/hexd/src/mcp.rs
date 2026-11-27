//! `hexd mcp`: hex's assistant tools as an MCP server over stdio, so MCP
//! clients (Claude Code, for the assistant's "Claude Code" provider) can
//! read sessions. Each call is forwarded to the running hexd as a
//! `RunTool` request; the tools themselves live in `tools.rs`.
//!
//! Tools that act (start a session, send a message) wait for the user to
//! allow them in hex. `hexd mcp --read-only` offers only the read tools.
//! `HEX_MCP_CALLER` names the client on approval cards.
//!
//! Speaks newline-delimited JSON-RPC 2.0: `initialize`, `ping`,
//! `tools/list` and `tools/call`. Notifications are ignored.

use anyhow::Context;
use futures::{SinkExt, StreamExt};
use hex_protocol::{ClientMsg, DaemonMsg, assistant, transport};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

/// The newest MCP version we know; we answer with the client's own when it
/// sends one.
const PROTOCOL: &str = "2025-06-18";

/// What this server offers.
#[derive(Clone, Copy)]
pub struct Scope {
    pub read_only: bool,
    /// For an agent in a team session: only the team tools (`save_plan`),
    /// which act on that session's own folder.
    pub team: bool,
    /// For a second-opinion reviewer: only `save_review`.
    pub review: bool,
}

impl Scope {
    fn tools(self) -> Vec<assistant::ToolSpec> {
        if self.review {
            return assistant::review_specs();
        }
        if self.team {
            // No second_opinion when settings turn the second pass off.
            let second = crate::second::When::load(&["planning", "second_pass"])
                != crate::second::When::Never;
            return assistant::team_specs()
                .into_iter()
                .filter(|t| second || t.name != "second_opinion")
                .collect();
        }
        assistant::specs()
            .into_iter()
            .filter(|t| !self.read_only || assistant::is_read(t.name))
            .collect()
    }

    fn offers(self, tool: &str) -> bool {
        self.tools().iter().any(|t| t.name == tool)
    }
}

pub async fn serve(scope: Scope) -> anyhow::Result<()> {
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut stdout = tokio::io::stdout();
    while let Some(line) = lines.next_line().await? {
        let Ok(msg) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if let Some(reply) = handle(&msg, scope).await {
            stdout.write_all(format!("{reply}\n").as_bytes()).await?;
            stdout.flush().await?;
        }
    }
    Ok(())
}

/// The reply to `msg`, or `None` for a notification.
async fn handle(msg: &Value, scope: Scope) -> Option<Value> {
    let id = msg.get("id").filter(|id| !id.is_null())?.clone();
    let params = &msg["params"];
    let result = match msg["method"].as_str().unwrap_or_default() {
        "initialize" => Ok(json!({
            "protocolVersion": params["protocolVersion"].as_str().unwrap_or(PROTOCOL),
            "capabilities": {"tools": {}},
            "serverInfo": {"name": "hex", "version": env!("CARGO_PKG_VERSION")},
            "instructions": "Read the sessions open in hex: list them, search them, read a session's conversation or terminal.",
        })),
        "ping" => Ok(json!({})),
        "tools/list" => Ok(json!({
            "tools": scope.tools().iter().map(|t| json!({
                "name": t.name, "description": t.description, "inputSchema": t.schema,
            })).collect::<Vec<_>>(),
        })),
        "tools/call" => {
            let name = params["name"].as_str().unwrap_or_default();
            let outcome = if scope.offers(name) {
                call(name, &params["arguments"]).await
            } else {
                Ok((format!("{name} isn't available here"), true))
            };
            let (text, failed) = match outcome {
                Ok(r) => r,
                Err(e) => (format!("{e:#}"), true),
            };
            Ok(json!({"content": [{"type": "text", "text": text}], "isError": failed}))
        }
        other => Err(json!({"code": -32601, "message": format!("unknown method {other}")})),
    };
    Some(match result {
        Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
        Err(error) => json!({"jsonrpc": "2.0", "id": id, "error": error}),
    })
}

/// Run a tool in hexd, over a connection of its own (so the session events
/// hexd broadcasts never pile up between calls).
async fn call(name: &str, input: &Value) -> anyhow::Result<(String, bool)> {
    let (mut reader, mut writer) = transport::connect()
        .await
        .context("hex isn't running (couldn't reach hexd)")?;
    let req = 1;
    let msg = ClientMsg::RunTool {
        req,
        name: name.to_owned(),
        input: input.to_string(),
        caller: std::env::var("HEX_MCP_CALLER").unwrap_or_else(|_| "An MCP client".into()),
        session: std::env::var(hex_protocol::ENV_SESSION_ID)
            .ok()
            .and_then(|id| id.parse().ok()),
    };
    writer.send(transport::encode(&msg)?).await?;
    while let Some(frame) = reader.next().await {
        match transport::decode::<DaemonMsg>(&frame?) {
            Ok(DaemonMsg::ToolOutput {
                req: r,
                output,
                failed,
            }) if r == req => {
                return Ok((output, failed));
            }
            Ok(DaemonMsg::Error {
                req: Some(r),
                message,
            }) if r == req => return Ok((message, true)),
            _ => {}
        }
    }
    anyhow::bail!("hexd closed the connection")
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn handle_all(msg: &Value) -> Option<Value> {
        handle(
            msg,
            Scope {
                read_only: false,
                team: false,
                review: false,
            },
        )
        .await
    }

    #[tokio::test]
    async fn read_only_hides_the_write_tools() {
        let list = handle(
            &json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
            Scope {
                read_only: true,
                team: false,
                review: false,
            },
        )
        .await
        .unwrap();
        let names: Vec<&str> = list["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            [
                "list_sessions",
                "search",
                "read_conversation",
                "read_terminal"
            ]
        );
        let call = handle(
            &json!({"jsonrpc": "2.0", "id": 2, "method": "tools/call", "params": {"name": "send_prompt", "arguments": {}}}),
            Scope { read_only: true, team: false, review: false },
        )
        .await
        .unwrap();
        assert_eq!(call["result"]["isError"], true);
    }

    #[tokio::test]
    async fn answers_the_handshake_and_lists_tools() {
        let init = handle_all(&json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {"protocolVersion": "2025-03-26", "capabilities": {}}}))
        .await
        .unwrap();
        assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
        assert!(
            handle_all(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
                .await
                .is_none()
        );
        let list = handle_all(&json!({"jsonrpc": "2.0", "id": "a", "method": "tools/list"}))
            .await
            .unwrap();
        let names: Vec<&str> = list["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["name"].as_str().unwrap())
            .collect();
        assert_eq!(
            names,
            [
                "list_sessions",
                "search",
                "read_conversation",
                "read_terminal",
                "show_session",
                "cast_session",
                "build_from_plan",
                "send_prompt"
            ]
        );
        assert_eq!(list["id"], "a");
        let bad = handle_all(&json!({"jsonrpc": "2.0", "id": 2, "method": "resources/list"}))
            .await
            .unwrap();
        assert_eq!(bad["error"]["code"], -32601);
    }
}
