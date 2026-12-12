# Sandboxes: running a session in a Docker sandbox

Status: built 2026-11-30 on `release/v0.2` (Linux), from tests with
`sbx` v0.54.1 on Linux (Bazzite, KVM), revised after a Codex second
opinion (changes listed at the end). What the build changed or left out
is in "As built" at the end.

## The goal

When casting a spell, the Runtime choice (today "Host", with "Docker
sandbox" greyed out) runs the session inside a Docker Sandbox: a microVM
with its own kernel, Docker and network, which sees only what hex shares
with it. A mistake or a prompt injection inside it can't reach the rest
of the machine.

As on the host, these keep working:

- worktrees, including several pieces of work in one area at once;
- resume after a restart;
- transcripts, usage and search;
- state through OSC 7501;
- custom endpoints;
- hex's git workflow.

Cloud sandboxes (`sbx --cloud`) come later. Nothing here should rule them
out.

It's agent-agnostic: what's tool-specific goes through the tool adapters
(docs/ADAPTERS.md).

**Linux first.** `sbx` also runs on Windows 11 and Apple-silicon macOS.
Before offering it there, check on each one:

- path mapping;
- the launcher;
- finding transcripts;
- terminal size;
- stopping.

## What the tests showed

| Question | Finding |
| --- | --- |
| Sharing folders | `sbx create AGENT PATH [PATH[:TARGET][:ro]]...` shares the host files themselves (no sync), at the same path by default. Fixed when the sandbox is created. |
| Worktrees | Share the worktree and the main clone's `.git`: git works inside, and a commit made in the sandbox shows on the branch on the host. |
| Covering a path | A file or folder shared over a path inside another share replaces it (`empty:/path/.env:ro` reads as empty). `:ro` alone only stops writes. |
| Isolation | Nothing outside the shares exists inside (not even `/home/<user>`). |
| Transcripts | Claude Code with a host folder shared at `~/.claude/projects/<key>` wrote its transcript straight to the host, owned by the user. |
| OSC 7501 | Passes through `sbx exec -it` both ways. |
| Terminal size | Starts at 0×0 under `sbx exec -it`. The first resize fixes it. |
| Killing | Killing the `sbx exec` client leaves the process inside running. `sbx stop` ends everything inside. |
| hexd's socket | A host Unix socket in a share works from inside. |
| localhost | Blocked by default and queued in `sbx policy approval ls`. With a rule for the sandbox, `host.docker.internal:<port>` reaches the host. |
| Keys | `sbx secret set-custom --host H --env NAME --value-stdin --sandbox S` gives the sandbox a placeholder. The host proxy puts the real value in request headers only. |
| Speed | First sandbox about 15s (image download, about 230 MB). Then: create about 6s, restart a stopped one about 3s, `sbx exec` under 1s, stop under 1s. |
| Machine-readable | `sbx ls --json`. `sbx exec` exits 125 when it couldn't run the command. |
| Docker's "host sessions" kits | One host folder for every sandbox, so sandboxes see each other's transcripts. Not used. |

## Shape

### One sandbox per session

Each sandboxed session gets its own sandbox, named
`hex-<project>-<session id>`. Several sessions can still work in one
worktree, each in its own VM. Why per session:

- **Transcripts stay private.** A session's VM holds only its own
  history.
- **Grants stay with one session.** Network rules, endpoint secrets and
  host access belong to that session only.
- **Stopping is reliable.** `sbx stop` ends everything inside. No
  process-group tracking in a VM the agent controls.
- **No clashes.** Ports, Docker and installs aren't shared, even with a
  session in the same worktree.

**Lifecycle follows the session.**

| Session | Sandbox |
| --- | --- |
| Starts | created, or started if it already exists (resume) |
| Ends or is killed | `sbx stop` |
| Forgotten or removed | `sbx rm`, its secrets and rules removed |

A resumed session gets its sandbox back with whatever the agent installed.
If the sandbox is gone, a new one is created and the conversation still
resumes, because transcripts live on the host.

**Ownership is recorded first.** Before `sbx create`, hex writes the
sandbox name, session id and a launch generation to its state folder
(`<state>/sandbox/<name>/sandbox.json`). On start, hexd reconciles:

- sandboxes it made with no live session are stopped;
- a create that was cut short is removed;
- any it made that are gone are dropped from its records.

Create, start, stop and remove for one sandbox are serialized, and a
launch waits for a stop or remove in progress. hex never touches a
sandbox it didn't record.

### What's shared

hex states every share explicitly. The paths are canonical, and nothing
is shared above them.

1. **The session's folder.** Sandboxed sessions must have one: no
   default to the home folder. hex refuses these, or any folder that
   contains them:
   - the home folder;
   - `/`;
   - hex's state folder.
2. **The main clone's `.git`**, when the folder is a worktree (from
   `git rev-parse --git-common-dir`), writable, with git's configuration
   covered. See Git.
3. **The session's own state folder**,
   `<state>/sandbox/<name>/home/`, shared at the paths its tool keeps
   conversations. See Transcripts.
4. **hex's binaries** the session calls: `hex-git` (the repo's hooks name
   it), `hex-chat`, the launcher. Read-only, at their host paths.

hexd's socket is not shared (see hex's tools).

### Git

The agent commits inside; hex pushes from the host. The sandbox can't
change how git behaves on the host.

- **git's configuration is covered.** A writable `.git` would let the
  agent set, for example, `core.fsmonitor` or add a hook in
  `.git/config` or `.git/hooks`. Git on the host would then run it the
  next time hex runs `git status`. So hex shares these over the
  `.git` share, as read-only copies made at creation:
  - `.git/config`;
  - the checkout's `config.worktree`. Git reads that file when the repo
    turns on `extensions.worktreeConfig`, so hex creates it empty first
    if it's missing (the agent could otherwise make one);
  - `.git/info`.

  It also shares an empty `.git/hooks`.
  - hex-git's hooks are defined in that config, so they still run
    inside.
  - The user's own `.git/hooks` (for example from `~/.git-templates`)
    don't run inside. They would fail there anyway, with no credentials.
  - Commits, refs, the index and objects stay writable.
- **Git on the host is told where git's folders are.** Covering files
  isn't enough: the agent can still write the files git uses to *find*
  its folders, `.git/commondir` or a worktree's `.git` file, and point
  git at a copy of `.git` with a config of its own. Git on the host
  would follow it and run what that config names (`core.sshCommand` or a
  credential helper, when hex pushes). So when a session's sandbox is
  first made, before the agent has run, hex notes the checkout's top
  folder, git dir and common dir in its own state (`sandbox-pins/`, which
  no sandbox shares). From then on, every git command hex runs for that
  session's folder and the checkout's top sets `GIT_DIR`,
  `GIT_COMMON_DIR` and `GIT_WORK_TREE` from the note, which git prefers
  to those files, and `core.fsmonitor=false`. A relaunch after a restart
  uses the note, not the folder. The note is for exactly those two
  folders: a repo inside the checkout isn't pinned. This is
  `hex_git::git::pin`, and the tests in `git.rs` and `sandbox.rs` write
  the redirecting files and check git ignores them.
- **No git credentials inside.** hex blocks sbx's `GH_TOKEN` placeholder
  rule for its sandboxes, and passes no git account variables (see
  Starting a session).
- **Push after commit, from the host.** hexd already watches each
  worktree's git state. For a sandboxed session's worktree, when the
  branch tip moves, hexd runs hex-git's push step on the host. It uses
  the repo's profile and accounts and the same rules as now (lock per
  remote/branch, newest tip, never force). The hook's own push step
  inside sees `HEX_SANDBOX=1` and skips, saying the host pushes.
- **Publishing is unchanged.** hex already publishes for a PR on the
  host (docs/GIT.md): it pins the commit, runs the push checks, pushes
  and opens the PR.
- **Publishing a sandbox's work doesn't run its code on the host.** The
  push checks run on this machine, in the checkout the sandbox wrote, and
  several run that checkout's own code: clippy (`build.rs`, proc macros),
  eslint and prettier (plugins, config), tsc and the others that run the
  repo's `node_modules/.bin`, `terraform validate` and `tflint` (providers,
  plugins), and the commands in `git.toml`. For work built in a local
  sandbox (`WorkInfo.sandboxed`, set when the builder starts there and kept
  once set), hex doesn't run those checks on the host, says which weren't
  run ("CI runs them"), and runs the ones that use an installed tool on
  files and data-only config (`cargo fmt`, `terraform fmt`, `ruff`,
  `shellcheck`, `yamllint`). The push runs without the repo's hooks too,
  as `core.hooksPath` can point into the checkout (husky). It also names
  files a tool started on this machine would run commands from
  (`.claude/settings*.json`, `.mcp.json`, `.codex/config.toml`,
  `.cursor/mcp.json`, `.envrc`, `.vscode/tasks.json`) that are untracked,
  ignored or changed, since they aren't in the branch to review. Running
  the checks inside the sandbox with `sbx exec` against the pinned commit
  would keep them; it isn't built.
- **What's still exposed.** Through the shared objects and refs, the
  agent could:
  - read other worktrees' committed content in the same repo;
  - move other branches' refs;
  - add a repo inside the checkout (a submodule's own `.git/config`, or
    a nested clone) that a git command run *in that repo* would trust.
    hex doesn't run git there for the session, but a tool that does, for
    example the user's shell, would.

  The first two don't run code on the host. Moved refs can be recovered from the
  reflog, and hex only ever pushes the session's own branch at the commit
  it checked. If that's too much for a project, sbx's clone mode (the
  agent works on its own clone, and hex fetches its commits) is the
  stricter option. It's not planned now, because it hides work in
  progress until it's committed.

### Starting a session

hexd still owns the PTY, and runs:

```
sbx exec -it -w <cwd> -e K=V ... <sandbox> <launcher> <program> <args...>
```

- **A launch spec, not a host command.** `Spell::command` resolves host
  programs and the host shell, so the sandbox path builds a guest launch
  spec instead:
  - the program, cwd, args and env as they'll be inside;
  - the adapters' argument order kept as now;
  - the program named as the kit installs it, never a host path.
- **Kit.** The adapter names one: Claude Code `claude`, Codex `codex`,
  anything else `shell` (hex-chat runs as the shared binary on it). A
  spell can set `sandbox_kit`. The kit is recorded with the sandbox, and
  a different kit on resume means a new sandbox.
- **Environment from an allow-list.** The guest gets only:
  - hex's own variables (`HEX_SESSION_ID`, `HEX_COAUTHOR`,
    `HEX_SANDBOX=1`);
  - the spell's `env`;
  - the adapter's endpoint wiring, built with the guest URL (a
    `localhost` URL rewritten to `host.docker.internal` before wiring,
    since Codex puts it in argv) and a placeholder in place of the key.

  It doesn't get:
  - the host environment;
  - git profile variables;
  - `HEX_SOCKET`.

  Host secret lookup is separate from adapter wiring.
- **The launcher** (a small binary, shared read-only) waits for the
  terminal size hexd passes, so the agent never sees 0×0. It then execs
  the program. Nothing depends on files the guest could rewrite.
- **The `sbx` banner** ("✓ sandbox … started") is avoided by starting the
  sandbox with a separate `sbx` call first. The pane shows creation
  progress.

### Transcripts and resume

Each adapter names the folders under the agent's home that hold its
conversations. This is a new optional, location-aware part of
`Conversations`:

| Tool | Folders (under `/home/agent`) | Host lookup |
| --- | --- | --- |
| Claude Code | `.claude/projects/<project key>` | `transcript_in(root, …)` with the session's folder as root |
| Codex | `.codex/sessions`, `.codex/archived_sessions` | `rollout::find_in` / `discover_in` on the session's folder |
| hex-chat | `chat/` under `HEX_STATE_DIR`, which points into the session folder | the store, plus a reader if search is offered |
| no adapter | none | comes back by re-running |

- They're shared from `<state>/sandbox/<name>/home/…`, at creation, so
  the session sees only its own history. Sign-in and tool settings stay
  inside, under sbx's control.
- **The session's runtime and storage are saved with it** (`Saved`). A
  restart then resumes it in its sandbox, reading from the right place.
- **The guest writes these files, so hex reads them as untrusted:**
  - opens refuse symlinks and special files;
  - lookups stay inside the folder;
  - sizes are capped.

  This applies to discovery, usage, search and resume. Today's readers
  follow paths and walk folders with `is_dir()`.
- **Different inside a sandbox:**
  - Claude's live "which conversation is this process on" check
    (`sessions/<pid>.json`) is skipped. hex keeps the id it chose at
    launch, so a `/clear` inside isn't followed.
  - Codex discovery matches the guest cwd, which is the same path as on
    the host.
- **`sbx rm` loses no conversation.** Forgetting a session deletes its
  state folder too.

### Endpoints

- **The key never enters the VM.** hex looks the key up at launch as
  now. It stores it with `sbx secret set-custom --sandbox <name> --host
  <endpoint host> --env <the tool's key variable> --value-stdin`. The
  guest gets a placeholder, and the proxy puts the key into headers,
  which is where Claude, Codex and OpenAI-style tools send it.
- **sbx's secret store keeps it on the host** until the sandbox is
  removed. That's sbx storing it, not hexd.
- **Network rule.** The endpoint host gets a rule for that sandbox only,
  for exactly that host and port.
- **localhost.** A `localhost` endpoint is rewritten to
  `host.docker.internal`. Its rule needs the user's approval the first
  time, because it opens a host service to the VM.

### Network approvals

Hosts the policy doesn't cover queue in `sbx policy approval ls`. While
sandboxed sessions run, hex polls it and shows each request as an
approval card on its session: "Allow `pypi.org:443` for this session? /
no". The answer goes to `sbx policy approval`.

If the global policy isn't set up, hex asks once, suggesting
`balanced`.

### hex's tools for agents

Sandboxed sessions start without hex's MCP tools (teams, plans,
plan/build) and without Claude hooks over the socket. hexd's socket can
start sessions on the host, and today's MCP scopes trust the session id
the caller gives and resolve targets against everything.

State comes through OSC 7501 alone, which needs no socket.

Later, a broker would add them back, with:

- a socket per sandbox, with the session identity bound to the
  connection;
- server-side checks on every target, path and side effect;
- anything it starts placed in a sandbox too.

### Settings and UI

- **Cast dialog.** Runtime: Host / Docker sandbox. The option is
  enabled when `sbx` is found (PATH, `~/.docker/sbx/bin`) and signed in.
  Otherwise it says what's missing.
- **Teams and plan/build** stay host-only until the broker exists.
- **Spell default.** A spell can set `runtime = "sandbox"`, still a
  choice at cast time.
- **Pane header.** A sandbox badge. Menu: open a shell in the sandbox,
  stop, remove.
- **Settings → Sandboxes.** hex's sandboxes (`sbx ls --json`, only the
  ones hex recorded), with size and state, and a remove button.

### Cloud sandboxes (Docker's cloud)

Status: built 2026-12-01 (see "As built, cloud" at the end), from a probe
of `sbx --cloud` v0.54.1 on a Docker Agentic Platform account
(pay-as-you-go, $250 new-user credit).
Runtime `Cloud`: the session runs in a cloud sandbox of its own, which
shares nothing with this machine.

**What the probe showed**

| Question | Finding |
| --- | --- |
| Create | `sbx --cloud create --name N --ttl D --on-timeout stop KIT`: about 8 s. Shapes micro to xl; default small (2 vCPU, 4 GiB). |
| Code in and out | No host folders. `sbx --cloud cp` copies files or folders each way (2–3 s). A `git bundle` copied in clones; one made inside and copied out fetches cleanly here. |
| Terminal | `sbx --cloud exec -it`: OSC 7501 both ways; starts at 0×0 (the same `stty` fix). |
| Network | Account default shown as deny-all, yet pypi, github, npm and example.com were all reachable from the shell kit. No approval queue (`policy approval` isn't supported with `--cloud`). `--allow-network` at creation. |
| Stop / resume | `stop` in ~1 s, not billed while stopped. `exec` on a stopped sandbox resumes it (~4 s), files kept, TTL restarted. |
| TTL | Default 1 h; `sbx --cloud ttl +30m`; never past 24 h from creation. `ttl --json` gives `expires_in_seconds`, `max_remaining_seconds`. |
| Sign-in | `sbx --cloud secret set openai|anthropic --oauth` once; Claude Code and Codex both answered on the user's own plans. |
| Instructions | The cloud kits don't write `~/.claude/CLAUDE.md` / `~/.codex/AGENTS.md`; hex's page is simply added. |
| Machine-readable | `inspect --format json` (state, expiry), `ttl --json`. |

**Shape**

- **One cloud sandbox per session**, named as locally. Created at the
  first launch with `--ttl 2h --on-timeout stop` (never deleted by
  timeout: its commits and transcripts may not be out yet) and the
  small shape.
- **Same path as on this machine.** The repo is cloned at the session's
  folder path inside (`sudo mkdir -p`, owned by the agent), so Claude's
  project key, Codex's cwd matching and anything the agent says about
  paths line up with the host.
- **Code in: a git bundle.** At each launch hex bundles the session's
  branch here, copies it in, and inside either clones it (first launch)
  or fast-forwards to it (the branch moved on here meanwhile; if it
  can't, it says so and leaves the clone). No git credentials go to the
  cloud, so any host (GitHub, Azure) works. Uncommitted changes here
  don't go: a cloud session starts from the branch's last commit (the
  cast dialog says so).
- **Git identity inside**: `user.name`/`user.email` copied from the repo's
  effective config here (not secrets). Nothing else from the config:
  hex-git's hooks and checks don't run in the cloud.
- **Commits out: bundles, then the host's push.** While the session
  runs, hexd asks the sandbox for its branch tip every 10 s (`exec git
  rev-parse`). When it moves, hex bundles the new commits inside
  (`<branch> ^<tip here>`), copies the bundle out, fetches it into
  `refs/hex/cloud/<session>`, and fast-forwards the worktree's branch
  with `git merge --ff-only` in the worktree, hooks off
  (`-c core.hooksPath=/dev/null`). A bundle is data: fetching it runs
  nothing from the sandbox. Then the local sandbox path takes over: hex
  pushes from here where the repo pushes after a commit. If the
  worktree here has uncommitted changes or has moved on, the commits
  stay in `refs/hex/cloud/<session>` and the session shows a notice.
- **Transcripts.** The adapter's guest folders (as locally) are copied
  in before each launch from the session's folder here, and copied out
  every 30 s while it runs and once more before stop or removal. Read
  as untrusted, as locally.
- **Lifecycle.** Session ends: final sync (commits, transcripts), then
  `stop`. Removed: final sync, `rm`. hexd extends the TTL while the
  session runs (`ttl +1h` when under 20 min are left); at the 24 h cap
  the sandbox stops and the session says why. After a restart, hex
  resumes it (exec resumes a stopped sandbox) or reconciles: records
  whose session is gone are synced once and removed.
- **Endpoints.** The key as a cloud custom secret
  (`--name hex-key-<name> --host H --env E --sandbox N`), set before
  create; hosts must be exact DNS names. A localhost endpoint can't be
  reached from the cloud: refused at cast time.
- **Network.** `--allow-network` for the endpoint host at create. No
  approval cards (the cloud has no queue); the account's policy rules.
- **Starting it.** `hexd sandbox-run` with a cloud plan: create or
  resume, copy in bundle and transcripts, write the instructions, then
  `sbx --cloud exec -it -w <path> ... sh -c <launcher>`.
- **UI.** Runtime choice **Docker cloud**, offered when `sbx --cloud ls`
  works: "Its own VM in Docker's cloud; starts from the branch's last
  commit; billed per second while running". The pane tag says **cloud**;
  "Shell in the sandbox" works the same.
- **Cost.** Billed per second while running, stopped when the session
  ends, small shape by default. hex never creates a cloud sandbox
  without the user choosing the cloud runtime.

`Runtime` gains `Cloud`.

**After the second opinion (Codex), 2026-12-01**

Changed before building:

- **No automatic merge here.** Cloud commits are fetched into
  `refs/hex/cloud/<session>` only; nothing from the cloud is checked out
  in the developer's worktree (a checkout can run filters that cloud
  files select). Where the repo pushes after a commit, hex pushes that
  exact commit (`<sha>:refs/heads/<branch>`, no force, hooks off) from
  here; pushing writes nothing to the checkout. "Bring the cloud's
  commits here" on the pane fast-forwards the worktree when the
  developer asks.
- **Bundles are untrusted input.** Copied to hex's staging folder,
  fetched with `fetch.fsckObjects` and hooks off into the session's ref
  only, and accepted only if the ref is the commit the sandbox reported.
  The export base is the last commit hex imported (kept in the record),
  not the host branch; if that isn't an ancestor inside (a rewrite), the
  whole branch is bundled and the old ref kept as
  `refs/hex/cloud/<session>-<time>`.
- **Transcripts are checked before they land.** Copied out into a staging
  folder; only plain files under the expected folders (no links, no
  `..`, size-capped) move into place, each by rename. Seeded into a
  sandbox only when it's new, never over newer history on resume.
- **Lifecycle is durable.** The record (name, session, kit, cloud, last
  import, whether hex synced it at stop) stays until `rm` and the
  secret's removal are confirmed; a failed removal is retried at the
  next start. A sandbox is synced before hex stops or removes it; one
  that stopped by itself (the 24 h cap) is resumed briefly to sync before
  removal. Syncs are bounded in time.
- **Polling every 30 s** while the session runs (tip, transcripts, TTL).
- **Cloud secrets** are scoped to the sandbox, set before create, and
  removed explicitly (they outlive the sandbox otherwise: checked).
- **The cast dialog says what leaves this machine** every time the cloud
  is picked: the branch's history and the session's transcripts go to
  Docker's cloud, billed per second while running.

## Steps

1. **Protocol and spells.**
   - `Runtime` on `SpawnRequest` (`Host` default);
   - spell `runtime` and `sandbox_kit`;
   - runtime and storage in `Saved`.
2. **`sandbox.rs` in hexd.**
   - find `sbx`;
   - records written before create;
   - serialized create/start/stop/remove;
   - reconcile on start;
   - the shares, git configuration covers and refused folders.
3. **Launch.** Guest launch spec, environment allow-list, the launcher,
   first size, stop by `sbx stop`.
4. **Transcripts.**
   - the adapter folders;
   - location-aware lookups;
   - confined, capped reads.
5. **Git.** Host-side push after commit for sandboxed worktrees,
   `HEX_SANDBOX` in hex-git's push step, checks through `sbx exec`.
6. **Endpoints.** Secrets, the localhost rewrite with approval, network
   rules.
7. **Network approvals as cards.**
8. **UI.** Cast dialog, badge, menus, Settings → Sandboxes.
9. **Tests.**
   - With a fake `sbx` on PATH that records argv: shares, environment
     allow-list, lifecycle and reconcile.
   - Unit tests for confined transcript reads (symlink, FIFO, oversize).
   - Live opt-in tests (`--ignored`) against real `sbx`:
     - a worktree commit pushed by the host;
     - `.git/config` can't be written from inside;
     - the transcript on the host;
     - stop leaves nothing running;
     - resume after `sbx rm`.

Later: the broker for hex's tools, then teams and plan/build in
sandboxes; macOS and Windows; cloud.

## After the second opinion (Codex)

What changed from the first draft:

- **Per session, not per worktree.** This gives private transcripts,
  grants for one session, reliable stops and simpler lifecycle.
- **git's configuration is covered**, and publishing doesn't run the
  checkout's code on the host. A writable `.git` let the guest run code on
  the host through config or hooks, and host-side checks ran guest-edited
  commands.
- **No hex tools at first.** The existing MCP scopes aren't safe to
  expose.
- **Environment from an allow-list.** `Spell::command` puts real keys and
  git profile variables in the environment. The URL is rewritten before
  wiring.
- **Explicit shares**, with no default to the home folder.
- **Transcripts read as untrusted.**
- **Ownership recorded before side effects**, serialized operations,
  reconcile on start. Removing a work no longer implies removing
  sandboxes: sessions own them.
- **No `.env` covering.** It was creation-time only, so it gave false
  assurance. A secret in a writable share is visible to the agent.
- **Linux first.**

## As built (2026-11-30)

Built: steps 1–7 and the cast dialog's choice and the pane's tag from
step 8. Tested by an end-to-end test with a stand-in `sbx` (shares, the
guest environment, the key, host push, network cards, stop and remove,
teams refused) and two opt-in live tests against real `sbx`
(`HEX_LIVE_SBX=1 cargo test -p hexd --test e2e -- --ignored live_sandbox`):
a commit in a worktree with git's config unwritable, and Claude Code
starting from its kit.

Differences from the design, found while building:

- **The launcher is a shell line, not a binary.** `sh -c` inside unsets
  what the kit set that the tool mustn't use, sets the terminal's size
  (`stty`) and execs the agent. hexd's side runs as `hexd sandbox-run`
  in the session's terminal, so creating the sandbox shows there.
- **Keys.** Real `sbx` doesn't put the placeholder into a sandbox that
  already exists, and keeps one secret per variable. hex picks the
  placeholder (`hex-key-<name>`), passes it with `-e`, and replaces its
  secret on each launch. sbx only swaps keys on requests through its
  proxy (tested: HTTPS to a public host is swapped, plain HTTP to
  `host.docker.internal` isn't), so an endpoint on this machine gets no
  key in a sandbox.
- **localhost rules** are added without asking: the endpoint is the
  spell's own, which the user set up.
- **Pushing after a commit** happens where hex's git workflow is on for
  the repo, or where the repo's own post-commit hook pushes after each
  commit (a template auto-push, which doesn't run inside). Either way
  it's hex-git's push step, run from the host without the repo's hooks.
- **Publishing** from inside a sandbox (`hex-git pr`) says to publish
  from the host. Host-side publishing of a sandbox's branch skips the
  checks that would run the checkout's own code and the repo's hooks, and
  says so (see Git above); running them through `sbx exec` is left for
  later.
- **The pane menu** has "Shell in the sandbox" (a session of its own
  running `sbx exec … bash`). Stop and remove are the session's own Kill
  and Remove, so they aren't repeated.
- **Not built:** Settings → Sandboxes. sbx reports no size per sandbox,
  and hex already removes a sandbox with its session and tidies up after
  a restart, so a list adds little for now.
- **The kits' instructions.** Docker's Claude and Codex kits write ~20 KB
  to `~/.claude/CLAUDE.md` / `~/.codex/AGENTS.md`, read every turn, and
  it tells the agent to push and open PRs from inside. A read-only share
  over the file stops the kit starting (it writes the file at creation),
  so `hexd sandbox-run` writes hex's short page there after start, each
  launch (the kit doesn't write it again). The adapter names the file
  (`guest_instructions`); `sandbox.md` in hex's config folder is added
  after hex's text (since 2026-12-04; it used to replace it).
- **Sign-in.** sbx keeps Claude's OAuth globally after one `/login`
  inside a sandbox (checked: a fresh sandbox answered without asking).
  Codex's own `/login` stays in that sandbox; `sbx secret set openai
  --oauth` makes it global.
- **Transcript reads** check for links on each path part before reading;
  a link swapped in between the check and the read isn't caught. Codex's
  folder walk no longer follows links anywhere.

## As built, cloud (2026-12-01)

Built as designed after the second opinion: `crates/hexd/src/cloud.rs`,
`Runtime::Cloud`, the cast dialog's **Docker cloud**, the pane's **cloud**
tag and "Bring the cloud's commits here". Live tests against the real
cloud (`HEX_LIVE_SBX=1 cargo test -p hexd --test e2e -- --ignored
live_cloud`): a commit made there comes back into
`refs/hex/cloud/<session>` (the worktree untouched), is pushed as that
exact commit, and is brought here on request, with the sandbox and its
record removed; Claude Code answers there and its transcript comes back.
Each costs under a minute of the small shape.

Found while building:

- **Removal right after a stop is refused** ("hibernating; retry after
  the workflow settles"): `remove` retries for up to 3 minutes, then
  leaves the record for the next start.
- **Trust.** Claude Code stopped at "do you trust this folder?" in the
  cloud (the folder is hex's, not the kit's). `hexd sandbox-run` now
  marks the session's folder trusted in the tool's own file inside
  (`guest_trust`: `~/.claude.json`, `~/.codex/config.toml`; copied out,
  changed by the adapter's code, copied back), locally too.
- **Secrets** scoped to a cloud sandbox outlive it; hex removes them with
  it. A cloud custom secret set before create gets its placeholder from
  sbx (no `-e` needed, unlike local).
- **`cp` of a folder skips symlinks** (checked), and hex checks what
  arrives anyway.
- **No hooks or checks inside**: the clone has none of the repo's config
  beyond the identity.
- **Size** (added after): the cast dialog's pick, else the spell's
  `cloud_size`, else settings' `[sandbox] cloud_size`, else small;
  passed as `--cpus`/`--memory` and kept in the record, so a session
  coming back to a new sandbox keeps its size. Checked live (micro: 1
  vCPU, 2 GiB).
- **TTL 30 minutes**, extended by 30 while hexd runs (when under 15 are
  left), so a sandbox whose hexd went away (quit, crash, reboot) stops
  within half an hour rather than two hours. A hexd restart resumes it
  at once, so hex doesn't stop cloud sandboxes on `Shutdown`.
- **Paused when idle** (added after). A cloud session that has waited on
  you (idle, or at a question) for `[sandbox] cloud_idle_minutes` (5 by
  default; 0 never) is synced one last time and its sandbox stopped, so
  it isn't billed. hexd leaves a `paused` file (holding the
  conversation's id) in the session's folder before stopping it; `hexd
  sandbox-run`, which now runs `sbx exec` as a child in the cloud rather
  than becoming it, sees the file when the exec ends, prints "Press any
  key to carry on" and waits. The key starts the sandbox again (`exec`
  resumes a stopped one) and runs the agent with its resume arguments
  (the plan's `resume_args`, with the conversation's id put in), at the
  terminal's size now. A tool hex can't resume starts again, without its
  first prompt. "Quiet" counts from the latest of the state change, the
  last hook activity, the transcript's last request and the last key
  typed (for a session with no state, its last output); a working
  session is never paused. The 30 s sync loop checks, so a pause lands
  within half a minute of the limit, and syncing skips a paused session
  (a sync would start it again). The pane's tag reads "cloud · paused".
  - **Cache.** Pausing doesn't cool the prompt cache, which the provider
    keeps, not the sandbox; the session carries on with the same
    conversation, so a pause inside the cache's life still reads from
    it. hex doesn't shorten the cache to match (Claude on a subscription
    asks for an hour): a longer cache only saves tokens on a resume.
  - **hex counts on files, not processes, surviving a stop**: the agent
    is started again, and anything it left running in the background
    (a dev server) has to be started again too.
- **Sandboxes list** (added after; `Ctrl+Shift+D`). hexd runs `sbx ls
  --json` here and in the cloud and joins hex's records (its session,
  whether that session is running or paused). Refreshed every 5 s while
  open. A sandbox a running session uses can't be stopped or removed
  from the list (it ends with its session); for the rest, Stop and
  Remove go through hex's own `stop`/`remove` when hex made it (synced
  first, key and records removed too), else plain `sbx stop`/`rm`.
- **Not paused while busy inside** (added after). Before pausing, hex
  reads `/proc/loadavg` inside: a one-minute load of 0.5 or more (a test
  run or build the agent left going, or one started in the sandbox's
  shell) holds the pause off. An agent waiting at its prompt sits near
  0. Just after a sandbox starts, the load can stay up for a minute or
  two, which only delays the first pause. **Keep awake while idle** on
  the pane's menu turns pausing off for that session (tag "cloud ·
  awake"; kept across hexd restarts); billed all the while it runs.

## Teams in local sandboxes (2026-12-01)

A team session (lead plus members) can run in a local sandbox. Members
run inside the lead's tool, from agent files hex writes into the
project, so they're in the sandbox already; what the lead needs is hex's
team tools (`save_plan`, `finish_build`, `second_opinion`).

**How they're reached.** sbx has an MCP gateway: `sbx mcp add NAME
--command …` registers a stdio server that sbx runs *on the host*, and
a sandbox created with `--static-mcp NAME` reaches it inside at
`http://mcp-gateway.docker.internal/mcp`. hex registers one server per
team session, `<sandbox>-tools`, running `hexd mcp --team --gateway
--session <id> --socket <hexd's socket>`. The session id is in the
command hex registered, so nothing inside chooses who it speaks for;
hexd checks what that session may call, as on the host. The tool's own
"hex" MCP entry points at the gateway over HTTP (Claude:
`{"type":"http",…}`; Codex: `mcp_servers.hex.url` and `http_headers`),
keeping its name, its approvals and Codex's 20-minute timeout. Removed
with the sandbox; re-registered and reloaded (`sbx mcp load`) when a
session comes back, since hex's program may have changed.

**Probed (sbx v0.54.1, local):**

| | |
|---|---|
| Kit wiring | The kit adds one HTTP MCP entry, `mcp-gateway`, and sets `MCP_GATEWAY_URL`. Tools keep their own names through it. |
| Host server | Started by sbx with the registered command and arguments (no environment from hex), kept running across sandbox stops, not restarted if it dies (`sbx mcp load` restarts it). |
| Time limit | The gateway gives up on a call after 40 to 48 s (an empty reply, then the gateway session is gone). Progress or log notifications don't extend it. |
| Dynamic sandboxes | A sandbox created **without** `--static-mcp` gets `mcp-find`/`mcp-add` tools: its agent can load *any* registered server by name, including another session's. |
| Static sandboxes | With `--static-mcp`, those tools don't exist; `mcp-exec` reaches only the sandbox's own servers. |

**So:**

- **Every sandbox hex makes has a fixed MCP set**: its own tools server
  for a team, `--static-mcp none` otherwise. (So MCP servers registered
  with sbx by hand aren't in hex's sandboxes.)
- **Long calls hand back a ticket.** Behind the gateway (`--gateway`),
  a call still running after 30 s answers "still running, call hex's
  `wait` tool with ticket N"; `wait` waits up to 30 s each time. The
  bridge keeps pending calls in memory (it lives as long as the
  registration). `second_opinion` takes minutes, so it needs this.
- **What's left open:** a sandbox made *outside* hex without a fixed set
  could load a running team session's server by name and call its team
  tools as that session (save a plan in its folder, report a build
  finished, ask for a second opinion). Only while that session runs, and
  only those tools. Closing it needs something only the real session's
  agent knows, which the gateway doesn't carry (it ends the HTTP
  request; the stdio server sees no headers).
- **Builders and checkers follow** (added after). Building from a plan
  starts the builder where its planner ran, so a plan made in a sandbox
  is built in one (a sandbox of its own, on the same folder). The second
  opinion runs where the planner is, and the verifier where the builder
  is, so a sandboxed build's tests run in a sandbox; a checker gets its
  own tools server (`hexd mcp --review --gateway`, `save_review` only).
  From a cloud session they'd run here (checkers can't reach hex's tools
  from the cloud yet; a cloud session can't be a team anyway).
- **Not yet:** teams in Docker's cloud (whether the cloud gateway can
  reach a server on this machine is untested). The assistant's own
  `start_session` still starts sessions on this machine.

**Checked:** e2e with the stand-in sbx (registration with the session's
id, `--static-mcp`, Claude's HTTP entry, removal; the cloud refused),
unit tests for tickets, and live
(`live_sandbox_team_reaches_hex_tools_through_the_gateway`): Claude's
kit, the gateway lists hex's tools and `wait`, `save_plan` from inside
writes PLAN.md here, `mcp-add` is absent, the server goes with the
session. No model tokens.
