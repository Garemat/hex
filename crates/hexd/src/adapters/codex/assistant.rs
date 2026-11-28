//! hex's assistant on Codex: each question is one `codex exec --json` run
//! that resumes the conversation's thread (`codex exec resume <id>`), with
//! a read-only sandbox, the assistant's instructions as developer
//! instructions, and hex's tools from `hexd mcp`. Codex doesn't pass its own
//! environment to MCP servers, so hexd's socket goes in explicitly.

use super::Codex;
use crate::adapters::{Ask, Assistant, Line};
use hex_protocol::{SessionInfo, assistant};
use serde_json::{Value, json};

fn toml_str(s: &str) -> String {
    toml::Value::String(s.to_owned()).to_string()
}

impl Assistant for Codex {
    fn persistent(&self) -> bool {
        false
    }

    fn ask_args(
        &self,
        ask: &Ask,
        conversation: Option<&str>,
        question: Option<&str>,
    ) -> Vec<String> {
        let mut args: Vec<String> = vec!["exec".into()];
        if let Some(id) = conversation {
            args.extend(["resume".to_owned(), id.to_owned()]);
        }
        args.extend(["--json", "--skip-git-repo-check"].map(str::to_owned));
        if !ask.model.is_empty() {
            args.extend(["-m".to_owned(), ask.model.to_owned()]);
        }
        let c = |v: String| ["-c".to_owned(), v];
        args.extend(c(r#"sandbox_mode="read-only""#.to_owned()));
        args.extend(c(format!(
            "developer_instructions={}",
            toml_str(ask.system)
        )));
        args.extend(c(format!(
            "mcp_servers.hex.command={}",
            toml_str(&ask.hexd.to_string_lossy())
        )));
        args.extend(c(r#"mcp_servers.hex.args=["mcp"]"#.to_owned()));
        args.extend(c(format!(
            "mcp_servers.hex.env={{ HEX_SOCKET = {}, HEX_MCP_CALLER = \"Ask hex (Codex)\" }}",
            toml_str(ask.socket)
        )));
        // hex asks the user itself before any tool that acts.
        for t in assistant::specs() {
            args.extend(c(format!(
                "mcp_servers.hex.tools.{}.approval_mode=\"approve\"",
                t.name
            )));
        }
        // An approval can wait for the user; Codex's default is 60s.
        args.extend(c("mcp_servers.hex.tool_timeout_sec=1200".to_owned()));
        if let Some(q) = question {
            args.push(q.to_owned());
        }
        args
    }

    fn parse(&self, line: &str, sessions: &[SessionInfo]) -> Vec<Line> {
        parse(line, sessions)
    }

    fn test_args(&self, model: &str) -> Vec<String> {
        let mut args: Vec<String> = [
            "exec",
            "--json",
            "--skip-git-repo-check",
            "--ephemeral",
            "-s",
            "read-only",
        ]
        .map(str::to_owned)
        .into();
        if !model.is_empty() {
            args.extend(["-m".to_owned(), model.to_owned()]);
        }
        args
    }

    fn test_answer(&self, stdout: &str) -> Result<String, String> {
        let mut answer = None;
        for line in stdout.lines() {
            for item in parse(line, &[]) {
                match item {
                    Line::Event(e) if e["kind"] == "text" => {
                        answer = e["text"].as_str().map(|t| t.trim().to_owned());
                    }
                    Line::Result(Err(e)) => return Err(e),
                    _ => {}
                }
            }
        }
        answer.ok_or_else(|| "Codex didn't answer".into())
    }
}

/// One line of `codex exec --json`.
fn parse(line: &str, sessions: &[SessionInfo]) -> Vec<Line> {
    let Ok(v) = serde_json::from_str::<Value>(line) else {
        return vec![];
    };
    let item = &v["item"];
    let tool_call = item["type"] == "mcp_tool_call";
    match v["type"].as_str().unwrap_or_default() {
        "thread.started" => v["thread_id"]
            .as_str()
            .map(|id| vec![Line::Conversation(id.to_owned())])
            .unwrap_or_default(),
        // Codex gives whole messages; a turn can have several (one before
        // its tool calls, one after).
        "item.completed" if item["type"] == "agent_message" => {
            let text = item["text"].as_str().unwrap_or_default().trim();
            if text.is_empty() {
                vec![]
            } else {
                vec![Line::Event(
                    json!({"kind": "text", "text": format!("{text}\n\n")}),
                )]
            }
        }
        "item.started" if tool_call => {
            let name = item["tool"].as_str().unwrap_or_default();
            vec![Line::Event(json!({
                "kind": "tool",
                "id": item["id"],
                "summary": assistant::describe(name, &item["arguments"], sessions),
            }))]
        }
        "item.completed" if tool_call => {
            let failed = item["status"] == "failed" || !item["error"].is_null();
            let mut event = json!({"kind": "tool_done", "id": item["id"], "failed": failed});
            if failed {
                event["error"] = item["result"]["content"][0]["text"]
                    .as_str()
                    .or(item["error"]["message"].as_str())
                    .unwrap_or("failed")
                    .into();
            }
            vec![Line::Event(event)]
        }
        "turn.completed" => vec![Line::Result(Ok("done".into()))],
        "turn.failed" | "error" => {
            let why = v["error"]["message"]
                .as_str()
                .or(v["message"].as_str())
                .unwrap_or("it stopped");
            vec![Line::Result(Err(format!("Codex: {why}")))]
        }
        _ => vec![],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_codex_exec_json() {
        assert_eq!(
            parse(r#"{"type":"thread.started","thread_id":"t-1"}"#, &[]),
            vec![Line::Conversation("t-1".into())]
        );
        let call = r#"{"type":"item.started","item":{"id":"item_1","type":"mcp_tool_call","server":"hex","tool":"search","arguments":{"query":"lunachron"},"status":"in_progress"}}"#;
        assert_eq!(
            parse(call, &[]),
            vec![Line::Event(
                json!({"kind": "tool", "id": "item_1", "summary": "Searched “lunachron”"})
            )]
        );
        let failed = r#"{"type":"item.completed","item":{"id":"item_1","type":"mcp_tool_call","tool":"search","result":{"content":[{"type":"text","text":"hex isn't running"}]},"error":null,"status":"failed"}}"#;
        assert_eq!(
            parse(failed, &[]),
            vec![Line::Event(
                json!({"kind": "tool_done", "id": "item_1", "failed": true, "error": "hex isn't running"})
            )]
        );
        let said = r#"{"type":"item.completed","item":{"id":"item_3","type":"agent_message","text":"Two sessions."}}"#;
        assert_eq!(
            parse(said, &[]),
            vec![Line::Event(
                json!({"kind": "text", "text": "Two sessions.\n\n"})
            )]
        );
        assert_eq!(
            parse(r#"{"type":"turn.completed","usage":{}}"#, &[]),
            vec![Line::Result(Ok("done".into()))]
        );
        assert!(matches!(
            parse(r#"{"type":"turn.failed","error":{"message":"quota"}}"#, &[])[..],
            [Line::Result(Err(_))]
        ));
        assert_eq!(
            Codex.test_answer("{\"type\":\"item.completed\",\"item\":{\"type\":\"agent_message\",\"text\":\"ready\"}}\n"),
            Ok("ready".into())
        );
    }

    #[test]
    fn each_question_resumes_the_thread() {
        let ask = Ask {
            hexd: std::path::Path::new("/bin/hexd"),
            socket: "/run/hex.sock",
            model: "",
            system: "Be brief.",
        };
        let first = Codex.ask_args(&ask, None, Some("How many?"));
        assert_eq!(first[..3], ["exec", "--json", "--skip-git-repo-check"]);
        assert_eq!(first.last().unwrap(), "How many?");
        let next = Codex.ask_args(&ask, Some("t-1"), Some("And now?"));
        assert_eq!(next[..3], ["exec", "resume", "t-1"]);
        // Every -c value parses as TOML.
        for pair in next.windows(2).filter(|w| w[0] == "-c").map(|w| &w[1]) {
            let (_, value) = pair.split_once('=').unwrap();
            toml::from_str::<toml::Value>(&format!("v = {value}"))
                .unwrap_or_else(|e| panic!("{pair}: {e}"));
        }
    }
}
