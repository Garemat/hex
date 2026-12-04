// Settings described once, as data (docs/UI.md): each simple setting's
// place in settings.toml, page, group, label, help, kind and default. One
// renderer draws them, search filters them, and "Changed from default"
// lists the ones you've changed. Editors that rows can't express
// (themes, shortcuts, tool order, agents, kits…) stay hand-built; they're
// listed in EXTRAS so search still finds them.

/** Docker's cloud sizes, smallest first. */
export type CloudSize = "micro" | "small" | "medium" | "large" | "xl";
export const CLOUD_SIZES: [CloudSize, string][] = [
  ["micro", "micro · 1 vCPU, 2 GB"],
  ["small", "small · 2 vCPU, 4 GB"],
  ["medium", "medium · 4 vCPU, 8 GB"],
  ["large", "large · 8 vCPU, 16 GB"],
  ["xl", "xl · 16 vCPU, 32 GB"],
];

/** How long an idle cloud session runs before it's paused. */
export const CLOUD_IDLE: [string, string][] = [
  ["2", "2 minutes"],
  ["5", "5 minutes"],
  ["10", "10 minutes"],
  ["15", "15 minutes"],
  ["30", "30 minutes"],
  ["0", "Never"],
];

export type Page = "appearance" | "keys" | "gestures" | "layouts" | "assistant" | "agents" | "reviews" | "sandboxes" | "tools" | "usage" | "startup";

export type Kind =
  | { bool: true }
  | { choice: [string, string][] }
  | { number: { min: number; max: number; unit?: string } }
  | { text: { placeholder: string } }
  /** Drawn by a named control in settings.ts (model and tool pickers). */
  | { custom: string };

export type Value = string | number | boolean;

export interface Setting {
  /** Its place in settings.toml, dotted. */
  key: string;
  page: Page;
  group: string;
  label: string;
  /** One line: what it does. */
  help: string;
  kind: Kind;
  /** As in the Rust Settings defaults (app/src-tauri/src/config.rs). */
  default: Value;
  /** `true`, or why it can't be changed right now. */
  when?: () => true | string;
  /** Whether it applies at all, given the other settings (hidden if not). */
  shown?: (settings: Record<string, unknown>) => boolean;
  /** Other settings to change with it (a new provider resets the model). */
  also?: (settings: object, value: Value) => void;
}

/** The assistant's default model per provider. */
export const DEFAULT_MODEL: Record<string, string> = { agent: "", anthropic: "claude-haiku-5-5", openai: "" };
const provider = (s: Record<string, unknown>) => (read(s, "assistant.provider") as string | undefined) ?? "agent";

const WHEN: [string, string][] = [
  ["ask", "Ask each time"],
  ["always", "Always"],
  ["never", "Never"],
];

export const SETTINGS: Setting[] = [
  {
    key: "assistant.provider",
    page: "assistant",
    group: "Assistant",
    label: "Provider",
    help: "An agent tool runs on your own login; the Claude API needs a key; or a server you run (Ollama, LM Studio, vLLM)",
    kind: { choice: [["agent", "An agent tool (your login)"], ["anthropic", "Claude API (API key)"], ["openai", "OpenAI-compatible server"]] },
    default: "agent",
    also: (s, v) => {
      write(s, "assistant.model", DEFAULT_MODEL[String(v)] ?? "");
      write(s, "assistant.base_url", "");
    },
  },
  {
    key: "assistant.tool",
    page: "assistant",
    group: "Assistant",
    label: "Tool",
    help: "Its answers count toward this tool's plan",
    kind: { custom: "assistant-tool" },
    default: "",
    shown: (s) => provider(s) === "agent",
  },
  {
    key: "assistant.model",
    page: "assistant",
    group: "Assistant",
    label: "Model",
    help: "A quick, cheap model is enough for questions about your sessions",
    kind: { custom: "assistant-model" },
    default: "",
  },
  {
    key: "assistant.base_url",
    page: "assistant",
    group: "Assistant",
    label: "Server",
    help: "Leave empty for OpenAI. Ollama: http://host:11434/v1",
    kind: { text: { placeholder: "http://192.168.1.20:11434/v1" } },
    default: "",
    shown: (s) => provider(s) === "openai",
  },
  {
    key: "assistant.confirm",
    page: "assistant",
    group: "Actions",
    label: "Ask before acting",
    help: "The assistant, and MCP clients using hex's tools, wait for you before they start sessions or send messages",
    kind: { choice: [["always", "Ask"], ["never", "Don't ask"]] },
    default: "always",
  },
  {
    key: "assistant.work_folder",
    page: "assistant",
    group: "Actions",
    label: "New projects go in",
    help: "Each new project the assistant starts gets its own git folder here",
    kind: { text: { placeholder: "~/hex/work" } },
    default: "",
  },
  {
    key: "planning.second_pass.when",
    page: "reviews",
    group: "Second opinion on plans",
    label: "When",
    help: "Ask puts a box on the start card, so you decide per piece of work",
    kind: { choice: WHEN },
    default: "ask",
  },
  {
    key: "planning.second_pass.mode",
    page: "reviews",
    group: "Second opinion on plans",
    label: "How",
    help: "A review is cheaper; an independent plan catches more, at about twice the tokens",
    kind: { choice: [["review", "Review the plan"], ["independent", "Plan independently"]] },
    default: "review",
  },
  {
    key: "build.verify.when",
    page: "reviews",
    group: "Verify builds",
    label: "When",
    help: "Ask puts a box on the Build button's card",
    kind: { choice: WHEN },
    default: "ask",
  },
  {
    key: "sandbox.cloud_size",
    page: "sandboxes",
    group: "Docker cloud",
    label: "Size",
    help: "What a cloud session starts at, unless its spell or the cast dialog picks another; billed per second by size",
    kind: { choice: CLOUD_SIZES },
    default: "small",
  },
  {
    key: "sandbox.cloud_idle_minutes",
    page: "sandboxes",
    group: "Docker cloud",
    label: "Pause when idle",
    help: "Stops its sandbox so it isn't billed; your next key starts it again and carries on",
    kind: { choice: CLOUD_IDLE },
    default: 5,
  },
  {
    key: "routing.fallback",
    page: "agents",
    group: "Which tool new work starts on",
    label: "Near a limit",
    help: "Ask puts the switch on the card you already get",
    kind: { choice: [["ask", "Ask"], ["auto", "Switch by itself"], ["never", "Keep the order"]] },
    default: "ask",
  },
  {
    key: "routing.switch_at.5h",
    page: "agents",
    group: "Which tool new work starts on",
    label: "Switch at, 5 hour limit",
    help: "Percent of a tool's 5 hour limit used before new work skips it",
    kind: { number: { min: 1, max: 100, unit: "%" } },
    default: 90,
  },
  {
    key: "routing.switch_at.week",
    page: "agents",
    group: "Which tool new work starts on",
    label: "Switch at, weekly limit",
    help: "Percent of a tool's weekly limit used before new work skips it",
    kind: { number: { min: 1, max: 100, unit: "%" } },
    default: 90,
  },
  {
    key: "routing.reserve",
    page: "agents",
    group: "Which tool new work starts on",
    label: "Reserve for hex's agents",
    help: "The assistant, second opinion and verifier switch this many points earlier, leaving the rest for your sessions",
    kind: { number: { min: 0, max: 50, unit: "%" } },
    default: 15,
  },
  {
    key: "gestures.grid",
    page: "gestures",
    group: "Trackpad",
    label: "Two fingers sideways over the grid",
    help: "Up and down scrolls the terminal",
    kind: { choice: [["sessions", "Sessions"], ["tabs", "Tabs"], ["projects", "Projects"], ["off", "Off"]] },
    default: "sessions",
  },
  {
    key: "gestures.tab_bar",
    page: "gestures",
    group: "Trackpad",
    label: "Two fingers sideways over the tab bar",
    help: "What it steps through",
    kind: { choice: [["sessions", "Sessions"], ["tabs", "Tabs"], ["projects", "Projects"], ["off", "Off"]] },
    default: "tabs",
  },
  {
    key: "gestures.vertical",
    page: "gestures",
    group: "Trackpad",
    label: "Two fingers up or down, holding a key",
    help: "Anywhere in the window, while the key below is held",
    kind: { choice: [["sessions", "Sessions"], ["tabs", "Tabs"], ["projects", "Projects"], ["off", "Off"]] },
    default: "projects",
  },
  {
    key: "gestures.modifier",
    page: "gestures",
    group: "Trackpad",
    label: "Key to hold for up and down",
    help: "Without it, two fingers up and down scroll the terminal",
    kind: { choice: [["alt", "Alt (Option on a Mac)"], ["ctrl", "Ctrl"]] },
    default: "alt",
  },
  {
    key: "gestures.three_sideways",
    page: "gestures",
    group: "Trackpad",
    label: "Three fingers sideways",
    help: "Anywhere. Set it off if your desktop uses these",
    kind: { choice: [["sessions", "Sessions"], ["tabs", "Tabs"], ["projects", "Projects"], ["off", "Off"]] },
    default: "tabs",
    when: () => (typeof navigator !== "undefined" && /Linux/.test(navigator.userAgent)) || "Your system keeps three-finger swipes for itself",
  },
  {
    key: "gestures.three_vertical",
    page: "gestures",
    group: "Trackpad",
    label: "Three fingers up or down",
    help: "Anywhere. Set it off if your desktop uses these",
    kind: { choice: [["sessions", "Sessions"], ["tabs", "Tabs"], ["projects", "Projects"], ["off", "Off"]] },
    default: "off",
    when: () => (typeof navigator !== "undefined" && /Linux/.test(navigator.userAgent)) || "Your system keeps three-finger swipes for itself",
  },
  {
    key: "sandbox.org_kit.ref",
    page: "sandboxes",
    group: "Org sandbox kit",
    label: "Kit",
    help: "Pinned by digest, so what you approve is what's used",
    kind: { text: { placeholder: "docker.io/acme/devbox@sha256:…" } },
    default: "",
  },
  {
    key: "sandbox.org_kit.key",
    page: "sandboxes",
    group: "Org sandbox kit",
    label: "Public key",
    help: "A PEM file, if the kit is signed with a key",
    kind: { text: { placeholder: "~/.config/hex/acme-kit.pub" } },
    default: "",
  },
  {
    key: "sandbox.org_kit.identity",
    page: "sandboxes",
    group: "Org sandbox kit",
    label: "Signer identity",
    help: "For keyless signing: who signed it",
    kind: { text: { placeholder: "https://github.com/acme/kits/.github/workflows/publish.yml@refs/heads/main" } },
    default: "",
  },
  {
    key: "sandbox.org_kit.issuer",
    page: "sandboxes",
    group: "Org sandbox kit",
    label: "Signer issuer",
    help: "For keyless signing: the identity's OIDC issuer",
    kind: { text: { placeholder: "https://token.actions.githubusercontent.com" } },
    default: "",
  },
  {
    key: "usage.footer",
    page: "usage",
    group: "Usage",
    label: "Sidebar usage line",
    help: "Adds up every Claude conversation open in hex: tokens suit a subscription, cost suits an API key",
    kind: { choice: [["tokens", "Token totals"], ["cost", "Cost at API prices"], ["off", "Off"]] },
    default: "tokens",
  },
  {
    key: "usage.limits",
    page: "usage",
    group: "Usage",
    label: "Plan limits in the sidebar",
    help: "How much of each tool's 5 hour and weekly limits you've used; click a row to check now",
    kind: { bool: true },
    default: true,
  },
  {
    key: "links.require_modifier",
    page: "gestures",
    group: "Links",
    label: "Hold Ctrl (Cmd on a Mac) to open links",
    help: "Off: a plain click opens links and files in the terminal",
    kind: { bool: true },
    default: true,
  },
  {
    key: "gestures.swipe_distance",
    page: "gestures",
    group: "Trackpad",
    label: "Swipe distance",
    help: "How far to swipe with two fingers before it switches",
    kind: { number: { min: 60, max: 320, unit: "px" } },
    default: 140,
  },
];

/** The hand-built parts, for search: where they are and what they do. */
export const EXTRAS: { page: Page; group: string; label: string; help: string }[] = [
  { page: "appearance", group: "Theme", label: "Theme", help: "Colours for hex and its terminals; customise a copy" },
  { page: "keys", group: "Shortcuts", label: "Keyboard shortcuts", help: "Add, remove or reset the keys for hex's actions" },
  { page: "gestures", group: "Trackpad", label: "Trackpad gestures", help: "Two and three finger swipes between sessions, tabs and projects" },
  { page: "layouts", group: "Project layouts", label: "Project layouts", help: "Files that open a whole tab of sessions at once" },
  { page: "assistant", group: "Assistant", label: "API key", help: "For the Claude API or a server that needs one; kept in your system keychain" },
  { page: "assistant", group: "Routing", label: "Routing rules", help: "Which tool, team or agent the assistant uses for which kind of work" },
  { page: "agents", group: "Which tool new work starts on", label: "Tool order and plan limits", help: "The order new work tries tools in; switching near a limit; reserve for hex's agents" },
  { page: "agents", group: "Agents", label: "Agents", help: "Planner, builder, researcher, second opinion, verifier and your own: provider, model, effort, instructions" },
  { page: "reviews", group: "Verify builds", label: "Send findings to the builder", help: "Which of blockers, suggestions and nitpicks go back to be fixed" },
  { page: "sandboxes", group: "Instructions for sandboxed agents", label: "Instructions for sandboxed agents", help: "Your own rules for every sandboxed session (sandbox.md), after hex's notes" },
  { page: "sandboxes", group: "Your sandbox kits", label: "Your sandbox kits", help: "Kit folders of your own, for the projects you name" },
  { page: "tools", group: "Custom tools", label: "Custom tools", help: "Agent tools of your own and models on other servers" },
  { page: "startup", group: "Startup", label: "Start hex sessions at login", help: "Starts hexd when you log in, so sessions are back after a reboot" },
  { page: "usage", group: "Usage", label: "Context windows and prices", help: "For models hex doesn't know, in settings.toml" },
];

/** A setting's value in `settings`, by its dotted key. */
export function read(settings: object, key: string): Value | undefined {
  let v: unknown = settings;
  for (const part of key.split(".")) v = (v as Record<string, unknown> | undefined)?.[part];
  return v as Value | undefined;
}

/** Set a setting's value in `settings` (made as needed). */
export function write(settings: object, key: string, value: Value) {
  const parts = key.split(".");
  let o = settings as Record<string, unknown>;
  for (const part of parts.slice(0, -1)) {
    if (typeof o[part] !== "object" || o[part] === null) o[part] = {};
    o = o[part] as Record<string, unknown>;
  }
  o[parts[parts.length - 1]] = value;
}

export function changed(settings: object, s: Setting): boolean {
  const v = read(settings, s.key);
  return v !== undefined && v !== s.default && (s.shown?.(settings as Record<string, unknown>) ?? true);
}

/** The option's name for a value, or the value itself. */
export function shown(s: Setting, v: Value): string {
  if ("choice" in s.kind) return s.kind.choice.find(([x]) => x === String(v))?.[1] ?? String(v);
  if ("bool" in s.kind) return v ? "on" : "off";
  if ("number" in s.kind) return `${v}${s.kind.number.unit ?? ""}`;
  if ("custom" in s.kind) return String(v) || "the default";
  return String(v) || "empty";
}

/** Whether `query`'s words are all in the setting's page, group, label or help. */
export function matches(query: string, ...text: string[]): boolean {
  const hay = text.join(" ").toLowerCase();
  return query
    .toLowerCase()
    .split(/\s+/)
    .filter(Boolean)
    .every((w) => hay.includes(w));
}
