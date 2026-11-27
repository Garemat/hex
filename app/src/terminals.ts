// One xterm.js terminal per session, created on first show and kept for the
// life of the session. The grid moves each terminal's host element between
// panes, so switching tabs or rearranging never loses scrollback.

import { Channel, invoke } from "@tauri-apps/api/core";
import { SearchAddon } from "@xterm/addon-search";
import { FitAddon } from "@xterm/addon-fit";
import { WebglAddon } from "@xterm/addon-webgl";
import { Terminal, type ITheme } from "@xterm/xterm";
import "@xterm/xterm/css/xterm.css";
import { type LinkTarget, MOD_LABEL, installLinks, isMarkdown, openOutside, openTarget, revealTarget } from "./termlinks";
import { type MenuItem, openMenu, toast } from "./ui";

export interface View {
  term: Terminal;
  fit: FitAddon;
  search: SearchAddon;
  /** Host element the grid places inside a pane body. */
  el: HTMLElement;
  /** The link under the mouse, for the right-click menu. */
  link: LinkTarget | null;
}

interface TermColors {
  foreground: string | null;
  background: string | null;
  cursor: string | null;
  selection: string | null;
  palette: string[];
}
let colors: TermColors | null = null;
/** From the active theme's [terminal] section (see config.ts). */
export const setTerminalColors = (c: TermColors) => (colors = c);

const ANSI = [
  "black", "red", "green", "yellow", "blue", "magenta", "cyan", "white",
  "brightBlack", "brightRed", "brightGreen", "brightYellow", "brightBlue", "brightMagenta", "brightCyan", "brightWhite",
] as const;

/** Terminal colours: the theme's [terminal] section, else its UI tokens. */
function theme(): ITheme {
  const css = getComputedStyle(document.documentElement);
  const v = (name: string) => css.getPropertyValue(name).trim();
  const t: ITheme = {
    background: colors?.background ?? v("--term"),
    foreground: colors?.foreground ?? v("--fg"),
    cursor: colors?.cursor ?? v("--accent"),
    cursorAccent: colors?.background ?? v("--term"),
    selectionBackground: colors?.selection ?? v("--select-solid"),
  };
  if (colors?.palette.length === 16) ANSI.forEach((name, i) => (t[name] = colors!.palette[i]));
  return t;
}

export class Terminals {
  private views = new Map<string, View>();
  private observer = new ResizeObserver((entries) => {
    for (const e of entries) {
      const id = (e.target as HTMLElement).dataset.session;
      const view = id ? this.views.get(id) : undefined;
      if (view && e.contentRect.width > 0 && e.contentRect.height > 0) view.fit.fit();
    }
  });

  constructor(
    private onError: (message: string) => void,
    /** A session's folder, for resolving relative paths in its output. */
    private cwdOf: (id: string) => string | null,
  ) {}

  has(id: string) {
    return this.views.has(id);
  }

  get(id: string): View {
    const existing = this.views.get(id);
    if (existing) return existing;

    const el = document.createElement("div");
    el.className = "term-host";
    el.dataset.session = id;
    const term = new Terminal({
      allowProposedApi: true,
      cursorBlink: true,
      fontFamily: '"JetBrains Mono", "Cascadia Code", Menlo, "DejaVu Sans Mono", monospace',
      fontSize: 13,
      lineHeight: 1.15,
      scrollback: 10000,
      theme: theme(),
    });
    const fit = new FitAddon();
    term.loadAddon(fit);
    const search = new SearchAddon();
    term.loadAddon(search);
    term.open(el);
    try {
      const webgl = new WebglAddon();
      // The GPU can drop the context (sleep, driver reset); fall back to the DOM renderer.
      webgl.onContextLoss(() => webgl.dispose());
      term.loadAddon(webgl);
    } catch (err) {
      console.warn("WebGL renderer unavailable, using DOM renderer", err);
    }
    term.onData((data) => void invoke("write_input", { session: id, data }).catch(() => {}));
    term.onResize(({ cols, rows }) => void invoke("resize_session", { session: id, cols, rows }).catch(() => {}));
    this.observer.observe(el);

    const view: View = { term, fit, search, el, link: null };
    installLinks(term, { cwd: () => this.cwdOf(id), hovered: (t) => (view.link = t), session: id });
    el.addEventListener("contextmenu", (e) => {
      e.preventDefault();
      this.contextMenu(id, view, e);
    });
    this.views.set(id, view);
    this.attach(id, view);
    return view;
  }

  /** The selected text in a session's terminal, or "". */
  selection(id: string): string {
    return this.views.get(id)?.term.getSelection() ?? "";
  }

  /** Highlight the newest match of `query` in a session's terminal and scroll to it. */
  reveal(id: string, query: string) {
    const view = this.views.get(id);
    if (!view) return;
    view.term.scrollToBottom();
    view.search.clearDecorations();
    view.search.findPrevious(query, {
      caseSensitive: false,
      decorations: {
        matchBackground: "#d9b45e55",
        matchOverviewRuler: "#d9b45e",
        activeMatchBackground: "#d9b45eaa",
        activeMatchColorOverviewRuler: "#d9b45e",
      },
    });
  }

  /** (Re)attach to the daemon's output stream. The daemon replays scrollback first. */
  private attach(id: string, view: View) {
    view.term.reset();
    const onOutput = new Channel<ArrayBuffer | number[]>();
    onOutput.onmessage = (chunk) => view.term.write(new Uint8Array(chunk));
    invoke("attach_session", { session: id, onOutput })
      .then(() => invoke("resize_session", { session: id, cols: view.term.cols, rows: view.term.rows }))
      .catch((err) => this.onError(String(err)));
  }

  /** After a reconnect: reattach the survivors, drop the rest. */
  resync(alive: Set<string>) {
    for (const [id, view] of this.views) {
      if (alive.has(id)) this.attach(id, view);
      else this.dispose(id);
    }
  }

  dispose(id: string) {
    const view = this.views.get(id);
    if (!view) return;
    this.observer.unobserve(view.el);
    view.term.dispose();
    view.el.remove();
    this.views.delete(id);
  }

  /**
   * Call after a terminal's host is put back into the page (tab switch, layout
   * change). xterm doesn't repaint content it rendered while detached, so the
   * pane stays blank until something else triggers a draw.
   */
  revealed(id: string) {
    const view = this.views.get(id);
    if (!view) return;
    requestAnimationFrame(() => {
      if (!view.el.isConnected) return;
      view.fit.fit();
      view.term.clearTextureAtlas();
      view.term.refresh(0, view.term.rows - 1);
    });
  }

  focus(id: string) {
    const view = this.views.get(id);
    if (!view) return;
    requestAnimationFrame(() => {
      if (view.el.isConnected) {
        view.fit.fit();
        view.term.focus();
      }
    });
  }

  /** Copy the selection; returns false if there was nothing selected. */
  async copy(id: string): Promise<boolean> {
    const text = this.views.get(id)?.term.getSelection();
    if (!text) return false;
    await invoke("clipboard_write", { text }).catch((e) => toast(`Couldn't copy: ${e}`));
    return true;
  }

  /** Paste the clipboard (bracketed, so shells and agents see it as a paste). */
  async paste(id: string) {
    const view = this.views.get(id);
    if (!view) return;
    try {
      const text = await invoke<string>("clipboard_read");
      if (text) view.term.paste(text);
    } catch (e) {
      toast(`Couldn't paste: ${e}`);
    }
  }

  private contextMenu(id: string, view: View, e: MouseEvent) {
    const { term, link } = view;
    const items: MenuItem[] = [];
    if (link) {
      const noun = link.kind === "url" ? "link" : "file";
      items.push({ label: isMarkdown(link) ? "Open in hex" : `Open ${noun}`, run: () => openTarget(link, id) });
      if (isMarkdown(link)) items.push({ label: "Open in its app", run: () => openOutside(link) });
      if (link.kind === "path") items.push({ label: "Reveal in file manager", run: () => revealTarget(link) });
      items.push({
        label: `Copy ${link.kind === "url" ? "link" : "path"}`,
        run: () => void invoke("clipboard_write", { text: link.target }).catch((err) => toast(String(err))),
      });
    }
    const keys = MOD_LABEL === "Cmd" ? ["Cmd C", "Cmd V"] : ["Ctrl ⇧ C", "Ctrl ⇧ V"];
    items.push(
      { label: "Copy", hint: keys[0], run: () => void this.copy(id), disabled: !term.hasSelection() },
      { label: "Paste", hint: keys[1], run: () => void this.paste(id) },
      { label: "Select all", run: () => term.selectAll() },
      { label: "Clear scrollback", run: () => term.clear() },
    );
    openMenu({ x: e.clientX, y: e.clientY }, items);
  }

  retheme() {
    const t = theme();
    for (const v of this.views.values()) v.term.options.theme = t;
  }
}
