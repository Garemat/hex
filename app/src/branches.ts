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
