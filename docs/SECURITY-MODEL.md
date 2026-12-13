# Security model

What hex trusts, what it does to limit what it doesn't, and what it leaves
open. Written after an internal security review in December 2026 (done by
the maintainer's tooling, not an independent audit), and kept to what has
been checked. Where something wasn't tested, it says so.

hex runs AI coding agents with **your** permissions and keeps a daemon
(`hexd`) that owns their terminals. The point of this page is to be clear
about where that is safe, and where it needs a Docker sandbox.

## Who is trusted

| Party | Trusted? |
|---|---|
| You, and any program running as you on the host | Yes. See "The same-user boundary". |
| An agent in a **host** session | As much as the agent tool is: it is a program running as you. |
| An agent in a **Docker sandbox** | No. It is the thing the sandbox is for. |
| Text a program prints in a terminal | No: links in it, escape sequences in it. |
| What a model writes (assistant, team leads, verifier reports) | No: it can be steered by what it reads. |
| Another user on the same machine | No. |
| The network | No. |

## The same-user boundary

`hexd` listens on a local socket (a named pipe on Windows), and every host
session has `HEX_SOCKET` in its environment so its hooks can report. Anything
that runs as you can therefore connect and do what the GUI does: approve an
approval card, change settings, save a spell (whose `key_cmd` runs at the
next launch) or restart `hexd` from a binary of its choosing. This is by
design and can't be fixed from inside the same user account: a token in a
file you can read is a token an agent running as you can read.

What approval cards are for, then, is the tools that have **no shell**: the
assistant and the roles that only have hex's MCP tools. They are consent, not
a sandbox. An agent that has a shell can do anything you can; run untrusted
agents in a Docker sandbox, which is the boundary (docs/SANDBOX.md).

## What hex does about each boundary

**Other users (socket or pipe).** On unix the socket's folder is owner-only
(0700), and `hexd` and every client check that it is a real folder (not a link)
that belongs to them before trusting it, which matters in the `/tmp/hex-<user>`
fallback where another user could create it first; clients refuse a `hexd`
that runs as someone else. On Windows the pipe is made for its owner only (the
default lets Everyone read it), `hexd` refuses a client that isn't you and
clients refuse a server that isn't you. A client that stops reading is dropped
once 64 MiB is queued for it, and concurrent clients are capped at 256.

**Docker sandboxes** (docs/SANDBOX.md). The sandbox shares the repo's folder.
- The git config, hooks and `info` are covered by read-only copies, and git
  commands hex runs for a sandboxed folder are told where git's folders really
  are (recorded before the agent ran), so the agent can't redirect them to a
  config of its own (`.git/commondir`, a rewritten worktree `.git` file).
- Publishing a sandbox's work doesn't run the checkout's own code on the
  host: the checks that would (clippy's `build.rs`, eslint and prettier
  plugins, the repo's own `node_modules/.bin`, `terraform validate`, `git.toml`
  commands) are skipped and named, the push runs without the repo's hooks, and
  command files the agent could have planted (`.claude/settings*.json`,
  `.mcp.json`, `.envrc`, ...) are named. CI is the gate for what was skipped.
- Network access, credentials and keys: the sandbox gets no git credentials;
  a key never enters the VM (`sbx secret`).

**Terminal output.** A link in a terminal opens only if it is a web, mail or
local file link; the hover hint shows where it goes, a hyperlink whose text
doesn't say asks first, and links to other computers (`file://host/…`) and
other schemes are refused. Programs (`.exe`, `.sh`, an executable file) aren't
opened with their default handler. Path-like text is never looked up if it
names another computer.

**What a model types into a terminal.** `send_prompt` refuses control
characters (an escape sequence can end a bracketed paste early and type keys
the approval card doesn't show), a prompt that starts with `-` can't become a
flag, and read-only roles (a reviewer, a read-only planner) have no shell.
Only a verifier keeps Bash, to run tests, and it asks first.

**Keys.** Assistant keys are kept in the system keychain, never in
`settings.toml`. `ANTHROPIC_API_KEY` and `OPENAI_API_KEY` are used only for the
vendor's own server, never for a custom URL, and a key is never sent over plain
`http://` to a host outside your machine or local network.

**The window.** The webview has a strict content security policy, sanitises
markdown, and reaches the system only through a small set of Rust commands
(`open_url` takes web and mail links only).

## Supply chain and releases (docs/RELEASING.md)

- Every GitHub Action is pinned to a commit SHA.
- The updater signing key exists only in the `sign` jobs, in an environment
  limited to `main`; the jobs that build (and so run every dependency's build
  scripts) have no secrets and a read-only token. Releases come from a
  reviewed release PR, are drafted, and only go live after a check that the
  update manifest is complete. The same pipeline runs on a pull request with a
  throwaway key (the release rehearsal).
- Dependencies: `cargo deny` on every PR (licences, banned crates, crates.io
  only), advisories (including yanked and unsound) daily, `npm audit` for what
  ships. Dependabot waits 48 hours before proposing a release. An Action
  update or a major bump always waits for a person, and so does a cargo update
  above a patch or an npm update that ships above a patch, except that a
  security update merges past that minor-version rule (never an Action, never a
  major).
- The signing split protects the key, not the build: a compromised dependency
  could still make one release's installer malicious, and it would be signed.

## Known limits and open items

- **Installers aren't OS-signed** (no Authenticode, no Apple notarization), so
  Windows and macOS warn before the first launch. The auto-update files are
  signed with hex's own key.
- **No reproducible builds.** Releases do carry SHA-256 checksums, CycloneDX
  SBOMs (a superset: every locked crate) and GitHub build provenance
  attestations, which say what built a file, not that the build was clean.
- **One maintainer**, a young project (first commit November 2026), and most
  commits are AI-assisted; only the latest release is supported. There has been
  no independent review.
- **Sandboxes depend on `sbx`**, which is experimental and wasn't audited. The
  git-redirection fix rests on tests that write the redirecting files, not on a
  run against a real sandbox; the same goes for the publish changes.
- **The agent can still change shared refs and objects** in a sandboxed repo,
  and a repo nested inside the checkout (a submodule's config) isn't pinned.
  Sandboxed work's local checks are partly skipped (CI runs them).
- **Windows pipe checks** are exercised by the Windows CI run, not by a second
  real user on a real machine.
- **Documented, left as designed:** team tools behind sbx's MCP gateway can be
  called by a sandbox that hex didn't create without `--static-mcp`; reading a
  transcript can race with a link swapped in between the check and the read.
- **The update channel is GitHub Releases**, and there is no setting to turn
  the auto-updater off.
- **Data leaves the machine**: the assistant sends what it reads from sessions
  to the model you choose, and Docker's cloud sandboxes receive branch history
  and transcripts.

## Reporting

Report vulnerabilities privately, through GitHub's **Report a vulnerability**
button on the Security tab (see SECURITY.md).
