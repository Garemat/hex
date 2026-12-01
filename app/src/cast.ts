// The cast dialog: where (recent projects, search, or any folder), which
// branch (a new worktree, an existing branch, or none), and which spell.

import { runsAs } from "./agents";
import { invoke } from "@tauri-apps/api/core";
import { open as pickFolder } from "@tauri-apps/plugin-dialog";
import type { App } from "./app";
import { CLOUD_SIZES, type CloudSize, config } from "./config";
import { findPane } from "./layout";
import { CONVENTION, branchProblem, worktreePath } from "./branches";
import type { ProjectInfo, RepoDetails, RouteInfo, SessionInfo } from "./protocol";
import { basename, h, tilde } from "./ui";

const RECENT_KEY = "hex.recentFolders";
const RECENT_MAX = 12;

type Mode = "new" | "existing" | "here";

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
    query: "",
    mode: "new" as Mode,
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
    team: "",
    /** For a team: a second opinion on its plan (null: ask when it's ready). */
    second: null as boolean | null,
    /** Where it runs: this machine, or a Docker sandbox of its own. */
    runtime: "host" as "host" | "sandbox" | "cloud",
    /** The cloud size picked here (null: the spell's, else settings'). */
    cloudSize: null as CloudSize | null,
    /** Whether sandboxes work, here and in Docker's cloud (null: still asking hexd). */
    sandbox: null as { ready: boolean; note: string | null; cloud_ready: boolean; cloud_note: string | null } | null,
    busy: "",
    error: "",
  };

  /* ---------- elements that keep focus across re-renders ---------- */
  const search = h("input.field", { id: "castSearch", placeholder: "Search projects…", spellcheck: "false", autocomplete: "off" });
  const branchInput = h("input.field.mono", { id: "castBranch", placeholder: "feat/what-youre-building", spellcheck: "false", autocomplete: "off", "aria-label": "New branch name" });
  const chips = h("div.chips", { role: "radiogroup", "aria-label": "Recent projects" });
  const results = h("div.results", { role: "radiogroup", "aria-label": "Projects" });
  const modes = h("div.modes", { role: "radiogroup", "aria-label": "Branch" });
  const detail = h("div.detail");
  const spells = h("div.spells", { role: "radiogroup", "aria-label": "Spell" });
  const routeNote = h("div.preview.route-note", { hidden: true });
  const teams = h("div.spells", { role: "radiogroup", "aria-label": "Team" });
  const secondBox = h("input", { type: "checkbox", id: "castSecond" }) as HTMLInputElement;
  const secondRow = h("label.appr-choice", {}, secondBox, h("span", {}, ""));
  secondBox.addEventListener("change", () => (state.second = secondBox.checked));
  const teamSet = h("fieldset", {}, h("legend", {}, "Team"), teams, secondRow);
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

  /** The user chose "No worktree" themselves (vs. it being forced by a plain folder). */
  let wasHere = false;
  let firstLoad = true;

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
      state.existing = repo.branches.find((b) => b.name !== repo.head)?.name ?? repo.head ?? "";
      if (state.mode === "here" && !wasHere) state.mode = "new";
    } catch {
      if (state.folder !== folder) return;
      state.mode = "here"; // a plain folder: no branches to pick
    } finally {
      if (state.folder === folder) {
        state.loadingRepo = false;
        render();
        if (firstLoad && state.repo && state.mode === "new") branchInput.focus();
        firstLoad = false;
      }
    }
  }

  /* ---------- render ---------- */
  const projectName = (folder: string) => state.projects.find((p) => p.root === folder)?.name ?? basename(folder);

  function render() {
    // Where
    const top = (recent.length ? recent : state.projects.map((p) => p.root)).slice(0, 3);
    chips.replaceChildren(
      ...top.map((f) => pick(`${projectName(f)}`, tilde(f), state.folder === f, () => select(f), f)),
      ...(top.length ? [] : [h("span.sub", {}, state.loadingProjects ? "Looking for projects…" : "Projects you cast into show up here.")]),
    );

    const q = state.query.toLowerCase();
    const list = state.projects.filter((p) => (q ? p.name.toLowerCase().includes(q) || p.root.toLowerCase().includes(q) : !top.includes(p.root)));
    const browse = h("button.result", { type: "button" }, h("span", {}, "Browse…"), h("span.sub", {}, "any folder"));
    browse.addEventListener("click", async () => {
      const chosen = await pickFolder({ directory: true, multiple: false, defaultPath: state.folder ?? undefined }).catch(() => null);
      if (typeof chosen === "string") select(chosen);
    });
    const home = h("button.result", { type: "button", role: "radio", "aria-checked": state.folder === null ? "true" : "false" }, h("span", {}, "Home folder"), h("span.sub", {}, "~ · no project"));
    home.addEventListener("click", () => select(null));
    results.replaceChildren(
      ...list.map((p) => {
        const b = h("button.result", { type: "button", role: "radio", "aria-checked": state.folder === p.root ? "true" : "false" }, h("span", {}, p.name), h("span.sub", {}, tilde(p.root)));
        b.addEventListener("click", () => select(p.root));
        return b;
      }),
      ...(q && !list.length && !state.loadingProjects ? [h("div.sub.pad", {}, `No projects match "${state.query}".`)] : []),
      ...(q ? [] : [home]),
      browse,
    );

    // Branch
    const repo = state.repo;
    const isRepo = !!repo;
    if (!isRepo) state.mode = "here";
    const modeDefs: [Mode, string, string][] = [
      ["new", "New worktree", repo ? `branch off ${repo.head ?? "HEAD"}` : "needs a git project"],
      ["existing", "Existing branch", repo ? `${repo.branches.length} branch${repo.branches.length === 1 ? "" : "es"}` : "needs a git project"],
      ["here", "No worktree", repo ? "use the main clone" : "run in this folder"],
    ];
    modes.replaceChildren(
      ...modeDefs.map(([m, label, sub]) => {
        const b = pick(label, sub, state.mode === m, () => {
          state.mode = m;
          wasHere = m === "here";
          render();
          if (m === "new") branchInput.focus();
        });
        if (!isRepo && m !== "here") b.disabled = true;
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
          : h("div.preview", {}, "Creates ", h("b", {}, tilde(worktreePath(repo.root, name))), " on ", h("b", {}, name), ` from ${repo.head ?? "HEAD"}`),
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
      detail.replaceChildren(
        select_,
        b
          ? h(
              "div.preview",
              {},
              ...(b.worktree
                ? ["Opens ", h("b", {}, tilde(b.worktree)), b.worktree === repo.root ? " (the main clone)" : ""]
                : ["Creates ", h("b", {}, tilde(worktreePath(repo.root, b.name))), " for it"]),
            )
          : h("div.preview", {}, "This project has no branches yet."),
      );
    } else {
      detail.replaceChildren(h("div.preview", {}, "Runs in ", h("b", {}, tilde(repo?.root ?? where))));
    }

    // Spell
    spells.replaceChildren(
      ...app.spells.map((sp) => {
        // A tool that isn't installed is shown, but can't be picked.
        const missing = sp.installed === false;
        const b = pick(sp.name, missing ? "Not installed" : (sp.description ?? ""), state.spell === sp.name, () => {
          state.spell = sp.name;
          state.picked = true;
          render();
        }, missing ? `hex can't find ${sp.name} on its PATH` : undefined);
        (b as HTMLButtonElement).disabled = missing;
        return b;
      }),
    );

    routeNote.textContent = state.routeNote;
    routeNote.hidden = !state.routeNote || state.picked;

    // Team: only for spells that can run one.
    const canTeam = !!app.spells.find((s) => s.name === state.spell)?.teams && app.teams.length > 0;
    if (!canTeam) state.team = "";
    teamSet.hidden = !canTeam;
    // The second opinion is decided now, once, rather than asked later.
    const sp = config.settings.planning.second_pass;
    // Only when there's another tool installed to give it.
    const reviewer = runsAs("second-opinion", app.spells.find((s) => s.name === state.spell)?.tool ?? null);
    secondRow.hidden = !state.team || sp.when === "never" || !reviewer;
    if (state.second === null) state.second = sp.when === "always";
    if (!reviewer) state.second = false;
    secondBox.checked = state.second;
    secondRow.lastElementChild!.textContent = `Get a second opinion on the plan from ${reviewer}`;
    teams.replaceChildren(
      pick("None", "Just the agent", state.team === "", () => {
        state.team = "";
        render();
      }),
      ...app.teams.map((t) =>
        pick(t.name, t.description, state.team === t.name, () => {
          state.team = t.name;
          render();
        }, t.description),
      ),
    );

    // A sandbox needs sbx, a project folder, and no team (teams call
    // hexd's tools, which a sandbox can't reach yet).
    const why = !state.sandbox
      ? "Checking…"
      : !state.sandbox.ready
        ? (state.sandbox.note ?? "Not available")
        : state.team
          ? "Teams run on your machine for now"
          : state.folder === null
            ? "Pick a project folder"
            : "";
    if (why && state.runtime === "sandbox") state.runtime = "host";
    const boxed = pick("Docker sandbox", why || "A VM of its own; sees only this project", state.runtime === "sandbox", () => {
      state.runtime = "sandbox";
      render();
    }, why || undefined);
    boxed.disabled = !!why;
    // The cloud starts from a branch's last commit: it needs a git project.
    const cloudWhy = !state.sandbox
      ? "Checking…"
      : !state.sandbox.cloud_ready
        ? (state.sandbox.cloud_note ?? "Not available")
        : state.team
          ? "Teams run on your machine for now"
          : !state.repo
            ? "Pick a git project"
            : "";
    if (cloudWhy && state.runtime === "cloud") state.runtime = "host";
    const inCloud = pick(
      "Docker cloud",
      cloudWhy || "Its own VM in Docker's cloud; starts from the branch's last commit",
      state.runtime === "cloud",
      () => {
        state.runtime = "cloud";
        render();
      },
      cloudWhy || undefined,
    );
    inCloud.disabled = !!cloudWhy;
    runtime.replaceChildren(
      pick("Host", "Your machine", state.runtime === "host", () => {
        state.runtime = "host";
        render();
      }),
      boxed,
      inCloud,
    );
    cloudNote.hidden = state.runtime !== "cloud";
    sizeRow.hidden = state.runtime !== "cloud";
    // The spell's size, else settings', until one is picked here.
    const spellSize = app.spells.find((s) => s.name === state.spell)?.cloud_size as CloudSize | null | undefined;
    sizeSel.value = state.cloudSize ?? spellSize ?? config.settings.sandbox?.cloud_size ?? "small";

    error.textContent = state.error;
    error.hidden = !state.error;
    const label = repo?.name ?? (state.folder ? basename(state.folder) : "~");
    go.textContent = state.busy || `Cast ${state.spell}${state.team ? ` (${state.team} team)` : ""} into ${label}${state.runtime === "sandbox" ? " (sandbox)" : state.runtime === "cloud" ? " (cloud)" : ""}`;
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
      const session = await invoke<SessionInfo>("spawn_session", { spell: state.spell, cwd, cols: 80, rows: 24, team: state.team || null, secondOpinion: state.team ? state.second : null, runtime: state.runtime, cloudSize: state.runtime === "cloud" ? sizeSel.value : null });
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
  search.addEventListener("input", () => {
    state.query = search.value.trim();
    render();
  });
  search.addEventListener("keydown", (e) => {
    if (e.key === "Enter") {
      e.preventDefault();
      results.querySelector<HTMLButtonElement>("button.result")?.click();
    }
  });
  branchInput.addEventListener("input", () => {
    state.newBranch = branchInput.value;
    render();
  });

  const close = h("button.icon-btn", { type: "button", "aria-label": "Close" }, "×");
  close.addEventListener("click", () => dlg.close());
  const runtime = h("div.chips", { role: "radiogroup", "aria-label": "Runtime" });
  const sizeSel = h("select.field", { id: "castCloudSize", "aria-label": "Docker cloud size" }, ...CLOUD_SIZES.map(([v, text]) => h("option", { value: v }, text))) as HTMLSelectElement;
  sizeSel.addEventListener("change", () => {
    state.cloudSize = sizeSel.value as CloudSize;
  });
  const sizeRow = h("label.cast-size", { hidden: true }, h("span", {}, "Size"), sizeSel);
  // Said every time the cloud is picked: what leaves this machine.
  const cloudNote = h(
    "div.preview",
    { hidden: true },
    "The branch's history and this session's transcripts go to Docker's cloud. Uncommitted changes don't. Billed per second while it runs; it stops when the session ends.",
  );
  invoke<{ ready: boolean; note: string | null; cloud_ready: boolean; cloud_note: string | null }>("sandbox_status")
    .then((s) => (state.sandbox = s))
    .catch((e) => (state.sandbox = { ready: false, note: String(e), cloud_ready: false, cloud_note: String(e) }))
    .finally(render);
  const form = h("form", { method: "dialog" });
  form.append(
    h("div.cast-head", {}, h("h2", { id: "castTitle" }, "Cast a spell"), close),
    h(
      "div.cast-body",
      {},
      h("fieldset", {}, h("legend", {}, "Where"), chips, search, results),
      h("fieldset", {}, h("legend", {}, "Branch"), modes, detail),
      h("fieldset", {}, h("legend", {}, "Spell"), spells, routeNote),
      teamSet,
      h("fieldset", {}, h("legend", {}, "Runtime"), runtime, sizeRow, cloudNote),
      error,
    ),
    h("div.cast-foot", {}, h("span.hint", {}, "Opens beside the focused pane · ", h("kbd", {}, "Esc"), " to cancel"), go),
  );
  form.addEventListener("submit", (e) => {
    e.preventDefault();
    if (!go.disabled) void cast();
  });
  dlg.addEventListener("close", () => dlg.remove());
  dlg.addEventListener("keydown", (e) => e.stopPropagation());
  dlg.append(form);
  render();
  document.body.append(dlg);
  dlg.showModal();
  search.focus();
  void select(state.folder);
}
