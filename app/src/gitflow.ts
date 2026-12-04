// hex's git workflow per project (docs/GIT.md): a small badge on the
// project's sidebar heading (profile, problems) and its right-click menu to
// turn the workflow on or off. Status comes with the repo's details and is
// cached here; the sidebar re-renders when it arrives.

import { invoke } from "@tauri-apps/api/core";
import type { GitWorkflow, RepoDetails } from "./protocol";
import { h, type MenuItem, toast } from "./ui";

const status = new Map<string, GitWorkflow | null>();
const asked = new Set<string>();
let changed: () => void = () => {};

/** Re-render whoever shows the status when it changes. */
export function onGitStatus(f: () => void) {
  changed = f;
}

function load(root: string) {
  if (asked.has(root)) return;
  asked.add(root);
  void invoke<RepoDetails>("get_repo", { path: root })
    .then((r) => {
      status.set(root, r.git ?? null);
      changed();
    })
    .catch(() => status.set(root, null));
}

/** Ask again (after a change elsewhere). */
export function refreshGitStatus(root?: string) {
  if (root) asked.delete(root);
  else asked.clear();
  for (const r of root ? [root] : [...status.keys()]) load(r);
}

/** Whether the workflow is on for `root` (false until known). */
export function gitOn(root: string): boolean {
  if (!root) return false;
  load(root);
  return status.get(root)?.on ?? false;
}

/** The badge for a project heading, or nothing while it's off. */
export function gitBadge(root: string): HTMLElement | null {
  if (!root) return null;
  load(root);
  const g = status.get(root);
  if (!g?.on) return null;
  const problems = g.warnings.length;
  const lines = [
    "hex's git workflow is on: checks at commit and push, push after commit, PRs",
    g.profile ? `Profile: ${g.profile}` : "No profile (git.toml matches none)",
    g.provider ? `PRs open on ${g.provider}` : "PRs: this remote's host isn't one hex knows",
    ...g.warnings.map((w) => `⚠ ${w}`),
  ];
  return h(`span.git-badge${problems ? ".warn" : ""}`, { title: lines.join("\n") }, problems ? `git ⚠ ${problems}` : g.profile ? `git · ${g.profile}` : "git");
}

/** Right-click items for a project heading. */
export function gitMenu(root: string): MenuItem[] {
  if (!root) return [];
  const g = status.get(root);
  const set = (on: boolean) =>
    void invoke<RepoDetails>("set_git_workflow", { path: root, on })
      .then((r) => {
        status.set(root, r.git ?? null);
        changed();
        const notes = r.git?.notes ?? [];
        const warn = r.git?.warnings ?? [];
        toast(
          [on ? `hex's git workflow is on${r.git?.profile ? ` (profile ${r.git.profile})` : ""}` : "hex's git workflow is off", ...notes, ...warn].join("\n"),
        );
      })
      .catch((e) => toast(`Couldn't change the git workflow: ${e}`));
  if (g?.on) {
    return [{ label: "Turn off hex's git workflow", run: () => set(false) }];
  }
  return [
    {
      label: g?.matched ? `Use hex's git workflow (profile ${g.matched})` : "Use hex's git workflow",
      run: () => set(true),
    },
  ];
}
