// Document panes: a plan or review an agent wrote, shown in the grid beside
// its session. Read it rendered, make quick edits in place, and submit them
// to the agent as a diff, which says exactly what you changed rather
// than describing it. Saving a PLAN.md makes a new plan revision.

import { invoke } from "@tauri-apps/api/core";
import type { App } from "./app";
import { addedRanges, describeEdit } from "./diff";
import { renderMarkdown } from "./markdown";
import type { PaneNode, PlanRevision, SessionInfo } from "./protocol";
import { basename, fmtDuration, h, sessionLabel, tilde, toast } from "./ui";
import { buildBranch } from "./buildbranch";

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
  /** For a plan: its saved revisions, and an older one being looked at. */
  revisions: PlanRevision[];
  viewing: { n: number; text: string } | null;
}

const isPlan = (path: string) => basename(path) === "PLAN.md";
const folderOf = (path: string) => path.slice(0, -basename(path).length - 1);

const docs = new Map<string, DocState>();
/** Text to start editing with when a document next loads (a merge). */
const drafts = new Map<string, string>();

/**
 * Start editing `path` with `text` in place of what's saved (e.g. two files
 * merged, for the user to tidy); nothing is written until they save.
 */
export function startDraft(path: string, text: string) {
  const st = docs.get(path);
  if (st?.loaded) {
    st.draft = text;
    rerender(path);
  } else drafts.set(path, text);
}
/** Section open/closed choices, per document. */
const sections = new Map<string, boolean>();
let rerender: (path: string) => void = () => {};

function state(path: string): DocState {
  let st = docs.get(path);
  if (!st) {
    st = { path, text: "", baseline: "", draft: null, revision: null, loaded: false, error: null, stale: false, busy: false, revisions: [], viewing: null };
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
    const draft = drafts.get(st.path);
    if (draft !== undefined) {
      drafts.delete(st.path);
      st.draft = draft;
    }
    if (isPlan(st.path)) st.revisions = await invoke<PlanRevision[]>("plan_revisions", { folder: folderOf(st.path) }).catch(() => []);
  } catch (e) {
    st.error = String(e);
  }
  rerender(st.path);
}

async function view(st: DocState, n: number) {
  const latest = st.revisions[st.revisions.length - 1]?.n;
  if (n === latest) st.viewing = null;
  else {
    try {
      st.viewing = { n, text: await invoke<string>("read_plan", { folder: folderOf(st.path), revision: n }) };
    } catch (e) {
      toast(String(e));
    }
  }
  rerender(st.path);
}

/** Start a builder from the plan revision on screen, below this pane. */
async function build(app: App, st: DocState, pane: string, planSession: SessionInfo | undefined) {
  const revision = st.viewing?.n ?? st.revision;
  // On the main clone, the build gets a branch of its own.
  const branch = await buildBranch(folderOf(st.path));
  if (branch === null) return;
  st.busy = true;
  rerender(st.path);
  try {
    const s = await invoke<SessionInfo>("build_from_plan", {
      folder: folderOf(st.path),
      revision,
      spell: planSession?.spell ?? null,
      branch: branch ?? null,
    });
    app.sessions.set(s.id, s);
    app.place(s.id, pane, "bottom");
    st.viewing = null;
    toast(`Building from revision ${revision ?? "latest"}`);
  } catch (e) {
    toast(`Couldn't start the build: ${e}`);
  } finally {
    st.busy = false;
    rerender(st.path);
  }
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

/** Save the edits, send them to the agent (if any), and go back to reading. */
async function submit(app: App, st: DocState, session: string | undefined) {
  if (!(await save(st))) return;
  if (session && unsent(st)) await send(app, st, session);
  st.draft = null;
  rerender(st.path);
}

/** How a doc pane sits: on its own, or inside a piece of work's slot. */
export interface DocOptions {
  /** Inside a work pane: no close button of its own. */
  embedded?: boolean;
  /** What Build does (a work builds through hexd); without it, an embedded doc has no Build. */
  build?: { enabled: boolean; why: string; run: () => void };
}

/** Each pane's options, so an in-place refresh keeps them. */
const paneOpts = new WeakMap<HTMLElement, DocOptions>();

export function buildDocPane(app: App, node: PaneNode, focused: boolean, opts: DocOptions = {}): HTMLElement {
  const doc = node.doc!;
  const st = state(doc.path);
  const session = doc.session ? app.sessions.get(doc.session) : undefined;
  const el = h(`section.pane.doc-pane${opts.embedded ? ".embedded" : ""}${focused ? ".focused" : ""}`, {
    "data-pid": node.id,
    "data-doc": doc.path,
    "data-session": doc.session ?? "",
  });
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
  if (isPlan(doc.path) && st.revisions.length > 1 && !editing) {
    const latest = st.revisions[st.revisions.length - 1].n;
    const pickRev = h(
      "select.setsel.doc-rev",
      { "aria-label": "Plan revision", title: "Look at an earlier revision" },
      ...[...st.revisions].reverse().map((r) =>
        h(
          "option",
          { value: String(r.n) },
          `rev ${r.n}${r.n === latest ? " (latest)" : ""}${r.reviewed ? " · reviewed" : ""} · ${fmtDuration(Date.now() - r.saved_ms).replace(/ \d+s$/, "")} ago`,
        ),
      ),
    ) as HTMLSelectElement;
    pickRev.value = String(st.viewing?.n ?? latest);
    pickRev.addEventListener("change", () => void view(st, Number(pickRev.value)));
    actions.push(pickRev);
  }
  if (isPlan(doc.path) && !editing && st.loaded) {
    const which = st.viewing ? `revision ${st.viewing.n}` : "this plan";
    if (opts.build) {
      const b = btn("Build", opts.build.run, !unsent(st), opts.build.why);
      if (!opts.build.enabled || st.viewing) (b as HTMLButtonElement).disabled = true;
      actions.push(b);
    } else if (!opts.embedded) {
      actions.push(btn(st.viewing ? `Build rev ${st.viewing.n}` : "Build", () => void build(app, st, node.id, session), !unsent(st), `Start a builder session from ${which}, below this pane`));
    }
  }
  if (st.viewing) {
    // Looking at an older revision: read-only.
  } else if (editing) {
    // Quick edits only: Cancel, or submit them (saved, and sent to the agent
    // that wrote the file), then back to reading.
    actions.push(btn("Cancel", () => ((st.draft = null), rerender(st.path)), false, "Discard your edits"));
    const label = session ? (isPlan(doc.path) ? "Submit plan" : "Submit changes") : "Save";
    const why = session ? `Save, and send your edits to ${sessionLabel(session)}` : "Save (Ctrl+S)";
    const b = btn(label, () => void submit(app, st, session?.id), true, why);
    if (!dirty(st) && !(session && unsent(st))) (b as HTMLButtonElement).disabled = true;
    actions.push(b);
  } else {
    actions.push(btn("Edit", () => ((st.draft = st.text), rerender(st.path)), false, "Edit in place"));
  }

  const head = h(
    "header.pane-head.doc-head",
    { title: doc.path },
    h(
      "div.title",
      {},
      h("span.proj", {}, basename(doc.path)),
      h("span.br", {}, [st.revision && st.revisions.length < 2 ? `revision ${st.revision}` : "", tilde(folderOf(doc.path))].filter(Boolean).join(" · ")),
    ),
    h("div.spacer"),
    ...actions,
    opts.embedded ? "" : close,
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
  if (st.viewing) {
    const back = h("button.btn.small", { type: "button" }, "Back to the latest");
    back.addEventListener("click", () => ((st.viewing = null), rerender(st.path)));
    body.append(h("div.doc-note.old", { role: "status" }, `You're looking at revision ${st.viewing.n}. Building from it restores it as PLAN.md first.`, back));
  }
  if (st.error) {
    body.append(h("p.ins-empty", {}, `Couldn't open ${basename(doc.path)}: ${st.error}`));
  } else if (!st.loaded) {
    body.append(h("p.ins-empty", {}, "Opening…"));
  } else if (editing) {
    const area = h("textarea.doc-edit", { spellcheck: "true", "aria-label": `Edit ${basename(doc.path)}` }) as HTMLTextAreaElement;
    area.value = st.draft ?? "";
    // Behind the (see-through) editor, the same text with what you've added
    // since the agent last saw it in green: easy to see what's answered.
    const marks = h("div.doc-marks", { "aria-hidden": "true" });
    let queued = false;
    const paint = () => {
      queued = false;
      const text = area.value;
      const parts: (string | HTMLElement)[] = [];
      let at = 0;
      for (const [from, to] of addedRanges(st.baseline, text)) {
        parts.push(text.slice(at, from), h("mark.doc-add", {}, text.slice(from, to)));
        at = to;
      }
      // A trailing newline needs something after it to take up its line.
      parts.push(text.slice(at), "\u200b");
      marks.replaceChildren(...parts);
      marks.scrollTop = area.scrollTop;
    };
    paint();
    area.addEventListener("scroll", () => (marks.scrollTop = area.scrollTop));
    area.addEventListener("input", () => {
      if (!queued) {
        queued = true;
        requestAnimationFrame(paint);
      }
      const was = dirty(st);
      st.draft = area.value;
      // Re-render only when the buttons change, so typing isn't interrupted.
      if (was !== dirty(st)) rerender(st.path);
    });
    area.addEventListener("keydown", (e) => {
      if ((e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "s") {
        e.preventDefault();
        void submit(app, st, session?.id);
      }
    });
    body.append(h("div.doc-edit-wrap", {}, marks, area));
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
        renderMarkdown(st.viewing?.text ?? st.text, memory, (url) => {
          if (!url.startsWith("#")) void invoke("open_url", { url }).catch((e) => toast(String(e)));
        }),
      ),
    );
  }
  el.append(head, body);
  paneOpts.set(el, opts);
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
    // Embedded in a work pane: the work's pane id, and the doc it shows.
    const opts = paneOpts.get(el) ?? {};
    const shown = opts.embedded ? { ...node, doc: { path, session: el.dataset.session || undefined } } : node;
    const next = buildDocPane(app, shown, isFocused(pid), opts);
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
