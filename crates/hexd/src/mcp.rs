//! `hexd mcp`: hex's assistant tools as an MCP server over stdio, so MCP
//! clients (Claude Code, for the assistant's "Claude Code" provider) can
//! read sessions. Each call is forwarded to the running hexd as a
//! `RunTool` request; the tools themselves live in `tools.rs`.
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

pub async fn serve() -> anyhow::Result<()> {
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    let mut stdout = tokio::io::stdout();
    while let Some(line) = lines.next_line().await? {
        let Ok(msg) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if let Some(reply) = handle(&msg).await {
            stdout.write_all(format!("{reply}\n").as_bytes()).await?;
            stdout.flush().await?;
        }
    }
    Ok(())
}

/// The reply to `msg`, or `None` for a notification.
async fn handle(msg: &Value) -> Option<Value> {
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
            "tools": assistant::specs().iter().map(|t| json!({
                "name": t.name, "description": t.description, "inputSchema": t.schema,
            })).collect::<Vec<_>>(),
        })),
        "tools/call" => {
            let name = params["name"].as_str().unwrap_or_default();
            let (text, failed) = match call(name, &params["arguments"]).await {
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

    #[tokio::test]
    async fn answers_the_handshake_and_lists_tools() {
        let init = handle(&json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": {"protocolVersion": "2025-03-26", "capabilities": {}}}))
        .await
        .unwrap();
        assert_eq!(init["result"]["protocolVersion"], "2025-03-26");
        assert!(
            handle(&json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
                .await
                .is_none()
        );
        let list = handle(&json!({"jsonrpc": "2.0", "id": "a", "method": "tools/list"}))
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
        assert_eq!(list["id"], "a");
        let bad = handle(&json!({"jsonrpc": "2.0", "id": 2, "method": "resources/list"}))
            .await
            .unwrap();
        assert_eq!(bad["error"]["code"], -32601);
    }
}
