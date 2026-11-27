import { describe, expect, it } from "vitest";
import { actionFor, comboOf, conflicts, defaults, effective, normalize, pretty } from "./keys";

const ev = (key: string, code: string, mods: Partial<Record<"ctrlKey" | "altKey" | "shiftKey" | "metaKey", boolean>> = {}) => ({
  key,
  code,
  ctrlKey: false,
  altKey: false,
  shiftKey: false,
  metaKey: false,
  ...mods,
});

describe("keys", () => {
  it("names events consistently", () => {
    expect(comboOf(ev("T", "KeyT", { ctrlKey: true, shiftKey: true }))).toBe("Ctrl+Shift+T");
    expect(comboOf(ev("ArrowRight", "ArrowRight", { altKey: true }))).toBe("Alt+ArrowRight");
    expect(comboOf(ev("<", "Comma", { ctrlKey: true, shiftKey: true }))).toBe("Ctrl+Shift+,");
    expect(comboOf(ev("¡", "Digit1", { altKey: true }))).toBe("Alt+1");
    expect(comboOf(ev("Shift", "ShiftLeft", { shiftKey: true }))).toBeNull();
  });

  it("normalises what people type in settings.toml", () => {
    expect(normalize("cmd+shift+t")).toBe("Shift+Meta+T");
    expect(normalize("Shift + Ctrl + pgdn")).toBe("Ctrl+Shift+PageDown");
    expect(normalize("alt+right")).toBe("Alt+ArrowRight");
    expect(normalize("ctrl+")).toBeNull();
  });

  it("applies overrides per action and finds actions", () => {
    const b = effective({ next_tab: ["alt+l"] }, false);
    expect(b.next_tab).toEqual(["Alt+L"]);
    expect(b.prev_tab).toEqual(defaults(false).prev_tab);
    expect(actionFor(ev("l", "KeyL", { altKey: true }), b)).toBe("next_tab");
    expect(actionFor(ev("Tab", "Tab", { ctrlKey: true }), b)).toBeNull();
    expect(actionFor(ev("C", "KeyC", { ctrlKey: true, shiftKey: true }), b)).toBe("copy");
  });

  it("uses Cmd on macOS and reports conflicts", () => {
    expect(defaults(true).copy).toEqual(["Meta+C"]);
    expect(conflicts(defaults(false)).size).toBe(0);
    const clash = effective({ cast: ["Ctrl+Tab"] }, false);
    expect(conflicts(clash).get("Ctrl+Tab")).toEqual(["next_tab", "cast"]);
  });

  it("pretty-prints", () => {
    expect(pretty("Ctrl+Shift+ArrowRight", false)).toBe("Ctrl ⇧ →");
    expect(pretty("Shift+Meta+T", true)).toBe("⇧ ⌘ T");
  });
});
