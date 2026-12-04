// Settings: its own screen over the whole window, pages grouped on the
// left. Every change saves straight to settings.toml (or the file it
// belongs to); editing the files by hand works too. docs/UI.md.

import { invoke } from "@tauri-apps/api/core";
import { type AgentDef, type AgentInfo, agents as agentList, loadAgents, onAgents, saveAgent } from "./agents";
import { type AssistantSettings, config, DEFAULT_ROUTES, type Route, type GestureId, isLinux, isMac, type Nav, onConfigChange, type Provider, updateSettings } from "./config";
import { allEfforts, loadProviders, modelSelect, onProviders, provider as providerOf, providerLabel, providers } from "./catalog";
import { ACTIONS, type Action, comboOf, conflicts, defaults, pretty } from "./keys";
import { h, tilde, toast } from "./ui";
import { limitsOf } from "./limitsfoot";
import { customTools } from "./endpoints";
import { listEditor } from "./listedit";
import { changed, EXTRAS, matches, type Page, read, type Setting, SETTINGS, shown, type Value, write } from "./settingsSchema";

export type Section = Page | "changed";

/** The pages, by group, each with one line saying what it's for. */
const PAGES: { group: string; pages: [Section, string, string][] }[] = [
  {
    group: "Look and feel",
    pages: [
      ["appearance", "Appearance", "The theme hex and its terminals use."],
      ["keys", "Keyboard", "Shortcuts for hex's own actions. They take priority over the terminal."],
      ["gestures", "Gestures and links", "Trackpad swipes, and how links in terminals open."],
      ["layouts", "Project layouts", "Files that open a whole tab of sessions at once."],
    ],
  },
  {
    group: "Work",
    pages: [
      ["assistant", "Assistant", "The assistant that answers questions about your sessions and starts work for you."],
      ["agents", "Agents", "Which tool new work starts on, and the agents teams and hex run."],
      ["reviews", "Reviews", "A second opinion on plans, and checking finished builds against them."],
      ["sandboxes", "Sandboxes", "Docker sandboxes on this machine and in Docker's cloud: what they start with, what the agent is told, and how the cloud is billed."],
      ["tools", "Custom tools", "Agent tools of your own, and models on other servers."],
    ],
  },
  {
    group: "hex",
    pages: [
      ["usage", "Usage", "Token and cost totals, and plan limits."],
      ["startup", "Startup", "Starting hex's sessions when you log in."],
    ],
  },
];

const BODY: Record<Section, () => HTMLElement[]> = {
  changed: () => changedPage(),
  appearance: () => appearance(),
  keys: () => keyboard(),
  gestures: () => gestures(),
  layouts: () => layouts(),
  assistant: () => assistant(),
  agents: () => agentsSection(),
  reviews: () => reviews(),
  sandboxes: () => sandboxes(),
  tools: () => customTools(() => rerender?.()),
  usage: () => usage(),
  startup: () => startup(),
};

let section: Section = "appearance";
/** What's typed in the search box. */
let query = "";
/** The action waiting for a key press, if any. */
let capturing: Action | null = null;
let dialog: HTMLDialogElement | null = null;
let rerender: (() => void) | null = null;

onConfigChange(() => rerender?.());
onAgents(() => rerender?.());
onProviders(() => rerender?.());
window.addEventListener("hex-connection", () => rerender?.());

function save(change: Parameters<typeof updateSettings>[0]) {
  updateSettings(change).catch((e) => toast(`Couldn't save settings: ${e}`));
}

function open(path: string | null | undefined) {
  if (path) invoke("open_path", { path }).catch((e) => toast(String(e)));
}

/** A setting: what it is and what it does on the left, its control on the right. */
function setRow(label: string, sub: string, ...controls: (HTMLElement | string)[]): HTMLElement {
  return h("label.setrow", {}, h("span", {}, h("span", {}, label), sub ? h("span.sub.block", {}, sub) : ""), h("span.setctl", {}, ...controls));
}

/** A setting from the registry, drawn as its row. `marked`: say when it's
 * changed, with a way back to the default (search and Changed). */
function settingRow(def: Setting, marked = false): HTMLElement {
  const value = read(config.settings, def.key) ?? def.default;
  const blocked = def.when?.();
  const why = typeof blocked === "string" ? blocked : "";
  const set = (v: Value) => save((st) => write(st, def.key, v));
  let control: HTMLElement;
  if ("bool" in def.kind) {
    const box = h("input", { type: "checkbox", "aria-label": def.label }) as HTMLInputElement;
    box.checked = !!value;
    box.disabled = !!why;
    box.addEventListener("change", () => set(box.checked));
    control = box;
  } else if ("choice" in def.kind) {
    control = select(String(value), def.kind.choice, def.label, (v) => set(typeof def.default === "number" ? Number(v) : v), !!why);
  } else if ("number" in def.kind) {
    const { min, max, unit } = def.kind.number;
    const el = h("input.setnum", { type: "number", min, max, step: 1, value: Number(value), "aria-label": def.label }) as HTMLInputElement;
    el.disabled = !!why;
    el.addEventListener("change", () => {
      const v = Math.round(Number(el.value));
      if (Number.isFinite(v) && v >= min && v <= max) set(v);
      else el.value = String(value);
    });
    control = h("span.setctl", {}, el, unit ? h("span.sub", {}, unit) : "");
  } else {
    const el = h("input.settext", { type: "text", value: String(value), placeholder: def.kind.text.placeholder, "aria-label": def.label, spellcheck: false, autocomplete: "off" }) as HTMLInputElement;
    el.disabled = !!why;
    el.addEventListener("change", () => set(el.value.trim()));
    control = el;
  }
  const isChanged = marked && changed(config.settings, def);
  const reset = h("button.set-link", { type: "button" }, `Reset to ${shown(def, def.default)}`);
  reset.addEventListener("click", (e) => {
    e.preventDefault();
    set(def.default);
  });
  return h(
    "label.setrow",
    {},
    h("span", {}, h("span", {}, def.label, isChanged ? h("span.set-changed", {}, "changed") : ""), h("span.sub.block", {}, why || def.help)),
    h("span.setctl", {}, isChanged ? reset : "", control),
  );
}

/** The registry's rows for one group of a page, in order. */
function rows(page: Page, group: string): HTMLElement[] {
  return SETTINGS.filter((d) => d.page === page && d.group === group).map((d) => settingRow(d));
}

const pageLabel = (id: Section) => (id === "changed" ? "Changed from default" : (PAGES.flatMap((g) => g.pages).find(([p]) => p === id)?.[1] ?? id));

/** Settings and editors matching the search, by page. */
function hits(q: string) {
  const settings = SETTINGS.filter((d) => matches(q, pageLabel(d.page), d.group, d.label, d.help));
  const extras = EXTRAS.filter((x) => matches(q, pageLabel(x.page), x.group, x.label, x.help));
  return { settings, extras, count: (p: Page) => settings.filter((d) => d.page === p).length + extras.filter((x) => x.page === p).length };
}

function searchPage(q: string, go: (p: Section) => void): HTMLElement[] {
  const { settings, extras } = hits(q);
  const total = settings.length + extras.length;
  const pages = [...new Set([...settings.map((d) => d.page), ...extras.map((x) => x.page)])];
  const order = PAGES.flatMap((g) => g.pages.map(([id]) => id));
  pages.sort((a, b) => order.indexOf(a) - order.indexOf(b));
  if (!total) return [h("p.set-lead", {}, "Nothing matches. Try another word, or look through the pages on the left.")];
  return pages.map((page) => {
    const openPage = h("button.set-link", { type: "button" }, "Open page");
    openPage.addEventListener("click", () => go(page));
    const items = [
      ...settings.filter((d) => d.page === page).map((d) => settingRow(d, true)),
      ...extras
        .filter((x) => x.page === page)
        .map((x) => {
          const b = h("button.set-jump", { type: "button" }, h("span", {}, h("span", {}, x.label), h("span.sub.block", {}, x.help)), h("span", { "aria-hidden": "true" }, "›"));
          b.addEventListener("click", () => go(page));
          return b;
        }),
    ];
    return h("fieldset", {}, h("legend", {}, h("span.set-crumb", {}, pageLabel(page), openPage)), ...items);
  });
}

function changedPage(): HTMLElement[] {
  const list = SETTINGS.filter((d) => changed(config.settings, d));
  return list.length
    ? [h("fieldset", {}, h("legend", {}, `${list.length} changed`), ...list.map((d) => settingRow(d, true)))]
    : [h("p.set-lead", {}, "Everything listed here is at its default. Themes, shortcuts, agents and kits have their own pages.")];
}

let version = "";
void invoke<string>("app_build")
  .then((v) => {
    version = v;
    rerender?.();
  })
  .catch(() => {});

/** Settings fills the window: pages on the left, the open page on the right. */
export function openSettings(start?: Section) {
  if (start) section = start;
  void loadProviders(true);
  if (dialog?.open) {
    rerender?.();
    return;
  }
  dialog?.remove();
  const dlg = h("dialog.settings", { "aria-labelledby": "setTitle" });
  dialog = dlg;
  const nav = h("nav.set-nav", { "aria-label": "Settings pages" });
  const search = h("input", { id: "setSearch", type: "search", placeholder: "Search settings", "aria-label": "Search settings", spellcheck: false, autocomplete: "off" }) as HTMLInputElement;
  search.value = query;
  const find = h("label.set-find", { for: "setSearch" }, h("span", { "aria-hidden": "true" }, "⌕"), search);
  const about = h("div.set-about");
  const page = h("div.set-page");
  const content = h("div.set-content");

  const go = (id: Section) => {
    section = id;
    capturing = null;
    query = "";
    search.value = "";
    render();
    content.scrollTop = 0;
  };
  const render = () => {
    const q = query.trim();
    const found = q ? hits(q) : null;
    const navButton = (id: Section, label: string, count?: number) => {
      const n = found && id !== "changed" ? found.count(id) : null;
      const b = h(
        `button${n === 0 ? ".dim" : ""}`,
        { type: "button", "aria-current": !q && section === id ? "page" : "false" },
        label,
        n ? h("span.set-count", {}, String(n)) : count ? h("span.set-count", {}, String(count)) : "",
      );
      b.addEventListener("click", () => go(id));
      return b;
    };
    const changedCount = SETTINGS.filter((d) => changed(config.settings, d)).length;
    nav.replaceChildren(
      ...PAGES.flatMap(({ group, pages }) => [h("span.set-ng", {}, group), ...pages.map(([id, label]) => navButton(id, label))]),
      navButton("changed", "Changed from default", changedCount),
    );
    const offline = document.body.classList.contains("offline");
    const folder = h("button.set-link", { type: "button" }, "Open the settings file");
    folder.addEventListener("click", () => open(config.settingsPath));
    about.replaceChildren(
      h("span", {}, `hex${version ? ` ${version}` : ""} · hexd `, h(offline ? "span.warn" : "span.ok", {}, offline ? "● reconnecting…" : "● connected")),
      folder,
    );
    const [, label, lead] =
      section === "changed"
        ? [section, "Changed from default", "Settings you've changed, with a way back to each default."]
        : PAGES.flatMap((g) => g.pages).find(([id]) => id === section)!;
    const problems = config.problems.length
      ? h("div.problems", { role: "alert" }, h("b", {}, "Problems in your config files"), ...config.problems.map((p) => h("div", {}, p)))
      : null;
    if (found) {
      const total = found.settings.length + found.extras.length;
      page.replaceChildren(h("header.set-head", {}, h("h1", { id: "setTitle" }, total ? `${total} ${total === 1 ? "match" : "matches"} for “${q}”` : `No matches for “${q}”`), total ? h("p.set-lead", {}, "Change them here, or open their page.") : ""), ...searchPage(q, go));
      return;
    }
    page.replaceChildren(h("header.set-head", {}, h("h1", { id: "setTitle" }, label), h("p.set-lead", {}, lead)), ...[problems, ...BODY[section]()].filter((x): x is HTMLElement => !!x));
  };
  rerender = render;

  const close = h("button.set-close", { type: "button", "aria-label": "Close settings" }, "×");
  close.addEventListener("click", () => dlg.close());
  content.append(h("div.set-closer", {}, close, h("span", { "aria-hidden": "true" }, "ESC")), page);
  dlg.append(h("div.set-side", {}, find, nav, about), content);
  search.addEventListener("input", () => {
    query = search.value;
    render();
    content.scrollTop = 0;
  });
  search.addEventListener("keydown", (e) => {
    // Esc clears the search first, then closes Settings.
    if (e.key === "Escape" && search.value) {
      e.preventDefault();
      e.stopPropagation();
      query = "";
      search.value = "";
      render();
    }
  });
  dlg.addEventListener("keydown", (e) => {
    e.stopPropagation();
    if (!capturing && (e.ctrlKey || e.metaKey) && e.key.toLowerCase() === "f") {
      e.preventDefault();
      search.focus();
      search.select();
      return;
    }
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
  const list = listEditor({
    label: "Project layouts",
    rows: config.layouts.map((l) => ({
      key: l.id,
      name: l.name,
      summary: `${tilde(l.project)} · ${l.shape} · ${l.panes.map((p) => (p.branch ? `${p.spell} (${p.branch})` : p.spell)).join(", ")}`,
      action: { label: "Edit file", run: () => open(l.path) },
    })),
    open: null,
    setOpen: () => {},
    add: {
      label: "New layout file",
      run: () =>
        void invoke<string>("new_layout_file")
          .then((path) => open(path))
          .catch((e) => toast(String(e))),
    },
    empty: "No layouts yet.",
  });
  return [
    h(
      "fieldset",
      {},
      h("legend", {}, "Project layouts"),
      h(
        "div.preview",
        {},
        "A layout file opens a whole tab at once: a project, a grid shape and the sessions in it, each in the main clone, a branch's worktree, or a new branch you name when it opens. Files live in ",
        h("b", {}, tilde(config.layoutsDir) || "the layouts folder"),
        "; open them from + in the tab bar.",
      ),
      list,
    ),
  ];
}

const NAVS: [Nav, string][] = [
  ["sessions", "Sessions"],
  ["tabs", "Tabs"],
  ["projects", "Projects"],
  ["off", "Off"],
];

const GESTURES: { id: GestureId; label: string; sub: string; linux?: boolean }[] = [
  { id: "grid", label: "Two fingers sideways over the grid", sub: "Up and down scrolls the terminal" },
  { id: "tab_bar", label: "Two fingers sideways over the tab bar", sub: "" },
  { id: "vertical", label: "Two fingers up or down, holding", sub: "Anywhere in the window" },
  { id: "three_sideways", label: "Three fingers sideways", sub: "Anywhere. Set it off if your desktop uses these", linux: true },
  { id: "three_vertical", label: "Three fingers up or down", sub: "Anywhere. Set it off if your desktop uses these", linux: true },
];

function select<T extends string>(value: T, options: [T, string][], label: string, set: (v: T) => void, disabled = false) {
  const el = h("select.setsel", { "aria-label": label }, ...options.map(([v, text]) => h("option", { value: v }, text))) as HTMLSelectElement;
  el.value = value;
  el.disabled = disabled;
  el.addEventListener("change", () => set(el.value as T));
  return el;
}

function gestureRow(row: (typeof GESTURES)[number]): HTMLElement {
  const g = config.settings.gestures;
  const unavailable = row.linux === true && !isLinux;
  const modifier =
    row.id === "vertical"
      ? [" ", select(g.modifier, [["alt", isMac ? "Option" : "Alt"], ["ctrl", "Ctrl"]], "Modifier", (v) => save((s) => (s.gestures.modifier = v)))]
      : [];
  const reverse = h("input", { type: "checkbox", "aria-label": `Reverse ${row.label.toLowerCase()}` }) as HTMLInputElement;
  reverse.checked = g.reverse.includes(row.id);
  reverse.disabled = unavailable;
  reverse.addEventListener("change", () =>
    save((s) => {
      s.gestures.reverse = s.gestures.reverse.filter((id) => id !== row.id);
      if (reverse.checked) s.gestures.reverse.push(row.id);
    }),
  );
  const sub = unavailable ? "Your system keeps three-finger swipes for itself" : row.sub;
  return h(
    `tr${unavailable ? ".off" : ""}`,
    {},
    h("td", {}, h("div", {}, row.label, ...modifier), sub ? h("span.sub", {}, sub) : ""),
    h("td", {}, select(unavailable ? "off" : g[row.id], NAVS, row.label, (v) => save((s) => (s.gestures[row.id] = v)), unavailable)),
    h("td.acts", {}, h("label.rev", {}, reverse, "Reverse")),
  );
}

function startup(): HTMLElement[] {
  const box = h("input", { type: "checkbox", disabled: true, "aria-label": "Start hex sessions at login" }) as HTMLInputElement;
  const detail = h("span.sub.block", {}, "Starts hexd when you log in, so sessions are back after a reboot before you open hex. No window opens.");
  const command = h("div.preview", {});
  const show = (s: { enabled: boolean; command: string }) => {
    box.checked = s.enabled;
    box.disabled = false;
    command.textContent = `Runs ${s.command}`;
  };
  invoke<{ enabled: boolean; command: string }>("autostart_status").then(show).catch((e) => (command.textContent = String(e)));
  box.addEventListener("change", () => {
    box.disabled = true;
    invoke<{ enabled: boolean; command: string }>("set_autostart", { enabled: box.checked })
      .then(show)
      .catch((e) => {
        toast(`Couldn't change start at login: ${e}`);
        box.checked = !box.checked;
        box.disabled = false;
      });
  });
  return [
    h(
      "fieldset",
      {},
      h("legend", {}, "Startup"),
      h("label.setrow", {}, h("span", {}, h("span", {}, "Start hex sessions at login"), detail), box),
      command,
      h("div.preview", {}, "Closing the hex window never ends your sessions; they keep running in hexd until you end them or log out."),
    ),
  ];
}

/* ---------- tool order ---------- */

/** Tool ids in routing order: the saved order, then the tools it doesn't name. */
function orderedTools(): string[] {
  const known = providers().map((p) => p.id);
  let order = config.settings.routing.order.filter((id) => known.includes(id));
  const first = config.settings.default_tool;
  if (order.length === 0 && first && known.includes(first)) order = [first];
  return [...order, ...known.filter((id) => !order.includes(id))];
}

/** "5h 24% · wk 62%", or why there's nothing to show. */
function limitsLine(id: string): string {
  const p = providerOf(id);
  if (p && p.installed === false) return "Not installed";
  const l = limitsOf(id);
  const main = l?.windows.filter((w) => w.label === "5h" || w.label === "week") ?? [];
  if (main.length) return main.map((w) => `${w.label === "week" ? "wk" : w.label} ${w.used}%`).join(" · ");
  return l?.error ? "Limits unavailable" : "No plan limits";
}

/** The order new work tries tools in, and what happens near a limit. */
function toolOrder(row: (label: string, sub: string, ...controls: (HTMLElement | string)[]) => HTMLElement): HTMLElement[] {
  const r = config.settings.routing;
  const ids = orderedTools();
  const setOrder = (next: string[]) =>
    save((s) => {
      s.routing.order = next;
      // Older readers of the one default tool get the first installed.
      s.default_tool = next.find((id) => providerOf(id)?.installed !== false) ?? next[0] ?? "";
    });
  const move = (i: number, by: number) => {
    const next = [...ids];
    const [id] = next.splice(i, 1);
    next.splice(i + by, 0, id);
    setOrder(next);
  };
  const items = ids.map((id, i) => {
    const p = providerOf(id);
    const up = h("button.icon-btn", { type: "button", "aria-label": `Move ${p?.tool ?? id} up`, title: "Move up" }, "↑") as HTMLButtonElement;
    const down = h("button.icon-btn", { type: "button", "aria-label": `Move ${p?.tool ?? id} down`, title: "Move down" }, "↓") as HTMLButtonElement;
    up.disabled = i === 0;
    down.disabled = i === ids.length - 1;
    up.addEventListener("click", () => move(i, -1));
    down.addEventListener("click", () => move(i, 1));
    return h(
      "li.tool-order-row",
      {},
      h("span.n", {}, String(i + 1)),
      h("span.name", {}, p ? providerLabel(p) : id),
      h("span.lims", {}, limitsLine(id)),
      h("span.setctl", {}, up, down),
    );
  });
  const percent = (value: number, label: string, set: (v: number) => void, min = 1, max = 100) => {
    const el = h("input.setnum", { type: "number", min, max, step: 1, value, "aria-label": label }) as HTMLInputElement;
    el.addEventListener("change", () => {
      const v = Math.round(Number(el.value));
      if (Number.isFinite(v) && v >= min && v <= max) set(v);
      else el.value = String(value);
    });
    return el;
  };
  const at = (w: string) => r.switch_at[w] ?? 90;
  const setAt = (w: string) => (v: number) => save((s) => (s.routing.switch_at = { ...s.routing.switch_at, [w]: v }));
  return [
    h("div.preview", {}, "New work starts on the first tool in this order with room left on its plan. A tool past its switch point is skipped until its limit resets. A spell, tool or model you name yourself is never swapped."),
    h("ol.tool-order", { "aria-label": "Tool order" }, ...items),
    row(
      "Near a limit",
      "Ask puts the switch on the card you already get",
      select(r.fallback, [["ask", "Ask"], ["auto", "Switch by itself"], ["never", "Keep the order"]], "Near a limit", (v) => save((s) => (s.routing.fallback = v))),
    ),
    row("Switch at", "Percent of the 5 hour and weekly limits used", percent(at("5h"), "5 hour switch point", setAt("5h")), "5h", percent(at("week"), "Weekly switch point", setAt("week")), "week"),
    row(
      "Reserve for hex's agents",
      "The assistant, second opinion and verifier move this many points earlier, leaving the rest for your sessions",
      percent(r.reserve, "Reserve", (v) => save((s) => (s.routing.reserve = v)), 0, 50),
    ),
  ];
}

/* ---------- routing ---------- */

/** The tool used when none is named: the one picked, else the first installed. */
function defaultTool(): string {
  return config.settings.default_tool || providers().find((p) => p.teams)?.id || providers()[0]?.id || "";
}

/** The org's sandbox kit: a signed base every project's sandboxes start
 * from, beneath the project's own kit. */
function orgKit(row: (label: string, sub: string, ...controls: HTMLElement[]) => HTMLElement): HTMLElement {
  const org = config.settings.sandbox?.org_kit ?? {};
  const set = (change: (o: NonNullable<typeof org>) => void) =>
    save((s) => {
      const next = { ...(s.sandbox.org_kit ?? {}) };
      change(next);
      s.sandbox = { ...s.sandbox, org_kit: next };
    });
  const field = (value: string | undefined, label: string, placeholder: string, apply: (v: string) => void) => {
    const el = h("input.settext", { type: "text", value: value ?? "", placeholder, "aria-label": label, spellcheck: false }) as HTMLInputElement;
    el.addEventListener("change", () => apply(el.value.trim()));
    return el;
  };
  return h(
    "fieldset",
    {},
    h("legend", {}, "Org sandbox kit"),
    h("div.preview", {}, "A signed kit your org publishes (the tools, certificates and settings everyone's sandboxes need), layered beneath each project's own kit in local sandboxes. hex checks its signature before each new sandbox and asks you the first time. A project can opt out in settings.toml ([sandbox.org_kit.projects], \"off\")."),
    row("Kit", "Pinned by digest, so what you approve is what's used", field(org.ref, "Org kit reference", "docker.io/acme/devbox@sha256:…", (v) => set((o) => (o.ref = v)))),
    row("Public key", "A PEM file, if the kit is signed with a key", field(org.key, "Org kit public key", "~/.config/hex/acme-kit.pub", (v) => set((o) => (o.key = v)))),
    row("Or signer", "For keyless signing: the signer's identity and OIDC issuer", field(org.identity, "Org kit signer identity", "https://github.com/acme/kits/.github/workflows/publish.yml@refs/heads/main", (v) => set((o) => (o.identity = v))), field(org.issuer, "Org kit signer issuer", "https://token.actions.githubusercontent.com", (v) => set((o) => (o.issuer = v)))),
  );
}

/** The list row open for editing, by list (`""`: a new item's form). */
const openRow: Record<string, string | null> = {};
const setOpen = (list: string) => (key: string | null) => {
  openRow[list] = key;
  rerender?.();
};

/** A text field that saves when you leave it. */
function field(value: string, label: string, placeholder: string, apply: (v: string) => void): HTMLInputElement {
  const el = h("input.settext", { type: "text", value, placeholder, "aria-label": label, spellcheck: false, autocomplete: "off" }) as HTMLInputElement;
  el.addEventListener("change", () => apply(el.value.trim()));
  return el;
}

/** Your own sandbox kits: folders on this machine, to try a kit out before
 * it goes to a project or the org. */
function ownKits(): HTMLElement {
  type Kit = { path: string; folders?: string[] };
  const kits: Kit[] = config.settings.sandbox?.kits ?? [];
  const setKits = (change: (k: Kit[]) => void) =>
    save((s) => {
      const next = structuredClone(s.sandbox.kits ?? []);
      change(next);
      s.sandbox = { ...s.sandbox, kits: next };
    });
  const rows = kits.map((k, i) => ({
    key: String(i),
    name: k.path ? (k.path.split(/[\\/]/).filter(Boolean).pop() ?? k.path) : "New kit",
    summary: `${k.path ? tilde(k.path) : "no folder yet"} · ${k.folders?.length ? `for ${k.folders.join(", ")}` : "everywhere"}`,
    editor: () =>
      h(
        "div",
        {},
        setRow("Kit folder", "The folder with the kit's .yaml (and its files)", field(k.path, "Kit folder", "~/kits/node", (v) => setKits((list) => (list[i].path = v)))),
        setRow(
          "Used for projects in",
          "Folders, comma-separated; empty: every project",
          field((k.folders ?? []).join(", "), "Used for projects in", "everywhere", (v) =>
            setKits((list) => {
              const folders = v.split(",").map((f) => f.trim()).filter(Boolean);
              if (folders.length) list[i].folders = folders;
              else delete list[i].folders;
            }),
          ),
        ),
      ),
    remove: { run: () => setKits((list) => list.splice(i, 1)), undo: () => setKits((list) => list.splice(i, 0, k)) },
  }));
  return h(
    "fieldset",
    {},
    h("legend", {}, "Your sandbox kits"),
    h("div.preview", {}, "Kit folders of your own (one for Node, one for Maven…), layered over the org's kit and beneath the project's in local sandboxes, for the projects you name. Try a kit here before it goes into a project's .hex/sandbox/ or the org's kit. hex shows what each installs and runs, and asks the first time and whenever it changes."),
    listEditor({
      label: "Your sandbox kits",
      rows,
      open: openRow.kits ?? null,
      setOpen: setOpen("kits"),
      add: {
        label: "Add a kit",
        run: () => {
          setKits((list) => list.push({ path: "" }));
          openRow.kits = String(kits.length);
        },
      },
      empty: "No kits of your own yet.",
    }),
  );
}

/** The routing rules: what to start for which kind of work. */
function routing(): HTMLElement {
  const routes = config.settings.assistant.routes;
  const setRoutes = (change: (r: Route[]) => void) => save((s) => change(s.assistant.routes));
  const toolField = (value: string, i: number) => {
    const el = h("input.settext", { type: "text", value, placeholder: "your default", "aria-label": "Tool", spellcheck: false, list: "routeSpells" }) as HTMLInputElement;
    el.addEventListener("change", () => setRoutes((list) => (list[i].spell = el.value.trim())));
    return el;
  };
  const who = (r: Route) => [r.spell || "your default tool", r.team ? `${r.team} team` : r.agent ? `${r.agent} agent` : "", !r.team && !r.agent && r.model ? r.model : ""].filter(Boolean).join(" · ");
  const rows = routes.map((r, i) => ({
    key: String(i),
    name: r.when || "New rule",
    summary: who(r),
    editor: () =>
      h(
        "div",
        {},
        setRow("Kind of work", "In your words; the assistant matches the request to it", field(r.when, "Kind of work", "e.g. Fixing a failing test", (v) => setRoutes((list) => (list[i].when = v)))),
        setRow("Tool", "Empty: your default (under Agents)", toolField(r.spell, i)),
        setRow(
          "Team or agent",
          "A team, or one of hex's agents on its own; it picks its own model",
          // A team, or one of hex's agents on its own (it picks the model).
          select(
            r.team ? `team:${r.team}` : r.agent ? `agent:${r.agent}` : "",
            [
              ["", "Neither"],
              ...["plan", "build"].map((t) => [`team:${t}`, `${t} team`] as [string, string]),
              ...agentList()
                .filter((a) => !a.def.runs_on)
                .map((a) => [`agent:${a.name}`, `${a.name} agent`] as [string, string]),
            ],
            "Team or agent",
            (v) =>
              setRoutes((list) => {
                list[i].team = v.startsWith("team:") ? v.slice(5) : "";
                list[i].agent = v.startsWith("agent:") ? v.slice(6) : "";
              }),
          ),
        ),
        r.team || r.agent
          ? setRow("Model", "", h("span.sub", {}, r.team ? "The team's" : "The agent's"))
          : setRow(
              "Model",
              "",
              providerOf(r.spell || defaultTool())
                ? modelSelect(r.spell || defaultTool(), r.model, "Model", (v) => setRoutes((list) => (list[i].model = v)))
                : field(r.model, "Model", "default", (v) => setRoutes((list) => (list[i].model = v))),
            ),
      ),
    remove: { run: () => setRoutes((list) => list.splice(i, 1)), undo: () => setRoutes((list) => list.splice(i, 0, r)) },
  }));
  const reset = h("button.btn.small", { type: "button" }, "Reset to defaults");
  reset.addEventListener("click", () => {
    const before = structuredClone(routes);
    save((s) => (s.assistant.routes = structuredClone(DEFAULT_ROUTES)));
    toast("Routing rules reset", { label: "Undo", run: () => save((s) => (s.assistant.routes = before)) });
  });
  return h(
    "fieldset",
    {},
    h("legend", {}, "Routing"),
    h("div.preview", {}, "When you ask the assistant to start work, it uses the first rule that fits, top to bottom, and shows which one on the approval card."),
    h("datalist", { id: "routeSpells" }, ...[...providers().map((p) => p.id), "shell"].map((v) => h("option", { value: v }))),
    listEditor({
      label: "Routing rules",
      rows,
      open: openRow.routes ?? null,
      setOpen: setOpen("routes"),
      move: (i, by) =>
        setRoutes((list) => {
          const [r] = list.splice(i, 1);
          list.splice(i + by, 0, r);
        }),
      add: {
        label: "Add a rule",
        run: () => {
          setRoutes((list) => list.push({ when: "", spell: "", team: "", agent: "", model: "" }));
          openRow.routes = String(routes.length);
        },
      },
      empty: "No rules: new work uses your default tool.",
    }),
    h("div.route-acts", {}, reset),
  );
}

/* ---------- assistant ---------- */

const MODELS: Record<Provider, string[]> = {
  agent: [],
  anthropic: ["claude-haiku-5-5", "claude-sonnet-5-5", "claude-opus-5-5"],
  openai: ["gpt-5-mini", "llama3.1", "qwen3", "mistral-small"],
};
const DEFAULT_MODEL: Record<Provider, string> = { agent: "", anthropic: "claude-haiku-5-5", openai: "" };

const PROVIDER_NOTE: Record<Provider, string> = {
  agent: "Runs an agent tool on this computer (Claude Code, Codex) with the login you already use. No API key; answers count toward that tool's plan.",
  anthropic: "Anthropic's API, with your API key",
  openai: "OpenAI, or a server you run: Ollama, LM Studio, llama.cpp, vLLM",
};

interface KeyStatus {
  saved: boolean;
  env: string | null;
  problem: string | null;
}

function assistant(): HTMLElement[] {
  const a = config.settings.assistant;
  const set = (change: (a: AssistantSettings) => void) => save((s) => change(s.assistant));
  const provider = select(
    a.provider,
    [
      ["agent", "An agent tool (your login)"],
      ["anthropic", "Claude API (API key)"],
      ["openai", "OpenAI-compatible server"],
    ],
    "Provider",
    (v) =>
      set((x) => {
        x.provider = v;
        x.model = DEFAULT_MODEL[v];
        x.base_url = "";
      }),
  );

  const text = (value: string, label: string, placeholder: string, list: string | null, apply: (v: string) => void) => {
    const el = h("input.settext", { type: "text", value, placeholder, "aria-label": label, spellcheck: false, autocomplete: "off", list }) as HTMLInputElement;
    el.addEventListener("change", () => apply(el.value.trim()));
    return el;
  };
  const models = h("datalist", { id: "askModels" }, ...MODELS[a.provider].map((m) => h("option", { value: m })));
  const model = text(a.model, "Model", a.provider === "openai" ? "e.g. llama3.1" : DEFAULT_MODEL[a.provider], "askModels", (v) => set((x) => (x.model = v)));
  const server = text(a.base_url, "Server address", "http://192.168.1.20:11434/v1", null, (v) => set((x) => (x.base_url = v)));

  // The key goes to the system keychain, never to settings.toml.
  const keyState = h("span.sub.block", {}, "Checking the keychain…");
  const key = h("input.settext", { type: "password", placeholder: "Paste a key", "aria-label": "API key", autocomplete: "off" }) as HTMLInputElement;
  const saveKey = h("button.btn", { type: "button" }, "Save key");
  const removeKey = h("button.btn", { type: "button", hidden: true }, "Remove");
  const showKey = (k: KeyStatus) => {
    removeKey.hidden = !k.saved;
    keyState.textContent = k.problem
      ? k.problem
      : k.saved
        ? "A key is saved in your system keychain."
        : k.env
          ? `Using ${k.env} from the environment.`
          : a.provider === "anthropic"
            ? "No key yet. Create one at platform.claude.com; a Claude subscription doesn't include API use."
            : "No key saved. Local servers usually don't need one.";
  };
  const refreshKey = () =>
    invoke<KeyStatus>("assistant_key_status", { settings: config.settings.assistant })
      .then(showKey)
      .catch((e) => (keyState.textContent = String(e)));
  saveKey.addEventListener("click", () => {
    if (!key.value.trim()) return key.focus();
    invoke("assistant_set_key", { settings: config.settings.assistant, key: key.value })
      .then(() => {
        key.value = "";
        toast("Key saved to your keychain");
        return refreshKey();
      })
      .catch((e) => toast(String(e)));
  });
  removeKey.addEventListener("click", () =>
    invoke("assistant_set_key", { settings: config.settings.assistant, key: null })
      .then(refreshKey)
      .catch((e) => toast(String(e))),
  );
  if (a.provider !== "agent") void refreshKey();
  // For an agent tool: which one (installed ones that can run the assistant).
  const runners = providers().filter((p) => p.assistant);
  const tool = select(
    a.tool,
    [["", `Your default tool${defaultTool() ? ` (${providerOf(defaultTool())?.tool ?? defaultTool()})` : ""}`], ...runners.map((p) => [p.id, providerLabel(p)] as [string, string])],
    "Tool",
    (v) =>
      set((x) => {
        x.tool = v;
        x.model = "";
      }),
  );
  const agentTool = a.tool || defaultTool();


  const result = h("div.preview", { "aria-live": "polite" });
  const test = h("button.btn", { type: "button" }, "Test");
  test.addEventListener("click", () => {
    test.disabled = true;
    result.textContent = "Asking the model…";
    invoke<string>("assistant_test", { settings: config.settings.assistant })
      .then((reply) => (result.textContent = `Connected. ${config.settings.assistant.model || "It"} replied “${reply.slice(0, 80)}”.`))
      .catch((e) => (result.textContent = String(e)))
      .finally(() => (test.disabled = false));
  });

  const row = (label: string, sub: string, ...controls: HTMLElement[]) =>
    h("label.setrow", {}, h("span", {}, h("span", {}, label), sub ? h("span.sub.block", {}, sub) : ""), h("span.setctl", {}, ...controls));

  return [
    h(
      "fieldset",
      {},
      h("legend", {}, "Assistant"),
      h("div.preview", {}, "Click the hex logo (or press Ctrl+Shift+A) to ask about your sessions. The assistant reads their terminals and agent conversations and sends what it reads to this model."),
      row("Provider", PROVIDER_NOTE[a.provider], provider),
      ...(a.provider === "agent" ? [row("Tool", runners.length ? "Its answers count toward this tool's plan" : "No agent tool that can run the assistant is installed", tool)] : []),
      row(
        "Model",
        a.provider === "openai"
          ? "The model name as your server knows it"
          : a.provider === "agent"
            ? "A quick, cheap model is enough for questions about your sessions"
            : "Haiku is quick and cheap, and enough for most questions",
        ...(a.provider === "openai"
          ? [model, models]
          : a.provider === "agent"
            ? [modelSelect(agentTool, a.model, "Model", (v) => set((x) => (x.model = v)), { defaultLabel: agentTool === "claude" ? "Default (haiku)" : "The tool's default" })]
            : [
                // The API takes model ids, not Claude Code's aliases.
                modelSelect("claude", a.model, "Model", (v) => set((x) => (x.model = v || DEFAULT_MODEL[a.provider])), {
                  defaultLabel: `Default (${DEFAULT_MODEL[a.provider]})`,
                  only: (m) => m.id.startsWith("claude-"),
                }),
              ]),
      ),
      ...(a.provider === "openai" ? [row("Server", "Leave empty for OpenAI. Ollama: http://host:11434/v1", server)] : []),
      ...(a.provider === "agent" ? [] : [h("div.setrow", {}, h("span", {}, h("span", {}, "API key"), keyState), h("span.setctl", {}, key, saveKey, removeKey))]),
      h("div.setrow", {}, h("span", {}, h("span", {}, "Check the connection"), h("span.sub.block", {}, "Sends one tiny request.")), h("span.setctl", {}, test)),
      result,
    ),
    h(
      "fieldset",
      {},
      h("legend", {}, "Actions"),
      ...rows("assistant", "Actions"),
    ),
    routing(),
  ];
}

/* ---------- agents ---------- */

let loadedAgents = false;

const TOOLS: [AgentDef["tools"], string][] = [
  ["read", "Read the code"],
  ["research", "Read, and search the web"],
  ["all", "Everything (edit, run commands)"],
];

/** With one agent tool installed there's no other provider to ask. */
function lonelyNote(): HTMLElement | null {
  return providers().length === 1
    ? h("div.doc-note", { role: "note" }, `Only ${providers()[0].tool} is installed, so a second opinion or verification set to run on the other provider is skipped (quietly; nothing fails). Install another agent tool, such as Codex, to use them, or pick ${providers()[0].tool} for them under Agents.`)
    : null;
}

function agentsSection(): HTMLElement[] {
  if (!loadedAgents) {
    loadedAgents = true;
    loadAgents().catch((e) => toast(`Couldn't load the agents: ${e}`));
  }
  const list = listEditor({
    label: "Agents",
    rows: agentList().map((a) => ({
      key: a.name,
      name: a.name,
      tag: a.custom ? (a.builtin ? "changed" : "yours") : undefined,
      summary: summary(a.def),
      editor: () => agentEditor(a),
      remove: a.builtin
        ? undefined
        : {
            run: () => void saveAgent(a.name, null).catch((e) => toast(String(e))),
            undo: () => void saveAgent(a.name, a.def).catch((e) => toast(String(e))),
          },
    })),
    open: openRow.agents ?? null,
    setOpen: setOpen("agents"),
    add: { label: "Add an agent", run: () => setOpen("agents")(""), form: () => newAgentForm() },
    empty: "Loading the agents…",
  });
  return [
    h("fieldset", {}, h("legend", {}, "Which tool new work starts on"), ...toolOrder(setRow)),
    h(
      "fieldset",
      {},
      h("legend", {}, "Agents"),
      h("div.preview", {}, "Team leads, the agents they hand work to, and the ones hex runs itself. Pick each one's provider and model (Codex's list is its own; Claude Code's is hex's, where the aliases always mean the latest), effort and instructions. Saved to agents.toml; built-ins can be reset."),
      list,
    ),
  ];
}

function reviews(): HTMLElement[] {
  const vf = config.settings.build.verify;
  const setVerify = (change: (v: typeof vf) => void) => save((s) => change(s.build.verify));
  const fixBoxes = (["blocker", "suggestion", "nitpick"] as const).map((tag) => {
    const box = h("input", { type: "checkbox", "aria-label": `Fix ${tag}s` }) as HTMLInputElement;
    box.checked = vf.fix.includes(tag);
    box.addEventListener("change", () => setVerify((x) => (x.fix = box.checked ? [...new Set([...x.fix, tag])] : x.fix.filter((t) => t !== tag))));
    return h("label.inline-check", {}, box, `${tag}s`);
  });
  const lonely = lonelyNote();
  return [
    ...(lonely ? [lonely] : []),
    h(
      "fieldset",
      {},
      h("legend", {}, "Second opinion on plans"),
      h("div.preview", {}, "When a planning team saves a plan, the second-opinion agent (under Agents) looks it over to catch what one model misses: by default on the other provider, read-only, on your own login, once per plan revision. It uses a lot of tokens on that provider's plan."),
      ...rows("reviews", "Second opinion on plans"),
    ),
    h(
      "fieldset",
      {},
      h("legend", {}, "Verify builds"),
      h("div.preview", {}, "When a builder finishes, the verifier agent checks the work against the plan, read-only, and tags each finding as a blocker, suggestion or nitpick. The ones you tick here go straight back to the builder to fix."),
      ...rows("reviews", "Verify builds"),
      h("div.setrow", {}, h("span", {}, h("span", {}, "Send to the builder"), h("span.sub.block", {}, "Findings left unticked stay in VERIFY.md for you")), h("span.setctl", {}, ...fixBoxes)),
    ),
  ];
}

/** The sandbox notes as loaded: the file, its text, and hex's own. */
let notes: { path: string; text: string; builtin: string } | null = null;
let notesLoading = false;
let showBuiltin = false;

function sandboxes(): HTMLElement[] {
  if (!notes && !notesLoading) {
    notesLoading = true;
    invoke<{ path: string; text: string; builtin: string }>("sandbox_notes")
      .then((n) => (notes = n))
      .catch((e) => toast(`Couldn't read your sandbox notes: ${e}`))
      .finally(() => {
        notesLoading = false;
        rerender?.();
      });
  }
  const box = h("textarea.settext.agent-prompt", {
    id: "sandboxNotes",
    rows: 6,
    "aria-label": "Instructions for sandboxed agents",
    placeholder: "## Commits\n\nUse Conventional Commits, unless the repo says otherwise.",
    spellcheck: true,
  }) as HTMLTextAreaElement;
  box.value = notes?.text ?? "";
  box.disabled = !notes;
  box.addEventListener("keydown", (e) => e.stopPropagation());
  box.addEventListener("change", () => {
    const text = box.value;
    invoke("save_sandbox_notes", { text })
      .then(() => {
        if (notes) notes.text = text.trim() ? `${text.trim()}\n` : "";
        toast("Saved. Sandboxed sessions get it from their next start.");
      })
      .catch((e) => toast(`Couldn't save your sandbox notes: ${e}`));
  });
  const show = h("button.set-link", { type: "button" }, showBuiltin ? "Hide hex's notes" : "Show hex's notes");
  show.addEventListener("click", () => {
    showBuiltin = !showBuiltin;
    rerender?.();
  });
  return [
    h(
      "fieldset",
      {},
      h("legend", {}, "Instructions for sandboxed agents"),
      h(
        "div.set-stack",
        {},
        h("label.sub.block", { for: "sandboxNotes" }, "Your own rules for every sandboxed session, added after hex's notes about the sandbox. A repo's own CLAUDE.md or AGENTS.md still applies."),
        box,
        h("div.set-under", {}, h("span.mono.sub", {}, tilde(notes?.path ?? "")), show),
        showBuiltin && notes ? h("pre.ins-text", {}, notes.builtin) : null,
      ),
    ),
    orgKit(setRow),
    ownKits(),
    h(
      "fieldset",
      {},
      h("legend", {}, "Docker cloud"),
      ...rows("sandboxes", "Docker cloud"),
    ),
  ];
}

function summary(d: AgentDef): string {
  const models = Object.entries(d.models ?? {})
    .filter(([, m]) => m.trim())
    .map(([cli, m]) => `${providerOf(cli)?.tool ?? cli}: ${m}`);
  const on = d.runs_on ? (d.runs_on === "other" ? "other provider" : (providerOf(d.runs_on)?.tool ?? d.runs_on)) : null;
  return [on, ...models, d.effort].filter(Boolean).join(" · ") || "tool defaults";
}

function agentEditor(a: AgentInfo): HTMLElement {
  const def: AgentDef = structuredClone(a.def);
  const put = () => saveAgent(a.name, def).catch((e) => toast(`Couldn't save ${a.name}: ${e}`));
  const field = (value: string, label: string, placeholder: string, apply: (v: string) => void) => {
    const el = h("input.settext", { type: "text", value, placeholder, "aria-label": label, spellcheck: false, autocomplete: "off" }) as HTMLInputElement;
    el.addEventListener("change", () => {
      apply(el.value.trim());
      void put();
    });
    return el;
  };
  const row = (label: string, sub: string, ...controls: (HTMLElement | string)[]) =>
    h("label.setrow", {}, h("span", {}, h("span", {}, label), sub ? h("span.sub.block", {}, sub) : ""), h("span.setctl", {}, ...controls));
  const setModel = (cli: string, v: string) => {
    def.models = { ...def.models };
    if (v) def.models[cli] = v;
    else delete def.models[cli];
    void put();
  };
  const modelRow = (cli: string, label: string, sub: string) =>
    h("div.setrow", {}, h("span", {}, h("span", {}, label), sub ? h("span.sub.block", {}, sub) : ""), h("span.setctl", {}, modelSelect(cli, def.models?.[cli] ?? "", `${a.name}'s model on ${label}`, (v) => setModel(cli, v))));
  const effort = select((def.effort ?? "") as string, [["", "Default"], ...allEfforts().map((e) => [e, e[0].toUpperCase() + e.slice(1)] as [string, string])], "Effort", (v) => {
    def.effort = v || null;
    void put();
  });
  const rows: HTMLElement[] = [row("Description", "What it's for; a team's lead reads this to decide when to hand it work", field(def.description, "Description", "", (v) => (def.description = v)))];
  if (def.runs_on) {
    // hex runs it itself: pick the provider, then its model.
    rows.push(
      row(
        "Provider",
        "Another provider than the work's catches what one model misses",
        select(
          def.runs_on,
          [
            ["other", "The other provider from the work's"],
            ...providers().map((p) => [p.id, providerLabel(p)] as [string, string]),
            // Pinned to a tool that's since gone: show it, marked.
            ...(def.runs_on !== "other" && !providers().some((p) => p.id === def.runs_on) ? [[def.runs_on, `${def.runs_on} (not installed)`] as [string, string]] : []),
          ],
          "Provider",
          (v) => {
          def.runs_on = v;
          void put();
        }),
      ),
    );
    if (def.runs_on === "other") {
      for (const p of providers()) rows.push(modelRow(p.id, providerLabel(p), `When the work is on the other provider`));
    } else if (providerOf(def.runs_on)) {
      rows.push(modelRow(def.runs_on, "Model", ""));
    }
  } else {
    // A team's agent runs inside the team's tool: a model for each.
    rows.push(h("div.setrow.agent-models-note", {}, h("span.sub", {}, "It runs inside whichever tool leads the team, so it has a model for each provider.")));
    for (const p of providers()) rows.push(modelRow(p.id, providerLabel(p), ""));
  }
  rows.push(row("Effort", "", effort));
  if (!def.runs_on) {
    rows.push(
      row(
        "Tools",
        "What it may do when a team hands it work",
        select(def.tools, TOOLS, "Tools", (v) => {
          def.tools = v;
          void put();
        }),
      ),
    );
    const teamBoxes = ["plan", "build"].map((t) => {
      const box = h("input", { type: "checkbox", "aria-label": `The ${t} team can use it` }) as HTMLInputElement;
      box.checked = !!def.teams?.includes(t);
      box.addEventListener("change", () => {
        def.teams = box.checked ? [...new Set([...(def.teams ?? []), t])] : (def.teams ?? []).filter((x) => x !== t);
        void put();
      });
      return h("label.inline-check", {}, box, t);
    });
    rows.push(h("div.setrow", {}, h("span", {}, h("span", {}, "Teams"), h("span.sub.block", {}, "Teams that can hand it work (built-in teams already list theirs)")), h("span.setctl", {}, ...teamBoxes)));
  }
  const prompt = h("textarea.settext.agent-prompt", { rows: 8, "aria-label": `${a.name}'s instructions`, spellcheck: true }) as HTMLTextAreaElement;
  prompt.value = def.prompt;
  prompt.addEventListener("keydown", (e) => e.stopPropagation());
  prompt.addEventListener("change", () => {
    def.prompt = prompt.value.trim();
    void put();
  });
  rows.push(h("div.agent-prompt-row", {}, h("span", {}, "Instructions"), prompt));
  const acts: HTMLElement[] = [];
  if (a.builtin && a.custom) {
    const reset = h("button.btn", { type: "button" }, "Reset to hex's");
    reset.addEventListener("click", () => void saveAgent(a.name, null).catch((e) => toast(String(e))));
    acts.push(reset);
  }
  if (acts.length) rows.push(h("div.agent-acts", {}, ...acts));
  return h("div.agent-edit", {}, ...rows);
}

function newAgentForm(): HTMLElement {
  const name = h("input.settext", { type: "text", placeholder: "e.g. security-reviewer", "aria-label": "New agent's name", spellcheck: false, autocomplete: "off" }) as HTMLInputElement;
  const create = h("button.btn.primary", { type: "button" }, "Add");
  const cancel = h("button.btn", { type: "button" }, "Cancel");
  cancel.addEventListener("click", () => setOpen("agents")(null));
  create.addEventListener("click", () => {
    const n = name.value.trim().toLowerCase().replace(/[^a-z0-9_-]+/g, "-");
    if (!n) return name.focus();
    if (agentList().some((a) => a.name === n)) return toast(`There's already an agent called ${n}`);
    openRow.agents = n;
    void saveAgent(n, { description: "", prompt: "", tools: "read", teams: ["plan"] }).catch((e) => toast(String(e)));
  });
  name.addEventListener("keydown", (e) => {
    e.stopPropagation();
    if (e.key === "Enter") create.click();
  });
  return h("div.setrow", {}, h("span", {}, h("span", {}, "New agent"), h("span.sub.block", {}, "Letters, digits and dashes")), h("span.setctl", {}, name, cancel, create));
}

function usage(): HTMLElement[] {
  const u = config.settings.usage;
  const custom = Object.keys(u.context_windows).length + Object.keys(u.prices).length;
  return [
    h(
      "fieldset",
      {},
      h("legend", {}, "Usage"),
      ...rows("usage", "Usage"),
      h(
        "div.preview",
        {},
        "Each session's header shows its model and how full its context window is. hex knows Claude's context windows and API prices; for other models or your own rates, add them to settings.toml",
        custom ? ` (you have ${custom})` : "",
        ":",
      ),
      h(
        "pre.ins-text",
        {},
        '[usage.context_windows]\n"my-local-model" = 32000\n\n[usage.prices."claude-opus-5-5"]   # $ per million tokens\ninput = 4\noutput = 20\ncache_read = 0.2            # optional; writes default to 1.25x / 2x input',
      ),
    ),
  ];
}

function gestures(): HTMLElement[] {
  const g = config.settings.gestures;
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
      h("table.kb.gestures", {}, h("tbody", {}, ...GESTURES.map(gestureRow))),
      h(
        "div.preview",
        {},
        "Sessions step through the sidebar from top to bottom, changing tab when needed. Projects jump to the next project's session. Swiping left or up goes back; tick Reverse to flip a gesture.",
      ),
      h("label.setrow", {}, h("span", {}, h("span", {}, "Swipe distance "), distanceValue, h("span.sub.block", {}, "How far to swipe with two fingers before it switches")), distance),
    ),
    h("fieldset", {}, h("legend", {}, "Links"), ...rows("gestures", "Links")),
  ];
}
