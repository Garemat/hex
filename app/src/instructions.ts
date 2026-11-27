// The instructions panel: the CLAUDE.md stack the focused session loads, in
// load order, with sizes, previews and quick edit. hexd finds the files the
// way Claude Code does (see crates/hexd/src/instructions.rs).

import { invoke } from "@tauri-apps/api/core";
import type { InstructionFile, InstructionScope, Instructions, SessionInfo } from "./protocol";
import { renderMarkdown } from "./markdown";
import { fmtTokens, relativeTo, tokens } from "./tokens";
import { basename, h, sessionLabel, tilde, toast } from "./ui";

const SCOPES: Record<InstructionScope, { label: string; hint: string }> = {
  managed: { label: "Managed", hint: "Set by your organisation for every project" },
  user: { label: "You", hint: "Yours, for every project (~/.claude)" },
  project: { label: "Project", hint: "Shared with everyone on the project" },
  rules: { label: "Rule", hint: "A project rule in .claude/rules" },
  local: { label: "Local", hint: "Just you, in this project (usually git-ignored)" },
  import: { label: "Import", hint: "Pulled in by an @path line in the file above" },
  agents: { label: "AGENTS.md", hint: "Read by other agents. Claude reads it only if a CLAUDE.md imports it" },
};

const POLL_MS = 4000;
const STORE_KEY = "hex.instructions.open";

interface State {
  el: HTMLElement;
  focused: () => SessionInfo | null;
  open: boolean;
  cwd: string | null;
  data: Instructions | null;
  /** JSON of `data`, to skip re-rendering when nothing changed. */
  shown: string;
  error: string | null;
  expanded: Set<string>;
  /** Files shown as plain source instead of formatted. */
  raw: Set<string>;
  /** Sections the user opened or closed, by `path::heading key`. */
  sections: Map<string, boolean>;
  timer: number | undefined;
}

let st: State | null = null;

export function initInstructions(el: HTMLElement, focused: () => SessionInfo | null) {
  let open = false;
  try {
    open = localStorage.getItem(STORE_KEY) === "1";
  } catch {
    /* storage unavailable */
  }
  st = { el, focused, open, cwd: null, data: null, shown: "", error: null, expanded: new Set(), raw: new Set(), sections: new Map(), timer: undefined };
  window.addEventListener("focus", () => void refresh());
  apply();
}

export function toggleInstructions(force?: boolean) {
  if (!st) return;
  st.open = force ?? !st.open;
  try {
    localStorage.setItem(STORE_KEY, st.open ? "1" : "0");
  } catch {
    /* storage unavailable */
  }
  apply();
}

/** Call when focus or sessions change; cheap when the folder is the same. */
export function instructionsFocusChanged() {
  if (!st?.open) return;
  const cwd = st.focused()?.cwd ?? null;
  if (cwd !== st.cwd) void refresh();
}

function apply() {
  if (!st) return;
  st.el.hidden = !st.open;
  document.getElementById("instrBtn")?.setAttribute("aria-pressed", String(st.open));
  clearInterval(st.timer);
  if (st.open) {
    st.timer = window.setInterval(() => {
      if (document.visibilityState === "visible") void refresh();
    }, POLL_MS);
    st.shown = "";
    void refresh();
  }
}

async function refresh() {
  if (!st?.open) return;
  const session = st.focused();
  const cwd = session?.cwd ?? null;
  if (cwd !== st.cwd) {
    st.cwd = cwd;
    st.data = null;
    st.shown = "";
    st.expanded.clear();
    st.raw.clear();
    st.sections.clear();
  }
  if (!cwd) return render(session);
  try {
    const data = await invoke<Instructions>("get_instructions", { cwd });
    if (st.cwd !== cwd) return; // focus moved on while we waited
    st.data = data;
    st.error = null;
    if (st.expanded.size === 0) {
      const first = data.files.find((f) => f.scope === "project" || f.scope === "local");
      if (first) st.expanded.add(first.path);
    }
  } catch (e) {
    st.error = String(e);
  }
  const key = JSON.stringify([st.data, st.error, [...st.expanded], [...st.raw]]);
  if (key !== st.shown) {
    st.shown = key;
    render(session);
  }
}

function render(session: SessionInfo | null) {
  if (!st) return;
  const close = h("button.icon-btn", { type: "button", "aria-label": "Close instructions", title: "Close" }, "×");
  close.addEventListener("click", () => toggleInstructions(false));
  const head = h(
    "header.ins-head",
    {},
    h("div", {}, h("div.ins-title", {}, "Instructions"), session ? h("div.sub", {}, `${sessionLabel(session)} · ${tilde(session.cwd)}`) : ""),
    close,
  );

  const scroll = st.el.querySelector(".ins-body")?.scrollTop ?? 0;
  const body = h("div.ins-body");
  if (!session || !session.cwd) {
    body.append(h("p.ins-empty", {}, "Focus a session to see the CLAUDE.md files it loads."));
  } else if (st.error) {
    body.append(h("p.ins-empty", {}, `Couldn't read the instructions: ${st.error}`));
  } else if (!st.data) {
    body.append(h("p.ins-empty", {}, "Reading…"));
  } else {
    body.append(...content(st.data));
  }
  st.el.replaceChildren(head, body);
  body.scrollTop = scroll;
}

function content(data: Instructions): HTMLElement[] {
  const loaded = data.files.filter((f) => f.scope !== "agents" && !f.conditional);
  const total = loaded.reduce((n, f) => n + tokens(f.bytes), 0);
  const out: HTMLElement[] = [
    h(
      "div.ins-summary",
      {},
      h("b", {}, `~${fmtTokens(total)} tokens`),
      ` in ${loaded.length} ${loaded.length === 1 ? "file" : "files"}, loaded at the start of every conversation here`,
    ),
  ];

  const inCheckout = data.files.some((f) => (f.scope === "project" || f.scope === "local") && f.path.startsWith(data.suggested));
  if (!inCheckout) {
    const create = h("button.btn.small", { type: "button" }, "Create CLAUDE.md");
    create.addEventListener("click", () =>
      invoke<string>("create_instructions", { dir: data.suggested })
        .then((path) => invoke("open_path", { path }))
        .then(() => {
          toast("Created. Save it and it shows up here.");
          void refresh();
        })
        .catch((e) => toast(String(e))),
    );
    out.push(h("div.ins-callout", {}, h("span", {}, "No CLAUDE.md in ", h("b", {}, basename(data.suggested)), " yet."), create));
  }

  out.push(h("ol.ins-list", {}, ...data.files.map((f) => fileRow(f, data.suggested))));
  if (data.files.length === 0) out.push(h("p.ins-empty", {}, "No instruction files apply here."));
  return out;
}

function fileRow(f: InstructionFile, root: string): HTMLElement {
  const scope = SCOPES[f.scope];
  const open = st!.expanded.has(f.path);
  const toggle = h(
    "button.ins-file",
    { type: "button", "aria-expanded": String(open), title: tilde(f.path) },
    h(`span.ins-chip.sc-${f.scope}`, { title: scope.hint }, scope.label),
    h("span.ins-name", {}, relativeTo(f.path, root) ?? tilde(f.path)),
    h("span.ins-meta", {}, `${f.lines} ${f.lines === 1 ? "line" : "lines"} · ~${fmtTokens(tokens(f.bytes))}`),
  );
  toggle.addEventListener("click", () => {
    if (st!.expanded.has(f.path)) st!.expanded.delete(f.path);
    else st!.expanded.add(f.path);
    st!.shown = "";
    void refresh();
  });

  const edit = h("button.btn.small", { type: "button" }, "Edit");
  edit.addEventListener("click", () => invoke("open_path", { path: f.path }).catch((e) => toast(String(e))));
  const reveal = h("button.btn.small", { type: "button" }, "Show in folder");
  reveal.addEventListener("click", () => invoke("reveal_path", { path: f.path }).catch((e) => toast(String(e))));

  const raw = st!.raw.has(f.path);
  const source = h("button.btn.small", { type: "button", "aria-pressed": String(raw) }, raw ? "Formatted" : "Source");
  source.addEventListener("click", () => {
    if (raw) st!.raw.delete(f.path);
    else st!.raw.add(f.path);
    void refresh();
  });
  const memory = {
    get: (key: string) => st!.sections.get(`${f.path}::${key}`),
    set: (key: string, open: boolean) => void st!.sections.set(`${f.path}::${key}`, open),
  };
  const openLink = (url: string) => {
    if (!url.startsWith("#")) void invoke("open_url", { url }).catch((e) => toast(String(e)));
  };
  const preview = !f.text.trim()
    ? h("div.ins-text", {}, "(empty)")
    : raw || !/\.(md|markdown)$/i.test(f.path)
      ? h("pre.ins-text", {}, f.text)
      : h("div.ins-text.ins-md", {}, renderMarkdown(f.text, memory, openLink));

  const notes: string[] = [];
  if (f.conditional) notes.push("Loads only when Claude works on files matching its paths:");
  if (f.scope === "agents") notes.push("Not loaded by Claude unless a CLAUDE.md imports it.");
  if (f.truncated) notes.push("Preview cut short; the file is longer.");

  return h(
    `li.ins-item${f.scope === "agents" || f.conditional ? ".muted" : ""}`,
    { style: `--depth: ${f.depth}` },
    toggle,
    open
      ? h(
          "div.ins-open",
          {},
          ...notes.map((n) => h("p.ins-note", {}, n)),
          preview,
          h("div.ins-acts", {}, h("span.ins-path", {}, tilde(f.path)), source, edit, reveal),
        )
      : "",
  );
}
