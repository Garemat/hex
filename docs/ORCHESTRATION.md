# Teams, handoffs and routing

Design notes for the assistant's write tools and for starting work with
the right models: a planning session that keeps its main context clean,
a handoff from plan to build, and choosing models without locking into
one vendor. Status: planned for v0.2, not built yet.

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

1. Confirmation gate, `cast_session`, `send_prompt`, `show_session` (also
   over MCP).
2. Teams, with the Claude adapter and the built-in `plan` team; Team in
   the cast dialog.
3. Work folders and "Build from plan".
4. Routing rules in the assistant.
5. Later: Codex and opencode adapters.

## Sources

- [How we built our multi-agent research system](https://www.anthropic.com/engineering/multi-agent-research-system) (Anthropic)
- [Building effective agents](https://www.anthropic.com/engineering/building-effective-agents) (Anthropic): routing and orchestrator-workers
- [Claude Code subagents](https://code.claude.com/docs/en/sub-agents) and [model configuration](https://code.claude.com/docs/en/model-config) (`opusplan`, effort)
- opencode agents: [docs mirror](https://github.com/mudrii/opencode-docs/blob/main/docs/official/agents.md)
- Codex custom agents: [TOML agent definitions](https://codex.danielvaughan.com/2026/04/27/codex-cli-custom-agent-definitions-toml-specialised-subagents/) (third-party; check against OpenAI's docs)
