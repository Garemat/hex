#!/usr/bin/env bash
# Fails if the versions the sandbox kit says it provides (hex-dev.yaml) differ
# from the ones its image pins (the FROM lines in hex-dev.dockerfile). Dependabot
# bumps the FROM lines and knows nothing of `provides`, so a bump fails this
# until a person updates the YAML (which agents are told, so it must be true).
#
# Usage: check-kit.sh [YAML DOCKERFILE]
set -euo pipefail
root=$(cd "$(dirname "$0")/../.." && pwd)
yaml=${1:-$root/.hex/sandbox/hex-dev.yaml}
dockerfile=${2:-$root/.hex/sandbox/hex-dev.dockerfile}

fail=0
for tool in rust node; do
  # `FROM rust:1.100.0-slim-trixie AS rust` -> 1.100.0
  pinned=$(sed -n "s/^FROM $tool:\([0-9][0-9.]*\).*/\1/p" "$dockerfile" | head -1)
  # `  - "rust@1.100.0"` -> 1.100.0
  claimed=$(sed -n "s/^ *- \"$tool@\([^\"]*\)\".*/\1/p" "$yaml" | head -1)
  if [ -z "$pinned" ] || [ -z "$claimed" ]; then
    echo "::error::can't find $tool in both $(basename "$dockerfile") (FROM $tool:<version>) and $(basename "$yaml") (provides $tool@<version>)"
    fail=1
  elif [ "$pinned" != "$claimed" ]; then
    echo "::error::the image pins $tool $pinned but hex-dev.yaml says it provides $tool@$claimed: update \`provides\`"
    fail=1
  fi
done
[ "$fail" = 0 ] && echo "The kit's provides match its image pins."
exit "$fail"
