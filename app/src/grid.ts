// The split grid for the active tab: panes, their headers, and the dividers
// between them. Terminal host elements are moved in, never recreated.

import type { App } from "./app";
import { buildDocPane } from "./docpane";
import { buildWorkPane } from "./workpane";
import { activeTab, resizeAt, sizesOf } from "./layout";
import type { Layout, PaneNode, SessionInfo, SplitNode } from "./protocol";
import { handoverItems } from "./handover";
import { cacheRing, contextChip, h, limitTitle, modelChip, hexmark, openMenu, projectName, sessionLabel, stateKey, stateText } from "./ui";

export function renderGrid(stage: HTMLElement, app: App, slide = 0) {
  const tab = activeTab(app.ws);
  const root = tab.layout ? build(app, tab.layout, []) : emptyStage();
  stage.replaceChildren(root);
  if (slide) root.classList.add(slide > 0 ? "slide-next" : "slide-prev");
  const focused = tab.layout && tab.focused ? findSession(tab.layout, tab.focused) : null;
  if (focused && app.sessions.has(focused)) app.terminals.focus(focused);
}

function findSession(node: Layout, pane: string): string | null {
  if (node.type === "pane") return node.id === pane ? node.session : null;
  for (const c of node.children) {
    const s = findSession(c, pane);
    if (s) return s;
  }
  return null;
}

function emptyStage() {
  return h(
    "div.stage-empty",
    {},
    h("div", {}, "This tab is empty. Click a session in the sidebar to show it here,"),
    h("div.sub", {}, "or press ", h("kbd", {}, "Ctrl ⇧ T"), " to cast a new one."),
  );
}

function build(app: App, node: Layout, path: number[]): HTMLElement {
  if (node.type === "pane") return buildPane(app, node);
  const el = h(`div.split.dir-${node.dir}`);
  const sizes = sizesOf(node);
  node.children.forEach((child, i) => {
    if (i > 0) el.append(divider(app, node, el, path, i - 1));
    const c = build(app, child, [...path, i]);
    c.style.flex = `${sizes[i]} 1 0`;
    el.append(c);
  });
  return el;
}

function buildPane(app: App, node: PaneNode): HTMLElement {
  const tab = activeTab(app.ws);
  const focused = node.id === tab.focused;
  if (node.work) {
    const work = app.works.get(node.work);
    if (work) return buildWorkPane(app, node, work, focused);
  }
  if (node.doc) return buildDocPane(app, node, focused);
  const s = node.session ? app.sessions.get(node.session) : undefined;

  if (!s) {
    const ended = node.session !== null;
    const el = h(`section.pane.slot${focused ? ".focused" : ""}`, { "data-pid": node.id });
    const close = h("button.icon-btn.slot-x", { type: "button", "aria-label": "Remove this slot", title: "Remove this slot" }, "×");
    close.addEventListener("click", (e) => {
      e.stopPropagation();
      app.closePane(node.id);
    });
    const cast = h("button.btn", { type: "button" }, "Cast here");
    cast.addEventListener("click", (e) => {
      e.stopPropagation();
      app.openCast(node.id);
    });
    el.append(
      close,
      h(
        "div.slot-body",
        {},
        h("div", {}, ended ? "This session has ended" : "Empty slot"),
        h("div.sub", {}, focused ? "Click a session in the sidebar to put it here, or" : "Click to select, then pick a session in the sidebar, or"),
        cast,
      ),
    );
    el.addEventListener("pointerdown", (e) => {
      // Focusing re-renders the slot; let its buttons get their click first.
      if (!(e.target as HTMLElement).closest("button")) app.focusPane(node.id);
    });
    return el;
  }

  const el = h(`section.pane.st-${stateKey(s)}${focused ? ".focused" : ""}`, { "data-pid": node.id, "data-session": s.id });
  const body = h("div.pane-body");
  body.append(app.terminals.get(s.id).el);
  app.terminals.revealed(s.id);
  el.append(paneHeader(app, node, s), body);
  // Capture: xterm handles the click itself, we only note the focus.
  el.addEventListener("pointerdown", () => app.focusPane(node.id), true);
  return el;
}

export function paneHeader(app: App, node: PaneNode, s: SessionInfo): HTMLElement {
  const close = h("button.icon-btn", { type: "button", "aria-label": "Close pane", title: "Close pane (the session keeps running)" }, "×");
  close.addEventListener("click", () => app.closePane(node.id));
  const chip = h("span.chip", { title: limitTitle(s) }, ["working", "attention", "idle"].includes(stateKey(s)) ? hexmark() : null, h("span", { "data-since": s.id }, stateText(s)));
  const head = h(
    "header.pane-head",
    { "data-drag-session": s.id, title: `${s.spell} · ${s.cwd ?? ""}\nDrag to move` },
    h("div.title", {}, h("span.proj", {}, projectName(s)), h("span.br", {}, sessionLabel(s))),
    h("div.spacer"),
    s.sandbox
      ? s.cloud
        ? s.paused
          ? h("span.boxed.paused", { title: `Paused while idle: its cloud sandbox (${s.sandbox}) is stopped and not billed. Type in the pane to carry on` }, "cloud · paused")
          : s.keep_awake
          ? h("span.boxed", { title: `Kept awake: its cloud sandbox (${s.sandbox}) runs, and is billed, while it's idle. Change it from the pane's menu` }, "cloud · awake")
          : h("span.boxed", { title: `Runs in Docker's cloud (${s.sandbox}); its commits come back to refs/hex/cloud/${s.id}` }, "cloud")
        : h("span.boxed", { title: `Runs in Docker sandbox ${s.sandbox}: a VM of its own that sees only this project` }, "sandbox")
      : null,
    chip,
    modelChip(s),
    contextChip(s),
    cacheRing(s),
    close,
  );
  head.addEventListener("contextmenu", (e) => {
    e.preventDefault();
    openMenu({ x: e.clientX, y: e.clientY }, [
      { label: "Close pane", run: () => app.closePane(node.id) },
      ...(s.sandbox && s.state.kind !== "exited" ? [{ label: "Shell in the sandbox", run: () => app.sandboxShell(s.id) }] : []),
      ...(s.cloud ? [{ label: "Bring the cloud's commits here", run: () => app.takeCloudCommits(s.id) }] : []),
      ...(s.cloud && s.state.kind !== "exited"
        ? [{ label: s.keep_awake ? "Let it pause when idle" : "Keep awake while idle", run: () => app.keepAwake(s.id, !s.keep_awake) }]
        : []),
      ...handoverItems(app, s),
      s.state.kind === "exited"
        ? { label: "Remove session", run: () => app.kill(s.id), danger: true }
        : { label: "Kill session", run: () => app.kill(s.id), danger: true },
    ]);
  });
  return head;
}

/** Refresh one session's pane header and state colour without touching its terminal. */
export function updatePane(stage: HTMLElement, app: App, s: SessionInfo) {
  const el = stage.querySelector<HTMLElement>(`.pane[data-session="${s.id}"]`);
  if (!el) return;
  const pid = el.dataset.pid!;
  for (const c of [...el.classList]) if (c.startsWith("st-")) el.classList.remove(c);
  el.classList.add(`st-${stateKey(s)}`);
  el.querySelector(".pane-head")?.replaceWith(paneHeader(app, { type: "pane", id: pid, session: s.id }, s));
}

/** Drag a divider to resize; the tree only changes on release. */
function divider(app: App, node: SplitNode, splitEl: HTMLElement, path: number[], index: number): HTMLElement {
  const el = h(`div.divider.dir-${node.dir}`, { role: "separator", "aria-orientation": node.dir === "row" ? "vertical" : "horizontal" });
  el.addEventListener("pointerdown", (e) => {
    if (e.button !== 0) return;
    e.preventDefault();
    el.setPointerCapture(e.pointerId);
    const horizontal = node.dir === "row";
    const rect = splitEl.getBoundingClientRect();
    const total = (horizontal ? rect.width : rect.height) || 1;
    const start = horizontal ? e.clientX : e.clientY;
    const kids = [...splitEl.children].filter((c) => !c.classList.contains("divider")) as HTMLElement[];
    const sizes = sizesOf(node);
    let delta = 0;
    el.classList.add("active");
    document.body.classList.add(horizontal ? "resizing-x" : "resizing-y");

    const move = (ev: PointerEvent) => {
      const pair = sizes[index] + sizes[index + 1];
      const want = sizes[index] + ((horizontal ? ev.clientX : ev.clientY) - start) / total;
      const a = Math.min(pair - 0.08, Math.max(0.08, want));
      delta = a - sizes[index];
      kids[index].style.flex = `${a} 1 0`;
      kids[index + 1].style.flex = `${pair - a} 1 0`;
    };
    const up = () => {
      el.removeEventListener("pointermove", move);
      el.removeEventListener("pointerup", up);
      el.removeEventListener("pointercancel", up);
      el.classList.remove("active");
      document.body.classList.remove("resizing-x", "resizing-y");
      const tab = activeTab(app.ws);
      if (tab.layout && delta !== 0) {
        tab.layout = resizeAt(tab.layout, path, index, delta);
        app.layoutChanged();
      }
    };
    el.addEventListener("pointermove", move);
    el.addEventListener("pointerup", up);
    el.addEventListener("pointercancel", up);
  });
  return el;
}
