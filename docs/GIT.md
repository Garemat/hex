# Git workflow in hex

hex runs the git workflow itself, the same whichever tool (Claude Code,
Codex, a person) does the git work:

- the accounts a repo uses;
- pushing and opening a PR;
- hooks;
- local checks.

**Quiet on success, loud on failure.** A step that passes prints one
line (`hex: pushed feat/x`, `hex: 3 checks passed`) or nothing. A
failing step prints, for each failed check, its name, the first lines
that matter and the path to its log. A failing hook then exits non-zero.
An agent reading the output knows what happened and doesn't repeat or
second-guess it.

**The gate is publication, not the commit.** Agents get round commit
hooks (`--no-verify`, `-c core.hooksPath=`, `HUSKY=0`), and some git
paths never run them (rebase, cherry-pick, fast-forward). So commit
hooks are there to help the agent: they catch problems early and
cheaply. What hex guarantees is that hex itself pushes for a PR and opens
the PR, and runs the push checks against the exact commit it publishes,
before publishing it.

Changes after the second opinion (Codex) and the research scan are
noted at the end.

## 1. Accounts

The case to get right: two accounts on one host, a standard and an
admin login on `dev.azure.com`. hex never rewrites remotes.

Profiles live in `~/.config/hex/git.toml`, which you edit by hand. The app
doesn't rewrite this file.

```toml
[profiles.work]
name = "…"
email = "…"
signing = "ssh"                            # sets gpg.format; signing itself stays on
signing_key = "~/.ssh/work_signing.pub"
ssh_key = "~/.ssh/id_work"                 # SSH remotes only
azure_user = "me@company.com"              # Git Credential Manager account, bound per repo
az_config = "~/.config/hex/az/work"        # AZURE_CONFIG_DIR for `az`
gh_config = "~/.config/hex/gh/work"        # GH_CONFIG_DIR for `gh`

[profiles.work-admin]
azure_user = "admin-me@company.com"
az_config = "~/.config/hex/az/work-admin"
admin = true

[[match]]
remote = "dev.azure.com/company/**"        # or folder = "~/work/**"
profile = "work"
```

- **When.** hex applies a profile when you turn hex's git workflow on
  for a repo (see section 2). It writes to the repo's local config,
  which linked worktrees share. Every git command in the repo then uses
  it, inside or outside hex:
  - `user.name`, `user.email`, `gpg.format` and `user.signingkey`;
  - `core.sshCommand` with `-i <ssh_key> -o IdentitiesOnly=yes`;
  - for Azure DevOps over HTTPS, `credential.useHttpPath=true` and
    `git credential-manager azure-repos bind --local <org> <azure_user>`.

  `bind` is Git Credential Manager's own way to choose an account per
  repo. GCM keeps one credential per `dev.azure.com/<org>`, so
  `useHttpPath` on its own can't tell two accounts in one org apart.
  `user.email` has no effect on which account it picks.

  hex records what it wrote (`hex.profile` and the keys). Switching
  profiles removes the old profile's values before writing the new ones.
- **CLIs.** hex runs `az` and `gh` itself, with the profile's
  `AZURE_CONFIG_DIR` / `GH_CONFIG_DIR` on that command only. It clears
  inherited `GH_TOKEN`, `GH_ENTERPRISE_TOKEN` and `AZURE_DEVOPS_EXT_PAT`
  so the profile's login is the one used. It never uses `gh auth
  switch`, since that changes global state and races. hex never reads a
  token. You log in once per profile from a hex terminal that hex opens
  with that profile's config dir set.
- **Admin.**
  - An admin profile is never matched to a repo, and its config dirs
    never go into an agent's or a hook's environment.
  - hexd uses it only for actions you allowed it for (merge, approve,
    policies).
  - Each use goes through an approval card naming the operation and
    the target, whatever `confirm` is set to. hex checks the target
    again just before it runs the action.
- **Checks.** The project panel shows the profile. hex warns when the
  resolved `user.email`, the GCM binding (`azure-repos list`) or the CLI
  account (`gh api user`, `az account show`) doesn't match the profile.
  The CLI check runs once per profile per day, and again after a
  failure.

## 2. Hooks, from git config

Git 2.54 added hooks set in config. Git 2.56 is installed, and testing
it in a scratch repo showed:

- a config hook runs alongside the repo's `.git/hooks` script;
- it also runs alongside a husky-style local `core.hooksPath`;
- `--no-verify` skips all of them.

So hex doesn't take over `core.hooksPath`. It doesn't copy or rename
the repo's hooks either, and pre-commit and lefthook still install
normally.

- **Turned on per repo.** On the project panel, "Use hex's git
  workflow" writes hex's hooks into that repo's local config:

  ```ini
  [hook "hex-commit"]
      event = pre-commit
      command = hex-hook pre-commit
  ```

  It does the same for `commit-msg`, `prepare-commit-msg`, `post-commit`
  and `pre-push`. Repos you don't turn on are untouched. A global
  default can come later.
- **Your old template hooks.** The `pre-commit` and `post-commit` from
  `~/.git-templates` were copied into each repo at `git init` or clone.
  When it turns a repo on, hex recognises its own earlier
  copies by their contents, moves them to `.git/hooks/*.hex-old`, and
  says so. Otherwise the push would run twice. hex also offers to
  empty `~/.git-templates/hooks`.
- **`hex-hook`** runs without hexd, since commits are also made outside
  hex. It reads hex's settings files directly.
  - It keeps git's environment when it queries the same repo, so
    `GIT_INDEX_FILE` and the like still point at the right index.
  - It clears `git rev-parse --local-env-vars` before running git in
    any other checkout.
  - It records each run in `~/.local/share/hex/git-events.jsonl`. hexd
    reads that file, shows failures on the session's pane, and adds them
    to the work's ledger.

Steps:

| Hook | Step |
|---|---|
| `pre-commit` | Refuse protected branches (`main`, `master`, set per repo). Run the commit checks (section 3) |
| `commit-msg` | Conventional-commit subject, at most 72 characters |
| `prepare-commit-msg` | Add `Co-Authored-By:` from `HEX_COAUTHOR`, unless the line is already there |
| `post-commit` | Push (rules below) |
| `pre-push` | Push checks for each pushed ref (section 3) |

- **Co-author line.** hex sets `HEX_COAUTHOR` in a session's terminal
  environment, so every git command that session runs has it. hex adds
  the line only to commits made from a session. It's a record of which
  agent made the commit, not a claim of identity.
  `prepare-commit-msg` still runs with `--no-verify`, so the line is
  added either way. Claude Code may add its own line (its
  `attribution.commit` setting); hex leaves a matching line alone.
- **Push after commit** (on by default, per repo):
  - skips protected branches, a detached HEAD, and a rebase, merge,
    cherry-pick or bisect in progress;
  - pushes the commit it was called for, not whatever the branch points
    to by then;
  - takes a lock per remote and branch, across processes, so two
    worktrees of one repo pushing the same branch go one at a time;
  - if a newer commit arrives while one is waiting, pushes once for the
    newest commit;
  - never forces;
  - on success prints `hex: pushed <branch>`;
  - on failure prints `hex: push failed: <one line>`, and the commit
    still stands.

## 3. Checks

Two sources, both run only on the files a commit or push touches:

- **Built-in rules by file type**, each run only when the tool is
  installed, from the nearest folder with the tool's project file.
  Any rule can be turned off or changed per repo.

  | Files | Commit | Push |
  |---|---|---|
  | `*.tf`, `*.tfvars` (folder with `.tf` files) | `terraform fmt -check` | `terraform validate` (if `.terraform/` exists), `tflint` |
  | `*.rs` (`Cargo.toml`) | `cargo fmt --check` | `cargo clippy -- -D warnings` |
  | `*.ts`, `*.js` (`package.json`) | `prettier --check` (if configured) | `eslint`, `tsc --noEmit` (if configured) |
  | `*.py` | `ruff format --check` | `ruff check` |
  | `*.sh` | | `shellcheck` |
  | `*.yml`, `*.yaml` | | `yamllint` (if configured) |

- **Repo checks** in `git.toml`. Each `[[checks]]` entry has:
  - `name`;
  - `run`, a shell command;
  - `when = "commit" | "push"`, defaulting to push;
  - `files`, a glob over the changed paths;
  - `dir`, relative to the repo's top folder;
  - optionally `remote` or `folder` globs, which limit the check to
    some repos.

  Built-in rules are turned off by id under `[rules]` (for example
  `clippy = false`). The ids are `terraform-fmt`, `terraform-validate`,
  `tflint`, `cargo-fmt`, `clippy`, `prettier`, `eslint`, `tsc`,
  `ruff-format`, `ruff`, `shellcheck` and `yamllint`.

  ```toml
  [[checks]]
  name = "terraform docs"
  run = "terraform-docs markdown . --output-check"
  when = "push"
  files = "**/*.tf"
  remote = "dev.azure.com/company/**"
  ```

How they run:

- **Commit checks look at what's staged.** If you've staged only part
  of a file, hex keeps your unstaged changes aside and puts them back
  afterwards. It uses hk's approach and copes with intent-to-add files.
  Checks never stage files; any fixing is left to the agent.
- **Push checks** look at each pushed commit. A deleted branch is
  skipped, and the `<local> <sha> <remote> <sha>` lines from git give
  the range.
- **Time and input.** Checks run with stdin closed and an editor that
  does nothing. Commit checks aim for under 10 seconds in total, and
  anything slow belongs in push.
- **Output.** On success, one line. On failure, each failed check's name
  and first ~20 lines (ANSI and anything token-like removed), and a log
  path that is unique for each run.
- **Checks run repo code.** Clippy runs `build.rs`, eslint loads plugins,
  and repo checks are commands from the repo. They run only in repos you
  turned hex on for, which is that trust decision. Copying the staged
  files to another folder doesn't isolate them.

**Later:** suggesting repo checks from `azure-pipelines.yml` and
`.github/workflows/*.yml`, by pulling out `script:`, `bash:` and `run:`
steps. Runner.Server already expands Azure templates locally, and its
template and `extends` handling is worth borrowing over writing our own.
Also later: caching passes, keyed by check, phase, config and toolchain
as well as the tree.

## 4. Pull requests (GitHub, Azure DevOps)

hexd runs each provider's CLI, so it never holds a credential. Every
argument is passed explicitly; nothing is left to the CLI to guess.

| | GitHub (`gh`) | Azure DevOps (`az`, with the `azure-devops` extension) |
|---|---|---|
| Found from | `github.com` remotes, or set per host | `dev.azure.com/<org>/<project>/_git/<repo>` and `<org>.visualstudio.com` remotes |
| Find | `gh pr list --repo R --head B --base T --state open --json …` | `az repos pr list --org --project --repository --source-branch --target-branch --status active` |
| Open | `gh pr create --repo R --head B --base T --draft --title … --body-file …` | `az repos pr create --org --project --repository --source-branch --target-branch --draft true --title … --description … --work-items …` |
| Update | `gh pr edit N --body-file …` | `az repos pr update --id N --description …` |
| Template | `.github/pull_request_template.md`, `docs/`, root | `.azuredevops/`, `.vsts/`, `docs/`, root; `…/pull_request_template/branches/<target>.md` wins |

Neither CLI fills in a template, so hex reads it from the target
branch. More providers (GitLab, Gitea and Forgejo, Bitbucket) get
added the same way when they're needed. There's no general provider
layer until there's a third.

**What's fixed and what the agent writes.** hex fills in:

- title;
- branches;
- commits;
- diffstat;
- plan revision;
- verify result;
- work items (`AB#123` from the plan, the branch or the commits).

The agent writes only the template's prose (summary, testing, risks).
The prose comes from fields on `finish_build`, which already takes a
summary, so it needs no extra session. The template's headings are the
slots. A section the agent leaves empty keeps the template's text.

hex's part of the body sits between `<!-- hex -->` and `<!-- /hex -->`.
An update rewrites only that part, so anything you added to the PR
stays.

**Publishing.**

1. Pin the work's worktree, commit and plan revision.
2. Run the push checks on that commit.
3. Push it, with the branch lock.
4. Find the open PR for this source and target. Open one if there
   isn't one. If opening fails because one now exists, find it again.
5. Record the result on the work.

A step that fails can be retried, and the work shows where it stopped
("pushed, PR not opened: …"). The agent sees one line: `hex: opened
draft PR #123 <url>` or `hex: updated PR #123`.

**When.** At the end of the work flow:

```
plan → (plan review) → build → verify → (fixes → verify) → publish
```

- A work is published once it's built, at the commit the builder
  finished at (`built_commit`). If the branch has moved on since, hex
  doesn't publish it. The work pane then offers Publish, which publishes
  the branch as it is.
- Verify's state:
  - A verifier that errors doesn't count as verified. Nothing is
    published automatically, and the next `finish_build` tries again.
  - A `finish_build` call during a verify doesn't start a second one.
    hex marks the work as verifying before the verifier starts.
  - Each build gets **one** verify round, to keep token cost down. The
    fixes for its findings aren't verified again, but the push checks
    still run on what's published. The PR says so, for example
    "Verified: by Codex; 2 findings sent to the builder and fixed
    after".
- **Without a plan.** Ask in any session ("open a PR"). The agent runs
  `hex-git pr` with the description on stdin. This is a command rather
  than an MCP tool, so it works with any agent and outside hex: plain
  sessions don't get hex's MCP server. hex works out the repo, branches
  and profile itself, from the folder, never from what the agent wrote.
  It prints one line, and hexd records the PR on the session's work, if
  there is one.
- Pushing and opening a draft are what you asked for, so they get no
  card. Merging, approving, and anything as an admin profile always get
  one.

## 5. Workflow text

The conventions agents follow (commit format, branch names, "hex pushes
after each commit, you'll see `hex: pushed …`, don't push yourself") are
written once in settings. hex adds them to every agent it starts,
instead of repeating them in each CLAUDE.md and AGENTS.md. The text says
what hex already does for the agent, so agents don't push again or
worry about nothing being staged.

## Status (built 2026-11-29)

**Built:**
- The `hex-git` crate and binary: profiles, config hooks, checks, push,
  publishing, and the GitHub and Azure DevOps adapters.
- hexd:
  - turning the workflow on or off;
  - the badge and menu on a project's heading in the sidebar;
  - session environment, workflow text and the co-author line;
  - publishing at Done;
  - Publish, Retry and Update PR on the work pane;
  - hook failures on the pane, through `git-events.jsonl`.
- The verify fixes.
- Tests:
  - unit tests in `hex-git`;
  - `crates/hex-git/tests/flow.rs`: real hooks, a bare remote, and
    stand-in `gh` and `az`;
  - the hexd e2e test `built_work_is_published_as_a_draft_pr`.

**Per repo** (local git config), beside `git.toml`:
- `hex.push=false` stops the push after each commit.
- `hex.protected` lists protected branches, one value per branch or
  comma-separated (globs allowed).
- `hex.commitMsg=false` turns off the commit-message check.

**Not built yet:**
- Admin-profile actions: merge, approve, policies.
- Suggesting checks from CI files.
- Caching passed checks.
- More providers.
- A Settings page for `git.toml`. For now, edit the file.

## To verify

- Both of your Azure DevOps accounts on the same org, with `bind
  --local` and the credential store you have installed.
- `az repos pr create --draft true --work-items` on your org, and
  whether `--description` with a multi-line value keeps its line breaks.
  If it doesn't, hex sets the description with a REST call through `az
  devops invoke`.
- Whether Claude Code's attribution setting and hex's co-author line
  need any more de-duplication.

## What changed after review

The second opinion (Codex) and the research scan changed the plan.

- **Hooks come from git config, turned on per repo.** The first draft
  took over the global `core.hooksPath`. That would have changed every
  repo on the machine, been ignored where a repo sets its own path,
  stopped pre-commit and lefthook installing, and pushed twice next to
  the old template hooks.
- **Accounts use GCM's `azure-repos bind --local`.** The first draft
  set a credential username, but GCM keeps one credential per org, so
  that can't tell two accounts in one org apart.
- **Publication is the gate.** Agents can skip commit hooks, and a
  marker for the tree can't prove the checks ran. So the push checks run
  on the commit hex publishes.
- **Verify's state is fixed before PRs depend on it.** The work being
  Done didn't mean it had verified clean.
- **Finding or opening a PR uses explicit arguments**, and hex's part of
  the body is marked so your edits survive.
- **Admin credentials stay out of agents' and hooks' environments**, and
  each use is approved for the exact operation and target.
- **Smaller first version.** CI suggestions, caching and a general
  provider layer wait.

## After the code review (Codex, 2026-11-29)

These were fixed:

- **Publishing pushes exactly the commit it checked.** Push after commit
  still sends a newer commit that arrived while it waited for another
  push.
- **Publishing refuses tracked changes that aren't committed.** The
  checks run in the checkout, so they must see what's published.
- **A push always asks the remote.** It no longer trusts a tracking ref
  that may be stale.
- **Unstaged edits are kept as exact copies**, not as a patch. hex puts
  a copy back only if nothing else wrote the file while the checks ran;
  otherwise it says where the copy is.
- **Checks keep the hook's index.** That's `GIT_INDEX_FILE`, made
  absolute, so a partial commit's checks see what's being committed.
- **Pre-push input is read as bytes.** Branches pushed that aren't
  checked out (`git push --all`) are skipped, and the hook says so.
- **Publish needs the workflow on**, even when you start it from the
  work pane.
- **Admin profiles are never used for publishing.**
- **Fork PRs are ignored** when looking for a branch's PR on GitHub.
- **Verify state:**
  - `finish_build` claims the verify before it waits on anything.
  - A verify that didn't finish can be retried.
  - A build that needed verifying and wasn't verified isn't published
    automatically.
- **A publish still running when hexd stopped** shows as failed, so it
  can be retried.
- **Azure's 4000-character cut** keeps hex's block whole.
- **Profiles restore the repo's own values exactly**, including empty
  values and an existing GCM binding.
