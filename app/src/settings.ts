// The settings dialog: theme, shortcuts, gestures and links. Every change
// saves straight to settings.toml; editing the files by hand works too.

import { invoke } from "@tauri-apps/api/core";
import { config, isMac, isWindows, onConfigChange, updateSettings } from "./config";
import { ACTIONS, type Action, comboOf, conflicts, defaults, pretty } from "./keys";
import { h, tilde, toast } from "./ui";

type Section = "appearance" | "keys" | "gestures" | "layouts";
let section: Section = "appearance";
/** The action waiting for a key press, if any. */
let capturing: Action | null = null;
let dialog: HTMLDialogElement | null = null;
let rerender: (() => void) | null = null;

onConfigChange(() => rerender?.());

function save(change: Parameters<typeof updateSettings>[0]) {
  updateSettings(change).catch((e) => toast(`Couldn't save settings: ${e}`));
}

function open(path: string | null | undefined) {
  if (path) invoke("open_path", { path }).catch((e) => toast(String(e)));
}

export function openSettings() {
  if (dialog?.open) return;
  dialog?.remove();
  const dlg = h("dialog.settings", { "aria-labelledby": "setTitle" });
  dialog = dlg;
  const nav = h("nav.set-nav", { "aria-label": "Settings sections" });
  const body = h("div.set-body");

  const render = () => {
    nav.replaceChildren(
      ...(
        [
          ["appearance", "Appearance"],
          ["keys", "Keyboard"],
          ["gestures", "Gestures & links"],
          ["layouts", "Project layouts"],
        ] as [Section, string][]
      ).map(([id, label]) => {
        const b = h("button", { type: "button", "aria-current": section === id ? "true" : "false" }, label);
        b.addEventListener("click", () => {
          section = id;
          capturing = null;
          render();
        });
        return b;
      }),
    );
    const problems = config.problems.length
      ? h("div.problems", { role: "alert" }, h("b", {}, "Problems in your config files"), ...config.problems.map((p) => h("div", {}, p)))
      : null;
    body.replaceChildren(...[problems, ...(section === "appearance" ? appearance() : section === "keys" ? keyboard() : section === "layouts" ? layouts() : gestures())].filter((x): x is HTMLElement => !!x));
  };
  rerender = render;

  const close = h("button.icon-btn", { type: "button", "aria-label": "Close" }, "×");
  close.addEventListener("click", () => dlg.close());
  dlg.append(
    h("div.cast-head", {}, h("h2", { id: "setTitle" }, "Settings"), close),
    h("div.set-wrap", {}, nav, body),
    h(
      "div.cast-foot",
      {},
      h("span.hint", {}, "Saved to ", h("span.mono", {}, tilde(config.settingsPath) || "settings.toml"), " as you go"),
      (() => {
        const b = h("button.btn", { type: "button" }, "Open settings file");
        b.addEventListener("click", () => open(config.settingsPath));
        return b;
      })(),
    ),
  );
  dlg.addEventListener("keydown", (e) => {
    e.stopPropagation();
    if (!capturing) return;
    e.preventDefault();
    if (e.key === "Escape") {
      capturing = null;
      render();
      return;
    }
    const combo = comboOf(e);
    if (!combo) return; // a lone modifier: keep waiting
    const action = capturing;
    capturing = null;
    save((s) => {
      const current = s.keys[action] ?? config.bindings[action];
      if (!current.includes(combo)) s.keys[action] = [...current, combo];
    });
  });
  dlg.addEventListener("cancel", (e) => {
    if (capturing) e.preventDefault(); // Esc cancels the capture, not the dialog
  });
  dlg.addEventListener("close", () => {
    capturing = null;
    rerender = null;
    dlg.remove();
  });
  render();
  document.body.append(dlg);
  dlg.showModal();
}

function appearance(): HTMLElement[] {
  const cards = config.themes.map((t) => {
    const card = h(
      "button.theme-card",
      { type: "button", "aria-pressed": t.id === config.settings.theme ? "true" : "false", title: t.path ? tilde(t.path) : "Built in" },
      h("div.mini", {}, h("div.mini-side", {}, h("i.w"), h("i.a"), h("i.i"), h("i")), h("div.mini-pane", {}, h("b"), h("b"), h("b.s"))),
      h("div.meta", {}, h("span", {}, t.name), h("span.sub", {}, t.builtin ? "built in" : `${t.id}.toml`)),
    );
    // The preview paints with the theme's own colours.
    for (const [k, v] of Object.entries(t.colors)) card.style.setProperty(`--${k}`, v);
    card.addEventListener("click", () => save((s) => (s.theme = t.id)));
    return card;
  });
  const customise = h("button.btn", { type: "button" }, "Customise this theme");
  customise.addEventListener("click", async () => {
    try {
      const path = await invoke<string>("customise_theme", { id: config.settings.theme });
      const id = path.replace(/^.*[/\\]/, "").replace(/\.toml$/, "");
      save((s) => (s.theme = id));
      open(path);
      toast("Opened your copy. Save it and hex picks up the change.");
    } catch (e) {
      toast(String(e));
    }
  });
  const folder = h("button.btn", { type: "button" }, "Open themes folder");
  folder.addEventListener("click", () => invoke<string>("ensure_themes_dir").then(open).catch((e) => toast(String(e))));
  return [
    h(
      "fieldset",
      {},
      h("legend", {}, "Theme"),
      h("div.themes", {}, ...cards),
      h("div.row-actions", {}, customise, folder),
      h(
        "div.preview",
        {},
        "Themes are TOML files in ",
        h("b", {}, tilde(config.themesDir) || "the themes folder"),
        ", next to spells.toml. A file named like a built-in replaces it. Saving a file applies it straight away.",
      ),
    ),
  ];
}

function keyboard(): HTMLElement[] {
  const clash = conflicts(config.bindings);
  const rows = ACTIONS.map(({ id, label }) => {
    const combos = config.bindings[id];
    const overridden = id in config.settings.keys;
    const chips = combos.map((c) => {
      const x = h("button.kbd-x", { type: "button", "aria-label": `Remove ${c}`, title: "Remove" }, "×");
      x.addEventListener("click", () => save((s) => (s.keys[id] = combos.filter((k) => k !== c))));
      return h(`span.kbd-chip${clash.has(c) ? ".clash" : ""}`, { title: clash.has(c) ? `Also bound to ${clash.get(c)!.filter((a) => a !== id).join(", ")}` : c }, pretty(c, isMac), x);
    });
    const add = h("button.btn.small", { type: "button" }, capturing === id ? "Press keys… (Esc cancels)" : "Add");
    add.addEventListener("click", () => {
      capturing = capturing === id ? null : id;
      rerender?.();
    });
    const reset = h("button.btn.small", { type: "button", title: `Back to ${defaults(isMac)[id].map((c) => pretty(c, isMac)).join(", ")}` }, "Reset");
    reset.addEventListener("click", () => save((s) => delete s.keys[id]));
    return h("tr", {}, h("td", {}, label), h("td.combos", {}, h("div.chiprow", {}, ...chips, combos.length ? null : h("span.sub", {}, "none"))), h("td.acts", {}, add, overridden ? reset : null));
  });
  return [
    h(
      "fieldset",
      {},
      h("legend", {}, "Shortcuts"),
      h("table.kb", {}, h("tbody", {}, ...rows, h("tr", {}, h("td", {}, "Go to tab 1–9"), h("td.combos", {}, h("div.chiprow", {}, h("span.kbd-chip", {}, pretty("Alt+1", isMac), " … 9"))), h("td.acts", {}, h("span.sub", {}, "fixed"))))),
      clash.size ? h("div.error", {}, "Some keys do two things; the first action in the list wins.") : null,
      h("div.preview", {}, "App shortcuts take priority over the terminal, so pick combos your shell and agents don't need."),
    ),
  ];
}

function layouts(): HTMLElement[] {
  const rows = config.layouts.map((l) => {
    const edit = h("button.btn.small", { type: "button" }, "Edit");
    edit.addEventListener("click", () => open(l.path));
    return h(
      "tr",
      {},
      h("td", {}, h("div", {}, l.name), h("span.sub", {}, `${l.id}.toml`)),
      h("td", {}, h("span.sub", {}, `${tilde(l.project)} · ${l.shape} · ${l.panes.map((p) => (p.branch ? `${p.spell} (${p.branch})` : p.spell)).join(", ")}`)),
      h("td.acts", {}, edit),
    );
  });
  const create = h("button.btn", { type: "button" }, "New layout file");
  create.addEventListener("click", () =>
    invoke<string>("new_layout_file")
      .then((path) => open(path))
      .catch((e) => toast(String(e))),
  );
  return [
    h(
      "fieldset",
      {},
      h("legend", {}, "Project layouts"),
      rows.length ? h("table.kb", {}, h("tbody", {}, ...rows)) : h("div.preview", {}, "No layouts yet."),
      h("div.row-actions", {}, create),
      h(
        "div.preview",
        {},
        "A layout file opens a whole tab at once: a project, a grid shape and the sessions in it, each in the main clone, a branch's worktree, or a new branch you name when it opens. Files live in ",
        h("b", {}, tilde(config.layoutsDir) || "the layouts folder"),
        "; open them from + in the tab bar.",
      ),
    ),
  ];
}

function gestures(): HTMLElement[] {
  const g = config.settings.gestures;
  const toggle = (label: string, on: boolean, set: (v: boolean) => void, sub: string) => {
    const box = h("input", { type: "checkbox" });
    box.checked = on;
    box.addEventListener("change", () => set(box.checked));
    return h("label.setrow", {}, h("span", {}, h("span", {}, label), h("span.sub.block", {}, sub)), box);
  };
  const distance = h("input", { type: "range", min: 60, max: 320, step: 10, value: g.swipe_distance, "aria-label": "Swipe distance" });
  const distanceValue = h("span.mono", {}, `${g.swipe_distance}px`);
  let timer: number | undefined;
  distance.addEventListener("input", () => {
    distanceValue.textContent = `${distance.value}px`;
    clearTimeout(timer);
    timer = window.setTimeout(() => save((s) => (s.gestures.swipe_distance = Number(distance.value))), 250);
  });
  return [
    h(
      "fieldset",
      {},
      h("legend", {}, "Trackpad"),
      toggle(
        "Two-finger swipe to switch sessions",
        g.swipe_sessions,
        (v) => save((s) => (s.gestures.swipe_sessions = v)),
        "Swipe left or right over the grid to move through sessions in sidebar order, changing tab when needed",
      ),
      toggle(
        "Three-finger swipe to switch tabs",
        g.swipe_tabs,
        (v) => save((s) => (s.gestures.swipe_tabs = v)),
        isMac || isWindows
          ? "Your system keeps three-finger swipes, so swipe with two fingers over the tab bar instead"
          : "Swipe left or right anywhere. Two fingers over the tab bar also works, and is the fallback if your desktop uses three-finger swipes",
      ),
      h("label.setrow", {}, h("span", {}, h("span", {}, "Swipe distance "), distanceValue, h("span.sub.block", {}, "How far to swipe before it switches")), distance),
    ),
    h(
      "fieldset",
      {},
      h("legend", {}, "Links"),
      toggle(
        `Hold ${isMac ? "Cmd" : "Ctrl"} to open links`,
        config.settings.links.require_modifier,
        (v) => save((s) => (s.links.require_modifier = v)),
        "Off: a plain click opens links and files in the terminal",
      ),
    ),
  ];
}
