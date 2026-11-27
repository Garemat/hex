//! End-to-end: run the real hexd binary on a private socket and drive it.

#![cfg(unix)]

use futures::{SinkExt, StreamExt};
use hex_protocol::{
    AgentState, ClientMsg, DaemonMsg, Layout, SessionId, SpawnRequest, Tab, Workspace, transport,
};
use std::{process::Stdio, time::Duration};
use tokio::time::timeout;

/// A deterministic test spell: read one line, echo it back, then `cat` until EOF.
const SPELLS: &str = r#"
[spells.echo]
cmd = "/bin/sh"
args = ["-c", "read line; echo got-$line; exec cat"]

# Speaks OSC 7501 like Claude Code: probe, wait for the 10-byte answer, report.
[spells.osc]
cmd = "/bin/sh"
args = ["-c", "stty raw -echo; printf '\\033]7501;?\\007'; head -c 10 >/dev/null; printf '\\033]7501;state=blocked:app=t:kind=permission:msg=QmFzaA==\\033\\\\'; exec cat"]
"#;

struct Daemon {
    child: std::process::Child,
    addr: String,
    dir: Option<tempfile::TempDir>,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Daemon {
    /// Stop hexd and start a fresh one on the same config and state.
    async fn restart(mut self) -> Daemon {
        let _ = self.child.kill();
        let _ = self.child.wait();
        start_in(self.dir.take().unwrap()).await
    }
}

async fn start() -> Daemon {
    start_in(tempfile::tempdir().unwrap()).await
}

async fn start_in(dir: tempfile::TempDir) -> Daemon {
    std::fs::create_dir_all(dir.path().join("hex")).unwrap();
    std::fs::write(dir.path().join("hex/spells.toml"), SPELLS).unwrap();
    let addr = dir.path().join("hexd.sock").to_string_lossy().into_owned();

    #[allow(clippy::zombie_processes)] // reaped in Drop
    let child = std::process::Command::new(env!("CARGO_BIN_EXE_hexd"))
        .env("HEX_SOCKET", &addr)
        .env("XDG_CONFIG_HOME", dir.path())
        .env("HEX_STATE_DIR", dir.path().join("state"))
        .env("HEX_LOGIN_ENV", "0")
        .stdout(Stdio::null())
        .stderr(if std::env::var_os("HEXD_TEST_LOG").is_some() {
            Stdio::inherit()
        } else {
            Stdio::null()
        })
        .spawn()
        .unwrap();
    for _ in 0..100 {
        if transport::connect_to(&addr).await.is_ok() {
            return Daemon {
                child,
                addr,
                dir: Some(dir),
            };
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("hexd did not start");
}

async fn send(w: &mut transport::Writer, msg: ClientMsg) {
    w.send(transport::encode(&msg).unwrap()).await.unwrap();
}

/// Read messages until `pred` matches one, or fail after 5s.
async fn expect<T>(r: &mut transport::Reader, mut pred: impl FnMut(DaemonMsg) -> Option<T>) -> T {
    timeout(Duration::from_secs(5), async {
        loop {
            let frame = r.next().await.expect("daemon closed").unwrap();
            if let Some(t) = pred(transport::decode(&frame).unwrap()) {
                return t;
            }
        }
    })
    .await
    .expect("timed out waiting for daemon message")
}

/// Wait until the accumulated output of `session` contains `needle`.
async fn expect_output(r: &mut transport::Reader, session: SessionId, needle: &str) {
    let mut seen = Vec::new();
    expect(r, |m| match m {
        DaemonMsg::Output { session: s, data } if s == session => {
            seen.extend(data);
            String::from_utf8_lossy(&seen)
                .contains(needle)
                .then_some(())
        }
        _ => None,
    })
    .await
}

#[tokio::test]
async fn spawn_io_hooks_and_reattach() {
    let d = start().await;
    let (mut r, mut w) = transport::connect_to(&d.addr).await.unwrap();

    send(
        &mut w,
        ClientMsg::Spawn {
            req: 7,
            spawn: SpawnRequest {
                spell: "echo".into(),
                cwd: None,
                cols: 80,
                rows: 24,
            },
        },
    )
    .await;
    let info = expect(&mut r, |m| match m {
        DaemonMsg::Spawned { req: 7, session } => Some(session),
        DaemonMsg::Error { message, .. } => panic!("{message}"),
        _ => None,
    })
    .await;
    assert_eq!(info.state, AgentState::Untracked);
    let id = info.id;

    // Input reaches the process and its output streams back.
    send(&mut w, ClientMsg::Attach { session: id }).await;
    send(
        &mut w,
        ClientMsg::Input {
            session: id,
            data: b"hex42\n".to_vec(),
        },
    )
    .await;
    expect_output(&mut r, id, "got-hex42").await;

    // A hook payload updates state and is broadcast.
    let payload =
        r#"{"hook_event_name":"PermissionRequest","tool_name":"Bash","session_id":"abc"}"#;
    send(
        &mut w,
        ClientMsg::Hook {
            session: id,
            payload: payload.into(),
        },
    )
    .await;
    let updated = expect(&mut r, |m| match m {
        DaemonMsg::SessionUpdated { session } if session.id == id => Some(session),
        _ => None,
    })
    .await;
    assert!(matches!(updated.state, AgentState::NeedsAttention { .. }));
    assert_eq!(updated.agent_session_id.as_deref(), Some("abc"));

    // A new client (e.g. a restarted GUI) sees the session and gets scrollback.
    drop((r, w));
    let (mut r, mut w) = transport::connect_to(&d.addr).await.unwrap();
    send(&mut w, ClientMsg::ListSessions).await;
    let sessions = expect(&mut r, |m| match m {
        DaemonMsg::Sessions { sessions } => Some(sessions),
        _ => None,
    })
    .await;
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].id, id);
    send(&mut w, ClientMsg::Attach { session: id }).await;
    expect_output(&mut r, id, "got-hex42").await;

    // EOF ends `cat`; the session reports exit, then Kill removes it.
    send(
        &mut w,
        ClientMsg::Input {
            session: id,
            data: vec![4],
        },
    )
    .await;
    expect(&mut r, |m| match m {
        DaemonMsg::SessionUpdated { session } => {
            matches!(session.state, AgentState::Exited { code: Some(0) }).then_some(())
        }
        _ => None,
    })
    .await;
    send(&mut w, ClientMsg::Kill { session: id }).await;
    expect(&mut r, |m| {
        matches!(m, DaemonMsg::SessionRemoved { .. }).then_some(())
    })
    .await;
}

#[tokio::test]
async fn workspace_is_shared_and_persisted() {
    let d = start().await;
    let (mut r1, mut w1) = transport::connect_to(&d.addr).await.unwrap();
    let (mut r2, mut w2) = transport::connect_to(&d.addr).await.unwrap();

    send(&mut w1, ClientMsg::GetWorkspace).await;
    let empty = expect(&mut r1, |m| match m {
        DaemonMsg::Workspace {
            workspace,
            origin: None,
        } => Some(workspace),
        _ => None,
    })
    .await;
    assert_eq!(empty, Workspace::default());

    // Make sure client 2 is subscribed before the change goes out.
    send(&mut w2, ClientMsg::ListSpells).await;
    expect(&mut r2, |m| {
        matches!(m, DaemonMsg::Spells { .. }).then_some(())
    })
    .await;

    let ws = Workspace {
        tabs: vec![Tab {
            id: "t1".into(),
            name: "hex + side projects".into(),
            layout: Some(Layout::Pane {
                id: "p1".into(),
                session: None,
            }),
            focused: Some("p1".into()),
        }],
        active: 0,
    };
    send(
        &mut w1,
        ClientMsg::SetWorkspace {
            workspace: ws.clone(),
            origin: "gui-1".into(),
        },
    )
    .await;
    let (seen, origin) = expect(&mut r2, |m| match m {
        DaemonMsg::Workspace { workspace, origin } => Some((workspace, origin)),
        _ => None,
    })
    .await;
    assert_eq!(seen, ws);
    assert_eq!(origin.as_deref(), Some("gui-1"));

    drop((r1, w1, r2, w2));
    let d = d.restart().await;
    let (mut r, mut w) = transport::connect_to(&d.addr).await.unwrap();
    send(&mut w, ClientMsg::GetWorkspace).await;
    let back = expect(&mut r, |m| match m {
        DaemonMsg::Workspace { workspace, .. } => Some(workspace),
        _ => None,
    })
    .await;
    assert_eq!(back, ws);
}

#[tokio::test]
async fn program_status_osc_drives_state() {
    let d = start().await;
    let (mut r, mut w) = transport::connect_to(&d.addr).await.unwrap();
    send(
        &mut w,
        ClientMsg::Spawn {
            req: 1,
            spawn: SpawnRequest {
                spell: "osc".into(),
                cwd: None,
                cols: 80,
                rows: 24,
            },
        },
    )
    .await;
    let id = expect(&mut r, |m| match m {
        DaemonMsg::Spawned { req: 1, session } => Some(session.id),
        DaemonMsg::Error { message, .. } => panic!("{message}"),
        _ => None,
    })
    .await;
    // Only reached if hexd answered the probe (head -c 10 waits for it).
    let state = expect(&mut r, |m| match m {
        DaemonMsg::SessionUpdated { session } if session.id == id => {
            matches!(session.state, AgentState::NeedsAttention { .. }).then_some(session.state)
        }
        _ => None,
    })
    .await;
    assert_eq!(
        state,
        AgentState::NeedsAttention {
            reason: Some("Bash".into())
        }
    );
}
