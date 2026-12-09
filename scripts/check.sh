#!/usr/bin/env bash
# The checks CI runs (.github/workflows/ci.yml), in the same order. Run this
# before committing or pushing: a change that passes here passes CI.
#
#   scripts/check.sh          everything
#   scripts/check.sh rust     formatting, clippy, Rust tests
#   scripts/check.sh web      frontend typecheck, build, tests
#
# Needs the toolchains in AGENTS.md (a distrobox or a sandbox kit has them)
# and `npm ci` already run in app/.
set -euo pipefail

cd "$(dirname "$0")/.."

# Run from a hex session, hexd's tests would inherit that session's id and
# socket, and hexd (which forgets them at startup) would then ignore the
# socket each test gives it. Tests mustn't talk to the hex they run under.
unset HEX_SESSION_ID HEX_SOCKET

what="${1:-all}"
case "$what" in
  all | rust | web) ;;
  *)
    echo "usage: scripts/check.sh [all|rust|web]" >&2
    exit 2
    ;;
esac

step() { printf '\n==> %s\n' "$*"; }

if [ "$what" = all ] || [ "$what" = web ]; then
  if [ ! -d app/node_modules ]; then
    echo "app/node_modules is missing: run 'npm ci' in app/ first" >&2
    exit 1
  fi
  step "frontend typecheck and build"
  (cd app && npm run build)
  step "frontend tests"
  (cd app && npm test)
fi

if [ "$what" = all ] || [ "$what" = rust ]; then
  step "rust formatting"
  cargo fmt --all --check
  step "clippy"
  cargo clippy --workspace --all-targets --locked -- -D warnings
  step "rust tests"
  cargo test --workspace --locked
fi

printf '\nAll checks passed.\n'
