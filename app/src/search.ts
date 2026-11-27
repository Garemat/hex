// Search across sessions: one box over the window that finds text in every
// session's terminal, and in Claude conversations (what you asked, what
// Claude replied), since Claude draws full-screen and keeps its history in
// the transcript. Picking a result shows that session; terminal hits are
// scrolled to and highlighted.

import { invoke } from "@tauri-apps/api/core";
import type { App } from "./app";
import type { SearchHit, SessionInfo } from "./protocol";
import { group, highlight } from "./searchtext";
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
  const results = h("div.search-results", { role: "listbox", "aria-label": "Results" });
  const dlg = h(
    "dialog.search",
    { "aria-label": "Search" },
    h("div.search-bar", {}, input, h("kbd", {}, "Esc")),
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
      meta.textContent = "Finds text in every session's terminal and in Claude conversations.";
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

  const run = () => {
    const query = input.value;
    const mine = ++seq;
    if (query.trim().length < 2) {
      render(query.trim().length ? "" : query, []);
      if (query.trim().length === 1) meta.textContent = "Keep typing…";
      return;
    }
    invoke<SearchHit[]>("search", { query, limit: LIMIT })
      .then((hits) => mine === seq && render(query, hits))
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
