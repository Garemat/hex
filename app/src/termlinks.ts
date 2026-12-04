// Clickable links in terminals: web URLs, OSC 8 hyperlinks (Claude Code
// prints these for files and URLs) and file paths that exist, relative ones
// resolved against the session's folder. Ctrl+click (Cmd on macOS) opens.

import { invoke } from "@tauri-apps/api/core";
import { WebLinksAddon } from "@xterm/addon-web-links";
import type { IBufferLine, ILink, ILinkProvider, Terminal } from "@xterm/xterm";
import { fileUrlPath, pathCandidates } from "./links";
import { h, toast } from "./ui";

export interface LinkTarget {
  kind: "url" | "path";
  /** A URL, or an absolute path. */
  target: string;
}

const isMac = navigator.platform.toLowerCase().includes("mac");
export const MOD_LABEL = isMac ? "Cmd" : "Ctrl";
const modHeld = (e: MouseEvent) => (isMac ? e.metaKey : e.ctrlKey);
let requireModifier = true;
/** Settings → "Hold Ctrl to open links". */
export const setLinksRequireModifier = (on: boolean) => (requireModifier = on);

/** Normalise: local file URLs become paths so they open with the right app. */
function target(url: string): LinkTarget {
  const path = fileUrlPath(url);
  return path ? { kind: "path", target: path } : { kind: "url", target: url };
}

/** Opens markdown files in a pane in hex (set by main.ts). */
let docOpener: ((path: string, session: string | null) => void) | null = null;
export const setDocOpener = (open: typeof docOpener) => (docOpener = open);
export const isMarkdown = (t: LinkTarget) => t.kind === "path" && /\.(md|markdown)$/i.test(t.target);

/** Open a link: markdown files in a pane beside `session`, the rest in their app. */
export function openTarget(t: LinkTarget, session: string | null = null) {
  if (isMarkdown(t) && docOpener) return docOpener(t.target, session);
  openOutside(t);
}

/** Open with the system's app for it. */
export function openOutside(t: LinkTarget) {
  const cmd = t.kind === "url" ? invoke("open_url", { url: t.target }) : invoke("open_path", { path: t.target });
  cmd.catch((e) => toast(String(e)));
}

export function revealTarget(t: LinkTarget) {
  invoke("reveal_path", { path: t.target }).catch((e) => toast(String(e)));
}

/* ---------- hover hint ---------- */

let hint: HTMLElement | null = null;
function showHint(e: MouseEvent, t: LinkTarget) {
  hint ??= document.body.appendChild(h("div.link-hint", { role: "tooltip" }));
  const how = requireModifier ? `${MOD_LABEL}+click` : "Click";
  hint.textContent = `${how} to open ${t.kind === "url" ? "link" : "file"} · right-click for more`;
  hint.style.transform = `translate(${e.clientX + 12}px, ${e.clientY + 16}px)`;
  hint.hidden = false;
}
function hideHint() {
  if (hint) hint.hidden = true;
}

/* ---------- path resolution (cached; checks the filesystem in Rust) ---------- */

const CACHE_HIT_MS = 60_000;
const CACHE_MISS_MS = 5_000;
const cache = new Map<string, { at: number; path: string | null }>();

async function resolve(base: string | null, candidates: string[]): Promise<(string | null)[]> {
  const now = Date.now();
  const key = (c: string) => `${base ?? ""}\0${c}`;
  const fresh = (e?: { at: number; path: string | null }) => e && now - e.at < (e.path ? CACHE_HIT_MS : CACHE_MISS_MS);
  const missing = candidates.filter((c) => !fresh(cache.get(key(c))));
  if (missing.length) {
    const found = await invoke<(string | null)[]>("resolve_paths", { base, candidates: missing }).catch(() => missing.map(() => null));
    missing.forEach((c, i) => cache.set(key(c), { at: now, path: found[i] }));
    if (cache.size > 2000) cache.clear();
  }
  return candidates.map((c) => cache.get(key(c))?.path ?? null);
}

/** A line's text plus, for each string index, its 0-based cell column. */
function lineText(line: IBufferLine): { text: string; cols: number[] } {
  let text = "";
  const cols: number[] = [];
  for (let x = 0; x < line.length; x++) {
    const cell = line.getCell(x);
    if (!cell || cell.getWidth() === 0) continue; // right half of a wide char
    const chars = cell.getChars() || " ";
    for (let i = 0; i < chars.length; i++) cols.push(x);
    text += chars;
  }
  return { text, cols };
}

/* ---------- wiring ---------- */

export interface LinkHooks {
  /** The session's folder, for relative paths. */
  cwd: () => string | null;
  /** The link under the mouse (for the right-click menu), or null. */
  hovered: (t: LinkTarget | null) => void;
  /** The session the terminal belongs to. */
  session: string;
}

export function installLinks(term: Terminal, hooks: LinkHooks) {
  const activate = (e: MouseEvent, t: LinkTarget) => {
    if (!requireModifier || modHeld(e)) openTarget(t, hooks.session);
  };
  const hover = (e: MouseEvent, t: LinkTarget) => {
    hooks.hovered(t);
    showHint(e, t);
  };
  const leave = () => {
    hooks.hovered(null);
    hideHint();
  };

  // OSC 8 hyperlinks.
  term.options.linkHandler = {
    allowNonHttpProtocols: true,
    activate: (e, uri) => activate(e, target(uri)),
    hover: (e, uri) => hover(e, target(uri)),
    leave,
  };
  // Plain-text URLs.
  term.loadAddon(
    new WebLinksAddon((e, uri) => activate(e, target(uri)), {
      hover: (e, uri) => hover(e, target(uri)),
      leave,
    }),
  );
  // File paths.
  const provider: ILinkProvider = {
    provideLinks(y, callback) {
      const line = term.buffer.active.getLine(y - 1);
      if (!line) return callback(undefined);
      const { text, cols } = lineText(line);
      const candidates = pathCandidates(text);
      if (!candidates.length) return callback(undefined);
      void resolve(hooks.cwd(), candidates.map((c) => c.text)).then((paths) => {
        const links: ILink[] = [];
        candidates.forEach((c, i) => {
          const path = paths[i];
          if (!path) return;
          const t: LinkTarget = { kind: "path", target: path };
          links.push({
            text: c.text,
            range: { start: { x: cols[c.start] + 1, y }, end: { x: cols[c.end - 1] + 1, y } },
            decorations: { underline: true, pointerCursor: true },
            activate: (e) => activate(e, t),
            hover: (e) => hover(e, t),
            leave,
          });
        });
        callback(links.length ? links : undefined);
      });
    },
  };
  term.registerLinkProvider(provider);
}
