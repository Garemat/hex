// Mirrors crates/hex-protocol (JSON shape of DaemonMsg as emitted by the GUI backend).

export type AgentState =
  | { kind: "starting" }
  | { kind: "untracked" }
  | { kind: "working" }
  | { kind: "needs_attention"; reason: string | null }
  | { kind: "idle" }
  | { kind: "exited"; code: number | null };

export interface RepoInfo {
  /** The main clone; worktrees of one repo share it. */
  root: string;
  name: string;
  worktree: string;
  branch: string | null;
}

export interface SessionInfo {
  id: string;
  spell: string;
  title: string;
  cwd: string | null;
  state: AgentState;
  state_since_ms: number;
  last_activity_ms: number | null;
  agent_session_id: string | null;
  created_ms: number;
  repo?: RepoInfo | null;
  /** Token use from the agent's transcript (Claude Code only). */
  usage?: Usage | null;
  /** The name the user gave the conversation (/rename). */
  name?: string | null;
  /** The agent's own title for the conversation. */
  summary?: string | null;
  /** The piece of work it belongs to, and its role there. */
  work?: WorkTag | null;
  /** The agent stopped at a plan limit, as its own screen says. */
  limit?: LimitStop | null;
  /** The Docker sandbox it runs in, if it does. */
  sandbox?: string | null;
  /** That sandbox is in Docker's cloud. */
  cloud?: boolean;
  /** Its cloud sandbox is stopped while it sits idle; a key carries on. */
  paused?: boolean;
  /** Never paused while idle. */
  keep_awake?: boolean;
}

/** A session stopped at a plan limit. */
export interface LimitStop {
  kind: { type: "window"; window: string | null } | { type: "model"; model: string } | { type: "spend" };
  /** The tool's own words. */
  message: string;
  resets: string | null;
  resets_ms: number | null;
  /** The tool continues by itself at the reset. */
  waits: boolean;
  since_ms: number;
}

export interface ModelUsage {
  model: string;
  requests: number;
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens: number;
  cache_write_5m_tokens: number;
  cache_write_1h_tokens: number;
}

export interface Usage {
  model: string | null;
  /** Prompt size of the last request: how big the conversation is now. */
  context_tokens: number;
  input_tokens: number;
  output_tokens: number;
  cache_read_tokens: number;
  cache_write_tokens: number;
  requests: number;
  /** The same totals by model, for pricing. */
  by_model?: ModelUsage[];
  last_request_ms: number;
  cache_ttl_ms: number;
  /** The model's context window, when the tool records it (Codex). */
  context_window?: number | null;
}

export interface ProjectInfo {
  root: string;
  name: string;
}

export interface BranchInfo {
  name: string;
  /** Where it's checked out (the main clone or a worktree), if anywhere. */
  worktree: string | null;
  last_commit_ms: number | null;
}

export interface SearchHit {
  session: string;
  /** terminal: the session's screen and scrollback; you / agent: its Claude conversation. */
  source: "terminal" | "you" | "agent";
  lines_ago: number;
  time_ms: number | null;
  text: string;
  /** Where the match starts in `text`, in characters. */
  at: number;
}

export type InstructionScope = "managed" | "user" | "project" | "rules" | "local" | "import" | "agents";

export interface InstructionFile {
  path: string;
  scope: InstructionScope;
  /** For imports, how deep (1 = imported by a top-level file). */
  depth: number;
  bytes: number;
  lines: number;
  text: string;
  truncated: boolean;
  /** A rule with `paths:` front matter: loads only for matching files. */
  conditional: boolean;
}

/** The instruction files an agent started in `cwd` loads, in load order. */
export interface Instructions {
  cwd: string;
  files: InstructionFile[];
  /** Where a new project CLAUDE.md would go. */
  suggested: string;
  /** How the shared AGENTS.md reaches the focused session's tool. */
  handoff?: string | null;
  /** That tool gets the AGENTS.md text. */
  agents_md_used?: boolean;
}

export interface RepoDetails {
  root: string;
  name: string;
  head: string | null;
  branches: BranchInfo[];
  /** hex's git workflow here (docs/GIT.md). */
  git?: GitWorkflow | null;
}

/** hex's git workflow in one repo. */
export interface GitWorkflow {
  on: boolean;
  /** The profile (account) applied, from git.toml. */
  profile?: string | null;
  /** The profile git.toml matches, when it isn't the one applied. */
  matched?: string | null;
  /** Where PRs open: "GitHub", "Azure DevOps". */
  provider?: string | null;
  warnings: string[];
  /** What turning it on just did. */
  notes?: string[];
}

/** Where publishing a piece of work (push + PR) got to. */
export interface PublishInfo {
  state: "publishing" | "published" | "failed";
  stage?: string | null;
  message?: string | null;
  branch?: string | null;
  commit?: string | null;
  pr_number?: number | null;
  pr_url?: string | null;
  updated_ms: number;
}

/** A Docker sandbox, as sbx lists it, with what hex knows of it. */
export interface SandboxEntry {
  name: string;
  cloud: boolean;
  agent: string;
  /** sbx's word: running, stopped, stopping… */
  status: string;
  created?: string | null;
  cpus?: number | null;
  memory_mib?: number | null;
  /** When its TTL stops it (cloud). */
  expires?: string | null;
  folder?: string | null;
  /** hex made it for this session… */
  session?: string | null;
  /** …which is running now. */
  live: boolean;
  paused: boolean;
}

export interface SpellInfo {
  name: string;
  description: string | null;
  /** It can run teams (Claude Code, Codex). */
  teams?: boolean;
  /** Its program can be found. */
  installed?: boolean;
  /** The tool it runs ("claude", "codex"), when hex has an adapter for it. */
  tool?: string | null;
  /** Its program (none: your shell). */
  cmd?: string | null;
  /** The custom API it talks to. */
  endpoint?: Endpoint | null;
  /** Yours, from spells.toml (not a built-in). */
  custom?: boolean;
  /** Its size in Docker's cloud, if it sets one. */
  cloud_size?: string | null;
}

/** A spell's custom endpoint. hex never stores the key, only where to find it. */
export interface Endpoint {
  url: string;
  key_env?: string | null;
  key_cmd?: string | null;
  model?: string | null;
  /** Codex: "responses" (default) or "chat". */
  wire_api?: string | null;
}

/** A spell as Settings → Custom tools edits it. */
export interface SpellEdit {
  description: string | null;
  tool: string | null;
  cmd: string | null;
  endpoint: Endpoint | null;
}

/** A team a session can start as: a lead with agents on their own models. */
export interface TeamInfo {
  name: string;
  description: string;
}

export type SplitDir = "row" | "col";

export interface PaneNode {
  type: "pane";
  id: string;
  session: string | null;
  /** A document shown instead of a session. */
  doc?: DocRef | null;
  /** The piece of work the pane follows; its face changes with the stage. */
  work?: string | null;
}

/** A session's place in a piece of work. */
export interface WorkTag {
  id: string;
  role: "planner" | "reviewer" | "builder";
}

export type Stage = "planning" | "reviewing" | "reconciling" | "ready" | "building" | "verifying" | "done";

/** A piece of work: planned, maybe reviewed, then built, in one folder. */
export interface WorkInfo {
  id: string;
  folder: string;
  repo: RepoInfo | null;
  title: string;
  stage: Stage;
  planner: string | null;
  reviewer: string | null;
  builder: string | null;
  plan: number | null;
  reviewed: boolean;
  created_ms: number;
  /** The verifier, while it checks the build. */
  verifier?: string | null;
  /** The build gets verified when the builder finishes. */
  verify?: boolean;
  /** It was verified clean (VERIFY.md). */
  verified?: boolean;
  /** The commit the build finished at. */
  built_commit?: string | null;
  verify_note?: string | null;
  pr_text?: string | null;
  /** Publishing (push + PR), once started. */
  publish?: PublishInfo | null;
  /** The builder ran in a local Docker sandbox: publishing doesn't run the folder's own code here. */
  sandboxed?: boolean;
}

/** A document in a pane: a plan or review an agent wrote. */
export interface DocRef {
  path: string;
  /** The session it belongs to (edits can be sent back to it). */
  session?: string | null;
}

/** A saved revision of a plan. */
/** One of the kits a local sandbox starts with (cast dialog). */
export interface KitLayer {
  /** "org", "yours" or "project", in the order they're applied. */
  layer: string;
  name: string;
  detail: string;
  /** New or changed since you allowed it: hex asks before it's built. */
  asks: boolean;
  problem?: string | null;
}

export interface PlanRevision {
  n: number;
  saved_ms: number;
  title: string;
  reviewed: boolean;
  /** What kind of change it plans, as its planner said (feat, fix…). */
  kind?: string | null;
}

/** Background work (a second opinion), for a card. */
export interface TaskInfo {
  id: number;
  title: string;
  detail: string;
  state: "running" | "done" | "failed";
  path: string | null;
  session: string | null;
}

export interface SplitNode {
  type: "split";
  dir: SplitDir;
  children: Layout[];
  /** Fractions per child; equal split when missing or mismatched. */
  sizes?: number[];
}

export type Layout = PaneNode | SplitNode;

export interface Tab {
  id: string;
  name: string;
  layout: Layout | null;
  focused: string | null;
}

export interface Workspace {
  tabs: Tab[];
  active: number;
}

export type DaemonEvent =
  | { type: "welcome"; version: number; daemon_pid: number; build?: string }
  | { type: "sessions"; sessions: SessionInfo[] }
  | { type: "spells"; spells: SpellInfo[]; teams?: TeamInfo[] }
  | { type: "session_updated"; session: SessionInfo }
  | { type: "session_removed"; session: string }
  | { type: "error"; req: number | null; message: string }
  | { type: "workspace"; workspace: Workspace; origin: string | null }
  | { type: "approval_request"; approval: Approval }
  | { type: "approval_resolved"; id: number; allowed: boolean }
  | { type: "show_session"; session: string }
  | { type: "doc_updated"; path: string; session: string | null; kind: "plan" | "review" | "edit" }
  | { type: "task"; task: TaskInfo }
  | { type: "works"; works: WorkInfo[] }
  | { type: "work_removed"; work: string }
  | { type: "work_updated"; work: WorkInfo }
  | { type: "limits"; limits: PlanLimits[] }
  | { type: "connected" }
  | { type: "disconnected" };

/** Where new work would start, and why (hexd's router). */
export interface RouteInfo {
  tool: string | null;
  spell: string | null;
  /** The tool it would have used. */
  preferred: string | null;
  /** Why it moved, or a warning when it couldn't. */
  note: string | null;
  /** Routing is "ask": offer the switch rather than make it. */
  ask: boolean;
}

/** How much of a plan's limits a tool's account has used, as the tool reports it. */
export interface PlanLimits {
  tool: string;
  name: string;
  plan: string | null;
  windows: LimitWindow[];
  error: string | null;
  /** The tool says the account has hit a limit. */
  reached: string | null;
  /** When hexd last tried to read them. */
  checked_ms: number;
  /** When the windows were read (older than checked_ms after a failure; 0 before any). */
  read_ms: number;
}

/** One limit window: "5h", "week", "week (Sonnet only)". */
export interface LimitWindow {
  label: string;
  /** Percent used, 0-100. */
  used: number;
  /** When it resets, as the tool wrote it. */
  resets: string | null;
  resets_ms: number | null;
}

/** An action a model asked for, waiting for the user to allow it. */
export interface Approval {
  id: number;
  caller: string;
  title: string;
  details: [string, string][];
  expires_ms: number;
  /** Options to tick, answered with the approval. */
  choices?: { key: string; label: string; on: boolean }[];
  /** The buttons' words, for a card that's a choice rather than a permission. */
  labels?: { allow: string; reject: string } | null;
}

export const DAEMON_EVENT = "hex://daemon";
