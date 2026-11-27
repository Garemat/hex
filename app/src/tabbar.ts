// Layout tabs above the grid. Double-click (or right-click → Rename) to
// rename; + opens a tab from a grid preset.

import type { App } from "./app";
import { type Preset, panes } from "./layout";
import type { SessionInfo } from "./protocol";
import { invoke } from "@tauri-apps/api/core";
import { config } from "./config";
import { openProjectLayout } from "./projectlayout";
import { closeMenu, h, hexmark, openMenu, tilde, toast, worst } from "./ui";

/** Tab being renamed, and the text typed so far (survives re-renders). */
let editing: { id: string; draft: string } | null = null;
/** Our own double-click detection: the first click may re-render the tab bar. */
let lastClick = { id: "", at: 0 };
const DOUBLE_CLICK_MS = 450;

const SHAPES: [Preset, string][] = [
  ["single", "Single"],
  ["columns", "Columns"],
  ["stack", "Main + stack"],
  ["quad", "2 × 2"],
];
const RECTS: Record<Preset, number[][]> = {
  single: [[1, 1, 34, 22]],
  columns: [[1, 1, 16.5, 22], [18.5, 1, 16.5, 22]],
  stack: [[1, 1, 16.5, 22], [18.5, 1, 16.5, 10.5], [18.5, 12.5, 16.5, 10.5]],
  quad: [[1, 1, 16.5, 10.5], [18.5, 1, 16.5, 10.5], [1, 12.5, 16.5, 10.5], [18.5, 12.5, 16.5, 10.5]],
};

export function renderTabs(el: HTMLElement, app: App) {
  const tabs = app.ws.tabs.map((t, i) => {
    const sessions = panes(t.layout)
      .map((p) => (p.session ? app.sessions.get(p.session) : undefined))
      .filter((s): s is SessionInfo => !!s);
    const waiting = sessions.filter((s) => s.state.kind === "needs_attention").length;
    const selected = i === app.ws.active;

    let name: HTMLElement;
    if (editing?.id === t.id) {
      const input = h("input.tab-rename", { value: editing.draft, "aria-label": "Tab name", spellcheck: "false", size: Math.max(6, editing.draft.length + 1) });
      const finish = (commit: boolean) => {
        if (!editing || editing.id !== t.id) return;
        const value = input.value.trim();
        editing = null;
        if (commit && value) app.renameTab(i, value);
        else renderTabs(el, app);
      };
      input.addEventListener("input", () => {
        if (editing) editing.draft = input.value;
        input.size = Math.max(6, input.value.length + 1);
      });
      input.addEventListener("keydown", (e) => {
        e.stopPropagation();
        if (e.key === "Enter") finish(true);
        else if (e.key === "Escape") finish(false);
      });
      input.addEventListener("blur", () => finish(true));
      input.addEventListener("pointerdown", (e) => e.stopPropagation());
      name = input;
      requestAnimationFrame(() => {
        if (document.activeElement !== input) {
          input.focus();
          input.select();
        }
      });
    } else {
      name = h("span.name", {}, t.name);
    }

    const close = h("button.icon-btn.tab-x", { type: "button", "aria-label": `Close tab ${t.name}`, title: "Close tab (its sessions keep running)" }, "×");
    close.addEventListener("click", (e) => {
      e.stopPropagation();
      app.closeTab(i);
    });
    const tab = h(
      `div.tab.st-${sessions.length ? worst(sessions) : "untracked"}`,
      { role: "tab", tabindex: 0, "aria-selected": selected ? "true" : "false", title: i < 9 ? `Alt ${i + 1} · double-click to rename` : "Double-click to rename" },
      hexmark(),
      name,
      h("span.n", {}, String(sessions.length)),
      waiting ? h("span.wait-badge", { title: `${waiting} waiting on you` }, String(waiting)) : null,
      close,
    );
    tab.addEventListener("click", () => {
      if (editing) return;
      const now = performance.now();
      if (lastClick.id === t.id && now - lastClick.at < DOUBLE_CLICK_MS) {
        lastClick = { id: "", at: 0 };
        startRename(el, app, i);
        return;
      }
      lastClick = { id: t.id, at: now };
      app.switchTab(i);
    });
    tab.addEventListener("keydown", (e) => {
      if (e.target !== tab) return;
      if (e.key === "Enter" || e.key === " ") {
        e.preventDefault();
        app.switchTab(i);
      } else if (e.key === "F2") startRename(el, app, i);
    });
    tab.addEventListener("contextmenu", (e) => {
      e.preventDefault();
      openMenu({ x: e.clientX, y: e.clientY }, [
        { label: "Rename", run: () => startRename(el, app, i) },
        { label: "Close tab", run: () => app.closeTab(i), danger: true },
      ]);
    });
    return tab;
  });

  const add = h("button.icon-btn.tab-add", { type: "button", "aria-label": "New tab", title: "New tab", "aria-haspopup": "menu" }, "+");
  add.addEventListener("click", () => openNewTabMenu(app, add));
  el.replaceChildren(...tabs, add, h("div.spacer"), h("span.tab-hint", {}, "swipe ⟷ tabs · swipe ↕ here for projects"));
}

export function startRename(el: HTMLElement, app: App, index: number) {
  const t = app.ws.tabs[index];
  if (!t) return;
  editing = { id: t.id, draft: t.name };
  renderTabs(el, app);
}

function openNewTabMenu(app: App, anchor: HTMLElement) {
  const shapes = h(
    "div.shapes",
    {},
    ...SHAPES.map(([k, label]) => {
      const b = h("button.shape", { type: "button" });
      b.innerHTML = `<svg viewBox="0 0 36 24" aria-hidden="true">${RECTS[k].map(([x, y, w, hh]) => `<rect x="${x}" y="${y}" width="${w}" height="${hh}" rx="2"/>`).join("")}</svg>`;
      b.append(h("span", {}, label));
      b.addEventListener("click", () => {
        closeMenu();
        app.newTab(k);
      });
      return b;
    }),
  );
  const layouts = config.layouts.map((l) => {
    const b = h("button.menu-item.two-line", { type: "button", role: "menuitem", title: tilde(l.path) }, h("span", {}, l.name), h("span.sub", {}, `${tilde(l.project)} · ${l.panes.map((p) => p.spell).join(", ")}`));
    b.addEventListener("click", () => {
      closeMenu();
      void openProjectLayout(app, l);
    });
    return b;
  });
  openMenu(anchor, [
    h("div.eyebrow", {}, "New tab from a grid"),
    shapes,
    { label: "Empty tab", run: () => app.newTab(null) },
    h("div.eyebrow", {}, "Project layouts"),
    ...(layouts.length ? layouts : [h("div.sub.pad", {}, "Layout files open a whole tab of sessions at once.")]),
    {
      label: "New layout file…",
      run: () =>
        void invoke<string>("new_layout_file")
          .then((path) => invoke("open_path", { path }).then(() => toast("Edit and save it; it shows up here.")))
          .catch((e) => toast(String(e))),
    },
  ]);
}
