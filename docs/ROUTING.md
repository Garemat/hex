# Routing by plan limits

Status: all five steps built 2026-11-29 (readings, limit stops on
screen, routing new work in `routing.rs`, handover in `handover.rs`, and
the offers); untested against a real limit stop. Below is the plan, revised after a Codex second opinion and a
scan of existing tools. Built on the plan limits hexd already reads
(`limits.rs`, `adapters::Limits`).

## Goal

If I'm in the middle of something and about to hit a limit, hand it over
to another tool efficiently, or let it wait for the reset when that's
cheaper. Don't start new work on a tool that's nearly out.

Nothing here names a tool. Tools are an ordered list, and every
tool-specific fact (reading limits, spotting a limit stop, waiting for a
reset, starting with a brief) comes from the tool's adapter. Adding Copilot
or a local model means writing its adapter and giving it a place in the list.

## What exists already (2026-11)

- **Claude Code waits and continues by itself.** At a session limit it
  waits in the open session and continues at the reset ("Usage limit reset ·
  Continuing automatically"). It's on by default for subscription logins
  (setting `autoContinueAtUsageLimit`, v2.1.234+). It stops after 3 continues
  in a row, after a sleep past the reset, when the reset is over 24h away
  (most weekly limits), and on exit. Permission prompts still stop it.
  Changing model doesn't help with session or weekly limits, only with the
  Opus/Sonnet family limits. Its messages: "You've hit your session limit ·
  resets 3:45pm", "You've used 85% of your session limit". Model fallback
  (`--fallback-model`) covers an overloaded model, not limits.
- **Codex doesn't wait.** A running turn may finish past the limit, then
  new requests are refused (or spend purchased credits). There's no
  auto-resume. `account/rateLimits/read` is the source, and it's pushed as
  `account/rateLimits/updated`. "Primary" isn't always the 5-hour window
  (Pro has none), so windows go by `windowDurationMins`, which hex already
  does. Its numbers have been reported stale right after a refusal.
- **Others.** Usage monitors (ccusage, Claude-Code-Usage-Monitor) only
  report. Proxies (LiteLLM, claude-code-router, OpenRouter) fall back
  per request, sending the same conversation to another model. `handoff`
  (zaki2993/handoff) is the closest to this plan, but it's manual: it carries
  the user's messages word for word, the last reply and a trimmed
  transcript, and has the new agent check git itself. Its known bug is
  picking the newest session in a folder when agents run side by side.
  Orchestrators (Claude Squad, Conductor) don't reroute on limits.

So hex doesn't build its own waiting for Claude. It builds what nobody has:
**a handover between tools, chosen per session, with the right
context.**

## Kinds of limit, and what each calls for

| Signal | Means | Action |
|---|---|---|
| Session (5h) window spent | the account is out until the reset | wait if the reset is soon, else hand over |
| Weekly window spent | out for days | hand over (waiting is rarely right) |
| Model-family limit (Claude's Opus/Sonnet) | that family is out | switch model in the same tool, no handover |
| Spend cap, credits gone | retrying won't help | stop and tell the user |
| Transient rate limit (429/529) | busy | nothing: the tool retries |

An account reading alone never stops a session. The trigger is the
session's own signal (below), checked against a fresh reading.

## Readings: fix first

What shipped has gaps the rest depends on:

- A failed read advances `checked_ms` while keeping the old windows, so
  stale data looks fresh. Keep the last attempt and the last success
  apart; the age shown and used is the success.
- Keep Codex's `rateLimitReachedType` and the per-bucket readings, and
  don't round 99.6 up to "100% = out".
- Keep the timezone Claude writes with its reset time, so it can be
  parsed. Reset times are needed for "wait or hand over".
- Read a tool while anything of hex's is waiting on it (a session waiting
  for a reset, the assistant), not only while it has terminal sessions.
- Near the line (above `switch_at − 15`), read every minute.

## Spotting a limit stop, per session

Each adapter says how its session shows a limit stop, from what hex already
watches, with no hooks:

- **Claude.** The terminal screen hex keeps for the session shows "You've
  hit your session limit · resets …" (or weekly, or a model family), and
  the transcript may carry the API error. The screen text is the primary
  signal and gets a test per wording. The optional `StopFailure` hook
  confirms it for users who have hooks.
- **Codex.** Its screen says "You've hit your usage limit … try again at
  3:45 PM" (wording from the 0.172 binary); which window comes from the
  reading. The rollout's error kind (`usageLimitExceeded` vs the retryable
  `rateLimitExceeded`) would confirm it, still to verify against a real
  stop.

Built (step 2): `Limits::stopped(screen)` over the bottom 16 rows while the
session isn't working; `SessionInfo.limit` (`LimitStop`: kind, the tool's
words, reset time, whether the tool waits by itself); the state text says
"At its 5h limit · resets 15:40" or "Waits for the 5h reset · 15:40", and
a session that won't continue by itself shows as needing you. Wordings are
from Claude Code 2.1.326 and Codex 0.172.

```rust
trait Limits {                    // exists: args, input, line
    /// A session's own sign of a limit stop, in a line of its screen or
    /// conversation file.
    fn stopped(&self, line: &str) -> Option<Stop> { None }
    /// The tool waits for the reset and continues by itself.
    fn waits(&self) -> bool { false }
}
enum Stop { Window { label, resets }, ModelFamily { model }, Spend, Transient }
```

## Routing new work

Settings:

```toml
[routing]
order = ["claude", "codex"]   # most preferred first; replaces default_tool
fallback = "ask"              # ask | auto | never
reserve = 15                  # hex's own agents switch this much earlier

[routing.switch_at]           # percent used, per window
"5h" = 90
week = 90

[routing.tools.codex.switch_at]
"5h" = 97
```

One `choose(need) -> Choice` answers "which tool and model" wherever hex
picks one today. But it must respect choices already made:

- A spell or provider the user named explicitly is never swapped silently.
  At most the card warns about it.
- Builds inherit the planner's tool (`actions.rs`). That stays the default
  and the router only offers a change on the card.
- `teams::launch` and the checkers get a resolved tool. `choose` runs
  before the approval card, so the card shows the real tool and model, and
  again at launch. If something changed in between, the card is redone,
  never silently substituted.
- No tool has room: the card says so and offers to wait for the soonest
  reset or start anyway. Nothing eligible (none installed can do the role):
  say so plainly.
- Only fresh readings count. Stale or unknown means no switch on headroom
  alone, and the card says the data is stale. A tool with no limits (an API
  key, a local model) is "unknown", not full.
- Hysteresis: after an episode, a tool counts as having room again only
  after its reset or below `switch_at − 10`, so routing doesn't flap.
- A remembered answer is scoped to the exact fallback offered ("Codex
  instead of Claude, until Claude's 5h resets"), not a blanket yes.

hex's own agents (assistant, second opinion, verifier) go through the same
`choose`, switching at `switch_at − reserve`. That leaves the last of a tool
to the user's own sessions. A helper shouldn't be why a builder stops
mid-turn.

Built (step 3): `routing::Router` (`route`, `room`, hysteresis, answers
remembered until the reset) and `routing::Settings` (`[routing]`). Routed:
`cast_session` and `build_from_plan` with no spell (the switch is a
choice on their card, `Limits` a line on it), the no-card defaults (spawn
with a team, the builder when none is named), the second opinion and
verifier (helpers, never on the lead's tool, unless pinned with
`runs_on`), and the assistant when Settings names no tool (its panel says
why it moved). The app asks hexd (`Route`) for the Cast dialog's default
and, at a ready plan, offers "Build on …" when the planner's tool is near
its limit. A model named without a spell isn't routed (it belongs to the
order's first tool).

## Handing over a session

### When

- **The session stopped at a limit** (its own signal, confirmed by a fresh
  reading). For Claude, its own wait is already running. The card says
  "Claude is waiting for the 5h reset at 15:40", plus **Hand over to
  Codex**. For a weekly limit, or a tool that doesn't wait, handing over is
  the suggested choice. For Codex, which doesn't wait, the alternative is
  **Tell me at the reset**: a notice when a fresh reading shows room, and
  the user continues it. Automatic continuing for such tools comes later,
  once tested against a real stop.
- **On request.** A "Continue on…" action in the session's menu, any time
  the session is idle.
- **Before the stop (later).** A turn ends while its tool is past
  `switch_at`. This is the same card, offered early.

### As a state transition

Handover replaces a session. That must be safe to fail half-way:

1. The card is bound to the session and its turn. If the user typed
   anything since, it's withdrawn.
2. One handover at a time per worktree, and one at a time overall at
   first (so several moves don't all spend the same reading of the
   target).
3. Build the brief, then stop the old session. If it uses Claude's own
   wait, turn that off for it first, so it can't continue alongside. Wait
   for the process to actually exit (`kill` only asks).
4. Start the new session in the same folder, slot, work and role. Repoint
   the work's session references (`WorkInfo`, the builder `finish_build`
   checks), not just its `WorkTag`.
5. If the new session fails to start, offer to resume the old one: its
   conversation id and launch settings are kept until step 4 succeeds.

Checkers (reviewer, verifier) aren't moved in the first version. Their
waiters are bound to the original session. A stopped checker is reported,
and the user can rerun it.

### The brief

It's the new session's first prompt (`SpawnRequest.prompt`), not its
instructions: transcript and diff text is user content, and mustn't get the
authority of instructions. hex builds it from files, at no token cost:

- the user's messages, word for word (the first and the latest few);
- the plan and its revision, for a piece of work; checks not yet done;
- the last reply, and the paths it changed (from its tool calls);
- where the old conversation is: the tool's own file path. The new agent
  reads more only if it needs it. `read_conversation` gets a lookup by
  conversation id, so this still works after the session is gone.

No diff in the brief: the new agent is in the same worktree and runs
`git diff` itself, the way `handoff` does. The outgoing agent writes
nothing.

Built (steps 4 and 5), `handover.rs`:

- `Daemon::hand_over(session, to, why)`: refuses mid-turn and checkers;
  one per folder; target is `to` or the order's next tool with room
  (never the same one). The brief (first prompt) comes from files: the
  first and latest three user messages word for word, the last reply,
  plan and stage for a piece of work (finish_build / save_plan),
  `git status --short`, the transcript's path. Then: the work's planner or
  builder is re-pointed to the new id and the old session's tag cleared
  (so its exit doesn't move the work on), the old process is killed and
  waited for (this also ends Claude's own wait), the new one starts in
  the same folder with the same team (`spawn_as`, no new work for a plan
  team), panes showing the old session show the new one, and the old
  session is removed. If the new one won't start, the old one is resumed
  on its conversation and the work put back.
- Offers (`offer_handover`, every 2s from the usage loop): a session
  stopped at a limit (not a model-family one), or idle within 2 minutes
  of a turn ending on a tool past its switch point, gets one card per
  stop or episode, with "Hand over to Codex" / "Wait" (or "Not now")
  buttons (`Approval.labels`), withdrawn once the session moves on.
  "Wait" is suggested when the window resets within 30 minutes. With
  fallback `auto` it hands over unless waiting is better; `never` offers
  nothing. Only when the target has room.
- App: "Continue on …" in session menus (sidebar, pane header); a toast
  when a tool that doesn't wait by itself (Codex) has passed its reset.
- `Screen::bottom` looks at the rows ending at the last one with text,
  so a stop on a mostly empty screen is still seen.

Not done: grouped cards for several sessions, moving checkers,
projection by burn rate, and checking the stop wordings against a real
stop.

## Out of the first version

Each of these can be added later without redesigning anything:

- Projection: burn rate and compaction-aware early handover. Context
  figures lag (Codex's uses the last request), and compaction can happen
  inside a turn. Start with fresh thresholds and stops.
- Grouped cards for several sessions; moving checkers.
- What share of a window hex's own agents used: transcript tokens can't
  show it.
- Several accounts per tool. Limits and episodes are keyed by tool *and*
  config dir (`CLAUDE_CONFIG_DIR`, `CODEX_HOME`), so it can be added.
- Codex's pushed `account/rateLimits/updated`, by keeping one app server
  open instead of polling.

## Build order

1. **Readings fixed.** Attempt vs success, Codex's reached type and
   buckets, Claude's timezone, faster polling near the line, reading while
   waited on.
2. **Limit stops.** `stopped()` for Claude (screen wording, tested) and
   Codex (verified against a real stop), the kinds table, and a
   per-session "stopped at limit" state in the pane, with the reset time.
3. **Routing new work.** `[routing]`, `choose` at the call sites with
   pins respected, the card showing the resolved tool, fresh-only,
   hysteresis, reserve for helpers. Settings → Agents order list.
4. **Handover by hand.** The brief, the state transition with rollback,
   "Continue on…" in the session menu.
5. **Handover offered.** The limit-stop card (wait / hand over / tell me at
   reset), then the early offer at turn end past `switch_at`.

## To verify before relying on it

- What Claude writes to its transcript at a limit stop (an API error line?)
  and the exact screen wordings (session, weekly, Opus/Sonnet, spend).
- What a Codex rollout records when a turn is refused at the limit.
- That turning Claude's auto-continue off per session works with
  `--settings '{"autoContinueAtUsageLimit": false}'`.
- `codex resume <id>` after a limit stop, then "continue".
