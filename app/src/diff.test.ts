import { describe, expect, it } from "vitest";
import { unifiedDiff } from "./diff";

describe("unifiedDiff", () => {
  it("is empty when nothing changed", () => {
    expect(unifiedDiff("a\nb\n", "a\nb\n")).toBe("");
  });

  it("shows a changed line with context", () => {
    const before = "# Plan\n\n1. Use jj\n2. Push\n3. Protect main\n";
    const after = "# Plan\n\n1. Use git\n2. Push\n3. Protect main\n";
    expect(unifiedDiff(before, after, "PLAN.md")).toBe(
      ["--- a/PLAN.md", "+++ b/PLAN.md", "@@ -1,5 +1,5 @@", " # Plan", " ", "-1. Use jj", "+1. Use git", " 2. Push", " 3. Protect main"].join("\n"),
    );
  });

  it("splits distant changes into hunks with the right line numbers", () => {
    const before = Array.from({ length: 20 }, (_, i) => `line ${i + 1}`).join("\n");
    const after = before.replace("line 2", "LINE 2").replace("line 18", "line 18\nadded");
    const diff = unifiedDiff(before, after, "x.md", 1);
    expect(diff).toContain("@@ -1,3 +1,3 @@\n line 1\n-line 2\n+LINE 2\n line 3");
    expect(diff).toContain("@@ -18,2 +18,3 @@\n line 18\n+added\n line 19");
  });

  it("handles adding to an empty file and deleting everything", () => {
    expect(unifiedDiff("", "new\n", "a.md")).toContain("+new");
    expect(unifiedDiff("old\n", "", "a.md")).toContain("-old");
  });
});
