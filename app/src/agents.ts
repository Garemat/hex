// hex's agents (agents.toml, owned by hexd): the leads of teams, the
// agents they hand work to, and the ones hex runs itself (the second
// opinion and the verifier). Settings → Agents edits them.

import { invoke } from "@tauri-apps/api/core";
import { provider, providers } from "./catalog";

export type AgentTools = "read" | "research" | "all";

export interface AgentDef {
  description: string;
  prompt: string;
  models?: Record<string, string>;
  effort?: string | null;
  tools: AgentTools;
  saves_plan?: boolean;
  max_turns?: number | null;
  /** For agents hex runs itself: "claude", "codex" or "other". */
  runs_on?: string | null;
  /** Teams that can hand it work, besides those that list it. */
  teams?: string[];
}

export interface AgentInfo {
  name: string;
  def: AgentDef;
  builtin: boolean;
  custom: boolean;
}

let list: AgentInfo[] = [];
const listeners: (() => void)[] = [];

export const agents = () => list;
export const onAgents = (f: () => void) => listeners.push(f);
const changed = (next: AgentInfo[]) => {
  list = next;
  for (const f of listeners) f();
};

export async function loadAgents() {
  changed(await invoke<AgentInfo[]>("list_agents"));
}

/** Save agent `name`; `null` resets a built-in, or removes one of yours. */
export async function saveAgent(name: string, def: AgentDef | null) {
  changed(await invoke<AgentInfo[]>("save_agent", { name, def }));
}

/**
 * Who an agent hex runs itself (second opinion, verifier) runs as, beside a
 * session on `lead` (a CLI): "Codex (gpt-6.2-sol)". `null` when there's no
 * installed tool for it (only Claude Code installed, say), as hexd decides.
 */
export function runsAs(name: string, lead: string | null): string | null {
  const a = list.find((x) => x.name === name)?.def;
  const pinned = a?.runs_on && a.runs_on !== "other" ? a.runs_on : null;
  // Before the list loads, assume what hexd defaults to.
  const installed = (id: string) => provider(id)?.installed ?? !providers().length;
  // As hexd picks: a pinned tool if it's there, else another installed tool
  // that can run checkers than the work's.
  const others = providers().filter((p) => p.teams && p.id !== lead);
  const on = pinned ? (installed(pinned) ? pinned : null) : (others[0]?.id ?? null);
  if (!on) return null;
  const model = a?.models?.[on]?.trim();
  return `${provider(on)?.tool ?? on}${model ? ` (${model})` : ""}`;
}
