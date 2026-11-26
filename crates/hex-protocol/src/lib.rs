//! Wire protocol between `hexd` and its clients (the GUI and `hex-hook`).
//!
//! Messages are MessagePack (named fields, so adding fields stays compatible)
//! inside length-delimited frames over a local socket: a unix domain socket on
//! macOS/Linux, a named pipe on Windows. See [`transport`].

use serde::{Deserialize, Serialize};
use std::{fmt, path::PathBuf, str::FromStr};
use uuid::Uuid;

pub mod transport;

/// Bumped on breaking protocol changes.
pub const PROTOCOL_VERSION: u32 = 1;

/// Env var set in every session pointing at that session's id.
pub const ENV_SESSION_ID: &str = "HEX_SESSION_ID";
/// Env var with the daemon socket address (also overrides the default).
pub const ENV_SOCKET: &str = "HEX_SOCKET";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct SessionId(pub Uuid);

impl SessionId {
    pub fn new() -> Self {
        Self(Uuid::new_v4())
    }
}

impl Default for SessionId {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for SessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl FromStr for SessionId {
    type Err = uuid::Error;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Uuid::parse_str(s).map(Self)
    }
}

/// What the agent in a session is doing, as far as hex can tell.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AgentState {
    /// Spawned, no state signal received yet.
    Starting,
    /// The spell has no state adapter (e.g. a plain shell).
    Untracked,
    /// The agent is thinking or running tools.
    Working,
    /// The agent is blocked on the user (permission prompt, question, error).
    NeedsAttention { reason: Option<String> },
    /// The agent finished its turn and is waiting for a prompt.
    Idle,
    /// The process exited.
    Exited { code: Option<i32> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionInfo {
    pub id: SessionId,
    pub spell: String,
    pub title: String,
    pub cwd: Option<PathBuf>,
    pub state: AgentState,
    /// Unix ms when `state` last changed (drives "waiting for 4m" displays).
    pub state_since_ms: u64,
    /// Unix ms of the last known model API activity (drives the cache countdown).
    pub last_activity_ms: Option<u64>,
    /// The agent's own session id (e.g. Claude Code's), used for resume.
    pub agent_session_id: Option<String>,
    pub created_ms: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpellInfo {
    pub name: String,
    pub description: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpawnRequest {
    pub spell: String,
    pub cwd: Option<PathBuf>,
    pub cols: u16,
    pub rows: u16,
}

/// Client → daemon.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientMsg {
    Hello {
        client: String,
        version: u32,
    },
    ListSessions,
    ListSpells,
    Spawn {
        req: u64,
        spawn: SpawnRequest,
    },
    /// Start streaming a session's output (scrollback replay first).
    Attach {
        session: SessionId,
    },
    Detach {
        session: SessionId,
    },
    Input {
        session: SessionId,
        #[serde(with = "serde_bytes")]
        data: Vec<u8>,
    },
    Resize {
        session: SessionId,
        cols: u16,
        rows: u16,
    },
    /// Kill a running session, or remove an exited one.
    Kill {
        session: SessionId,
    },
    /// A raw hook payload (JSON) from an agent running in `session`.
    Hook {
        session: SessionId,
        payload: String,
    },
}

/// Daemon → client.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DaemonMsg {
    Welcome {
        version: u32,
        daemon_pid: u32,
    },
    Sessions {
        sessions: Vec<SessionInfo>,
    },
    Spells {
        spells: Vec<SpellInfo>,
    },
    Spawned {
        req: u64,
        session: SessionInfo,
    },
    SessionUpdated {
        session: SessionInfo,
    },
    SessionRemoved {
        session: SessionId,
    },
    Output {
        session: SessionId,
        #[serde(with = "serde_bytes")]
        data: Vec<u8>,
    },
    Error {
        req: Option<u64>,
        message: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use transport::{decode, encode};

    fn info() -> SessionInfo {
        SessionInfo {
            id: SessionId::new(),
            spell: "claude".into(),
            title: "claude".into(),
            cwd: Some("/tmp".into()),
            state: AgentState::NeedsAttention {
                reason: Some("permission: Bash".into()),
            },
            state_since_ms: 1,
            last_activity_ms: Some(2),
            agent_session_id: None,
            created_ms: 0,
        }
    }

    #[test]
    fn round_trips_msgpack() {
        let msgs = vec![
            DaemonMsg::SessionUpdated { session: info() },
            DaemonMsg::Output {
                session: SessionId::new(),
                data: vec![0, 1, 2, 255],
            },
            DaemonMsg::Error {
                req: None,
                message: "x".into(),
            },
        ];
        for msg in msgs {
            let back: DaemonMsg = decode(&encode(&msg).unwrap()).unwrap();
            assert_eq!(back, msg);
        }
        let input = ClientMsg::Input {
            session: SessionId::new(),
            data: b"ls\r".to_vec(),
        };
        let back: ClientMsg = decode(&encode(&input).unwrap()).unwrap();
        assert_eq!(back, input);
    }

    #[test]
    fn json_shape_is_tagged() {
        // The GUI forwards these to TypeScript as JSON; keep the shape stable.
        let v = serde_json::to_value(DaemonMsg::SessionUpdated { session: info() }).unwrap();
        assert_eq!(v["type"], "session_updated");
        assert_eq!(v["session"]["state"]["kind"], "needs_attention");
    }
}
