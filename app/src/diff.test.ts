import { describe, expect, it } from "vitest";
import { addedRanges, describeEdit, unifiedDiff } from "./diff";

describe("describeEdit", () => {
  const plan = Array.from({ length: 30 }, (_, i) => `- step ${i + 1}: do a thing in some detail`).join("\n") + "\n";
  it("sends a diff for a small edit", () => {
    const edit = describeEdit(plan, plan.replace("step 4:", "step 4 (first):"), "PLAN.md")!;
    expect(edit.rewrite).toBe(false);
    expect(edit.body).toContain("+- step 4 (first):");
  });
  it("sends the new text when the file was rewritten", () => {
    expect(describeEdit(plan, "# Plan\n\nJust use GitHub.\n", "PLAN.md")).toEqual({ rewrite: true, body: "# Plan\n\nJust use GitHub." });
  });
  it("says nothing changed", () => {
    expect(describeEdit(plan, plan, "PLAN.md")).toBeNull();
  });
});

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

describe("addedRanges", () => {
  const marked = (a: string, b: string) => addedRanges(a, b).map(([s, e]) => b.slice(s, e));
  it("marks added and changed words, not what stayed", () => {
    expect(marked("Use GitHub for hosting.", "Use GitLab for hosting.")).toEqual(["GitLab"]);
    expect(marked("Q: which db?\n", "Q: which db?\nA: Postgres, it's what we run.\n")).toEqual(["A: Postgres, it's what we run."]);
    expect(marked("one two three", "one two three")).toEqual([]);
    expect(marked("keep this", "keep this and add more words")).toEqual(["and add more words"]);
  });
  it("marks nothing for a pure deletion", () => {
    expect(marked("a b c", "a c")).toEqual([]);
  });
});
