# Git workflow in hex

hex runs the git workflow itself, so it works the same whichever tool
(Claude Code, Codex, a person) makes the commit: hooks, local checks,
pushing, opening a PR, and the account each repo uses.

Rule for everything here: **quiet on success, loud on failure.** A step
that passes prints one line (`hex: pushed feat/x`, `hex: 3 checks
passed`) or nothing. A step that fails prints the first lines that matter
and the path to the full log, then fails the hook with a non-zero exit.
An agent reading the output then knows what happened and doesn't repeat
or second-guess it.

## 1. Hooks: one dispatcher, and repo hooks still run

- hex sets the global `core.hooksPath` to `~/.local/share/hex/hooks`
  (this replaces the hooks in `~/.git-templates`). Each file there is
  a short script that runs `hex-hook <name> "$@"`.
- `hex-hook` works without hexd running, since commits made outside hex
  still need the hooks. It reads hex's settings straight from the files.
- For every hook, the dispatcher first runs the **repo's own hook**, then
  hex's steps. The repo's hook is one of:
  - `.git/hooks/<name>`, which is what git would have run. Worktrees use
    the common git dir.
  - the hooks dir the repo set itself. A repo-local `core.hooksPath`
    wins over the global one (husky sets `.husky`, for example), so when
    hex opens a project with one, it records it as `hex.repoHooks` and
    points the local setting at hex. If something like `npm install`
    resets it later, hex notices the next time it opens the project and
    takes it back.
  - frameworks that install into `.git/hooks` (pre-commit, lefthook) are
    covered by the first case.
- If the repo's hook fails, the git action fails, as it would have
  without hex. hex never skips a repo hook.

hex's steps:

| Hook | Step | Default |
|---|---|---|
| `pre-commit` | Refuse commits on protected branches (`main`, `master`, set per project) | on |
| `pre-commit` | Fast checks (below) | on |
| `commit-msg` | Conventional-commit subject, ≤ 72 chars | on |
| `prepare-commit-msg` | Add `Co-Authored-By:` for the agent in this session | on |
| `post-commit` | Push the branch. Report if the commit skipped the checks | on |
| `pre-push` | Slower checks (below) | on |

- The co-author line comes from `HEX_COAUTHOR`, which hex sets when it
  starts a session (for example, `Claude Opus 5.5 <noreply@anthropic.com>`,
  or Codex's equivalent). A commit made in a plain shell has no session,
  so it gets no line. If the line is already in the message, hex leaves
  it alone.
- The push in `post-commit` skips protected branches and rebases in
  progress. If it fails it says so (`hex: push failed: …`), but the
  commit stands. On success it prints `hex: pushed <branch>`.
- Every run is recorded in the ledger. hexd shows failures on the
  session's pane, so a failure doesn't only sit in an agent's
  scrollback.

## 2. Local checks

Two sources:

- **Built-in rules by file type**, which only run when the tool is
  installed and only for the files the commit or push touches:

  | Files | pre-commit | pre-push |
  |---|---|---|
  | `*.tf`, `*.tfvars` | `terraform fmt -check` | `terraform validate`, `tflint` |
  | `*.rs` | `cargo fmt --check` | `cargo clippy -- -D warnings` |
  | `*.ts`, `*.js` | `prettier --check` (if the repo has a config) | `eslint`, `tsc --noEmit` |
  | `*.py` | `ruff format --check` | `ruff check` |
  | `*.sh` | | `shellcheck` |
  | `*.yml`, `*.yaml` | | `yamllint` (if the repo has a config) |
  | Azure Pipelines or GitHub Actions files | | parse check |

  Each rule can be turned off, or changed, per project.
- **Project checks** written in settings (`[[git.checks]]` with `name`,
  `run`, `when = "commit" | "push"`, an optional `files` glob, and an
  optional `dir`). hex can suggest them from the CI file
  (`azure-pipelines.yml`, `.github/workflows/*.yml`) by finding steps it
  recognises: terraform, lint, fmt, test commands. You confirm them once.
  hex doesn't re-read the pipeline on every run, since templates,
  matrices and `${{ }}` / `$(var)` expressions don't run locally.

How checks run:

- **Against what's being committed.** pre-commit checks the staged
  snapshot, exported to a temporary tree, not the working tree. pre-push
  checks the pushed commit.
- **Cached by tree hash.** A tree that already passed isn't checked
  again (for example, after an amend with no file changes, or a push
  right after a commit).
- **Time-boxed.** pre-commit aims for under 10s. Anything slow belongs in
  pre-push.
- **Never interactive.** Checks run with stdin closed.
- **Output.** On success: `hex: 4 checks passed`. On failure: each
  failed check's name, its first ~20 lines of output (ANSI stripped),
  and `full log: ~/.local/share/hex/logs/<repo>/<hash>.log`.
- **`--no-verify`.** pre-commit writes a marker for the tree it passed.
  `post-commit` reports `hex: this commit skipped the checks
  (--no-verify)` when the marker for the new commit's tree is missing,
  and the ledger records it.

## 3. Accounts

Two accounts on the same host (a standard and an admin login on
`dev.azure.com`, say) is the case to get right. Rewriting the remote
URLs is flaky, so hex doesn't touch remotes.

A **profile** says, for one account:

```toml
[git.profiles.work]
name = "…"
email = "…"
signing_key = "~/.ssh/work_signing.pub"   # optional
ssh_key = "~/.ssh/id_work"                 # optional, for SSH remotes
https_user = "me@company.com"              # the login git asks the credential helper for
az_config = "~/.azure-work"                # AZURE_CONFIG_DIR for `az`
gh_config = "~/.config/gh-work"            # GH_CONFIG_DIR for `gh`

[git.profiles.work-admin]
https_user = "admin-me@company.com"
az_config = "~/.azure-work-admin"
admin = true                               # used only when you ask, per action

[[git.match]]
folder = "~/work/**"                       # or remote = "dev.azure.com/company/**"
profile = "work"
```

- **How it's applied.** When hex opens a project, it writes the matched
  profile into the repo's local config:
  - `user.name` and `user.email`;
  - `user.signingkey`;
  - `credential.<host>.username` and `credential.<host>.useHttpPath`,
    so the credential helper (Git Credential Manager, for Azure DevOps)
    picks that account for this repo and no other;
  - `core.sshCommand` with `-i <ssh_key> -o IdentitiesOnly=yes`.

  Repo-local config is used by every git command run in the repo,
  inside or outside hex, by agents and hooks. Worktrees share it.
- **CLIs.** hex sets `AZURE_CONFIG_DIR` and `GH_CONFIG_DIR` when it
  starts a session there, and when it runs `az` or `gh` itself, so each
  account keeps its own CLI login. hex never reads a token. You log in
  once per profile, in a hex terminal (`az login`, `gh auth login`).
- **Admin.** An admin profile is never matched to a folder. hex uses it
  only for actions you allow it for (merge, approve, change policies),
  and asks every time.
- **Checks.** The project panel shows which profile a repo uses. hex
  warns when the repo's resolved `user.email` or credential username
  doesn't match the profile, for example when something else changed
  the repo config.

## 4. Pull requests (GitHub, Azure DevOps)

Each provider is an adapter over its CLI, so hexd holds no
credentials:

| | GitHub | Azure DevOps |
|---|---|---|
| CLI | `gh` | `az` with the `azure-devops` extension |
| Found from | `github.com` remotes, or set per host | `dev.azure.com/…` and `*.visualstudio.com` remotes, or set per host |
| Open | `gh pr create --draft` | `az repos pr create --draft` |
| Find for branch | `gh pr view <branch>` | `az repos pr list --source-branch` |
| Update | `gh pr edit` | `az repos pr update` |
| Repo template | `.github/pull_request_template.md` (and `docs/`, root) | `.azuredevops/pull_request_template.md` (and `.vsts/`, `docs/`, root, and `…/branches/<target>.md`) |

More providers (GitLab via `glab`, Gitea and Forgejo via `tea`,
Bitbucket) implement the same trait later.

**What's fixed and what the agent writes.** hex fills in the facts
itself:

- title, from the branch's commits (a single commit's subject, or the
  plan's title);
- source and target branch;
- the commits;
- the diffstat;
- the plan's revision;
- the verify and review results;
- linked work items, from the plan, the branch name or the commits
  (`AB#123`).

The agent writes only the template's prose sections (summary, testing,
risks), and returns them as fields through the `finish_build` tool,
which already takes a summary. The agent already has the context, so
this costs no extra session. hex puts the fields into the repo's
template, or into hex's default template when the repo has none. A
section the agent left empty stays as the template wrote it.

**When.** Automatic, at the end of the work flow:

`plan → (plan review) → build → verify → (fixes → verify) → push + PR`

- A PR opens as a draft when the work reaches Done and every verify
  finding is closed. If one already exists for the branch, hex updates
  it instead of opening another, so a later round of fixes updates the
  same PR.
- **Without a plan.** Ask in any session ("open a PR"). The agent calls
  an `open_pr` tool with the same prose fields, and hex does the rest.
- Pushing and opening a PR are things you asked for, so they don't need
  their own approval card. Merging, approving, and anything as an admin
  profile do.
- Output to the agent is one line: `hex: opened draft PR #123 <url>`
  or `hex: updated PR #123`.

## 5. Workflow text

The conventions agents should follow (commit format, branch names,
"don't push yourself, the hook does it") are written once in hex
settings. hex adds them to every agent it starts, so CLAUDE.md and
AGENTS.md don't need to repeat them. The defaults say what hex already
does for the agent ("hex pushes after each commit; you'll see `hex:
pushed …`"), which stops agents pushing again or worrying about
nothing being staged.

## Build order

1. `hex-hook` dispatcher. It runs the repo's hooks, then hex's
   protected-branch, commit-msg, co-author and push steps. hex takes
   over `core.hooksPath`, with the ledger and the pane notice.
2. Checks: built-in rules, project checks, the staged snapshot, the
   cache, the output format, `--no-verify` detection, and suggestions
   from the CI file.
3. Profiles: matching, repo-local config, CLI config dirs, the mismatch
   warning, and the profile shown in the project panel.
4. SCM adapters for GitHub and Azure DevOps: find, open and update, and
   templates.
5. Wire it into the work flow: PR at Done, `open_pr`, the fields on
   `finish_build`, and the workflow text.

## To verify

- How Git Credential Manager handles two Azure DevOps accounts with
  `credential.<host>.username` and `useHttpPath`, and whether the org
  needs to be in the URL path.
- Whether `az repos pr create --draft` and `--work-items` behave on your
  org, and whether `az` needs `az devops configure --defaults` per repo
  or reads the org from the remote (`--detect`).
- Whether husky re-sets the local `core.hooksPath` on `npm install`.
