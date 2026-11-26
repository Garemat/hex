import { Channel, invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { FitAddon } from "@xterm/addon-fit";
import { WebglAddon } from "@xterm/addon-webgl";
import { Terminal } from "@xterm/xterm";
import "@xterm/xterm/css/xterm.css";
import { installSwipe } from "./gestures";
import { DAEMON_EVENT, type DaemonEvent, type SessionInfo, type SpellInfo } from "./protocol";
import "./style.css";

// Until we read the real TTL from transcripts (5m vs 1h buckets), assume 5m.
const CACHE_TTL_MS = 5 * 60 * 1000;

interface View {
  term: Terminal;
  fit: FitAddon;
  el: HTMLElement;
}

const sessions = new Map<string, SessionInfo>();
const views = new Map<string, View>();
let spells: SpellInfo[] = [];
let active: string | null = null;
let reattachPending = false;

const $ = <T extends HTMLElement>(sel: string) => document.querySelector(sel) as T;
const stage = $<HTMLElement>("#stage");
const list = $<HTMLUListElement>("#sessions");
const spellSelect = $<HTMLSelectElement>("#spell");
const cwdInput = $<HTMLInputElement>("#cwd");
const statusBar = $<HTMLElement>("#status");

function ordered(): SessionInfo[] {
  return [...sessions.values()].sort((a, b) => a.created_ms - b.created_ms);
}

function viewFor(id: string): View {
  const existing = views.get(id);
  if (existing) return existing;

  const el = document.createElement("div");
  el.className = "term";
  el.hidden = true;
  stage.append(el);

  const term = new Terminal({
    allowProposedApi: true,
    cursorBlink: true,
    fontFamily: '"JetBrains Mono", "Cascadia Code", Menlo, "DejaVu Sans Mono", monospace',
    fontSize: 13,
    scrollback: 10000,
    theme: { background: "#14121a", foreground: "#e6e1ef", cursor: "#c9a7ff" },
  });
  const fit = new FitAddon();
  term.loadAddon(fit);
  term.open(el);
  try {
    term.loadAddon(new WebglAddon());
  } catch (err) {
    console.warn("WebGL renderer unavailable, using DOM renderer", err);
  }

  term.attachCustomKeyEventHandler((e) => !handleShortcut(e));
  term.onData((data) => void invoke("write_input", { session: id, data }).catch(() => {}));
  term.onResize(({ cols, rows }) => void invoke("resize_session", { session: id, cols, rows }).catch(() => {}));

  const view = { term, fit, el };
  views.set(id, view);
  attach(id, view);
  return view;
}

/** (Re)attach a view to its session. The daemon replays scrollback first. */
function attach(id: string, view: View) {
  view.term.reset();
  const onOutput = new Channel<ArrayBuffer | number[]>();
  onOutput.onmessage = (chunk) => view.term.write(new Uint8Array(chunk));
  invoke("attach_session", { session: id, onOutput })
    .then(() => invoke("resize_session", { session: id, cols: view.term.cols, rows: view.term.rows }))
    .catch((err) => (statusBar.textContent = String(err)));
}

function select(id: string | null) {
  active = id;
  for (const [vid, v] of views) v.el.hidden = vid !== id;
  $<HTMLElement>("#empty").hidden = id !== null;
  if (id) {
    const v = viewFor(id);
    v.el.hidden = false;
    requestAnimationFrame(() => {
      v.fit.fit();
      v.term.focus();
    });
  }
  render();
}

function cycle(direction: 1 | -1) {
  const ids = ordered().map((s) => s.id);
  if (ids.length === 0) return;
  const i = active ? ids.indexOf(active) : -1;
  select(ids[(i + direction + ids.length) % ids.length]);
}

/** Returns true if the key event was a hex shortcut (and was handled). */
function handleShortcut(e: KeyboardEvent): boolean {
  if (e.type !== "keydown") return false;
  if (e.ctrlKey && e.key === "Tab") {
    cycle(e.shiftKey ? -1 : 1);
  } else if (e.ctrlKey && e.shiftKey && e.key.toLowerCase() === "t") {
    spellSelect.focus();
  } else if (e.ctrlKey && (e.key === "PageDown" || e.key === "PageUp")) {
    cycle(e.key === "PageDown" ? 1 : -1);
  } else {
    return false;
  }
  e.preventDefault();
  return true;
}

function fmtDuration(ms: number): string {
  const s = Math.max(0, Math.floor(ms / 1000));
  if (s < 60) return `${s}s`;
  const m = Math.floor(s / 60);
  if (m < 60) return `${m}m ${String(s % 60).padStart(2, "0")}s`;
  return `${Math.floor(m / 60)}h ${m % 60}m`;
}

function stateLabel(s: SessionInfo): string {
  switch (s.state.kind) {
    case "needs_attention":
      return s.state.reason ?? "needs you";
    case "exited":
      return s.state.code === null ? "exited" : `exited (${s.state.code})`;
    case "untracked":
      return "";
    default:
      return s.state.kind;
  }
}

function cacheBadge(s: SessionInfo, now: number): HTMLElement | null {
  if (s.last_activity_ms === null || s.state.kind === "exited") return null;
  const left = s.last_activity_ms + CACHE_TTL_MS - now;
  const el = document.createElement("span");
  el.className = left > 0 ? (left < 60_000 ? "cache cooling" : "cache warm") : "cache cold";
  el.textContent = left > 0 ? `cache ${fmtDuration(left)}` : "cache cold";
  return el;
}

function render() {
  const now = Date.now();
  list.replaceChildren(
    ...ordered().map((s) => {
      const li = document.createElement("li");
      li.className = `session state-${s.state.kind}${s.id === active ? " active" : ""}`;
      li.onclick = () => select(s.id);

      const dot = document.createElement("span");
      dot.className = "dot";
      const title = document.createElement("span");
      title.className = "title";
      title.textContent = s.title;
      title.title = s.cwd ?? "";
      const meta = document.createElement("span");
      meta.className = "meta";
      const label = stateLabel(s);
      meta.textContent = label ? `${label} · ${fmtDuration(now - s.state_since_ms)}` : "";

      const close = document.createElement("button");
      close.className = "close";
      close.textContent = "×";
      close.title = s.state.kind === "exited" ? "Remove" : "Kill";
      close.onclick = (e) => {
        e.stopPropagation();
        void invoke("kill_session", { session: s.id });
      };

      li.append(dot, title, close, meta);
      const cache = cacheBadge(s, now);
      if (cache) li.append(cache);
      return li;
    }),
  );
}

function renderSpells() {
  spellSelect.replaceChildren(
    ...spells.map((sp) => {
      const opt = document.createElement("option");
      opt.value = sp.name;
      opt.textContent = sp.name;
      opt.title = sp.description ?? "";
      return opt;
    }),
  );
}

function removeSession(id: string) {
  sessions.delete(id);
  const v = views.get(id);
  if (v) {
    v.term.dispose();
    v.el.remove();
    views.delete(id);
  }
  if (active === id) select(ordered()[0]?.id ?? null);
}

function onDaemon(ev: DaemonEvent) {
  switch (ev.type) {
    case "spells":
      spells = ev.spells;
      renderSpells();
      break;
    case "sessions":
      sessions.clear();
      for (const s of ev.sessions) sessions.set(s.id, s);
      // Drop terminals whose sessions are gone (e.g. hexd restarted).
      for (const id of [...views.keys()]) if (!sessions.has(id)) removeSession(id);
      if (reattachPending) {
        reattachPending = false;
        for (const [id, v] of views) attach(id, v);
      }
      if (!active && ev.sessions.length) select(ev.sessions[0].id);
      break;
    case "session_updated":
      sessions.set(ev.session.id, ev.session);
      break;
    case "session_removed":
      removeSession(ev.session);
      break;
    case "error":
      statusBar.textContent = ev.message;
      break;
    case "connected":
      // The session list follows; reattach once we know which sessions survived.
      reattachPending = views.size > 0;
      document.body.classList.remove("offline");
      statusBar.textContent = "Connected to hexd";
      break;
    case "disconnected":
      document.body.classList.add("offline");
      statusBar.textContent = "Reconnecting to hexd…";
      break;
    case "welcome":
      statusBar.textContent = `hexd pid ${ev.daemon_pid}`;
      break;
  }
  render();
}

$<HTMLFormElement>("#cast").addEventListener("submit", async (e) => {
  e.preventDefault();
  try {
    const session = await invoke<SessionInfo>("spawn_session", {
      spell: spellSelect.value,
      cwd: cwdInput.value.trim() || null,
      cols: 80,
      rows: 24,
    });
    sessions.set(session.id, session);
    select(session.id);
  } catch (err) {
    statusBar.textContent = String(err);
  }
});

window.addEventListener("keydown", (e) => void handleShortcut(e));
window.addEventListener("resize", () => {
  if (active) views.get(active)?.fit.fit();
});
installSwipe(stage, cycle);
setInterval(render, 1000);

await listen<DaemonEvent>(DAEMON_EVENT, (e) => onDaemon(e.payload));
// If we connected before the listener existed, ask for the state again.
// Otherwise the `connected` event (and the lists after it) are still to come.
if (await invoke<boolean>("is_connected")) {
  await invoke("refresh").catch(() => {});
} else {
  onDaemon({ type: "disconnected" });
}
