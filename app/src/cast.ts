// The cast dialog (docs/UI.md): where it runs (tabs), the project, the
// branch, the spell, and whether to plan first. Made to be driven from the
// keyboard: it opens ready to cast (the focused project, its main clone,
// the router's spell), so Enter is enough; Ctrl+1/2/3 picks where it
// runs, typing opens the project picker, Ctrl+N starts a new worktree.

import { runsAs } from "./agents";
import { invoke } from "@tauri-apps/api/core";
import { open as pickFolder } from "@tauri-apps/plugin-dialog";
import type { App } from "./app";
import { CLOUD_SIZES, type CloudSize, config } from "./config";
import { findPane } from "./layout";
import { CONVENTION, branchProblem, worktreePath } from "./branches";
import type { KitLayer, ProjectInfo, RepoDetails, RouteInfo, SessionInfo } from "./protocol";
import { basename, h, tilde } from "./ui";

const RECENT_KEY = "hex.recentFolders";
const RECENT_MAX = 12;
/** How many recent projects the picker lists before the rest. */
const RECENT_SHOWN = 3;

type Mode = "new" | "existing" | "here";
type Runtime = "host" | "sandbox" | "cloud";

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

let dialog: HTMLDialogElement | null = null;

interface SandboxStatus {
  ready: boolean;
  note: string | null;
  cloud_ready: boolean;
  cloud_note: string | null;
}

export function openCast(app: App, onCast: (s: SessionInfo) => void) {
  dialog?.remove();
  const focusedRepo = (() => {
    const t = app.ws.tabs[app.ws.active];
    const sid = t.focused ? findPane(t.layout, t.focused)?.session : null;
    return sid ? (app.sessions.get(sid)?.repo?.root ?? null) : null;
  })();
  const recent = recents();

  const state = {
    folder: (focusedRepo ?? recent[0] ?? null) as string | null,
    repo: null as RepoDetails | null,
    loadingRepo: false,
    projects: [] as ProjectInfo[],
    loadingProjects: true,
    /** The project picker is open, with what's typed in it and the row picked. */
    picking: false,
    query: "",
    active: 0,
    /** Work starts on the main clone; a worktree comes when it's known. */
    mode: "here" as Mode,
    newBranch: "",
    existing: "",
    // The default tool's spell, else the first installed agent, else anything installed.
    spell:
      app.spells.find((s) => s.installed !== false && !!s.tool && s.tool === config.settings.default_tool)?.name ??
      app.spells.find((s) => s.installed !== false && !!s.tool)?.name ??
      app.spells.find((s) => s.installed !== false)?.name ??
      "",
    /** The user picked the spell (so the router's pick doesn't replace it). */
    picked: false,
    /** Why the router picked another tool than the first in the order. */
    routeNote: "",
    /** Plan it first: the plan team. Building happens from the plan's Build button. */
    plan: false,
    /** For the plan: a second opinion (null: ask when it's ready). */
    second: null as boolean | null,
    runtime: "host" as Runtime,
    /** The cloud size picked here (null: the spell's, else settings'). */
    cloudSize: null as CloudSize | null,
    /** Whether sandboxes work, here and in Docker's cloud (null: still asking hexd). */
    sandbox: null as SandboxStatus | null,
    /** The kits a sandbox for each folder would get (null: asking hexd). */
    kits: new Map<string, KitLayer[] | null>(),
    busy: "",
    error: "",
  };

  /* ---------- elements that keep focus across re-renders ---------- */
  const tabs = h("div.cast-tabs", { role: "tablist", "aria-label": "Runs on" });
  const project = h("button.cast-proj", { type: "button", "aria-haspopup": "listbox", id: "castProject" });
  const picker = h("div.cast-picker", { hidden: true });
  const search = h("input", { id: "castSearch", placeholder: "Search projects, or paste a folder…", spellcheck: "false", autocomplete: "off", "aria-label": "Search projects", role: "combobox", "aria-controls": "castOptions", "aria-expanded": "true" }) as HTMLInputElement;
  const options = h("div.cast-options", { id: "castOptions", role: "listbox", "aria-label": "Projects" });
  const pickerFoot = h("div.cast-picker-foot");
  picker.append(h("div.cast-picker-search", {}, search, h("kbd", {}, "↑↓")), options, pickerFoot);
  const branchInput = h("input.field.mono", { id: "castBranch", placeholder: "feat/what-youre-building", spellcheck: "false", autocomplete: "off", "aria-label": "New branch name" }) as HTMLInputElement;
  const modes = h("div.modes", { role: "radiogroup", "aria-label": "Branch" });
  const detail = h("div.detail");
  const spells = h("div.chips", { role: "radiogroup", "aria-label": "Spell" });
  const routeNote = h("div.preview.route-note", { hidden: true });
  const planBox = h("input", { type: "checkbox", id: "castPlan" }) as HTMLInputElement;
  const planText = h("span.cast-plan-sub");
  const planRow = h("label.cast-plan", { for: "castPlan" }, planBox, h("span", {}, h("span.cast-plan-t", {}, "Plan it first"), planText));
  const secondBox = h("input", { type: "checkbox", id: "castSecond" }) as HTMLInputElement;
  const secondRow = h("label.cast-second", { for: "castSecond" }, secondBox, h("span", {}, ""));
  const planWrap = h("div.cast-plan-wrap", {}, planRow, secondRow);
  planBox.addEventListener("change", () => {
    state.plan = planBox.checked;
    render();
  });
  secondBox.addEventListener("change", () => (state.second = secondBox.checked));
  const sizeSel = h("select.field", { id: "castCloudSize", "aria-label": "Docker cloud size" }, ...CLOUD_SIZES.map(([v, text]) => h("option", { value: v }, text))) as HTMLSelectElement;
  sizeSel.addEventListener("change", () => (state.cloudSize = sizeSel.value as CloudSize));
  const sizeRow = h("label.cast-size", { hidden: true }, h("span", {}, "Size"), sizeSel);
  // Said every time the cloud is picked: what leaves this machine, and what it costs.
  const cloudNote = h(
    "div.cast-bill",
    { hidden: true, role: "note" },
    "Billed per second while it runs. It pauses when idle and stops when the session ends. The branch's history and this session's transcripts go to Docker's cloud; uncommitted changes stay here.",
  );
  const kitBox = h("fieldset", { hidden: true }, h("legend", {}, "In the sandbox"));
  const kitList = h("div.cast-kits");
  kitBox.append(kitList);
  const error = h("div.error", { role: "alert" });
  const go = h("button.btn.primary", { type: "submit" });

  const dlg = h("dialog.cast", { "aria-labelledby": "castTitle" });
  dialog = dlg;

  /* ---------- data ---------- */
  const extra = [...new Set([...recent, ...[...app.sessions.values()].map((s) => s.repo?.worktree ?? s.cwd ?? "")].filter(Boolean))];
  invoke<ProjectInfo[]>("list_projects", { extra })
    .then((p) => (state.projects = p))
    .catch((e) => (state.error = `Couldn't list projects: ${e}`))
    .finally(() => {
      state.loadingProjects = false;
      render();
    });

  // Start on the tool the router picks (the order, skipping one near its
  // plan limit), unless the user has picked already.
  invoke<RouteInfo>("route", { teams: false, from: null })
    .then((r) => {
      if (state.picked || !r.spell || !app.spells.some((s) => s.name === r.spell && s.installed !== false)) return;
      state.spell = r.spell;
      state.routeNote = r.note ?? "";
      render();
    })
    .catch(() => {});

  invoke<SandboxStatus>("sandbox_status")
    .then((s) => (state.sandbox = s))
    .catch((e) => (state.sandbox = { ready: false, note: String(e), cloud_ready: false, cloud_note: String(e) }))
    .finally(render);

  async function select(folder: string | null) {
    state.folder = folder;
    state.repo = null;
    state.error = "";
    state.loadingRepo = folder !== null;
    render();
    if (!folder) return;
    try {
      const repo = await invoke<RepoDetails>("get_repo", { path: folder });
      if (state.folder !== folder) return; // picked something else meanwhile
      state.repo = repo;
      state.existing = repo.head ?? repo.branches[0]?.name ?? "";
    } catch {
      if (state.folder !== folder) return;
      state.mode = "here"; // a plain folder: no branches to pick
    } finally {
      if (state.folder === folder) {
        state.loadingRepo = false;
        render();
      }
    }
  }

  /* ---------- the project picker ---------- */
  const projectName = (folder: string) => state.projects.find((p) => p.root === folder)?.name ?? basename(folder);
  const liveIn = (root: string) => [...app.sessions.values()].filter((s) => s.repo?.root === root && s.state.kind !== "exited").length;

  /** The picker's rows: recent first, then the rest (or what matches). */
  function choices(): { root: string | null; name: string; sub: string; group: string; browse?: boolean }[] {
    const q = state.query.trim().toLowerCase();
    const known = state.projects.map((p) => p.root);
    const recentRoots = (recent.length ? recent : known).filter((f) => f).slice(0, RECENT_SHOWN);
    const row = (root: string, group: string) => ({ root, name: projectName(root), sub: tilde(root), group });
    if (q) {
      return state.projects
        .filter((p) => p.name.toLowerCase().includes(q) || p.root.toLowerCase().includes(q))
        .map((p) => row(p.root, "Matches"));
    }
    return [
      ...recentRoots.map((f) => row(f, "Recent")),
      ...known.filter((f) => !recentRoots.includes(f)).map((f) => row(f, "All projects")),
      { root: null, name: "No project", sub: "your home folder", group: "Other" },
      { root: null, name: "Browse for a folder…", sub: "any folder", group: "Other", browse: true },
    ];
  }

  function openPicker(typed = "") {
    state.picking = true;
    state.query = typed;
    state.active = 0;
    search.value = typed;
    render();
    search.focus();
  }

  function closePicker(focusBack: HTMLElement = go) {
    state.picking = false;
    render();
    focusBack.focus();
  }

  async function choose(c: ReturnType<typeof choices>[number] | undefined) {
    if (!c) {
      // A folder pasted or typed in full.
      const typed = state.query.trim();
      if (typed.startsWith("/") || typed.startsWith("~")) void select(typed);
      closePicker();
      return;
    }
    if (c.browse) {
      const chosen = await pickFolder({ directory: true, multiple: false, defaultPath: state.folder ?? undefined }).catch(() => null);
      if (typeof chosen === "string") void select(chosen);
    } else {
      void select(c.root);
    }
    closePicker();
  }

  function renderPicker() {
    picker.hidden = !state.picking;
    project.hidden = state.picking;
    const label = state.folder ? projectName(state.folder) : "No project";
    const live = state.folder ? liveIn(state.folder) : 0;
    project.replaceChildren(
      h("span.cast-proj-n", {}, label),
      h("span.cast-proj-p", {}, state.folder ? tilde(state.folder) : "your home folder"),
      live ? h("span.cast-live", {}, `● ${live} running`) : "",
      h("span.cast-proj-c", {}, "Change ▾"),
    );
    if (!state.picking) return;
    const list = choices();
    state.active = Math.max(0, Math.min(state.active, list.length - 1));
    let group = "";
    const rows: HTMLElement[] = [];
    list.forEach((c, i) => {
      if (c.group !== group) {
        group = c.group;
        rows.push(h("div.cast-group", { role: "presentation" }, group === "All projects" ? `All projects · ${list.filter((x) => x.group === group).length}` : group));
      }
      const live = c.root ? liveIn(c.root) : 0;
      const b = h(
        "button.cast-opt",
        { type: "button", role: "option", id: `castOpt${i}`, "aria-selected": i === state.active ? "true" : "false" },
        h("span.cast-opt-n", {}, c.name),
        h("span.cast-opt-p", {}, c.sub),
        live ? h("span.cast-live", {}, `● ${live}`) : "",
      );
      b.addEventListener("mousemove", () => {
        if (state.active !== i) {
          state.active = i;
          renderPicker();
        }
      });
      b.addEventListener("click", () => void choose(c));
      rows.push(b);
    });
    if (!list.length) rows.push(h("div.sub.pad", {}, state.loadingProjects ? "Looking for projects…" : `No projects match "${state.query}". Enter opens it as a folder if it's a path.`));
    options.replaceChildren(...rows);
    search.setAttribute("aria-activedescendant", list.length ? `castOpt${state.active}` : "");
    options.querySelector(`#castOpt${state.active}`)?.scrollIntoView({ block: "nearest" });
    pickerFoot.replaceChildren(h("span.hint", {}, h("kbd", {}, "Enter"), " picks · ", h("kbd", {}, "Esc"), " closes the list"));
  }

  search.addEventListener("input", () => {
    state.query = search.value;
    state.active = 0;
    renderPicker();
  });
  search.addEventListener("keydown", (e) => {
    const list = choices();
    if (e.key === "ArrowDown" || e.key === "ArrowUp") {
      e.preventDefault();
      state.active = (state.active + (e.key === "ArrowDown" ? 1 : -1) + list.length) % Math.max(list.length, 1);
      renderPicker();
    } else if (e.key === "Enter") {
      e.preventDefault();
      void choose(list[state.active]);
    } else if (e.key === "Escape") {
      e.preventDefault();
      e.stopPropagation();
      closePicker(project);
    }
  });
  project.addEventListener("click", () => openPicker());

  /* ---------- render ---------- */
  /** Why a runtime can't be picked now, or "" when it can. */
  function blocked(r: Runtime): string {
    if (r === "host") return "";
    const s = state.sandbox;
    if (!s) return "Checking…";
    if (r === "sandbox") return !s.ready ? (s.note ?? "Not available") : state.folder === null ? "Pick a project folder" : "";
    return !s.cloud_ready ? (s.cloud_note ?? "Not available") : !state.repo && !state.loadingRepo ? "Needs a git project" : "";
  }

  function pickRuntime(r: Runtime) {
    if (blocked(r)) return;
    state.runtime = r;
    // The cloud always works on a branch.
    if (r === "cloud" && state.mode === "here") state.mode = "existing";
    render();
  }

  function render() {
    // Where it runs
    if (blocked(state.runtime)) state.runtime = "host";
    const tabDefs: [Runtime, string, string][] = [
      ["host", "This machine", "your tools, your files"],
      ["sandbox", "Docker sandbox", "a VM here, sees the project"],
      ["cloud", "Docker cloud", "billed per second"],
    ];
    tabs.replaceChildren(
      ...tabDefs.map(([r, label, sub], i) => {
        const why = blocked(r);
        const t = h(
          "button.cast-tab",
          { type: "button", role: "tab", "aria-selected": state.runtime === r ? "true" : "false", title: why ? `${label}: ${why}` : `${label} (Ctrl+${i + 1})` },
          h("span.cast-tab-t", {}, label),
          h("span.cast-tab-s", {}, why || sub),
        ) as HTMLButtonElement;
        t.disabled = !!why;
        t.addEventListener("click", () => pickRuntime(r));
        return t;
      }),
    );

    renderPicker();

    // Branch
    const repo = state.repo;
    const cloud = state.runtime === "cloud";
    if (!repo) state.mode = "here";
    else if (cloud && state.mode === "here") state.mode = "existing";
    const modeDefs: [Mode, string, string][] = cloud
      ? [
          ["new", "New branch", repo ? `off ${repo.head ?? "HEAD"}` : ""],
          ["existing", "Existing branch", repo ? `${repo.branches.length} branch${repo.branches.length === 1 ? "" : "es"}` : ""],
        ]
      : [
          ["new", "New worktree", "Ctrl+N"],
          ["existing", "Existing branch", repo ? `${repo.branches.length} branch${repo.branches.length === 1 ? "" : "es"}` : "needs a git project"],
          ["here", "Main clone", repo ? `on ${repo.head ?? "HEAD"}` : "this folder"],
        ];
    modes.classList.toggle("two", modeDefs.length === 2);
    modes.replaceChildren(
      ...modeDefs.map(([m, label, sub]) => {
        const b = pick(label, sub, state.mode === m, () => {
          state.mode = m;
          render();
          if (m === "new") branchInput.focus();
        });
        if (!repo && m !== "here") b.disabled = true;
        return b;
      }),
    );

    let ready = !!state.spell && !state.loadingRepo;
    const where = state.folder ?? "~";
    if (state.loadingRepo) {
      detail.replaceChildren(h("div.preview", {}, "Reading branches…"));
    } else if (state.mode === "new" && repo) {
      const name = state.newBranch.trim();
      const problem = branchProblem(name, repo.branches);
      ready &&= !problem;
      const below = [
        problem
          ? h(name ? "div.error" : "div.preview", {}, problem)
          : h("div.preview", {}, "Creates ", h("b", {}, tilde(worktreePath(repo.root, name))), " on ", h("b", {}, name), ` from ${repo.head ?? "HEAD"}`, cloud ? "; the cloud starts from there" : ""),
        name && !problem && !CONVENTION.test(name) ? h("div.hint", {}, "Tip: type/kebab-name, e.g. feat/cast-dialog") : "",
      ];
      // Leave the box where it is while you type in it: moving it (even
      // back to the same place) takes its focus away.
      if (detail.firstElementChild === branchInput) {
        while (branchInput.nextSibling) branchInput.nextSibling.remove();
        branchInput.after(...below);
      } else {
        detail.replaceChildren(branchInput, ...below);
      }
    } else if (state.mode === "existing" && repo) {
      const select_ = h("select.field.mono", { id: "castExisting", "aria-label": "Existing branch" });
      for (const b of repo.branches) {
        const opt = h("option", { value: b.name }, b.name);
        opt.selected = b.name === state.existing;
        select_.append(opt);
      }
      select_.addEventListener("change", () => {
        state.existing = select_.value;
        render();
      });
      const b = repo.branches.find((x) => x.name === state.existing);
      ready &&= !!b;
      const place = b?.worktree ?? worktreePath(repo.root, state.existing);
      detail.replaceChildren(
        select_,
        !b
          ? h("div.preview", {}, "This project has no branches yet.")
          : cloud
            ? h("div.preview", {}, "Starts from ", h("b", {}, b.name), "'s last commit. Its commits come back to ", h("b", {}, tilde(place)), " when you choose.")
            : h(
                "div.preview",
                {},
                ...(b.worktree
                  ? ["Opens ", h("b", {}, tilde(b.worktree)), b.worktree === repo.root ? " (the main clone)" : ""]
                  : ["Creates ", h("b", {}, tilde(worktreePath(repo.root, b.name))), " for it"]),
              ),
      );
    } else {
      detail.replaceChildren(
        h(
          "div.preview",
          {},
          "Runs in ",
          h("b", {}, tilde(repo?.root ?? where)),
          ...(repo ? [" on ", h("b", {}, repo.head ?? "HEAD"), ". Plan first, and Build makes the worktree once the work is known."] : []),
        ),
      );
    }

    // Spell
    spells.replaceChildren(
      ...app.spells.map((sp) => {
        // A tool that isn't installed is shown, but can't be picked.
        const missing = sp.installed === false;
        const b = h(
          "button.chip-pick",
          { type: "button", role: "radio", "aria-checked": state.spell === sp.name ? "true" : "false", title: missing ? `hex can't find ${sp.name} on its PATH` : (sp.description ?? sp.name) },
          sp.name,
        ) as HTMLButtonElement;
        b.disabled = missing;
        b.addEventListener("click", () => {
          state.spell = sp.name;
          state.picked = true;
          render();
        });
        return b;
      }),
    );
    routeNote.textContent = state.routeNote;
    routeNote.hidden = !state.routeNote || state.picked;

    // Plan it first: the plan team, where the spell can run one.
    const spell = app.spells.find((s) => s.name === state.spell);
    const planTeam = app.teams.find((t) => t.name === "plan");
    const planWhy = !planTeam || !spell?.teams ? `${state.spell || "This spell"} can't run a planning team` : cloud ? "Plans run here or in a local sandbox" : "";
    if (planWhy) state.plan = false;
    planBox.disabled = !!planWhy;
    planBox.checked = state.plan;
    planRow.classList.toggle("off", !!planWhy);
    planText.textContent =
      planWhy ||
      (state.runtime === "sandbox"
        ? "A planning team writes PLAN.md. Build it from the plan's Build button: the builder runs in this sandbox too."
        : "A planning team writes PLAN.md. Build it from the plan's Build button, which makes the worktree and checks the work.");
    planWrap.classList.toggle("on", state.plan);
    // The second opinion is decided now, once, rather than asked later.
    const sp = config.settings.planning.second_pass;
    // Only when there's another tool installed to give it.
    const reviewer = runsAs("second-opinion", spell?.tool ?? null);
    secondRow.hidden = !state.plan || sp.when === "never" || !reviewer;
    if (state.second === null) state.second = sp.when === "always";
    if (!reviewer) state.second = false;
    secondBox.checked = state.second;
    secondRow.lastElementChild!.textContent = `Get a second opinion on the plan from ${reviewer}`;

    // The kits a local sandbox starts with.
    const showKits = state.runtime === "sandbox" && !!state.folder;
    kitBox.hidden = !showKits;
    if (showKits && state.folder) {
      const folder = state.folder;
      if (!state.kits.has(folder)) {
        state.kits.set(folder, null);
        invoke<KitLayer[]>("sandbox_kits", { folder })
          .then((k) => state.kits.set(folder, k))
          .catch(() => state.kits.set(folder, []))
          .finally(render);
      }
      const kits = state.kits.get(folder);
      const WHO: Record<string, string> = { org: "org kit", yours: "your kit", project: "project kit" };
      kitList.replaceChildren(
        ...(kits === null || kits === undefined
          ? [h("div.preview", {}, "Reading the kits…")]
          : kits.length
            ? [
                ...kits.map((k) =>
                  h(
                    "div.cast-kit",
                    {},
                    h("span.cast-kit-n", {}, k.name),
                    h("span.cast-kit-d", {}, [WHO[k.layer] ?? k.layer, k.detail].filter(Boolean).join(" · ")),
                    k.problem ? h("span.chip.st-attention", { title: k.problem }, "can't be used") : k.asks ? h("span.chip.st-attention", { title: "New or changed: hex shows it and asks before it's built" }, "asks first") : "",
                  ),
                ),
                kits.some((k) => k.problem)
                  ? h("div.error", {}, kits.find((k) => k.problem)!.problem!)
                  : kits.some((k) => k.asks)
                    ? h("div.preview", {}, "You'll be asked about the marked kits before they're built. Other hosts are held until you allow them.")
                    : h("div.preview", {}, "Hosts the kits don't allow are held until you allow them."),
              ]
            : [h("div.preview", {}, "No kits: the agent's own sandbox. Add one in the project's .hex/sandbox/ or Settings → Sandboxes.")]),
      );
    }

    // The cloud's size and bill
    cloudNote.hidden = !cloud;
    sizeRow.hidden = !cloud;
    // The spell's size, else settings', until one is picked here.
    const spellSize = spell?.cloud_size as CloudSize | null | undefined;
    sizeSel.value = state.cloudSize ?? spellSize ?? config.settings.sandbox?.cloud_size ?? "small";

    error.textContent = state.error;
    error.hidden = !state.error;
    const label = repo?.name ?? (state.folder ? basename(state.folder) : "~");
    const where_ = state.runtime === "sandbox" ? " · sandbox" : cloud ? " · cloud" : "";
    go.textContent = state.busy || `${state.plan ? "Plan with" : "Cast"} ${state.spell} ${state.plan ? "in" : "into"} ${label}${where_}`;
    go.disabled = !ready || !!state.busy;
  }

  function pick(label: string, sub: string, checked: boolean, run: () => void, title?: string) {
    const b = h("button.pick", { type: "button", role: "radio", "aria-checked": checked ? "true" : "false", title }, h("span", {}, label), h("span.sub", {}, sub));
    b.addEventListener("click", run);
    return b;
  }

  /* ---------- submit ---------- */
  async function cast() {
    const repo = state.repo;
    state.error = "";
    try {
      let cwd: string | null = repo?.root ?? state.folder;
      if (repo && state.mode === "new") {
        state.busy = "Creating worktree…";
        render();
        cwd = await invoke<string>("create_worktree", { repo: repo.root, branch: state.newBranch.trim(), newBranch: true });
      } else if (repo && state.mode === "existing") {
        const b = repo.branches.find((x) => x.name === state.existing);
        cwd = b?.worktree ?? null;
        if (!cwd) {
          state.busy = "Creating worktree…";
          render();
          cwd = await invoke<string>("create_worktree", { repo: repo.root, branch: state.existing, newBranch: false });
        }
      }
      state.busy = "Casting…";
      render();
      const team = state.plan ? "plan" : null;
      const session = await invoke<SessionInfo>("spawn_session", {
        spell: state.spell,
        cwd,
        cols: 80,
        rows: 24,
        team,
        secondOpinion: team ? state.second : null,
        runtime: state.runtime,
        cloudSize: state.runtime === "cloud" ? sizeSel.value : null,
      });
      remember(repo?.root ?? state.folder ?? "");
      dlg.close();
      onCast(session);
    } catch (e) {
      state.error = String(e);
      state.busy = "";
      render();
    }
  }

  /* ---------- assemble ---------- */
  branchInput.addEventListener("input", () => {
    state.newBranch = branchInput.value;
    render();
  });

  const close = h("button.icon-btn", { type: "button", "aria-label": "Close" }, "×");
  close.addEventListener("click", () => dlg.close());
  const form = h("form", { method: "dialog" });
  form.append(
    h("div.cast-head", {}, h("h2", { id: "castTitle" }, "Cast a spell"), close),
    tabs,
    h(
      "div.cast-body",
      {},
      h("fieldset", {}, h("legend", {}, "Project"), project, picker),
      h("fieldset", {}, h("legend", {}, "Branch"), modes, detail),
      kitBox,
      h("fieldset", {}, h("legend", {}, "Spell"), spells, routeNote),
      planWrap,
      sizeRow,
      cloudNote,
      error,
    ),
    h("div.cast-foot", {}, h("span.hint", {}, h("kbd", {}, "Enter"), " casts · ", h("kbd", {}, "Ctrl+1"), "–", h("kbd", {}, "3"), " where · type to change project"), go),
  );
  form.addEventListener("submit", (e) => {
    e.preventDefault();
    if (!go.disabled) void cast();
  });
  dlg.addEventListener("close", () => dlg.remove());
  dlg.addEventListener("keydown", (e) => {
    e.stopPropagation();
    const target = e.target as HTMLElement;
    const typing = target instanceof HTMLInputElement && target.type !== "checkbox" ? true : target instanceof HTMLTextAreaElement || target instanceof HTMLSelectElement;
    const mod = e.ctrlKey || e.metaKey;
    if (mod && !e.altKey && !e.shiftKey && ["1", "2", "3"].includes(e.key)) {
      e.preventDefault();
      pickRuntime((["host", "sandbox", "cloud"] as Runtime[])[Number(e.key) - 1]);
      return;
    }
    if (mod && !e.altKey && e.key.toLowerCase() === "n" && state.repo) {
      e.preventDefault();
      state.mode = "new";
      if (state.picking) state.picking = false;
      render();
      branchInput.focus();
      return;
    }
    // Typing a letter anywhere but a text box goes to the project picker.
    if (!typing && !mod && !e.altKey && e.key.length === 1 && e.key !== " ") {
      e.preventDefault();
      openPicker(e.key);
      return;
    }
    // Enter casts from anywhere but a text box, a list or a button that
    // does something else.
    if (e.key === "Enter" && !typing && !(target instanceof HTMLButtonElement && target !== go)) {
      e.preventDefault();
      if (!go.disabled) void cast();
    }
  });
  dlg.append(form);
  render();
  document.body.append(dlg);
  dlg.showModal();
  go.focus();
  void select(state.folder);
}
