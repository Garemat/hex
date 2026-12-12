#!/usr/bin/env bash
# Fails unless TAG's release has a complete update manifest: the right
# version, every Linux and Windows platform hex's updater looks up, a
# signature for each, and every URL pointing at an asset of the release.
# Run before a draft goes live. Needs GH_TOKEN and gh.
#
# Usage: check-release.sh TAG
set -euo pipefail
tag=${1:?usage: check-release.sh TAG}
repo=${GITHUB_REPOSITORY:?GITHUB_REPOSITORY is not set}
tmp=$(mktemp -d)

gh release download "$tag" --repo "$repo" --dir "$tmp" -p latest.json
assets=$(gh release view "$tag" --repo "$repo" --json assets -q '.assets[].name')

fail=0
[ "$(jq -r .version "$tmp/latest.json")" = "${tag#v}" ] ||
  { echo "::error::latest.json is not for $tag"; fail=1; }

for key in linux-x86_64 linux-x86_64-appimage linux-x86_64-deb linux-x86_64-rpm \
  windows-x86_64 windows-x86_64-msi windows-x86_64-nsis; do
  entry=$(jq -c --arg k "$key" '.platforms[$k] // empty' "$tmp/latest.json")
  [ -n "$entry" ] || { echo "::error::latest.json has no $key"; fail=1; continue; }
  [ "$(jq -r .signature <<<"$entry" | wc -c)" -gt 100 ] ||
    { echo "::error::$key has no signature"; fail=1; }
  name=$(jq -r .url <<<"$entry" | sed 's|.*/||')
  grep -Fxq "$name" <<<"$assets" || { echo "::error::$key points at $name, which is not in the release"; fail=1; }
  grep -Fxq "$name.sig" <<<"$assets" || { echo "::error::$name has no .sig in the release"; fail=1; }
done

[ "$fail" = 0 ] && echo "Update manifest for $tag looks complete."
exit "$fail"
