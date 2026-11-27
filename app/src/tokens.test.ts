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

describe("usage text", () => {
  it("formats millions", () => {
    expect(fmtTokens(90_328_593)).toBe("90.3M");
    expect(fmtTokens(1_223_901)).toBe("1.22M");
  });
  it("summarises usage for hover text", async () => {
    const { usageSummary } = await import("./tokens");
    const text = usageSummary({ model: "claude-opus-5-5", context_tokens: 272895, input_tokens: 754, output_tokens: 613528, cache_read_tokens: 90328593, cache_write_tokens: 1223901, requests: 352, cache_ttl_ms: 3_600_000 });
    expect(text).toContain("Context: 272,895 tokens · claude-opus-5-5");
    expect(text).toContain("352 requests");
    expect(text).toContain("lasts 1 hour");
  });
});
