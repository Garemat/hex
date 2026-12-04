import { describe, expect, it } from "vitest";
import { shortBuild } from "./build";

describe("shortBuild", () => {
  it("keeps the version and drops the commit or fingerprint", () => {
    expect(shortBuild("0.2.0+3786e00abc")).toBe("0.2.0");
    expect(shortBuild("0.2.1-dev.1a2b3c4d")).toBe("0.2.1-dev");
    expect(shortBuild("")).toBe("(older build)");
  });
});
