import { describe, expect, it } from "vitest";
import { contextWindow, costOf, fmtUsd, lookup, modelLabel } from "./models";

describe("models", () => {
  it("shortens model ids", () => {
    expect(modelLabel("claude-opus-5-5")).toBe("Opus 5.5");
    expect(modelLabel("claude-sonnet-5")).toBe("Sonnet 5");
    expect(modelLabel("claude-haiku-4-5-20251001")).toBe("Haiku 4.5");
    expect(modelLabel("claude-opus-5-5[1m]")).toBe("Opus 5.5");
    expect(modelLabel("qwen3-coder")).toBe("qwen3-coder");
  });

  it("finds the longest matching prefix, settings winning", () => {
    expect(lookup("claude-opus-5-5", { "claude-opus-5": 1, "claude-opus-5-5": 2 })).toBe(2);
    expect(lookup("claude-opus-5", { "claude-opus-5": 1 }, { "claude-opus-5": 3 })).toBe(3);
    expect(lookup("gpt", { claude: 1 })).toBeUndefined();
  });

  it("knows context windows", () => {
    expect(contextWindow("claude-opus-5-5")).toBe(1_000_000);
    expect(contextWindow("claude-haiku-4-5-20251001")).toBe(200_000);
    expect(contextWindow("claude-haiku-4-5[1m]")).toBe(1_000_000);
    expect(contextWindow("local-model", { local: 32_000 })).toBe(32_000);
    expect(contextWindow(null)).toBe(200_000);
  });

  it("prices usage by model and cache bucket", () => {
    const usage = [
      { model: "claude-opus-5-5", input_tokens: 1_000_000, output_tokens: 1_000_000, cache_read_tokens: 1_000_000, cache_write_5m_tokens: 1_000_000, cache_write_1h_tokens: 1_000_000 },
      { model: "mystery", input_tokens: 5, output_tokens: 5, cache_read_tokens: 0, cache_write_5m_tokens: 0, cache_write_1h_tokens: 0 },
    ];
    // 4 + 20 + 0.2 + 5 (1.25×) + 8 (2×)
    const { usd, unpriced } = costOf(usage);
    expect(usd).toBeCloseTo(37.2);
    expect(unpriced).toEqual(["mystery"]);
    expect(costOf(usage, { mystery: { input: 1_000_000, output: 0 } }).usd).toBeCloseTo(42.2);
    expect(fmtUsd(3.456)).toBe("$3.46");
    expect(fmtUsd(1234.5)).toBe("$1,235");
  });
});
