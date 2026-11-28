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
mod codex;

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
}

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
}

static CLAUDE: claude::Claude = claude::Claude;
static CODEX: codex::Codex = codex::Codex;

/// Every adapter, in order of preference.
pub fn all() -> [&'static dyn Tool; 2] {
    [&CODEX, &CLAUDE]
}

pub fn get(id: &str) -> Option<&'static dyn Tool> {
    all().into_iter().find(|t| t.id() == id)
}

/// The adapter for a program ("claude", "/opt/bin/claude", "codex.exe").
pub fn for_program(program: &str) -> Option<&'static dyn Tool> {
    all().into_iter().find(|t| t.program() == program)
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
