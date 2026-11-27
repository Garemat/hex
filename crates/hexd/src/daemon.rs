use crate::{
    instructions, repo,
    restore::{self, Saved},
    session::{self, Session, Start},
    spells::{Resume, Spells},
    transcript, vt, workspace,
};
use anyhow::Context;
use futures::{SinkExt, StreamExt};
use hex_protocol::{
    ClientMsg, DaemonMsg, HitSource, PROTOCOL_VERSION, ReadWhat, SearchHit, SessionId, SessionInfo,
    SpawnRequest, TextEntry, transport,
};
use interprocess::local_socket::tokio::Stream;
use parking_lot::Mutex;
use std::{collections::HashMap, sync::Arc, time::Duration};
use tokio::{
    sync::{broadcast, mpsc},
    task::JoinHandle,
};

pub struct Daemon {
    spells: Spells,
    socket_addr: String,
    sessions: Mutex<HashMap<SessionId, Arc<Session>>>,
    workspace: workspace::Store,
    /// Live sessions on disk, for restore after a restart.
    manifest: restore::Manifest,
    /// Session lifecycle events, fanned out to every client.
    events: broadcast::Sender<DaemonMsg>,
}

type Outbox = mpsc::UnboundedSender<DaemonMsg>;

/// How many folders below home to look for git projects.
const PROJECT_SCAN_DEPTH: usize = 3;

/// Run `work` (which may block, e.g. on git) off the runtime and send its
/// reply, or an error tagged with `req`.
/// Longest message `ReadSession` returns whole; longer ones keep their
/// start and end.
const READ_MESSAGE_CHARS: usize = 6000;

/// `limit` messages (or lines) of `session`, oldest first, ending `skip`
/// before the newest; plus how many there are in all.
fn read_session(
    session: &Session,
    what: ReadWhat,
    limit: usize,
    skip: usize,
) -> anyhow::Result<(u32, Vec<TextEntry>)> {
    let entries: Vec<TextEntry> = match what {
        ReadWhat::Conversation => {
            let path = session
                .transcript()
                .context("this session has no conversation to read (only Claude Code sessions do); read its terminal instead")?;
            transcript::messages(&path)
                .into_iter()
                .map(|m| TextEntry {
                    source: match m.role {
                        transcript::Role::You => HitSource::You,
                        transcript::Role::Agent => HitSource::Agent,
                    },
                    text: shorten(&m.text, READ_MESSAGE_CHARS),
                    time_ms: m.time_ms,
                })
                .collect()
        }
        ReadWhat::Terminal => {
            let mut lines = session.text();
            while lines.last().is_some_and(|l| l.trim().is_empty()) {
                lines.pop();
            }
            lines
                .into_iter()
                .map(|text| TextEntry {
                    source: HitSource::Terminal,
                    text,
                    time_ms: None,
                })
                .collect()
        }
    };
    let total = entries.len();
    let end = total.saturating_sub(skip);
    let start = end.saturating_sub(limit.clamp(1, 2000));
    Ok((total as u32, entries[start..end].to_vec()))
}

/// `text` cut to about `max` characters, keeping its start and end.
fn shorten(text: &str, max: usize) -> String {
    let count = text.chars().count();
    if count <= max {
        return text.to_owned();
    }
    let head: String = text.chars().take(max * 2 / 3).collect();
    let tail: String = text.chars().skip(count - max / 3).collect();
    format!("{head}\n[… {} characters left out …]\n{tail}", count - max)
}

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

/// Reply to a message we can't decode. Echo its `req` when it has one, so a
/// client waiting on it fails at once instead of timing out; most often the
/// client is newer than this hexd.
fn unknown_request(frame: &[u8], error: &str) -> DaemonMsg {
    #[derive(serde::Deserialize)]
    struct Probe {
        req: Option<u64>,
        #[serde(rename = "type")]
        kind: Option<String>,
    }
    let probe: Option<Probe> = transport::decode(frame).ok();
    let (req, kind) = probe.map(|p| (p.req, p.kind)).unwrap_or_default();
    let message = match kind {
        Some(kind) if error.contains("unknown variant") => format!(
            "this hexd doesn't know '{kind}': it's older than the app. Restart hexd to update it."
        ),
        _ => format!("bad message: {error}"),
    };
    DaemonMsg::Error { req, message }
}

impl Daemon {
    /// Start the daemon, bringing back the previous hexd's sessions. Must run
    /// inside the tokio runtime.
    pub fn new(spells: Spells, socket_addr: String) -> Arc<Self> {
        let (events, _) = broadcast::channel(256);
        let (manifest, saved) = restore::Manifest::load();
        let daemon = Arc::new(Self {
            spells,
            socket_addr,
            sessions: Mutex::default(),
            workspace: workspace::Store::load(),
            manifest,
            events,
        });
        daemon.restore(&saved);
        daemon.save_manifest();
        tokio::spawn(daemon.clone().keep_manifest());
        tokio::spawn(daemon.clone().track_usage());
        tokio::spawn(daemon.clone().settle_activity());
        daemon
    }

    /// Respawn saved sessions under their old ids.
    fn restore(&self, saved: &[Saved]) {
        for s in saved {
            let Some(spell) = self.spells.get(&s.spell) else {
                tracing::warn!(id = %s.id, spell = %s.spell, "not restoring: spell is gone");
                continue;
            };
            if s.cwd.as_deref().is_some_and(|cwd| !cwd.is_dir()) {
                tracing::info!(id = %s.id, "not restoring: its folder is gone");
                continue;
            }
            let resume = match spell.resume() {
                Resume::None => continue,
                Resume::Rerun => None,
                Resume::Claude => restore::claude_conversation(s),
            };
            let req = SpawnRequest {
                spell: s.spell.clone(),
                cwd: s.cwd.clone(),
                cols: s.cols,
                rows: s.rows,
            };
            let start = Start {
                id: s.id,
                resume: resume.clone(),
            };
            match Session::spawn(spell, req, start, &self.socket_addr, self.events.clone()) {
                Ok(session) => {
                    tracing::info!(id = %s.id, spell = %s.spell, ?resume, "restored session");
                    self.sessions.lock().insert(s.id, session);
                }
                Err(e) => tracing::warn!(id = %s.id, "restore failed: {e:#}"),
            }
        }
    }

    fn save_manifest(&self) {
        let now = session::now_ms();
        let mut live: Vec<(SessionInfo, (u16, u16))> = self
            .sessions
            .lock()
            .values()
            .map(|s| (s.info(), s.size()))
            .filter(|(info, _)| restore::keep(info, now))
            .collect();
        live.sort_by_key(|(info, _)| info.created_ms);
        let saved: Vec<Saved> = live
            .iter()
            .map(|(info, size)| Saved::of(info, *size))
            .collect();
        self.manifest.save(&saved);
    }

    /// Twice a second, settle guessed sessions that went quiet (idle, or
    /// waiting on you).
    async fn settle_activity(self: Arc<Self>) {
        loop {
            tokio::time::sleep(Duration::from_millis(500)).await;
            let sessions: Vec<Arc<Session>> = self.sessions.lock().values().cloned().collect();
            for s in sessions {
                if s.settle() {
                    self.publish(DaemonMsg::SessionUpdated { session: s.info() });
                }
            }
        }
    }

    /// Every couple of seconds, read new usage from Claude sessions'
    /// transcripts and publish what changed.
    async fn track_usage(self: Arc<Self>) {
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let daemon = self.clone();
            let _ = tokio::task::spawn_blocking(move || {
                let sessions: Vec<Arc<Session>> =
                    daemon.sessions.lock().values().cloned().collect();
                for s in sessions {
                    let claude = daemon
                        .spells
                        .get(&s.info().spell)
                        .is_some_and(|spell| spell.resume() == Resume::Claude);
                    if claude && s.refresh_usage() {
                        daemon.publish(DaemonMsg::SessionUpdated { session: s.info() });
                    }
                }
            })
            .await;
        }
    }

    /// Save the manifest shortly after every session event, and every few
    /// seconds so exited sessions age out of it.
    async fn keep_manifest(self: Arc<Self>) {
        let mut events = self.events.subscribe();
        loop {
            let event = tokio::time::timeout(Duration::from_secs(2), events.recv()).await;
            if let Ok(Err(broadcast::error::RecvError::Closed)) = event {
                return;
            }
            if event.is_ok() {
                tokio::time::sleep(Duration::from_millis(250)).await;
            }
            let daemon = self.clone();
            let _ = tokio::task::spawn_blocking(move || daemon.save_manifest()).await;
        }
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
                    let _ = tx.send(unknown_request(&frame, &e.to_string()));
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
                    build: hex_protocol::BUILD.into(),
                });
            }
            ClientMsg::Shutdown => {
                tracing::info!("shutting down on request");
                // Record every session as live so the next hexd restores them.
                self.save_manifest();
                std::process::exit(0);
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
                match Session::spawn(
                    spell,
                    spawn,
                    Start::new(),
                    &self.socket_addr,
                    self.events.clone(),
                ) {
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
            ClientMsg::Search {
                req,
                query,
                limit,
                sources,
                sessions: only,
            } => {
                let sessions: Vec<Arc<Session>> = self
                    .sessions
                    .lock()
                    .iter()
                    .filter(|(id, _)| only.is_empty() || only.contains(id))
                    .map(|(_, s)| s.clone())
                    .collect();
                let wants =
                    move |source: HitSource| sources.is_empty() || sources.contains(&source);
                blocking(tx, req, move || {
                    let limit = limit.clamp(1, 1000) as usize;
                    // Each session's newest matches, a share of the limit each.
                    let per_session = limit.div_ceil(sessions.len().max(1)).max(20);
                    let mut hits = Vec::new();
                    for s in sessions {
                        let session = s.info().id;
                        let conversation = wants(HitSource::You) || wants(HitSource::Agent);
                        if let Some(path) = s.transcript().filter(|_| conversation) {
                            let roles = (wants(HitSource::You), wants(HitSource::Agent));
                            for h in transcript::search(&path, &query, per_session, roles) {
                                hits.push(SearchHit {
                                    session,
                                    source: match h.role {
                                        transcript::Role::You => HitSource::You,
                                        transcript::Role::Agent => HitSource::Agent,
                                    },
                                    lines_ago: 0,
                                    time_ms: h.time_ms,
                                    text: h.text,
                                    at: h.at,
                                });
                            }
                        }
                        let terminal = if wants(HitSource::Terminal) {
                            vt::find(&s.text(), &query, per_session, 200)
                        } else {
                            Vec::new()
                        };
                        for (lines_ago, text, at) in terminal {
                            hits.push(SearchHit {
                                session,
                                source: HitSource::Terminal,
                                lines_ago,
                                time_ms: None,
                                text,
                                at,
                            });
                        }
                    }
                    hits.truncate(limit);
                    Ok(DaemonMsg::SearchResults { req, hits })
                });
            }
            ClientMsg::ReadSession {
                req,
                session,
                what,
                limit,
                skip,
            } => {
                let found = self.sessions.lock().get(&session).cloned();
                blocking(tx, req, move || {
                    let s = found.context("no such session")?;
                    let (total, entries) = read_session(&s, what, limit as usize, skip as usize)?;
                    Ok(DaemonMsg::SessionText {
                        req,
                        total,
                        entries,
                    })
                });
            }
            ClientMsg::GetInstructions { req, cwd } => blocking(tx, req, move || {
                Ok(DaemonMsg::Instructions {
                    req,
                    instructions: instructions::find(&cwd),
                })
            }),
            ClientMsg::CreateInstructions { req, dir } => blocking(tx, req, move || {
                Ok(DaemonMsg::Created {
                    req,
                    path: instructions::create(&dir)?,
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unknown_requests_fail_fast_with_a_hint() {
        #[derive(serde::Serialize)]
        struct Future {
            #[serde(rename = "type")]
            kind: &'static str,
            req: u64,
        }
        let frame = transport::encode(&Future {
            kind: "from_the_future",
            req: 9,
        })
        .unwrap();
        let err = transport::decode::<ClientMsg>(&frame)
            .unwrap_err()
            .to_string();
        match unknown_request(&frame, &err) {
            DaemonMsg::Error { req, message } => {
                assert_eq!(req, Some(9));
                assert!(message.contains("Restart hexd"), "{message}");
            }
            other => panic!("{other:?}"),
        }
    }
}
