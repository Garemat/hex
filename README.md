<img src="docs/brand/familiar.png" width="128" height="128" alt="">

# hex

A cross-platform terminal for running many AI agent sessions at once. Agents
are **spells**: you cast one into a project, and hex keeps track of every
session so you can see at a glance which are working, which are done, which
need you, and whose prompt cache is about to go cold.

hex wraps the real interactive CLIs (Claude Code, aider, local-model agents,
plain shells) in PTYs. It is not a headless harness, so you keep every feature
of the tools you already use.

> **Status:** early development, used daily on Linux; CI builds and tests on
> macOS and Windows too. See [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for
> the design and roadmap.

## Install

With [Homebrew](https://brew.sh), on macOS (Apple silicon) or Linux
(x86_64); `brew upgrade` then keeps hex up to date:

```sh
brew tap garemat/tap
brew trust garemat/tap    # Homebrew 7 asks you to trust a tap before using it
brew install --cask hex
```

On Windows, with winget (once hex is accepted into winget's catalogue):

```sh
winget install Garemat.hex
```

Or download an installer from [Releases](https://github.com/Garemat/hex/releases):

- **Linux:** the AppImage runs anywhere, including immutable distros like
  Bazzite or Silverblue (`chmod +x hex_*.AppImage`, then run it). There are
  `.deb` and `.rpm` packages too.
- **macOS:** the `.dmg` (Apple silicon). Builds aren't signed yet: the first
  time, right-click the app and choose **Open**.
- **Windows:** the `.msi` or setup `.exe`. Builds aren't signed yet: if
  SmartScreen warns, choose **More info → Run anyway**.

hex starts its session daemon (`hexd`) when it opens; closing the window
leaves your sessions running. To have them back after a reboot without
opening hex, turn on **Settings → Startup → Start hex sessions at login**.
When hex is updated while an older `hexd` is still running, the sidebar
offers **Restart hexd**; your sessions come back after it.

## Layout

| Path | What |
|---|---|
| `crates/hex-protocol` | Wire protocol shared by everything (MessagePack over a local socket) |
| `crates/hexd` | The daemon: owns PTYs, scrollback, sessions and agent state |
| `crates/hex-hook` | Tiny bridge that forwards agent hook payloads to `hexd` |
| `app/` | Tauri 2 + TypeScript + xterm.js desktop client |

## Development

You need Rust (stable) and Node 22+, plus
[Tauri's system dependencies](https://v2.tauri.app/start/prerequisites/).

On an immutable distro (Bazzite, Silverblue, …), use a distrobox:

```sh
distrobox create -n hex-dev -i registry.fedoraproject.org/fedora-toolbox:45
distrobox enter hex-dev
sudo dnf install webkit2gtk4.1-devel gtk3-devel libsoup3-devel \
  javascriptcoregtk4.1-devel openssl-devel librsvg2-devel \
  libappindicator-gtk3-devel libxdo-devel gcc gcc-c++ nodejs npm
curl -sSf https://sh.rustup.rs | sh
```

Then:

```sh
cd app && npm install
npm run tauri dev        # builds hexd + hex-hook, starts the GUI (which starts hexd)
npm test                 # frontend unit tests (layout logic)
cargo test --workspace   # from the repo root
```

> **Distrobox tip:** run `hexd` on the *host* so sessions get your real
> environment (Homebrew, host tools, podman) rather than the container's.
> The binary only links libc, and the socket lives in `$XDG_RUNTIME_DIR`,
> which distrobox shares, so the GUI in the container connects to it:
>
> ```sh
> # on the host, from the repo root, after a build
> setsid -f target/debug/hexd >> ~/.local/share/hex/hexd.log 2>&1 < /dev/null
> # in the distrobox: never let the GUI start a (container) hexd itself
> HEX_SPAWN_DAEMON=0 npm run tauri dev
> ```

The GUI starts `hexd` if it isn't already running, and reconnects (restarting
it if needed) when the daemon goes away, e.g. after you rebuild and restart
it. Closing the GUI leaves `hexd` and your sessions running. Reopen it to
reattach.

At startup `hexd` imports your login shell's environment (`$SHELL -l -i`),
so spells find tools set up by your profile (Homebrew, `~/.local/bin`, nvm,
…) even when hexd was started from a desktop launcher. `PATH` comes from the
shell, and other variables are only added if missing. Set `HEX_LOGIN_ENV=0`
to turn this off. Daemon logs go to
`~/.local/share/hex/hexd.log` (platform equivalent elsewhere) and
`RUST_LOG=hexd=debug` raises verbosity.


### Building installers

```sh
cd app && npm run bundle
```

builds `hexd`, `hex-hook` and `hex-git` in release mode, bundles them inside
the app, and writes installers for the current platform to
`target/release/bundle/`. A merge into `main` that raises the version
(`Cargo.toml`, `app/package.json` and `tauri.conf.json`, kept equal) does the
same in GitHub Actions: `.github/workflows/release.yml` builds Linux
(AppImage, deb, rpm) and Windows (msi, exe), tags the merge `v<version>` and
publishes the release once both have built; `release-macos.yml` then adds
the macOS (Apple silicon) installer, retrying every six hours if GitHub had
no Mac free. The Homebrew tap (Garemat/homebrew-tap) follows each release
within the hour. Merges that leave the version alone release nothing. The builds
aren't code-signed yet.

## Tracking agent state

Nothing to set up. Claude Code reports what it's doing (working, blocked on
you, done, error) through the OSC 7501 "program status" escape sequence, once
the terminal says it understands it. `hexd` answers that question itself and
reads the reports from the session's output, so state works for every
session, with or without a window attached, and for any other agent that
speaks the protocol.

### Prompt cache, model and tokens

For Claude sessions hex also reads the conversation's transcript:

- The hexagon timer counts down the real prompt cache: from the last
  request, for the hour or five minutes that request's cache lasts.
- The pane header shows the model (`Opus 5.5`, as of the last reply) and
  how full the context window is (`87k` and a bar). Hover for the totals.
- The sidebar's usage line adds up every open conversation: token totals,
  or (Settings → Usage) cost at API prices for API-key users.

hex knows Claude's context windows and API prices. For other models or your
own rates, add them to `settings.toml`, matched by model id prefix:

```toml
[usage]
footer = "tokens"            # tokens | cost | off

[usage.context_windows]
"my-local-model" = 32000

[usage.prices."my-local-model"]   # $ per million tokens
input = 0
output = 0
```

### Plan limits

The sidebar shows how much of each tool's 5-hour and weekly limits your
account has used, once for all sessions (`Claude 5h 9% wk 60%`). Hover for
reset times; click a row to check now. hex asks each tool with its own
command, on its own login, and never reads your credentials:

- Claude Code: `claude -p /usage` (no model call, so it costs nothing).
- Codex: `account/rateLimits/read` on `codex app-server`.

hexd checks when it starts, then while a tool has sessions open: every five
minutes, and a minute after a turn ends. Turn it off with
`limits = false` under `[usage]`. API-key users have no plan limits, so
nothing shows for them.

### Which tool new work starts on

Settings → Agents lists your tools in order. New work that doesn't name a
tool starts on the first one with room left on its plan: a cast, a build, a
second opinion, the verifier, the assistant. A tool past its switch point
(90% of the 5-hour or weekly limit by default) is skipped until it resets
or drops well below. With **Ask** (the default) the switch is a choice on
the card you already get; your answer holds until that limit resets. hex's
own agents (assistant, second opinion, verifier) switch 15 points earlier,
leaving the rest for your sessions. A spell, tool or model you name is
never swapped; the card says if it's near its limit. Stale or missing
readings never cause a switch.

```toml
[routing]
order = ["claude", "codex"]
fallback = "ask"             # ask | auto | never
reserve = 15

[routing.switch_at]
"5h" = 90
week = 90

[routing.tools.codex.switch_at]   # per tool
"5h" = 97
```

### Handing a session to another tool

When a session stops at a plan limit, hex offers to hand it over or wait:
waiting is suggested when the limit resets within half an hour (Claude
Code continues by itself at the reset; Codex doesn't, so hex tells you
when it can carry on). It also offers it at the end of a turn once the
tool is past its switch point. Or pick **Continue on …** from a session's
menu at any time.

Handing over starts the other tool in the same folder, slot and piece of
work, with a brief hex writes from files, at no token cost: what you asked
(in your words), its last reply, the plan, what's changed in git, and
where the full conversation is. The old session ends. If the new one won't
start, the old one is resumed.

### Git workflow (hooks, checks, accounts, PRs)

hex can run the git workflow for a repo, the same whichever agent does
the work. Right-click the project's heading in the sidebar and choose
**Use hex's git workflow**. hex then does the following:

- **Hooks** run beside the repo's own, set in its git config, so
  husky, pre-commit and lefthook keep working:
  - no commits to `main`/`master`;
  - Conventional Commit messages;
  - the agent's `Co-Authored-By:` line;
  - a push after each commit (`hex: pushed <branch>`).
- **Checks** run on the files a commit or push changes, using the
  tools you have installed. Examples are `terraform fmt`/`validate`,
  `tflint`, `cargo fmt`/`clippy`, `prettier`/`eslint`/`tsc`, `ruff`,
  `shellcheck` and `yamllint`, plus any checks you add in
  `~/.config/hex/git.toml`. A passing run prints one line. A failing run
  prints what failed and the path to its log.
- **Accounts:** profiles in `git.toml` pick the name, email, signing key
  and SSH key for each repo. For two Azure DevOps logins on one host,
  they use Git Credential Manager's `azure-repos bind --local` instead
  of rewriting remotes. `az` and `gh` get a login of their own per
  profile.
- **Pull requests** on GitHub (`gh`) and Azure DevOps (`az repos`).
  When a planned piece of work is built and verified, hex runs the
  push checks, pushes, and opens a draft PR. The PR uses the repo's
  template, with the builder's text and hex's own facts. Without a
  plan, an agent runs `hex-git pr`.

See [docs/GIT.md](docs/GIT.md) for the design and `git.toml`.

### Optional: Claude Code hooks

Hooks add a few things OSC 7501 doesn't carry, like Claude's own session id
(for resuming later). To register them:

```sh
target/debug/hex-hook install     # or: cargo run -p hex-hook -- install
```

This copies `hex-hook` to `~/.local/bin` (`%LOCALAPPDATA%\hex\bin` on
Windows) and adds it to `~/.claude/settings.json` for `SessionStart`,
`UserPromptSubmit`, `PreToolUse`, `PostToolUse`, `PermissionRequest`,
`Notification` and `Stop`. Your other hooks and settings are kept, the
original file is backed up once as `settings.json.hex-backup`, and running it
again is harmless. `hex-hook uninstall` removes only hex's entries.

`hex-hook` does nothing outside a hex session, so it is safe to install
globally. It never prints, never fails and gives up after 500ms.

## Spells

Built-in spells are `claude`, `codex` and `shell`. Add or override spells in
`~/.config/hex/spells.toml` (`%APPDATA%\hex\spells.toml` on Windows,
`~/Library/Application Support/hex/spells.toml` on macOS):

```toml
[spells.claude-opus]
description = "Claude Code on Opus"
cmd = "claude"
args = ["--model", "opus"]
adapter = "claude-hooks"

[spells.local]
description = "Claude Code against a local model server"
cmd = "claude"
endpoint = { url = "http://localhost:11434" }

[spells.aider]
cmd = "aider"
resume = "rerun"            # claude | rerun | none
idle_after_ms = 2500        # quiet this long = done or waiting on you
attention = ['(?i)\(y/n\)', '(?i)^Run .*\?$']   # "your turn" prompts (regex)
```

Agents that report their own state (Claude Code, through OSC 7501) need
nothing else. For any other agent, hex guesses (`adapter = "activity"`, the
default for anything that isn't `claude` or your shell): **Working** while it
prints, then, once it has been quiet for `idle_after_ms`, **Needs you** if one
of the last lines on screen looks like a question (y/n prompts, "Allow …?",
"Do you want to …?" by default, or your own `attention` patterns), else
**Idle**. Set `adapter = "none"` to turn tracking off for a spell.

### Custom endpoints

Settings → Custom tools (or an `endpoint` in spells.toml) points a tool at
another API: a company gateway, a local model server, any OpenAI- or
Anthropic-compatible endpoint.

```toml
[spells.work-gpt]
cmd = "codex"
endpoint = { url = "https://llm.example.com/v1", key_cmd = "secret-tool lookup hex work-gpt", model = "gpt-5" }

[spells.llm-shell]            # no cmd: your shell
endpoint = { url = "http://localhost:8080/v1", key_env = "LOCAL_LLM_KEY" }
```

| Runs | What hex sets |
| --- | --- |
| Claude Code | `ANTHROPIC_BASE_URL`, the key as `ANTHROPIC_AUTH_TOKEN` (a placeholder when there's none, so your claude.ai login never goes to the endpoint), `ANTHROPIC_MODEL` |
| Codex | A provider of its own (`-c model_providers.hex-endpoint={…}`, `model_provider`), `wire_api = "responses"` unless you say `"chat"`; the key in `HEX_ENDPOINT_KEY`, which the provider names |
| Your shell, or any other program | `OPENAI_BASE_URL`, `OPENAI_API_BASE`, `OPENAI_API_KEY`, `OPENAI_MODEL`, which the OpenAI SDKs, aider, llm and most other CLIs read |

The vendor's own key variables (`ANTHROPIC_API_KEY`, `OPENAI_API_KEY`) are
dropped from such a session so they never reach the endpoint. hex doesn't
store the key: `key_env` names a variable (hexd takes your login shell's
variables when it starts) and `key_cmd` a command that prints it (a keyring,
a password manager). It's looked up at each launch, given only to that
session's environment, and never written to a file or an error message. The
endpoint's `model` is used unless you pick one when you start the session.

### hex chat: a terminal client for a hosted agent

`hex-chat` (bundled with hex) talks to an agent your company hosts behind
an OpenAI-compatible endpoint, and lets it act on your machine. Add it in
Settings → Custom tools ("hex chat"), or run it in any terminal with
`OPENAI_BASE_URL`, `OPENAI_MODEL` and optionally `OPENAI_API_KEY` set.

- It sends a short prompt (replace it with `HEX_CHAT_SYSTEM` or
  `~/.config/hex/chat.md`) and its local tools, nothing else.
- The agent can read, list and search files in the project (the git root)
  without asking. Writing, editing, running commands, and reading outside
  the project or files that may hold secrets (`.env`, keys) ask you first:
  yes, no (with a reason for the agent), or always for that kind of
  action this session.
- Output going back is capped and has secrets redacted.
- Esc (or Ctrl-C) stops the agent: its reply, a command it's running
  (and whatever that started), and the rest of its steps; it's told what
  was cancelled. On Windows it's Ctrl-C for now.
- `/file <path>` attaches a file and `/new` starts over. Piped input works
  too: `git diff | hex-chat "review this"`.
- Conversations are saved, so a hex session comes back in the same one
  after a restart.

The hosted agent has to accept tools a client declares and hand their
calls back. See [docs/CHAT.md](docs/CHAT.md).

### Restarts and reboots

Sessions live in `hexd`, so closing the window doesn't end them. If `hexd`
itself stops (a reboot, or restarting it), it brings every session back
next time it starts, under the same ids, so your tabs and grids are just as
you left them:

- **Claude Code** sessions continue their conversation (`claude --resume`).
  hex starts each one with `--session-id`, so it knows which conversation
  is whose; after `/clear` it follows the new one, unless another session
  shares the folder.
- **Other spells** start again in the same folder (`resume = "rerun"`), or
  stay closed with `resume = "none"`.

A session that ends on its own (you typed `exit`) isn't brought back.
`hexd` keeps the list in `sessions.json` beside `workspace.json`
(`~/.local/share/hex` on Linux).

## Casting a session

`Ctrl+Shift+T` (or **Cast**) opens the cast dialog:

- **Where:** your three most recent projects are one click; search covers
  the git projects hexd finds up to three folders below your home folder;
  **Browse…** picks any folder.
- **Branch:** a *new worktree* creates the branch from the main clone's HEAD
  in a folder next to the main clone (`~/hex/hex` + `feat/cast` →
  `~/hex/feat-cast`); an *existing branch* opens its worktree, or creates
  one; *no worktree* runs in the main clone or the chosen folder.
- **Spell** and **runtime**: your machine, or a Docker sandbox.

The new session opens in the focused pane if it's empty, otherwise beside it.

### Docker sandboxes (on your machine or in Docker's cloud)

On Linux, with [Docker Sandboxes](https://docs.docker.com/ai/sandboxes/)
installed (`sbx`, signed in), a session can run in a microVM of its own
that sees only its project: pick **Docker sandbox** as the runtime. The
pane header says **sandbox**, and its menu opens a shell in the sandbox.
Design and reasons: docs/SANDBOX.md.

- It shares the project's repo (and, for a worktree, the main clone's
  `.git`), with git's config and hooks covered by read-only copies, so
  nothing inside can make git on your machine run a program.
- The agent commits inside; hex pushes the commit from your machine (with
  hex's git workflow on, or where the repo's own post-commit hook pushes
  after each commit). Opening a PR happens on your machine too.
- An endpoint key stays in sbx's store: the agent sees a placeholder that
  sbx swaps for the key on its way out. An endpoint on your machine
  (`localhost`) is reached as `host.docker.internal`, without a key.
- A host the sandbox's policy doesn't cover shows as a card on the
  session: allow it for this session, or not.
- Its conversation stays on your machine, in hex's state folder, so a
  restart resumes it; the sandbox stops when the session ends and goes
  when you remove the session.
- Teams stay on your machine for now: they call hex's own tools, which a
  sandbox can't reach yet.
- Docker's kits give Claude Code and Codex about 20 KB of instructions,
  read every turn (much of it about pushing from inside). hex writes a
  short page in their place. Rules of your own for every sandboxed session
  (commit conventions, say) go in `~/.config/hex/sandbox.md`, added after
  hex's page.
- **Docker cloud** (a Docker Agentic Platform account; billed per second
  while it runs): the session runs in a cloud sandbox that shares
  nothing with your machine. Its branch goes in as a git bundle (not
  your uncommitted changes); its commits come back to
  `refs/hex/cloud/<session>`, pushed from your machine where the repo
  pushes after a commit, and **Bring the cloud's commits here** on the
  pane brings them into your worktree. Its transcript comes back too.
  Sign agents in once for the cloud:
  `sbx --cloud secret set anthropic --oauth` (and `openai`).
- **Cloud size**: micro (1 vCPU, 2 GB), small (2, 4), medium (4, 8),
  large (8, 16) or xl (16, 32), billed per second by size. The cast
  dialog picks it; the default comes from the spell's `cloud_size`, else
  Settings → Sandboxes → Docker cloud (small). Fixed for the session's life.
- **Paused when idle**: a cloud session waiting on you for 5 minutes
  (Settings → Sandboxes → Docker cloud → Pause when idle) is synced and its
  sandbox stopped, so it isn't billed; the pane shows "cloud · paused"
  and the next key you type starts it again and carries on the same
  conversation. It isn't paused while something inside is busy (a
  test run left going in the background), and **Keep awake while idle**
  on the pane's menu turns pausing off for that session.
- **Teams** run in a local sandbox too: hex's team tools (saving the
  plan, finishing a build, a second opinion) reach the agent through
  sbx's MCP gateway, from a server hex registers for that session only.
  Not yet in Docker's cloud.
- **Project kits**: put an sbx kit in `.hex/sandbox/` (start from
  `docs/examples/sandbox-kit/`) and every local sandbox for the project
  starts with its tools installed, built once and cached, so agents
  don't spend turns installing them. hex asks before building a kit and
  again whenever it changes (docs/KITS.md).
- **Org sandbox kit**: a signed, digest-pinned kit your org publishes
  (Settings → Sandboxes → Kits) goes beneath every project's
  kit; hex checks its signature before each new sandbox.
- **Other agent tools**: GitHub Copilot CLI, Gemini CLI, OpenCode,
  Cursor Agent and Aider show up as spells when they're installed, as
  plain terminals (basic support: no state, resume or teams yet).
- **Your own sandbox kits** (Settings → Sandboxes → Kits): kit
  folders of your own for the projects you name (a Node kit here, a
  Maven one there), to try a kit before it goes to a project or the
  org. Kits may run commands inside the sandbox when it's made and each
  time it starts, like `npm install` (`docs/examples/node-kit/`); hex
  shows each one when it asks.
- **Sandboxes list** (`Ctrl+Shift+D`): every Docker sandbox, on this
  machine and in the cloud, with its state (running ones in the cloud
  marked as billed), size, age and the session it belongs to. A running
  session's sandbox ends with the session; any other can be stopped or
  removed from the list.
- Sign in once per tool and every sandbox has it: Claude Code with
  `/login` in its first sandboxed session, Codex with
  `sbx secret set openai --oauth` (its own `/login` stays in one sandbox).

## Tabs and the grid

The sidebar always lists every session, grouped by project (all worktrees
of a repo sit under its main clone), with anything waiting on you queued at
the top. Tabs along the top each hold a split grid; switching tabs only
changes the grid.

- Click a session to show it: hex switches to the tab that has it, or puts
  it in the focused pane.
- Drag a session (sidebar row or pane header) onto a pane: the edges split
  it, the middle swaps the session in. Drag the gaps between panes to resize.
- `+` opens a new tab, empty or from a grid preset. Fill an empty slot by
  clicking it, then a session, or with **Cast here**.
- Double-click a tab (or right-click → Rename) to rename it. Closing a pane
  or a tab never stops its sessions; right-click a session to kill it.
  Right-click a project heading to end all its sessions (or remove its
  finished plans), or a plan to remove that piece of work. These ask for a
  second click, and plan files stay in the folder.

Tabs and layouts are stored by `hexd` (in `~/.local/share/hex/workspace.json`
or the platform equivalent; `HEX_STATE_DIR` overrides the folder), so they
survive GUI and daemon restarts.

### Project layouts

A layout file opens a whole tab of sessions at once. Put them in
`~/.config/hex/layouts/` (**+ → New layout file…** writes a commented
template) and open them from **+** in the tab bar:

```toml
name    = "hex dev"
project = "~/hex/hex"      # the main clone
shape   = "main-stack"     # single | columns | main-stack | grid-2x2

[[pane]]
spell  = "claude"
branch = "ask"             # asks for a new branch and makes its worktree

[[pane]]
spell  = "claude"
branch = "main"            # that branch's worktree (created if needed)

[[pane]]
spell = "shell"            # no branch: the main clone
```

Leave `shape` out to fit the number of panes. Problems with a file show at
the top of settings.

## Search

The magnifier in the title bar (`Ctrl+Shift+F`) searches every session at
once: each terminal's screen and scrollback, and for Claude sessions the
conversation itself (what you asked and what Claude replied), since Claude
draws full-screen and keeps its history in its transcript. Results are
grouped by session; pick one (arrows and Enter work) to jump there. Terminal
matches are scrolled to and highlighted. With text selected in a terminal,
the search starts from it.

Narrow it with filters at the start (or the chips under the box):

| Filter | Searches |
|---|---|
| `me:` | only your prompts to Claude |
| `claude:` | only Claude's replies |
| `term:` | only terminal text |
| `in:lunachron` | only sessions in projects matching `lunachron` |
| `branch:fix/sync` | only sessions on matching branches |

They combine: `in:lunachron me: calendar` finds what you asked about the
calendar in lunachron sessions.

## Ask hex

Click the hex logo (or press `Ctrl+Shift+A`) to ask about your sessions:
"what's waiting on me?", "how far did we get on lunachron?", "which session
was fixing the sync crash?". The assistant looks before it answers: it lists
sessions, searches them, and reads Claude conversations and terminals, then
links the sessions it mentions so you can jump to them.

Pick its model once under **Settings → Assistant**:

- **Claude Code (your login)**, the default: hexd runs your installed Claude
  Code headless (`claude -p`) with the login you already use, so there's no
  API key to set up. Answers count toward your plan's limits. It gets none
  of Claude Code's own tools, only hex's read tools.
- **Claude API** with an API key.
- **An OpenAI-compatible server**: OpenAI, or one you run, such as Ollama
  (`http://host:11434/v1`), LM Studio, llama.cpp (`llama-server --jinja`)
  or vLLM. The model needs tool calling.

Haiku is quick, cheap, and enough for most questions. API keys are kept in
the system keychain, never in `settings.toml`; `ANTHROPIC_API_KEY` /
`OPENAI_API_KEY` work too. The first time you open it,
hex reminds you that the assistant reads every session's terminal and Claude
conversation and sends what it reads to that model.

When you ask, it can also act: start a session (any spell, in a folder, a
project, or a new empty git folder under `~/hex/work`, with a model,
effort level and first message), send a message to an agent that's
waiting for a prompt, or bring a session into view. Each action shows up
as a card with exactly what will run, and nothing happens until you allow
it. **Settings → Assistant → Ask before acting** turns the cards off. hex
only types into agents that report their own state (Claude Code) while
they're idle, so a message never lands in a shell or a permission prompt.

The cards are consent, not a sandbox: they stop a model from acting
without you, but any program running as you can reach hexd anyway.

### Teams

A session can start as a **team**: a lead with a brief and a few agents it
can hand work to, each on its own model. Pick one in the cast dialog, or
ask the assistant ("plan out which SCM provider to use"). Built in:

- **plan**: plan work before building it. The lead runs on the planner
  model (Opus by default) at high effort, doesn't edit code, and saves the
  plan with hex's `save_plan` tool, which writes `PLAN.md` and keeps every
  revision. A cheap researcher (Haiku) handles specific lookups.
- **build**: build with a planner on hand. Big or unclear work goes to a
  planning agent first, keeping the build session's context clean.

Teams work the same on Claude Code and Codex. hex writes the agents into
the session folder (`.claude/agents/hex-*.md`, `.codex/agents/hex-*.toml`,
kept out of commits via `.git/info/exclude`), adds the brief, and gives
the session hex's MCP server for `save_plan`.

#### Agents

Teams are made of **agents**, defined once in **Settings → Agents**
(saved to `~/.config/hex/agents.toml`): each has a description, a model
per tool (Claude Code, Codex; empty uses the tool's default), an effort,
what it may do, and its instructions. Built in:

| Agent | Does | Default |
|---|---|---|
| planner | leads the `plan` team; the `build` team hands it planning | Opus, high |
| builder | leads the `build` team | Sonnet, medium |
| researcher | cheap lookups for a team | Haiku, low |
| second-opinion | reviews a plan | the other provider |
| verifier | checks a finished build against its plan | the other provider |

Change any of them (and reset them), or add your own and tick which teams
can hand it work. `~/.config/hex/teams.toml` adds or replaces teams, which
name their agents:

```toml
[teams.review]
description = "Review a change before merging"
lead = "planner"
read_only = true
agents = ["researcher"]
brief = "Review the current branch against main. Report problems by severity."
```

### Routing

**Settings → Assistant → Routing** says what to start for which kind of
work. When you ask the assistant to start something, it uses the first
rule that fits and shows which on the approval card ("Why: planning a new
project → plan team"). The defaults:

| Kind of work | Starts |
|---|---|
| Planning: a new project, a large feature, open design questions | Claude Code as the `plan` team |
| Building something planned or sizeable | Claude Code as the `build` team |
| A small, specific change or fix | Claude Code on Sonnet |

Questions and lookups don't start anything: the assistant answers them
itself.

Edit, add or remove rules there; a rule can name any spell (Codex too),
team and model.

#### From plan to build, in one slot

A planning team starts a **piece of work**, which keeps one slot in the
grid from planning through to building, so several can run in one tab
without scattering panes. The slot's header shows where it is (Plan ▸
Review ▸ Build), and what it shows follows along:

- **Planning:** the planner.
- **Second opinion:** the planner and the reviewer side by side, both
  live, so you can watch Codex (or Claude Code) work through the plan.
- **Ready:** once the planner has folded the review in and gone idle,
  the review comes first, to settle anything the models disagree on, then
  the plan. A switcher flips between Review, Plan and the planner.
- **Building:** **Build** ends the planner (its conversation can be
  resumed from the ledger) and the builder takes the slot. Build is only
  offered once the planner and the review are done.
- **Verifying:** when the builder finishes (it tells hex with its
  `finish_build` tool), the verifier agent checks the work against the
  plan, read-only, beside the builder, and tags each finding as a
  blocker, suggestion or nitpick. The kinds ticked in Settings → Agents →
  Verify builds go straight back to the builder to fix; the full report is
  in `VERIFY.md`. One check per build. Whether to verify is a setting
  (always / ask / never); "ask" puts a box beside Build.

Plans and reviews stay in the sidebar under their project, with a document
icon; sessions show their role (planner, reviewer, builder). Each project
keeps a ledger (`ledger.jsonl` in hex's data folder) of what happened and
which session, and which agent conversation, did it.

#### Plans and reviews in the grid

When a team saves a plan, or a second opinion comes back, the document
opens in a pane beside its session (or, if that session isn't on screen,
a card offers to open it). Inside a piece of work, the second opinion runs
as a session beside the planner instead.

Read the document rendered, or **Edit** it in place for quick changes.
**Submit plan** saves (a saved `PLAN.md` becomes a new plan revision),
sends your edits to the agent that wrote it, and goes back to reading: a
small edit goes as a diff, so it sees exactly what you changed, and a
rewrite as the new text in full. **Cancel** drops the edits. hex only
sends when the agent is waiting for a prompt.

A plan pane lists the plan's revisions (marking ones that had a second
opinion); pick one to look back at it. **Build** starts a builder below
the plan: a fresh session in the same folder, as the `build` team, told
to build from that revision, keep to its decisions, and ask before
settling its open questions. Building from an older revision restores it
as `PLAN.md` first. The assistant can do the same ("build the SCM plan").

Markdown files you Ctrl+click in a terminal open the same way, in a pane
beside that session (right-click → **Open in its app** for your editor).

#### Second opinion

A model from another provider catches gotchas one model misses. Once a
planning team has saved its plan, it asks hex for a second opinion
(`second_opinion`). hex runs the other tool read-only in the project
folder, on your own login, once per plan revision, and writes the result
to `REVIEW.md`; the planner then reconciles it into the plan. Set it up in
**Settings → Assistant → Second opinion on plans**:

- **When**: ask each time (the default), always, or never. "Ask" is
  answered when the team starts: the card that starts it (or the cast
  dialog) has a "Get a second opinion" box, so a team that finishes later
  doesn't need another card.
- **How**: review the plan (cheaper), or plan independently and compare
  (catches more, about twice the tokens).
- **Who**: Codex or Claude Code, run as a read-only session you can watch,
  which hands its review back with hex's `save_review` tool; so a Claude
  plan can be checked by GPT and the other way round. Install and sign in
  to that tool first.
- **Model**: empty for the tool's default.

A small review with Codex took about 18 seconds and 51k input tokens
(48k of them cached, mostly Codex's own instructions).

### hex's tools over MCP

`hexd mcp` serves the assistant's tools (list sessions, search them, read a
session's conversation or terminal) as an MCP server over stdio, talking to
the running hexd. The Claude Code provider uses it, and any MCP client can:

```sh
claude mcp add hex -- hexd mcp              # read and act (actions wait for approval)
claude mcp add hex -- hexd mcp --read-only  # read only
```

## Instructions

`AGENTS.md` is the one place for a project's instructions, for every
agent. Codex reads it itself. For tools that don't (Claude Code), hex passes
it in when it starts a session, labelled as the project's instructions, on
every way a session starts (casts, teams, builds, checkers, restores). It
follows Codex's rules: each folder from the checkout's top down to the
session's, `AGENTS.override.md` over `AGENTS.md`, up to 32 KiB. hex skips
it when the tool already gets it (a `CLAUDE.md` with `@AGENTS.md`), and
in folders the tool doesn't trust, so an untrusted clone's `AGENTS.md`
isn't promoted to its instructions.

**Instructions** in the title bar (`Ctrl+Shift+M`) opens a panel listing
the files the focused session's agent loads, in order, with a line saying
how `AGENTS.md` reaches it. For Claude Code that's:

- **Managed**: your organisation's policy file.
- **You**: `~/.claude/CLAUDE.md` and `~/.claude/rules/`.
- **Project**: `CLAUDE.md` and `.claude/CLAUDE.md` in the folder and every
  folder above it.
- **Rule**: `.claude/rules/*.md` (ones with `paths:` only load for matching
  files, so they're greyed).
- **Local**: `CLAUDE.local.md`.
- **Import**: files pulled in with `@path`, nested under the file that
  imports them.
- **Shared**: `AGENTS.md`.

Each shows its size and a rough token count, and opens to a formatted
preview where every heading folds, with **Source**, **Edit** (in hex's
editor) and **Show in folder**. Without an `AGENTS.md`, the panel offers to
create one (starting from your `CLAUDE.md`, if there is one). With a
`CLAUDE.md` that has instructions of its own, **Move into AGENTS.md** opens
`AGENTS.md` with them added under a heading, for you to tidy and save; then
**Replace CLAUDE.md with @AGENTS.md** leaves one file to keep. Nothing is
written until you save or click.

## Links, copy and paste

Web links, OSC 8 hyperlinks (Claude Code prints these for files) and file
paths that exist (`src/main.rs:42`, `~/notes.md`, `/etc/hosts`; relative ones
resolve against the session's folder) are underlined on hover. `Ctrl+click`
(`Cmd+click` on macOS) opens them: links in your browser, files in their
default app, folders in the file manager. Right-click a link for *Reveal in
file manager* and *Copy*.

Right-click a terminal for Copy, Paste, Select all and Clear scrollback.

## Settings and themes

Open settings with ⚙ or `Ctrl+,` (`Cmd+,` on macOS). Everything saves as you
go to `~/.config/hex/settings.toml` (`%APPDATA%\hex` on Windows,
`~/Library/Application Support/hex` on macOS), which you can also edit by
hand:

```toml
theme = "graphite"

[keys]                      # only what you change; see the Keyboard section
next_tab = ["Alt+L", "Ctrl+Tab"]

[gestures]
# Each gesture steps through "sessions", "tabs", "projects", or is "off".
grid = "sessions"           # two fingers sideways over the grid
tab_bar = "tabs"            # two fingers sideways over the tab bar
vertical = "projects"       # two fingers up/down while holding `modifier`
modifier = "alt"            # alt | ctrl
three_sideways = "tabs"     # three fingers (Linux only)
three_vertical = "off"
reverse = []                # gesture names to flip, e.g. ["vertical"]
swipe_distance = 140        # px of travel before a two-finger swipe fires

[links]
require_modifier = true     # Ctrl/Cmd+click to open links
```

Themes are TOML files in the `themes` folder beside it. hex ships Graphite,
Ember, Tide, Daylight and Violet; **Customise this theme** copies the current
one there for you to edit, and a file named like a built-in replaces it.
A theme sets the UI colours, the agent-state colours and the terminal's 16
ANSI colours; anything left out comes from the built-in dark or light theme.
Saving a theme or settings file applies it straight away.

## Shortcuts

All rebindable in settings except `Alt+1`…`9`. Swipes are set per gesture
under **Gestures & links** (defaults shown).

| Action | Shortcut |
|---|---|
| Next / previous tab | Two-finger sideways swipe over the tab bar, three-finger sideways (Linux), `Alt+→` / `Alt+←`, `Ctrl+Tab` / `Ctrl+Shift+Tab`, `Ctrl+PgDn` / `Ctrl+PgUp` |
| Go to tab 1–9 | `Alt+1` … `Alt+9` |
| Next / previous session (sidebar order) | Two-finger sideways swipe over the grid, `Alt+↓` / `Alt+↑` |
| Next / previous project | Two-finger swipe down / up with `Alt` held |
| Cast a new spell | `Ctrl+Shift+T` |
| New empty tab | `Ctrl+Shift+N` |
| Settings | `Ctrl+,` |
| Instructions panel | `Ctrl+Shift+M` |
| Search every session | `Ctrl+Shift+F` |
| Ask hex about your sessions | `Ctrl+Shift+A`, or click the hex logo |
| Sandboxes list | `Ctrl+Shift+D` |
| Copy / paste | `Ctrl+Shift+C` / `Ctrl+Shift+V` (`Cmd+C` / `Cmd+V` on macOS) |
| Open a link or file | `Ctrl+click` (`Cmd+click` on macOS) |

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or
[MIT license](LICENSE-MIT) at your option.

Unless you explicitly state otherwise, any contribution intentionally
submitted for inclusion in hex by you, as defined in the Apache-2.0 license,
shall be dual licensed as above, without any additional terms or conditions.
