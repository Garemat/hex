# hex architecture

## Goals

- Run many agent sessions (Claude Code first, but agent-agnostic) in real
  interactive PTYs. hex is a terminal, not a headless harness.
- See every session's state at a glance (working, needs attention, idle), how
  long it has been there, and when its prompt cache goes cold.
- Sessions survive the GUI closing, and are restored after a reboot by
  relaunching the agent with its resume command.
- Project-aware: tabs grouped by repo, sessions launched into git worktrees,
  and the effective `CLAUDE.md` / `AGENTS.md` stack visible for the focused
  session.
- Cross-platform: macOS, Linux (including Wayland), Windows.

## Shape

```
┌──────────── GUI client (Tauri 2 + TypeScript + xterm.js) ─────────────┐
│ project groups → tabs → grid panes · state badges · cache countdown    │
│ CLAUDE.md panel · gestures · dock/taskbar badge · assistant (LLM)     │
└──────────────▲────────────────────────────────────────────────────────┘
               │ hex-protocol: MessagePack frames over a local socket
               │ (unix socket on macOS/Linux, named pipe on Windows)
┌──────────────┴─────────────────── hexd ───────────────────────────────┐
│ sessions: PTY + terminal model (screen, scrollback) + SessionInfo     │
│ state adapters ◄── hex-hook (Claude hooks) · OSC 7501 · heuristics     │
│ spells (agent profiles) · runtimes: host │ docker │ ssh (later)        │
└────────────────────────────────────────────────────────────────────────┘
```

- **`hexd`** owns every PTY. The GUI is a client that can come and go. On
  attach, the daemon sends a snapshot of its terminal model (scrollback,
  screen, cursor, modes) and then streams live output, with no gap or
  duplication because the snapshot and subscription happen under the
  same lock.
- **`hex-protocol`** holds the shared types. MessagePack with named fields
  means adding fields doesn't break older peers. The GUI backend forwards
  non-output messages to TypeScript as JSON events. PTY output goes over a
  Tauri `Channel` as raw bytes.
- **The assistant** runs in the GUI backend (`app/src-tauri/src/assistant`),
  not in hexd, so API keys stay with the app (in the system keychain). It
  is a plain tool-use loop over a provider client: the Claude Messages API
  or OpenAI-style chat completions, both streamed, with the conversation
  kept in the provider's own format so thinking blocks go back unchanged.
  The tools are defined in `hex_protocol::assistant` and run in hexd
  (`crates/hexd/src/tools.rs`, via `RunTool`), which also serves them over
  MCP (`hexd mcp`). The "Claude Code" provider uses that: hexd runs
  `claude -p` with stream-json in and out, no built-in tools, only hex's MCP
  server, and the assistant's system prompt, so it works with the user's
  own login and no API key. Tools are read-only for now; acting tools (cast a session, type into
  one, route a request to a fresh session on a stronger model) are meant to
  join the same loop, each one shown in the panel for the user to confirm
  before it runs.
- **`hex-hook`** is configured as a Claude Code command hook. Each session's
  environment carries `HEX_SESSION_ID` and `HEX_SOCKET`, so the hook knows
  which session it belongs to and where to report.

## Agent state

`AgentState` is `starting | untracked | working | needs_attention | idle |
exited`, plus `state_since_ms` and `last_activity_ms` on `SessionInfo`.

Sources, from most to least precise:

1. **Hooks** (`adapter = "claude-hooks"`). `UserPromptSubmit`/`PreToolUse`/
   `PostToolUse` → working, `PermissionRequest` and `Notification`
   (`permission_prompt`, elicitation) → needs attention, `Stop` → idle. Hooks
   also give us the agent's `session_id` (for resume), its `cwd`, and
   `transcript_path`.
2. **OSC 7501** (planned). This is the proposed Program Status Protocol
   (idle/working/done/blocked/error). Recent Claude Code emits it when the
   terminal answers the query, so state works with no hooks installed. Any
   agent can adopt it.
3. **Heuristics** (planned) for everything else: output going quiet, OSC 133
   prompt marks, and patterns configured per spell (see ccmanager's
   strategies).

### Cache countdown and usage

`hexd` finds each Claude session's conversation from Claude's own
`sessions/<pid>.json` (it follows `/clear`), then reads the transcript
incrementally every 2s. Each API response line carries `usage`, the model,
a timestamp and `promptCacheRequested`; responses repeat per content block,
so usage is kept per `requestId`, and sidechain (subagent) requests are left
out. The session gets `usage`: context size (prompt of the last request),
totals, the last request time and the cache TTL (from
`promptCacheRequested`, else whichever `cache_creation` bucket was written).
The GUI's timer counts down from that; before a transcript exists it falls
back to `last_activity_ms` and 5 minutes.

## Decisions

| Decision | Why |
|---|---|
| Build fresh, don't fork | The closest projects are GPL/AGPL/ELv2 (cmux, Claude Squad, Termic, Superset) or macOS-only. [rustling-tulip](https://github.com/leftos/rustling-tulip) (MIT) has a very similar daemon design and is worth reading. |
| Daemon/client split from day one | Persistence and reattach for free, and hard to retrofit later. |
| Tauri + xterm.js | The UI-heavy features (grid drag/drop, side panels, markdown) are cheap in a webview, and the xterm.js core is mature. The daemon doesn't care, so a native renderer can come later. |
| `portable-pty` | Permissive, cross-platform, ConPTY on Windows. crates.io lags wezterm master, so expect to pin a git rev for the Windows fixes. |
| A terminal emulator per session (`alacritty_terminal`) | Attach sends a snapshot of the real screen state (scrollback, screen, cursor, modes) instead of replaying raw bytes, so full-screen agents like Claude Code reattach exactly, at the current size, in bounded time. The same grid gives text for search. |
| Unix socket path, not abstract namespace | So it can be bind-mounted into Docker sandboxes later. |
| Who may connect | On unix the socket's folder is owner-only (0700), and hexd and every client check it first: a real folder (not a link) that is theirs, which matters in the `/tmp/hex-<user>` fallback where another user can create it first; clients also refuse a hexd that runs as someone else. Each client's queue is capped at 64 MiB (a client that stops reading is dropped and can reconnect) and so are concurrent clients (256). On Windows the pipe is made with a security descriptor for its owner only (the default one lets Everyone read), hexd refuses a client that doesn't run as the same user, and every client refuses a server that doesn't, because the pipe name (`hexd-<USERNAME>`) is predictable and another user could create it first (`hex-protocol/src/winsec.rs`). |
| Dual MIT / Apache-2.0 | The Rust ecosystem norm. |

## Known risks

- **Windows ConPTY:** a headless host must answer the DSR cursor query, or
  child output can stall at startup (wezterm#6783). The kill() fix isn't on
  crates.io yet. Ship a bundled conpty/OpenConsole eventually.
- **Gestures:** no webview exposes swipe gestures. On WebKitGTK/Wayland
  two-finger swipes arrive as many small horizontal wheel events.
  `app/src/gestures.ts` accumulates them per gesture, and needs tuning on
  each platform.
- **PATH when launched from a desktop entry:** mitigated by importing the
  login-shell environment at daemon start (`crates/hexd/src/login_env.rs`).

## Roadmap

**v1**

- [x] Daemon with persistent PTYs, reattach and scrollback replay
- [x] Spells (`spells.toml`), Claude hooks adapter via `hex-hook`
- [x] Minimal GUI: session list with state and cache countdown, swipe and
      keyboard switching, dock badge
- [x] OSC 7501 program status in the daemon (answers the probe, parses reports)
- [x] Search across sessions (terminal text + Claude transcripts)
- [x] Heuristic adapter for agents without hooks or OSC 7501 (`activity`:
      output = working; quiet + question on screen = needs you)
- [x] Real cache TTL from transcripts, plus context size and token totals
- [x] Projects: sidebar groups sessions by repo (worktrees under their main
      clone), "Needs you" queue
- [x] Layout tabs (renamable) holding split grids; drag to split, resizable
      dividers, grid presets; stored in hexd so they survive restarts
- [x] Cast dialog: recent projects, project search, folder picker, new
      worktree / existing branch / main clone
- [x] Clickable links (URLs, OSC 8, existing file paths) and copy/paste
- [x] Project layout files (`~/.config/hex/layouts/*.toml`) that cast a
      whole tab
- [x] Settings: themes as TOML files (UI + state + ANSI colours, live
      reload), rebindable shortcuts, gestures, link behaviour
- [x] CLAUDE.md / AGENTS.md panel (hexd mirrors Claude's lookup: managed,
      user, ancestors, rules, local, `@imports`)
- [x] Session manifests + restore after reboot (`claude --resume <id>`)
- [x] `alacritty_terminal`-backed screen + scrollback: attach sends a
      snapshot (screen, history, cursor, modes); text for search
- [x] `hex-hook install` writes the Claude settings for you
- [x] CI on macOS / Linux / Windows; installers on `v*` tags

**v0.2**

- [x] Assistant ("Ask hex"): ask about running sessions with a model you
      choose (Claude API, or any OpenAI-compatible server, local or not),
      from the hex logo; reads conversations, terminals and search
- [x] Custom endpoints for spells (Settings → Custom tools): Claude Code,
      Codex, a shell or any CLI against another API; keys looked up at
      launch, never stored
- [x] hex chat (`hex-chat`): a terminal client for a hosted agent behind
      an OpenAI-compatible endpoint, with local tools the agent calls and
      the developer approves (docs/CHAT.md)
- [x] Clearing up: a project heading's menu ends all its sessions (and
      removes its finished plans); a plan's menu removes that piece of
      work and ends its sessions. Its files stay
- [x] Docker sandboxes (Linux): a session can run in a Docker Sandbox
      (`sbx`) of its own, sharing only its repo, with git's configuration
      covered, keys kept in sbx's store, commits pushed from the host and
      network requests asked about on the session; or in Docker's cloud,
      with commits brought back as bundles (docs/SANDBOX.md)

**Later**

- Assistant that acts, with confirmation: cast sessions, send prompts, and
  route requests ("plan a big new app" → a fresh session in a new folder on
  a planning model)
- Documents agents produce, in the grid: plans and reviews today (render,
  edit, send edits back as a diff); next, reviewing an agent's code
  changes as a diff and replying to it. hex stays a workspace for
  steering agents, not a code editor. Later, more kinds of pane beside
  terminals and markdown: a browser or emulator to look at what an agent
  built.
- Fall back across subscriptions: when Claude reports its plan limit (5h /
  weekly), offer to continue the work on Codex (or another configured
  agent), using the same teams, `PLAN.md` handoff and agent-agnostic tools

- Workflows owned by hex, not by each tool: things hex can do itself
  (push after each commit, make a worktree per piece of work, check commit
  messages) instead of git hooks or per-tool instructions, and the
  conventions agents should follow written once as hex "workflow" text
  that hex adds to every agent it starts, Claude Code or Codex (rather
  than a CLAUDE.md and an AGENTS.md). Builds on the agents in
  `agents.toml`.
- A research scan beside the plan review: while the second opinion
  checks a drafted plan against the code, a `prior-art` agent (cheap
  model, web access) looks for existing tools, docs and known pitfalls
  for what the plan builds, and reports them ranked, with sources and
  under a word cap. The planner folds both into the next revision in
  the same Reconciling step. Optional per plan (a checkbox on the work
  pane, and set per team), and runs on the routed tool.
- A ledger view: the `ledger.jsonl` history per project (who planned,
  reviewed, built and verified what), with the sessions to reopen.
- Plugins: user-added pane-header / terminal buttons and actions (e.g. a
  copy-last-output or paste-snippet button)
- Sandboxes: teams and hex's tools inside them (a narrow broker, not
  hexd's socket), macOS and Windows (docs/SANDBOX.md)
- Cross-device manifest sync (folder-based, e.g. OneDrive)
- SSH runtime
