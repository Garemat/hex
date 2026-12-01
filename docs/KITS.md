# Dev tools in sandboxes (kits): handover brief

Status: **to plan**. Written 2026-12-01 at the end of the Claude session
that built Docker sandboxes (local and cloud), idle pause, the sandboxes
panel and teams in local sandboxes. Read `docs/SANDBOX.md` first: it
records the design, both reviews, what was probed and what was built.

## The problem

A sandboxed session starts from the agent kit's image (Docker's
`claude`, `codex` or `shell` kit). A project that needs npm, a Rust
toolchain, Python packages or a database client makes the agent install
them every time, which wastes tokens and sandbox time (billed, in the
cloud). We want a project to say once what its sandbox needs, built
once and cached.

**Wider context:** there's a proposal to replace devboxes with Docker
cloud sandboxes. So this should also cover an org-wide base everyone
shares (the old devbox image), with each project adding its own on top.

## What sbx offers (probed on sbx v0.54.1, 2026-12-01)

- **Kits** (experimental), described at docs.docker.com/ai/sandboxes/customize/.
  - A kit is a YAML descriptor plus files, published as an OCI image.
  - A *workload* kit is the agent. A *mixin* adds tools to it:
    `sbx create claude --kit ./my-mixin/` takes a directory, ZIP, git
    URL or OCI reference, can be given several times, and works with
    `--cloud` too.
  - What a kit can declare:
    - Dockerfile `RUN`/`COPY` at build time, reused by every sandbox;
    - lifecycle `install` hooks, run once at creation, before the agent;
    - `startup` hooks, run at every start;
    - a network allow-list (`com.docker.sandbox/network-policy@1`);
    - env, files and agent instructions.
  - Kit args: `--kit-arg name=value`.
  - Signing: `sbx kit sign/verify`. Publishing: `sbx kit pack/push`.
  - The spec and examples are at github.com/docker/sandbox-kit-spec.
  - Cloud sandboxes refuse kits that need the `long-running@1`
    capability.
- **Kit sets**: combine kits into one publishable kit pinned by digest.
  This is the natural shape for an org-wide "devbox" base.
- **Templates**:
  - `sbx template save SANDBOX TAG` snapshots a configured sandbox.
    Locally it goes to the local image store; in the cloud it's
    multi-GB and takes minutes. In the cloud, `--capture-mode all`
    resumes in under a second.
  - Use one with `sbx create -t TAG`. A cloud template must exist in
    the cloud registry; `--image-ref` takes any OCI image for a cloud
    create (and needs `--cpus`/`--memory`).
  - They're fast to start but opaque, and they drift.
- **`sbxenv.yaml`** (`sbx env`, experimental): a declarative sandbox
  per project (agent, kits, mounts, env, secrets).
  - Lifecycle commands run *on the host*.
  - The cloud supports a subset: no host mounts and no MCP definitions.
- **Volumes** (cloud only, experimental): persistent storage across
  runs, snapshotted when a sandbox exits; the last one to exit wins.
  Good for npm, cargo and pip caches.
- **No devcontainer support** in sbx: it doesn't read
  `devcontainer.json`.

## Recommendation from the session (to be tested by the plan)

1. **Per project:** a kit mixin committed in the repo. hex passes
   `--kit <path>` when it creates the sandbox, locally and in the cloud.
   - It stays agent-agnostic: the mixin goes on top of whichever agent
     kit the spell uses.
   - It's built once and cached.
2. **Org-wide:** a signed kit set in a registry, named once in Settings
   (and overridable per project). hex verifies the signature before use.
3. **From devcontainers:** an optional one-off "make a kit from
   `devcontainer.json`" for the common subset: the base image, features
   such as node or python, `postCreateCommand` as an install hook. Not a
   live dependency on the devcontainer CLI.
4. **Caches:** in the cloud, an sbx volume per project for package
   caches.
5. **Templates** stay out of the first cut: they're fast but opaque.
   They could later be a "warm start" option.

## Open questions for the plan

- **Where the project's kit lives:** a hex path (`.hex/sandbox/`) or
  sbx's own `sbxenv.yaml`, so the same file also works with plain
  `sbx`? `sbxenv.yaml` runs lifecycle commands on the host, which
  conflicts with hex's model where repo-controlled code doesn't run on
  the host (see the Codex review in SANDBOX.md). If it's used, hex must
  refuse or ignore host commands.
- **Trust:** a kit in the repo is repo-controlled code. It runs inside
  the sandbox, which is fine, but its *network policy* widens what the
  sandbox may reach. Should hex show a kit's network rules and ask the
  first time, like the network approval cards?
- **Changes:** when the kit changes, a resumed session's sandbox is
  stale. Rebuild it on the next start (the session gets a fresh sandbox,
  keeping its transcripts)?
- **Size and build time:** where the first build's output shows (the
  session's terminal, as with sandbox creation now?), and whether it can
  be built ahead of time.
- **The devbox replacement:**
  - what the org kit set needs (identity, private registries, internal
    network access);
  - how private registry credentials reach sbx without hex storing keys;
  - the 24 h maximum lifetime of a cloud sandbox: devboxes are
    long-lived, cloud sandboxes aren't.

## Constraints (from the user; keep them)

- **Vendor- and agent-agnostic.** No agent hooks. API keys are never
  stored in hexd. Don't read Claude.ai OAuth tokens.
- **Token efficiency** is the main aim.
- **Approvals always ask.** hex is not a code editor.
- **Git:**
  - commit per feature, in conventional commits;
  - the post-commit hook pushes, so never run `git push`;
  - merge only when the user says so and CI is green;
  - the user's pre-commit template blocks main/master, so tests use
    other branches and `-c core.hooksPath=/dev/null`;
  - don't touch `~/.gitconfig`, `~/.git-templates`, GCM or CLI logins.
- **Cloud costs money:** ask before creating billed resources and always
  remove cloud test sandboxes. Build and test against **local**
  sandboxes first.
- **Cleanup:** don't prompt for rm actions. List cleanup in
  `~/hex/CLEANUP-2026-11-29.md`.
- **Don't develop against local Ollama** (too slow).

## Where things are

- **Code:**
  - `crates/hexd/src/sandbox.rs`: plans, `prepare`, `ready_here`
    (create, which is where `--kit` goes), records, removal, list, MCP
    registration.
  - `crates/hexd/src/cloud.rs`: cloud create, seed, sync, pause, TTL.
  - `crates/hexd/src/session.rs`: how a session is spawned in a sandbox.
- **Settings:**
  - `[sandbox]` in `settings.toml`, read with `approvals::setting_*`;
  - the app side is in `app/src-tauri/src/config.rs`, `app/src/config.ts`
    and `app/src/settings.ts`, under Agents → Docker cloud.
- **Tests:** `crates/hexd/tests/e2e.rs`.
  - A stand-in `sbx` script logs every call to `bin/sbx-calls`.
  - Live tests are `#[ignore]` and run with `HEX_LIVE_SBX=1`:
    `live_sandbox_*` (local, free) and `live_cloud_*` (billed; ask
    first).
- **State:** v0.2 is on branch `release/v0.2` (draft PR #20). Merging
  waits on GitHub Actions minutes (billing) and the user's go-ahead;
  bump the version to 0.2.0 before tagging.
