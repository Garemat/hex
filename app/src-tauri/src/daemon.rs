//! Connection from the GUI to hexd. Starts the daemon if it isn't running.

use anyhow::Context;
use futures::{SinkExt, StreamExt};
use hex_protocol::{
    AgentState, ClientMsg, DaemonMsg, PROTOCOL_VERSION, SessionId, SessionInfo, SpawnRequest,
    transport,
};
use parking_lot::Mutex;
use std::{
    collections::HashMap,
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tauri::{
    AppHandle, Emitter, Manager,
    ipc::{Channel, InvokeResponseBody},
};
use tokio::sync::{mpsc, oneshot};

/// Event carrying non-output `DaemonMsg`s (as JSON) to the frontend.
pub const DAEMON_EVENT: &str = "hex://daemon";

type Pending = oneshot::Sender<Result<SessionInfo, String>>;

#[derive(Default)]
struct Shared {
    pending: Mutex<HashMap<u64, Pending>>,
    outputs: Mutex<HashMap<SessionId, Channel<InvokeResponseBody>>>,
    sessions: Mutex<HashMap<SessionId, SessionInfo>>,
}

pub struct DaemonClient {
    tx: mpsc::UnboundedSender<ClientMsg>,
    shared: Arc<Shared>,
    next_req: AtomicU64,
}

impl DaemonClient {
    pub async fn connect_or_spawn(app: AppHandle) -> anyhow::Result<Self> {
        let (mut reader, mut writer) = match transport::connect().await {
            Ok(conn) => conn,
            Err(_) => {
                spawn_daemon()?;
                connect_with_retry().await?
            }
        };

        let (tx, mut rx) = mpsc::unbounded_channel::<ClientMsg>();
        tauri::async_runtime::spawn(async move {
            while let Some(msg) = rx.recv().await {
                match transport::encode(&msg) {
                    Ok(bytes) => {
                        if writer.send(bytes).await.is_err() {
                            break;
                        }
                    }
                    Err(e) => eprintln!("hex: encode failed: {e}"),
                }
            }
        });

        let shared = Arc::new(Shared::default());
        let s = shared.clone();
        tauri::async_runtime::spawn(async move {
            while let Some(Ok(frame)) = reader.next().await {
                match transport::decode::<DaemonMsg>(&frame) {
                    Ok(msg) => s.dispatch(&app, msg),
                    Err(e) => eprintln!("hex: bad daemon message: {e}"),
                }
            }
            // TODO: reconnect (and respawn the daemon) instead of giving up.
            let _ = app.emit(DAEMON_EVENT, serde_json::json!({ "type": "disconnected" }));
        });

        let client = Self {
            tx,
            shared,
            next_req: AtomicU64::new(1),
        };
        client
            .send(ClientMsg::Hello {
                client: "hex-gui".into(),
                version: PROTOCOL_VERSION,
            })
            .map_err(anyhow::Error::msg)?;
        Ok(client)
    }

    fn send(&self, msg: ClientMsg) -> Result<(), String> {
        self.tx
            .send(msg)
            .map_err(|_| "daemon disconnected".to_string())
    }

    pub fn refresh(&self) -> Result<(), String> {
        self.send(ClientMsg::ListSpells)?;
        self.send(ClientMsg::ListSessions)
    }

    pub async fn spawn(&self, spawn: SpawnRequest) -> Result<SessionInfo, String> {
        let req = self.next_req.fetch_add(1, Ordering::Relaxed);
        let (done, wait) = oneshot::channel();
        self.shared.pending.lock().insert(req, done);
        self.send(ClientMsg::Spawn { req, spawn })?;
        match tokio::time::timeout(Duration::from_secs(10), wait).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err("daemon disconnected".into()),
            Err(_) => {
                self.shared.pending.lock().remove(&req);
                Err("timed out waiting for the daemon".into())
            }
        }
    }

    pub fn attach(
        &self,
        session: SessionId,
        channel: Channel<InvokeResponseBody>,
    ) -> Result<(), String> {
        self.shared.outputs.lock().insert(session, channel);
        self.send(ClientMsg::Attach { session })
    }

    pub fn detach(&self, session: SessionId) -> Result<(), String> {
        self.shared.outputs.lock().remove(&session);
        self.send(ClientMsg::Detach { session })
    }

    pub fn input(&self, session: SessionId, data: Vec<u8>) -> Result<(), String> {
        self.send(ClientMsg::Input { session, data })
    }

    pub fn resize(&self, session: SessionId, cols: u16, rows: u16) -> Result<(), String> {
        self.send(ClientMsg::Resize {
            session,
            cols,
            rows,
        })
    }

    pub fn kill(&self, session: SessionId) -> Result<(), String> {
        self.send(ClientMsg::Kill { session })
    }
}

impl Shared {
    fn dispatch(&self, app: &AppHandle, msg: DaemonMsg) {
        match msg {
            DaemonMsg::Output { session, data } => {
                if let Some(channel) = self.outputs.lock().get(&session) {
                    let _ = channel.send(InvokeResponseBody::Raw(data));
                }
            }
            DaemonMsg::Spawned { req, session } => {
                if let Some(done) = self.pending.lock().remove(&req) {
                    let _ = done.send(Ok(session));
                }
            }
            DaemonMsg::Error {
                req: Some(req),
                message,
            } => {
                if let Some(done) = self.pending.lock().remove(&req) {
                    let _ = done.send(Err(message));
                }
            }
            other => {
                {
                    let mut sessions = self.sessions.lock();
                    match &other {
                        DaemonMsg::Sessions { sessions: list } => {
                            *sessions = list.iter().map(|s| (s.id, s.clone())).collect();
                        }
                        DaemonMsg::SessionUpdated { session } => {
                            sessions.insert(session.id, session.clone());
                        }
                        DaemonMsg::SessionRemoved { session } => {
                            sessions.remove(session);
                            self.outputs.lock().remove(session);
                        }
                        _ => {}
                    }
                }
                self.update_badge(app);
                let _ = app.emit(DAEMON_EVENT, &other);
            }
        }
    }

    /// Dock / taskbar badge = number of sessions waiting on the user.
    fn update_badge(&self, app: &AppHandle) {
        let waiting = self
            .sessions
            .lock()
            .values()
            .filter(|s| matches!(s.state, AgentState::NeedsAttention { .. }))
            .count();
        let Some(window) = app.get_webview_window("main") else {
            return;
        };
        // TODO(windows): no badge count API; use set_overlay_icon instead.
        #[cfg(not(windows))]
        let _ = window.set_badge_count((waiting > 0).then_some(waiting as i64));
        #[cfg(windows)]
        let _ = (window, waiting);
    }
}

async fn connect_with_retry() -> anyhow::Result<(transport::Reader, transport::Writer)> {
    let mut last = None;
    for _ in 0..50 {
        match transport::connect().await {
            Ok(conn) => return Ok(conn),
            Err(e) => last = Some(e),
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Err(last.expect("at least one attempt")).context("hexd did not come up")
}

/// Start hexd detached from this process so it outlives the GUI.
fn spawn_daemon() -> anyhow::Result<()> {
    let exe = if cfg!(windows) { "hexd.exe" } else { "hexd" };
    let path = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|dir| dir.join(exe)))
        .filter(|p| p.exists())
        .unwrap_or_else(|| exe.into());

    let log = dirs::data_local_dir()
        .map(|d| d.join("hex"))
        .and_then(|dir| {
            std::fs::create_dir_all(&dir)
                .ok()
                .map(|_| dir.join("hexd.log"))
        })
        .and_then(|p| {
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(p)
                .ok()
        });

    let mut cmd = Command::new(&path);
    cmd.stdin(Stdio::null()).stdout(Stdio::null());
    match log {
        Some(file) => cmd.stderr(file),
        None => cmd.stderr(Stdio::null()),
    };
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }
    cmd.spawn()
        .with_context(|| format!("starting {}", path.display()))?;
    Ok(())
}
