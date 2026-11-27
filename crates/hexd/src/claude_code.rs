//! The assistant's "Claude Code" provider: Claude Code run headless
//! (`claude -p`) with the user's own login, so no API key is needed. Its
//! answers count toward the user's Claude plan.
//!
//! One `claude` process holds the conversation, fed questions as
//! stream-json. It gets none of its own tools, only hex's, from `hexd mcp`,
//! and the assistant's system prompt in place of Claude Code's. It runs in a
//! folder of its own and saves no session, so it stays out of
//! `~/.claude/projects` and out of hex's search.

use hex_protocol::{DaemonMsg, SessionInfo, assistant};
use serde_json::{Value, json};
use std::{path::PathBuf, process::Stdio, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::{Mutex, Notify, mpsc},
};

const MCP_PREFIX: &str = "mcp__hex__";
const TEST_TIMEOUT: Duration = Duration::from_secs(90);

pub struct ClaudeCode {
    /// hexd's socket, for `hexd mcp` to reach it.
    socket: String,
    process: Mutex<Option<Process>>,
    stop: Notify,
}

struct Process {
    /// Killed when dropped.
    _child: Child,
    stdin: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
    stderr: Arc<parking_lot::Mutex<String>>,
    /// Model and system prompt it was started with.
    with: String,
}

/// Where the process runs: an empty folder of hex's own.
fn workdir() -> PathBuf {
    let dir = dirs::data_local_dir()
        .unwrap_or_else(std::env::temp_dir)
        .join("hex")
        .join("assistant");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// `claude` with what every run shares: no built-in tools, and no MCP
/// servers or saved session of its own.
fn claude(model: &str, system: &str) -> Command {
    let program = if cfg!(windows) && which_cmd() {
        "claude.cmd"
    } else {
        "claude"
    };
    let mut cmd = Command::new(program);
    cmd.args(["-p", "--model", model, "--system-prompt", system])
        .args([
            "--tools",
            "",
            "--strict-mcp-config",
            "--no-session-persistence",
        ])
        .current_dir(workdir())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    cmd
}

/// On Windows an npm install leaves `claude.cmd` rather than `claude.exe`.
fn which_cmd() -> bool {
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    let dirs: Vec<PathBuf> = std::env::split_paths(&path).collect();
    !dirs.iter().any(|d| d.join("claude.exe").exists())
        && dirs.iter().any(|d| d.join("claude.cmd").exists())
}

/// This hexd's binary, for `hexd mcp`. Once the file is replaced (a
/// rebuild or an update), Linux reports the running one as
/// "<path> (deleted)"; the new binary at the path speaks the same tools.
pub fn hexd_exe() -> std::io::Result<PathBuf> {
    let exe = std::env::current_exe()?;
    Ok(
        match exe.to_str().and_then(|s| s.strip_suffix(" (deleted)")) {
            Some(path) => PathBuf::from(path),
            None => exe,
        },
    )
}

fn spawn_error(e: &std::io::Error) -> String {
    if e.kind() == std::io::ErrorKind::NotFound {
        "Claude Code isn't installed where hexd can find it (no `claude` on its PATH). Install it, or pick another provider in Settings.".into()
    } else {
        format!("Couldn't start Claude Code: {e}")
    }
}

impl Process {
    fn start(model: &str, system: &str, socket: &str) -> Result<Self, String> {
        let hexd = hexd_exe().map_err(|e| e.to_string())?;
        let mcp = json!({"mcpServers": {"hex": {
            "type": "stdio",
            "command": hexd,
            "args": ["mcp"],
            "env": {"HEX_SOCKET": socket, "HEX_MCP_CALLER": "Ask hex (Claude Code)"},
        }}});
        let mut child = claude(model, system)
            .args([
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
            ])
            .args(["--verbose", "--include-partial-messages"])
            .args([
                "--mcp-config",
                &mcp.to_string(),
                "--allowedTools",
                "mcp__hex",
            ])
            .spawn()
            .map_err(|e| spawn_error(&e))?;
        let stdin = child.stdin.take().ok_or("no stdin")?;
        let stdout = child.stdout.take().ok_or("no stdout")?;
        let stderr = Arc::new(parking_lot::Mutex::new(String::new()));
        if let Some(err) = child.stderr.take() {
            let keep = stderr.clone();
            tokio::spawn(async move {
                let mut lines = BufReader::new(err).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    let mut s = keep.lock();
                    s.push_str(&line);
                    s.push('\n');
                    if s.len() > 4000 {
                        let mut cut = s.len() - 2000;
                        while !s.is_char_boundary(cut) {
                            cut += 1;
                        }
                        *s = s[cut..].to_owned();
                    }
                }
            });
        }
        Ok(Self {
            _child: child,
            stdin,
            lines: BufReader::new(stdout).lines(),
            stderr,
            with: format!("{model}\n{system}"),
        })
    }

    fn exited(&self) -> String {
        let err = self.stderr.lock();
        let tail = err.trim().lines().last().unwrap_or("");
        if tail.is_empty() {
            "Claude Code stopped unexpectedly.".into()
        } else {
            format!("Claude Code stopped: {tail}")
        }
    }
}

/// What one line of Claude Code's output means for the panel.
#[derive(Debug, PartialEq)]
enum Line {
    /// An event for the panel (`{"kind": ...}`).
    Event(Value),
    /// The answer is over: `Ok(end)` or an error to show.
    Result(Result<String, String>),
    Nothing,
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

impl ClaudeCode {
    pub fn new(socket: String) -> Self {
        Self {
            socket,
            process: Mutex::default(),
            stop: Notify::new(),
        }
    }

    /// Answer `text` in the conversation (starting one, or a new one when
    /// the model or system prompt changed), sending progress as
    /// `ClaudeEvent`s for `ask`. Returns how the answer ended.
    pub async fn ask(
        &self,
        ask: u64,
        model: &str,
        system: &str,
        text: &str,
        sessions: impl Fn() -> Vec<SessionInfo>,
        tx: &mpsc::UnboundedSender<DaemonMsg>,
    ) -> Result<String, String> {
        let mut slot = self
            .process
            .try_lock()
            .map_err(|_| "Claude Code is still answering.".to_string())?;
        if slot
            .as_ref()
            .is_none_or(|p| p.with != format!("{model}\n{system}"))
        {
            *slot = Some(Process::start(model, system, &self.socket)?);
        }
        let process = slot.as_mut().expect("just started");
        let message = json!({"type": "user", "message": {"role": "user", "content": text}});
        let sent = async {
            process
                .stdin
                .write_all(format!("{message}\n").as_bytes())
                .await?;
            process.stdin.flush().await
        };
        if sent.await.is_err() {
            let why = process.exited();
            *slot = None;
            return Err(why);
        }

        let stopped = self.stop.notified();
        tokio::pin!(stopped);
        let result = loop {
            let line = tokio::select! {
                line = process.lines.next_line() => line,
                () = &mut stopped => break Err("Stopped.".to_string()),
            };
            let Ok(Some(line)) = line else {
                break Err(process.exited());
            };
            let infos = sessions();
            for item in parse(&line, &infos) {
                match item {
                    Line::Event(event) => {
                        let _ = tx.send(DaemonMsg::ClaudeEvent {
                            ask,
                            event: event.to_string(),
                        });
                    }
                    Line::Result(r) => return r,
                    Line::Nothing => {}
                }
            }
        };
        // Stopped or broken: the conversation is over.
        *slot = None;
        result
    }

    /// Stop the answer in progress and end the conversation.
    pub fn stop(&self) {
        self.stop.notify_waiters();
        if let Ok(mut slot) = self.process.try_lock() {
            *slot = None;
        }
    }

    /// One tiny prompt in a separate process; returns the answer.
    pub async fn test(model: &str) -> Result<String, String> {
        let mut cmd = claude(
            model,
            "You are a connection test. Follow the instruction exactly.",
        );
        cmd.args([
            "--output-format",
            "json",
            "Reply with the single word: ready",
        ])
        .stdin(Stdio::null());
        let out = tokio::time::timeout(TEST_TIMEOUT, cmd.output())
            .await
            .map_err(|_| "Claude Code didn't answer within 90 seconds.".to_string())?
            .map_err(|e| spawn_error(&e))?;
        let stdout = String::from_utf8_lossy(&out.stdout);
        match parse(stdout.trim(), &[]).pop() {
            Some(Line::Result(Ok(_))) => Ok(serde_json::from_str::<Value>(stdout.trim())
                .ok()
                .and_then(|v| v["result"].as_str().map(str::to_owned))
                .unwrap_or_default()),
            Some(Line::Result(Err(e))) => Err(e),
            _ => {
                let err = String::from_utf8_lossy(&out.stderr);
                Err(format!(
                    "Claude Code didn't answer: {}",
                    err.trim().lines().last().unwrap_or("no output")
                ))
            }
        }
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
