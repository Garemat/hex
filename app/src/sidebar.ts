// The sidebar: the "Needs you" queue, then every session grouped by project.
// It always shows all sessions, whichever tab they're in.

import type { App } from "./app";
import { activeTab, paneShowing, tabShowing } from "./layout";
import type { SessionInfo } from "./protocol";
import { basename, cacheRing, fmtDuration, h, hexmark, openMenu, sessionLabel, stateKey, stateText, tilde, worst } from "./ui";

const COLLAPSED_KEY = "hex.collapsedGroups";
const collapsed = new Set<string>(load());

function load(): string[] {
  try {
    return JSON.parse(localStorage.getItem(COLLAPSED_KEY) ?? "[]");
  } catch {
    return [];
  }
}
function save() {
  try {
    localStorage.setItem(COLLAPSED_KEY, JSON.stringify([...collapsed]));
  } catch {
    /* storage unavailable: grouping just isn't remembered */
  }
}

interface Group {
  key: string;
  name: string;
  path: string;
  sessions: SessionInfo[];
}

function groups(sessions: SessionInfo[]): Group[] {
  const by = new Map<string, Group>();
  for (const s of sessions) {
    const key = s.repo?.root ?? "";
    let g = by.get(key);
    if (!g) {
      g = { key, name: s.repo?.name ?? "No repo", path: s.repo ? tilde(s.repo.root) : "", sessions: [] };
      by.set(key, g);
    }
    g.sessions.push(s);
  }
  for (const g of by.values()) g.sessions.sort((a, b) => a.created_ms - b.created_ms);
  return [...by.values()].sort((a, b) => (a.key === "") !== (b.key === "") ? (a.key === "" ? 1 : -1) : a.name.localeCompare(b.name));
}

/** Sessions in sidebar order (used for project navigation). */
export function sidebarOrder(app: App): SessionInfo[] {
  return groups([...app.sessions.values()]).flatMap((g) => g.sessions);
}

export function renderSidebar(el: HTMLElement, app: App) {
  const all = [...app.sessions.values()];
  const waiting = all.filter((s) => s.state.kind === "needs_attention").sort((a, b) => a.state_since_ms - b.state_since_ms);

  const queue = h(
    "section.queue-wrap",
    {},
    h("div.eyebrow", {}, "Needs you", h("small", {}, waiting.length ? `${waiting.length} · longest first` : "")),
    h(
      "div.queue",
      {},
      ...(waiting.length ? waiting.map((s) => queueItem(app, s)) : [h("div.queue-empty", {}, "Nothing is waiting on you.")]),
    ),
  );

  const list = h("section.groups");
  for (const g of groups(all)) {
    const open = !collapsed.has(g.key);
    const head = h(
      `button.group-head.st-${worst(g.sessions)}`,
      { type: "button", "aria-expanded": open },
      hexmark(),
      h("span.gname", {}, h("span.name", {}, g.name), h("span.path", {}, g.path)),
      h("span.chev", {}, "▾"),
    );
    head.addEventListener("click", () => {
      if (open) collapsed.add(g.key);
      else collapsed.delete(g.key);
      save();
      renderSidebar(el, app);
    });
    list.append(h("div.group", { "data-open": open }, head, h("div.rows", {}, ...g.sessions.map((s) => row(app, s)))));
  }
  if (all.length === 0) list.append(h("div.queue-empty", {}, "No sessions yet. Press Ctrl ⇧ T to cast one."));

  el.replaceChildren(queue, list);
}

function queueItem(app: App, s: SessionInfo) {
  const reason = s.state.kind === "needs_attention" ? (s.state.reason ?? "Needs you") : "";
  const item = h(
    "div.queue-item.st-attention",
    { role: "button", tabindex: 0, "data-drag-session": s.id, title: s.cwd ?? "" },
    hexmark(),
    h("div.what", {}, h("div", {}, `${s.repo?.name ?? basename(s.cwd)} · `, h("span.mono", {}, sessionLabel(s))), h("div.why", {}, reason)),
    h("span.wait", { "data-wait": s.id }, fmtDuration(Date.now() - s.state_since_ms)),
  );
  activate(item, () => app.show(s.id));
  return item;
}

function row(app: App, s: SessionInfo) {
  const tab = activeTab(app.ws);
  const pane = paneShowing(tab.layout, s.id);
  const elsewhere = tabShowing(app.ws, s.id);
  const where = elsewhere >= 0 && elsewhere !== app.ws.active ? `\nIn tab "${app.ws.tabs[elsewhere].name}"` : "";
  const cls = ["row", `st-${stateKey(s)}`, pane && "shown", pane && pane.id === tab.focused && "focused"].filter(Boolean).join(".");
  const el = h(
    `div.${cls}`,
    { role: "button", tabindex: 0, "data-drag-session": s.id, title: `${s.spell} · ${tilde(s.cwd)}${where}` },
    app.unseen.has(s.id) ? h("span.new", { title: "Changed while you were away" }) : null,
    h("div.main", {}, h("div.branch", {}, sessionLabel(s)), h("div.state", {}, hexmark(), h("span.label", { "data-since": s.id }, stateText(s)))),
    cacheRing(s),
  );
  activate(el, () => app.show(s.id));
  el.addEventListener("contextmenu", (e) => {
    e.preventDefault();
    openMenu({ x: e.clientX, y: e.clientY }, [
      { label: "Show", run: () => app.show(s.id) },
      s.state.kind === "exited"
        ? { label: "Remove session", run: () => app.kill(s.id), danger: true }
        : { label: "Kill session", run: () => app.kill(s.id), danger: true },
    ]);
  });
  return el;
}

function activate(el: HTMLElement, run: () => void) {
  el.addEventListener("click", run);
  el.addEventListener("keydown", (e) => {
    if (e.key === "Enter" || e.key === " ") {
      e.preventDefault();
      run();
    }
  });
}
