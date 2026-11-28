// The instructions panel: the files the focused session's agent loads, in
// load order, with sizes and previews. AGENTS.md is the shared source for
// every agent: hex passes it to tools that don't read it themselves (see
// crates/hexd/src/adapters), and a CLAUDE.md only Claude Code reads can be
// moved into it. Files open in hex's editor.

import { invoke } from "@tauri-apps/api/core";
import { startDraft } from "./docpane";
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
  agents: { label: "Shared", hint: "AGENTS.md: the project's instructions for every agent" },
};

const POLL_MS = 4000;
const STORE_KEY = "hex.instructions.open";

interface State {
  el: HTMLElement;
  focused: () => SessionInfo | null;
  /** The tool a session runs ("claude", "codex"). */
  toolOf: (s: SessionInfo) => string | null;
  /** Open a markdown file in hex's editor. */
  openDoc: (path: string) => void;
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

export function initInstructions(el: HTMLElement, focused: () => SessionInfo | null, toolOf: State["toolOf"], openDoc: State["openDoc"]) {
  let open = false;
  try {
    open = localStorage.getItem(STORE_KEY) === "1";
  } catch {
    /* storage unavailable */
  }
  st = { el, focused, toolOf, openDoc, open, cwd: null, data: null, shown: "", error: null, expanded: new Set(), raw: new Set(), sections: new Map(), timer: undefined };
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
    const data = await invoke<Instructions>("get_instructions", { cwd, tool: session ? st.toolOf(session) : null });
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
    body.append(h("p.ins-empty", {}, "Focus a session to see the instruction files its agent loads."));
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
  const loaded = data.files.filter((f) => (f.scope !== "agents" || data.agents_md_used) && !f.conditional);
  const total = loaded.reduce((n, f) => n + tokens(f.bytes), 0);
  const out: HTMLElement[] = [
    h(
      "div.ins-summary",
      {},
      h("b", {}, `~${fmtTokens(total)} tokens`),
      ` in ${loaded.length} ${loaded.length === 1 ? "file" : "files"}, loaded at the start of every conversation here`,
    ),
  ];

  if (data.handoff) out.push(h("p.ins-handoff", {}, data.handoff));
  out.push(...callouts(data));
  out.push(h("ol.ins-list", {}, ...data.files.map((f) => fileRow(f, data.suggested))));
  if (data.files.length === 0) out.push(h("p.ins-empty", {}, "No instruction files apply here."));
  return out;
}

/** Text, minus `@AGENTS.md` import lines, for comparing files. */
const body = (text: string) =>
  text
    .split("\n")
    .filter((l) => !/^\s*@AGENTS(\.override)?\.md\s*$/.test(l))
    .join("\n")
    .trim();

/**
 * Nudges towards one shared file: create AGENTS.md when the checkout has
 * none, and move a CLAUDE.md (which only Claude Code reads) into it.
 */
function callouts(data: Instructions): HTMLElement[] {
  const top = data.suggested.replace(/[\\/]+$/, "");
  const at = (name: string) => data.files.find((f) => f.path === `${top}/${name}` || f.path === `${top}\\${name}`);
  const agents = at("AGENTS.md");
  const claude = at("CLAUDE.md");
  const out: HTMLElement[] = [];
  if (!agents) {
    const create = h("button.btn.small", { type: "button" }, "Create AGENTS.md");
    create.addEventListener("click", () =>
      invoke<string>("create_instructions", { dir: data.suggested, name: "AGENTS.md" })
        .then((path) => {
          // With a CLAUDE.md, start from its text.
          if (claude && body(claude.text)) startDraft(path, `# ${basename(top)}\n\n${body(claude.text)}\n`);
          st!.openDoc(path);
          void refresh();
        })
        .catch((e) => toast(String(e))),
    );
    out.push(
      h(
        "div.ins-callout",
        {},
        h("span", {}, "No AGENTS.md in ", h("b", {}, basename(top)), ". It's the one file every agent's instructions come from."),
        create,
      ),
    );
  } else if (claude && body(claude.text)) {
    const own = body(claude.text);
    if (!body(agents.text).includes(own)) {
      const move = h("button.btn.small", { type: "button" }, "Move into AGENTS.md");
      move.addEventListener("click", () => {
        startDraft(agents.path, `${agents.text.trimEnd()}\n\n## From CLAUDE.md\n\n${own}\n`);
        st!.openDoc(agents.path);
      });
      out.push(
        h(
          "div.ins-callout",
          {},
          h("span", {}, "CLAUDE.md has instructions only Claude Code reads. Move them into AGENTS.md (you tidy and save it), and every agent gets them."),
          move,
        ),
      );
    } else {
      const replace = h("button.btn.small", { type: "button" }, "Replace CLAUDE.md with @AGENTS.md");
      replace.addEventListener("click", () =>
        invoke("write_doc", { path: claude.path, text: "@AGENTS.md\n" })
          .then(() => {
            toast("CLAUDE.md now imports AGENTS.md");
            void refresh();
          })
          .catch((e) => toast(String(e))),
      );
      out.push(h("div.ins-callout", {}, h("span", {}, "AGENTS.md has everything in CLAUDE.md now. Make CLAUDE.md just import it, so there's one file to keep."), replace));
    }
  }
  return out;
}

function fileRow(f: InstructionFile, root: string): HTMLElement {
  const scope = SCOPES[f.scope];
  const open = st!.expanded.has(f.path);
  const used = !!st!.data?.agents_md_used;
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
  // Markdown opens in hex's editor; anything else in your own.
  edit.addEventListener("click", () =>
    /\.md$/i.test(f.path) ? st!.openDoc(f.path) : void invoke("open_path", { path: f.path }).catch((e) => toast(String(e))),
  );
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
  if (f.scope === "agents" && !used) notes.push(st!.data?.handoff ?? "Not loaded by this agent.");
  if (f.truncated) notes.push("Preview cut short; the file is longer.");

  return h(
    `li.ins-item${(f.scope === "agents" && !used) || f.conditional ? ".muted" : ""}`,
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
