#!/usr/bin/env bash
# Fails unless TAG's release has a complete update manifest (see
# check-manifest.sh). Run before a draft goes live. Needs GH_TOKEN and gh.
#
# Usage: check-release.sh TAG
set -euo pipefail
tag=${1:?usage: check-release.sh TAG}
repo=${GITHUB_REPOSITORY:?GITHUB_REPOSITORY is not set}
here=$(cd "$(dirname "$0")" && pwd)
tmp=$(mktemp -d)

gh release download "$tag" --repo "$repo" --dir "$tmp" -p latest.json
gh release view "$tag" --repo "$repo" --json assets -q '.assets[].name' > "$tmp/assets"
"$here/check-manifest.sh" "$tmp/latest.json" "${tag#v}" "$tmp/assets"
"$here/check-extras.sh" "$tmp/assets"
