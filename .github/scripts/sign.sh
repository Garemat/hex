#!/usr/bin/env bash
# Signs the updater artifacts in DIR with the Tauri updater key, writing a
# <file>.sig beside each. Runs only in the signing job, the one place the key
# exists. TAURI_SIGNING_PRIVATE_KEY (and _PASSWORD) come from the environment.
#
# Usage: sign.sh DIR
set -euo pipefail
dir=${1:?usage: sign.sh DIR}
: "${TAURI_SIGNING_PRIVATE_KEY:?the updater signing key is not set}"

# The CLI comes from the repo's lockfile, installed without running any
# package's install scripts, so no dependency code runs while the key is set.
cli="$(cd "$(dirname "$0")/../.." && pwd)/app/node_modules/.bin/tauri"
[ -x "$cli" ] || { echo "::error::run 'npm ci --ignore-scripts' in app/ first"; exit 1; }

shopt -s nullglob
n=0
for f in "$dir"/*.AppImage "$dir"/*.deb "$dir"/*.rpm "$dir"/*.msi "$dir"/*-setup.exe "$dir"/*.app.tar.gz; do
  rm -f "$f.sig"
  "$cli" signer sign "$f"
  [ -s "$f.sig" ] || { echo "::error::no signature written for $f"; exit 1; }
  n=$((n + 1))
done
[ "$n" -gt 0 ] || { echo "::error::nothing to sign in $dir"; exit 1; }

# The build job is untrusted input: only the installers we expect go on the
# release, so anything else it left in the folder stops the run.
for f in "$dir"/*; do
  case "$f" in
    *.sig | *.cdx.json | *.AppImage | *.deb | *.rpm | *.msi | *-setup.exe | *.app.tar.gz | *.dmg) ;;
    *) echo "::error::unexpected file in $dir: $(basename "$f")"; exit 1 ;;
  esac
done
echo "Signed $n file(s)."
