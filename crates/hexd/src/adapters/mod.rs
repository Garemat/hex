//! Agent tools hex knows how to drive (Claude Code, Codex), one adapter
//! each. Everything that differs between tools lives in its adapter:
//! which program it is, the flags for a model, effort and first prompt,
//! how hex follows its state, how its conversations are picked and resumed,
//! folder trust, and its models. The rest of hexd asks the adapter, and
//! never names a tool.
//!
//! A spell finds its tool by an explicit `tool = "<id>"` (for wrappers),
//! else by its program's name. A spell whose program has no adapter still
//! runs as a plain session (option templates in spells.toml, the activity
//! heuristic). See docs/ADAPTERS.md.

mod claude;
pub(crate) use claude::claude_dir;
mod codex;
mod hexchat;

use crate::spells::{Adapter, Launch, Resume};
use crate::teams::AgentDef;
use hex_protocol::{ModelInfo, ProviderInfo, SessionId};
use std::path::Path;

/// What a session hex starts is for. Each adapter maps it to its own
/// controls (Codex: sandbox, approval policy, MCP tool approvals; Claude
/// Code: allowed and disallowed tools).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    /// A team's lead; a planner doesn't edit files.
    Lead { read_only: bool },
    /// The second opinion on a plan: reads, hands back with save_review.
    Reviewer,
    /// Checks a build: reads and may run commands (tests), hands back
    /// with save_review.
    Verifier,
}

/// hex's MCP server, as the session will run it.
pub struct Mcp<'a> {
    pub hexd: &'a Path,
    pub socket: &'a str,
    /// The session it speaks for (hexd checks what that session may do).
    pub session: SessionId,
    /// `--review` (save_review only) rather than `--team`.
    pub review: bool,
    /// hex's tools the session may call without the tool asking.
    pub approve: &'a [&'a str],
    /// In a Docker sandbox: hex's server is reached over HTTP at this URL
    /// (sbx's MCP gateway, which runs `hexd mcp` on the host for this
    /// session), not run as a command.
    pub gateway: Option<&'a str>,
}

/// What sbx's MCP gateway expects in `Authorization` (its proxy swaps in
/// the real credential).
pub const GATEWAY_AUTH: &str = "Bearer proxy-managed";

impl Mcp<'_> {
    pub fn args(&self) -> [&'static str; 2] {
        ["mcp", if self.review { "--review" } else { "--team" }]
    }
}

/// Running hex's teams and checkers: agent files, hex's MCP server, the
/// role's permissions. Tools without it run plain sessions only.
pub trait Agents: Sync {
    /// Write the team's agents where the tool reads them, kept out of
    /// commits; names are prefixed `hex-`.
    fn write_agents(&self, folder: &Path, agents: &[(&str, &AgentDef)]) -> anyhow::Result<()>;
    /// Arguments for a session in `role`, with hex's MCP server and
    /// `instructions` (the team's brief, or a checker's hand-back note).
    fn session_args(&self, role: Role, mcp: &Mcp, instructions: &str) -> Vec<String>;
}

/// One-shot runs without a terminal (the checkers' background fallback).
pub trait Headless: Sync {
    /// Arguments, before the prompt (which goes last), for a read-only run
    /// in `folder` that leaves its answer for [`decode`](Self::decode).
    fn args(&self, folder: &Path, model: Option<&str>, out: &Path) -> Vec<String>;
    /// The answer and a line on what it used, from stdout and `out`.
    fn decode(&self, stdout: &str, out: &Path) -> Result<(String, Option<String>), String>;
}

/// Who said something in a conversation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Speaker {
    You,
    Agent,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub role: Speaker,
    pub text: String,
    /// Where the match starts in `text`, in characters.
    pub at: u32,
    pub time_ms: Option<u64>,
}

/// A prompt or reply in a conversation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Message {
    pub role: Speaker,
    pub text: String,
    pub time_ms: Option<u64>,
}

/// A tool's own record of its conversations: which one a session is on,
/// its transcript (what was said, what it used), and resuming it.
pub trait Conversations: Sync {
    /// The conversation a running process is on now (it can change, e.g.
    /// after `/clear`).
    fn live(&self, pid: u32) -> Option<String>;
    /// The folder a running process is in now. An agent can move (Claude
    /// Code's worktrees) and takes its transcript to the new folder's
    /// project, so that's where to look for it, and to resume it from.
    fn live_cwd(&self, _pid: u32) -> Option<std::path::PathBuf> {
        None
    }
    /// For a tool that picks its own conversation ids (and doesn't tie
    /// them to its process): the conversation a session started in `cwd`
    /// at `since_ms` is on, not one of `taken` (other sessions').
    ///
    /// `home`: where the tool's home folder is, for a session in a sandbox
    /// (its own folder on this machine, see [`Tool::guest_folders`]);
    /// `None` for the user's own.
    fn discover(
        &self,
        _home: Option<&Path>,
        _cwd: &Path,
        _since_ms: u64,
        _taken: &[String],
    ) -> Option<String> {
        None
    }
    /// The transcript of conversation `id`, run in `cwd` (`home` as for
    /// [`Conversations::discover`]).
    fn transcript(&self, home: Option<&Path>, cwd: &Path, id: &str) -> Option<std::path::PathBuf>;
    /// A reader that follows a transcript as it grows.
    fn tracker(&self) -> Box<dyn Tracker>;
    /// Every prompt and reply, oldest first.
    fn messages(&self, transcript: &Path) -> Vec<Message>;
    /// Messages containing `query` (case-insensitive), newest first;
    /// `(you, agent)` picks whose.
    fn search(&self, transcript: &Path, query: &str, limit: usize, who: (bool, bool)) -> Vec<Hit>;
}

/// Follows one transcript: usage so far, and the conversation's names.
pub trait Tracker: Send {
    /// Read what the file gained; the usage, or `None` before any request.
    fn poll(&mut self, transcript: &Path) -> Option<hex_protocol::Usage>;
    /// The name the user gave it (`/rename`).
    fn name(&self) -> Option<String>;
    /// The tool's own title for it.
    fn summary(&self) -> Option<String>;
}

/// Whether `path` is a plain file inside `root`, reached without links: a
/// sandbox writes its conversation folders, and a link there could point
/// hex at any file on this machine.
pub fn confined(path: &Path, root: &Path) -> bool {
    let Ok(rest) = path.strip_prefix(root) else {
        return false;
    };
    let mut at = root.to_path_buf();
    for (i, part) in rest.components().enumerate() {
        let std::path::Component::Normal(part) = part else {
            return false;
        };
        at.push(part);
        let Ok(meta) = std::fs::symlink_metadata(&at) else {
            return false;
        };
        let last = i + 1 == rest.components().count();
        let ok = if last {
            meta.file_type().is_file()
        } else {
            meta.file_type().is_dir()
        };
        if !ok {
            return false;
        }
    }
    true
}

/// The conversation to resume for a saved session: the one it was on (or
/// the id hex gave it), if its transcript exists; else start fresh.
pub fn resumable(
    conversations: &dyn Conversations,
    home: Option<&Path>,
    cwd: &Path,
    conversation: Option<&str>,
    session: SessionId,
) -> Option<String> {
    let id = conversation.map_or_else(|| session.to_string(), str::to_owned);
    conversations
        .transcript(home, cwd, &id)
        .is_some_and(|p| p.is_file())
        .then_some(id)
}

/// `2026-11-27T10:53:31.117Z` → Unix ms. Only UTC (`Z`), which is what
/// Claude Code and Codex write.
pub(crate) fn parse_time_ms(s: &str) -> Option<u64> {
    let s = s.strip_suffix('Z')?;
    let (date, time) = s.split_once('T')?;
    let mut d = date.splitn(3, '-').map(|p| p.parse::<i64>().ok());
    let (y, m, day) = (d.next()??, d.next()??, d.next()??);
    let (hms, frac) = time.split_once('.').unwrap_or((time, "0"));
    let mut t = hms.splitn(3, ':').map(|p| p.parse::<i64>().ok());
    let (hh, mm, ss) = (t.next()??, t.next()??, t.next()??);
    let ms: i64 = format!("{frac:0<3}")[..3].parse().ok()?;
    // Days from 1970-01-01 (Howard Hinnant's days_from_civil).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let total = ((days * 24 + hh) * 60 + mm) * 60 + ss;
    u64::try_from(total * 1000 + ms).ok()
}

/// This hexd's binary, for `hexd mcp`. Once the file is replaced (a
/// rebuild or an update), Linux reports the running one as
/// "<path> (deleted)"; the new binary at the path speaks the same tools.
pub fn hexd_exe() -> std::io::Result<std::path::PathBuf> {
    let exe = std::env::current_exe()?;
    Ok(
        match exe.to_str().and_then(|s| s.strip_suffix(" (deleted)")) {
            Some(path) => std::path::PathBuf::from(path),
            None => exe,
        },
    )
}

/// hex's assistant on a tool, with the user's own login.
pub struct Ask<'a> {
    /// hexd, for `hexd mcp` (hex's tools).
    pub hexd: &'a Path,
    pub socket: &'a str,
    /// Empty for the tool's default.
    pub model: &'a str,
    /// The assistant's instructions, in place of the tool's where it can.
    pub system: &'a str,
}

/// What a line of the tool's output means for the assistant panel.
#[derive(Debug, PartialEq)]
pub enum Line {
    /// An event for the panel: `{"kind": "text" | "tool" | "tool_done", …}`.
    Event(serde_json::Value),
    /// The tool's id for the conversation (to resume it next question).
    Conversation(String),
    /// The answer is over: `Ok(end)` or an error to show.
    Result(Result<String, String>),
    Nothing,
}

/// Reading the account's plan limits with the tool's own command, on its
/// own login: hex never sees the credentials. The command runs with `input`
/// on its stdin (kept open: some tools stop when it closes) and each line of
/// its output goes to `line` until one gives an answer.
pub trait Limits: Sync {
    fn args(&self) -> Vec<String>;
    fn input(&self) -> Option<String> {
        None
    }
    /// The limits, an error, or `None` to keep reading.
    fn line(&self, line: &str) -> Option<Result<Reading, String>>;
    /// The session stopped at a limit, as the bottom of its screen says
    /// (logical lines, oldest first). Only asked while it isn't working.
    fn stopped(&self, _screen: &[String]) -> Option<Seen> {
        None
    }
    /// The tool waits for a reset and continues by itself (when on).
    fn waits(&self) -> bool {
        false
    }
}

/// What a tool reported.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Reading {
    pub plan: Option<String>,
    pub windows: Vec<hex_protocol::LimitWindow>,
    /// The account has hit a limit, in the tool's words.
    pub reached: Option<String>,
}

/// A limit stop on a session's screen.
#[derive(Debug, PartialEq, Eq)]
pub struct Seen {
    pub kind: hex_protocol::LimitKind,
    /// The line, as shown.
    pub message: String,
    /// When it resets, as written ("3:45pm", "Mon 12:00am").
    pub resets: Option<String>,
}

/// A screen line with the frame and bullets in front of it dropped
/// ("⎿  ", "■ ", "│ ").
pub(crate) fn bare(line: &str) -> &str {
    line.trim_start_matches(|c: char| !c.is_alphanumeric())
        .trim_end()
}

/// Running hex's assistant: no tools of the tool's own, only hex's (from
/// `hexd mcp`), in a folder of hex's.
pub trait Assistant: Sync {
    /// One process holds the conversation, each question fed on stdin
    /// (`true`), or each question runs a process that resumes it.
    fn persistent(&self) -> bool;
    /// The model it uses when none is picked (quick and cheap is enough
    /// for answering about sessions); empty for the tool's own default.
    fn default_model(&self) -> &'static str {
        ""
    }
    /// Arguments for the process: a persistent one (`question` `None`), or
    /// one question (last), resuming `conversation` if there is one.
    fn ask_args(
        &self,
        ask: &Ask,
        conversation: Option<&str>,
        question: Option<&str>,
    ) -> Vec<String>;
    /// The stdin line carrying a question, for a persistent process.
    fn question(&self, text: &str) -> String {
        format!("{text}\n")
    }
    fn parse(&self, line: &str, sessions: &[hex_protocol::SessionInfo]) -> Vec<Line>;
    /// A tiny prompt as a one-off run (the prompt goes last)...
    fn test_args(&self, model: &str) -> Vec<String>;
    /// ...and its answer, from stdout.
    fn test_answer(&self, stdout: &str) -> Result<String, String>;
}

/// An agent's name in the files hex writes.
pub fn agent_name(name: &str) -> String {
    format!("hex-{name}")
}

/// An option hex can start a tool with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Opt {
    Model,
    Effort,
    Prompt,
}

/// A tool's models, for the dropdowns.
pub struct Catalog {
    pub models: Vec<ModelInfo>,
    pub efforts: Vec<String>,
    /// Where the list came from.
    pub source: String,
}

pub trait Tool: Send + Sync {
    /// The key agents' models and `runs_on` use ("claude").
    fn id(&self) -> &'static str;
    /// The company behind it ("Anthropic").
    fn vendor(&self) -> &'static str;
    /// "Claude Code".
    fn name(&self) -> &'static str;
    /// Its program, which spells are matched on.
    fn program(&self) -> &'static str;

    /// How to pass an option, `{model}`, `{effort}` or `{prompt}` standing
    /// for the value; `None` when the tool can't take it.
    fn option(&self, option: Opt) -> Option<&'static [&'static str]>;
    /// How hex follows its state, when the spell doesn't say.
    fn state(&self) -> Adapter {
        Adapter::Activity
    }
    /// How its sessions come back after a restart, when the spell doesn't
    /// say.
    fn resume(&self) -> Resume {
        Resume::Rerun
    }
    /// Arguments that pick the conversation for `launch` (for
    /// `Resume::Native`), unless `own` (the spell's arguments) already do.
    fn conversation_args(&self, _launch: Launch, _own: &[String]) -> Vec<String> {
        Vec::new()
    }
    /// Those arguments are a subcommand, so they go first (`codex resume
    /// <id>`), before the spell's own.
    fn conversation_args_first(&self) -> bool {
        false
    }
    /// In a sandbox: the folders under the agent's home (relative) where
    /// it keeps conversations for `cwd`. Each sandboxed session gets its
    /// own copy of them on this machine, so its history outlives the
    /// sandbox and it sees no other session's (docs/SANDBOX.md).
    fn guest_folders(&self, _cwd: &Path) -> Vec<std::path::PathBuf> {
        Vec::new()
    }
    /// The sandbox kit it runs in (`sbx run <kit>`); `shell` has none of
    /// the agents installed.
    fn sandbox_kit(&self) -> &'static str {
        "shell"
    }
    /// In its sandbox kit: the instructions file it reads every turn
    /// (relative to the agent's home). Docker's kits put ~20 KB there; hex
    /// writes its own short one instead (docs/SANDBOX.md).
    fn guest_instructions(&self) -> Option<&'static str> {
        None
    }
    /// In a sandbox: the file (relative to the agent's home) where it
    /// records trusted folders, so hex can mark the session's folder as on
    /// this machine (else it stops at a "do you trust this folder?" screen).
    fn guest_trust(&self) -> Option<&'static str> {
        None
    }
    /// Mark `folder` trusted in `file` (a copy of the sandbox's).
    fn trust_in(&self, _file: &Path, _folder: &Path) -> anyhow::Result<bool> {
        Ok(false)
    }
    /// Record `folder` (canonical) as trusted, so the tool doesn't ask.
    /// Returns whether it did.
    fn trust(&self, _folder: &Path) -> anyhow::Result<bool> {
        Ok(false)
    }
    fn catalog(&self) -> Catalog;
    fn agents(&self) -> Option<&dyn Agents> {
        None
    }
    fn headless(&self) -> Option<&dyn Headless> {
        None
    }
    fn conversations(&self) -> Option<&dyn Conversations> {
        None
    }
    fn assistant(&self) -> Option<&dyn Assistant> {
        None
    }
    fn limits(&self) -> Option<&dyn Limits> {
        None
    }

    /// It reads the project's AGENTS.md itself.
    fn reads_agents_md(&self) -> bool {
        false
    }
    /// Its own instruction files in `folder` already pull in AGENTS.md.
    fn imports_agents_md(&self, _folder: &Path) -> bool {
        false
    }
    /// It trusts `folder` (it won't ask about it, and runs its config).
    fn trusts(&self, _folder: &Path) -> bool {
        false
    }
    /// It can be given extra instructions at launch.
    fn takes_instructions(&self) -> bool {
        false
    }
    /// Add `text` to its instructions in `args` (a launch's arguments).
    fn add_instructions(&self, _args: &mut Vec<String>, _text: &str) {}
    /// How to point it at a custom endpoint (a spell's `[endpoint]`). By
    /// default, the variables OpenAI-compatible CLIs read.
    fn endpoint(&self, ep: &Endpoint<'_>) -> Wiring {
        openai_wiring(ep)
    }
}

/// A spell's custom endpoint, its key already looked up.
#[derive(Debug, Clone, Copy)]
pub struct Endpoint<'a> {
    pub url: &'a str,
    pub key: Option<&'a str>,
    pub model: Option<&'a str>,
    /// Codex's `wire_api` ("responses", "chat").
    pub wire_api: Option<&'a str>,
}

/// What a launch adds to reach an endpoint.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Wiring {
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    /// Inherited variables to drop, so a key meant for the vendor's own
    /// service never goes to the endpoint.
    pub clear: Vec<&'static str>,
}

/// The variables OpenAI-compatible CLIs read (the official SDKs, aider,
/// llm, …); for a shell, every tool started in it.
pub fn openai_wiring(ep: &Endpoint<'_>) -> Wiring {
    let mut w = Wiring {
        clear: vec!["OPENAI_API_KEY"],
        ..Wiring::default()
    };
    for k in ["OPENAI_BASE_URL", "OPENAI_API_BASE"] {
        w.env.push((k.into(), ep.url.into()));
    }
    if let Some(key) = ep.key {
        w.env.push(("OPENAI_API_KEY".into(), key.into()));
    }
    if let Some(m) = ep.model {
        w.env.push(("OPENAI_MODEL".into(), m.into()));
    }
    w
}

/// How the project's AGENTS.md reaches a tool started in a folder.
#[derive(Debug, PartialEq, Eq)]
pub enum Handoff {
    /// It reads AGENTS.md itself.
    Native,
    /// There's no AGENTS.md here.
    Nothing,
    /// Its own instructions already import it.
    Imported,
    /// The folder isn't one the tool trusts: an AGENTS.md from a repo you
    /// haven't trusted isn't promoted to its instructions.
    Untrusted,
    /// It has no way to take extra instructions.
    Unsupported,
    /// hex passes this text in at launch.
    Passed(String),
}

impl Handoff {
    pub fn describe(&self, tool: &dyn Tool) -> String {
        let name = tool.name();
        match self {
            Handoff::Native => format!("{name} reads AGENTS.md itself."),
            Handoff::Nothing => format!("No AGENTS.md here; {name} gets only its own files."),
            Handoff::Imported => {
                format!("{name}'s own instructions import AGENTS.md, so hex adds nothing.")
            }
            Handoff::Untrusted => format!(
                "{name} doesn't read AGENTS.md, and this folder isn't trusted, so hex doesn't pass it in."
            ),
            Handoff::Unsupported => {
                format!("{name} doesn't read AGENTS.md, and can't be given it.")
            }
            Handoff::Passed(_) => format!(
                "{name} doesn't read AGENTS.md; hex passes it in when it starts a session here."
            ),
        }
    }
}

/// How AGENTS.md reaches `tool` in `folder`; see [`Handoff`].
pub fn handoff(tool: &dyn Tool, folder: &Path) -> Handoff {
    if tool.reads_agents_md() {
        return Handoff::Native;
    }
    let Some(text) = crate::instructions::agents_md(folder) else {
        return Handoff::Nothing;
    };
    if tool.imports_agents_md(folder) {
        return Handoff::Imported;
    }
    if !tool.takes_instructions() {
        return Handoff::Unsupported;
    }
    let real = dunce::canonicalize(folder).unwrap_or_else(|_| folder.to_path_buf());
    if !tool.trusts(&real) {
        return Handoff::Untrusted;
    }
    let place =
        crate::repo::detect(&real).map_or_else(|| real.to_string_lossy().into_owned(), |r| r.name);
    Handoff::Passed(format!(
        "Project instructions, from AGENTS.md in {place} (the project's shared instructions for every agent):\n\n{text}"
    ))
}

/// Pass the project's AGENTS.md to `tool` in `args`, where it needs it
/// (every launch path calls this).
pub fn pass_instructions(tool: Option<&dyn Tool>, folder: Option<&Path>, args: &mut Vec<String>) {
    let (Some(tool), Some(folder)) = (tool, folder) else {
        return;
    };
    if let Handoff::Passed(text) = handoff(tool, folder) {
        tool.add_instructions(args, &text);
    }
}

static CLAUDE: claude::Claude = claude::Claude;
static CODEX: codex::Codex = codex::Codex;
static HEX_CHAT: hexchat::HexChat = hexchat::HexChat;

/// Every adapter, in order of preference (where nothing else decides).
pub fn all() -> [&'static dyn Tool; 2] {
    [&CLAUDE, &CODEX]
}

/// The providers, plus clients that aren't providers (hex-chat: the agent
/// it talks to is the endpoint's, so it's no choice for teams or routing).
fn known() -> [&'static dyn Tool; 3] {
    [&CLAUDE, &CODEX, &HEX_CHAT]
}

pub fn get(id: &str) -> Option<&'static dyn Tool> {
    known().into_iter().find(|t| t.id() == id)
}

/// The adapter for a program ("claude", "/opt/bin/claude", "codex.exe").
pub fn for_program(program: &str) -> Option<&'static dyn Tool> {
    known().into_iter().find(|t| t.program() == program)
}

/// Record `folder` as trusted by tool `id`; unknown tools are left to ask.
pub fn trust(id: Option<&str>, folder: &Path) -> anyhow::Result<bool> {
    let Some(tool) = id.and_then(get) else {
        return Ok(false);
    };
    tool.trust(&dunce::canonicalize(folder)?)
}

/// The providers, one per adapter, each marked installed or not (a spell
/// of that tool can be found): a tool you don't use isn't offered.
pub fn providers(spells: &crate::spells::Spells) -> Vec<ProviderInfo> {
    all()
        .into_iter()
        .map(|t| {
            let c = t.catalog();
            ProviderInfo {
                id: t.id().into(),
                name: t.vendor().into(),
                tool: t.name().into(),
                models: c.models,
                efforts: c.efforts,
                source: c.source,
                installed: spells.has_tool(t.id()),
                teams: t.agents().is_some(),
                assistant: t.assistant().is_some(),
            }
        })
        .collect()
}

pub(crate) fn model(id: &str, name: &str, description: &str) -> ModelInfo {
    ModelInfo {
        id: id.into(),
        name: name.into(),
        description: (!description.is_empty()).then(|| description.into()),
        efforts: Vec::new(),
    }
}

/// "148k input (118k cached), 2k output".
pub(crate) fn tokens(input: u64, cached: u64, output: u64) -> String {
    let k = |n: u64| {
        if n >= 1000 {
            format!("{}k", n / 1000)
        } else {
            n.to_string()
        }
    };
    format!(
        "{} input ({} cached), {} output",
        k(input),
        k(cached),
        k(output)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Transcripts at `<dir>/<id>.jsonl`.
    struct Files(std::path::PathBuf);

    impl Conversations for Files {
        fn live(&self, _pid: u32) -> Option<String> {
            None
        }
        fn transcript(
            &self,
            _home: Option<&Path>,
            _cwd: &Path,
            id: &str,
        ) -> Option<std::path::PathBuf> {
            Some(self.0.join(format!("{id}.jsonl")))
        }
        fn tracker(&self) -> Box<dyn Tracker> {
            unimplemented!()
        }
        fn messages(&self, _: &Path) -> Vec<Message> {
            Vec::new()
        }
        fn search(&self, _: &Path, _: &str, _: usize, _: (bool, bool)) -> Vec<Hit> {
            Vec::new()
        }
    }

    #[test]
    fn resumes_its_own_conversation_if_it_has_one() {
        let dir = tempfile::tempdir().unwrap();
        let files = Files(dir.path().to_path_buf());
        let id = SessionId::new();
        let cwd = Path::new("/work");
        // No transcript yet: start fresh.
        assert_eq!(resumable(&files, None, cwd, Some("c0"), id), None);
        std::fs::write(dir.path().join("c0.jsonl"), "{}\n").unwrap();
        assert_eq!(
            resumable(&files, None, cwd, Some("c0"), id).as_deref(),
            Some("c0")
        );
        // A neighbour's newer conversation in the same folder isn't ours.
        std::fs::write(dir.path().join("c1.jsonl"), "{}\n").unwrap();
        assert_eq!(
            resumable(&files, None, cwd, Some("c0"), id).as_deref(),
            Some("c0")
        );
        // Never told its conversation: the one hex named after it.
        std::fs::write(dir.path().join(format!("{id}.jsonl")), "{}\n").unwrap();
        assert_eq!(resumable(&files, None, cwd, None, id), Some(id.to_string()));
    }
}
