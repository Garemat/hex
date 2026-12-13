#!/usr/bin/env bash
# Tests check-kit.sh: it passes on the real kit and fails on each kind of drift.
set -uo pipefail
here=$(cd "$(dirname "$0")" && pwd)
kit="$here/../../.hex/sandbox"
tmp=$(mktemp -d)
fail=0

expect() { # WANT DESCRIPTION CMD...
  want=$1; desc=$2; shift 2
  "$@" >/dev/null 2>&1; got=$?
  if { [ "$want" = pass ] && [ "$got" = 0 ]; } || { [ "$want" = fail ] && [ "$got" != 0 ]; }; then
    echo "ok   $desc"
  else
    echo "FAIL $desc (exit $got, wanted $want)"; fail=1
  fi
}

sed 's/^\( *- "rust@\)[^"]*/\10.0.1/' "$kit/hex-dev.yaml" > "$tmp/rust.yaml"
sed 's/^\( *- "node@\)[^"]*/\10.0.1/' "$kit/hex-dev.yaml" > "$tmp/node.yaml"
sed 's/^FROM node:[0-9.]*/FROM node:0.0.1/' "$kit/hex-dev.dockerfile" > "$tmp/node.dockerfile"
: > "$tmp/empty"

expect pass "the real kit matches"            "$here/check-kit.sh"
expect fail "provides rust differs"           "$here/check-kit.sh" "$tmp/rust.yaml" "$kit/hex-dev.dockerfile"
expect fail "provides node differs"           "$here/check-kit.sh" "$tmp/node.yaml" "$kit/hex-dev.dockerfile"
expect fail "the image's node pin differs"    "$here/check-kit.sh" "$kit/hex-dev.yaml" "$tmp/node.dockerfile"
expect fail "empty files (nothing to compare)" "$here/check-kit.sh" "$tmp/empty" "$tmp/empty"

rm -rf "$tmp"
exit "$fail"
