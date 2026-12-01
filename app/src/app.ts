// The shape of the app controller that the views (sidebar, tabs, grid, cast
// dialog) read from and call into. Implemented in main.ts.

import type { Preset, Zone } from "./layout";
import type { Layout, SessionInfo, SpellInfo, TeamInfo, WorkInfo, Workspace } from "./protocol";
import type { Terminals } from "./terminals";

export interface App {
  sessions: Map<string, SessionInfo>;
  spells: SpellInfo[];
  teams: TeamInfo[];
  /** Pieces of work (plan → review → build), by id. */
  works: Map<string, WorkInfo>;
  ws: Workspace;
  /** Sessions that went idle or started waiting while you weren't looking at them. */
  unseen: Set<string>;
  terminals: Terminals;

  show(session: string): void;
  /** Open a document in a pane beside its session (or the focused pane). */
  openDocument(path: string, session: string | null): void;
  place(session: string, pane: string | null, zone: Zone): void;
  focusPane(pane: string): void;
  closePane(pane: string): void;
  switchTab(index: number, direction?: number): void;
  newTab(preset: Preset | null): void;
  /** Open a new tab holding `layout` (e.g. from a project layout file). */
  addTab(name: string, layout: Layout): void;
  closeTab(index: number): void;
  renameTab(index: number, name: string): void;
  /** Re-render after the active tab's layout was edited in place (e.g. a resize). */
  layoutChanged(): void;
  openCast(slot?: string | null): void;
  kill(session: string): void;
  /** End these sessions (running or not) and remove them. */
  endSessions(ids: string[]): void;
  /** Open a shell in a session's Docker sandbox, beside it. */
  sandboxShell(session: string): void;
  /** Fast-forward a cloud session's worktree here to its commits. */
  takeCloudCommits(session: string): void;
  keepAwake(session: string, on: boolean): void;
  /** Remove a piece of work: its sessions end; its files stay. */
  removeWork(work: string): void;
}
