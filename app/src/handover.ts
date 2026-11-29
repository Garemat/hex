// "Continue on…": hand a session's work to another agent tool. hexd builds
// the brief, starts the new session in the same folder and slot, and ends
// the old one (see docs/ROUTING.md).

import { invoke } from "@tauri-apps/api/core";
import type { App } from "./app";
import { providers } from "./catalog";
import type { SessionInfo } from "./protocol";
import { type MenuItem, sessionLabel, toast } from "./ui";

/** Menu items to move `s` to each other installed tool. */
export function handoverItems(app: App, s: SessionInfo): MenuItem[] {
  const current = app.spells.find((sp) => sp.name === s.spell)?.tool;
  if (!current) return [];
  // Checkers aren't moved: they're rerun.
  const role: string | undefined = s.work?.role;
  if (role === "reviewer" || role === "verifier") return [];
  const busy = s.state.kind === "working" || s.state.kind === "starting";
  return providers()
    .filter((p) => p.installed !== false && p.id !== current)
    .map((p) => ({
      label: `Continue on ${p.tool}`,
      hint: busy ? "after this turn" : undefined,
      disabled: busy,
      run: () => {
        toast(`Handing ${sessionLabel(s)} to ${p.tool}…`);
        invoke<SessionInfo>("handover", { session: s.id, tool: p.id })
          .then((next) => {
            toast(`${sessionLabel(s)} continues on ${p.tool}.`);
            app.show(next.id);
          })
          .catch((e) => toast(`Couldn't hand over: ${e}`));
      },
    }));
}

const told = new Set<string>();

/** For a tool that doesn't continue by itself: say once when its reset has passed. */
export function noteResets(sessions: Iterable<SessionInfo>, now = Date.now()) {
  for (const s of sessions) {
    const l = s.limit;
    if (!l || l.waits || !l.resets_ms || now < l.resets_ms || s.state.kind === "working" || s.state.kind === "exited") continue;
    const key = `${s.id}:${l.since_ms}`;
    if (told.has(key)) continue;
    told.add(key);
    toast(`${sessionLabel(s)} can carry on: its limit has reset.`);
  }
}
