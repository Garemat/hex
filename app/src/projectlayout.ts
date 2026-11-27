// Opening a project layout file (config.rs): ask for any "ask" branches,
// create the worktrees, cast every pane, and open them as a new tab.

import { invoke } from "@tauri-apps/api/core";
import type { App } from "./app";
import { branchProblem, worktreePath } from "./branches";
import type { ProjectLayout } from "./config";
import { PRESETS, type Preset, panes } from "./layout";
import type { RepoDetails, SessionInfo } from "./protocol";
import { h, tilde, toast } from "./ui";

const SHAPE_PRESET: Record<string, Preset> = {
  single: "single",
  columns: "columns",
  "main-stack": "stack",
  "grid-2x2": "quad",
};

export async function openProjectLayout(app: App, layout: ProjectLayout) {
  const repo = await invoke<RepoDetails>("get_repo", { path: layout.project }).catch(() => null);
  const asks = layout.panes.filter((p) => p.branch === "ask").length;
  let asked: string[] = [];
  if (asks) {
    if (!repo) {
      toast(`${layout.name}: ${tilde(layout.project)} isn't a git project, so it can't ask for a branch`);
      return;
    }
    const names = await askBranches(layout, repo, asks);
    if (!names) return;
    asked = names;
  }

  toast(`Opening ${layout.name}…`);
  const tree = PRESETS[SHAPE_PRESET[layout.shape] ?? "single"]();
  const slots = panes(tree);
  const failures: string[] = [];
  let next = 0;
  for (const [i, pane] of layout.panes.entries()) {
    try {
      let cwd = repo?.root ?? layout.project;
      if (pane.branch) {
        if (!repo) throw new Error(`${tilde(layout.project)} isn't a git project`);
        const name = pane.branch === "ask" ? asked[next++] : pane.branch;
        const known = repo.branches.find((b) => b.name === name);
        cwd = known?.worktree ?? (await invoke<string>("create_worktree", { repo: repo.root, branch: name, newBranch: !known }));
      }
      const s = await invoke<SessionInfo>("spawn_session", { spell: pane.spell, cwd, cols: 80, rows: 24 });
      app.sessions.set(s.id, s);
      if (slots[i]) slots[i].session = s.id;
    } catch (e) {
      failures.push(`pane ${i + 1} (${pane.spell}): ${e}`);
    }
  }
  app.addTab(layout.name, tree);
  if (failures.length) toast(`${layout.name}: ${failures.join("; ")}`);
}

/** Ask for the new branch names a layout's "ask" panes need. Null if cancelled. */
function askBranches(layout: ProjectLayout, repo: RepoDetails, count: number): Promise<string[] | null> {
  return new Promise((resolve) => {
    const dlg = h("dialog.cast.ask", { "aria-labelledby": "askTitle" });
    const inputs = Array.from({ length: count }, (_, i) =>
      h("input.field.mono", { placeholder: "feat/what-youre-building", spellcheck: "false", autocomplete: "off", "aria-label": `Branch ${i + 1}` }),
    );
    const notes = inputs.map(() => h("div.preview"));
    const go = h("button.btn.primary", { type: "submit" }, "Open");
    let result: string[] | null = null;

    const check = () => {
      const names = inputs.map((x) => x.value.trim());
      let ok = true;
      names.forEach((name, i) => {
        const dup = names.indexOf(name) !== i ? `${name} is used twice.` : null;
        const problem = dup ?? branchProblem(name, repo.branches);
        ok &&= !problem;
        notes[i].replaceChildren(problem ? problem : h("span", {}, "Creates ", h("b", {}, tilde(worktreePath(repo.root, name)))));
        notes[i].classList.toggle("error", !!problem && !!name);
      });
      go.disabled = !ok;
    };
    inputs.forEach((x) => x.addEventListener("input", check));

    const form = h("form", { method: "dialog" });
    const cancel = h("button.btn", { type: "button" }, "Cancel");
    cancel.addEventListener("click", () => dlg.close());
    form.append(
      h("div.cast-head", {}, h("h2", { id: "askTitle" }, `Open ${layout.name}`)),
      h(
        "div.cast-body",
        {},
        h("div.preview", {}, `${count === 1 ? "One pane wants" : `${count} panes want`} a new worktree in `, h("b", {}, repo.name), ". Name the branch", count === 1 ? "." : "es."),
        ...inputs.flatMap((x, i) => [x, notes[i]]),
      ),
      h("div.cast-foot", {}, cancel, go),
    );
    form.addEventListener("submit", (e) => {
      e.preventDefault();
      if (go.disabled) return;
      result = inputs.map((x) => x.value.trim());
      dlg.close();
    });
    dlg.addEventListener("keydown", (e) => e.stopPropagation());
    dlg.addEventListener("close", () => {
      dlg.remove();
      resolve(result);
    });
    dlg.append(form);
    document.body.append(dlg);
    check();
    dlg.showModal();
    inputs[0].focus();
  });
}
