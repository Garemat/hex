//! Wire protocol between `hexd` and its clients (the GUI and `hex-hook`).
//!
//! Messages are MessagePack (named fields, so adding fields stays compatible)
//! inside length-delimited frames over a local socket: a unix domain socket on
//! macOS/Linux, a named pipe on Windows. See [`transport`].

use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, fmt, path::PathBuf, str::FromStr};
use uuid::Uuid;

pub mod appimage;
pub mod assistant;
pub mod profile;
pub mod transport;
#[cfg(windows)]
pub mod winsec;

/// Bumped on breaking protocol changes.
pub const PROTOCOL_VERSION: u32 = 1;

/// Which build this is (see build.rs): version and git commit for releases,
/// version and a protocol fingerprint for dev builds. hexd reports it in
/// `Welcome`; a client from a different build should offer to restart hexd.
pub const BUILD: &str = env!("HEX_BUILD");

/// Env var set in every session pointing at that session's id.
pub const ENV_SESSION_ID: &str = "HEX_SESSION_ID";
/// Env var with the daemon socket address (also overrides the default).
pub const ENV_SOCKET: &str = "HEX_SOCKET";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SessionId(pub Uuid);

impl SessionId {
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl Default for SessionId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for SessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl FromStr for SessionId {
    type Err = uuid::Error;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Uuid::parse_str(s).map(Self)
    }
}

/// What the agent in a session is doing, as far as hex can tell.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AgentState {
    /// Spawned, no state signal received yet.
    Starting,
    /// The spell has no state adapter (e.g. a plain shell).
    Untracked,
    /// The agent is thinking or running tools.
    Working,
    /// The agent is blocked on the user (permission prompt, question, error).
    NeedsAttention { reason: Option<String> },
    /// The agent finished its turn and is waiting for a prompt.
    Idle,
    /// The process exited.
    Exited { code: Option<i32> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionInfo {
    pub id: SessionId,
    pub spell: String,
    pub title: String,
    pub cwd: Option<PathBuf>,
    pub state: AgentState,
    /// Unix ms when `state` last changed (drives "waiting for 4m" displays).
    pub state_since_ms: u64,
    /// Unix ms of the last known model API activity (drives the cache countdown).
    pub last_activity_ms: Option<u64>,
    /// The agent's own session id (e.g. Claude Code's), used for resume.
    pub agent_session_id: Option<String>,
    pub created_ms: u64,
    /// The git repository the session runs in, if any.
    #[serde(default)]
    pub repo: Option<RepoInfo>,
    /// Token use, read from the agent's transcript (Claude Code only).
    #[serde(default)]
    pub usage: Option<Usage>,
    /// What the user named the conversation (Claude Code's `/rename`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The agent's own short title for the conversation (Claude Code's
    /// summary), for sessions on a branch that says little ("main").
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// The piece of work it's part of, and its role there.
    #[serde(default)]
    pub work: Option<WorkTag>,
    /// The agent stopped at a plan limit, as its own screen says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<LimitStop>,
    /// The Docker sandbox it runs in, if it does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox: Option<String>,
    /// That sandbox is in Docker's cloud.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cloud: bool,
    /// Its cloud sandbox is stopped while it sits idle (not billed); a key
    /// typed into it starts it again and continues the conversation.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub paused: bool,
    /// Never paused while idle (the developer asked: something runs in the
    /// background that the agent isn't waiting on).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub keep_awake: bool,
}

/// A Docker sandbox, as `sbx ls` shows it, with what hex knows of it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxEntry {
    pub name: String,
    pub cloud: bool,
    /// The kit: claude, codex, shell...
    pub agent: String,
    /// sbx's word: running, stopped, stopping...
    pub status: String,
    /// RFC 3339.
    #[serde(default)]
    pub created: Option<String>,
    /// Cloud: its size, and when its TTL stops it (RFC 3339).
    #[serde(default)]
    pub cpus: Option<u32>,
    #[serde(default)]
    pub memory_mib: Option<u32>,
    #[serde(default)]
    pub expires: Option<String>,
    /// The project folder it works on.
    #[serde(default)]
    pub folder: Option<PathBuf>,
    /// hex made it, for this session...
    #[serde(default)]
    pub session: Option<SessionId>,
    /// ...which is running in hex now (stop it there, not here).
    #[serde(default)]
    pub live: bool,
    /// That session is paused while idle.
    #[serde(default)]
    pub paused: bool,
}

/// What to do to a sandbox from the list.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SandboxAction {
    Stop,
    Remove,
}

/// A session stopped at a plan limit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LimitStop {
    pub kind: LimitKind,
    /// The tool's own words ("You've hit your session limit · resets 3:45pm").
    pub message: String,
    /// When it resets, as written ("3:45pm (Europe/London)").
    #[serde(default)]
    pub resets: Option<String>,
    #[serde(default)]
    pub resets_ms: Option<u64>,
    /// The tool continues by itself at the reset (Claude Code does).
    #[serde(default)]
    pub waits: bool,
    pub since_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "type")]
pub enum LimitKind {
    /// A usage window is spent: "5h", "week", or unknown.
    Window { window: Option<String> },
    /// One model or model family is spent (Claude's Opus, fast mode);
    /// another model of the same tool can carry on.
    Model { model: String },
    /// A spending cap or credits ran out: waiting won't help.
    Spend,
}

/// A session's place in a piece of work.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkTag {
    pub id: String,
    /// "planner", "reviewer" or "builder".
    pub role: String,
}

/// Where a piece of work is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stage {
    /// The planner is working on the plan.
    Planning,
    /// Another provider is reviewing the plan, beside the planner.
    Reviewing,
    /// The planner is folding the review into the plan.
    Reconciling,
    /// The plan (and its review) is ready to read and build.
    Ready,
    /// A builder is building it (or fixing what the verifier found).
    Building,
    /// The builder said it's done; the verifier is checking the work,
    /// beside it.
    Verifying,
    /// The builder finished.
    Done,
}

/// A piece of work: planned, maybe reviewed, then built, in one folder.
/// It keeps one grid slot whose face follows the stage, and its history is
/// in the project's ledger.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkInfo {
    pub id: String,
    pub folder: PathBuf,
    #[serde(default)]
    pub repo: Option<RepoInfo>,
    /// The plan's title, once there is one.
    pub title: String,
    pub stage: Stage,
    pub planner: Option<SessionId>,
    pub reviewer: Option<SessionId>,
    pub builder: Option<SessionId>,
    /// The latest plan revision.
    pub plan: Option<u32>,
    /// That plan line had a second opinion (REVIEW.md).
    pub reviewed: bool,
    pub created_ms: u64,
    /// The verifier, while it checks the build.
    #[serde(default)]
    pub verifier: Option<SessionId>,
    /// Whether the build gets verified when the builder finishes (chosen at
    /// Build).
    #[serde(default)]
    pub verify: bool,
    /// The build was verified clean: the verifier found nothing to fix
    /// (at `built_commit`).
    #[serde(default)]
    pub verified: bool,
    /// The commit the builder finished at (what verify checked, and what
    /// gets published).
    #[serde(default)]
    pub built_commit: Option<String>,
    /// What verify found, for the PR ("by Codex, nothing to fix").
    #[serde(default)]
    pub verify_note: Option<String>,
    /// The PR text the builder gave with finish_build.
    #[serde(default)]
    pub pr_text: Option<String>,
    /// Publishing (push + PR), once it's started.
    #[serde(default)]
    pub publish: Option<PublishInfo>,
    /// The builder ran in a local Docker sandbox, which could write the
    /// folder. Publishing then doesn't run the folder's own code on this
    /// machine (docs/SANDBOX.md).
    #[serde(default)]
    pub sandboxed: bool,
}

/// One model's share of a conversation's usage.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelUsage {
    pub model: String,
    pub requests: u32,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    /// Cache writes for the 5 minute and the 1 hour cache (priced differently).
    pub cache_write_5m_tokens: u64,
    pub cache_write_1h_tokens: u64,
}

/// What a conversation has used so far, from its transcript.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    /// Model of the last request.
    pub model: Option<String>,
    /// Prompt size of the last request: how big the conversation is now.
    pub context_tokens: u64,
    /// Totals over the conversation's requests.
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_write_tokens: u64,
    pub requests: u32,
    /// The same totals split by model (a conversation can switch models),
    /// for pricing.
    #[serde(default)]
    pub by_model: Vec<ModelUsage>,
    /// When the last request finished (Unix ms)...
    pub last_request_ms: u64,
    /// ...and how long its prompt cache lives (5 minutes or an hour).
    pub cache_ttl_ms: u64,
    /// The model's context window, when the tool records it (Codex).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
}

/// Where a session sits in git. Worktrees of one repo share `root`, so the
/// GUI can group them as one project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoInfo {
    /// The main clone (for a linked worktree, the clone it belongs to).
    pub root: PathBuf,
    /// Display name: the main clone's directory name.
    pub name: String,
    /// Top of this checkout (the worktree itself).
    pub worktree: PathBuf,
    /// Current branch, or `None` when detached.
    pub branch: Option<String>,
}

/// Where a search hit was found.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HitSource {
    /// The session's terminal (scrollback and screen).
    #[default]
    Terminal,
    /// Something you said to the agent (from its transcript).
    You,
    /// Something the agent replied (from its transcript).
    Agent,
}

/// What `ReadSession` reads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadWhat {
    /// Prompts and replies from the agent's transcript (Claude Code only).
    Conversation,
    /// Lines of terminal output (scrollback and screen).
    Terminal,
}

/// One message (or terminal line) from `ReadSession`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TextEntry {
    pub source: HitSource,
    pub text: String,
    pub time_ms: Option<u64>,
}

/// A line of terminal text, or a message, that matched a search.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchHit {
    pub session: SessionId,
    /// Where the text comes from.
    #[serde(default)]
    pub source: HitSource,
    /// For terminal hits: lines from the bottom of the session's output
    /// (0 = the last line).
    pub lines_ago: u32,
    /// For conversation hits: when the message was written (Unix ms).
    #[serde(default)]
    pub time_ms: Option<u64>,
    /// The whole line (wrapped rows joined), cut short around the match.
    pub text: String,
    /// Where the match starts in `text`, in characters.
    pub at: u32,
}

/// Where an instruction file comes from, in Claude Code's terms.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstructionScope {
    /// Organisation-wide, set by an administrator.
    Managed,
    /// `~/.claude/CLAUDE.md` and `~/.claude/rules/`.
    User,
    /// `CLAUDE.md` / `.claude/CLAUDE.md` in the folder or one above it.
    Project,
    /// `.claude/rules/*.md` in the folder or one above it.
    Rules,
    /// `CLAUDE.local.md`: personal, usually git-ignored.
    Local,
    /// Pulled in by an `@path` line in another file.
    Import,
    /// `AGENTS.md`, read by other agents (Claude only if imported).
    Agents,
}

/// One instruction file loaded for a folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstructionFile {
    pub path: PathBuf,
    pub scope: InstructionScope,
    /// For imports, how deep (1 = imported by a top-level file).
    pub depth: u8,
    pub bytes: u64,
    pub lines: u32,
    /// The text, cut short at a limit (see `truncated`).
    pub text: String,
    pub truncated: bool,
    /// Rules with `paths:` front matter only load for matching files.
    pub conditional: bool,
}

/// The instruction files an agent started in `cwd` loads, in load order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Instructions {
    pub cwd: PathBuf,
    pub files: Vec<InstructionFile>,
    /// Where a new project instructions file would go (the checkout's top
    /// folder).
    pub suggested: PathBuf,
    /// How the shared AGENTS.md reaches the asked-about tool, in a line
    /// ("Codex reads it itself", "hex passes it in at start"...).
    #[serde(default)]
    pub handoff: Option<String>,
    /// That tool gets the AGENTS.md text (it reads it, or hex passes it).
    #[serde(default)]
    pub agents_md_used: bool,
}

/// A git project found on disk (a main clone, not a linked worktree).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectInfo {
    pub root: PathBuf,
    pub name: String,
}

/// What the cast dialog needs to pick a branch in a project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RepoDetails {
    pub root: PathBuf,
    pub name: String,
    /// Branch checked out in the main clone.
    pub head: Option<String>,
    /// Local branches, most recently committed first.
    pub branches: Vec<BranchInfo>,
    /// hex's git workflow here (hooks, account, PRs; see docs/GIT.md).
    #[serde(default)]
    pub git: Option<GitWorkflow>,
}

/// hex's git workflow in one repo.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitWorkflow {
    /// Turned on for this repo (hex's hooks are in its config).
    pub on: bool,
    /// The profile (account) applied, from git.toml.
    #[serde(default)]
    pub profile: Option<String>,
    /// The profile git.toml matches to this repo, if it's not the one applied.
    #[serde(default)]
    pub matched: Option<String>,
    /// Where PRs open: "GitHub", "Azure DevOps", or none.
    #[serde(default)]
    pub provider: Option<String>,
    /// Account mismatches and things to set up.
    #[serde(default)]
    pub warnings: Vec<String>,
    /// What turning it on just did (moved old hooks aside, …).
    #[serde(default)]
    pub notes: Vec<String>,
}

/// Where publishing a piece of work (push + PR) got to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublishInfo {
    /// "publishing", "published" or "failed".
    pub state: String,
    /// When failed: the step ("prepare", "checks", "push", "pr") and why.
    #[serde(default)]
    pub stage: Option<String>,
    #[serde(default)]
    pub message: Option<String>,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub commit: Option<String>,
    #[serde(default)]
    pub pr_number: Option<u64>,
    #[serde(default)]
    pub pr_url: Option<String>,
    pub updated_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchInfo {
    pub name: String,
    /// Where it's checked out, if anywhere (the main clone or a worktree).
    pub worktree: Option<PathBuf>,
    pub last_commit_ms: Option<u64>,
}

/// The GUI's tabs and split layouts. The daemon stores and shares it so it
/// survives GUI restarts and stays in sync between windows; it doesn't
/// interpret it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Workspace {
    #[serde(default)]
    pub tabs: Vec<Tab>,
    #[serde(default)]
    pub active: usize,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Tab {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub layout: Option<Layout>,
    /// Id of the focused pane.
    #[serde(default)]
    pub focused: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Layout {
    /// A slot showing one session, or empty.
    Pane {
        id: String,
        #[serde(default)]
        session: Option<SessionId>,
        /// A document shown in the pane instead of a session.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        doc: Option<DocRef>,
        /// The piece of work the pane follows (its face changes with the
        /// stage: planner, reviewer beside it, plan, builder).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        work: Option<String>,
    },
    Split {
        dir: SplitDir,
        children: Vec<Layout>,
        /// Fractions of the space per child; equal split if absent or mismatched.
        #[serde(default)]
        sizes: Vec<f32>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SplitDir {
    /// Side by side.
    Row,
    /// Stacked.
    Col,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpellInfo {
    pub name: String,
    pub description: Option<String>,
    /// It can run teams (Claude Code, Codex).
    #[serde(default)]
    pub teams: bool,
    /// Its program can be found (it isn't, e.g., a tool you don't use).
    #[serde(default = "yes")]
    pub installed: bool,
    /// The tool it runs ("claude", "codex"), when hex has an adapter for it.
    #[serde(default)]
    pub tool: Option<String>,
    /// Its program (`None`: the user's shell).
    #[serde(default)]
    pub cmd: Option<String>,
    /// The custom endpoint it talks to.
    #[serde(default)]
    pub endpoint: Option<Endpoint>,
    /// Its size in Docker's cloud, if it sets one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloud_size: Option<String>,
    /// It's one of the user's, in spells.toml (not a built-in).
    #[serde(default)]
    pub custom: bool,
}

/// A spell's custom endpoint (`[spells.<name>.endpoint]`): an Anthropic- or
/// OpenAI-compatible API the tool is pointed at. hex never stores the key:
/// it's read at each launch from a variable or a command's output, and
/// goes only to that session.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Endpoint {
    /// Base URL ("https://llm.example.com/v1", "http://localhost:11434").
    pub url: String,
    /// The environment variable (where hexd runs) holding the key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_env: Option<String>,
    /// A command printing the key (`secret-tool lookup …`, `op read …`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key_cmd: Option<String>,
    /// The model to use unless one is picked at launch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Codex only: the API it speaks, "responses" (default) or "chat".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wire_api: Option<String>,
}

/// A spell as Settings edits it; keys it doesn't cover (args, env, …) are
/// kept as they are in spells.toml.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpellEdit {
    #[serde(default)]
    pub description: Option<String>,
    /// "claude", "codex", or `None` for another program (`cmd`) or the
    /// shell (no `cmd`).
    #[serde(default)]
    pub tool: Option<String>,
    #[serde(default)]
    pub cmd: Option<String>,
    #[serde(default)]
    pub endpoint: Option<Endpoint>,
}

fn yes() -> bool {
    true
}

/// A team a session can start as: a lead with agents on their own models.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TeamInfo {
    pub name: String,
    pub description: String,
}

/// What an agent may do. Portable names, mapped per CLI.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentTools {
    /// Read and search the code.
    #[default]
    Read,
    /// Also search and fetch the web.
    Research,
    /// Whatever the CLI has.
    All,
}

/// An agent hex can run: a lead for a team, an agent a team hands work to,
/// or one hex runs on its own (the second opinion, the verifier). Defined
/// once, vendor-neutrally; models are named per CLI.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentDef {
    /// What it's for (and, for a team's agents, when to hand it work).
    pub description: String,
    /// Its instructions.
    pub prompt: String,
    /// Model per CLI (`claude`, `codex`); a CLI left out uses its default.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub models: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(default)]
    pub tools: AgentTools,
    /// It may save the plan (hex's `save_plan` tool).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub saves_plan: bool,
    /// Turn limit, where the CLI supports one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_turns: Option<u32>,
    /// For agents hex runs on their own: the CLI, `claude`, `codex` or
    /// `other` (the other provider from the session whose work it checks).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runs_on: Option<String>,
    /// Teams that can hand it work, besides the ones that list it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub teams: Vec<String>,
}

/// Where new work would start, and why.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct RouteInfo {
    /// The tool id, and an installed spell that runs it.
    pub tool: Option<String>,
    pub spell: Option<String>,
    /// The tool it would have used.
    pub preferred: Option<String>,
    /// Why it moved, or a warning when it couldn't ("Claude Code is at 93%
    /// of its 5h limit (resets 15:40), so this starts on Codex.").
    pub note: Option<String>,
    /// Routing is "ask": offer the switch rather than make it.
    #[serde(default)]
    pub ask: bool,
}

/// How much of a plan's usage limits an agent tool's account has used, as
/// the tool itself reports it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanLimits {
    /// The tool's id (`claude`, `codex`).
    pub tool: String,
    /// "Claude", "Codex".
    pub name: String,
    /// The plan, when the tool says ("max", "plus").
    #[serde(default)]
    pub plan: Option<String>,
    pub windows: Vec<LimitWindow>,
    /// Why they couldn't be read; windows are the last ones read.
    #[serde(default)]
    pub error: Option<String>,
    /// The tool says the account has hit a limit (Codex's
    /// `rateLimitReachedType`).
    #[serde(default)]
    pub reached: Option<String>,
    /// When hexd last tried to read them.
    pub checked_ms: u64,
    /// When the windows were read: older than `checked_ms` when the last
    /// try failed. 0 before any success.
    #[serde(default)]
    pub read_ms: u64,
}

/// One limit: the 5 hour window, the week, a model's own week.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LimitWindow {
    /// "5h", "week", "week (Sonnet only)".
    pub label: String,
    /// Percent used, 0-100.
    pub used: u8,
    /// When it resets, as the tool wrote it ("Nov 29, 11:50pm").
    #[serde(default)]
    pub resets: Option<String>,
    /// When it resets, when the tool gives a time.
    #[serde(default)]
    pub resets_ms: Option<u64>,
}

/// A provider of models: an agent tool and the company behind it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderInfo {
    /// The tool's program, as agents key their models (`claude`, `codex`).
    pub id: String,
    /// "Anthropic", "OpenAI".
    pub name: String,
    /// "Claude Code", "Codex".
    pub tool: String,
    pub models: Vec<ModelInfo>,
    /// Effort levels the tool takes.
    pub efforts: Vec<String>,
    /// Where the list came from.
    pub source: String,
    /// The tool is installed where hexd can find it.
    #[serde(default = "yes")]
    pub installed: bool,
    /// It can run hex's teams and checkers.
    #[serde(default)]
    pub teams: bool,
    /// It can run hex's assistant (with the user's login).
    #[serde(default)]
    pub assistant: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ModelInfo {
    /// What the tool is told (`opus`, `gpt-6.2-sol`).
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    /// Effort levels it takes, when it says.
    pub efforts: Vec<String>,
}

/// An agent as Settings shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentInfo {
    pub name: String,
    pub def: AgentDef,
    /// One of hex's own (it can be reset, not removed).
    pub builtin: bool,
    /// Changed (or added) in agents.toml.
    pub custom: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpawnRequest {
    pub spell: String,
    pub cwd: Option<PathBuf>,
    pub cols: u16,
    pub rows: u16,
    /// Model, effort level and first prompt, for spells that know how to
    /// pass them (see the spell's `model_args`, `effort_args`, `prompt_args`).
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default)]
    pub prompt: Option<String>,
    /// Start as this team (see hexd's `teams.rs`).
    #[serde(default)]
    pub team: Option<String>,
    /// For a team: get a second opinion on its plan without asking again
    /// (`Some(true)`), never (`Some(false)`), or per settings (`None`).
    #[serde(default)]
    pub second_opinion: Option<bool>,
    /// Where it runs: on this machine, or in a Docker sandbox.
    #[serde(default)]
    pub runtime: Runtime,
    /// In Docker's cloud: its size (`micro` … `xl`); else the spell's, then
    /// settings' `[sandbox] cloud_size`, then `small`.
    #[serde(default)]
    pub cloud_size: Option<String>,
}

impl SessionInfo {
    /// Where it runs.
    pub fn runtime(&self) -> Runtime {
        match (&self.sandbox, self.cloud) {
            (Some(_), true) => Runtime::Cloud,
            (Some(_), false) => Runtime::Sandbox,
            (None, _) => Runtime::Host,
        }
    }
}

/// Where a session runs (docs/SANDBOX.md).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Runtime {
    /// On this machine.
    #[default]
    Host,
    /// In a Docker sandbox (`sbx`) of its own.
    Sandbox,
    /// In a sandbox of its own in Docker's cloud (`sbx --cloud`), which
    /// shares nothing with this machine.
    Cloud,
}

/// A document in a pane: a plan or review an agent wrote, which the user
/// can read and edit.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocRef {
    pub path: PathBuf,
    /// The session it belongs to (edits can be sent back to it).
    #[serde(default)]
    pub session: Option<SessionId>,
}

/// A saved revision of a plan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlanRevision {
    pub n: u32,
    pub saved_ms: u64,
    /// Its first heading or line.
    pub title: String,
    /// It had a second opinion.
    pub reviewed: bool,
    /// What kind of change it plans, as its planner said: one of
    /// [`PLAN_KINDS`]. Names the branch it's built on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
}

/// One of the kits a sandbox starts with, for the cast dialog.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KitLayer {
    /// "org", "yours" or "project", in the order they're applied.
    pub layer: String,
    pub name: String,
    /// Where it comes from, and what it installs.
    pub detail: String,
    /// New or changed since you last allowed it: hex asks before it's built.
    pub asks: bool,
    /// Why it can't be used, if it can't.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub problem: Option<String>,
}

/// The kinds of change a plan can be, as in Conventional Commits; a
/// plan's branch is named `<kind>/<slug of its title>`.
pub const PLAN_KINDS: &[&str] = &[
    "feat", "fix", "docs", "chore", "refactor", "perf", "test", "ci", "build", "style",
];

/// Work hex is doing in the background (a second opinion), for a card.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TaskInfo {
    pub id: u64,
    pub title: String,
    pub detail: String,
    /// "running", "done" or "failed".
    pub state: String,
    /// What it produced, to open.
    pub path: Option<PathBuf>,
    pub session: Option<SessionId>,
}

/// An action waiting for the user to allow it: something a model asked
/// hex to do (start a session, type into one). Shown as a card; the action
/// runs exactly as described, once, if allowed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Approval {
    pub id: u64,
    /// Who asked ("Ask hex", "an MCP client").
    pub caller: String,
    /// What will happen, in a line ("Start Claude Code in ~/hex/work/app").
    pub title: String,
    /// The details that will be used, label then value.
    pub details: Vec<(String, String)>,
    /// When it lapses unanswered (Unix ms).
    pub expires_ms: u64,
    /// Options the user can tick on the card; answered with the approval.
    #[serde(default)]
    pub choices: Vec<Choice>,
    /// The buttons' words, for a card that's a choice rather than a
    /// permission ("Hand over to Codex" / "Wait"). Its no needs no reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub labels: Option<CardLabels>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CardLabels {
    pub allow: String,
    pub reject: String,
}

/// A yes/no option on an approval card ("Second opinion from Codex").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Choice {
    pub key: String,
    pub label: String,
    /// Ticked to start with.
    pub on: bool,
}

/// Client → daemon.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMsg {
    Hello {
        client: String,
        version: u32,
    },
    /// Stop hexd (e.g. to replace it with a newer build). Its sessions end
    /// and come back, from the manifest, when the next hexd starts.
    Shutdown,
    /// Replace hexd with a fresh one: it saves its sessions, starts `hexd`
    /// (a path; none for the same program, as rebuilt), and exits. The new
    /// one waits for the socket, then brings the sessions back.
    Restart {
        #[serde(default)]
        hexd: Option<String>,
    },
    ListSessions,
    ListSpells,
    /// Whether sessions can run in Docker sandboxes here
    /// (`DaemonMsg::SandboxStatus`).
    SandboxStatus {
        req: u64,
    },
    /// Every Docker sandbox, here and in Docker's cloud
    /// (`DaemonMsg::Sandboxes`).
    ListSandboxes {
        req: u64,
    },
    /// The kits a new local sandbox for `folder` would start with, and
    /// which still need the developer's yes (`DaemonMsg::SandboxKits`).
    /// Nothing is built or fetched.
    SandboxKits {
        req: u64,
        folder: PathBuf,
    },
    /// Stop or remove a sandbox no running session uses (`Done`).
    SandboxAction {
        req: u64,
        name: String,
        cloud: bool,
        action: SandboxAction,
    },
    Spawn {
        req: u64,
        spawn: SpawnRequest,
    },
    /// Start streaming a session's output (scrollback replay first).
    Attach {
        session: SessionId,
    },
    Detach {
        session: SessionId,
    },
    Input {
        session: SessionId,
        #[serde(with = "serde_bytes")]
        data: Vec<u8>,
    },
    Resize {
        session: SessionId,
        cols: u16,
        rows: u16,
    },
    /// Kill a running session, or remove an exited one.
    Kill {
        session: SessionId,
    },
    /// Keep a cloud session running while it's idle (`on`), or let it
    /// pause again. Answered with `SessionUpdated`.
    KeepAwake {
        session: SessionId,
        on: bool,
    },
    /// Fast-forward a cloud session's worktree here to the commits hex
    /// brought back from the cloud (`refs/hex/cloud/<session>`). Replies
    /// `Done`.
    TakeCloudCommits {
        req: u64,
        session: SessionId,
    },
    /// Open a shell in `session`'s Docker sandbox, as a session of its own
    /// (replies `Spawned`).
    SandboxShell {
        req: u64,
        session: SessionId,
    },
    /// End `sessions` (killing any still running) and forget them: they
    /// leave the sidebar and aren't restored. Replies `Done`.
    EndSessions {
        req: u64,
        sessions: Vec<SessionId>,
    },
    /// Forget a piece of work: end its sessions and drop it from hex's
    /// list. Its PLAN.md, revisions and ledger stay in the folder. Replies
    /// `Done`; every client gets `WorkRemoved`.
    RemoveWork {
        req: u64,
        work: String,
    },
    /// A raw hook payload (JSON) from an agent running in `session`.
    Hook {
        session: SessionId,
        payload: String,
    },
    GetWorkspace,
    /// Replace the stored workspace. `origin` identifies the sender so it can
    /// ignore the echo.
    SetWorkspace {
        workspace: Workspace,
        origin: String,
    },
    /// Find git projects: scanned under the home folder, plus the repos that
    /// `extra` folders (e.g. recently used ones) belong to.
    ListProjects {
        req: u64,
        #[serde(default)]
        extra: Vec<PathBuf>,
    },
    /// Branches and worktrees of the repo containing `path`.
    GetRepo {
        req: u64,
        path: PathBuf,
    },
    /// Find text in every session's scrollback and screen (case-insensitive).
    /// Replies `SearchResults`, newest matches first, at most `limit`.
    Search {
        req: u64,
        query: String,
        limit: u32,
        /// Only these kinds of text (empty: all).
        #[serde(default)]
        sources: Vec<HitSource>,
        /// Only these sessions (empty: all).
        #[serde(default)]
        sessions: Vec<SessionId>,
    },
    /// Read a session's conversation or terminal text (oldest first), for
    /// the assistant. Replies `SessionText`.
    ReadSession {
        req: u64,
        session: SessionId,
        what: ReadWhat,
        /// How many messages (or lines) to return...
        limit: u32,
        /// ...after skipping this many of the newest.
        #[serde(default)]
        skip: u32,
    },
    /// Run one of the assistant's tools (see [`assistant`]) with `input`
    /// (JSON). Replies `ToolOutput`.
    RunTool {
        req: u64,
        name: String,
        input: String,
        /// Who is asking, shown on approval cards.
        #[serde(default)]
        caller: String,
        /// The session asking, when it's an agent in one (its tools act on
        /// its own folder, e.g. `save_plan`).
        #[serde(default)]
        session: Option<SessionId>,
    },
    /// Read a markdown document (for a doc pane). Replies `Doc`.
    ReadDoc {
        req: u64,
        path: PathBuf,
    },
    /// Save a markdown document; a `PLAN.md` becomes a new plan revision.
    /// Replies `Doc`.
    WriteDoc {
        req: u64,
        path: PathBuf,
        text: String,
    },
    /// The saved revisions of the plan in `folder`. Replies `PlanRevisions`.
    PlanRevisions {
        req: u64,
        folder: PathBuf,
    },
    /// One revision of the plan in `folder`. Replies `Doc`.
    ReadPlan {
        req: u64,
        folder: PathBuf,
        revision: u32,
    },
    /// Start a builder in `folder` from plan `revision` (the latest when
    /// absent), restoring it as PLAN.md if it isn't the current one.
    /// Replies `Spawned`.
    BuildFromPlan {
        req: u64,
        folder: PathBuf,
        #[serde(default)]
        revision: Option<u32>,
        #[serde(default)]
        spell: Option<String>,
        #[serde(default)]
        team: Option<String>,
        /// Build on this new branch, in a worktree of its own, instead of
        /// in `folder` (a plan made on the main clone).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        branch: Option<String>,
    },
    /// Type `text` into a session as the user (one paste, then Enter), if
    /// its agent is waiting for a prompt. Replies `Done`.
    SendText {
        req: u64,
        session: SessionId,
        text: String,
    },
    /// The pieces of work (also sent on connect). Replies `Works`.
    ListWorks,
    /// Build a piece of work that's ready: end its planner and start a
    /// builder from the latest plan. Replies `Spawned`.
    BuildWork {
        req: u64,
        work: String,
        /// Verify the build when it's done; `None` follows settings.
        #[serde(default)]
        verify: Option<bool>,
        /// Build with this spell instead of the planner's (plan limits).
        #[serde(default)]
        spell: Option<String>,
        /// Build on this new branch, in a worktree of its own (a plan made
        /// on the main clone).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        branch: Option<String>,
    },
    /// Publish a built piece of work: checks, push, then find or open its
    /// PR (docs/GIT.md). Replies `Done`; progress comes as `WorkUpdated`.
    PublishWork {
        req: u64,
        work: String,
    },
    /// Turn hex's git workflow on or off for the repo at `path`. Replies
    /// `Repo` with its details as they are now.
    SetGitWorkflow {
        req: u64,
        path: PathBuf,
        on: bool,
    },
    /// Hand a session's work to another tool (`tool`, or the next with
    /// room): answered with `Spawned` (the new session) or an error.
    Handover {
        req: u64,
        session: SessionId,
        #[serde(default)]
        tool: Option<String>,
    },
    /// Which tool new work would start on, by the routing order and plan
    /// limits (answered with `Routed`). `from`: the tool it would use
    /// otherwise (a planner's, for its build), kept unless it's near its
    /// limit.
    Route {
        req: u64,
        /// It needs hex's teams.
        #[serde(default)]
        teams: bool,
        #[serde(default)]
        from: Option<String>,
    },
    /// Allow or refuse a pending [`Approval`].
    Approve {
        id: u64,
        allow: bool,
        /// The card's choices as answered (key → ticked).
        #[serde(default)]
        choices: std::collections::BTreeMap<String, bool>,
        /// Why, when refused: passed back to the model that asked.
        #[serde(default)]
        reason: Option<String>,
    },
    /// Read every tool's plan limits now (answered by a `Limits`
    /// broadcast).
    RefreshLimits,
    /// The model providers and their models (answered with `Providers`).
    ListProviders {
        req: u64,
    },
    /// The agents, built-in and the user's (answered with `Agents`).
    ListAgents {
        req: u64,
    },
    /// Add or change the user's spell `name` in spells.toml, or with `None`
    /// remove it. Answered with `Spells`.
    SaveSpell {
        req: u64,
        name: String,
        spell: Option<SpellEdit>,
    },
    /// Change agent `name` in agents.toml, or with `None` reset it to hex's
    /// own (removing one of the user's). Answered with `Agents`.
    SaveAgent {
        req: u64,
        name: String,
        def: Option<AgentDef>,
    },
    /// Ask hex's assistant, run on an agent tool with the user's own login
    /// (`tool`: "claude", "codex"; the default tool when `None`), a
    /// question in its conversation (started on first use). Progress comes
    /// as `AgentEvent`s, then the reply `AgentDone`.
    AgentAsk {
        req: u64,
        #[serde(default)]
        tool: Option<String>,
        model: String,
        system: String,
        text: String,
    },
    /// Send the tool one tiny prompt in a separate process; replies
    /// `AgentDone` carrying the answer.
    AgentTest {
        req: u64,
        #[serde(default)]
        tool: Option<String>,
        model: String,
    },
    /// Stop the assistant's answer, if any, and end its conversation.
    AgentStop,
    /// The instruction files (CLAUDE.md and friends) for an agent in `cwd`.
    GetInstructions {
        req: u64,
        cwd: PathBuf,
        /// The tool asked about ("claude", "codex"), for `handoff`.
        #[serde(default)]
        tool: Option<String>,
    },
    /// Create `dir/<name>` (AGENTS.md by default) if it doesn't exist;
    /// replies `Created`.
    CreateInstructions {
        req: u64,
        dir: PathBuf,
        #[serde(default)]
        name: Option<String>,
    },
    /// Check `branch` out in a worktree next to the main clone (creating the
    /// branch from the main clone's HEAD if `new_branch`). For an existing
    /// branch that's already checked out somewhere, returns that folder.
    CreateWorktree {
        req: u64,
        repo: PathBuf,
        branch: String,
        #[serde(default)]
        new_branch: bool,
    },
}

/// Daemon → client.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DaemonMsg {
    Welcome {
        version: u32,
        daemon_pid: u32,
        /// The daemon's [`BUILD`]. Empty from hexd older than this field.
        #[serde(default)]
        build: String,
    },
    Sessions {
        sessions: Vec<SessionInfo>,
    },
    /// Reply to `ListSandboxes`; `notes` say what couldn't be listed.
    SandboxKits {
        req: u64,
        kits: Vec<KitLayer>,
    },
    Sandboxes {
        req: u64,
        sandboxes: Vec<SandboxEntry>,
        #[serde(default)]
        notes: Vec<String>,
    },
    /// Reply to `SandboxStatus`: `note` says why not, when not; the same
    /// for Docker's cloud.
    SandboxStatus {
        req: u64,
        ready: bool,
        #[serde(default)]
        note: Option<String>,
        #[serde(default)]
        cloud_ready: bool,
        #[serde(default)]
        cloud_note: Option<String>,
    },
    Spells {
        /// Set when answering `SaveSpell`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        req: Option<u64>,
        spells: Vec<SpellInfo>,
        #[serde(default)]
        teams: Vec<TeamInfo>,
    },
    Agents {
        req: u64,
        agents: Vec<AgentInfo>,
    },
    Providers {
        req: u64,
        providers: Vec<ProviderInfo>,
    },
    Routed {
        req: u64,
        route: RouteInfo,
    },
    /// Plan limits for each tool that reports them: sent on connect, and
    /// whenever they change.
    Limits {
        limits: Vec<PlanLimits>,
    },
    Spawned {
        req: u64,
        session: SessionInfo,
    },
    SessionUpdated {
        session: SessionInfo,
    },
    SessionRemoved {
        session: SessionId,
    },
    Output {
        session: SessionId,
        #[serde(with = "serde_bytes")]
        data: Vec<u8>,
    },
    Error {
        req: Option<u64>,
        message: String,
    },
    /// The stored workspace: a reply to `GetWorkspace`, or broadcast after
    /// any `SetWorkspace` (carrying that request's `origin`).
    Workspace {
        workspace: Workspace,
        origin: Option<String>,
    },
    Projects {
        req: u64,
        projects: Vec<ProjectInfo>,
    },
    Repo {
        req: u64,
        repo: RepoDetails,
    },
    Instructions {
        req: u64,
        instructions: Instructions,
    },
    SearchResults {
        req: u64,
        hits: Vec<SearchHit>,
    },
    /// Reply to `ReadSession`. `total` counts every message (or line) there
    /// is, so the reader knows how far back it can go.
    SessionText {
        req: u64,
        total: u32,
        entries: Vec<TextEntry>,
    },
    ToolOutput {
        req: u64,
        output: String,
        failed: bool,
    },
    /// A model wants to act; broadcast to every client (and sent to each
    /// client as it connects, while pending).
    ApprovalRequest {
        approval: Approval,
    },
    /// A pending approval was answered or lapsed.
    ApprovalResolved {
        id: u64,
        allowed: bool,
    },
    Doc {
        req: u64,
        path: PathBuf,
        text: String,
        /// For a plan: its revision.
        revision: Option<u32>,
    },
    Done {
        req: u64,
    },
    PlanRevisions {
        req: u64,
        revisions: Vec<PlanRevision>,
    },
    Works {
        works: Vec<WorkInfo>,
    },
    WorkUpdated {
        work: WorkInfo,
    },
    /// A piece of work was removed (`RemoveWork`).
    WorkRemoved {
        work: String,
    },
    /// A document changed: a plan saved, a review written, an edit.
    /// `kind` is "plan", "review" or "edit".
    DocUpdated {
        path: PathBuf,
        session: Option<SessionId>,
        kind: String,
    },
    /// Background work started or finished.
    Task {
        task: TaskInfo,
    },
    /// Bring a session into view (the assistant's `show_session`).
    ShowSession {
        session: SessionId,
    },
    /// Progress of the `AgentAsk` `ask`, as JSON the assistant panel
    /// takes: `{"kind": "text" | "tool" | "tool_done", ...}`.
    AgentEvent {
        ask: u64,
        event: String,
    },
    /// The end of an `AgentAsk` (`end`: done, length, refused or steps) or
    /// `AgentTest` (`text`: the answer).
    AgentDone {
        req: u64,
        end: String,
        text: String,
    },
    /// A file the client asked for now exists.
    Created {
        req: u64,
        path: PathBuf,
    },
    WorktreeReady {
        req: u64,
        path: PathBuf,
    },
}

impl DaemonMsg {
    /// The request this answers, for replies to requests that carry a `req`.
    pub fn req(&self) -> Option<u64> {
        match self {
            DaemonMsg::Spawned { req, .. }
            | DaemonMsg::Projects { req, .. }
            | DaemonMsg::Repo { req, .. }
            | DaemonMsg::Instructions { req, .. }
            | DaemonMsg::SearchResults { req, .. }
            | DaemonMsg::SessionText { req, .. }
            | DaemonMsg::ToolOutput { req, .. }
            | DaemonMsg::AgentDone { req, .. }
            | DaemonMsg::Doc { req, .. }
            | DaemonMsg::Done { req, .. }
            | DaemonMsg::PlanRevisions { req, .. }
            | DaemonMsg::Agents { req, .. }
            | DaemonMsg::Providers { req, .. }
            | DaemonMsg::Routed { req, .. }
            | DaemonMsg::Created { req, .. }
            | DaemonMsg::WorktreeReady { req, .. }
            | DaemonMsg::SandboxStatus { req, .. }
            | DaemonMsg::Sandboxes { req, .. } => Some(*req),
            DaemonMsg::Error { req, .. } => *req,
            DaemonMsg::Spells { req, .. } => *req,
            _ => None,
        }
    }
}

/// What hex tells an agent in a Docker sandbox, in place of the long
/// instructions Docker's kits add. The developer's own `sandbox.md` (in
/// hex's config folder) comes after it. hexd writes it; the app shows it.
pub const SANDBOX_NOTES: &str = "\
# In a Docker sandbox

You're in a Docker sandbox: a VM of its own that shares only this project \
with the developer's machine. Install what you need (apt-get with sudo, \
npm, pip); it stays in the sandbox.

- Network: hosts the sandbox's policy doesn't allow are held until the \
developer allows them in hex. If a request fails with a proxy or \
connection error, say which host you need, and retry once it's allowed.
- Services on the developer's machine are at host.docker.internal, not \
localhost.
- Git: commit as usual, and leave pushing to hex: it pushes your commits \
from the developer's machine where the repo pushes after a commit, and \
the developer opens pull requests. Don't push or open pull requests from \
here, and there's no need to mention it.
- The repo's git config and hooks are read-only here.
";

#[cfg(test)]
mod tests {
    use super::*;
    use transport::{decode, encode};

    fn info() -> SessionInfo {
        SessionInfo {
            sandbox: None,
            cloud: false,
            paused: false,
            keep_awake: false,
            id: SessionId::new(),
            spell: "claude".into(),
            title: "claude".into(),
            cwd: Some("/tmp".into()),
            state: AgentState::NeedsAttention {
                reason: Some("permission: Bash".into()),
            },
            state_since_ms: 1,
            last_activity_ms: Some(2),
            agent_session_id: None,
            created_ms: 0,
            repo: Some(RepoInfo {
                root: "/r/hex".into(),
                name: "hex".into(),
                worktree: "/r/feat-x".into(),
                branch: Some("feat/x".into()),
            }),
            usage: Some(Usage {
                context_tokens: 1200,
                cache_ttl_ms: 3_600_000,
                ..Usage::default()
            }),
            name: Some("Release prep".into()),
            summary: None,
            work: Some(WorkTag {
                id: "w1".into(),
                role: "planner".into(),
            }),
            limit: None,
        }
    }

    fn workspace() -> Workspace {
        Workspace {
            tabs: vec![Tab {
                id: "t1".into(),
                name: "hex + lunachron".into(),
                layout: Some(Layout::Split {
                    dir: SplitDir::Row,
                    children: vec![
                        Layout::Pane {
                            id: "p1".into(),
                            session: Some(SessionId::new()),
                            doc: None,
                            work: None,
                        },
                        Layout::Pane {
                            id: "p2".into(),
                            session: None,
                            doc: Some(DocRef {
                                path: "/w/PLAN.md".into(),
                                session: None,
                            }),
                            work: None,
                        },
                    ],
                    sizes: vec![0.6, 0.4],
                }),
                focused: Some("p1".into()),
            }],
            active: 0,
        }
    }

    #[test]
    fn round_trips_msgpack() {
        let msgs = vec![
            DaemonMsg::SessionUpdated { session: info() },
            DaemonMsg::Output {
                session: SessionId::new(),
                data: vec![0, 1, 2, 255],
            },
            DaemonMsg::Error {
                req: None,
                message: "x".into(),
            },
            DaemonMsg::Workspace {
                workspace: workspace(),
                origin: Some("gui-1".into()),
            },
        ];
        for msg in msgs {
            let back: DaemonMsg = decode(&encode(&msg).unwrap()).unwrap();
            assert_eq!(back, msg);
        }
        let input = ClientMsg::Input {
            session: SessionId::new(),
            data: b"ls\r".to_vec(),
        };
        let back: ClientMsg = decode(&encode(&input).unwrap()).unwrap();
        assert_eq!(back, input);
        let set = ClientMsg::SetWorkspace {
            workspace: workspace(),
            origin: "gui-1".into(),
        };
        let back: ClientMsg = decode(&encode(&set).unwrap()).unwrap();
        assert_eq!(back, set);
    }

    #[test]
    fn workspace_accepts_the_gui_json() {
        // What the frontend sends through Tauri, with optional fields left out.
        let v = serde_json::json!({
            "tabs": [{
                "id": "t1",
                "name": "Side projects",
                "layout": {"type": "split", "dir": "col", "children": [
                    {"type": "pane", "id": "p1", "session": null},
                    {"type": "pane", "id": "p2"}
                ]}
            }]
        });
        let ws: Workspace = serde_json::from_value(v).unwrap();
        assert_eq!(ws.active, 0);
        let Some(Layout::Split {
            children, sizes, ..
        }) = &ws.tabs[0].layout
        else {
            panic!("expected a split");
        };
        assert_eq!(children.len(), 2);
        assert!(sizes.is_empty());
    }

    #[test]
    fn json_shape_is_tagged() {
        // The GUI forwards these to TypeScript as JSON; keep the shape stable.
        let v = serde_json::to_value(DaemonMsg::SessionUpdated { session: info() }).unwrap();
        assert_eq!(v["type"], "session_updated");
        assert_eq!(v["session"]["state"]["kind"], "needs_attention");
    }
}
