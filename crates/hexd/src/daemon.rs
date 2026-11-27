use crate::{repo, session::Session, spells::Spells, workspace};
use futures::{SinkExt, StreamExt};
use hex_protocol::{ClientMsg, DaemonMsg, PROTOCOL_VERSION, SessionId, SessionInfo, transport};
use interprocess::local_socket::tokio::Stream;
use parking_lot::Mutex;
use std::{collections::HashMap, sync::Arc};
use tokio::{
    sync::{broadcast, mpsc},
    task::JoinHandle,
};

pub struct Daemon {
    spells: Spells,
    socket_addr: String,
    sessions: Mutex<HashMap<SessionId, Arc<Session>>>,
    workspace: workspace::Store,
    /// Session lifecycle events, fanned out to every client.
    events: broadcast::Sender<DaemonMsg>,
}

type Outbox = mpsc::UnboundedSender<DaemonMsg>;

/// How many folders below home to look for git projects.
const PROJECT_SCAN_DEPTH: usize = 3;

/// Run `work` (which may block, e.g. on git) off the runtime and send its
/// reply, or an error tagged with `req`.
fn blocking(
    tx: &Outbox,
    req: u64,
    work: impl FnOnce() -> anyhow::Result<DaemonMsg> + Send + 'static,
) {
    let tx = tx.clone();
    tokio::task::spawn_blocking(move || {
        let msg = work().unwrap_or_else(|e| DaemonMsg::Error {
            req: Some(req),
            message: format!("{e:#}"),
        });
        let _ = tx.send(msg);
    });
}

impl Daemon {
    pub fn new(spells: Spells, socket_addr: String) -> Arc<Self> {
        let (events, _) = broadcast::channel(256);
        Arc::new(Self {
            spells,
            socket_addr,
            sessions: Mutex::default(),
            workspace: workspace::Store::load(),
            events,
        })
    }

    fn publish(&self, msg: DaemonMsg) {
        let _ = self.events.send(msg);
    }

    fn session(&self, id: &SessionId) -> Option<Arc<Session>> {
        self.sessions.lock().get(id).cloned()
    }

    fn list(&self) -> Vec<SessionInfo> {
        let mut list: Vec<_> = self.sessions.lock().values().map(|s| s.info()).collect();
        list.sort_by_key(|s| s.created_ms);
        list
    }

    /// Serve one client connection until it disconnects.
    pub async fn serve(self: Arc<Self>, stream: Stream) -> anyhow::Result<()> {
        let (mut reader, mut writer) = transport::split(stream);
        let (tx, mut rx) = mpsc::unbounded_channel::<DaemonMsg>();

        let write_task = tokio::spawn(async move {
            while let Some(msg) = rx.recv().await {
                match transport::encode(&msg) {
                    Ok(bytes) => {
                        if writer.send(bytes).await.is_err() {
                            break;
                        }
                    }
                    Err(e) => tracing::warn!("encode failed: {e}"),
                }
            }
        });

        let mut events = self.events.subscribe();
        let events_tx = tx.clone();
        let events_task = tokio::spawn(async move {
            loop {
                match events.recv().await {
                    Ok(msg) => {
                        if events_tx.send(msg).is_err() {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(n)) => {
                        tracing::warn!("client lagged {n} events");
                    }
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
        });

        let mut attachments: HashMap<SessionId, JoinHandle<()>> = HashMap::new();
        while let Some(frame) = reader.next().await {
            let frame = frame?;
            match transport::decode::<ClientMsg>(&frame) {
                Ok(msg) => self.handle(msg, &tx, &mut attachments),
                Err(e) => {
                    let _ = tx.send(DaemonMsg::Error {
                        req: None,
                        message: format!("bad message: {e}"),
                    });
                }
            }
        }

        for (_, task) in attachments {
            task.abort();
        }
        events_task.abort();
        drop(tx);
        let _ = write_task.await;
        Ok(())
    }

    fn handle(
        self: &Arc<Self>,
        msg: ClientMsg,
        tx: &Outbox,
        attachments: &mut HashMap<SessionId, JoinHandle<()>>,
    ) {
        let reply = |msg| {
            let _ = tx.send(msg);
        };
        let missing = |session: SessionId| DaemonMsg::Error {
            req: None,
            message: format!("no such session {session}"),
        };

        match msg {
            ClientMsg::Hello { client, version } => {
                tracing::debug!(%client, version, "hello");
                reply(DaemonMsg::Welcome {
                    version: PROTOCOL_VERSION,
                    daemon_pid: std::process::id(),
                });
            }
            ClientMsg::ListSessions => reply(DaemonMsg::Sessions {
                sessions: self.list(),
            }),
            ClientMsg::ListSpells => reply(DaemonMsg::Spells {
                spells: self.spells.infos(),
            }),
            ClientMsg::Spawn { req, spawn } => {
                let Some(spell) = self.spells.get(&spawn.spell) else {
                    reply(DaemonMsg::Error {
                        req: Some(req),
                        message: format!("unknown spell '{}'", spawn.spell),
                    });
                    return;
                };
                match Session::spawn(spell, spawn, &self.socket_addr, self.events.clone()) {
                    Ok(session) => {
                        let info = session.info();
                        tracing::info!(id = %info.id, spell = %info.spell, "spawned session");
                        self.sessions.lock().insert(info.id, session);
                        reply(DaemonMsg::Spawned {
                            req,
                            session: info.clone(),
                        });
                        self.publish(DaemonMsg::SessionUpdated { session: info });
                    }
                    Err(e) => reply(DaemonMsg::Error {
                        req: Some(req),
                        message: format!("spawn failed: {e:#}"),
                    }),
                }
            }
            ClientMsg::Attach { session: id } => {
                let Some(session) = self.session(&id) else {
                    return reply(missing(id));
                };
                let (snapshot, mut output) = session.subscribe();
                if !snapshot.is_empty() {
                    reply(DaemonMsg::Output {
                        session: id,
                        data: snapshot,
                    });
                }
                let tx = tx.clone();
                let task = tokio::spawn(async move {
                    loop {
                        match output.recv().await {
                            Ok(chunk) => {
                                let msg = DaemonMsg::Output {
                                    session: id,
                                    data: chunk.to_vec(),
                                };
                                if tx.send(msg).is_err() {
                                    break;
                                }
                            }
                            // TODO: resync from the daemon-side terminal model instead of dropping.
                            Err(broadcast::error::RecvError::Lagged(n)) => {
                                tracing::warn!(%id, "attachment lagged {n} chunks");
                            }
                            Err(broadcast::error::RecvError::Closed) => break,
                        }
                    }
                });
                if let Some(old) = attachments.insert(id, task) {
                    old.abort();
                }
            }
            ClientMsg::Detach { session } => {
                if let Some(task) = attachments.remove(&session) {
                    task.abort();
                }
            }
            ClientMsg::Input { session: id, data } => match self.session(&id) {
                Some(s) => {
                    if let Err(e) = s.write(&data) {
                        tracing::debug!(%id, "write failed: {e}");
                    }
                }
                None => reply(missing(id)),
            },
            ClientMsg::Resize {
                session: id,
                cols,
                rows,
            } => match self.session(&id) {
                Some(s) => {
                    if let Err(e) = s.resize(cols, rows) {
                        tracing::debug!(%id, "resize failed: {e:#}");
                    }
                }
                None => reply(missing(id)),
            },
            ClientMsg::Kill { session: id } => {
                let Some(s) = self.session(&id) else {
                    return reply(missing(id));
                };
                if s.is_exited() {
                    self.sessions.lock().remove(&id);
                    self.publish(DaemonMsg::SessionRemoved { session: id });
                } else if let Err(e) = s.kill() {
                    tracing::warn!(%id, "kill failed: {e}");
                }
            }
            ClientMsg::Hook {
                session: id,
                payload,
            } => {
                let Some(s) = self.session(&id) else { return };
                let outcome = s.apply_hook(&payload);
                if outcome.recheck_repo {
                    // Runs git, so keep it off the runtime; publish once either way.
                    let events = self.events.clone();
                    tokio::task::spawn_blocking(move || {
                        if s.refresh_repo() || outcome.changed {
                            let _ = events.send(DaemonMsg::SessionUpdated { session: s.info() });
                        }
                    });
                } else if outcome.changed {
                    self.publish(DaemonMsg::SessionUpdated { session: s.info() });
                }
            }
            ClientMsg::ListProjects { req, extra } => blocking(tx, req, move || {
                let home = dirs::home_dir().unwrap_or_default();
                Ok(DaemonMsg::Projects {
                    req,
                    projects: repo::find_projects(&home, PROJECT_SCAN_DEPTH, &extra),
                })
            }),
            ClientMsg::GetRepo { req, path } => blocking(tx, req, move || {
                Ok(DaemonMsg::Repo {
                    req,
                    repo: repo::details(&path)?,
                })
            }),
            ClientMsg::CreateWorktree {
                req,
                repo,
                branch,
                new_branch,
            } => blocking(tx, req, move || {
                let path = repo::create_worktree(&repo, &branch, new_branch)?;
                tracing::info!(path = %path.display(), %branch, "worktree ready");
                Ok(DaemonMsg::WorktreeReady { req, path })
            }),
            ClientMsg::GetWorkspace => reply(DaemonMsg::Workspace {
                workspace: self.workspace.get(),
                origin: None,
            }),
            ClientMsg::SetWorkspace { workspace, origin } => {
                self.workspace.set(workspace.clone());
                self.publish(DaemonMsg::Workspace {
                    workspace,
                    origin: Some(origin),
                });
            }
        }
    }
}
