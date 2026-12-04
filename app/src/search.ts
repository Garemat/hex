// Search across sessions: one box over the window that finds text in every
// session's terminal, and in Claude conversations (what you asked, what
// Claude replied), since Claude draws full-screen and keeps its history in
// the transcript. Picking a result shows that session; terminal hits are
// scrolled to and highlighted.

import { invoke } from "@tauri-apps/api/core";
import type { App } from "./app";
import type { SearchHit, SessionInfo } from "./protocol";
import { formatQuery, group, highlight, parseQuery, type Query, type Source } from "./searchtext";
import { fmtDuration, h, hexmark, projectName, sessionLabel, stateKey, toast } from "./ui";

const LIMIT = 300;
const DEBOUNCE_MS = 160;

let dialog: HTMLDialogElement | null = null;

const SOURCE_LABEL: Record<SearchHit["source"], string> = { terminal: "Terminal", you: "You", agent: "Claude" };

export function openSearch(app: App, initial = "") {
  if (dialog?.open) {
    dialog.querySelector<HTMLInputElement>("input")?.select();
    return;
  }
  const input = h("input.search-input", {
    type: "search",
    placeholder: "Search every session…",
    "aria-label": "Search every session",
    autocomplete: "off",
    spellcheck: false,
  }) as HTMLInputElement;
  input.value = initial;
  const meta = h("div.search-meta", {});
  const chips = h("div.search-chips", { role: "group", "aria-label": "Filters" });
  const results = h("div.search-results", { role: "listbox", "aria-label": "Results" });
  const dlg = h(
    "dialog.search",
    { "aria-label": "Search" },
    h("div.search-bar", {}, input, h("kbd", {}, "Esc")),
    chips,
    meta,
    results,
  ) as HTMLDialogElement;
  dialog = dlg;
  document.body.append(dlg);

  let options: { el: HTMLElement; open: () => void }[] = [];
  let active = 0;
  let seq = 0;
  let timer: number | undefined;

  const select = (i: number) => {
    if (!options.length) return;
    active = (i + options.length) % options.length;
    options.forEach((o, n) => o.el.setAttribute("aria-selected", String(n === active)));
    options[active].el.scrollIntoView({ block: "nearest" });
  };

  const close = () => dlg.close();

  const render = (query: string, hits: SearchHit[]) => {
    options = [];
    if (!query.trim()) {
      meta.replaceChildren(
        "Finds text in every session's terminal and in Claude conversations. Filters go first: ",
        h("code", {}, "me:"), " your prompts, ",
        h("code", {}, "claude:"), " Claude's replies, ",
        h("code", {}, "term:"), " terminal text, ",
        h("code", {}, "in:project"), ", ",
        h("code", {}, "branch:name"), ".",
      );
      results.replaceChildren();
      return;
    }
    const groups = group(hits);
    meta.textContent = hits.length
      ? `${hits.length >= LIMIT ? `${LIMIT}+` : hits.length} ${hits.length === 1 ? "match" : "matches"} in ${groups.size} ${groups.size === 1 ? "session" : "sessions"}`
      : "No matches.";
    const now = Date.now();
    const sections: HTMLElement[] = [];
    for (const [id, list] of groups) {
      const s: SessionInfo | undefined = app.sessions.get(id);
      if (!s) continue;
      const head = h(
        "div.search-session",
        {},
        h(`span.dot.st-${stateKey(s)}`, {}, hexmark()),
        h("b", {}, projectName(s)),
        h("span.mono", {}, sessionLabel(s)),
      );
      const rows = list.map((hit) => {
        const [before, match, after] = highlight(hit.text, hit.at, [...query].length);
        const when = hit.time_ms ? fmtDuration(now - hit.time_ms) + " ago" : "";
        const row = h(
          "button.search-hit",
          { type: "button", role: "option", "aria-selected": "false" },
          h(`span.src.src-${hit.source}`, {}, SOURCE_LABEL[hit.source]),
          h("span.snippet", {}, before, h("mark", {}, match), after),
          h("span.when", {}, when),
        );
        const open = () => {
          close();
          app.show(id);
          if (hit.source === "terminal") {
            // Let the pane appear before searching its terminal.
            requestAnimationFrame(() => app.terminals.reveal(id, query));
          } else {
            toast(`${SOURCE_LABEL[hit.source]}${when ? `, ${when}` : ""}: in the conversation, not on screen`);
          }
        };
        row.addEventListener("click", open);
        row.addEventListener("mousemove", () => select(options.findIndex((o) => o.el === row)));
        options.push({ el: row, open });
        return row;
      });
      sections.push(h("section", {}, head, ...rows));
    }
    results.replaceChildren(...sections);
    select(0);
  };

  /** Show the filters in `q` as chips that toggle them. */
  const renderChips = (q: Query) => {
    const set = (change: (q: Query) => void) => {
      const next = parseQuery(input.value);
      change(next);
      input.value = formatQuery(next) + (next.text ? "" : " ");
      input.focus();
      run();
    };
    const chip = (label: string, on: boolean, toggle: () => void, title: string) => {
      const b = h("button.search-chip", { type: "button", "aria-pressed": String(on), title }, label);
      b.addEventListener("click", toggle);
      return b;
    };
    const kinds: [Source, string, string][] = [
      ["you", "Me", "Only your prompts (me:)"],
      ["agent", "Claude", "Only Claude's replies (claude:)"],
      ["terminal", "Terminal", "Only terminal text (term:)"],
    ];
    chips.replaceChildren(
      chip("All", q.sources.length === 0, () => set((n) => (n.sources = [])), "Everything"),
      ...kinds.map(([source, label, title]) =>
        chip(label, q.sources.includes(source), () =>
          set((n) => (n.sources = n.sources.includes(source) ? n.sources.filter((s) => s !== source) : [...n.sources, source])),
        title),
      ),
      ...(q.project ? [chip(`in: ${q.project} ×`, true, () => set((n) => (n.project = null)), "Remove the project filter")] : []),
      ...(q.branch ? [chip(`branch: ${q.branch} ×`, true, () => set((n) => (n.branch = null)), "Remove the branch filter")] : []),
    );
  };

  const run = () => {
    const q = parseQuery(input.value);
    renderChips(q);
    const mine = ++seq;
    if (q.text.length < 2) {
      render("", []);
      if (q.text.length === 1) meta.textContent = "Keep typing…";
      return;
    }
    // Project and branch filters pick sessions here; hexd filters the rest.
    const has = (v: string | null | undefined, part: string | null) => !part || (v ?? "").toLowerCase().includes(part.toLowerCase());
    const narrowed = q.project !== null || q.branch !== null;
    const sessions = narrowed
      ? [...app.sessions.values()].filter((s) => has(s.repo?.name ?? "no repo", q.project) && has(s.repo?.branch, q.branch)).map((s) => s.id)
      : [];
    if (narrowed && sessions.length === 0) {
      results.replaceChildren();
      meta.textContent = `No sessions match ${[q.project && `in:${q.project}`, q.branch && `branch:${q.branch}`].filter(Boolean).join(" ")}.`;
      return;
    }
    invoke<SearchHit[]>("search", { query: q.text, limit: LIMIT, sources: q.sources, sessions })
      .then((hits) => mine === seq && render(q.text, hits))
      .catch((e) => mine === seq && (meta.textContent = `Search failed: ${e}`));
  };

  input.addEventListener("input", () => {
    clearTimeout(timer);
    timer = window.setTimeout(run, DEBOUNCE_MS);
  });
  input.addEventListener("keydown", (e) => {
    if (e.key === "ArrowDown") select(active + 1);
    else if (e.key === "ArrowUp") select(active - 1);
    else if (e.key === "Enter") options[active]?.open();
    else return;
    e.preventDefault();
  });
  dlg.addEventListener("click", (e) => {
    if (e.target === dlg) close();
  });
  dlg.addEventListener("close", () => {
    dlg.remove();
    if (dialog === dlg) dialog = null;
  });

  dlg.showModal();
  input.focus();
  input.select();
  run();
}
