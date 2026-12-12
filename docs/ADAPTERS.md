# Tool adapters

Status: done for v0.2 (steps 1–5), plus Codex conversations (found from its rollouts, usage and reading, `codex resume <id>` on restore). And the assistant on any tool with an `Assistant` adapter (Claude Code: one stream-json process; Codex: `codex exec` per question, resuming its thread).

## Goal

hex runs agent tools (Claude Code, Codex, later Copilot, OpenCode, local
models) without naming any of them outside one file per tool. Adding a tool
is one adapter; a tool hex knows nothing about still runs as a plain
session. Nothing assumes a tool is installed: defaults are "the tool you
picked, else the first installed one".

Also in scope: `AGENTS.md` as the one source of project instructions,
handed to tools that don't read it natively at launch, and a merge for
projects that have both `CLAUDE.md` and `AGENTS.md`.

## Where tool knowledge lives today

About 19 files test `"claude"` / `"codex"` or `program()`:

| Concern | Today |
|---|---|
| Which spells are which tool | `Spell::program()` (file stem of `cmd`), `runs_claude()` |
| Model / effort / prompt flags | `Spell::option_template` match on program |
| Session id, resume | `Resume::Claude`, `launch_args` (`--session-id`, `--resume`) |
| State tracking | `Adapter::{None, ClaudeHooks, Activity}`, default by program; `hooks.rs` (hex-hook), `osc.rs` (OSC 7501, generic), `activity.rs` |
| Transcripts, usage, titles | `restore.rs` (`transcript_path`, `live_conversation`), `usage.rs`, `transcript.rs`, `tools.rs` (read_conversation, search) — Claude only |
| Folder trust | `trust.rs` match on program |
| Models | `providers.rs`: Claude list in code, Codex from `models_cache.json` |
| Teams | `teams.rs`: `supports()`, `claude_args` / `codex_args`, agent file writers |
| Checkers (second opinion, verifier) | `second.rs`: `reviewer()` args per program, `run()` background per program, `RUNNERS`, `who()` names |
| Defaults | `"claude"` fallbacks in `actions.rs` (build, cast), routing defaults, cast dialog default, assistant provider default |
| Instructions | `instructions.rs` mirrors Claude's CLAUDE.md lookup; panel is "CLAUDE.md" |
| App | `agents.ts` / `workpane.ts` guess the lead from `spell === "codex"`; `catalog.ts`; `settings.ts` labels |

## Design

### The `Tool` interface (hexd, `crates/hexd/src/tools/`)

One module per tool, `tools/claude.rs`, `tools/codex.rs`, behind a trait.
Capabilities a tool may not have are `Option`s, so a partial adapter is
fine and generic code checks for the capability, never the tool.

```rust
pub trait Tool: Send + Sync {
    fn id(&self) -> &'static str;              // "claude": the key agents' models use
    fn vendor(&self) -> &'static str;          // "Anthropic"
    fn name(&self) -> &'static str;            // "Claude Code"
    fn program(&self) -> &'static str;         // default cmd, and how spells are matched

    /// Launch: flags for model, effort, first prompt (templates, as today).
    fn options(&self) -> OptionTemplates;
    /// How hex follows its state when the spell doesn't say.
    fn state(&self) -> StateSource;            // Osc7501 | Hooks | Activity { patterns }
    fn trust(&self, folder: &Path) -> anyhow::Result<bool> { Ok(false) }
    fn catalog(&self) -> Catalog;              // models, efforts, source

    fn conversations(&self) -> Option<&dyn Conversations> { None }
    fn teams(&self) -> Option<&dyn Teams> { None }
    fn instructions(&self) -> Instructions;    // native file(s), how to inject text
    fn headless(&self) -> Option<&dyn Headless> { None }
    /// A spell's custom endpoint: arguments, environment, and the vendor's
    /// own key variables to drop. Default: the OPENAI_* variables.
    fn endpoint(&self, ep: &Endpoint) -> Wiring { openai_wiring(ep) }
}

/// Resume and transcripts (Claude today; Codex can follow: `codex resume`,
/// rollouts in ~/.codex/sessions).
pub trait Conversations {
    fn start_args(&self, id: &str) -> Option<Vec<String>>;   // pick the id up front, if the tool allows
    fn resume_args(&self, id: &str) -> Vec<String>;
    fn find(&self, cwd: &Path, pid: Option<u32>, known: Option<&str>) -> Option<Conversation>;
    // Conversation { id, transcript: PathBuf } feeds usage, titles, read_conversation, search.
    fn usage(&self) -> Option<&dyn UsageReader> { None };
}

/// Running hex's teams and checkers: agents, hex's MCP server, read-only mode.
pub trait Teams {
    fn write_agents(&self, folder: &Path, agents: &[(&str, &AgentDef)]) -> anyhow::Result<()>;
    fn session_args(&self, ctx: &McpCtx, scope: McpScope, read_only: bool,
                    instructions: &str, auto_approve: &[&str]) -> Vec<String>;
}

/// One-shot runs without a terminal (background checker fallback; later,
/// the assistant on any tool).
pub trait Headless { fn command(&self, prompt: &str, model: Option<&str>, out: &Path) -> Command; }
```

A registry, `tools::all()`, lists the adapters in preference order.
`tools::of(spell)` finds a spell's tool: by an explicit `tool = "claude"` in
spells.toml (for wrappers like a `cmd = "my-claude.sh"`), else by program.
Spells keep their overrides (`adapter`, `resume`, `*_args`); the defaults
now come from the tool instead of `match program`.

### Tools without an adapter

A spell for any other CLI keeps working as now (option templates, the
activity heuristic), and gains `tool = "<id>"` (to borrow an adapter, for
wrappers) and an optional static `models` list for the dropdowns. A
separate `tools.toml` was considered and dropped for now (see the review).

### Instructions: AGENTS.md, handed over at launch

- Source of truth: `AGENTS.md`, found the way Codex does (project root down
  to the folder), plus a user-level `~/.config/hex/AGENTS.md`.
- At launch, for a tool whose `instructions()` says it doesn't read
  `AGENTS.md` natively (Claude Code), hex passes the text in: for Claude,
  folded into the one `--append-system-prompt` it already sends for teams
  (one flag, last, as now); for Codex it's native, so nothing is added.
- Not passed when the tool already gets it: e.g. a `CLAUDE.md` that
  imports `@AGENTS.md` (hex's instructions lookup already resolves imports).
- Size: capped (warn past ~8k tokens); it's sent once per session start and
  cached by the tool like its own instruction files.
- The panel becomes **Instructions**: edits `AGENTS.md`; shows tool-native
  files (`CLAUDE.md`, `.github/copilot-instructions.md`) read-only beneath,
  marked "only <tool> reads this". Where both have real content, **Merge
  into AGENTS.md** shows the combined text (AGENTS.md first, then the
  native file's lines not already in it) for you to edit and save; then
  offers to replace the native file with an `@AGENTS.md` import or delete
  it. Nothing is written without you saving.

### Defaults

- New setting `default_tool` (Settings → Agents): "first installed" unless
  set. Every `"claude"` fallback (build, cast, routing defaults, cast
  dialog) uses it.
- The assistant's "Claude Code" provider becomes "an agent tool, headless"
  over `Headless` (Claude now; Codex `exec` can follow). API providers
  (Anthropic API, OpenAI-compatible) stay as they are.

### Protocol / app

- `SpellInfo` gains `tool: Option<String>`; `ProviderInfo` comes from the
  registry (`id`, vendor, name, models, efforts, installed).
- The app stops guessing tools from spell names: lead = the session's
  `spell → tool`. `agents.ts`, `workpane.ts`, `cast.ts`, `settings.ts` read
  ids and names from hexd.

## Second opinion (Codex, review mode, 29k tokens) and what changed

1. **"Read-only" is three controls, not one.** Codex has a sandbox, an
   approval policy and MCP tool approvals; Claude's Edit/Write denylist
   alone leaves Bash (a shell writes files too), so a Claude reviewer or
   read-only lead also has Bash disallowed; and hex's own MCP tools write
   outside any sandbox.
   → Adapters take a **role** (`Lead`, `Builder`, `Reviewer`, `Verifier`)
   and map it to their own controls. hexd enforces MCP scope server-side
   by the calling session's role: `save_review` only from a reviewer or
   verifier session, `save_plan` only from a planning session,
   `finish_build` only from a builder. A test checks a reviewer can hand
   back while workspace writes are blocked (Codex). Claude verifiers keep
   Bash, so they can run tests; it asks before running commands, in the
   pane you're watching.
2. **Codex resume isn't Claude's.** `codex resume` is a subcommand, the
   id is Codex's (hex can't choose it), and two sessions in one folder
   make "the latest" ambiguous. → Adapters build the **whole argv** (not
   flags appended to a spell's), and Codex keeps re-run on restore in
   v0.2. `Conversations` stays Claude-only for now.
3. **Instructions differ by tool.** Codex reads its own home file and
   `AGENTS.override.md`, with a size limit, and would ignore a hex
   user-level file; `-c developer_instructions` replaces any value the
   user configured. → No hex user-level instructions file; repositories
   use `AGENTS.md`. Codex gets nothing extra (native). Claude gets the
   repository's `AGENTS.md` chain at launch on **every** launch path
   (plain casts, teams, checkers, restores, headless), capped at Codex's
   size limit, skipped when a `CLAUDE.md` already imports it.
   `developer_instructions` stays for team briefs only, and hex keeps a
   configured value by prepending it.
4. **Teams, checkers and headless runs need separate contracts.** →
   `launch(role, ctx) -> Result<LaunchSpec { program, args, env }>` per
   adapter, fallible; agent files a separate optional capability;
   `Headless` returns a command *and* decodes its result and usage, so
   `second.rs` holds no vendor parsing.
5. **Defaults must resolve to a spell that can do the job.** → hexd picks
   by role: the default tool's spell, else the first installed spell
   whose tool has the capability; checkers keep preferring another
   provider; explicit pins win; with nothing eligible, the action is
   shown unavailable and plain sessions still work. Legacy
   `resume = "claude"` keeps working for wrappers.
6. **Test the risky seams first; trim the rest.** → Live Codex checks in
   step 2 (team MCP handback, reviewer restrictions). `tools.toml` is
   dropped for now: a spell already takes option templates, and gains a
   `tool` key and an optional static `models` list. The merge is
   simplified (no line de-duplication, which breaks Markdown and relative
   imports): see Instructions.

Kept, as Codex agreed: the registry with optional capabilities and
explicit tool ids for wrappers; hexd publishing tool identity and
capabilities so the GUI stops guessing from spell names; `AGENTS.md` as
the shared convention, read natively where possible; plain PTY sessions,
spell overrides and commit-sized steps.

Instructions passed to Claude at launch, three rules (agreed after the
review): it's **labelled** ("Project instructions from AGENTS.md in
<repo>") so the model knows where it came from; it's only passed for
folders the tool **trusts** (an untrusted clone's AGENTS.md would
otherwise land at system level); and it's **skipped** when a `CLAUDE.md`
already imports `@AGENTS.md`.

The merge, simplified: **Move into AGENTS.md** opens the editor on
`AGENTS.md` with the `CLAUDE.md` text appended under a heading, for you
to tidy and save; then offers to replace `CLAUDE.md` with `@AGENTS.md`.
Nothing is de-duplicated or written for you.

## Steps (a commit each)

1. **Registry and launch.** `tools/` with the trait; Claude and Codex
   adapters own program matching, whole-argv launch by role, option
   templates, default state source, trust, catalog. `spells.rs`,
   `trust.rs`, `providers.rs` delegate. Snapshot tests of the exact argv
   each adapter builds today, written *before* the move. Wrappers
   (`tool = "claude"`) and a no-tools-installed start are tested here.
2. **Teams and checkers.** `teams.rs` and `second.rs` call the adapters
   by role; server-side MCP scope by role; `Headless` with result
   decoding. Live Codex run: team handback and reviewer restrictions.
3. **Conversations.** `restore.rs`, `usage.rs`, `transcript.rs`,
   `tools.rs` through `Conversations` (Claude); others "no transcript".
4. **Defaults and app.** Selection by role in hexd; `default_tool`
   setting; tool ids/capabilities to the app; no tool names in the app
   outside display strings from hexd.
   *Done, plus:* routing rules can name one of hex's agents instead of
   a team (the small-change rule uses the builder agent, so it's Sonnet
   on Claude Code and that agent's pick elsewhere, rather than "sonnet"
   everywhere), and an empty tool means the default. *Left for later:*
   the assistant's "Claude Code" provider running on any tool's headless
   mode (it still needs Claude Code).
5. **Instructions.** `AGENTS.md` lookup (Codex's rules), launch injection
   for Claude on every path, the Instructions panel, Move into AGENTS.md.

Each step keeps the e2e suite green.

## Risks

- **Behaviour drift in the move.** Mitigation: step 1 is a pure refactor
  under the existing tests; add unit tests per adapter for the args they
  produce (snapshot the exact argv for Claude and Codex team launches).
- **Double instructions** (native read + injection) waste tokens. The
  adapter says what it reads natively; injection is skipped then.
- **Over-abstracting** from two examples. The trait is cut along what both
  tools actually differ in today; Copilot via `tools.toml` tests it.
- **`--append-system-prompt` is single-valued** for Claude: team brief and
  AGENTS.md text must be joined into one value.
- **Windows**: program matching by stem, `.cmd` shims (already handled for
  the assistant) move into the registry's `installed` check.

## Tools without an adapter (2026-12-04)

Agent tools hex knows by name but has no adapter for (GitHub Copilot
CLI `copilot`, Gemini CLI `gemini`, OpenCode `opencode`, Cursor Agent
`cursor-agent`, Aider `aider`) are offered as spells when they're on the
PATH (`BASIC` in `spells.rs`), described as basic support: a plain
terminal, with no state tracking, resume, teams, plan limits or sandbox
setup. They can be cast and tried; one that people use gets a real
adapter. A spell of the same name in spells.toml replaces it.
