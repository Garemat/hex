#!/usr/bin/env bash
# Fails unless ASSETS (one asset name per line) includes the checksums and the
# SBOMs every release ships alongside the installers. Used on a draft release
# before it goes live (check-release.sh) and by the release rehearsal.
#
# Usage: check-extras.sh ASSETS_FILE
set -euo pipefail
assets=${1:?usage: check-extras.sh ASSETS_FILE}
fail=0
for name in SHA256SUMS hex-rust.cdx.json hex-npm.cdx.json; do
  grep -Fxq "$name" "$assets" || { echo "::error::the release has no $name"; fail=1; }
done
[ "$fail" = 0 ] && echo "Checksums and SBOMs are present."
exit "$fail"
