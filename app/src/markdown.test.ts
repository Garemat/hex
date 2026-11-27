import { describe, expect, it } from "vitest";
import { splitFrontMatter } from "./markdown";

describe("front matter", () => {
  it("splits it from the body", () => {
    expect(splitFrontMatter("---\npaths:\n  - src/**\n---\n# Rule\n")).toEqual({ front: "paths:\n  - src/**", body: "# Rule\n" });
  });
  it("leaves plain markdown alone", () => {
    expect(splitFrontMatter("# Title\n---\n")).toEqual({ front: null, body: "# Title\n---\n" });
  });
});
