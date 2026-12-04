// Small DOM and formatting helpers shared by the views.

import { invoke } from "@tauri-apps/api/core";
import type { SessionInfo } from "./protocol";
import { contextWindow, modelLabel } from "./models";
import { fmtTokens, usageSummary } from "./tokens";

/** Without a transcript to read, assume Claude's default 5 minute cache. */
export const CACHE_TTL_MS = 5 * 60 * 1000;

const HEX = "12,2 20.66,7 20.66,17 12,22 3.34,17 3.34,7";

type Attrs = Record<string, string | number | boolean | null | undefined>;
type Child = Node | string | null | undefined | false;

/** `h("div.row.focused", {title: "x"}, child, …)`: a tiny element builder. */
export function h<K extends keyof HTMLElementTagNameMap>(
  spec: K | `${K}.${string}`,
  attrs: Attrs = {},
  ...children: Child[]
): HTMLElementTagNameMap[K] {
  const [tag, ...classes] = spec.split(".");
  const el = document.createElement(tag as K);
  if (classes.length) el.className = classes.join(" ");
  for (const [k, v] of Object.entries(attrs)) {
    if (v === null || v === undefined || v === false) continue;
    el.setAttribute(k, v === true ? "" : String(v));
  }
  for (const c of children) if (c) el.append(c);
  return el;
}

const SVG = "http://www.w3.org/2000/svg";
function svg(cls: string, ...polys: [string, Attrs?][]): SVGSVGElement {
  const s = document.createElementNS(SVG, "svg");
  s.setAttribute("viewBox", "0 0 24 24");
  s.setAttribute("aria-hidden", "true");
  s.setAttribute("class", cls);
  for (const [c, attrs = {}] of polys) {
    const p = document.createElementNS(SVG, "polygon");
    p.setAttribute("points", HEX);
    p.setAttribute("class", c);
    for (const [k, v] of Object.entries(attrs)) p.setAttribute(k, String(v));
    s.append(p);
  }
  return s;
}

/** The small filled hexagon that marks a state. */
export const hexmark = () => svg("hexmark", ["m"]);

export type StateKey = "working" | "attention" | "idle" | "starting" | "untracked" | "exited";

export function stateKey(s: SessionInfo): StateKey {
  // Stopped at a limit it won't get past by itself: it needs you.
  if (atLimit(s) && !s.limit?.waits) return "attention";
  switch (s.state.kind) {
    case "needs_attention":
      return "attention";
    default:
      return s.state.kind;
  }
}

/** Most urgent first; used for tab and group headers. */
export const URGENCY: StateKey[] = ["attention", "working", "starting", "idle", "untracked", "exited"];
export function worst(list: SessionInfo[]): StateKey {
  let best = URGENCY.length - 1;
  for (const s of list) best = Math.min(best, URGENCY.indexOf(stateKey(s)));
  return URGENCY[best];
}

export function fmtDuration(ms: number): string {
  const s = Math.max(0, Math.floor(ms / 1000));
  if (s < 60) return `${s}s`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m}m ${String(s % 60).padStart(2, "0")}s`;
  return `${Math.floor(m / 60)}h ${m % 60}m`;
}

/** Stopped at a plan limit (and not working or gone since). */
const atLimit = (s: SessionInfo) => !!s.limit && s.state.kind !== "working" && s.state.kind !== "exited";

const clock = (ms: number) => {
  const at = new Date(ms);
  const soon = ms - Date.now() < 20 * 3600_000;
  return soon ? at.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" }) : at.toLocaleString([], { weekday: "short", hour: "2-digit", minute: "2-digit" });
};

/** "At its 5h limit · resets 15:40", "Waits for the 5h reset · 15:40". */
export function limitText(s: SessionInfo, now = Date.now()): string | null {
  const l = s.limit;
  if (!l || !atLimit(s)) return null;
  const when = l.resets_ms ? clock(l.resets_ms) : l.resets;
  const past = l.resets_ms !== null && now >= l.resets_ms;
  switch (l.kind.type) {
    case "spend":
      return "Out of credits";
    case "model":
      return `${capitalise(l.kind.model)} limit · switch model`;
    case "window": {
      const w = l.kind.window ? `${l.kind.window} ` : "";
      if (past) return l.waits ? `${capitalise(w)}limit reset · continuing` : `${capitalise(w)}limit reset · continue it`;
      if (l.waits) return `Waits for the ${w}reset${when ? ` · ${when}` : ""}`;
      return `At its ${w}limit${when ? ` · resets ${when}` : ""}`;
    }
  }
}

/** The tool's own words and what happens next, for a tooltip. */
export function limitTitle(s: SessionInfo): string | undefined {
  const l = s.limit;
  if (!l || !atLimit(s)) return undefined;
  const next =
    l.kind.type === "spend"
      ? "Waiting won't help: add credits, or hand the work to another tool."
      : l.kind.type === "model"
        ? "Another model of the same tool can carry on."
        : l.waits
          ? "It continues by itself at the reset."
          : "It won't continue by itself: continue it after the reset, or hand it over.";
  return `${l.message}\n\n${next}`;
}

export function stateText(s: SessionInfo, now = Date.now()): string {
  const limit = limitText(s, now);
  if (limit) return limit;
  const t = fmtDuration(now - s.state_since_ms);
  switch (s.state.kind) {
    case "working":
      return `Working · ${t}`;
    case "needs_attention":
      return `${capitalise(s.state.reason ?? "Needs you")} · ${t}`;
    case "idle":
      return `Idle · ${t}`;
    case "starting":
      return "Starting…";
    case "exited":
      return s.state.code === null || s.state.code === 0 ? "Exited" : `Exited (${s.state.code})`;
    default:
      return s.spell === "shell" ? "Shell" : s.spell;
  }
}

const capitalise = (t: string) => t.charAt(0).toUpperCase() + t.slice(1);

let home: string | null = null;
export const setHome = (dir: string | null) => (home = dir?.replace(/\/+$/, "") ?? null);
/** `/home/me/x` → `~/x`. */
export function tilde(path: string | null | undefined): string {
  if (!path) return "";
  if (home && (path === home || path.startsWith(home + "/"))) return "~" + path.slice(home.length);
  return path;
}
export const basename = (path: string | null | undefined) => (path ?? "").replace(/\/+$/, "").split(/[/\\]/).pop() ?? "";

/** What to call a session in one line: its branch, else its folder, else its title. */
/** Branches that say nothing about the work on them. */
const GENERIC_BRANCH = /^(main|master|trunk|develop|dev)$/;

/** Where a session is: its branch (or folder). */
export function sessionPlace(s: SessionInfo): string {
  return s.repo?.branch ?? (s.repo ? "detached" : basename(s.cwd) || s.title);
}

/**
 * What to call a session: the name you gave it (/rename), else a feature
 * branch's name, else, on main and the like, the agent's own title for the
 * conversation, else the branch.
 */
export function sessionLabel(s: SessionInfo): string {
  const place = sessionPlace(s);
  if (s.name) return s.name;
  if (s.summary && (!s.repo?.branch || GENERIC_BRANCH.test(place))) return s.summary;
  return place;
}
export const projectName = (s: SessionInfo) => s.repo?.name ?? "No repo";

export interface Cache {
  frac: number;
  cold: boolean;
  text: string;
}
export function cacheOf(s: SessionInfo, now = Date.now()): Cache | null {
  if (s.state.kind === "exited") return null;
  // The transcript knows the last request and its cache lifetime; otherwise
  // fall back to the last activity hex saw and a 5 minute cache.
  const u = s.usage;
  const from = u && u.last_request_ms > 0 ? u.last_request_ms : s.last_activity_ms;
  const ttl = u && u.last_request_ms > 0 ? u.cache_ttl_ms : CACHE_TTL_MS;
  // A tool that doesn't say how long its cache lives (Codex): no timer
  // rather than a made-up one.
  if (from === null || ttl <= 0) return null;
  const left = from + ttl - now;
  const frac = Math.max(0, Math.min(1, left / ttl));
  let text = "cold";
  if (left > 0) {
    text =
      left >= 10 * 60_000
        ? `${Math.ceil(left / 60_000)}m`
        : `${Math.floor(left / 60_000)}:${String(Math.floor((left % 60_000) / 1000)).padStart(2, "0")}`;
  }
  return { frac, cold: left <= 0, text };
}

/** Fresh → late through the theme's own colours (mixing in OKLCH passes through amber). */
export const cacheColor = (frac: number) =>
  `color-mix(in oklch, var(--cache-fresh) ${Math.round(frac * 100)}%, var(--cache-late))`;

/** The model the conversation last used, e.g. "Opus 5.5". */
export function modelChip(s: SessionInfo): HTMLElement | null {
  const model = s.usage?.model;
  if (!model || s.state.kind === "exited") return null;
  return h("span.model", { title: `${model} (as of the last reply)` }, modelLabel(model));
}

/** How full the conversation's context window is: "273k" and a small bar. */
export function contextChip(s: SessionInfo): HTMLElement | null {
  if (!s.usage || s.state.kind === "exited") return null;
  const used = s.usage.context_tokens;
  const window = s.usage.context_window ?? contextWindow(s.usage.model);
  const frac = Math.min(1, used / window);
  const pct = Math.round(frac * 100);
  const fill = h("span.fill");
  fill.style.width = `${Math.max(2, pct)}%`;
  fill.style.background = cacheColor(1 - frac);
  const title = `${used.toLocaleString("en-US")} of ${window.toLocaleString("en-US")} tokens (${pct}%)\n\n${usageSummary(s.usage)}`;
  return h("span.ctx", { title, role: "meter", "aria-valuenow": pct, "aria-valuemin": 0, "aria-valuemax": 100, "aria-label": "Context used" }, fmtTokens(used), h("span.bar", {}, fill), h("span.u", {}, `${pct}%`));
}

/** The hexagon cache timer. Kept up to date by `updateCache`. */
export function cacheRing(s: SessionInfo): HTMLElement | null {
  const c = cacheOf(s);
  if (!c) return null;
  const title = s.usage
    ? `Prompt cache time left\n\n${usageSummary(s.usage)}`
    : "Prompt cache time left (assumes a 5 minute cache until the transcript is read)";
  const el = h("span.cache", { "data-cache": s.id, title });
  el.append(svg("ring", ["track"], ["fill", { pathLength: 100 }]), h("span.t"));
  updateCache(el, c);
  return el;
}

export function updateCache(el: HTMLElement, c: Cache) {
  el.classList.toggle("cold", c.cold);
  el.style.color = c.cold || c.frac >= 0.35 ? "" : cacheColor(c.frac);
  const fill = el.querySelector<SVGElement>(".fill");
  if (fill) {
    fill.style.strokeDashoffset = String(100 * (1 - c.frac));
    fill.style.stroke = cacheColor(c.frac);
  }
  const t = el.querySelector(".t");
  if (t) t.textContent = c.text;
}

/* ---------- context menu ---------- */

export interface MenuItem {
  label: string;
  /** Shortcut shown on the right. */
  hint?: string;
  run: () => void;
  danger?: boolean;
  disabled?: boolean;
  /** Ask first: the first click shows this instead and keeps the menu open; a second click runs it. */
  confirm?: string;
}

let openMenuEl: HTMLElement | null = null;
export function closeMenu() {
  openMenuEl?.remove();
  openMenuEl = null;
}
document.addEventListener("pointerdown", (e) => {
  if (openMenuEl && !openMenuEl.contains(e.target as Node)) closeMenu();
});
document.addEventListener("keydown", (e) => {
  if (e.key === "Escape") closeMenu();
});

/** Show a menu at (x, y), or anchored under `anchor`. Items may be a custom element. */
export function openMenu(at: { x: number; y: number } | HTMLElement, items: (MenuItem | HTMLElement)[]) {
  closeMenu();
  const menu = h("div.menu", { role: "menu" });
  for (const item of items) {
    if (item instanceof HTMLElement) {
      menu.append(item);
      continue;
    }
    const b = h(
      `button.menu-item${item.danger ? ".danger" : ""}`,
      { type: "button", role: "menuitem", disabled: item.disabled },
      h("span", {}, item.label),
      item.hint ? h("kbd", {}, item.hint) : null,
    );
    let armed = false;
    b.addEventListener("click", () => {
      if (item.confirm && !armed) {
        armed = true;
        b.classList.add("armed");
        b.querySelector("span")!.textContent = item.confirm;
        return;
      }
      closeMenu();
      item.run();
    });
    menu.append(b);
  }
  document.body.append(menu);
  const r = at instanceof HTMLElement ? at.getBoundingClientRect() : null;
  const x = r ? r.left : (at as { x: number }).x;
  const y = r ? r.bottom + 4 : (at as { y: number }).y;
  menu.style.left = `${Math.max(8, Math.min(x, innerWidth - menu.offsetWidth - 8))}px`;
  menu.style.top = `${Math.max(8, Math.min(y, innerHeight - menu.offsetHeight - 8))}px`;
  openMenuEl = menu;
  menu.querySelector<HTMLElement>("button:not([disabled])")?.focus();
}

/* ---------- toast ---------- */

let toastTimer: number | undefined;
/**
 * A short message at the bottom. Longer ones (errors, mostly) stay longer,
 * can be selected, and have Copy and close buttons; hovering keeps any open.
 */
/** Say something briefly at the bottom of the window; `action` adds a
 * button (Undo) that runs it and closes the toast. */
export function toast(message: string, action?: { label: string; run: () => void }) {
  let el = document.getElementById("toast");
  if (!el) {
    el = h("div.toast", { id: "toast", role: "status" });
    el.addEventListener("pointerenter", () => clearTimeout(toastTimer));
    el.addEventListener("pointerleave", () => hideSoon(4000));
    document.body.append(el);
  }
  const long = message.length > 60;
  const text = h("span.toast-text", {}, message);
  if (long) {
    const copy = h("button.toast-btn", { type: "button" }, "Copy");
    copy.addEventListener("click", () => {
      void invoke("clipboard_write", { text: message }).then(
        () => (copy.textContent = "Copied"),
        () => (copy.textContent = "Couldn't copy"),
      );
    });
    const close = h("button.toast-btn", { type: "button", "aria-label": "Dismiss" }, "×");
    close.addEventListener("click", () => (el!.hidden = true));
    el.replaceChildren(text, copy, close);
  } else {
    el.replaceChildren(text);
  }
  if (action) {
    const b = h("button.toast-btn", { type: "button" }, action.label);
    b.addEventListener("click", () => {
      el!.hidden = true;
      action.run();
    });
    el.append(b);
  }
  el.hidden = false;
  hideSoon(long ? 12000 : action ? 6000 : 2600);
}

function hideSoon(ms: number) {
  clearTimeout(toastTimer);
  toastTimer = window.setTimeout(() => {
    const el = document.getElementById("toast");
    if (el) el.hidden = true;
  }, ms);
}
