import { describe, expect, it } from "vitest";
import { formatQuery, group, highlight, parseQuery } from "./searchtext";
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

describe("search filters", () => {
  it("reads leading filters", () => {
    expect(parseQuery("Me: Hello Claude")).toEqual({ text: "Hello Claude", sources: ["you"], project: null, branch: null });
    expect(parseQuery("claude: output")).toMatchObject({ text: "output", sources: ["agent"] });
    expect(parseQuery("in:lunachron me: claude: calendar")).toEqual({ text: "calendar", sources: ["you", "agent"], project: "lunachron", branch: null });
    expect(parseQuery('project:"my app" branch:fix/sync term: panic')).toMatchObject({ text: "panic", project: "my app", branch: "fix/sync", sources: ["terminal"] });
  });
  it("leaves ordinary text alone", () => {
    expect(parseQuery("error: not found").text).toBe("error: not found");
    expect(parseQuery("look for me: here").text).toBe("look for me: here");
    expect(parseQuery("https://example.com").text).toBe("https://example.com");
    expect(parseQuery("project: lunachron").text).toBe("project: lunachron");
  });
  it("round-trips through formatQuery", () => {
    const q = parseQuery('in:"my app" me: hello there');
    expect(formatQuery(q)).toBe('in:"my app" me: hello there');
    expect(parseQuery(formatQuery(q))).toEqual(q);
  });
});
