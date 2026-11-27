import { describe, expect, it } from "vitest";
import { group, highlight } from "./searchtext";
import type { SearchHit } from "./protocol";

const hit = (session: string, text: string): SearchHit => ({ session, source: "terminal", lines_ago: 0, time_ms: null, text, at: 0 });

describe("search", () => {
  it("highlights by character, not byte", () => {
    expect(highlight("日本 lunachron x", 3, 9)).toEqual(["日本 ", "lunachron", " x"]);
  });
  it("groups hits by session in first-seen order", () => {
    const g = group([hit("a", "1"), hit("b", "2"), hit("a", "3")]);
    expect([...g.keys()]).toEqual(["a", "b"]);
    expect(g.get("a")!.map((h) => h.text)).toEqual(["1", "3"]);
  });
});
