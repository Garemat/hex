// The shape of the app controller that the views (sidebar, tabs, grid, cast
// dialog) read from and call into. Implemented in main.ts.

import type { Preset, Zone } from "./layout";
import type { Layout, SessionInfo, SpellInfo, TeamInfo, Workspace } from "./protocol";
import type { Terminals } from "./terminals";

export interface App {
  sessions: Map<string, SessionInfo>;
  spells: SpellInfo[];
  teams: TeamInfo[];
  ws: Workspace;
  /** Sessions that went idle or started waiting while you weren't looking at them. */
  unseen: Set<string>;
  terminals: Terminals;

  show(session: string): void;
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
}
