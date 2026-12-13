# Instructions for agents working on hex

hex is a cross-platform terminal for running many AI agent sessions at once.
Read [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) for the design before
making structural changes; the other files in `docs/` cover one area each
(GIT, SANDBOX, KITS, ROUTING, ORCHESTRATION, ADAPTERS, CHAT, UI).

## Layout

| Path | What |
|---|---|
| `crates/hex-protocol` | Wire protocol shared by everything (MessagePack over a local socket) |
| `crates/hexd` | The daemon: owns PTYs, scrollback, sessions and agent state |
| `crates/hex-hook` | Tiny bridge that forwards agent hook payloads to `hexd` |
| `app/` | Tauri 2 + TypeScript + xterm.js desktop client |

## Build and test

You need Rust (stable) and Node 22+, plus
[Tauri's system dependencies](https://v2.tauri.app/start/prerequisites/).

```sh
cd app && npm install
npm run tauri dev        # builds hexd + hex-hook, starts the GUI (which starts hexd)
npm test                 # frontend unit tests (layout logic)
cargo test --workspace   # from the repo root
```

### Before you commit or push

```sh
scripts/check.sh          # everything CI runs, in CI's order
scripts/check.sh rust     # formatting, clippy (-D warnings), Rust tests
scripts/check.sh web      # frontend typecheck, build, tests (needs `npm ci` in app/)
```

A change that passes this passes CI. Don't push on a red run, and don't skip
the checks with `--no-verify`, `-c core.hooksPath=` or `HUSKY=0`. Where hex's
git workflow is on, hex runs `cargo fmt --check` at commit and clippy at push
itself, and CI is the check that can't be bypassed.

`app/src-tauri` is outside the Cargo workspace, so the script doesn't cover it;
build it with `cargo check` in `app/src-tauri` (its GTK/WebKit libraries are in
the distrobox or sandbox kit, not on an immutable host).

hex's own sandbox kit is `.hex/sandbox/` (Rust, Node 22 and Tauri's Linux
libraries, built into the kit image once and reused, so a new sandbox starts
in seconds), so an agent in a hex sandbox can build and test everything, the
Tauri crate included. The versions are pinned in `hex-dev.dockerfile` and
bumped by Dependabot (keep `provides` in `hex-dev.yaml` in step). Point
`CARGO_TARGET_DIR` outside the repo, and run `npm ci` in `app/` before the web
checks. It can't run the GUI.

CI also builds and tests on macOS and Windows, so don't assume Linux-only
paths, separators or shells.

### Immutable distros (Bazzite, Silverblue, ...)

Build inside a distrobox:

```sh
distrobox create -n hex-dev -i registry.fedoraproject.org/fedora-toolbox:45
distrobox enter hex-dev
sudo dnf install webkit2gtk4.1-devel gtk3-devel libsoup3-devel \
  javascriptcoregtk4.1-devel openssl-devel librsvg2-devel \
  libappindicator-gtk3-devel libxdo-devel gcc gcc-c++ nodejs npm
curl -sSf https://sh.rustup.rs | sh
```

Run `hexd` on the *host* so sessions get your real environment (Homebrew,
host tools, podman) rather than the container's. The binary only links
libc, and the socket lives in `$XDG_RUNTIME_DIR`, which distrobox shares:

```sh
# on the host, from the repo root, after a build
setsid -f target/debug/hexd >> ~/.local/share/hex/hexd.log 2>&1 < /dev/null
# in the distrobox: never let the GUI start a (container) hexd itself
HEX_SPAWN_DAEMON=0 npm run tauri dev
```

## How the pieces behave while developing

- The GUI starts `hexd` if it isn't running, and reconnects (restarting it
  if needed) when the daemon goes away, e.g. after you rebuild and restart
  it. Closing the GUI leaves `hexd` and its sessions running.
- At startup `hexd` imports the login shell's environment (`$SHELL -l -i`);
  `HEX_LOGIN_ENV=0` turns that off.
- Daemon logs go to `~/.local/share/hex/hexd.log` (platform equivalent
  elsewhere); `RUST_LOG=hexd=debug` raises verbosity.
- `HEX_STATE_DIR` overrides the folder where hexd keeps its state
  (`workspace.json`, `sessions.json`, ledgers).

## Installers and releases

`cd app && npm run bundle` builds `hexd`, `hex-hook` and `hex-git` in
release mode, bundles them inside the app, and writes installers for the
current platform to `target/release/bundle/`.

Releases are cut by release-please. Don't bump versions by hand: a standing
"release PR" (`chore(main): release X.Y.Z`) bumps the version in `Cargo.toml`
(and `Cargo.lock`) and `app/package.json` (and its lockfile), and writes
`CHANGELOG.md`, from the Conventional Commits on `main`. Merging it is the
release: `release.yml` builds and publishes it. The full flow, what is
protected where, and what to do when a step fails are in
[docs/RELEASING.md](docs/RELEASING.md).

- Only `feat`, `fix` and `deps` commits make a release; `chore`, `ci`,
  `docs` and the rest don't, so pick the type for what the change does for
  users. Before 1.0 a `feat` or `fix` bumps the patch.
- The version lives in `Cargo.toml` and `app/package.json`, which must stay
  equal (`tauri.conf.json` reads its version from `package.json`). The
  `# x-release-please-version` comment on the `Cargo.toml` version line is
  how release-please finds it: keep it.
- `release.yml` builds Linux (AppImage, deb, rpm) and Windows (msi, exe)
  without secrets; a separate `sign` job, the only one with the updater key,
  signs and drafts the release; `publish` checks the update manifest before
  it goes live. `release-macos.yml` then adds the macOS (Apple silicon)
  installer, retrying every six hours if GitHub had no Mac free.
- PRs that touch versions, lockfiles, `app/src-tauri/` or the release
  workflows also run `release-rehearsal.yml`, which does the build, sign and
  manifest steps with a throwaway key.
- The Homebrew tap (Garemat/homebrew-tap) follows each release within the
  hour; winget is updated by CI too.
- The installers aren't OS code-signed yet (no Authenticode or notarization);
  the update files are signed with the updater key.

## Picking up issues

Bugs and improvements are tracked as GitHub issues (templates in
`.github/ISSUE_TEMPLATE`). Issues labelled `agent-ready` have a clear scope
and checkable "what done looks like"; start there. One issue, one branch, one
PR, with `Fixes #N` in the PR body.

- An issue whose criteria say a design is "agreed before code" is a design
  task: open a docs-only PR that answers its questions, then stop. Don't
  start the code until a person has agreed the design.
- If something is unclear, too big for one PR, or needs a check you can't do
  (the GUI, a real AI tool, a Windows or macOS machine, a secret), comment on
  the issue with the exact question and stop. Don't guess and don't skip the
  check silently.
- Before `scripts/check.sh web`, run `npm ci` in `app/`. The Tauri crate
  needs the `hex-dev` distrobox (see "Immutable distros"); if it isn't there,
  say so in the PR instead of leaving the UI unchecked.
- Never merge a release PR. Security problems are reported privately
  (SECURITY.md), not as issues.

## Conventions

- Commits follow [Conventional Commits](https://www.conventionalcommits.org/)
  (`feat`, `fix`, `docs`, `chore`, `refactor`, `perf`, `test`, `ci`,
  `build`, `style`). `feat` and `fix` drive version bumps, so use them
  accurately. Subject under 72 characters, imperative mood.
- Branch names mirror the type: `feat/<name>`, `fix/<name>`, `docs/<name>`.
- Never commit to `main`; work on a branch (a git worktree beside the main
  clone is preferred) and open a PR.
- Keep the README for users. Design and mechanism go in `docs/`; this file
  is for how to work on the code.
- Don't print or log secrets (endpoint keys, tokens). Keys come from the
  keychain, `key_env` or `key_cmd` and are never written to files or errors.
