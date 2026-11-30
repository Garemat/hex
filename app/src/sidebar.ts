// The sidebar: the "Needs you" queue, then every session grouped by project.
// It always shows all sessions, whichever tab they're in.

import type { App } from "./app";
import { activeTab, paneShowing, tabShowing } from "./layout";
import type { SessionInfo, WorkInfo } from "./protocol";
import { planPath, reviewPath, verifyPath } from "./workpane";
import { handoverItems } from "./handover";
import { type MenuItem, basename, cacheRing, fmtDuration, h, hexmark, limitTitle, openMenu, sessionLabel, sessionPlace, stateKey, stateText, tilde, worst } from "./ui";
import { gitBadge, gitMenu, onGitStatus } from "./gitflow";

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
  works: WorkInfo[];
}

function groups(sessions: SessionInfo[], works: WorkInfo[] = []): Group[] {
  const by = new Map<string, Group>();
  for (const s of sessions) {
    const key = s.repo?.root ?? "";
    let g = by.get(key);
    if (!g) {
      g = { key, name: s.repo?.name ?? "No repo", path: s.repo ? tilde(s.repo.root) : "", sessions: [], works: [] };
      by.set(key, g);
    }
    g.sessions.push(s);
  }
  for (const w of works) {
    if (w.plan === null) continue;
    const key = w.repo?.root ?? "";
    let g = by.get(key);
    if (!g) {
      g = { key, name: w.repo?.name ?? "No repo", path: w.repo ? tilde(w.repo.root) : "", sessions: [], works: [] };
      by.set(key, g);
    }
    g.works.push(w);
  }
  for (const g of by.values()) {
    g.sessions.sort((a, b) => a.created_ms - b.created_ms);
    g.works.sort((a, b) => b.created_ms - a.created_ms);
  }
  return [...by.values()].sort((a, b) => (a.key === "") !== (b.key === "") ? (a.key === "" ? 1 : -1) : a.name.localeCompare(b.name));
}

/** Sessions in sidebar order (used for project navigation). */
export function sidebarOrder(app: App): SessionInfo[] {
  return groups([...app.sessions.values()]).flatMap((g) => g.sessions);
}

export function renderSidebar(el: HTMLElement, app: App) {
  onGitStatus(() => renderSidebar(el, app));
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
  for (const g of groups(all, [...app.works.values()])) {
    const open = !collapsed.has(g.key);
    const head = h(
      `button.group-head.st-${worst(g.sessions)}`,
      { type: "button", "aria-expanded": open },
      hexmark(),
      h("span.gname", {}, h("span.name", {}, g.name), h("span.path", {}, g.path)),
      gitBadge(g.key),
      h("span.chev", {}, "▾"),
    );
    head.addEventListener("contextmenu", (e) => {
      const items = [...projectItems(app, g), ...gitMenu(g.key)];
      if (!items.length) return;
      e.preventDefault();
      openMenu({ x: e.clientX, y: e.clientY }, items);
    });
    head.addEventListener("click", () => {
      if (open) collapsed.add(g.key);
      else collapsed.delete(g.key);
      save();
      renderSidebar(el, app);
    });
    list.append(
      h(
        "div.group",
        { "data-open": open },
        head,
        h("div.rows", {}, ...g.sessions.map((s) => row(app, s)), ...g.works.flatMap((w) => docRows(app, w))),
      ),
    );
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
    h(
      "div.main",
      {},
      h(
        "div.branch",
        { title: sessionLabel(s) === sessionPlace(s) ? sessionPlace(s) : `${sessionLabel(s)}\non ${sessionPlace(s)}` },
        h("span.name", {}, sessionLabel(s)),
        sessionLabel(s) === sessionPlace(s) ? "" : h("span.place", {}, sessionPlace(s)),
        s.work ? h("span.role", { title: `The ${s.work.role} in a piece of work (${s.work.id})` }, s.work.role) : ""),
      h("div.state", { title: limitTitle(s) }, hexmark(), h("span.label", { "data-since": s.id }, stateText(s))),
    ),
    cacheRing(s),
  );
  activate(el, () => app.show(s.id));
  el.addEventListener("contextmenu", (e) => {
    e.preventDefault();
    openMenu({ x: e.clientX, y: e.clientY }, [
      { label: "Show", run: () => app.show(s.id) },
      ...handoverItems(app, s),
      s.state.kind === "exited"
        ? { label: "Remove session", run: () => app.kill(s.id), danger: true }
        : { label: "Kill session", run: () => app.kill(s.id), danger: true },
    ]);
  });
  return el;
}

/** A document's icon: a page with a folded corner (no state, unlike sessions). */
function docIcon(): SVGSVGElement {
  const NS = "http://www.w3.org/2000/svg";
  const svg = document.createElementNS(NS, "svg");
  svg.setAttribute("viewBox", "0 0 16 16");
  svg.setAttribute("aria-hidden", "true");
  svg.setAttribute("class", "doc-icon");
  const path = document.createElementNS(NS, "path");
  path.setAttribute("d", "M4 1.5h5.5L13 5v9.5H4z M9.5 1.5V5H13");
  svg.append(path);
  return svg;
}

const plural = (n: number, one: string) => `${n} ${one}${n === 1 ? "" : "s"}`;

/** A project heading's own menu items: end its sessions, clear finished plans. */
function projectItems(app: App, g: Group): MenuItem[] {
  const items: MenuItem[] = [];
  if (g.sessions.length) {
    const busy = g.sessions.filter((s) => s.state.kind === "working" || s.state.kind === "needs_attention");
    const names = busy.slice(0, 3).map(sessionLabel).join(", ") + (busy.length > 3 ? ", …" : "");
    items.push({
      label: `End all sessions (${g.sessions.length})`,
      confirm: busy.length ? `Click again: ${busy.length} still busy (${names})` : `Click again to end ${plural(g.sessions.length, "session")}`,
      danger: true,
      run: () => app.endSessions(g.sessions.map((s) => s.id)),
    });
  }
  const done = g.works.filter((w) => w.stage === "done");
  if (done.length) {
    items.push({
      label: `Remove finished plans (${done.length})`,
      confirm: `Click again to remove ${plural(done.length, "plan")} (files stay)`,
      danger: true,
      run: () => done.forEach((w) => app.removeWork(w.id)),
    });
  }
  return items;
}

/** A piece of work's plan (and review) as document rows under its project. */
function docRows(app: App, w: WorkInfo): HTMLElement[] {
  const live = [w.planner, w.reviewer, w.builder, w.verifier].filter(
    (id): id is string => !!id && !!app.sessions.get(id) && app.sessions.get(id)!.state.kind !== "exited",
  );
  const item = (label: string, sub: string, path: string) => {
    const el = h(
      "div.row.doc-row",
      { role: "button", tabindex: 0, title: `${path}\nWork ${w.id}` },
      h("div.main", {}, h("div.branch", {}, docIcon(), label), h("div.state", {}, h("span.label", {}, sub))),
    );
    activate(el, () => app.openDocument(path, null));
    el.addEventListener("contextmenu", (e) => {
      e.preventDefault();
      openMenu({ x: e.clientX, y: e.clientY }, [
        { label: "Open", run: () => app.openDocument(path, null) },
        {
          label: "Remove plan",
          confirm: live.length ? `Click again: also ends ${plural(live.length, "session")}` : "Click again to remove (files stay)",
          danger: true,
          run: () => app.removeWork(w.id),
        },
      ]);
    });
    return el;
  };
  const title = w.title || "Plan";
  const stage = w.stage === "building" ? " · building" : w.stage === "verifying" ? " · verifying" : w.stage === "done" ? " · built" : "";
  const out = [item(title, `Plan · revision ${w.plan}${stage}`, planPath(w))];
  if (w.reviewed) out.push(item(title, "Second opinion", reviewPath(w)));
  if (w.verified) out.push(item(title, "Verification", verifyPath(w)));
  return out;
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
