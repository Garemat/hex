#!/usr/bin/env bash
# Fails unless a latest.json is complete for VERSION: the right version,
# every Linux and Windows platform hex's updater looks up, a signature for
# each, and every URL (and its .sig) naming a file in ASSETS, a file with one
# asset name per line. Used on a draft release before it goes live
# (check-release.sh) and by the release rehearsal.
#
# Usage: check-manifest.sh LATEST_JSON VERSION ASSETS_FILE
set -euo pipefail
manifest=${1:?usage: check-manifest.sh LATEST_JSON VERSION ASSETS_FILE}
version=${2:?usage: check-manifest.sh LATEST_JSON VERSION ASSETS_FILE}
assets=${3:?usage: check-manifest.sh LATEST_JSON VERSION ASSETS_FILE}

fail=0
[ "$(jq -r .version "$manifest")" = "$version" ] ||
  { echo "::error::latest.json is for $(jq -r .version "$manifest"), not $version"; fail=1; }

for key in linux-x86_64 linux-x86_64-appimage linux-x86_64-deb linux-x86_64-rpm \
  windows-x86_64 windows-x86_64-msi windows-x86_64-nsis; do
  entry=$(jq -c --arg k "$key" '.platforms[$k] // empty' "$manifest")
  [ -n "$entry" ] || { echo "::error::latest.json has no $key"; fail=1; continue; }
  [ "$(jq -r .signature <<<"$entry" | wc -c)" -gt 100 ] ||
    { echo "::error::$key has no signature"; fail=1; }
  name=$(jq -r .url <<<"$entry" | sed 's|.*/||')
  grep -Fxq "$name" "$assets" || { echo "::error::$key points at $name, which is not among the assets"; fail=1; }
  grep -Fxq "$name.sig" "$assets" || { echo "::error::$name has no .sig among the assets"; fail=1; }
done

[ "$fail" = 0 ] && echo "Update manifest for $version looks complete."
exit "$fail"
