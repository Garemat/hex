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

Run both test suites before committing. CI also builds and tests on macOS
and Windows, so don't assume Linux-only paths, separators or shells.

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

A merge into `main` that raises the version releases it. The version lives
in `Cargo.toml`, `app/package.json` and `tauri.conf.json`, and **all three
must stay equal**. Merges that leave the version alone release nothing.

- `.github/workflows/release.yml` builds Linux (AppImage, deb, rpm) and
  Windows (msi, exe), tags the merge `v<version>`, and publishes the
  release once both have built.
- `release-macos.yml` then adds the macOS (Apple silicon) installer,
  retrying every six hours if GitHub had no Mac free.
- The Homebrew tap (Garemat/homebrew-tap) follows each release within the
  hour; winget is updated by CI too.
- Builds aren't code-signed yet.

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
