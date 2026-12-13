# Releasing hex

A release is a decision, not a side effect of merging. Every merge to `main`
is checked and releasable; a release happens when someone merges the
standing **release PR**. This page is how that works, what is protected
where, and what to do when a step fails.

## The flow

```
conventional commits on main
        |
        v
release-please.yml        keeps one release PR up to date
        |
   you merge it           the only manual step
        |
        v
release.yml               version -> build -> sign -> publish
        |                                              |
        |                                              +--> winget PR
        v
release-macos.yml         started by release.yml; builds, signs, adds the Mac installer
```

### 1. Commits on `main`

Work goes through PRs with [Conventional Commit](https://www.conventionalcommits.org/)
titles, squash-merged. The required checks are CI's Linux and Windows jobs
and CodeQL.

Dependabot opens grouped weekly PRs for cargo, npm and Actions, holding back
any release younger than 48 hours (`cooldown`; security updates skip it).
Some of them merge themselves once the required checks pass, and the rest
wait for a person: see [Dependencies](#dependencies) below.

### 2. The release PR (`release-please.yml`)

On every push to `main`, release-please looks at the commits since the last
tag.

- Only `feat`, `fix` and `deps` commits are releasable. `chore`, `ci`,
  `docs`, `build`, `refactor`, `test` and `style` are not, so a run of
  those (including most Dependabot PRs) opens no release PR.
- If something is releasable, it opens or updates one PR,
  `chore(main): release X.Y.Z`. It bumps the version in `Cargo.toml`,
  `Cargo.lock` (the workspace crates), `app/package.json` and
  `app/package-lock.json`, and writes `CHANGELOG.md`.
- Before 1.0, `feat` and `fix` bump the patch (0.2.4 to 0.2.5) and a breaking
  change bumps the minor. This is `bump-patch-for-minor-pre-major` in
  `release-please-config.json`.
- The PR is opened with a GitHub App token (the `release-please`
  environment), not `GITHUB_TOKEN`: a PR made with the default token doesn't
  trigger the required checks, so it could never merge.
- The release rehearsal runs on it (see below).

The PR keeps updating as more commits land, so merging it later releases
everything since the last release. To force a version, put a
`Release-As: X.Y.Z` footer in a commit.

### 3. Merging the release PR

This is the release. Merging it pushes the version bump to `main`, which
starts `release.yml`. Check its changelog first: it is what users will read.

### 4. `release.yml`

1. **Version.** The `Cargo.toml` and `package.json` versions must agree
   (Tauri reads its own from `package.json`). If that version already has a
   published release, the run stops. A leftover *draft* from a failed run is
   rebuilt.
2. **Build** (`build-installers.yml`, shared with the rehearsal). Linux
   (AppImage, deb, rpm) and Windows (msi, setup exe) build in parallel,
   unsigned, with no secrets and a read-only token, because this is where
   every dependency's build scripts run. Only files named for hex and the
   version are collected: Tauri leaves its own build tools beside the real
   installers. They go up as workflow artifacts. The Linux job also writes
   two SBOMs (`sbom.sh`: every crate in `Cargo.lock`, and the production npm
   dependencies) from the lockfiles, without running any dependency code.
3. **Sign.** The only job with the updater signing key, in the
   `release-signing` environment. It installs the Tauri CLI from the
   lockfile with install scripts off, so none of the build's code runs
   next to the key. It signs the update files, refuses any file it doesn't
   expect, writes `SHA256SUMS`, attests the build provenance of every file
   (`actions/attest-build-provenance`, which needs `id-token` and
   `attestations` write on this job only), builds `latest.json`, creates a
   **draft** release with the changelog as its notes, and uploads everything,
   SBOMs included.
4. **Publish.** `check-release.sh` must pass: the right version, every
   Linux and Windows platform entry the updater looks up, a signature for
   each, URLs that name real assets, and `SHA256SUMS` plus both SBOMs
   (`check-extras.sh`). Only then does the draft go live
   as the latest release. The merged release PR's label then changes from
   `autorelease: pending` to `autorelease: tagged`. release-please opens no
   new release PR while one is still pending, and tagging is done here, not
   by release-please, so this step is what tells it the release happened.
5. **winget.** Opens a PR to `microsoft/winget-pkgs` from the Garemat fork,
   in the `winget` environment. Skipped until `WINGET_PUBLISHED` is `true`
   (see below).

### 5. `release-macos.yml`

`release.yml` starts it after publish as its own run (`gh workflow run`), not
as a called workflow: a called workflow's jobs don't get an environment's
secrets, and its `sign` job needs the signing key from `release-signing`. It
also runs every six hours until it succeeds, because GitHub's Apple silicon
queue can time out. It builds unsigned, tars the `.app` as
Tauri's updater expects, and its `sign` job signs it and adds the macOS
entries to the release's `latest.json`. It also attests the macOS files and
uploads `SHA256SUMS-macos`. It refuses to touch a missing or
incomplete `latest.json`, which would drop Linux and Windows from updates.

### After a release

Installed copies see the new version through the updater (`latest.json` on
the latest release) and verify its signature against the public key in the
app. The Homebrew tap follows within the hour.

## The release rehearsal

`release-rehearsal.yml` runs the build, sign and manifest steps on any PR
that touches the version files, lockfiles, `app/src-tauri/`, the release
workflows or `.github/scripts/`, which includes the release PR. It signs with
a throwaway key made on the runner and publishes nothing. It checks that:

- the versions agree and every installer carries the version in its name;
- both installers build and the update files sign;
- `latest.json` passes the same completeness check that gates a real release;
- that check refuses a manifest with a platform removed.

It is not a required check, because it only runs for some PRs. It does not
cover macOS, the real key or the publish step.

## Dependencies

Three things keep the dependency graph in check, and one decides which
updates merge themselves.

**`deny.toml` and `Dependency policy`.** `cargo deny` checks, on every PR
and as a required check: licences (permissive ones and MPL-2.0 only; no GPL,
LGPL or AGPL), banned crates and wildcard requirements, and sources
(crates.io only, no git dependencies). It also runs the tests for the
auto-merge policy below.

**`Advisories`.** Not a required check, so a vulnerability published today
doesn't stop every unrelated merge, including the update that fixes it. It
runs on PRs, on `main` and every day, so a failure is visible. It runs
`cargo deny check advisories` (known vulnerabilities, unsound code *anywhere*
in the graph, and yanked releases; set to deny) and `npm audit` for what
ships in the app. An advisory we accept is an entry in `deny.toml` with its
reason. Today that is RUSTSEC-2024-0429 (`glib` 0.18, which Tauri's GTK3
stack pins; the affected `VariantStrIter` isn't called by anything in the
graph). Dependabot's alert for it was dismissed as *vulnerable code not
used* with the same reasoning; revisit when Tauri moves to GTK4.

**Which Dependabot PRs merge themselves** (`dependabot-automerge.yml`, the
rules in `.github/scripts/automerge-policy.sh`, tested in CI):

| Update | Merges itself |
|---|---|
| GitHub Action, any size | never: an Action runs in the release pipeline, where the signing key is |
| Any major bump | never |
| cargo | patch only: every crate ships in the app and runs a build script in CI |
| npm | patch; minor too for development (build-time) dependencies only |
| Security update (labelled `security`), not major, not an Action | yes, whatever the size |

The rest wait for a person. The policy is read from the base branch, not from
the PR it judges. A security update's title is rewritten to `fix(deps): ...`
so it counts as a fix and release-please opens a release PR for it; routine
updates are `chore:` and release nothing. Merging that release PR is still
yours. If Dependabot doesn't label a security update `security`, it is
treated as a routine one (held if it's more than a patch), so the failure is
to hold, not to merge.

## What is protected where

| Secret | Lives in | Used by |
|---|---|---|
| Updater signing key and password | `release-signing` environment (main only) | the `sign` jobs |
| GitHub App private key, `APP_ID` | `release-please` environment (main only) | `release-please.yml` |
| `WINGET_TOKEN` (classic, `public_repo`) | `winget` environment (main only) | the winget job |

- Build jobs have `contents: read` and no secrets. Workflow permissions
  default to read-only; `sign`, `publish` and the macOS call ask for write.
- Every action is pinned to a commit SHA, with the version in a comment.
  Dependabot updates the pins, and never merges them itself.
- A fine-grained token can't open a PR in `microsoft/winget-pkgs`, which is
  why winget uses a classic one.
- The split protects the *key*. A compromised dependency could still make
  one release's installer malicious, and `sign` would sign it. Provenance
  attestations show which workflow and commit built a file, so a file that
  wasn't built by this pipeline fails `gh attestation verify`, but they don't
  prove the build was clean. Reproducible builds would; they aren't in place.
- To check a download: `gh attestation verify <file> --repo Garemat/hex` and
  `sha256sum -c SHA256SUMS`.
- "Builds aren't code-signed" means the OS kind (Authenticode, Apple
  notarization). The update files are signed with the updater key.

## When something fails

- **The release run failed before publish.** A draft release may be left.
  Re-run the failed jobs (or the workflow): a draft is reused and its
  assets replaced. Nothing is live until `publish` succeeds.
- **`publish` refused the manifest.** Read its log: it says which platform,
  signature or asset is missing. The draft stays a draft.
- **winget is skipped.** It only runs when the repo variable
  `WINGET_PUBLISHED` is `true`. The package isn't in winget's catalogue
  yet, and the first version has to be submitted to `microsoft/winget-pkgs`
  by hand; until it's accepted the action fails with "does not exist in
  winget-pkgs". Once it is, set the variable
  (`gh variable set WINGET_PUBLISHED --body true`) and later releases open
  their own winget PRs.
- **No macOS installer after a while.** Run `release-macos.yml` by hand
  (`workflow_dispatch`, optionally with the tag). It checks whether the
  release already has a `.dmg` and does nothing if so.
- **No new release PR appears** after a releasable commit. Look for a merged
  PR still labelled `autorelease: pending`; remove that label (or set
  `autorelease: tagged`) and re-run the `Release PR` workflow.
- **The release PR has no checks.** The App token step failed or was not
  used. Check the `release-please` environment's `APP_PRIVATE_KEY` and
  `APP_ID`, and that the App is installed on the repo with Contents and
  Pull requests read and write.
- **Rotating the updater key.** Installed copies trust the public key in
  `app/src-tauri/tauri.conf.json`, so a new key means shipping a release
  that is signed with the old one and carries the new public key, then
  switching. Don't swap the secret first: existing installs would reject
  every update.

## Changing the process

- Which commits release, how versions bump and the changelog sections are in
  `release-please-config.json`. The last released version is in
  `.release-please-manifest.json`.
- Stricter checks that should gate a release belong on the release PR:
  it is the one PR that decides to ship. A ruleset can't require a check
  for only some branches, so such a check runs on every PR and skips itself
  when it doesn't apply, as `What changed` does in `ci.yml`.
- The `release-signing` environment can also require reviewers, which would
  put an approval in front of the signing key.
