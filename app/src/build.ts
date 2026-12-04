/** A build id as people read it: `0.2.0+3786e00abc` → `0.2.0`, `0.2.0-dev.1a2b3c4d` → `0.2.0-dev`. */
export function shortBuild(build: string): string {
  if (!build) return "(older build)";
  return build.replace(/\+.*$/, "").replace(/^(.*-dev)\..*$/, "$1");
}
