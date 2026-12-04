// Builds hexd, hex-hook, hex-git and hex-chat in release mode and puts them where the Tauri
// bundler wants sidecars: src-tauri/binaries/<name>-<target triple>[.exe].
// Used by `npm run bundle` and the release workflow.
//
//   node scripts/sidecars.mjs [--target <triple>]

import { execFileSync } from "node:child_process";
import { copyFileSync, mkdirSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const app = join(dirname(fileURLToPath(import.meta.url)), "..");
const root = join(app, "..");
const i = process.argv.indexOf("--target");
const target =
  (i >= 0 && process.argv[i + 1]) ||
  process.env.TAURI_ENV_TARGET_TRIPLE ||
  /host: (\S+)/.exec(execFileSync("rustc", ["-vV"], { encoding: "utf8" }))[1];
const exe = target.includes("windows") ? ".exe" : "";
const explicit = i >= 0;

const args = ["build", "--release", "--locked", "-p", "hexd", "-p", "hex-hook", "-p", "hex-git", "-p", "hex-chat"];
if (explicit) args.push("--target", target);
execFileSync("cargo", args, { cwd: root, stdio: "inherit" });

const built = explicit ? join(root, "target", target, "release") : join(root, "target", "release");
const out = join(app, "src-tauri", "binaries");
mkdirSync(out, { recursive: true });
for (const name of ["hexd", "hex-hook", "hex-git", "hex-chat"]) {
  copyFileSync(join(built, name + exe), join(out, `${name}-${target}${exe}`));
  console.log(`sidecar: ${name}-${target}${exe}`);
}
