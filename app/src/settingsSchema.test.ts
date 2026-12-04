import { describe, expect, it } from "vitest";
import { changed, matches, read, SETTINGS, shown, write } from "./settingsSchema";

describe("the settings registry", () => {
  it("reads and writes a setting by its dotted key", () => {
    const s: Record<string, unknown> = { sandbox: { cloud_idle_minutes: 5 } };
    expect(read(s, "sandbox.cloud_idle_minutes")).toBe(5);
    write(s, "sandbox.cloud_idle_minutes", 15);
    write(s, "planning.second_pass.when", "always");
    expect(read(s, "sandbox.cloud_idle_minutes")).toBe(15);
    expect(read(s, "planning.second_pass.when")).toBe("always");
    expect(read(s, "no.such.key")).toBeUndefined();
  });

  it("knows what's changed from the default", () => {
    const idle = SETTINGS.find((d) => d.key === "sandbox.cloud_idle_minutes")!;
    expect(changed({ sandbox: { cloud_idle_minutes: 5 } }, idle)).toBe(false);
    expect(changed({ sandbox: { cloud_idle_minutes: 15 } }, idle)).toBe(true);
    expect(changed({}, idle)).toBe(false);
    expect(shown(idle, 15)).toBe("15 minutes");
  });

  it("matches every word of a search, anywhere in the setting", () => {
    expect(matches("idle", "Sandboxes", "Docker cloud", "Pause when idle", "")).toBe(true);
    expect(matches("cloud pause", "Sandboxes", "Docker cloud", "Pause when idle", "")).toBe(true);
    expect(matches("cloud tokens", "Sandboxes", "Docker cloud", "Pause when idle", "")).toBe(false);
  });

  it("gives every setting a unique key, and choices that include its default", () => {
    expect(new Set(SETTINGS.map((d) => d.key)).size).toBe(SETTINGS.length);
    for (const d of SETTINGS) {
      if ("choice" in d.kind) expect(d.kind.choice.map(([v]) => v), d.key).toContain(String(d.default));
    }
  });
});
