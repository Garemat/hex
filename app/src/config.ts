// Themes and settings, loaded from the config folder (see config.rs) and
// reloaded whenever a file there changes.

import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { type Bindings, effective } from "./keys";
import { type Price, overrides as usageOverrides } from "./models";
import { setLinksRequireModifier } from "./termlinks";
import { setTerminalColors } from "./terminals";

export interface TerminalColors {
  foreground: string | null;
  background: string | null;
  cursor: string | null;
  selection: string | null;
  palette: string[];
}

export interface Theme {
  id: string;
  name: string;
  kind: "dark" | "light";
  builtin: boolean;
  path: string | null;
  /** CSS custom property (no `--`) → colour. */
  colors: Record<string, string>;
  terminal: TerminalColors;
}

export interface ProjectLayout {
  id: string;
  name: string;
  project: string;
  /** single | columns | main-stack | grid-2x2 */
  shape: string;
  panes: { spell: string; branch: string | null }[];
  path: string;
}

/** What a swipe steps through. "Next" is down the sidebar or right along the tabs. */
export type Nav = "sessions" | "tabs" | "projects" | "off";
export type GestureId = "grid" | "tab_bar" | "vertical" | "three_sideways" | "three_vertical";

export interface Gestures extends Record<GestureId, Nav> {
  modifier: "alt" | "ctrl";
  /** Gesture ids whose direction is flipped. */
  reverse: string[];
  swipe_distance: number;
}

export interface Settings {
  theme: string;
  /** The agent tool used when none is named; empty for the first installed. */
  default_tool: string;
  keys: Record<string, string[]>;
  gestures: Gestures;
  links: { require_modifier: boolean };
  usage: {
    /** What the sidebar's usage line adds up: tokens, cost at API prices, or nothing. */
    footer: "tokens" | "cost" | "off";
    /** Show each tool's plan limits (5 hour, weekly) in the sidebar. */
    limits: boolean;
    context_windows: Record<string, number>;
    prices: Record<string, Price>;
  };
  assistant: AssistantSettings;
  planning: { second_pass: SecondPass };
  build: { verify: Verify };
  routing: Routing;
  /** Docker sandboxes: the size a cloud session starts at when its spell
   * names none, and the minutes it sits idle before it's paused (0 never). */
  sandbox: { cloud_size: CloudSize; cloud_idle_minutes: number; org_kit?: OrgKit; kits?: OwnKit[] };
}

/** One of your own sandbox kits: a folder on this machine, used for the
 * projects inside `folders` (none: everywhere). */
export interface OwnKit {
  path: string;
  folders?: string[];
}

/** The org's signed sandbox kit, beneath every project's (docs/KITS.md). */
export interface OrgKit {
  /** Pinned by digest: registry/repo@sha256:… */
  ref?: string;
  /** A PEM public key file, or the keyless signer's identity and issuer. */
  key?: string;
  identity?: string;
  issuer?: string;
  /** By project folder: "off", or another reference. */
  projects?: Record<string, string>;
}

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

/** Which tool new work starts on, by order and plan limits. */
export interface Routing {
  /** Tool ids, most preferred first. Empty: default_tool, then the rest. */
  order: string[];
  /** Near a limit: a choice on the card, switch by itself, or keep the order. */
  fallback: "ask" | "auto" | "never";
  /** Percent used at which a tool counts as near its limit, per window ("5h", "week"). */
  switch_at: Record<string, number>;
  /** hex's own agents switch this much earlier. */
  reserve: number;
  tools?: Record<string, { switch_at: Record<string, number> }>;
}

/** The verifier agent checks a finished build. hexd reads this. */
export interface Verify {
  when: "always" | "ask" | "never";
  /** Findings sent straight to the builder, by tag. */
  fix: ("blocker" | "suggestion" | "nitpick")[];
}

/** A second model from another provider looks at a team's plan. hexd reads this. */
export interface SecondPass {
  when: "always" | "ask" | "never";
  mode: "review" | "independent";
}

/** Who answers the assistant: an agent tool with your login, the Claude API, or any OpenAI-compatible server. */
export type Provider = "agent" | "anthropic" | "openai";

export interface AssistantSettings {
  provider: Provider;
  /** For "agent": the tool ("claude", "codex"); empty for the default tool. */
  tool: string;
  /** Empty, for "agent": the tool's own pick for the assistant. */
  model: string;
  /** The server; empty for the provider's own. */
  base_url: string;
  /** The user has been told what the assistant reads and sends. */
  acknowledged: boolean;
  /** Whether the assistant's actions wait for approval. hexd reads this. */
  confirm: "always" | "never";
  /** Where new projects go; empty for ~/hex/work. hexd reads this. */
  work_folder: string;
  /** How to start new work: the assistant picks the first rule that fits. */
  routes: Route[];
}

/** For work like `when`, start `spell` (as `team`, on `model`); empty fields use the defaults. */
export interface Route {
  when: string;
  /** Empty for the default agent tool. */
  spell: string;
  team: string;
  /** One of hex's agents (instead of a team), which picks the model. */
  agent?: string;
  model: string;
}

export const DEFAULT_ROUTES: Route[] = [
  { when: "Planning: a new project, a large feature, or anything with open design questions", spell: "", team: "plan", agent: "", model: "" },
  { when: "Building something planned or sizeable (several steps or files)", spell: "", team: "build", agent: "", model: "" },
  // The builder agent: Sonnet on Claude Code, its own pick on other tools.
  { when: "A small, specific change or fix", spell: "", team: "", agent: "builder", model: "" },
];

export const isMac = navigator.platform.toLowerCase().includes("mac");
export const isWindows = navigator.platform.toLowerCase().startsWith("win");
/** Only Linux hands three-finger swipes to apps. */
export const isLinux = !isMac && !isWindows;

export const DEFAULT_SETTINGS: Settings = {
  theme: "graphite",
  default_tool: "",
  sandbox: { cloud_size: "small", cloud_idle_minutes: 5 },
  keys: {},
  gestures: {
    grid: "sessions",
    tab_bar: "tabs",
    vertical: "projects",
    modifier: "alt",
    three_sideways: "tabs",
    three_vertical: "off",
    reverse: [],
    swipe_distance: 140,
  },
  links: { require_modifier: true },
  usage: { footer: "tokens", limits: true, context_windows: {}, prices: {} },
  assistant: { provider: "agent", tool: "", model: "", base_url: "", acknowledged: false, confirm: "always", work_folder: "", routes: DEFAULT_ROUTES },
  planning: { second_pass: { when: "ask", mode: "review" } },
  build: { verify: { when: "ask", fix: ["blocker", "suggestion"] } },
  routing: { order: [], fallback: "ask", switch_at: { "5h": 90, week: 90 }, reserve: 15 },
};

export const config = {
  settings: structuredClone(DEFAULT_SETTINGS),
  bindings: effective({}, isMac) as Bindings,
  themes: [] as Theme[],
  layouts: [] as ProjectLayout[],
  layoutsDir: null as string | null,
  /** Problems with the user's theme or settings files. */
  problems: [] as string[],
  themesDir: null as string | null,
  settingsPath: null as string | null,
};

const listeners = new Set<() => void>();
/** Called after config (re)loads or changes. */
export const onConfigChange = (f: () => void) => listeners.add(f);
const notify = () => listeners.forEach((f) => f());

export function currentTheme(): Theme | undefined {
  return config.themes.find((t) => t.id === config.settings.theme) ?? config.themes.find((t) => t.id === "graphite");
}

function apply() {
  config.bindings = effective(config.settings.keys, isMac);
  setLinksRequireModifier(config.settings.links.require_modifier);
  usageOverrides.windows = config.settings.usage.context_windows;
  usageOverrides.prices = config.settings.usage.prices;
  const theme = currentTheme();
  if (theme) {
    const root = document.documentElement;
    for (const [k, v] of Object.entries(theme.colors)) root.style.setProperty(`--${k}`, v);
    root.style.colorScheme = theme.kind;
    setTerminalColors(theme.terminal);
  }
  notify();
}

export async function loadConfig() {
  const [themes, loaded, layouts] = await Promise.all([
    invoke<{ themes: Theme[]; problems: string[]; dir: string | null }>("list_themes"),
    invoke<{ settings: Settings; problem: string | null; path: string | null }>("get_settings"),
    invoke<{ layouts: ProjectLayout[]; problems: string[]; dir: string | null }>("list_layouts"),
  ]);
  config.layouts = layouts.layouts;
  config.layoutsDir = layouts.dir;
  config.themes = themes.themes;
  config.themesDir = themes.dir;
  // Fill any section missing from an older backend with defaults.
  const d = structuredClone(DEFAULT_SETTINGS);
  const got = loaded.settings as Partial<Settings>;
  config.settings = {
    ...d,
    ...got,
    gestures: { ...d.gestures, ...got.gestures },
    links: { ...d.links, ...got.links },
    usage: { ...d.usage, ...got.usage },
    assistant: { ...d.assistant, ...got.assistant },
    planning: { second_pass: { ...d.planning.second_pass, ...got.planning?.second_pass } },
    build: { verify: { ...d.build.verify, ...got.build?.verify } },
  };
  config.settingsPath = loaded.path;
  config.problems = [...(loaded.problem ? [loaded.problem] : []), ...themes.problems, ...layouts.problems];
  apply();
}

/** Change settings: applies at once, saves to settings.toml. */
export async function updateSettings(change: (s: Settings) => void) {
  const next = structuredClone(config.settings);
  change(next);
  config.settings = next;
  apply();
  await invoke("set_settings", { settings: next });
}

let reloadTimer: number | undefined;
export async function watchConfig() {
  await listen("hex://config-changed", () => {
    clearTimeout(reloadTimer);
    reloadTimer = window.setTimeout(() => void loadConfig().catch(console.error), 150);
  });
}
