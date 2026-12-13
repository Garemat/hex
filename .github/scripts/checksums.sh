#!/usr/bin/env bash
# Writes NAME in DIR: the SHA-256 of every installer and update signature
# there, in `sha256sum -c` format. The file itself is left out.
#
# Usage: checksums.sh DIR [NAME]    (NAME defaults to SHA256SUMS)
set -euo pipefail
dir=${1:?usage: checksums.sh DIR [NAME]}
name=${2:-SHA256SUMS}
cd "$dir"
shopt -s nullglob
files=(*.AppImage *.deb *.rpm *.msi *-setup.exe *.dmg *.app.tar.gz *.sig *.cdx.json)
[ "${#files[@]}" -gt 0 ] || { echo "::error::nothing to checksum in $dir"; exit 1; }
sha256sum "${files[@]}" > "$name"
cat "$name"
