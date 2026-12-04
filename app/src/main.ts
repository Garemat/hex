import "@fontsource/ibm-plex-sans/400.css";
import { loadAgents } from "./agents";
import { loadProviders } from "./catalog";
import "@fontsource/ibm-plex-sans/500.css";
import "@fontsource/ibm-plex-sans/600.css";
import "@fontsource/jetbrains-mono/400.css";
import "@fontsource/jetbrains-mono/500.css";
import "@fontsource/jetbrains-mono/700.css";
import "./style.css";

import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { homeDir } from "@tauri-apps/api/path";
import type { App } from "./app";
import { openCast } from "./cast";
import { installDrag } from "./drag";
import { installSwipe } from "./gestures";
import { renderGrid, updatePane } from "./grid";
import * as L from "./layout";
import { DAEMON_EVENT, type DaemonEvent, type SessionInfo } from "./protocol";
import { renderSidebar, sidebarOrder } from "./sidebar";
import { renderTabs } from "./tabbar";
import { Terminals } from "./terminals";
import { config, type GestureId, loadConfig, onConfigChange, watchConfig } from "./config";
import { GLOBAL_ACTIONS, actionFor } from "./keys";
import { initInstructions, instructionsFocusChanged, toggleInstructions } from "./instructions";
import { clearApprovals, resolveApproval, showApproval, showTask } from "./approvals";
import { docChanged, initDocPanes, refreshDocPanes } from "./docpane";
import { setDocOpener } from "./termlinks";
import { initAssistant, toggleAssistant } from "./assistant";
import { openSearch } from "./search";
import { toggleSandboxes } from "./sandboxes";
import { openSettings } from "./settings";
import { renderUsageFoot } from "./usagefoot";
import { renderLimitsFoot, setLimits } from "./limitsfoot";
import { noteResets } from "./handover";
import { onSpellsSaved, spellsChanged } from "./endpoints";
import { shortBuild } from "./build";
import { startUpdateChecks } from "./update";
import { cacheOf, fmtDuration, h, hexmark, sessionLabel, setHome, stateText, toast, updateCache } from "./ui";

/** Identifies this window's workspace writes so it can ignore their echo. */
const CLIENT_ID = L.newId("gui");
const PERSIST_DEBOUNCE_MS = 250;

const $ = <T extends HTMLElement>(sel: string) => document.querySelector(sel) as T;
const stage = $<HTMLElement>("#stage");
const sidebarEl = $<HTMLElement>("#sessions");
const tabsEl = $<HTMLElement>("#tabs");
const summaryEl = $<HTMLElement>("#summary");
const statusEl = $<HTMLElement>("#status");
const connEl = $<HTMLElement>("#conn");
/** The cog's dot and label say whether hexd is there; Settings listens too. */
function showConnection(ok: boolean) {
  connEl.className = `cog-dot ${ok ? "ok" : "warn"}`;
  $<HTMLButtonElement>("#settingsBtn").setAttribute("aria-label", `Settings (${ok ? "hexd connected" : "reconnecting to hexd"})`);
  $<HTMLButtonElement>("#settingsBtn").title = `Settings (Ctrl+,) · ${ok ? "hexd connected" : "reconnecting to hexd…"}`;
  window.dispatchEvent(new Event("hex-connection"));
}

const sessions = new Map<string, SessionInfo>();
/** Don't write the workspace back until we've seen the daemon's copy. */
let workspaceLoaded = false;
let reattachPending = false;
let persistTimer: number | undefined;

const status = (text: string) => (statusEl.textContent = text);

function persist() {
  if (!workspaceLoaded) return;
  clearTimeout(persistTimer);
  persistTimer = window.setTimeout(() => {
    invoke("set_workspace", { workspace: app.ws, origin: CLIENT_ID }).catch((e) => status(String(e)));
  }, PERSIST_DEBOUNCE_MS);
}

/* ---------- rendering ---------- */

function renderSummary() {
  const all = [...sessions.values()];
  const n = (kind: string) => all.filter((s) => s.state.kind === kind).length;
  const part = (cls: string, count: number, label: string) =>
    h(`span.st-${cls}`, {}, hexmark(), h("b", {}, String(count)), ` ${label}`);
  summaryEl.replaceChildren(part("working", n("working"), "working"), part("attention", n("needs_attention"), "need you"), part("idle", n("idle"), "idle"));
}

function renderChrome() {
  renderSummary();
  renderUsageFoot($<HTMLElement>("#usageFoot"), sessions.values());
  renderLimitsFoot($<HTMLElement>("#limitsFoot"));
  renderTabs(tabsEl, app);
  renderSidebar(sidebarEl, app);
}

function renderAll(slide = 0) {
  renderChrome();
  renderGrid(stage, app, slide);
  instructionsFocusChanged();
}

/** Keep elapsed times and cache timers moving without re-rendering. */
function tick() {
  const now = Date.now();
  noteResets(sessions.values(), now);
  for (const el of document.querySelectorAll<HTMLElement>("[data-since]")) {
    const s = sessions.get(el.dataset.since!);
    if (s) el.textContent = stateText(s, now);
  }
  for (const el of document.querySelectorAll<HTMLElement>("[data-wait]")) {
    const s = sessions.get(el.dataset.wait!);
    if (s) el.textContent = fmtDuration(now - s.state_since_ms);
  }
  for (const el of document.querySelectorAll<HTMLElement>("[data-cache]")) {
    const s = sessions.get(el.dataset.cache!);
    const c = s && cacheOf(s, now);
    if (c) updateCache(el, c);
  }
}

/* ---------- the controller the views call ---------- */

function focusedSession(): string | null {
  const tab = L.activeTab(app.ws);
  return (tab.focused && L.findPane(tab.layout, tab.focused)?.session) || null;
}

const app: App = {
  sessions,
  spells: [],
  teams: [],
  works: new Map(),
  ws: L.sanitize(null),
  unseen: new Set(),
  terminals: new Terminals(status, (id) => sessions.get(id)?.cwd ?? null),

  openDocument(path, session) {
    openDocument(path, session);
  },

  show(session) {
    const before = app.ws.active;
    const moved = L.show(app.ws, session);
    app.unseen.delete(session);
    persist();
    renderAll(moved ? Math.sign(app.ws.active - before) : 0);
  },

  place(session, pane, zone) {
    L.place(app.ws, session, pane, zone);
    app.unseen.delete(session);
    persist();
    renderAll();
  },

  focusPane(pane) {
    const tab = L.activeTab(app.ws);
    if (tab.focused === pane) return;
    const live = (id: string | null) => {
      const s = id && L.findPane(tab.layout, id)?.session;
      return s && sessions.has(s) ? s : null;
    };
    const wasLive = live(tab.focused);
    tab.focused = pane;
    const session = live(pane);
    persist();
    if (session) app.unseen.delete(session);
    if (!session || !wasLive) {
      // An empty slot's hint text depends on focus.
      renderAll();
      return;
    }
    for (const el of stage.querySelectorAll<HTMLElement>(".pane")) el.classList.toggle("focused", el.dataset.pid === pane);
    renderChrome();
  },

  closePane(pane) {
    L.closePane(app.ws, pane);
    persist();
    renderAll();
  },

  switchTab(index, direction = 0) {
    if (index === app.ws.active || !app.ws.tabs[index]) return;
    const dir = direction || Math.sign(index - app.ws.active);
    app.ws.active = index;
    const s = focusedSession();
    if (s) app.unseen.delete(s);
    persist();
    renderAll(dir);
  },

  newTab(preset) {
    L.addTab(app.ws, L.newTab(L.nextTabName(app.ws), preset ? L.PRESETS[preset]() : null));
    persist();
    renderAll(1);
  },

  addTab(name, layout) {
    L.addTab(app.ws, L.newTab(name, layout));
    persist();
    renderAll(1);
  },

  closeTab(index) {
    const t = app.ws.tabs[index];
    const count = L.panes(t?.layout ?? null).filter((p) => p.session && sessions.has(p.session)).length;
    L.closeTab(app.ws, index);
    persist();
    renderAll();
    if (count) toast(`Closed "${t.name}". Its ${count === 1 ? "session keeps" : `${count} sessions keep`} running in the sidebar.`);
  },

  renameTab(index, name) {
    const t = app.ws.tabs[index];
    if (!t) return;
    t.name = name;
    persist();
    renderChrome();
  },

  layoutChanged() {
    persist();
    renderGrid(stage, app);
  },

  openCast(slot = null) {
    openCast(app, (s) => {
      sessions.set(s.id, s);
      const tab = L.activeTab(app.ws);
      const focused = tab.focused ? L.findPane(tab.layout, tab.focused) : undefined;
      if (slot && L.findPane(tab.layout, slot)) L.place(app.ws, s.id, slot, "center");
      else if (focused && (!focused.session || !sessions.has(focused.session))) L.place(app.ws, s.id, focused.id, "center");
      else L.place(app.ws, s.id, focused?.id ?? null, focused ? "right" : "center");
      persist();
      renderAll();
    });
  },

  kill(session) {
    invoke("kill_session", { session }).catch((e) => status(String(e)));
  },

  endSessions(ids) {
    invoke("end_sessions", { sessions: ids }).catch((e) => status(String(e)));
  },

  keepAwake(session, on) {
    invoke("keep_awake", { session, on })
      .then(() => status(on ? "Kept awake while idle (billed while it runs)" : "Pauses again when idle"))
      .catch((e) => status(String(e)));
  },

  takeCloudCommits(session) {
    invoke("take_cloud_commits", { session })
      .then(() => status("Brought the cloud's commits here"))
      .catch((e) => status(String(e)));
  },

  sandboxShell(session) {
    invoke<SessionInfo>("sandbox_shell", { session })
      .then((s) => {
        sessions.set(s.id, s);
        const tab = L.activeTab(app.ws);
        L.place(app.ws, s.id, tab.focused ?? null, tab.focused ? "right" : "center");
        persist();
        renderAll();
      })
      .catch((e) => status(String(e)));
  },

  removeWork(work) {
    invoke("remove_work", { work }).catch((e) => status(String(e)));
  },
};
onSpellsSaved((list) => {
  app.spells = list;
  void loadProviders(true);
});

/* ---------- navigation ---------- */

function stepTab(d: 1 | -1) {
  const n = app.ws.tabs.length;
  if (n > 1) app.switchTab((app.ws.active + d + n) % n, d);
}

/** Jump to the next project: its pane in this tab, else the tab that has it, else show it here. */
function cycleProject(d: 1 | -1) {
  const order = sidebarOrder(app);
  const keys = [...new Set(order.map((s) => s.repo?.root ?? ""))];
  if (keys.length === 0) return;
  const cur = focusedSession();
  const curKey = cur ? (sessions.get(cur)?.repo?.root ?? "") : keys[keys.length - 1];
  const next = keys[(keys.indexOf(curKey) + d + keys.length) % keys.length];
  const list = order.filter((s) => (s.repo?.root ?? "") === next);
  const tab = L.activeTab(app.ws);
  const target =
    list.find((s) => L.paneShowing(tab.layout, s.id)) ??
    list.find((s) => L.tabShowing(app.ws, s.id) >= 0) ??
    list.find((s) => s.state.kind === "needs_attention") ??
    list[0];
  app.show(target.id);
  toast(target.repo?.name ?? "No repo");
}

/** Step to the next session in sidebar order, switching tabs if it lives in another one. */
function stepSession(d: 1 | -1) {
  const order = sidebarOrder(app);
  if (order.length === 0) return;
  const cur = order.findIndex((s) => s.id === focusedSession());
  const i = cur < 0 ? (d === 1 ? 0 : order.length - 1) : (cur + d + order.length) % order.length;
  app.show(order[i].id);
}

/** App shortcuts (rebindable, see keys.ts). Capture phase, so they win over the terminal. */
function onKey(e: KeyboardEvent) {
  if (document.querySelector("dialog[open]")) return;
  const target = e.target as HTMLElement;
  const typing = (target.tagName === "INPUT" || target.tagName === "TEXTAREA") && !target.classList.contains("xterm-helper-textarea");
  const action = actionFor(e, config.bindings);
  if (typing && !(action && GLOBAL_ACTIONS.includes(action))) return;
  const s = focusedSession();
  switch (action) {
    case "next_tab":
      stepTab(1);
      break;
    case "prev_tab":
      stepTab(-1);
      break;
    case "next_session":
      stepSession(1);
      break;
    case "prev_session":
      stepSession(-1);
      break;
    case "new_tab":
      app.newTab(null);
      break;
    case "cast":
      app.openCast();
      break;
    case "settings":
      openSettings();
      break;
    case "instructions":
      toggleInstructions();
      break;
    case "assistant":
      toggleAssistant();
      break;
    case "sandboxes":
      toggleSandboxes(app);
      break;
    case "search": {
      // Start from the terminal's selection, if there is one.
      const selected = s ? app.terminals.selection(s) : "";
      openSearch(app, selected.includes("\n") ? "" : selected);
      break;
    }
    case "copy":
      if (!s) return;
      void app.terminals.copy(s);
      break;
    case "paste":
      if (!s) return;
      void app.terminals.paste(s);
      break;
    case null:
      if (e.altKey && !e.ctrlKey && !e.metaKey && /^Digit[1-9]$/.test(e.code)) app.switchTab(Number(e.code.slice(5)) - 1);
      else return;
  }
  e.preventDefault();
  e.stopPropagation();
}

/* ---------- daemon events ---------- */

function noteStateChange(prev: SessionInfo | undefined, s: SessionInfo) {
  if (!prev || prev.state.kind === s.state.kind) return;
  const settled = s.state.kind === "idle" || s.state.kind === "needs_attention";
  const looking = document.hasFocus() && focusedSession() === s.id;
  if (settled && !looking) app.unseen.add(s.id);
}

function onDaemon(ev: DaemonEvent) {
  switch (ev.type) {
    case "spells":
      app.spells = ev.spells;
      spellsChanged(ev.spells);
      app.teams = ev.teams ?? [];
      // Connected (again): the agents, for cards that name who runs them.
      void loadAgents().catch(() => {});
      void loadProviders(true);
      break;
    case "sessions": {
      sessions.clear();
      for (const s of ev.sessions) sessions.set(s.id, s);
      const alive = new Set(sessions.keys());
      for (const id of app.unseen) if (!alive.has(id)) app.unseen.delete(id);
      if (reattachPending) {
        reattachPending = false;
        app.terminals.resync(alive);
      }
      renderAll();
      break;
    }
    case "session_updated": {
      const prev = sessions.get(ev.session.id);
      sessions.set(ev.session.id, ev.session);
      noteStateChange(prev, ev.session);
      renderChrome();
      // A piece of work's slot shows its sessions' state in its own way.
      if (ev.session.work && prev?.state.kind !== ev.session.state.kind) renderGrid(stage, app);
      else if (prev) updatePane(stage, app, ev.session);
      else renderGrid(stage, app); // a pane may already be waiting for it
      break;
    }
    case "session_removed":
      sessions.delete(ev.session);
      app.unseen.delete(ev.session);
      app.terminals.dispose(ev.session);
      L.forgetSession(app.ws, ev.session);
      persist();
      renderAll();
      break;
    case "workspace": {
      if (ev.origin === CLIENT_ID) break;
      const first = !workspaceLoaded;
      workspaceLoaded = true;
      app.ws = L.sanitize(ev.workspace);
      if (first && ev.workspace.tabs.length === 0) persist(); // store the default tab
      renderAll();
      break;
    }
    case "error":
      status(ev.message);
      break;
    case "approval_request":
      showApproval(ev.approval);
      break;
    case "approval_resolved":
      resolveApproval(ev.id);
      break;
    case "show_session":
      // Work the assistant started opens beside what you're looking at.
      if (sessions.has(ev.session) && L.tabShowing(app.ws, ev.session) < 0) {
        app.place(ev.session, L.activeTab(app.ws).focused, L.activeTab(app.ws).layout ? "right" : "center");
      } else if (sessions.has(ev.session)) app.show(ev.session);
      break;
    case "works":
      app.works = new Map(ev.works.map((w) => [w.id, w]));
      if (ev.works.map((w) => L.attachWork(app.ws, w)).some(Boolean)) persist();
      renderAll();
      break;
    case "limits":
      setLimits(ev.limits);
      renderLimitsFoot($<HTMLElement>("#limitsFoot"));
      break;
    case "work_removed":
      app.works.delete(ev.work);
      L.forgetWork(app.ws, ev.work);
      persist();
      renderAll();
      break;
    case "work_updated":
      app.works.set(ev.work.id, ev.work);
      if (L.attachWork(app.ws, ev.work)) persist();
      renderAll();
      break;
    case "doc_updated":
      // A new plan or review opens beside its session when that's on
      // screen (else a card offers it); edits just refresh open panes.
      // A piece of work shows its own documents in its slot.
      if (ev.kind !== "edit" && !(ev.session && sessions.get(ev.session)?.work)) {
        if (ev.session && L.tabShowing(app.ws, ev.session) >= 0) openDocument(ev.path, ev.session);
        else if (!L.paneShowingDoc(app.ws, ev.path)) {
          const s = ev.session ? sessions.get(ev.session) : undefined;
          const name = ev.path.split(/[\\/]/).pop() ?? ev.path;
          showTask(
            {
              id: [...ev.path].reduce((a, c) => (a * 31 + c.charCodeAt(0)) >>> 0, 7),
              title: `${s ? sessionLabel(s) : "A session"} wrote ${name}`,
              detail: ev.kind === "plan" ? "A new plan revision." : "A second opinion on the plan.",
              state: "done",
              path: ev.path,
              session: ev.session,
            },
            openDocument,
          );
        }
      }
      docChanged(ev.path, ev.kind);
      break;
    case "task":
      showTask(ev.task, openDocument);
      break;
    case "connected":
      clearApprovals();
      // The session list follows; reattach once we know which sessions survived.
      reattachPending = true;
      document.body.classList.remove("offline");
      showConnection(true);
      break;
    case "disconnected":
      clearApprovals();
      document.body.classList.add("offline");
      showConnection(false);
      status("Reconnecting to hexd…");
      break;
    case "welcome":
      status(`hexd ${shortBuild(ev.build ?? "")}`);
      statusEl.title = `hexd ${ev.build || "(older build)"} · pid ${ev.daemon_pid}`;
      void checkBuild(ev.daemon_pid, ev.build ?? "");
      break;
  }
}

/** Name the profile (`HEX_PROFILE`, a dev build's `dev`) beside the logo. */
void invoke<string | null>("app_profile").then((p) => {
  if (!p) return;
  document.getElementById("askBtn")?.append(h("span.profile-badge", { title: `This is the ${p} profile: its own hexd, sessions and sandboxes` }, p));
}).catch(() => {});

/** Offer to restart hexd when it comes from a different build than this app. */
async function checkBuild(pid: number, theirs: string) {
  const ours = await invoke<string>("app_build").catch(() => "");
  if (!ours || theirs === ours) return;
  // hex was just updated: bring hexd along without asking.
  if (await invoke<boolean>("take_updated").catch(() => false)) {
    status("Updating hexd…");
    void invoke("restart_daemon", { pid }).catch((e) => toast(`Couldn't restart hexd: ${e}`));
    return;
  }
  const restart = h("button.btn.small", { type: "button", title: `hexd ${theirs || "(older)"} · app ${ours}` }, "Restart hexd");
  restart.addEventListener("click", () => {
    restart.disabled = true;
    restart.textContent = "Restarting…";
    invoke("restart_daemon", { pid })
      .then(() => toast("Restarting hexd. Your sessions come back in a moment."))
      .catch((e) => toast(`Couldn't restart hexd: ${e}`));
  });
  statusEl.replaceChildren(h("span.warn", {}, "hexd is out of date "), restart);
}

/* ---------- start ---------- */

startUpdateChecks();

$<HTMLButtonElement>("#castBtn").addEventListener("click", () => app.openCast());
$<HTMLButtonElement>("#settingsBtn").addEventListener("click", () => openSettings());
$<HTMLButtonElement>("#instrBtn").addEventListener("click", () => toggleInstructions());
$<HTMLButtonElement>("#searchBtn").addEventListener("click", () => openSearch(app));
$<HTMLButtonElement>("#askBtn").addEventListener("click", () => toggleAssistant());
initDocPanes((path) =>
  // A document inside a piece of work's slot redraws with the slot.
  stage.querySelector(`.work-pane .doc-pane[data-doc="${CSS.escape(path)}"]`)
    ? renderGrid(stage, app)
    : refreshDocPanes(
    stage,
    app,
    path,
    (pid) => L.findPane(L.activeTab(app.ws).layout, pid),
    (pid) => L.activeTab(app.ws).focused === pid,
  ),
);

/** Show a document in a pane beside its session (once), and bring it into view. */
function openDocument(path: string, session: string | null) {
  if (L.openDoc(app.ws, { path, session })) app.layoutChanged();
  const at = L.paneShowingDoc(app.ws, path);
  if (at && at.tab !== app.ws.active) app.switchTab(at.tab);
}
setDocOpener(openDocument);
initInstructions(
  $<HTMLElement>("#instructions"),
  () => {
    const id = focusedSession();
    return (id && sessions.get(id)) || null;
  },
  (s) => app.spells.find((sp) => sp.name === s.spell)?.tool ?? null,
  (path) => openDocument(path, null),
);
window.addEventListener("keydown", onKey, true);
const g = () => config.settings.gestures;
const swipe = { threshold: () => g().swipe_distance };
/** Run what a gesture is set to in settings. `d` is 1 for "next" before any reverse. */
function navigate(id: GestureId, d: 1 | -1) {
  const dir = g().reverse.includes(id) ? (-d as 1 | -1) : d;
  const nav = g()[id];
  if (nav === "sessions") stepSession(dir);
  else if (nav === "tabs") stepTab(dir);
  else if (nav === "projects") cycleProject(dir);
}
const on = (id: GestureId) => () => g()[id] !== "off";
// Two fingers sideways: over the grid and over the tab bar.
installSwipe(stage, (d) => navigate("grid", d), { ...swipe, when: on("grid") });
installSwipe(tabsEl, (d) => navigate("tab_bar", d), { ...swipe, when: on("tab_bar") });
// Two fingers up/down with the modifier, anywhere (without it they scroll the terminal).
// With natural scrolling fingers up gives deltaY > 0; that goes up the sidebar.
const held = (e: WheelEvent) => (g().modifier === "ctrl" ? e.ctrlKey : e.altKey);
installSwipe(document.body, (d) => navigate("vertical", d === 1 ? -1 : 1), {
  ...swipe,
  axis: "y",
  when: (e) => on("vertical")() && held(e),
});
// Three fingers. Only Linux reports these (see gestures.rs); fingers up is dy < 0.
void listen<{ dx: number; dy: number }>("hex://swipe3", ({ payload: { dx, dy } }) => {
  if (Math.abs(dx) > Math.abs(dy)) navigate("three_sideways", dx > 0 ? 1 : -1);
  else navigate("three_vertical", dy > 0 ? 1 : -1);
});
installDrag(app);
setInterval(tick, 1000);

setHome(await homeDir().catch(() => null));
onConfigChange(() => {
  app.terminals.retheme();
  renderChrome();
});
await loadConfig().catch((e) => status(`Couldn't load settings: ${e}`));
initAssistant(app, $<HTMLElement>("#assistant"), focusedSession);
await watchConfig();
renderAll();
await listen<DaemonEvent>(DAEMON_EVENT, (e) => onDaemon(e.payload));
// If we connected before the listener existed, ask for the state again.
// Otherwise the `connected` event (and the lists after it) are still to come.
if (await invoke<boolean>("is_connected")) {
  onDaemon({ type: "connected" });
  await invoke("refresh").catch(() => {});
} else {
  onDaemon({ type: "disconnected" });
}
