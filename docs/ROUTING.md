# Routing by plan limits

Status: plan. Built on the plan limits hexd already reads (`limits.rs`,
`adapters::Limits`).

## Goal

If I'm in the middle of something and about to hit a limit, hand it over
to another tool efficiently. And don't start new work on a tool that's
nearly out.

Nothing here names a tool. Every tool is an entry in one ordered list, and
every tool-specific fact (how to read its limits, how it reports hitting
one, how to start it with a brief) comes from its adapter. Adding Copilot or
a local model is an adapter and a place in that list.

## Settings

```toml
[routing]
# Most preferred first. A tool missing from the list goes last, in the
# order hex knows them. Replaces `default_tool` (its value becomes the
# first entry).
order = ["claude", "codex"]
# When a tool is near its limit: ask (a card), auto (switch and say so),
# never (only show the limits).
fallback = "ask"

# Percent used at which a tool counts as near its limit, per window.
[routing.switch_at]
"5h" = 90
week = 90

# Per-tool overrides, e.g. use Codex down to the wire.
[routing.tools.codex.switch_at]
"5h" = 97
```

Settings → Agents gets the order as a drag list with each tool's live
limits beside it, plus the fallback choice. Local tools with no limits
(Ollama, say) can sit last as an always-available fallback.

## The router

Every place hex picks a tool today goes through one function:

```rust
fn choose(need: Need) -> Choice
// Need:   the role (lead, reviewer, verifier, assistant), tools to avoid
//         (`runs_on = "other"` means not the lead's), the agent definition
// Choice: the tool, why ("Claude at 93% of 5h, resets 15:40"), and the
//         tool it skipped, if any
```

Callers: `default_spell` (cast, build), `teams::launch`,
`second::runner_for`, `assistant_tool`.

Walk `order` and take the first tool that:

1. is installed, and can do the role (`agents()` for team roles,
   `assistant()` for the assistant);
2. isn't excluded by the agent (`runs_on`);
3. has headroom: every window below `switch_at`, and not projected to cross
   100% soon (see Projection).

If none has headroom, take the one with the most left (or the one whose
window resets first) and say so on the card. Never refuse to start.

With `fallback = "ask"`, a choice that skipped a tool becomes a choice on
the card that is already being shown (cast_session and teams already ask),
not an extra card: "Claude is at 93% of its 5-hour limit (resets 15:40).
Start the builder on Codex instead?" The answer is remembered for that
tool until the window resets, so there's one question per episode, not one
per session.

## Projection: percent alone is late

A reading says where the account was a few minutes ago. Three things eat
into the margin between readings:

- **Long-running sessions.** Several working sessions burn together. hexd
  keeps the last readings per tool and works out a burn rate (percent per
  minute, smoothed). It's account-wide, so it also covers sessions outside
  hex.
- **Auto-compaction.** A session near its context window will compact
  soon. That one request reads the whole context and writes a summary, a
  visible jump. hex knows each session's context tokens and window (the
  pane header already shows them).
- **Stale readings.** Near the limit the polling speeds up: every minute
  above `switch_at − 15`, plus after every turn, instead of every 5
  minutes.

A tool is near its limit when, for any window:

```
used ≥ switch_at
or used + rate × 15 min ≥ 100
or used ≥ switch_at − 10 and a session on it is past 85% of its context
```

The compaction rule gives the useful case. A session that's near both its
context window and the plan limit should hand over *instead of*
compacting. The handover brief does the compaction's job on a tool with
room, and the limited tool doesn't spend its last few percent summarising
itself.

The rate and the compaction margin are heuristics. They're used to raise a
card early, never to switch on their own without fresh data (see Failures).

## Handing over a session in progress

### When

- **At a turn boundary (the normal case).** A session on a tool that's near
  its limit goes idle, and the card offers "Continue on Codex". A working
  session is never interrupted: the turn finishes on the tool it started
  on.
- **When the limit is hit.** The tool stops mid-turn. hexd sees it from
  either a reading at 100% (or Codex's `rateLimitReachedType`), or the
  tool's own limit error in the session: its adapter's `hit_limit(line)`
  over the transcript or rollout.

### Hand over, or wait

Handing over isn't always right. When the window resets soon, continuing
the same session after the reset is cheaper than any brief: the
conversation, its cache and its context stay as they are. The card offers
both, the cheaper one first:

- **Wait for the reset** (suggested when it's within 30 minutes, or the
  next tool has no room either). The session stays where it is. hexd sends
  it "continue" once a reading shows the window has reset.
- **Hand over to Codex.** The brief starts a new session there, and the old
  session ends.

### The brief

Efficiency is the point. The receiving tool should start with what it
needs, not with the old transcript.

hex builds the brief itself, from files, at no token cost to either tool:

- what was asked: the first user message, and the latest ones since;
- the plan, when it's a piece of work (PLAN.md, its stage, the verify
  findings so far);
- where it got to: the last assistant message, the files it edited (from
  its tool calls), `git status` and `git diff --stat`, and the diff itself
  up to a cap;
- a pointer: "The full conversation is session `<id>`: read it with hex's
  `read_session` tool if you need more." So the new agent pays only for
  what it pulls.

The outgoing agent doesn't write a handoff note. It's the one short on
budget, and at a hard limit it can't answer at all.

### The new session

- Same folder or worktree, same piece of work and role tag, same agent
  definition (its model for the new tool from agents.toml, else the tool's
  default), AGENTS.md handed over as usual.
- It takes the old session's slot in the grid. The old session ends once
  the brief is built: its job has moved, and keeping it would only invite
  two agents in one folder. Its conversation stays on disk in the tool's
  own files, and the brief points at it.
- The two never run at once in the same folder: the new one starts only
  once the old one is stopped.

## hex's own agents use the same accounts

hex runs agents of its own on the user's tool logins: the assistant, the
second opinion, the verifier, reviewers. They spend the same 5-hour and
weekly limits as the user's sessions. (Reading the limits is free.)

- They go through the router like everything else, so nothing assumes the
  assistant is on Claude.
- They leave the last of a tool to the user's own work. Helper roles switch
  earlier: `switch_at` minus a reserve (`[routing] reserve = 15`, so
  75% by default). A verifier shouldn't be the reason a builder stops
  mid-turn.
- The burn rate already includes them (readings are account-wide). hex can
  also say how much of a window its own agents took, from their transcripts'
  tokens, on the limits row's hover.
- A checker that would land on a tool that's near its limit asks too.
  Skipping the second opinion is a choice on the same card.

### More than one account

Someone with two logins for one tool (a work and a personal Claude) would
add the tool twice to the order, each with its own config dir
(`CLAUDE_CONFIG_DIR`, `CODEX_HOME`). Out of scope for now, but limits and
episodes are keyed by an *account* (tool and config dir), not the tool
alone, so it can be added without a redesign.

## Collisions

- **Several sessions near the limit at once.** One card per tool per
  episode, with a tick box per session ("3 Claude sessions: hand over which?"),
  idle ones ticked first. Sessions still working join the card when their
  turn ends.
- **The receiving tool fills up.** Moving three sessions to Codex can push
  Codex near its own limit. The router checks the target's headroom for
  each session, in order, and moves on down the list.
- **Two triggers at once** (a reading and a hit error, two windows). There
  is one episode state per tool, behind a lock: normal → near → exhausted
  → normal at reset. A transition raises at most one card.
- **Flapping.** No handing back when Claude resets: it would only cost a
  second brief. New work goes back to Claude by the order; sessions that
  were moved stay where they are.
- **Pieces of work.** A work's stages pick their tools with the router as
  they start, so a builder started after the planner was moved goes to
  whatever has room. The verifier's "other provider" rule still applies
  after the lead moves, so the verifier follows the new lead.

## Failures and unknowns

- **A reading fails.** The last windows stay, with their age and the error.
  Readings older than 15 minutes don't count for proactive switching: the
  card says the data is stale, and auto mode doesn't act on it. Back off:
  1, 5 then 15 minutes.
- **No limits at all** (an API key, a tool with no `Limits`, a parser
  broken by new wording). The tool's headroom is unknown, not zero. The
  router treats it as available in its place in the order, with no
  proactive handover. The hit path still works, because it reads the
  session, not the limits.
- **Model-specific windows** (Claude's "week (Sonnet only)"). They count
  only for sessions on that model. Out of scope for the first version:
  only `5h` and `week` drive routing.
- **Reset times.** Codex gives a timestamp. Claude gives text in your own
  zone ("Dec 2, 4am"), parsed for "remember until reset". If it can't be
  parsed, the answer is remembered until the window drops below
  `switch_at`.

## Adapters

```rust
trait Limits {           // exists
    fn args, input, line
    /// The tool's own sign that a session hit a plan limit, in one line of
    /// its transcript/rollout. Verify each tool's wording before relying
    /// on it.
    fn hit_limit(&self, line: &str) -> Option<HitLimit> { None }
}
trait Agents {           // exists
    /// Start a session with a handover brief as its first prompt.
    fn session_args(role, mcp, instructions)   // brief goes in as the prompt
}
```

## Build order

1. **Router.** The `[routing]` settings and `choose()` at the four call
   sites; the skipped tool as a choice on existing cards; one answer per
   episode; stale and unknown handling. Settings → Agents order list.
   Without this nothing else has anywhere to go.
2. **Watcher.** Reading history, burn rate, faster polling near the line,
   the episode state per tool, the turn-boundary card (grouped).
3. **Handover.** The brief builder, starting the new session in the old
   slot, marking the old one, the work stage carried over.
4. **Hits and compaction.** `hit_limit` for Claude and Codex (wording
   verified), the compaction-aware rule, the "wait for reset" option.

Each step ships on its own, tests first: the router with fake readings,
the watcher with a clock, the brief from a recorded transcript.

## Open questions

- "Wait for the reset" sends "continue" to a session. Does each tool
  resume cleanly after a limit stop, or does it need its own resume
  command? Check per adapter.
- How plan limits weight cached input is unknown. The burn rate is
  measured, not modelled, so it doesn't matter until projections turn out
  wrong.
