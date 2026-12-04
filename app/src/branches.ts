// Branch naming for the cast dialog. Pure, so it's unit tested
// (branches.test.ts); hexd re-checks everything with git itself.

import type { BranchInfo } from "./protocol";

/** The user's branch convention; a soft hint, never a block. */
export const CONVENTION = /^(feat|fix|docs|chore|refactor|perf|test|ci|build|style)\/[a-z0-9][a-z0-9-]*$/;

/** Where hexd puts a worktree: next to the main clone, `/` → `-` (mirrors repo::worktree_path). */
export function worktreePath(root: string, branch: string): string {
  const trimmed = root.replace(/[/\\]+$/, "");
  const cut = Math.max(trimmed.lastIndexOf("/"), trimmed.lastIndexOf("\\"));
  const parent = cut > 0 ? trimmed.slice(0, cut) : trimmed;
  const sep = trimmed.includes("\\") && !trimmed.includes("/") ? "\\" : "/";
  return `${parent}${sep}${branch.replace(/[/\\]/g, "-")}`;
}

/** Roughly git's check-ref-format --branch, plus "already exists". */
export function branchProblem(name: string, existing: BranchInfo[]): string | null {
  if (!name) return "Name the new branch.";
  if (/[\s~^:?*[\\]|\.\.|@\{|\/\/|^[-/.]|[/.]$|\.lock$/.test(name)) return `"${name}" isn't a valid branch name.`;
  if (existing.some((b) => b.name === name)) return `${name} already exists. Pick it under Existing branch.`;
  return null;
}

/** The kinds a plan can be (hex_protocol::PLAN_KINDS). */
const KINDS = ["feat", "fix", "docs", "chore", "refactor", "perf", "test", "ci", "build", "style"];

/** A plan's branch: `<kind>/<its title, kebab-cased>`, `feat` when the
 * planner didn't say; `feat/plan` when there's no title to go on. */
export function planBranch(title: string, kind?: string | null): string {
  const type = kind && KINDS.includes(kind) ? kind : "feat";
  const words = title
    .toLowerCase()
    .replace(/^(plan|implementation plan)\s*[:\-–—]\s*/, "")
    .normalize("NFKD")
    .replace(/[^a-z0-9]+/g, " ")
    .trim()
    .split(/\s+/)
    .filter(Boolean);
  let slug = "";
  for (const w of words) {
    const next = slug ? `${slug}-${w}` : w;
    if (next.length > 40) break;
    slug = next;
  }
  return `${type}/${slug || "plan"}`;
}

/** Whether `folder` is the repo's main clone (not one of its worktrees).
 * `/var/home` and `/home` are the same folder on Fedora Atomic. */
export function isMainClone(folder: string, root: string): boolean {
  const norm = (p: string) => p.replace(/[/\\]+$/, "").replace(/^\/var\/home\//, "/home/");
  return norm(folder) === norm(root);
}
