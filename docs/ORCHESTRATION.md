# Teams, handoffs and routing

Design notes for the assistant's write tools and for starting work with
the right models: a planning session that keeps its main context clean,
a handoff from plan to build, and choosing models without locking into
one vendor. Status: steps 1 (approvals and the action tools), 2 (teams
and `save_plan`, on Claude Code and Codex), 3 (the second pass) and 4
(work folders, plans and reviews in the grid, building from a chosen plan
revision) and 5 (routing rules) are built.

## Measured: delegation vs one agent (2026-11-27)

One planning task (package a small Python CLI for PyPI, with some
research), Claude Code 2.1.326, `claude -p`, Sonnet 5.5 at medium effort,
read and web tools, no file changes. A ran alone; B had a Haiku
researcher (low effort) and the plan team's brief on when to delegate.

| | Sonnet (lead) | Haiku | Total | Turns | Plan |
|---|---|---|---|---|---|
| A, one agent | 109k cache read, 57k cache write, 3.1k out | 23k in, 3.0k out | $0.28 | 9 | 797 words, 7 sections |
| B, with researcher | 100k cache read, 60k cache write, 2.8k out | 23k in, 1.4k out | $0.30 | 7 | 759 words, 6 sections |

Within noise of each other, and the plans matched in structure and
substance. Haiku shows up in A too: Claude Code uses it for its own web
fetches. What dominated both was the lead's fixed context, about 57k
tokens written to cache for Claude Code's own prompt and tools, paid
again by every new session.

So:

- Delegation stays the lead's call, steered by the brief (delegate only
  lookups that would take many steps), not forced on. On small tasks it
  neither helps nor hurts much.
- The savings are in routing at the start: the right model for the
  lead (Haiku for questions, Sonnet for small changes, the planner only
  for planning), and not starting a new session for something an
  existing one can do, since each new session pays the ~57k again.
- A second opinion costs another session on the other provider (51k to
  196k input in our runs, mostly cached): worth it for plans that matter,
  which is why it's decided per team.

One sample on one task; worth repeating on a larger plan before
changing defaults.

The second pass has two runners, `codex` and `claude`, both run by hexd on
the user's own login as an interactive, read-only session (Codex: `-s
read-only -a never`; Claude Code: Edit, Write and Bash disallowed) with hex's MCP
server in `--review` scope. The reviewer hands its answer back with
`save_review`, and hexd ends the session then. (The first version ran
`codex exec` / `claude -p`, whose raw log read badly beside the planner.)
Where a runner can't run as a session, it falls back to a background run. The planned
`api` runner (an API key provider) is left out for now: keys live in the
app's keychain, never in hexd, so it needs hexd to ask the app to make
the call. The subscription runners cover the cross-vendor case.

Learned while building step 2:

- Claude Code 2.1.326 honours `--agents` only with `--print`; interactive
  sessions ignore it. Both adapters therefore write agent files into the
  session folder (`.claude/agents/hex-*.md`, `.codex/agents/hex-*.toml`),
  excluded from git through `.git/info/exclude`.
- A session inheriting Claude Code's own process markers
  (`CLAUDE_CODE_CHILD_SESSION` and the like, when hexd was started from a
  Claude session) runs as Claude's child: no transcript, no agents. hexd
  drops those markers at startup.
- Claude's list-taking flags (`--mcp-config`, `--allowedTools`, ...)
  swallow a trailing prompt, so team arguments end with
  `--append-system-prompt`, which takes one value.
- Codex only starts MCP servers in trusted folders, and asks before
  calling MCP tools; hex sets
  `mcp_servers.hex.tools.save_plan.approval_mode = "approve"` for its own
  tool. In a read-only sandbox the model may assume it can't save a plan,
  so the brief says hex writes the file.

## Goal

The fewest tokens that still get the right answer. Cutting output
quality to save tokens costs more later (rework, a second attempt), so
that's not the aim. Waste is: agents that duplicate each other, context
that's read and never used, and big models doing small jobs.

## What we found

**Agent CLIs already do the orchestration.** Claude Code, Codex and
opencode all have subagents, and each subagent can have its own model:

- Claude Code: `--agents '<json>'` at launch (or `.claude/agents/*.md`),
  each agent with `description`, `prompt`, `tools`, `model`, `effort`,
  `permissionMode`, `isolation: worktree`. Only the subagent's final report
  comes back to the main conversation; its searches and reads stay in its
  own context. Subagents can nest up to three levels.
- Codex: `.codex/agents/*.toml` with `model` and `model_reasoning_effort`.
- opencode: `.opencode/agents/*.md` with `mode: subagent` and
  `model: provider/model-id`.

So hex doesn't need its own orchestrator. A "team" is a normal spell
session started with a generated set of subagents. The top session (the
one you see in hex) delegates to them, and they report back to it. That
does what the work hook does today, with no hook.

**Orchestrator vs worker models.** Anthropic's research system used an
Opus lead with Sonnet workers and beat single-agent Opus by about 90%. But
it also found:

- multi-agent runs use about 15× the tokens of a chat;
- vague delegation (short task briefs) caused duplicated work and gaps;
- it suits wide, parallel work, and fits most coding poorly, because the
  agents need the same context.

For planning, the planner's quality matters most: it does the thinking
and writes the plan. The orchestrator's job is to frame the task well,
delegate and stay focused. Sonnet is a reasonable default orchestrator,
since it writes good briefs and costs less. Every model is a setting.

**Thinking routing is mostly built in.** Current Claude models use
adaptive thinking: they decide how much to think per request. The levers
left are `effort` per role and the model per role. Claude Code also has
`opusplan`, which runs Opus in plan mode and Sonnet otherwise. hex
shouldn't try to route thinking per message. It sets effort and model per
role when a session starts.

**Routing happens once per task, not per message.** RouteLLM-style routers
pick a model for each chat prompt, and LiteLLM's router balances endpoints.
hex's decision is a different one: "what kind of session should this work
start as?" That's made once, when the work begins, so an LLM choosing from
a short list of teams is enough. No classifier is needed.

## Second-pass review (Codex, 2026-11-27)

The plan was reviewed by Codex (`codex exec`, read-only, ephemeral) to try
the second-pass idea by hand. It cost about 148k input tokens (118k of
them cached) and 2k output, mostly from reading the files the brief
pointed it to. So briefs should name only the files that matter. Changes
it led to:

- **Plans are saved through hex, not `Write`.** A lead in plan mode keeps
  its subagents in plan mode (confirmed in Claude Code's docs), so a
  planner couldn't write `PLAN.md`. Planners call a hex MCP tool,
  `save_plan`, which stores a numbered revision. That also works the same
  for every agent CLI. Leads don't use plan mode.
- **Explicit plan sessions run on the planner model directly.** No sonnet
  orchestrator in front of an opus planner when the whole session is
  planning; that layer only adds rereading. The planner subagent is for
  planning in the middle of other work, where keeping the main context
  clean pays. Delegate only bounded lookups. Compare token totals against
  a single-agent baseline (hex already reads usage from transcripts)
  before turning delegation on by default.
- **Approvals are single-use and bound to the exact action.** Each one is
  owned by hexd, expires, is cancelled if the caller disconnects, and is
  matched to the resolved action (spell, folder, model, prompt text).
  Retries can't run an action twice. Waiting calls need long timeouts
  (today's 30s `RunTool` timeout would cut them off).
- **The gate is for consent, not security.** It stops a model from acting
  without you. It isn't a sandbox: any process running as you can already
  use hexd's socket. The docs say so plainly.
- **MCP access is scoped.** The assistant (and MCP clients you add) see
  every session. Team sessions get a team scope: their own sessions,
  `save_plan` and `second_opinion`, not unrelated transcripts.
- **`send_prompt` only goes to an agent waiting for a prompt.** That's
  checked when the card is shown and again at delivery, and only for
  adapters that report state (Claude Code via OSC 7501). Otherwise the
  bytes could land in a shell or a permission prompt.
- **Build from a specific plan revision,** chosen explicitly, not from
  "idle with a `PLAN.md`".
- **The second-pass runner is locked down:** no stdin, a timeout, bounded
  output, no extra MCP servers or hooks, one run per plan revision, and a
  bounded evidence bundle for API reviewers.
- **Prove portability early.** Codex is installed now, so the teams step
  includes a Codex lead adapter (`name`, `description`,
  `developer_instructions` per agent), with generated config kept
  session-scoped so it never lands in the project or its commits.

## Plan

### 1. Write tools with a confirmation gate

Tools in hexd, served to every provider and over MCP:

- `cast_session`: spell, folder (or a new empty project), branch or new
  worktree, model, effort, permission mode, team, first prompt.
- `send_prompt`: type a message into a session and press Enter.
- `show_session`: switch the GUI to a session (no confirmation needed).

Every write tool waits for the user. hexd broadcasts a confirmation
request; the GUI shows a card in the panel with exactly what will run
(Run / Cancel); the tool call waits for the answer or times out. The gate
lives in hexd, so it also covers MCP clients. Setting:
`assistant.confirm = "always"` for now, `"auto"` later. Sessions are never
started with permission-skipping flags.

### 2. Teams

hex defines its own planning agents and plan format (`PLAN.md` in the
work folder). It doesn't depend on any one tool's plan mode, so other
agent CLIs can run the same teams.

**When planning starts.** No phrase-matching hook. Two ways in:

- The lead's own judgment: the planner's description tells the lead to
  use it when you ask to plan, or when the conversation turns into
  designing a multi-step change. The model reads the whole context, which
  beats matching phrases like "let's plan this out".
- Explicitly: a Plan team in the cast dialog, or the assistant starting
  one (step 4).

**Keeping it efficient.** These rules are built into the team and the
lead's brief:

- A small fixed roster: one planner, a researcher for specific lookups,
  and an optional second pass. No open-ended fan-out.
- Scale effort to the task (as Anthropic's research system does): a
  small change is planned by the lead alone; only a real multi-step
  change goes to the planner.
- Complete briefs: the lead hands the planner the goal, constraints and
  what's already decided, so it doesn't re-derive them.
- Results go in files: the planner writes `PLAN.md` and returns a short
  summary plus the path, so the plan isn't copied into the lead's
  context.
- Cheap models for cheap jobs: the researcher runs on the quick model at
  low effort. Planners get read-only tools plus writing the plan file,
  and a turn limit.

**Second pass from another provider.** A second planner from a different
vendor (e.g. GPT alongside Claude) catches gotchas the first one misses.
It costs a lot of tokens, so it's a setting:

```toml
[planning.second_pass]
when = "ask"          # always | ask | never
mode = "review"       # review: critique PLAN.md (cheaper)
                      # independent: plan from the same brief, then compare (wider, ~2x)
runner = "codex"      # codex: a read-only Codex session in the work folder, your Codex login
                      # api: one of the assistant's providers (OpenAI-compatible, Claude API)
model = "gpt-5.5"
```

The lead runs it through a hex MCP tool (`second_opinion`), because
Claude Code's own subagents only run Claude models. hex starts the other
provider. With `when = "ask"`, the request appears as a confirmation card
in hex. The result goes to `REVIEW.md` (or `PLAN-<model>.md`), and the
lead reconciles it into `PLAN.md`. With the `codex` runner the reviewer
can read the code; with `api` it gets the plan and the lead's brief.

#### Team definitions

A team is a vendor-neutral definition in settings, translated per agent
CLI. Roles name models through a role table, so swapping vendors or
models means changing one table:

```toml
[models]              # any model id the agent CLI accepts
orchestrator = "sonnet"
planner = "opus"
builder = "sonnet"
quick = "haiku"

[teams.plan]
description = "Plan a large piece of work before building it"
spell = "claude"
lead = { model = "orchestrator", effort = "medium", permission = "plan" }
brief = "Delegate planning to the planner; keep this conversation for decisions. The plan goes in PLAN.md."

[teams.plan.agents.planner]
description = "Writes the implementation plan. Use for any planning or design work."
model = "planner"
effort = "high"
tools = ["Read", "Grep", "Glob", "WebSearch", "WebFetch", "Write"]
prompt = "You plan software work. Write the plan to PLAN.md: goals, steps, risks, open questions."

[teams.plan.agents.researcher]
description = "Looks things up: docs, libraries, the existing code."
model = "quick"
effort = "low"
tools = ["Read", "Grep", "Glob", "WebSearch", "WebFetch"]
prompt = "Find what's asked and report it briefly, with sources."
```

Adapters: Claude first (`--model`, `--effort`, `--permission-mode`,
`--agents <json>`, `--append-system-prompt <brief>`); Codex and opencode
later, by writing their agent files into the work folder. A built-in
`plan` team ships with defaults. The cast dialog gets a Team choice, and
`cast_session` takes `team`.

### 3. Isolated work folders and handoffs

- New work gets its own folder (default `~/hex/work/<slug>`, set in
  Settings), `git init`ed, so the session sees only that project.
- The plan lives in a file (`PLAN.md`), not only in the conversation.
  Files survive context limits and compaction, and the next session can
  read them.
- Handoff: when a plan session goes idle with a `PLAN.md`, hex offers
  "Build from plan". That starts a fresh session on the builder model in
  the same folder, with "Implement PLAN.md" as its first prompt. The
  assistant can suggest it too, through `cast_session`.

### 4. Routing rules

A short table in Settings → Assistant maps kinds of work to teams or
models, e.g. "plan a new app or large feature → team `plan`", "fix or
build something specific → builder model", "quick question → quick
model". The assistant picks a row and gives its reason on the
confirmation card ("team plan: you asked to plan a large new app"), and
you can change it before running. Defaults are sensible; the table can be
edited.

### Order

1. Approvals in hexd (single-use, bound, expiring) and the confirmation
   card; then `cast_session`, `send_prompt` (waiting agents only) and
   `show_session`; MCP scopes.
2. `save_plan` with revisions; teams with Claude and Codex lead adapters
   and the built-in `plan` team; Team in the cast dialog.
3. Second pass: `second_opinion` with the `codex` and `api` runners.
4. Work folders and "Build from plan" (from a chosen revision).
5. Routing rules in the assistant, after measuring delegation against a
   single-agent baseline.
6. Later: opencode as a team lead.

## Sources

- [How we built our multi-agent research system](https://www.anthropic.com/engineering/multi-agent-research-system) (Anthropic)
- [Building effective agents](https://www.anthropic.com/engineering/building-effective-agents) (Anthropic): routing and orchestrator-workers
- [Claude Code subagents](https://code.claude.com/docs/en/sub-agents) and [model configuration](https://code.claude.com/docs/en/model-config) (`opusplan`, effort)
- opencode agents: [docs mirror](https://github.com/mudrii/opencode-docs/blob/main/docs/official/agents.md)
- Codex custom agents: [TOML agent definitions](https://codex.danielvaughan.com/2026/04/27/codex-cli-custom-agent-definitions-toml-specialised-subagents/) (third-party; check against OpenAI's docs)
