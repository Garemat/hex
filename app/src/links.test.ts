import { describe, expect, it } from "vitest";
import { fileUrlPath, pathCandidates } from "./links";

const texts = (line: string) => pathCandidates(line).map((c) => c.text);

describe("pathCandidates", () => {
  it("finds paths in typical tool output", () => {
    expect(texts("● Write crates/hexd/src/osc.rs")).toEqual(["crates/hexd/src/osc.rs"]);
    expect(texts("error at src/main.ts:42:7, see ./docs and ~/notes/x.md.")).toEqual([
      "src/main.ts:42:7",
      "./docs",
      "~/notes/x.md",
    ]);
    expect(texts("edit README.md and /etc/hosts")).toEqual(["README.md", "/etc/hosts"]);
  });

  it("leaves URLs, numbers and word fragments alone", () => {
    expect(texts("see https://github.com/x/y/blob/main/a.rs now")).toEqual([]);
    expect(texts("v1.2.3 at 12:30, 3/4 done")).toEqual([]);
    expect(texts("foo-bar/baz")).toEqual(["foo-bar/baz"]);
  });

  it("reports string positions", () => {
    const [c] = pathCandidates("  at a/b.ts:3");
    expect(c).toEqual({ text: "a/b.ts:3", start: 5, end: 13 });
  });
});

describe("fileUrlPath", () => {
  it("decodes local file URLs only", () => {
    expect(fileUrlPath("file:///home/me/a%20b.md")).toBe("/home/me/a b.md");
    expect(fileUrlPath("file:///C:/code/x.rs")).toBe("C:/code/x.rs");
    expect(fileUrlPath("file://otherhost/x")).toBeNull();
    expect(fileUrlPath("https://x.dev")).toBeNull();
  });
});
