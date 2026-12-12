import { describe, expect, it } from "vitest";
import { classifyLink, fileUrlPath, pathCandidates, shownMatchesTarget } from "./links";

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

describe("file URLs that name another computer", () => {
  it("are not local paths, whatever the slashes", () => {
    expect(fileUrlPath("file://attacker.example/share/x.exe")).toBeNull();
    expect(fileUrlPath("file:////attacker.example/share/x.exe")).toBeNull();
    expect(fileUrlPath("file:///%5C%5Cattacker.example%5Cshare%5Cx")).toBeNull();
    expect(fileUrlPath("file://localhost/home/me/a.md")).toBe("/home/me/a.md");
  });
});

describe("pathCandidates and UNC-looking text", () => {
  it("never offers //host/share as a path to look up", () => {
    expect(texts("copied to //attacker.example/share/x.rs")).toEqual([]);
    expect(texts("see src/a.rs and //host/x/y.rs")).toEqual(["src/a.rs"]);
  });
});

describe("classifyLink", () => {
  it("opens web, mail and local file links", () => {
    expect(classifyLink("https://example.com/a")).toEqual({ kind: "url", target: "https://example.com/a" });
    expect(classifyLink("mailto:a@b.c")).toEqual({ kind: "url", target: "mailto:a@b.c" });
    expect(classifyLink("file:///home/me/a%20b.md")).toEqual({ kind: "path", target: "/home/me/a b.md" });
  });

  it("blocks another computer's files and every other scheme, saying why", () => {
    const blocked = (u: string) => {
      const l = classifyLink(u);
      return l.kind === "blocked" ? l.reason : null;
    };
    expect(blocked("file://attacker.example/share/x.exe")).toMatch(/another computer/);
    expect(blocked("file:////attacker.example/share/x")).toMatch(/another computer/);
    expect(blocked("file:/etc/passwd")).toMatch(/another computer/);
    expect(blocked("ssh://host")).toBe("a ssh: link");
    expect(blocked("vscode://file/x")).toBe("a vscode: link");
    expect(blocked("javascript:alert(1)")).toBe("a javascript: link");
    expect(blocked("/just/a/path")).toBe("a link hex doesn't recognise");
  });
});

describe("shownMatchesTarget", () => {
  it("accepts links whose text is part of where they go", () => {
    expect(shownMatchesTarget("src/main.rs", "/home/me/proj/src/main.rs")).toBe(true);
    expect(shownMatchesTarget("src/main.rs:42:7", "/home/me/proj/src/main.rs")).toBe(true);
    expect(shownMatchesTarget("https://example.com/a", "https://example.com/a")).toBe(true);
    expect(shownMatchesTarget("example.com", "https://example.com/a")).toBe(true);
    expect(shownMatchesTarget("a b.md", "/home/me/a b.md")).toBe(true);
  });

  it("flags text that says one thing and goes somewhere else", () => {
    expect(shownMatchesTarget("src/main.rs", "https://attacker.example/x.exe")).toBe(false);
    expect(shownMatchesTarget("docs", "https://attacker.example/")).toBe(false);
    expect(shownMatchesTarget("", "https://x.dev")).toBe(false);
  });
});
