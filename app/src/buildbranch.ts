// Before a build: a plan made on the main clone is built on a branch of
// its own (docs/UI.md). This asks for the branch's name, filled in from
// the plan (`<kind>/<title>`); hexd makes the worktree and starts the
// builder there. A plan already in a worktree builds where it is.

import { invoke } from "@tauri-apps/api/core";
import { CONVENTION, branchProblem, isMainClone, planBranch, worktreePath } from "./branches";
import type { PlanRevision, RepoDetails } from "./protocol";
import { h, tilde } from "./ui";

/** What to pass as the build's branch: `undefined` to build in place,
 * a name for a new branch, or `null` when the user cancelled. */
export async function buildBranch(folder: string): Promise<string | undefined | null> {
  const repo = await invoke<RepoDetails>("get_repo", { path: folder }).catch(() => null);
  if (!repo || !isMainClone(folder, repo.root)) return undefined;
  const revisions = await invoke<PlanRevision[]>("plan_revisions", { folder }).catch(() => [] as PlanRevision[]);
  const latest = revisions[revisions.length - 1];
  return ask(repo, planBranch(latest?.title ?? "", latest?.kind));
}

function ask(repo: RepoDetails, suggestion: string): Promise<string | null> {
  return new Promise((resolve) => {
    const input = h("input.field.mono", { id: "buildBranch", spellcheck: "false", autocomplete: "off", "aria-label": "Branch name", value: suggestion }) as HTMLInputElement;
    const below = h("div.detail");
    const go = h("button.btn.primary", { type: "submit" }, "Build on this branch");
    const cancel = h("button.btn", { type: "button" }, "Cancel");
    const close = h("button.icon-btn", { type: "button", "aria-label": "Close" }, "×");
    const form = h("form", { method: "dialog" });
    const dlg = h("dialog.cast.build-branch", { "aria-labelledby": "buildBranchTitle" });
    let answer: string | null = null;

    const check = () => {
      const name = input.value.trim();
      const problem = branchProblem(name, repo.branches);
      below.replaceChildren(
        problem
          ? h(name ? "div.error" : "div.preview", {}, problem)
          : h("div.preview", {}, "Creates ", h("b", {}, tilde(worktreePath(repo.root, name))), " on ", h("b", {}, name), ` from ${repo.head ?? "HEAD"}, with the plan, and starts the builder there.`),
        name && !problem && !CONVENTION.test(name) ? h("div.hint", {}, "Tip: type/kebab-name, e.g. fix/cache-timer") : "",
      );
      go.disabled = !!problem;
    };
    input.addEventListener("input", check);
    cancel.addEventListener("click", () => dlg.close());
    close.addEventListener("click", () => dlg.close());
    form.addEventListener("submit", (e) => {
      e.preventDefault();
      if (go.disabled) return;
      answer = input.value.trim();
      dlg.close();
    });
    form.append(
      h("div.cast-head", {}, h("h2", { id: "buildBranchTitle" }, "Build on a new branch"), close),
      h(
        "div.cast-body",
        {},
        h("p.cast-lead", {}, "This plan is on the main clone", repo.head ? ` (${repo.head})` : "", ". The build gets a worktree of its own, named from the plan; change the name if it's not right."),
        h("fieldset", {}, h("legend", {}, "Branch"), input, below),
      ),
      h("div.cast-foot", {}, h("span.hint", {}, h("kbd", {}, "Enter"), " builds · ", h("kbd", {}, "Esc"), " cancels"), h("div.row-actions", {}, cancel, go)),
    );
    dlg.append(form);
    dlg.addEventListener("keydown", (e) => e.stopPropagation());
    dlg.addEventListener("close", () => {
      dlg.remove();
      resolve(answer);
    });
    check();
    document.body.append(dlg);
    dlg.showModal();
    input.focus();
    // The kind is right more often than the words: select the words.
    const slash = suggestion.indexOf("/");
    input.setSelectionRange(slash + 1, suggestion.length);
  });
}
