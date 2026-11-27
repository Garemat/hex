import { describe, expect, it } from "vitest";
import { CONVENTION, branchProblem, worktreePath } from "./branches";

const existing = [{ name: "main", worktree: "/h/hex/hex", last_commit_ms: null }];

describe("branches", () => {
  it("puts worktrees next to the main clone", () => {
    expect(worktreePath("/h/hex/hex", "feat/cast-dialog")).toBe("/h/hex/feat-cast-dialog");
    expect(worktreePath("/h/kwin-spaces/", "fix/x")).toBe("/h/fix-x");
    expect(worktreePath("C:\\code\\hex", "feat/x")).toBe("C:\\code\\feat-x");
  });

  it("flags bad and taken names", () => {
    expect(branchProblem("", existing)).toMatch(/Name/);
    expect(branchProblem("main", existing)).toMatch(/already exists/);
    for (const bad of ["a..b", "has space", "-x", "x/", "x.lock", "a//b", "a:b"]) {
      expect(branchProblem(bad, existing), bad).toMatch(/isn't a valid/);
    }
    expect(branchProblem("feat/cast-dialog", existing)).toBeNull();
    expect(branchProblem("Some_Branch.2", existing)).toBeNull();
  });

  it("knows the convention", () => {
    expect(CONVENTION.test("feat/cast-dialog")).toBe(true);
    expect(CONVENTION.test("cast-dialog")).toBe(false);
  });
});
