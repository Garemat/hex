//! hex-chat: talk to a hosted agent behind an OpenAI-compatible endpoint
//! from a terminal, and let it act on this machine with your approval
//! (docs/CHAT.md).
//!
//! The endpoint comes from `OPENAI_BASE_URL`, `OPENAI_API_KEY` and
//! `OPENAI_MODEL`, which hex sets for a spell's `endpoint`.

mod input;
mod store;
mod tools;

use hex_llm::{Api, Client, Stop};
use input::Input;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::io::{IsTerminal, Read, Write};
use tokio::io::AsyncBufReadExt;
use tokio::sync::mpsc;
use tools::{Call, Kind, Project};

/// The developer stopped the agent (Esc or Ctrl-C): the whole turn ends.
struct Stopped;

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
End a line with \\ to keep typing on the next one.
Esc or Ctrl-C stops the agent: its reply, a command it's running, or the rest of its steps.";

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

struct Chat {
    client: Client,
    project: Project,
    system: String,
    history: Vec<Value>,
    store: store::Store,
    /// Kinds of action approved for the rest of the session.
    always: HashSet<Kind>,
    input: Input,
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
        input: Input::start(),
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
    let stop = if chat.input.esc_works() {
        "Esc"
    } else {
        "Ctrl-C"
    };
    println!("{DIM}/help for commands · {stop} stops the agent{RESET}");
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
                    line = self.input.line() => line,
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
                r = turn => r,
                _ = self.input.stop() => {
                    println!("\n{DIM}(stopped){RESET}");
                    // The model's half-finished turn isn't kept; say so.
                    self.push(json!({"role": "user", "content": "(I stopped you before you finished replying.)"}))?;
                    return Ok(());
                }
            };
            self.input.busy(false);
            let reply = reply?;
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
            let mut stopped = false;
            for call in &reply.calls {
                // Every call gets an answer, or the endpoint rejects the
                // next request; after a stop they're all cancelled.
                let text = if stopped {
                    "Cancelled: the developer stopped you.".to_owned()
                } else {
                    match self.call(&call.name, &call.input).await {
                        Ok(Ok(t)) => tools::for_agent(&t),
                        Ok(Err(e)) => format!("Error: {e}"),
                        Err(Stopped) => {
                            stopped = true;
                            "Cancelled: the developer stopped you.".to_owned()
                        }
                    }
                };
                self.push(json!({"role": "tool", "tool_call_id": call.id, "content": text}))?;
            }
            if stopped {
                println!("{DIM}(stopped){RESET}");
                self.push(json!({"role": "user", "content": "(I stopped you. Wait for what I say next.)"}))?;
                return Ok(());
            }
        }
        Err(format!(
            "Stopped after {MAX_STEPS} tool calls for one message."
        ))
    }

    /// Check, approve and run one tool call: its output or why it failed,
    /// unless the developer stopped everything.
    async fn call(&mut self, name: &str, input: &Value) -> Result<Result<String, String>, Stopped> {
        let plan = match self.project.plan(name, input) {
            Ok(p) => p,
            Err(e) => return Ok(Err(e)),
        };
        if let Some(kind) = plan.ask
            && !self.always.contains(&kind)
        {
            if let Err(refused) = self.approve(kind, &plan.summary).await? {
                return Ok(Err(refused));
            }
        } else {
            println!(
                "{DIM}· {}{RESET}",
                plan.summary.lines().next().unwrap_or_default()
            );
        }
        match &plan.call {
            Call::Run { command } => self.command(command).await,
            call => Ok(self.project.run(call)),
        }
    }

    /// Ask the developer; the inner `Err` carries a refusal for the agent.
    /// Esc (or Ctrl-C) at the question stops everything.
    async fn approve(&mut self, kind: Kind, summary: &str) -> Result<Result<(), String>, Stopped> {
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
                l = self.input.line() => match l {
                    Some(l) => l,
                    // Nobody to ask (piped input): no.
                    None => {
                        status("working", None);
                        return Ok(Err("The developer declined this (hex-chat couldn't ask them).".into()));
                    }
                },
                _ = tokio::signal::ctrl_c() => {
                    println!();
                    return Err(Stopped);
                }
            };
            if answer.contains('\x1b') {
                return Err(Stopped);
            }
            match answer.trim().to_lowercase().as_str() {
                "y" | "yes" => break,
                "a" | "always" => {
                    self.always.insert(kind);
                    break;
                }
                "n" | "no" | "" => {
                    print!("Why not? (optional, goes to the agent): ");
                    let _ = std::io::stdout().flush();
                    let why = tokio::select! {
                        l = self.input.line() => l.unwrap_or_default(),
                        _ = tokio::signal::ctrl_c() => return Err(Stopped),
                    };
                    status("working", None);
                    return Ok(Err(if why.trim().is_empty() {
                        "The developer declined this.".into()
                    } else {
                        format!("The developer declined this: {}", why.trim())
                    }));
                }
                _ => continue,
            }
        }
        status("working", None);
        Ok(Ok(()))
    }

    /// Run an approved command, its output shown as it comes and kept for
    /// the agent.
    async fn command(&mut self, line: &str) -> Result<Result<String, String>, Stopped> {
        let mut cmd = if cfg!(windows) {
            let mut c = tokio::process::Command::new("cmd");
            c.args(["/C", line]);
            c
        } else {
            let mut c = tokio::process::Command::new("sh");
            c.args(["-c", line]);
            c
        };
        // Its own process group, so stopping it stops what it started too
        // (and Ctrl-C at the terminal reaches hex-chat, not the command).
        #[cfg(unix)]
        cmd.process_group(0);
        cmd.current_dir(&self.project.root)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        // The endpoint's key isn't the command's business.
        for k in ["OPENAI_API_KEY", "HEX_ENDPOINT_KEY", "ANTHROPIC_AUTH_TOKEN"] {
            cmd.env_remove(k);
        }
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => return Ok(Err(format!("couldn't start it: {e}"))),
        };
        let tree = Tree(child.id());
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
        let stop = self.input.stop();
        let status = tokio::select! {
            s = wait => s,
            _ = tokio::time::sleep(tools::COMMAND_TIMEOUT) => {
                tree.kill();
                return Ok(Err(format!("it ran past {} minutes and was stopped", tools::COMMAND_TIMEOUT.as_secs() / 60)));
            }
            _ = stop => {
                tree.kill();
                return Err(Stopped);
            }
        };
        self.input.busy(false);
        let status = match status {
            Ok(s) => s,
            Err(e) => return Ok(Err(e.to_string())),
        };
        let code = status
            .code()
            .map_or("killed by a signal".into(), |c| format!("exit code {c}"));
        Ok(Ok(format!("{output}\n({code})")))
    }
}

/// A command and everything it started.
struct Tree(Option<u32>);

impl Tree {
    fn kill(&self) {
        let Some(pid) = self.0 else { return };
        #[cfg(unix)]
        unsafe {
            // The group: the shell and its children. TERM first, then KILL
            // for whatever ignores it.
            libc::killpg(pid as i32, libc::SIGTERM);
            std::thread::sleep(std::time::Duration::from_millis(300));
            libc::killpg(pid as i32, libc::SIGKILL);
        }
        #[cfg(windows)]
        {
            let _ = std::process::Command::new("taskkill")
                .args(["/PID", &pid.to_string(), "/T", "/F"])
                .output();
        }
    }
}
