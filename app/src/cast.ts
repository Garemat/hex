// The cast dialog: pick a folder (recent ones are one click) and a spell.
// Worktree creation and project search come in the next round.

import { invoke } from "@tauri-apps/api/core";
import type { App } from "./app";
import type { SessionInfo } from "./protocol";
import { basename, h, tilde } from "./ui";

const RECENT_KEY = "hex.recentFolders";
const RECENT_MAX = 12;

function recents(): string[] {
  try {
    const v = JSON.parse(localStorage.getItem(RECENT_KEY) ?? "[]");
    return Array.isArray(v) ? v.filter((x) => typeof x === "string") : [];
  } catch {
    return [];
  }
}

function remember(folder: string) {
  const list = [folder, ...recents().filter((f) => f !== folder)].slice(0, RECENT_MAX);
  try {
    localStorage.setItem(RECENT_KEY, JSON.stringify(list));
  } catch {
    /* not remembered; fine */
  }
}

/** Remembered folders first, then folders of running sessions. */
function candidates(app: App): string[] {
  const seen = new Set<string>();
  const out: string[] = [];
  const add = (f: string | null | undefined) => {
    if (f && !seen.has(f)) {
      seen.add(f);
      out.push(f);
    }
  };
  recents().forEach(add);
  [...app.sessions.values()].sort((a, b) => b.created_ms - a.created_ms).forEach((s) => add(s.repo?.worktree ?? s.cwd));
  return out;
}

let dialog: HTMLDialogElement | null = null;

export function openCast(app: App, onCast: (s: SessionInfo) => void) {
  dialog?.remove();
  const folders = candidates(app);
  const state = { folder: folders[0] ?? "", spell: app.spells.find((s) => s.name === "claude")?.name ?? app.spells[0]?.name ?? "" };

  const dlg = h("dialog.cast", { "aria-labelledby": "castTitle" });
  dialog = dlg;
  const form = h("form", { method: "dialog" });
  const error = h("div.error", { role: "alert", hidden: true });

  const chips = h("div.chips", { role: "radiogroup", "aria-label": "Recent folders" });
  const input = h("input.field.mono", { id: "castFolder", placeholder: "Folder (empty: your home folder)", spellcheck: "false", autocomplete: "off", list: "castFolders", value: state.folder });
  const datalist = h("datalist", { id: "castFolders" }, ...folders.map((f) => h("option", { value: f })));
  const spells = h("div.spells", { role: "radiogroup", "aria-label": "Spell" });
  const go = h("button.btn.primary", { type: "submit" });

  const render = () => {
    chips.replaceChildren(
      ...folders.slice(0, 3).map((f) => {
        const b = h("button.pick", { type: "button", role: "radio", "aria-checked": state.folder === f ? "true" : "false", title: f }, basename(f) || f, h("span.sub", {}, tilde(f)));
        b.addEventListener("click", () => {
          state.folder = f;
          input.value = f;
          render();
        });
        return b;
      }),
    );
    if (!folders.length) chips.append(h("span.sub", {}, "Folders you cast into show up here."));
    spells.replaceChildren(
      ...app.spells.map((sp) => {
        const b = h("button.pick", { type: "button", role: "radio", "aria-checked": state.spell === sp.name ? "true" : "false" }, h("span", {}, sp.name), h("span.sub", {}, sp.description ?? ""));
        b.addEventListener("click", () => {
          state.spell = sp.name;
          render();
        });
        return b;
      }),
    );
    const where = state.folder ? basename(state.folder) || state.folder : "~";
    go.textContent = `Cast ${state.spell} into ${where}`;
    go.disabled = !state.spell;
  };
  input.addEventListener("input", () => {
    state.folder = input.value.trim();
    render();
  });

  const close = h("button.icon-btn", { type: "button", "aria-label": "Close" }, "×");
  close.addEventListener("click", () => dlg.close());
  form.append(
    h("div.cast-head", {}, h("h2", { id: "castTitle" }, "Cast a spell"), close),
    h(
      "div.cast-body",
      {},
      h("fieldset", {}, h("legend", {}, "Where"), chips, input, datalist),
      h("fieldset", {}, h("legend", {}, "Spell"), spells),
      error,
    ),
    h("div.cast-foot", {}, h("span.hint", {}, "Opens beside the focused pane · ", h("kbd", {}, "Esc"), " to cancel"), go),
  );
  form.addEventListener("submit", async (e) => {
    e.preventDefault();
    go.disabled = true;
    error.hidden = true;
    try {
      const session = await invoke<SessionInfo>("spawn_session", { spell: state.spell, cwd: state.folder || null, cols: 80, rows: 24 });
      if (state.folder) remember(state.folder);
      dlg.close();
      onCast(session);
    } catch (err) {
      error.textContent = String(err);
      error.hidden = false;
      go.disabled = false;
    }
  });
  dlg.addEventListener("close", () => dlg.remove());
  dlg.addEventListener("keydown", (e) => e.stopPropagation());
  dlg.append(form);
  render();
  document.body.append(dlg);
  dlg.showModal();
  (folders.length ? go : input).focus();
}
