//! hex-chat: talk to a hosted agent behind an OpenAI-compatible endpoint
//! from a terminal, and let it act on this machine with your approval
//! (docs/CHAT.md).
//!
//! The endpoint comes from `OPENAI_BASE_URL`, `OPENAI_API_KEY` and
//! `OPENAI_MODEL`, which hex sets for a spell's `endpoint`.

mod store;
mod tools;

use hex_llm::{Api, Client, Stop};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::io::{IsTerminal, Read, Write};
use tokio::io::AsyncBufReadExt;
use tokio::sync::mpsc;
use tools::{Call, Kind, Project};

const DEFAULT_SYSTEM: &str = "You're talking with a developer in a terminal, through hex-chat. \
Answer conversationally and keep replies readable in a terminal (short paragraphs, plain Markdown). \
When a request needs their machine (their code, files, or running something), use the local tools: \
reads and searches inside the project need no approval; writing, editing and running commands ask \
the developer first, and they may say no. Don't act on their machine unless the request needs it.";

/// Tool calls the agent may chain for one message before hex-chat stops it.
const MAX_STEPS: usize = 60;

const HELP: &str = "\
Commands:
  /file <path>   attach a file to your next message
  /new           start a new conversation
  /help          this list
  /quit          leave (or Ctrl-D)
End a line with \\ to keep typing on the next one. Ctrl-C stops a reply or a command.";

struct Args {
    session: Option<String>,
    model: Option<String>,
    prompt: Vec<String>,
}

fn args() -> Result<Args, String> {
    let mut out = Args {
        session: None,
        model: None,
        prompt: Vec::new(),
    };
    let mut it = std::env::args().skip(1);
    while let Some(a) = it.next() {
        match a.as_str() {
            "--session" => out.session = Some(it.next().ok_or("--session needs an id")?),
            "--model" | "-m" => out.model = Some(it.next().ok_or("--model needs a name")?),
            "-h" | "--help" => {
                println!(
                    "hex-chat [--session ID] [--model NAME] [MESSAGE…]\n\n\
                     Talks to the agent at $OPENAI_BASE_URL (key $OPENAI_API_KEY, model $OPENAI_MODEL).\n\
                     Piped input goes with the first message.\n\n{HELP}"
                );
                std::process::exit(0);
            }
            "--version" => {
                println!("hex-chat {}", env!("CARGO_PKG_VERSION"));
                std::process::exit(0);
            }
            _ => out.prompt.push(a),
        }
    }
    Ok(out)
}

/// hex's OSC 7501 status, so the sidebar shows what hex-chat is doing.
/// Only inside hex: other terminals don't know it.
fn status(state: &str, msg: Option<&str>) {
    if std::env::var_os("HEX_SESSION_ID").is_none() {
        return;
    }
    use base64::Engine;
    let mut s = format!("\x1b]7501;state={state}:app=hex-chat");
    if let Some(m) = msg {
        s.push_str(":msg=");
        s.push_str(&base64::engine::general_purpose::STANDARD.encode(m));
    }
    s.push_str("\x1b\\");
    let mut out = std::io::stdout();
    let _ = out.write_all(s.as_bytes());
    let _ = out.flush();
}

const DIM: &str = "\x1b[2m";
const BOLD: &str = "\x1b[1m";
const YELLOW: &str = "\x1b[33m";
const RESET: &str = "\x1b[0m";

fn system_prompt(project: &Project) -> String {
    let base = std::env::var("HEX_CHAT_SYSTEM")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            hex_git::settings::config_dir()
                .and_then(|d| std::fs::read_to_string(d.join("chat.md")).ok())
                .filter(|s| !s.trim().is_empty())
        })
        .unwrap_or_else(|| DEFAULT_SYSTEM.to_owned());
    let branch = std::process::Command::new("git")
        .args(["branch", "--show-current"])
        .current_dir(&project.root)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .filter(|b| !b.is_empty());
    format!(
        "{base}\n\nEnvironment: project folder {}{}; {} {}.",
        project.root.display(),
        branch
            .map(|b| format!(" (git branch {b})"))
            .unwrap_or_default(),
        std::env::consts::OS,
        std::env::consts::ARCH,
    )
}

/// Lines typed at the terminal, read on their own thread so Ctrl-C and
/// replies can run alongside.
fn lines() -> mpsc::UnboundedReceiver<String> {
    let (tx, rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        let mut input = tokio::io::BufReader::new(tokio::io::stdin()).lines();
        while let Ok(Some(line)) = input.next_line().await {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    rx
}

struct Chat {
    client: Client,
    project: Project,
    system: String,
    history: Vec<Value>,
    store: store::Store,
    /// Kinds of action approved for the rest of the session.
    always: HashSet<Kind>,
    input: mpsc::UnboundedReceiver<String>,
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    if let Err(e) = run().await {
        eprintln!("hex-chat: {e}");
        std::process::exit(1);
    }
}

async fn run() -> Result<(), String> {
    let args = args()?;
    let env = |k: &str| {
        std::env::var(k)
            .ok()
            .map(|v| v.trim().to_owned())
            .filter(|v| !v.is_empty())
    };
    let url = env("OPENAI_BASE_URL")
        .or_else(|| env("OPENAI_API_BASE"))
        .ok_or("no endpoint: set OPENAI_BASE_URL (hex sets it for a custom tool's endpoint)")?;
    let model = args.model.clone().or_else(|| env("OPENAI_MODEL")).ok_or(
        "no model: set OPENAI_MODEL or pass --model (a custom tool's endpoint can name one)",
    )?;
    let client = Client::new(
        Api::Openai,
        hex_llm::openai_base(&url),
        &model,
        env("OPENAI_API_KEY"),
    )?;
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let project = Project::at(&cwd);
    let id = args
        .session
        .clone()
        .unwrap_or_else(|| uuid::Uuid::new_v4().to_string());
    let store = store::Store::open(&id)?;
    let history = store.load()?;

    // Piped input goes with the first message.
    let mut first = args.prompt.join(" ");
    if !std::io::stdin().is_terminal() {
        let mut piped = String::new();
        std::io::stdin()
            .read_to_string(&mut piped)
            .map_err(|e| e.to_string())?;
        if !piped.trim().is_empty() {
            first = if first.is_empty() {
                piped
            } else {
                format!("{first}\n\n{piped}")
            };
        }
        if first.trim().is_empty() {
            return Err("nothing to send".into());
        }
    }
    let one_shot = !std::io::stdin().is_terminal();

    let mut chat = Chat {
        system: system_prompt(&project),
        client,
        project,
        history,
        store,
        always: HashSet::new(),
        input: lines(),
    };
    if one_shot {
        return chat.send(first).await;
    }
    println!(
        "{DIM}hex-chat · {model} at {url} · {}{}{RESET}",
        chat.project.root.display(),
        if chat.history.is_empty() {
            String::new()
        } else {
            format!(" · continuing ({} messages)", chat.history.len())
        }
    );
    println!("{DIM}/help for commands{RESET}");
    if !first.trim().is_empty() {
        chat.send(first).await?;
    }
    chat.repl().await
}

impl Chat {
    async fn repl(&mut self) -> Result<(), String> {
        let mut attached: Vec<String> = Vec::new();
        loop {
            status("idle", None);
            print!("{BOLD}› {RESET}");
            let _ = std::io::stdout().flush();
            let mut text = String::new();
            loop {
                let line = tokio::select! {
                    line = self.input.recv() => line,
                    _ = tokio::signal::ctrl_c() => {
                        println!("\n{DIM}(Ctrl-D or /quit to leave){RESET}");
                        text.clear();
                        break;
                    }
                };
                let Some(line) = line else {
                    println!();
                    return Ok(());
                };
                if let Some(more) = line.strip_suffix('\\') {
                    text.push_str(more);
                    text.push('\n');
                    print!("{DIM}…{RESET} ");
                    let _ = std::io::stdout().flush();
                    continue;
                }
                text.push_str(&line);
                break;
            }
            let text = text.trim().to_owned();
            if text.is_empty() {
                continue;
            }
            match text
                .split_once(' ')
                .map_or((text.as_str(), ""), |(c, r)| (c, r.trim()))
            {
                ("/quit" | "/exit", _) => return Ok(()),
                ("/help", _) => println!("{HELP}"),
                ("/new", _) => {
                    self.history.clear();
                    self.store.clear()?;
                    attached.clear();
                    println!("{DIM}New conversation.{RESET}");
                }
                ("/file", path) if !path.is_empty() => {
                    let (full, _) = self.project.resolve(path);
                    match std::fs::read_to_string(&full) {
                        Ok(body) => {
                            println!(
                                "{DIM}Attached {} ({} lines); it goes with your next message.{RESET}",
                                self.project.show(&full),
                                body.lines().count()
                            );
                            attached.push(format!(
                                "<file path=\"{}\">\n{}\n</file>",
                                self.project.show(&full),
                                tools::redact(&body)
                            ));
                        }
                        Err(e) => println!("{YELLOW}Couldn't read {path}: {e}{RESET}"),
                    }
                }
                (c, _)
                    if c.starts_with('/') && !c.contains(char::is_whitespace) && c.len() < 12 =>
                {
                    println!("{YELLOW}Unknown command {c}.{RESET} /help lists them.");
                }
                _ => {
                    let mut message = attached.join("\n\n");
                    attached.clear();
                    if !message.is_empty() {
                        message.push_str("\n\n");
                    }
                    message.push_str(&text);
                    if let Err(e) = self.send(message).await {
                        status("error", Some(&e));
                        println!("{YELLOW}{e}{RESET}");
                    }
                }
            }
        }
    }

    fn push(&mut self, message: Value) -> Result<(), String> {
        self.store.append(&message)?;
        self.history.push(message);
        Ok(())
    }

    /// Send a message and see the agent's turn through, tool calls and all.
    async fn send(&mut self, text: String) -> Result<(), String> {
        self.push(json!({"role": "user", "content": text}))?;
        let specs = tools::specs();
        for _ in 0..MAX_STEPS {
            status("working", None);
            let mut printed = false;
            let turn = self.client.turn(&self.system, &specs, &self.history, |t| {
                print!("{t}");
                let _ = std::io::stdout().flush();
                printed = true;
            });
            let reply = tokio::select! {
                r = turn => r?,
                _ = tokio::signal::ctrl_c() => {
                    println!("\n{DIM}(stopped){RESET}");
                    // The model's half-finished turn isn't kept; say so.
                    self.push(json!({"role": "user", "content": "(I stopped your reply.)"}))?;
                    return Ok(());
                }
            };
            if printed {
                println!();
            }
            self.push(reply.message.clone())?;
            match reply.stop {
                Stop::Done => return Ok(()),
                Stop::Length => return Err("The reply hit the length limit.".into()),
                Stop::Refused => return Err("The model declined to answer.".into()),
                Stop::Tools => {}
            }
            for call in &reply.calls {
                let out = self.call(&call.name, &call.input).await;
                let (text, _failed) = match out {
                    Ok(t) => (tools::for_agent(&t), false),
                    Err(e) => (format!("Error: {e}"), true),
                };
                self.push(json!({"role": "tool", "tool_call_id": call.id, "content": text}))?;
            }
        }
        Err(format!(
            "Stopped after {MAX_STEPS} tool calls for one message."
        ))
    }

    /// Check, approve and run one tool call.
    async fn call(&mut self, name: &str, input: &Value) -> Result<String, String> {
        let plan = self.project.plan(name, input)?;
        if let Some(kind) = plan.ask
            && !self.always.contains(&kind)
        {
            self.approve(kind, &plan.summary).await?;
        } else {
            println!(
                "{DIM}· {}{RESET}",
                plan.summary.lines().next().unwrap_or_default()
            );
        }
        match &plan.call {
            Call::Run { command } => self.command(command).await,
            call => self.project.run(call),
        }
    }

    /// Ask the developer; `Err` carries the refusal for the agent.
    async fn approve(&mut self, kind: Kind, summary: &str) -> Result<(), String> {
        status(
            "blocked",
            Some(summary.lines().next().unwrap_or("Approve an action")),
        );
        println!("\n{YELLOW}{BOLD}The agent wants to:{RESET} {summary}");
        loop {
            print!(
                "{BOLD}Allow?{RESET} [y]es / [n]o / [a]lways for {} this session: ",
                kind.label()
            );
            let _ = std::io::stdout().flush();
            let answer = tokio::select! {
                l = self.input.recv() => l.unwrap_or_default(),
                _ = tokio::signal::ctrl_c() => "n".into(),
            };
            match answer.trim().to_lowercase().as_str() {
                "y" | "yes" => break,
                "a" | "always" => {
                    self.always.insert(kind);
                    break;
                }
                "n" | "no" | "" => {
                    print!("Why not? (optional, goes to the agent): ");
                    let _ = std::io::stdout().flush();
                    let why = self.input.recv().await.unwrap_or_default();
                    status("working", None);
                    return Err(if why.trim().is_empty() {
                        "The developer declined this.".into()
                    } else {
                        format!("The developer declined this: {}", why.trim())
                    });
                }
                _ => continue,
            }
        }
        status("working", None);
        Ok(())
    }

    /// Run an approved command, its output shown as it comes and kept for
    /// the agent.
    async fn command(&mut self, line: &str) -> Result<String, String> {
        let mut cmd = if cfg!(windows) {
            let mut c = tokio::process::Command::new("cmd");
            c.args(["/C", line]);
            c
        } else {
            let mut c = tokio::process::Command::new("sh");
            c.args(["-c", line]);
            c
        };
        cmd.current_dir(&self.project.root)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        // The endpoint's key isn't the command's business.
        for k in ["OPENAI_API_KEY", "HEX_ENDPOINT_KEY", "ANTHROPIC_AUTH_TOKEN"] {
            cmd.env_remove(k);
        }
        let mut child = cmd.spawn().map_err(|e| format!("couldn't start it: {e}"))?;
        let (tx, mut rx) = mpsc::unbounded_channel::<String>();
        for pipe in [
            child
                .stdout
                .take()
                .map(|p| Box::new(p) as Box<dyn tokio::io::AsyncRead + Unpin + Send>),
            child
                .stderr
                .take()
                .map(|p| Box::new(p) as Box<dyn tokio::io::AsyncRead + Unpin + Send>),
        ]
        .into_iter()
        .flatten()
        {
            let tx = tx.clone();
            tokio::spawn(async move {
                let mut lines = tokio::io::BufReader::new(pipe).lines();
                while let Ok(Some(l)) = lines.next_line().await {
                    let _ = tx.send(l);
                }
            });
        }
        drop(tx);
        let mut output = String::new();
        let wait = async {
            loop {
                tokio::select! {
                    l = rx.recv() => match l {
                        Some(l) => {
                            println!("{DIM}  {l}{RESET}");
                            output.push_str(&l);
                            output.push('\n');
                        }
                        None => break,
                    },
                }
            }
            child.wait().await
        };
        let status = tokio::select! {
            s = wait => s.map_err(|e| e.to_string())?,
            _ = tokio::time::sleep(tools::COMMAND_TIMEOUT) => {
                return Err(format!("it ran past {} minutes and was stopped", tools::COMMAND_TIMEOUT.as_secs() / 60));
            }
            _ = tokio::signal::ctrl_c() => {
                println!("{DIM}(stopped){RESET}");
                return Err("The developer stopped the command.".into());
            }
        };
        let code = status
            .code()
            .map_or("killed by a signal".into(), |c| format!("exit code {c}"));
        Ok(format!("{output}\n({code})"))
    }
}
