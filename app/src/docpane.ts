// Document panes: a plan or review an agent wrote, shown in the grid beside
// its session. Read it rendered, edit it in place, and send your changes
// back to the agent as a diff, which says exactly what you changed rather
// than describing it. Saving a PLAN.md makes a new plan revision.

import { invoke } from "@tauri-apps/api/core";
import type { App } from "./app";
import { describeEdit } from "./diff";
import { renderMarkdown } from "./markdown";
import type { PaneNode } from "./protocol";
import { basename, h, sessionLabel, tilde, toast } from "./ui";

interface DocState {
  path: string;
  /** What's on disk. */
  text: string;
  /** What the agent last saw (it wrote it, or we sent our changes). */
  baseline: string;
  /** The editor's text, while editing. */
  draft: string | null;
  revision: number | null;
  loaded: boolean;
  error: string | null;
  /** Changed on disk while the user had unsaved edits. */
  stale: boolean;
  busy: boolean;
}

const docs = new Map<string, DocState>();
/** Section open/closed choices, per document. */
const sections = new Map<string, boolean>();
let rerender: (path: string) => void = () => {};

function state(path: string): DocState {
  let st = docs.get(path);
  if (!st) {
    st = { path, text: "", baseline: "", draft: null, revision: null, loaded: false, error: null, stale: false, busy: false };
    docs.set(path, st);
    void load(st, true);
  }
  return st;
}

async function load(st: DocState, fresh: boolean) {
  try {
    const doc = await invoke<{ text: string; revision: number | null }>("read_doc", { path: st.path });
    st.text = doc.text;
    st.revision = doc.revision;
    if (fresh || st.draft === null) st.baseline = doc.text;
    st.loaded = true;
    st.error = null;
    st.stale = false;
  } catch (e) {
    st.error = String(e);
  }
  rerender(st.path);
}

/** A document changed on disk: reload it, unless the user is mid-edit. */
export function docChanged(path: string, kind: string) {
  const st = docs.get(path);
  if (!st) return;
  if (st.draft !== null && st.draft !== st.text) {
    st.stale = true;
    rerender(path);
    return;
  }
  // An agent's new version is what it now knows; our own save isn't.
  void load(st, kind !== "edit");
}

export function initDocPanes(update: (path: string) => void) {
  rerender = update;
}

const dirty = (st: DocState) => st.draft !== null && st.draft !== st.text;
const unsent = (st: DocState) => (st.draft ?? st.text) !== st.baseline;

async function save(st: DocState): Promise<boolean> {
  if (st.draft === null || !dirty(st)) return true;
  st.busy = true;
  rerender(st.path);
  try {
    const doc = await invoke<{ text: string; revision: number | null }>("write_doc", { path: st.path, text: st.draft });
    st.text = doc.text;
    st.revision = doc.revision;
    st.stale = false;
    return true;
  } catch (e) {
    toast(`Couldn't save: ${e}`);
    return false;
  } finally {
    st.busy = false;
    rerender(st.path);
  }
}

async function send(app: App, st: DocState, session: string) {
  if (!(await save(st))) return;
  const name = basename(st.path);
  const edit = describeEdit(st.baseline, st.text, name);
  if (!edit) return toast("Nothing to send: it matches what the agent last saw.");
  const plan = name === "PLAN.md";
  const version = st.revision ? ` (now revision ${st.revision})` : "";
  const changes = edit.rewrite
    ? [`I rewrote ${name}${version} in hex. The new version in full:`, "", "````markdown", edit.body, "````"]
    : [`I edited ${name}${version} in hex. My changes:`, "", "```diff", edit.body, "```"];
  const message = [
    ...changes,
    "",
    plan
      ? "Take these into account: keep my edits, adjust anything in the plan that depends on them, and save it with save_plan."
      : "Take these into account and adjust what depends on them; keep my edits.",
  ].join("\n");
  st.busy = true;
  rerender(st.path);
  try {
    await invoke("send_text", { session, text: message });
    st.baseline = st.text;
    const s = app.sessions.get(session);
    toast(`Sent your changes to ${s ? sessionLabel(s) : "the session"}`);
  } catch (e) {
    toast(String(e));
  } finally {
    st.busy = false;
    rerender(st.path);
  }
}

export function buildDocPane(app: App, node: PaneNode, focused: boolean): HTMLElement {
  const doc = node.doc!;
  const st = state(doc.path);
  const session = doc.session ? app.sessions.get(doc.session) : undefined;
  const el = h(`section.pane.doc-pane${focused ? ".focused" : ""}`, { "data-pid": node.id, "data-doc": doc.path });
  el.addEventListener("pointerdown", () => app.focusPane(node.id), true);

  const editing = st.draft !== null;
  const btn = (label: string, run: () => void, primary = false, title?: string) => {
    const b = h(`button.btn.small${primary ? ".primary" : ""}`, { type: "button", title, disabled: st.busy }, label);
    b.addEventListener("click", (e) => {
      e.stopPropagation();
      run();
    });
    return b;
  };
  const close = h("button.icon-btn", { type: "button", "aria-label": "Close pane", title: "Close pane (the file stays)" }, "×");
  close.addEventListener("click", () => app.closePane(node.id));

  const actions: HTMLElement[] = [];
  if (editing) {
    actions.push(
      btn("Done", () => {
        if (!dirty(st)) st.draft = null;
        else void save(st).then((ok) => ok && ((st.draft = null), rerender(st.path)));
        rerender(st.path);
      }),
    );
    if (dirty(st)) actions.push(btn("Save", () => void save(st), false, "Save (Ctrl+S)"));
  } else {
    actions.push(btn("Edit", () => ((st.draft = st.text), rerender(st.path)), false, "Edit in place"));
  }
  if (session && unsent(st)) {
    actions.push(
      btn(`Send changes to ${sessionLabel(session)}`, () => void send(app, st, session.id), true, "Save, then send your edits to the agent as a diff"),
    );
  }

  const head = h(
    "header.pane-head.doc-head",
    { title: doc.path },
    h(
      "div.title",
      {},
      h("span.proj", {}, basename(doc.path)),
      h("span.br", {}, [st.revision ? `revision ${st.revision}` : "", tilde(doc.path.slice(0, -basename(doc.path).length - 1))].filter(Boolean).join(" · ")),
    ),
    h("div.spacer"),
    ...actions,
    close,
  );

  const body = h("div.pane-body.doc-body");
  if (st.stale) {
    const reload = h("button.btn.small", { type: "button" }, "Load theirs");
    reload.addEventListener("click", () => {
      st.draft = null;
      void load(st, true);
    });
    body.append(h("div.doc-note", { role: "status" }, "The agent changed this file while you were editing. Saving keeps your version.", reload));
  }
  if (st.error) {
    body.append(h("p.ins-empty", {}, `Couldn't open ${basename(doc.path)}: ${st.error}`));
  } else if (!st.loaded) {
    body.append(h("p.ins-empty", {}, "Opening…"));
  } else if (editing) {
    const area = h("textarea.doc-edit", { spellcheck: "true", "aria-label": `Edit ${basename(doc.path)}` }) as HTMLTextAreaElement;
    area.value = st.draft ?? "";
    area.addEventListener("input", () => {
      const was = dirty(st);
      st.draft = area.value;
      // Re-render only when the buttons change, so typing isn't interrupted.
      if (was !== dirty(st)) rerender(st.path);
    });
    area.addEventListener("keydown", (e) => {
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "s") {
        e.preventDefault();
        void save(st);
      }
    });
    body.append(area);
  } else {
    const memory = {
      // Plans and reviews read top to bottom: every section starts open.
      get: (key: string) => sections.get(`${doc.path}::${key}`) ?? true,
      set: (key: string, open: boolean) => void sections.set(`${doc.path}::${key}`, open),
    };
    body.append(
      h(
        "div.doc-view",
        {},
        renderMarkdown(st.text, memory, (url) => {
          if (!url.startsWith("#")) void invoke("open_url", { url }).catch((e) => toast(String(e)));
        }),
      ),
    );
  }
  el.append(head, body);
  return el;
}

/** Refresh the panes showing `path` in place (keeps the editor's caret). */
export function refreshDocPanes(stage: HTMLElement, app: App, path: string, find: (pid: string) => PaneNode | undefined, isFocused: (pid: string) => boolean) {
  for (const el of stage.querySelectorAll<HTMLElement>(".doc-pane")) {
    if (el.dataset.doc !== path) continue;
    const pid = el.dataset.pid!;
    const node = find(pid);
    if (!node) continue;
    const area = el.querySelector<HTMLTextAreaElement>("textarea");
    const caret = area && document.activeElement === area ? [area.selectionStart, area.selectionEnd, area.scrollTop] : null;
    const view = el.querySelector(".doc-view");
    const scroll = view?.scrollTop ?? 0;
    const next = buildDocPane(app, node, isFocused(pid));
    next.style.flex = el.style.flex;
    el.replaceWith(next);
    const newArea = next.querySelector<HTMLTextAreaElement>("textarea");
    if (newArea && caret) {
      newArea.focus();
      newArea.setSelectionRange(caret[0], caret[1]);
      newArea.scrollTop = caret[2];
    }
    const newView = next.querySelector(".doc-view");
    if (newView) newView.scrollTop = scroll;
  }
}
