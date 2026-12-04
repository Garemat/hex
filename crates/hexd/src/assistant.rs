//! hex's assistant on an agent tool (Claude Code, Codex) with the user's
//! own login, so no API key is needed; its answers count toward that
//! tool's plan. The tool's adapter says how (see `adapters::Assistant`):
//! one process holding the conversation, or a process per question that
//! resumes it. Either way the tool gets only hex's tools, from `hexd mcp`,
//! and runs in a folder of hex's own.

use crate::adapters::{Ask, Line, Tool};
use hex_protocol::{DaemonMsg, SessionInfo};
use std::{path::PathBuf, process::Stdio, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines},
    process::{Child, ChildStdin, ChildStdout, Command},
    sync::{Mutex, Notify, mpsc},
};

const TEST_TIMEOUT: Duration = Duration::from_secs(90);
const TEST_PROMPT: &str = "Reply with the single word: ready";

pub struct Assistant {
    /// hexd's socket, for `hexd mcp` to reach it.
    socket: String,
    conversation: Mutex<Option<Conversation>>,
    stop: Notify,
}

struct Conversation {
    /// Tool, model and system prompt it was started with: a change starts
    /// a new one.
    with: String,
    /// A persistent tool's process, fed each question.
    process: Option<Process>,
    /// A per-question tool's id for the conversation, to resume it.
    id: Option<String>,
}

struct Process {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: Lines<BufReader<ChildStdout>>,
    stderr: Arc<parking_lot::Mutex<String>>,
}

/// Where the tool runs: an empty folder of hex's own.
pub(crate) fn workdir() -> PathBuf {
    let dir = crate::workspace::state_dir()
        .unwrap_or_else(|| std::env::temp_dir().join("hex"))
        .join("assistant");
    let _ = std::fs::create_dir_all(&dir);
    dir
}

/// The program for a spell's `cmd`. On Windows an npm install leaves
/// `<name>.cmd` rather than `<name>.exe`.
pub(crate) fn program(cmd: &str) -> String {
    if cfg!(windows)
        && !cmd.contains(['/', '\\', '.'])
        && let Some(path) = std::env::var_os("PATH")
    {
        let dirs: Vec<PathBuf> = std::env::split_paths(&path).collect();
        let has = |ext: &str| dirs.iter().any(|d| d.join(format!("{cmd}.{ext}")).exists());
        if !has("exe") && has("cmd") {
            return format!("{cmd}.cmd");
        }
    }
    cmd.to_owned()
}

fn spawn_error(tool: &dyn Tool, cmd: &str, e: &std::io::Error) -> String {
    if e.kind() == std::io::ErrorKind::NotFound {
        format!(
            "{} isn't installed where hexd can find it (no `{cmd}` on its PATH). Install it, or pick another tool in Settings.",
            tool.name()
        )
    } else {
        format!("Couldn't start {}: {e}", tool.name())
    }
}

impl Process {
    fn start(tool: &dyn Tool, cmd: &str, args: &[String], stdin: bool) -> Result<Self, String> {
        let mut child = Command::new(program(cmd))
            .args(args)
            .current_dir(workdir())
            .stdin(if stdin { Stdio::piped() } else { Stdio::null() })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| spawn_error(tool, cmd, &e))?;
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
            stdin: child.stdin.take(),
            child,
            lines: BufReader::new(stdout).lines(),
            stderr,
        })
    }

    fn exited(&self, tool: &dyn Tool) -> String {
        let err = self.stderr.lock();
        match err.trim().lines().last().unwrap_or("") {
            "" => format!("{} stopped unexpectedly.", tool.name()),
            tail => format!("{} stopped: {tail}", tool.name()),
        }
    }
}

/// What a question needs from the daemon.
pub struct Question<'a> {
    pub ask: u64,
    pub tool: &'static dyn Tool,
    /// The spell's `cmd` for the tool.
    pub cmd: &'a str,
    pub model: &'a str,
    pub system: &'a str,
    pub text: &'a str,
}

impl Assistant {
    pub fn new(socket: String) -> Self {
        Self {
            socket,
            conversation: Mutex::default(),
            stop: Notify::new(),
        }
    }

    /// Answer a question in the conversation (starting one, or a new one
    /// when the tool, model or system prompt changed), sending progress as
    /// `AgentEvent`s. Returns how the answer ended.
    pub async fn ask(
        &self,
        q: Question<'_>,
        sessions: impl Fn() -> Vec<SessionInfo>,
        tx: &mpsc::UnboundedSender<DaemonMsg>,
    ) -> Result<String, String> {
        let tool = q.tool;
        let runs = tool
            .assistant()
            .ok_or_else(|| format!("{} can't run hex's assistant", tool.name()))?;
        let mut slot = self
            .conversation
            .try_lock()
            .map_err(|_| "The assistant is still answering.".to_string())?;
        let model = if q.model.is_empty() {
            runs.default_model()
        } else {
            q.model
        };
        let with = format!("{}\n{model}\n{}", tool.id(), q.system);
        if slot.as_ref().is_none_or(|c| c.with != with) {
            *slot = Some(Conversation {
                with,
                process: None,
                id: None,
            });
        }
        let conversation = slot.as_mut().expect("just set");
        let hexd = crate::adapters::hexd_exe().map_err(|e| e.to_string())?;
        let ask = Ask {
            hexd: &hexd,
            socket: &self.socket,
            model,
            system: q.system,
        };

        // A persistent tool: start (once) and feed it the question; else a
        // process for this question.
        let mut turn = None;
        let process = if runs.persistent() {
            if conversation.process.is_none() {
                let args = runs.ask_args(&ask, None, None);
                conversation.process = Some(Process::start(tool, q.cmd, &args, true)?);
            }
            let process = conversation.process.as_mut().expect("just started");
            let line = runs.question(q.text);
            let sent = async {
                let stdin = process
                    .stdin
                    .as_mut()
                    .ok_or(std::io::ErrorKind::BrokenPipe)?;
                stdin.write_all(line.as_bytes()).await?;
                stdin.flush().await
            };
            if sent.await.is_err() {
                let why = process.exited(tool);
                *slot = None;
                return Err(why);
            }
            process
        } else {
            let args = runs.ask_args(&ask, conversation.id.as_deref(), Some(q.text));
            turn.insert(Process::start(tool, q.cmd, &args, false)?)
        };

        let stopped = self.stop.notified();
        tokio::pin!(stopped);
        let mut found_id = None;
        let result = loop {
            let line = tokio::select! {
                line = process.lines.next_line() => line,
                () = &mut stopped => break Err("Stopped.".to_string()),
            };
            let Ok(Some(line)) = line else {
                // Out of output: a per-question process ends here.
                let _ = process.child.wait().await;
                break Err(process.exited(tool));
            };
            let infos = sessions();
            let mut done = None;
            for item in runs.parse(&line, &infos) {
                match item {
                    Line::Event(event) => {
                        let _ = tx.send(DaemonMsg::AgentEvent {
                            ask: q.ask,
                            event: event.to_string(),
                        });
                    }
                    Line::Conversation(id) => found_id = Some(id),
                    Line::Result(r) => done = Some(r),
                    Line::Nothing => {}
                }
            }
            if let Some(r) = done {
                break r;
            }
        };
        match (&result, runs.persistent()) {
            (Ok(_), false) => {
                if let Some(id) = found_id {
                    conversation.id = Some(id);
                }
            }
            (Ok(_), true) => {}
            // Stopped or broken: the conversation is over.
            (Err(_), _) => *slot = None,
        }
        result
    }

    /// Stop the answer in progress and end the conversation.
    pub fn stop(&self) {
        self.stop.notify_waiters();
        if let Ok(mut slot) = self.conversation.try_lock() {
            *slot = None;
        }
    }

    /// One tiny prompt in a separate process; returns the answer.
    pub async fn test(tool: &'static dyn Tool, cmd: &str, model: &str) -> Result<String, String> {
        let runs = tool
            .assistant()
            .ok_or_else(|| format!("{} can't run hex's assistant", tool.name()))?;
        let model = if model.is_empty() {
            runs.default_model()
        } else {
            model
        };
        let mut args = runs.test_args(model);
        args.push(TEST_PROMPT.into());
        let out = tokio::time::timeout(
            TEST_TIMEOUT,
            Command::new(program(cmd))
                .args(&args)
                .current_dir(workdir())
                .stdin(Stdio::null())
                .kill_on_drop(true)
                .output(),
        )
        .await
        .map_err(|_| format!("{} didn't answer within 90 seconds.", tool.name()))?
        .map_err(|e| spawn_error(tool, cmd, &e))?;
        runs.test_answer(&String::from_utf8_lossy(&out.stdout))
            .map_err(|e| {
                let err = String::from_utf8_lossy(&out.stderr);
                match err.trim().lines().last() {
                    Some(tail) if !e.contains(':') => format!("{e}: {tail}"),
                    _ => e,
                }
            })
    }
}
