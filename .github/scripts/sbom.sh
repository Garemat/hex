#!/usr/bin/env bash
# Writes CycloneDX SBOMs for hex's dependencies into DIR:
#   hex-rust.cdx.json  every crate in Cargo.lock (from `cargo metadata`)
#   hex-npm.cdx.json   the frontend's production npm dependencies
# Reads only lockfiles and manifests (no build scripts run), so it is safe in
# any job. The Rust list is every locked crate, a superset of what ships
# (it includes build-only and dev-only crates).
#
# Usage: sbom.sh DIR
set -euo pipefail
dir=${1:?usage: sbom.sh DIR}
root=$(cd "$(dirname "$0")/../.." && pwd)
mkdir -p "$dir"
version=$(sed -n 's/^version = "\([^"]*\)".*/\1/p' "$root/Cargo.toml" | head -1)

cargo metadata --locked --format-version 1 --manifest-path "$root/Cargo.toml" |
  jq --arg v "$version" '
    def purl: "pkg:cargo/\(.name)@\(.version)";
    {
      bomFormat: "CycloneDX", specVersion: "1.5", version: 1,
      metadata: { component: { type: "application", name: "hex", version: $v } },
      components: [ .packages[] | select(.source != null) | {
        type: "library", name: .name, version: .version, purl: purl,
        "bom-ref": purl,
        licenses: (if .license then [{expression: .license}] else [] end)
      } ] | unique_by(."bom-ref")
    }' > "$dir/hex-rust.cdx.json"

(cd "$root/app" && npm sbom --sbom-format cyclonedx --omit dev --package-lock-only) > "$dir/hex-npm.cdx.json"

for f in "$dir"/hex-rust.cdx.json "$dir"/hex-npm.cdx.json; do
  n=$(jq '.components | length' "$f")
  [ "$n" -gt 0 ] || { echo "::error::$f has no components"; exit 1; }
  echo "$(basename "$f"): $n components"
done
