// hex's agents (agents.toml, owned by hexd): the leads of teams, the
// agents they hand work to, and the ones hex runs itself (the second
// opinion and the verifier). Settings → Agents edits them.

import { invoke } from "@tauri-apps/api/core";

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

const CLI_NAME: Record<string, string> = { claude: "Claude Code", codex: "Codex" };

/** Who an agent hex runs itself runs as, beside a session on `lead` (a CLI). */
export function runsAs(name: string, lead: string | null): string {
  const a = list.find((x) => x.name === name)?.def;
  const on = a?.runs_on === "claude" || a?.runs_on === "codex" ? a.runs_on : lead === "codex" ? "claude" : "codex";
  const model = a?.models?.[on]?.trim();
  return `${CLI_NAME[on]}${model ? ` (${model})` : ""}`;
}
