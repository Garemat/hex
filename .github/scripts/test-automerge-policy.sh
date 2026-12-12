#!/usr/bin/env bash
# Tests for automerge-policy.sh. Runs in CI (dependencies.yml) whenever the
# policy or this file changes, so a change to who may merge themselves is
# seen to do what it says.
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
fail=0

# dep ECOSYSTEM TYPE UPDATE [NAME]  -> one fetch-metadata entry
dep() {
  printf '{"dependencyName":"%s","dependencyType":"%s","updateType":"version-update:semver-%s","packageEcosystem":"%s"}' \
    "${4:-x}" "$2" "$3" "$1"
}
list() { local IFS=,; printf '[%s]' "$*"; }

# check NAME EXPECTED_PREFIX JSON [SECURITY]
check() {
  local name=$1 want=$2 json=$3 sec=${4:-false} got
  got=$(printf '%s' "$json" | SECURITY=$sec "$here/automerge-policy.sh")
  case "$got" in
    "$want"*) echo "ok   $name" ;;
    *) echo "FAIL $name: wanted '$want...', got '$got'"; fail=1 ;;
  esac
}

check "cargo patch merges"           merge "$(list "$(dep cargo direct:production patch)" "$(dep cargo indirect patch)")"
check "cargo minor is held"          hold  "$(list "$(dep cargo direct:production minor serde)")"
check "cargo major is held"          hold  "$(list "$(dep cargo direct:production major dirs)")"
check "one minor holds a patch group" hold "$(list "$(dep cargo direct:production patch)" "$(dep cargo direct:production minor)")"
check "npm patch merges"             merge "$(list "$(dep npm_and_yarn direct:production patch)")"
check "npm minor dev merges"         merge "$(list "$(dep npm_and_yarn direct:development minor vitest)")"
check "npm minor that ships is held" hold  "$(list "$(dep npm_and_yarn direct:production minor xterm)")"
check "npm indirect minor is held"   hold  "$(list "$(dep npm_and_yarn indirect minor)")"
check "npm major dev is held"        hold  "$(list "$(dep npm_and_yarn direct:development major typescript)")"
check "actions patch is held"        hold  "$(list "$(dep github_actions direct:production patch checkout)")"
check "unknown ecosystem is held"    hold  "$(list "$(dep pip direct:production patch)")"
check "nothing to go on is held"     hold  "[]"
check "garbage is held"              hold  "not json at all" 2>/dev/null
check "unreadable update type held"  hold  '[{"dependencyName":"x","dependencyType":"direct:production","updateType":"","packageEcosystem":"cargo"}]'

# Security updates: merge past the minor rule, but never a major or an Action.
check "security cargo minor merges"  merge "$(list "$(dep cargo direct:production minor glib)")" true
check "security npm minor merges"    merge "$(list "$(dep npm_and_yarn direct:production minor)")" true
check "security major is held"       hold  "$(list "$(dep cargo direct:production major)")" true
check "security action is held"      hold  "$(list "$(dep github_actions direct:production patch)")" true

# The JSON fetch-metadata really produced for the cargo group in #45 (the
# first version of this policy read the wrong keys and passed it).
real='[{"dependencyName":"base64","dependencyType":"direct:production","updateType":"version-update:semver-minor","directory":"/","packageEcosystem":"cargo","targetBranch":"main","prevVersion":"","newVersion":"","compatScore":0,"maintainerChanges":false,"dependencyGroup":"cargo","alertState":"","ghsaId":"","cvss":0},{"dependencyName":"dirs","dependencyType":"direct:production","updateType":"version-update:semver-major","directory":"/","packageEcosystem":"cargo","targetBranch":"main","prevVersion":"","newVersion":"","compatScore":0,"maintainerChanges":false,"dependencyGroup":"cargo","alertState":"","ghsaId":"","cvss":0}]'
check "the real #45 data is held"    hold  "$real"

# The reasons are readable.
why=$(printf '%s' "$(list "$(dep github_actions direct:production patch checkout)")" | "$here/automerge-policy.sh")
case "$why" in
  *"checkout: an Action runs in the release pipeline"*) echo "ok   reasons name the dependency" ;;
  *) echo "FAIL reasons: $why"; fail=1 ;;
esac

[ "$fail" = 0 ] && echo "all policy tests passed"
exit "$fail"
