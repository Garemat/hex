#!/usr/bin/env bash
# Prints the updater's latest.json for TAG, from the signed artifacts in DIR.
# With an existing latest.json for the same version (macOS is added after
# Linux and Windows), its platforms are kept and the ones in DIR are added.
# The platform keys match what tauri-action wrote.
#
# Usage: manifest.sh TAG DIR [EXISTING_JSON]
set -euo pipefail
tag=${1:?usage: manifest.sh TAG DIR [EXISTING_JSON]}
dir=${2:?usage: manifest.sh TAG DIR [EXISTING_JSON]}
existing=${3:-}
version=${tag#v}
repo=${GITHUB_REPOSITORY:-Garemat/hex}

out=$(jq -n --arg v "$version" --arg d "$(date -u +%Y-%m-%dT%H:%M:%S.000Z)" \
  '{version: $v, notes: "", pub_date: $d, platforms: {}}')
if [ -n "$existing" ] && [ -s "$existing" ] &&
  [ "$(jq -r .version "$existing")" = "$version" ]; then
  out=$(cat "$existing")
fi

# glob in DIR | platform keys it serves
rules=(
  '*_amd64.AppImage|linux-x86_64 linux-x86_64-appimage'
  '*_amd64.deb|linux-x86_64-deb'
  '*.x86_64.rpm|linux-x86_64-rpm'
  '*_x64_en-US.msi|windows-x86_64 windows-x86_64-msi'
  '*_x64-setup.exe|windows-x86_64-nsis'
  '*_aarch64.app.tar.gz|darwin-aarch64 darwin-aarch64-app'
)
shopt -s nullglob
for rule in "${rules[@]}"; do
  for f in "$dir"/${rule%%|*}; do
    [ -s "$f.sig" ] || { echo "::error::$f has no signature" >&2; exit 1; }
    url="https://github.com/$repo/releases/download/$tag/$(basename "$f")"
    sig=$(tr -d '\n' < "$f.sig")
    for key in ${rule#*|}; do
      out=$(jq --arg k "$key" --arg u "$url" --arg s "$sig" \
        '.platforms[$k] = {signature: $s, url: $u}' <<<"$out")
    done
  done
done
printf '%s\n' "$out"
