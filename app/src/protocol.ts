// Mirrors crates/hex-protocol (JSON shape of DaemonMsg as emitted by the GUI backend).

export type AgentState =
  | { kind: "starting" }
  | { kind: "untracked" }
  | { kind: "working" }
  | { kind: "needs_attention"; reason: string | null }
  | { kind: "idle" }
  | { kind: "exited"; code: number | null };

export interface SessionInfo {
  id: string;
  spell: string;
  title: string;
  cwd: string | null;
  state: AgentState;
  state_since_ms: number;
  last_activity_ms: number | null;
  agent_session_id: string | null;
  created_ms: number;
}

export interface SpellInfo {
  name: string;
  description: string | null;
}

export type DaemonEvent =
  | { type: "welcome"; version: number; daemon_pid: number }
  | { type: "sessions"; sessions: SessionInfo[] }
  | { type: "spells"; spells: SpellInfo[] }
  | { type: "session_updated"; session: SessionInfo }
  | { type: "session_removed"; session: string }
  | { type: "error"; req: number | null; message: string }
  | { type: "connected" }
  | { type: "disconnected" };

export const DAEMON_EVENT = "hex://daemon";
