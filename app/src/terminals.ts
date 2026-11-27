// One xterm.js terminal per session, created on first show and kept for the
// life of the session. The grid moves each terminal's host element between
// panes, so switching tabs or rearranging never loses scrollback.

import { Channel, invoke } from "@tauri-apps/api/core";
import { FitAddon } from "@xterm/addon-fit";
import { WebglAddon } from "@xterm/addon-webgl";
import { Terminal, type ITheme } from "@xterm/xterm";
import "@xterm/xterm/css/xterm.css";

export interface View {
  term: Terminal;
  fit: FitAddon;
  /** Host element the grid places inside a pane body. */
  el: HTMLElement;
}

/** Terminal colours from the theme tokens (hex values in style.css). */
function theme(): ITheme {
  const css = getComputedStyle(document.documentElement);
  const v = (name: string) => css.getPropertyValue(name).trim();
  return {
    background: v("--term"),
    foreground: v("--fg"),
    cursor: v("--accent"),
    cursorAccent: v("--term"),
    selectionBackground: v("--select-solid"),
  };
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

  constructor(private onError: (message: string) => void) {}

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

    const view = { term, fit, el };
    this.views.set(id, view);
    this.attach(id, view);
    return view;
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

  retheme() {
    const t = theme();
    for (const v of this.views.values()) v.term.options.theme = t;
  }
}
