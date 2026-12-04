# Dev tools in sandboxes (kits): handover brief

Status: **Phases 1 and 2 built** (local project kits and the signed org kit, 2026-12-03); Phase 3 (cloud) planned in PLAN.md. Written 2026-12-01 at the end of the Claude session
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

## Phase 1, as built (2026-12-03)

**Layout.** One sbx v3 kit mixin in `.hex/sandbox/` at the top of the
worktree:
- a single `<name>.yaml` descriptor at the top of that folder;
- a `<name>.dockerfile` beside it, or an inline `build:` block, or a
  `dockerfile:` path inside the folder;
- any files the recipe copies.

A starter is in `docs/examples/sandbox-kit/`: it installs a pinned
`just`, lets sandboxes reach `github.com:443`, and gives the agent one
line about `just --list`. The same folder works with plain sbx:
`sbx create claude --kit ./.hex/sandbox/ .`

**What hex accepts.** Before anything runs, hex stages a copy of the
folder:
- plain files only (a link or special file is refused);
- at most 64 files and 8 MB.

It hashes the copy (paths, contents, the executable bit) and reads the
descriptor:
- `schemaVersion: "3"` and `kind: mixin`;
- only the fields `displayName`, `description`, `sourceUrl`,
  `licenses`, `version`, `args`, `provides`, `requires`,
  `capabilities`, `dockerfile` and `build`;
- only these capabilities:
  - `network-policy@1` with exact `runtime.allow` `host:port` rules (no
    wildcards);
  - `agent-context@1`/`@2` with a body only (no destination of its own).

Anything else (credentials, mounts, MCP, a kit set; lifecycle commands
until 2026-12-04, see below) is refused with a message saying what isn't supported. `${{ kit.args.X }}`
in `provides` and guidance takes the argument's default; hex passes no
`--kit-arg`.

**Approval.** Before a local sandboxed session starts, hex shows a card:
- what the kit installs (`provides`);
- the hosts sandboxes may reach because of it;
- that sbx can't restrict network access while it builds;
- the kit's guidance for the agent;
- the files' hash.

"Build and use it" records the hash for that project
(`<state>/kits.json`); the same files aren't asked about again, and any
change is. "Don't use it" means no session. Sessions hex starts itself
(a builder, a checker) don't ask: an unapproved kit stops them with an
error, for a new sandbox only.

**Building.** `sbx create … --kit <hex's staged copy>` with
`SBX_KIT_BUILDER=sandbox`, so a repo's recipe is always built in sbx's
builder sandbox, never with Docker on this machine. Probed on sbx
v0.54.1:
- the builder has none of this machine's folders;
- its network policy allows all hosts, which hex can't narrow because
  it's shared;
- its output shows in the session's terminal;
- sbx caches builds by content (`sbx-kit-src:<name>-<hash>`).

Timings: the first build was about 1.5 minutes, including a 230 MB
builder image download; the starter's build was 10 s; a warm Claude
sandbox with the kit took 9 s.

**Resume.** The sandbox's record keeps the kit it was made with. Coming
back to it with the kit changed, added or removed prints a note in the
terminal ("start a new session to use the kit as it is now"); the
sandbox keeps its tools. If the sandbox is gone, a new one is made with
the kit as it is now.

**Telling the agent.** hex's short instructions inside get a "This
project's tools" section: what the kit installed ("already installed;
use them, don't install them again") and its guidance (up to 2,000
characters). Kits deliver their own guidance to the same file
(`~/.claude/CLAUDE.md`, Codex's `AGENTS.md`), which hex replaces, so
hex carries it. It's taken from the record, so a resumed agent sees what
its sandbox has.

**Cloud:** not yet (Phase 3). A cloud session in a project with a kit
says so in the terminal and starts without it.

**Tests:**
- unit (`kit::tests`): staging, hashing, refusals, links, argument
  defaults;
- e2e with the stand-in sbx (`a_project_kit_is_approved_then_used`):
  the card, `--kit` and `SBX_KIT_BUILDER=sandbox`, no second card for
  the same files, a card again after a change, refusal;
- live and free (`live_sandbox_project_kit_tools_are_ready`): the
  starter, Claude's kit, `just` inside, hex's instructions listing it.

**Changed from the plan:**
- hex reads the kit's own `provides` and agent guidance instead of a
  separate `tools.toml`, so the kit stays plain sbx;
- approval is all or nothing per kit, with each host listed. Ticking
  hosts one by one would mean rewriting the kit, and a kit missing the
  hosts its tools need fails in ways that are hard to follow.

## Phase 2, as built (2026-12-03): the org's kit

**Settings** (`settings.toml`; the first three are also in Settings →
Agents → Org sandbox kit):

```toml
[sandbox.org_kit]
ref = "docker.io/acme/devbox@sha256:…"   # pinned by digest; a tag is refused
key = "~/.config/hex/acme-kit.pub"         # key-based signature, or:
# identity = "https://github.com/acme/kits/.github/workflows/publish.yml@refs/heads/main"
# issuer = "https://token.actions.githubusercontent.com"

[sandbox.org_kit.projects]
"/home/me/src/legacy" = "off"                          # no org kit here
"/home/me/src/web" = "docker.io/acme/web@sha256:…"   # another one here
```

The `projects` keys are the project's top folder (the worktree's top),
as hex shows it.

**Checks.** Whenever a new local sandbox is made, hex runs
`sbx kit verify <ref> --json` with the key (or the identity and issuer)
and refuses the session unless it reports `verified: true`. It then reads
`sbx kit inspect <ref> --json`, which gives the kind, name, network rules
and agent guidance without building anything; a kit that isn't a mixin
is refused. A reference without a digest, or with no signer configured,
is an error before anything runs.

**Approval.** One card covers both kits when either is new:
- the org kit's name and reference ("signature checked");
- the hosts it may reach;
- its guidance;
- then the project kit's lines.

Approved org references are kept in `<state>/kits.json` (`org`).
Because a reference is pinned, a new digest is a new approval.

**Layering.** `sbx create … --kit <org ref> --kit <project kit> <agent
kit>`: the org's beneath the project's. The record keeps the org kit a
sandbox was made with; resuming one whose org kit has changed prints
the same kind of note as a changed project kit. hex's instructions
inside start with the org kit's guidance, then the project's tools.

**Publishing an org kit** (for whoever owns it):
- v3 kits are built and pushed with Docker Buildx (`docker buildx build
  -f kit.yaml --output type=registry,…`);
- they're signed with `sbx kit sign --key cosign.key <ref>`, or keyless
  in CI, which is best (GitHub Actions mints the identity token);
- `sbx kit push` only takes older `spec.yaml` kits.

sbx itself only allows kits from `docker.io/` and `dhi.io/` by default:
add the org's registry with `sbx settings set kit.allowedSources …`.
Private registries use `sbx secret set --registry` (hex stores no
credentials).

**Tests:**
- unit (`the_org_kit_is_read_from_settings`): pinning, signer required,
  key or identity, per-project off or another reference;
- e2e with the stand-in sbx
  (`the_org_kit_is_checked_and_layered_beneath_the_project_kit`): the
  verify call with the key, one card for both kits, `--kit` order, no
  session when the signature check fails, opt-out.

**Checked live (2026-12-04), on this machine:**
- A real v3 kit (`docs/examples/sandbox-kit`) was built with the Buildx
  inside sbx's own kit builder, which also works when the host has no
  Docker. It was pushed to a local HTTPS registry and signed with
  `sbx kit sign --key` (that needs an unencrypted PEM key).
- Real `sbx kit verify` gave `verified: true` with the signer's key, and
  refused another key ("invalid signature"). An unsigned digest gave
  "kit is not signed".
- `live_a_signed_org_kit_is_checked` (in `kit.rs`, ignored by default)
  runs hex's `check_org` against it. The wrong key is refused at the
  signature check. The right key passes. With the test registry in
  sbx's `kit.allowedSources`, hex then reads the kit's name, network
  rules and guidance from `sbx kit inspect`, exactly what the approval
  card shows. Without it, hex stops there and passes on sbx's `sbx
  settings set` hint.

- `live_sandbox_project_kit_tools_are_ready` (e2e, ignored by default)
  takes the org kit too, via HEX_LIVE_ORG_KIT and HEX_LIVE_ORG_KIT_KEY.
  With a second signed test kit ("Acme org base", which installs
  `acme-check`) beneath the example project kit, the real local sandbox
  had both kits' tools, one approval card covered both, and the agent's
  instructions put the org's rule before the project's. It was ready
  in 30 s. sbx's daemon had to be started with SSL_CERT_FILE trusting
  the test registry. A real org registry with a public certificate
  needs none of that, only `kit.allowedSources`.

To make a signed kit for testing, with sbx and Podman only:

```sh
sbx exec -i sbx-kit-builder -- sh -c 'mkdir -p /tmp/k && cd /tmp/k && tar xf - &&
  docker buildx --builder sbx-builder build -f tools.yaml --output type=oci,dest=/tmp/kit.tar .' \
  < <(tar cf - -C docs/examples/sandbox-kit .)
sbx exec sbx-kit-builder -- base64 -w0 /tmp/kit.tar | base64 -d > kit.tar
# an HTTPS registry (registry:2 with a throwaway CA), then:
skopeo copy oci-archive:kit.tar docker://127.0.0.1:5443/acme/devbox:1
openssl ecparam -name prime256v1 -genkey -noout | openssl pkcs8 -topk8 -nocrypt -out org.key
openssl ec -in org.key -pubout -out org.pub
SSL_CERT_FILE=ca.crt sbx kit sign 127.0.0.1:5443/acme/devbox@sha256:… --key org.key
```

sbx's own kit registry (`127.0.0.1:5411`) won't do: it's plain HTTP,
which `sign` and `verify` refuse, and it only takes pushes under
`sbx-kit-src/`.

**Not yet:** org kits in Docker's cloud (Phase 3). Coming back to a
sandbox that was removed meanwhile makes a new one without the org kit,
until the next new session.

## Your own kits and lifecycle commands, as built (2026-12-04)

**Your own kits.** A developer's kits are folders on their machine,
listed in settings with the projects they're for, so one can use a Node
kit in one area and a Maven kit in another, and try a kit out before it
goes into a project or the org's kit:

```toml
[[sandbox.kits]]
path = "~/kits/node"
folders = ["~/src/web"]      # projects inside these; none: everywhere

[[sandbox.kits]]
path = "~/kits/maven"
folders = ["~/src/api", "~/src/batch"]
```

(Settings → Agents → Your sandbox kits.)
- Checked, staged and hashed like a project kit, and approved by folder
  and hash: asked the first time and whenever it changes, on the same
  card as the org's and the project's.
- Layered as `--kit <org> --kit <yours…> --kit <project> <agent>`, so
  the project's has the last word. Built in sbx's builder sandbox.
- The agent's instructions list what each installed, the org's first.
- A resumed sandbox keeps what it was made with, with a note when your
  kits for that folder have changed.
- Not in Docker's cloud yet (a note says so).

**Lifecycle commands** (`com.docker.sandbox/lifecycle@1`), in any kit
hex checks (project or yours):
- `install` commands run once, when the sandbox is made, before the
  agent starts; `startup` commands run each time it starts. Both run
  inside the sandbox; the card shows each command, when it runs and
  as whom.
- Allowed per command: `command` (a string, or a list), `user`,
  `description`, `background` (startup only), and `env` limited to
  `WORKSPACE_DIR`, `SANDBOX_NAME`, `SANDBOX_ID`, `IS_SANDBOX`. Not
  allowed: `files` (generated files), `interactive` (changing the
  agent's command), any other variable.
- Network rules may now have `install.allow` too (open only while the
  install commands run), shown on the card.

Probed on sbx v0.54.1 (local):
- `install` runs as root, starting in `/home/agent/workspace`;
  `WORKSPACE_DIR` (when asked for) is the project's real path, already
  there. Files it makes in the project are owned by you on the host.
- `startup` runs as the agent user, starting in the project, on every
  start (checked after a stop and start).
- Neither agent image has Node: a Node kit installs it (see
  `docs/examples/node-kit/`, which also installs the project's
  dependencies when the sandbox is made and runs `npm install` each
  start: 0.2 s when nothing changed).

**Tests:**
- unit: `commands_run_inside_are_shown`, `own_kits_go_where_they_are_wanted`,
  `an_own_kit_is_staged_from_its_folder`, and what's still refused;
- e2e with the stand-in sbx: `own_kits_go_beneath_the_project_kit_where_wanted`
  (the card, the `--kit` order, a kit for another folder left out);
- live (`HEX_LIVE_SBX=1 HEX_LIVE_OWN_KIT=1`,
  `live_sandbox_project_kit_tools_are_ready`): the example Node kit as
  your own kit, beneath the starter project kit, in a real local
  sandbox: Node 22.11.0 there, the project's dependency installed into
  its `node_modules` before the agent started, ready in 17 s.

