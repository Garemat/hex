#!/usr/bin/env bash
# Decides whether a Dependabot PR may be set to merge itself once the
# required checks pass. Reads dependabot/fetch-metadata's
# `updated-dependencies-json` on stdin (one entry per updated dependency,
# camelCase keys) and prints `merge`, or `hold: <why>` for a human to look.
#
#   SECURITY=true   the PR is a security update (Dependabot labels those)
#
# Why each rule:
#  - GitHub Actions never merge themselves: an Action runs in the release
#    pipeline, `sign` included, with the signing key in reach.
#  - A major bump never does.
#  - A security update does otherwise: waiting for a human delays the fix.
#  - Cargo dependencies all ship in the app, and every one runs a build
#    script in CI: patch updates only.
#  - npm: patch updates, and minor ones for build-time (development)
#    dependencies only; what ships in the app changes by a patch at most.
#  - Anything else (an ecosystem with no rule, or an update type we can't
#    read) is held.
set -euo pipefail

security=false
[ "${SECURITY:-false}" = true ] && security=true

if ! jq -r --argjson sec "$security" '
  def major: .updateType == "version-update:semver-major";
  def minor: .updateType == "version-update:semver-minor";
  def patch: .updateType == "version-update:semver-patch";
  def why:
    if .packageEcosystem == "github_actions" then "an Action runs in the release pipeline, where the signing key is"
    elif major then "a major bump"
    elif $sec then null
    elif .packageEcosystem == "cargo" then
      (if patch then null else "a cargo dependency changes by more than a patch" end)
    elif .packageEcosystem == "npm_and_yarn" then
      (if patch or (minor and .dependencyType == "direct:development") then null
       else "an npm dependency that ships in the app changes by more than a patch" end)
    else "no rule for \(.packageEcosystem // "this ecosystem")" end;
  if (type != "array") or length == 0 then "hold: no dependency information"
  else
    [ .[] | select(why != null) | "\(.dependencyName // "?"): \(why)" ] as $held
    | if ($held | length) == 0 then "merge"
      else "hold: " + ($held[0:3] | join("; ")) + (if ($held | length) > 3 then " (+\($held | length - 3) more)" else "" end)
      end
  end' 2>/dev/null; then
  echo "hold: the dependency information couldn't be read"
fi
