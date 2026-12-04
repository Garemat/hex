// Rebindable shortcuts. Combos are strings like "Ctrl+Shift+T" (modifiers
// in the order Ctrl, Alt, Shift, Meta). Pure, unit tested in keys.test.ts.

export type Action =
  | "next_tab"
  | "prev_tab"
  | "next_session"
  | "prev_session"
  | "new_tab"
  | "cast"
  | "copy"
  | "paste"
  | "settings"
  | "instructions"
  | "search"
  | "assistant"
  | "sandboxes";

export const ACTIONS: { id: Action; label: string }[] = [
  { id: "next_tab", label: "Next tab" },
  { id: "prev_tab", label: "Previous tab" },
  { id: "next_session", label: "Next session" },
  { id: "prev_session", label: "Previous session" },
  { id: "new_tab", label: "New empty tab" },
  { id: "cast", label: "Cast a spell" },
  { id: "copy", label: "Copy" },
  { id: "paste", label: "Paste" },
  { id: "settings", label: "Settings" },
  { id: "instructions", label: "Show or hide the instructions panel" },
  { id: "search", label: "Search every session" },
  { id: "assistant", label: "Ask hex about your sessions" },
  { id: "sandboxes", label: "Show or hide the sandboxes list" },
];

/** Work even while typing in a text field. */
export const GLOBAL_ACTIONS: Action[] = ["cast", "settings", "search", "assistant", "sandboxes"];

export type Bindings = Record<Action, string[]>;

export function defaults(mac: boolean): Bindings {
  const cmd = mac ? "Meta" : "Ctrl";
  return {
    next_tab: ["Ctrl+Tab", "Ctrl+PageDown", "Alt+ArrowRight"],
    prev_tab: ["Ctrl+Shift+Tab", "Ctrl+PageUp", "Alt+ArrowLeft"],
    next_session: ["Alt+ArrowDown"],
    prev_session: ["Alt+ArrowUp"],
    new_tab: [`${cmd}+Shift+N`],
    cast: [`${cmd}+Shift+T`],
    copy: [mac ? "Meta+C" : "Ctrl+Shift+C"],
    paste: [mac ? "Meta+V" : "Ctrl+Shift+V"],
    settings: [`${cmd}+,`],
    instructions: [`${cmd}+Shift+M`],
    search: [`${cmd}+Shift+F`],
    assistant: [`${cmd}+Shift+A`],
    sandboxes: [`${cmd}+Shift+D`],
  };
}

const MODIFIER_KEYS = new Set(["Control", "Shift", "Alt", "Meta", "AltGraph", "CapsLock", "OS", "Super", "Hyper"]);
/** Physical keys whose character changes with Shift; named by `code` instead. */
const CODE_CHARS: Record<string, string> = {
  Comma: ",",
  Period: ".",
  Slash: "/",
  Semicolon: ";",
  Quote: "'",
  BracketLeft: "[",
  BracketRight: "]",
  Backslash: "\\",
  Minus: "-",
  Equal: "=",
  Backquote: "`",
};

interface KeyLike {
  key: string;
  code: string;
  ctrlKey: boolean;
  altKey: boolean;
  shiftKey: boolean;
  metaKey: boolean;
}

/** The combo a key event represents, or null for a lone modifier. */
export function comboOf(e: KeyLike): string | null {
  if (MODIFIER_KEYS.has(e.key)) return null;
  let name: string;
  if (e.key.length === 1 && /[a-z]/i.test(e.key)) name = e.key.toUpperCase();
  else if (/^Digit\d$/.test(e.code)) name = e.code.slice(5);
  else if (e.code in CODE_CHARS) name = CODE_CHARS[e.code];
  else if (e.key === " ") name = "Space";
  else name = e.key.length === 1 ? e.key.toUpperCase() : e.key;
  const mods = [e.ctrlKey && "Ctrl", e.altKey && "Alt", e.shiftKey && "Shift", e.metaKey && "Meta"].filter(Boolean);
  return [...mods, name].join("+");
}

const ALIASES: Record<string, string> = {
  control: "Ctrl",
  ctrl: "Ctrl",
  alt: "Alt",
  option: "Alt",
  opt: "Alt",
  shift: "Shift",
  meta: "Meta",
  cmd: "Meta",
  command: "Meta",
  super: "Meta",
  win: "Meta",
  left: "ArrowLeft",
  right: "ArrowRight",
  up: "ArrowUp",
  down: "ArrowDown",
  pgup: "PageUp",
  pgdn: "PageDown",
  pageup: "PageUp",
  pagedown: "PageDown",
  esc: "Escape",
  space: "Space",
  tab: "Tab",
  enter: "Enter",
};
const ORDER = ["Ctrl", "Alt", "Shift", "Meta"];

/** "cmd+shift+t" → "Shift+Meta+T"; null if it has no non-modifier key. */
export function normalize(combo: string): string | null {
  const parts = combo
    .split("+")
    .map((p) => p.trim())
    .filter(Boolean);
  // A trailing "+" means the plus key itself.
  if (combo.trim().endsWith("++") || combo.trim() === "+") parts.push("+");
  const mods = new Set<string>();
  let key: string | null = null;
  for (const p of parts) {
    const a = ALIASES[p.toLowerCase()] ?? p;
    if (ORDER.includes(a)) mods.add(a);
    else key = a.length === 1 ? a.toUpperCase() : a.charAt(0).toUpperCase() + a.slice(1);
  }
  if (!key) return null;
  return [...ORDER.filter((m) => mods.has(m)), key].join("+");
}

/** Defaults with the user's overrides (per action, replacing that action's list). */
/** Old action names still honoured in settings.toml. */
const RENAMED: Partial<Record<Action, string>> = { next_session: "next_project", prev_session: "prev_project" };

export function effective(overrides: Record<string, string[]>, mac: boolean): Bindings {
  const out = defaults(mac);
  for (const a of ACTIONS) {
    const custom = overrides[a.id] ?? overrides[RENAMED[a.id] ?? ""];
    if (custom) out[a.id] = custom.map(normalize).filter((c): c is string => c !== null);
  }
  return out;
}

export function actionFor(e: KeyLike, bindings: Bindings): Action | null {
  const combo = comboOf(e);
  if (!combo) return null;
  for (const a of ACTIONS) if (bindings[a.id].includes(combo)) return a.id;
  return null;
}

/** Combos bound to more than one action. */
export function conflicts(bindings: Bindings): Map<string, Action[]> {
  const by = new Map<string, Action[]>();
  for (const a of ACTIONS) for (const c of bindings[a.id]) by.set(c, [...(by.get(c) ?? []), a.id]);
  return new Map([...by].filter(([, list]) => list.length > 1));
}

/** For display: "Ctrl+Shift+T" → "Ctrl ⇧ T", arrows as glyphs. */
export function pretty(combo: string, mac: boolean): string {
  const glyph: Record<string, string> = {
    Shift: "⇧",
    Meta: mac ? "⌘" : "Super",
    Alt: mac ? "⌥" : "Alt",
    ArrowLeft: "←",
    ArrowRight: "→",
    ArrowUp: "↑",
    ArrowDown: "↓",
  };
  return combo
    .split("+")
    .map((p) => glyph[p] ?? p)
    .join(" ");
}
