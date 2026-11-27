import { describe, expect, it } from "vitest";
import { fmtTokens, relativeTo, tokens } from "./tokens";

describe("instruction helpers", () => {
  it("estimates and formats tokens", () => {
    expect(tokens(4000)).toBe(1000);
    expect(fmtTokens(380)).toBe("380");
    expect(fmtTokens(1234)).toBe("1.2k");
    expect(fmtTokens(23456)).toBe("23k");
  });

  it("names files relative to the checkout", () => {
    expect(relativeTo("/r/p/.claude/rules/a.md", "/r/p")).toBe(".claude/rules/a.md");
    expect(relativeTo("/r/p/CLAUDE.md", "/r/p/")).toBe("CLAUDE.md");
    expect(relativeTo("/r/px/CLAUDE.md", "/r/p")).toBeNull();
    expect(relativeTo("/r/p/CLAUDE.md", null)).toBeNull();
  });
});
