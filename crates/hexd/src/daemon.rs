use crate::{
    approvals, docs, instructions, plans, repo,
    restore::{self, Saved},
    session::{self, Session, Start},
    spells::{Resume, Spells},
    teams, tools, works, workspace,
};
use anyhow::Context;
use futures::{SinkExt, StreamExt};
use hex_protocol::{
    ClientMsg, DaemonMsg, PROTOCOL_VERSION, SessionId, SessionInfo, SpawnRequest, transport,
};
use interprocess::local_socket::tokio::Stream;
use parking_lot::Mutex;
use std::{collections::HashMap, path::Path, sync::Arc, time::Duration};
use tokio::{
    sync::{broadcast, watch},
    task::JoinHandle,
};

pub struct Daemon {
    spells: parking_lot::RwLock<Arc<Spells>>,
    /// Pieces of work (plan, review, build) and their stages.
    pub(crate) works: works::Works,
    /// Agents and teams; reloaded when Settings changes an agent.
    pub(crate) teams: parking_lot::RwLock<teams::Teams>,
    pub(crate) socket_addr: String,
    /// Actions waiting for the user to allow them.
    pub(crate) approvals: approvals::Approvals,
    /// Connected GUI windows (they show approval cards).
    windows: std::sync::atomic::AtomicUsize,
    /// The assistant's Claude Code conversation, if one is running.
    /// hex's assistant on an agent tool.
    assistant: crate::assistant::Assistant,
    pub(crate) sessions: Mutex<HashMap<SessionId, Arc<Session>>>,
    pub(crate) workspace: workspace::Store,
    /// Folders a handover is under way in (one at a time each).
    pub(crate) handing_over: Mutex<std::collections::HashSet<std::path::PathBuf>>,
    /// Handovers already offered: (session, which stop or episode).
    pub(crate) offered: Mutex<std::collections::HashSet<(SessionId, String)>>,
    /// Live sessions on disk, for restore after a restart.
    manifest: restore::Manifest,
    /// Session lifecycle events, fanned out to every client.
    pub(crate) events: broadcast::Sender<DaemonMsg>,
    /// Each tool's plan limits, and a nudge to read them now.
    pub(crate) limits: crate::limits::Store,
    /// Picks tools for new work by the order and plan limits.
    pub(crate) router: crate::routing::Router,
    read_limits: tokio::sync::Notify,
    /// When the assistant last asked each tool (ms), so its limits are
    /// read while it's in use.
    assistant_used: Mutex<HashMap<&'static str, u64>>,
    /// sbx network approvals shown as cards (docs/SANDBOX.md).
    net_asked: Mutex<std::collections::HashSet<String>>,
    /// Saved sessions that couldn't be brought back yet (its folder isn't
    /// mounted, sbx isn't up, a spell was renamed). Kept in the manifest and
    /// their sandboxes left alone, and tried again now and then.
    unrestored: Mutex<Vec<Saved>>,
    last_retry: Mutex<Option<std::time::Instant>>,
}

use crate::outbox::{self, Outbox};

/// A terminal snapshot is sent in pieces this big, so one frame never nears
/// `transport::MAX_FRAME` (a long, colourful session's snapshot can be tens
/// of megabytes). The terminal takes the pieces as consecutive writes.
const SNAPSHOT_CHUNK: usize = 1024 * 1024;

/// Writes what is queued for a client to its socket, until the queue closes
/// or the socket fails. A message that doesn't fit in one frame is logged and
/// dropped on its own: the codec refuses it before writing anything, so the
/// stream is still good for the next one.
async fn write_loop<W>(mut rx: outbox::Writer, writer: &mut W)
where
    W: futures::Sink<bytes::Bytes, Error = std::io::Error> + Unpin,
{
    while let Some(msg) = rx.recv().await {
        match transport::encode(&msg) {
            Ok(bytes) => match writer.send(bytes).await {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::InvalidInput => {
                    tracing::warn!("dropped a message too big to send: {e}");
                }
                Err(_) => break,
            },
            Err(e) => tracing::warn!("encode failed: {e}"),
        }
    }
}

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
    /// End `ids` (killing any still running) and forget them: every client
    /// is told they're gone, and the manifest no longer restores them.
    pub(crate) fn end_sessions(&self, ids: &[SessionId]) {
        let gone: Vec<_> = {
            let mut map = self.sessions.lock();
            ids.iter().filter_map(|id| map.remove(id)).collect()
        };
        for s in &gone {
            s.end_quietly();
            self.publish(DaemonMsg::SessionRemoved {
                session: s.info().id,
            });
        }
        if !gone.is_empty() {
            self.save_manifest();
        }
    }

    /// The spells as loaded now (Settings can change them).
    pub(crate) fn spells(&self) -> Arc<Spells> {
        self.spells.read().clone()
    }

    /// Start the daemon, bringing back the previous hexd's sessions. Must run
    /// inside the tokio runtime.
    pub fn new(spells: Spells, socket_addr: String) -> Arc<Self> {
        let (events, _) = broadcast::channel(256);
        let (manifest, saved) = restore::Manifest::load();
        let daemon = Arc::new(Self {
            spells: parking_lot::RwLock::new(Arc::new(spells)),
            works: works::Works::load(),
            teams: parking_lot::RwLock::new(teams::Teams::load()),
            assistant: crate::assistant::Assistant::new(socket_addr.clone()),
            approvals: approvals::Approvals::default(),
            windows: Default::default(),
            socket_addr,
            sessions: Mutex::default(),
            workspace: workspace::Store::load(),
            handing_over: Mutex::default(),
            offered: Mutex::default(),
            manifest,
            events,
            limits: Default::default(),
            router: Default::default(),
            read_limits: tokio::sync::Notify::new(),
            assistant_used: Mutex::default(),
            net_asked: Mutex::default(),
            unrestored: Mutex::default(),
            last_retry: Mutex::default(),
        });
        let failed = daemon.restore(&saved);
        *daemon.unrestored.lock() = failed;
        daemon.save_manifest();
        // Sandboxes left by sessions that are gone (runs sbx: a thread). One
        // that failed to restore isn't gone, so its sandbox stays.
        let mut live: Vec<SessionId> = daemon.sessions.lock().keys().copied().collect();
        live.extend(daemon.unrestored.lock().iter().map(|s| s.id));
        std::thread::spawn(move || crate::sandbox::reconcile(&live));
        tokio::spawn(daemon.clone().keep_manifest());
        tokio::spawn(daemon.clone().track_usage());
        tokio::spawn(daemon.clone().ask_network());
        tokio::spawn(daemon.clone().sync_clouds());
        tokio::spawn(daemon.clone().keep_limits());
        tokio::spawn(daemon.clone().settle_activity());
        daemon.retag_works();
        tokio::spawn(daemon.clone().follow_works());
        if std::env::var("HEX_GIT_EVENTS").as_deref() != Ok("0") {
            tokio::spawn(daemon.clone().follow_git_events());
        }
        daemon
    }

    /// Before a session in a local sandbox: if its project's kit, or the
    /// org's kit beneath it, isn't one hex has been told to use, as it is
    /// now, check it and ask (docs/KITS.md).
    async fn approve_kit(self: &Arc<Self>, cwd: Option<std::path::PathBuf>) -> Result<(), String> {
        let Some(cwd) = cwd else { return Ok(()) };
        let found = tokio::task::spawn_blocking(move || -> Result<_, String> {
            let root = crate::sandbox::project_root(&cwd);
            let check = crate::workspace::state_dir()
                .unwrap_or_else(std::env::temp_dir)
                .join("kit-check")
                .join(SessionId::new().to_string());
            let kit = crate::kit::stage(&root, &check.join("project"));
            let kit = kit
                .map_err(|e| format!("this project's sandbox kit can't be used: {e:#}"))?
                .filter(|k| !crate::kit::is_approved(&root, &k.hash));
            // The developer's own, for this folder.
            let mut own = Vec::new();
            for (i, source) in crate::kit::own_for(&root).iter().enumerate() {
                let k = crate::kit::stage_personal(source, &check.join(i.to_string()))
                    .map_err(|e| format!("your sandbox kit can't be used: {e:#}"))?;
                if !crate::kit::own_approved(source, &k.hash) {
                    own.push(k);
                }
            }
            let _ = std::fs::remove_dir_all(&check);
            // The org's: its signature checked before it's shown.
            let org = match crate::kit::org_for(&root)? {
                Some(o) if !crate::kit::org_approved(&o.reference) => {
                    Some(crate::kit::check_org(&o)?)
                }
                _ => None,
            };
            Ok((root, kit, own, org))
        })
        .await
        .map_err(|e| e.to_string())??;
        let (root, kit, own, org) = found;
        if kit.is_none() && own.is_empty() && org.is_none() {
            return Ok(());
        }
        let mut details = Vec::new();
        if let Some(o) = &org {
            details.extend(o.details());
        }
        for k in &own {
            details.extend(k.details());
        }
        if let Some(k) = &kit {
            details.extend(k.details());
        }
        let (_keep, gone) = tokio::sync::watch::channel(false);
        let labels = hex_protocol::CardLabels {
            allow: "Build and use it".into(),
            reject: "Don't use it".into(),
        };
        let name = root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let title = kit_title(&name, org.is_some(), own.len(), kit.is_some());
        self.approvals
            .ask_labeled(&self.events, "this project", title, details, labels, gone)
            .await
            .map_err(|_| {
                "The sandbox kit wasn't allowed, so the session wasn't started.".to_owned()
            })?;
        if let Some(o) = &org {
            crate::kit::approve_org(&o.reference).map_err(|e| format!("{e:#}"))?;
        }
        for k in &own {
            crate::kit::approve_own(&k.source, &k.hash).map_err(|e| format!("{e:#}"))?;
        }
        if let Some(k) = &kit {
            crate::kit::approve(&root, &k.hash).map_err(|e| format!("{e:#}"))?;
        }
        Ok(())
    }

    /// Respawn saved sessions under their old ids. Returns the ones that
    /// couldn't come back this time, for [`Daemon::retry_unrestored`].
    fn restore(&self, saved: &[Saved]) -> Vec<Saved> {
        let mut failed = Vec::new();
        for s in saved {
            let spells = self.spells();
            let Some(spell) = spells.get(&s.spell) else {
                tracing::warn!(id = %s.id, spell = %s.spell, "not restoring: spell is gone");
                failed.push(s.clone());
                continue;
            };
            if s.cwd.as_deref().is_some_and(|cwd| !cwd.is_dir()) {
                tracing::info!(id = %s.id, "not restoring: its folder is gone");
                failed.push(s.clone());
                continue;
            }
            let resume = match spell.resume() {
                Resume::None => continue,
                Resume::Rerun => None,
                Resume::Native => {
                    let home = s.sandbox.as_deref().and_then(crate::sandbox::home_for);
                    spell
                        .tool()
                        .and_then(|t| t.conversations())
                        .zip(s.resume_dir())
                        .and_then(|(c, dir)| {
                            crate::adapters::resumable(
                                c,
                                home.as_deref(),
                                dir,
                                s.conversation.as_deref(),
                                s.id,
                            )
                        })
                }
            };
            let mut req = SpawnRequest {
                runtime: s.runtime,
                cloud_size: None,
                spell: s.spell.clone(),
                // A conversation resumes from the folder it's kept under.
                cwd: match &resume {
                    Some(_) => s.resume_dir().map(Path::to_path_buf),
                    None => s.cwd.clone(),
                },
                cols: s.cols,
                rows: s.rows,
                model: s.model.clone(),
                effort: s.effort.clone(),
                prompt: None,
                team: s.team.clone(),
                second_opinion: s.second_opinion,
            };
            let start = Start {
                id: s.id,
                resume: resume.clone(),
                hex_tools: &[],
            };
            let mut extra = match self.team_args(&mut req, s.id) {
                Ok(extra) => extra,
                Err(e) => {
                    tracing::warn!(id = %s.id, "restoring without its team: {e}");
                    req.team = None;
                    Vec::new()
                }
            };
            crate::adapters::pass_instructions(spell.tool(), req.cwd.as_deref(), &mut extra);
            match Session::spawn(
                spell,
                req,
                start,
                extra,
                &self.socket_addr,
                self.events.clone(),
            ) {
                Ok(session) => {
                    tracing::info!(id = %s.id, spell = %s.spell, ?resume, "restored session");
                    session.set_keep_awake(s.keep_awake);
                    self.sessions.lock().insert(s.id, session);
                }
                Err(e) => {
                    tracing::warn!(id = %s.id, "restore failed: {e:#}");
                    failed.push(s.clone());
                }
            }
        }
        failed
    }

    /// Try again to bring back sessions that couldn't be at start (at most
    /// every 30 s), and publish the ones that come back. Blocks (it may run
    /// sbx): call it off the async runtime.
    fn retry_unrestored(&self) {
        {
            let mut last = self.last_retry.lock();
            if last.is_some_and(|t| t.elapsed() < Duration::from_secs(30)) {
                return;
            }
            *last = Some(std::time::Instant::now());
        }
        let pending = self.unrestored.lock().clone();
        if pending.is_empty() {
            return;
        }
        let failed = self.restore(&pending);
        for s in &pending {
            if let Some(session) = self.session(&s.id) {
                self.publish(DaemonMsg::SessionUpdated {
                    session: session.info(),
                });
            }
        }
        *self.unrestored.lock() = failed;
    }

    pub(crate) fn save_manifest(&self) {
        let now = session::now_ms();
        let mut saved: Vec<Saved> = self
            .sessions
            .lock()
            .values()
            .filter_map(|s| {
                let info = s.info();
                restore::keep(&info, now)
                    .then(|| Saved::of(&info, s.agent_cwd(), s.size(), s.options()))
            })
            .collect();
        // Sessions that haven't come back yet stay on the list for a while,
        // so a folder that isn't mounted or an sbx that isn't up yet at login
        // doesn't lose them for good.
        const KEEP_MS: u64 = 14 * 24 * 60 * 60 * 1000;
        {
            let sessions = self.sessions.lock();
            saved.extend(
                self.unrestored
                    .lock()
                    .iter()
                    .filter(|s| {
                        !sessions.contains_key(&s.id) && now.saturating_sub(s.created_ms) < KEEP_MS
                    })
                    .cloned(),
            );
        }
        saved.sort_by_key(|s| s.created_ms);
        self.manifest.save(&saved);
    }

    /// Twice a second, settle guessed sessions that went quiet (idle, or
    /// waiting on you).
    /// Put work tags back on sessions restored after a restart.
    fn retag_works(&self) {
        for work in self.works.all() {
            for (id, role) in [
                (work.planner, "planner"),
                (work.reviewer, "reviewer"),
                (work.builder, "builder"),
            ] {
                if let Some(s) = id.and_then(|id| self.session(&id)) {
                    s.set_work(Some(hex_protocol::WorkTag {
                        id: work.id.clone(),
                        role: role.into(),
                    }));
                }
            }
        }
    }

    /// Change a piece of work, announce it, and note it in the ledger.
    pub(crate) fn update_work(
        &self,
        id: &str,
        event: Option<(&str, Option<&SessionInfo>, serde_json::Value)>,
        change: impl FnOnce(&mut hex_protocol::WorkInfo),
    ) -> Option<hex_protocol::WorkInfo> {
        let work = self.works.update(id, change)?;
        if let Some((event, session, detail)) = event {
            works::record(&work, event, session, detail);
        }
        self.publish(DaemonMsg::WorkUpdated { work: work.clone() });
        Some(work)
    }

    /// Move pieces of work along as their sessions change: a planner going
    /// idle with its plan saved makes it ready; a finished builder, done.
    async fn follow_works(self: Arc<Self>) {
        let mut events = self.events.subscribe();
        loop {
            let session = match events.recv().await {
                Ok(DaemonMsg::SessionUpdated { session }) => session,
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => continue,
                Err(broadcast::error::RecvError::Closed) => return,
            };
            let Some(tag) = &session.work else { continue };
            let Some(work) = self.works.get(&tag.id) else {
                continue;
            };
            match tag.role.as_str() {
                "planner" => {
                    if let Some(stage) = works::after_planner(&work, &session) {
                        let event = (stage == hex_protocol::Stage::Ready).then(|| {
                            (
                                "plan_ready",
                                Some(&session),
                                serde_json::json!({"revision": work.plan}),
                            )
                        });
                        self.update_work(&work.id, event, |w| w.stage = stage);
                    }
                }
                "builder"
                    if matches!(session.state, hex_protocol::AgentState::Exited { .. })
                        && work.stage == hex_protocol::Stage::Building =>
                {
                    self.update_work(
                        &work.id,
                        Some(("build_finished", Some(&session), serde_json::json!({}))),
                        |w| w.stage = hex_protocol::Stage::Done,
                    );
                }
                _ => {}
            }
        }
    }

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

    /// Every 30 s, bring back running cloud sessions' commits and
    /// transcripts (one at a time per sandbox; a slow one doesn't hold up
    /// the rest).
    async fn sync_clouds(self: Arc<Self>) {
        loop {
            tokio::time::sleep(Duration::from_secs(30)).await;
            let clouds: Vec<Arc<Session>> = self
                .sessions
                .lock()
                .values()
                .filter(|s| s.cloud_sandbox().is_some() && !s.is_exited())
                .cloned()
                .collect();
            let idle = crate::cloud::idle_limit_ms();
            for s in clouds {
                let events = self.events.clone();
                tokio::task::spawn_blocking(move || {
                    s.sync_cloud();
                    if s.refresh_usage(&[]) {
                        let _ = events.send(DaemonMsg::SessionUpdated { session: s.info() });
                    }
                    // Sat idle long enough: stop it until a key is typed.
                    if let Some(limit) = idle {
                        s.pause_if_idle(limit);
                    }
                });
            }
        }
    }

    /// While sessions run in sandboxes: a host one of them tries to reach
    /// that its policy doesn't cover waits in sbx for an answer; show it as
    /// a card on the session, and pass the answer back.
    async fn ask_network(self: Arc<Self>) {
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let boxed: Vec<Arc<Session>> = self
                .sessions
                .lock()
                .values()
                // The cloud has no approval queue.
                .filter(|s| s.info().sandbox.is_some() && !s.info().cloud && !s.is_exited())
                .cloned()
                .collect();
            if boxed.is_empty() {
                continue;
            }
            let Ok(pending) = tokio::task::spawn_blocking(crate::sandbox::pending).await else {
                continue;
            };
            let waiting: std::collections::HashSet<String> =
                pending.iter().map(|p| p.id.clone()).collect();
            // Answered elsewhere (or gone): forget it, so it isn't kept.
            self.net_asked.lock().retain(|id| waiting.contains(id));
            for p in pending {
                let Some(session) = boxed
                    .iter()
                    .find(|s| s.info().sandbox.as_deref() == Some(p.sandbox.as_str()))
                    .cloned()
                else {
                    continue;
                };
                if !self.net_asked.lock().insert(p.id.clone()) {
                    continue;
                }
                let info = session.info();
                let title = format!("Let {} reach {}?", info.title, p.title);
                let details = vec![
                    ("Sandbox".to_owned(), p.sandbox.clone()),
                    (
                        "Folder".to_owned(),
                        info.cwd
                            .as_ref()
                            .map(|c| c.display().to_string())
                            .unwrap_or_default(),
                    ),
                    (
                        "Why".to_owned(),
                        p.detail.lines().last().unwrap_or("").to_owned(),
                    ),
                ];
                let labels = hex_protocol::CardLabels {
                    allow: "Allow for this session".into(),
                    reject: "Don't allow".into(),
                };
                // Withdrawn once it's no longer waiting in sbx, or the
                // session ends.
                let (gone_tx, gone) = tokio::sync::watch::channel(false);
                let daemon = self.clone();
                let id = p.id.clone();
                let watched = session.clone();
                tokio::spawn(async move {
                    loop {
                        tokio::time::sleep(Duration::from_millis(500)).await;
                        if watched.is_exited()
                            || !daemon.net_asked.lock().contains(&id)
                            || gone_tx.is_closed()
                        {
                            let _ = gone_tx.send(true);
                            return;
                        }
                    }
                });
                let daemon = self.clone();
                let id = p.id.clone();
                tokio::spawn(async move {
                    let allow = daemon
                        .approvals
                        .ask_labeled(&daemon.events, "a sandbox", title, details, labels, gone)
                        .await
                        .is_ok();
                    let _ = tokio::task::spawn_blocking(move || {
                        crate::sandbox::respond(&id, allow);
                    })
                    .await;
                });
            }
        }
    }

    /// Every couple of seconds, follow sessions' conversations (where their
    /// tool keeps them), read new usage, and publish what changed.
    async fn track_usage(self: Arc<Self>) {
        loop {
            tokio::time::sleep(Duration::from_secs(2)).await;
            let daemon = self.clone();
            let _ = tokio::task::spawn_blocking(move || {
                let sessions: Vec<Arc<Session>> =
                    daemon.sessions.lock().values().cloned().collect();
                // Conversations sessions are on, so a tool that picks its
                // own ids isn't matched to another session's.
                let taken: Vec<String> = sessions
                    .iter()
                    .filter_map(|s| s.info().agent_session_id)
                    .collect();
                let now = session::now_ms();
                for s in sessions {
                    s.push_from_sandbox();
                    let usage = s.refresh_usage(&taken);
                    let limit = s.check_limit(&daemon.limits);
                    if limit {
                        // Read the tool's limits soon: it has just run out.
                        daemon.read_limits.notify_one();
                    }
                    // Stopped at a limit, or a turn just ended near one:
                    // offer a handover (once each).
                    let info = s.info();
                    let turn_just_ended = info.state == hex_protocol::AgentState::Idle
                        && now.saturating_sub(info.state_since_ms) < 120_000;
                    if (info.limit.is_some() || turn_just_ended) && !s.is_exited() {
                        daemon.offer_handover(s.clone());
                    }
                    if usage || limit {
                        daemon.publish(DaemonMsg::SessionUpdated { session: s.info() });
                    }
                }
            })
            .await;
        }
    }

    /// Read each installed tool's plan limits: at start, then while it has
    /// sessions open (every few minutes, and soon after a turn ends), or
    /// when a client asks. Publish what changed.
    async fn keep_limits(self: Arc<Self>) {
        // Off for test daemons, whose tools are stand-ins.
        if std::env::var_os("HEX_PLAN_LIMITS").is_some_and(|v| v == "0") {
            return;
        }
        let mut forced = true;
        loop {
            let now = crate::session::now_ms();
            let sessions = self.all_sessions();
            let mut changed = false;
            for tool in crate::adapters::all() {
                if tool.limits().is_none() || !self.spells().has_tool(tool.id()) {
                    continue;
                }
                let last = self.limits.checked_ms(tool.id());
                let open: Vec<_> = sessions
                    .iter()
                    .filter(|s| s.tool_id() == Some(tool.id()) && !s.is_exited())
                    .map(|s| s.info())
                    .collect();
                // The assistant counts as using the tool for a while after
                // a question.
                let asked = self
                    .assistant_used
                    .lock()
                    .get(tool.id())
                    .is_some_and(|t| now.saturating_sub(*t) < crate::limits::EVERY_MS * 3);
                let in_use = !open.is_empty() || asked;
                // Near the line, or a session waiting on it: read often.
                let near = open.iter().any(|s| s.limit.is_some()) || self.limits.near(tool.id());
                let every = if near {
                    crate::limits::NEAR_MS
                } else {
                    crate::limits::EVERY_MS
                };
                let due = match last {
                    None => true,
                    _ if forced => true,
                    Some(_) if !in_use => false,
                    Some(last) => {
                        let since = now.saturating_sub(last);
                        let turn_ended = open.iter().any(|s| {
                            s.state == hex_protocol::AgentState::Idle && s.state_since_ms > last
                        });
                        since >= every || (turn_ended && since >= crate::limits::AFTER_TURN_MS)
                    }
                };
                if !due {
                    continue;
                }
                let cmd = self
                    .spells()
                    .for_tool(tool.id())
                    .and_then(|s| s.def.cmd.clone())
                    .unwrap_or_else(|| tool.program().to_owned());
                let read = crate::limits::read(tool, &cmd).await;
                if let Err(e) = &read {
                    tracing::info!(tool = tool.id(), "plan limits: {e}");
                }
                changed |= self.limits.record(tool, read);
            }
            if changed || forced {
                self.publish(DaemonMsg::Limits {
                    limits: self.limits.all(),
                });
            }
            forced = tokio::time::timeout(Duration::from_secs(20), self.read_limits.notified())
                .await
                .is_ok();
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
            let _ = tokio::task::spawn_blocking(move || {
                daemon.retry_unrestored();
                daemon.save_manifest();
            })
            .await;
        }
    }

    pub(crate) fn has_window(&self) -> bool {
        self.windows.load(std::sync::atomic::Ordering::SeqCst) > 0
    }

    /// The team's model, effort and arguments for a session about to start
    /// as `spawn.team` (the request's own model and effort win).
    fn team_args(
        &self,
        spawn: &mut SpawnRequest,
        session: SessionId,
    ) -> Result<Vec<String>, String> {
        let Some(team) = spawn.team.clone() else {
            return Ok(Vec::new());
        };
        let tool = self.spells().get(&spawn.spell).and_then(|s| s.tool());
        let folder = spawn
            .cwd
            .clone()
            .or_else(dirs::home_dir)
            .unwrap_or_default();
        let launch = self.teams.read().launch(
            &team,
            tool,
            &teams::Ctx {
                session,
                socket: &self.socket_addr,
                folder: &folder,
                gateway: (spawn.runtime == hex_protocol::Runtime::Sandbox)
                    .then_some(crate::sandbox::MCP_GATEWAY),
            },
        )?;
        spawn.model = spawn.model.take().or(launch.model);
        spawn.effort = spawn.effort.take().or(launch.effort);
        Ok(launch.args)
    }

    /// The tool hex's assistant runs on, the program to run it with, and
    /// why, when plan limits moved it. `id` (picked in Settings) is kept;
    /// otherwise it's routed as one of hex's own agents, leaving a reserve
    /// for the user's sessions. A model picked without a tool belongs to
    /// the order's first tool, so that isn't routed.
    fn assistant_tool(
        &self,
        id: Option<&str>,
        model: &str,
    ) -> Result<(&'static dyn crate::adapters::Tool, String, Option<String>), String> {
        let can = |t: &&'static dyn crate::adapters::Tool| t.assistant().is_some();
        let none = "No agent tool hex's assistant can run on is installed (Claude Code or Codex). Install one, or use an API provider in Settings.";
        let (tool, note) = match id.filter(|i| !i.is_empty()) {
            Some(id) => (
                crate::adapters::get(id)
                    .filter(can)
                    .ok_or_else(|| format!("hex's assistant can't run on {id}"))?,
                None,
            ),
            None => {
                let mut need = crate::routing::Need {
                    role: crate::routing::Role::Helper,
                    can: crate::routing::Can::Assistant,
                    avoid: None,
                };
                let route = if model.is_empty() {
                    self.route(&need)
                } else {
                    // Pinned to the first: no limits in play.
                    need.role = crate::routing::Role::Lead;
                    self.route(&need).map(|r| crate::routing::Route {
                        tool: r.preferred,
                        skipped: Vec::new(),
                        all_near: false,
                        ..r
                    })
                };
                let route = route.ok_or(none)?;
                let note = (route.switched() || route.all_near)
                    .then(|| route.note())
                    .flatten();
                (route.tool, note)
            }
        };
        let cmd = self
            .spells()
            .for_tool(tool.id())
            .and_then(|s| s.def.cmd.clone())
            .unwrap_or_else(|| tool.program().to_owned());
        Ok((tool, cmd, note))
    }

    /// A shell in `id`'s sandbox, to look around: a session of its own on
    /// this machine running `sbx exec`, which ends with the shell (the
    /// sandbox stays with its session).
    fn sandbox_shell(&self, id: SessionId) -> Result<SessionInfo, String> {
        let s = self.session(&id).ok_or("no such session")?;
        let info = s.info();
        let name = info.sandbox.ok_or("that session isn't in a sandbox")?;
        let sbx = crate::sandbox::sbx().ok_or("sbx isn't installed")?;
        let cwd = info.cwd.clone().ok_or("that session has no folder")?;
        let (cols, rows) = s.size();
        let mut args: Vec<String> = Vec::new();
        if info.cloud {
            args.push("--cloud".into());
        }
        args.extend([
            "exec".into(),
            "-it".into(),
            "-w".into(),
            cwd.display().to_string(),
            name.clone(),
            "bash".into(),
            "-l".into(),
        ]);
        let spell = crate::spells::Spell {
            name: format!("shell in {name}"),
            def: crate::spells::SpellDef {
                cmd: Some(sbx.display().to_string()),
                args,
                env: Default::default(),
                description: None,
                tool: None,
                adapter: Some(crate::spells::Adapter::None),
                idle_after_ms: None,
                attention: None,
                resume: Some(Resume::None),
                model_args: None,
                effort_args: None,
                prompt_args: None,
                endpoint: None,
                cloud_size: None,
            },
        };
        let req = SpawnRequest {
            spell: spell.name.clone(),
            cwd: Some(cwd),
            cols,
            rows,
            ..SpawnRequest::default()
        };
        self.spawn_spell(&spell, req, Start::new(), Vec::new())
    }

    /// Start a session from a spell that isn't in spells.toml (a reviewer).
    pub(crate) fn spawn_spell(
        &self,
        spell: &crate::spells::Spell,
        spawn: SpawnRequest,
        start: Start,
        extra: Vec<String>,
    ) -> Result<SessionInfo, String> {
        let session = Session::spawn(
            spell,
            spawn,
            start,
            extra,
            &self.socket_addr,
            self.events.clone(),
        )
        .map_err(|e| format!("couldn't start {}: {e:#}", spell.name))?;
        let info = session.info();
        self.sessions.lock().insert(info.id, session);
        self.publish(DaemonMsg::SessionUpdated {
            session: info.clone(),
        });
        Ok(info)
    }

    /// Start a session and announce it.
    pub(crate) fn spawn_session(&self, spawn: SpawnRequest) -> Result<SessionInfo, String> {
        self.spawn_as(spawn, Start::new(), true)
    }

    /// Start a session as `start` (a new id, or one coming back). A plan
    /// team starts a piece of work only when `new_work` (a handover keeps
    /// the one it's in).
    pub(crate) fn spawn_as(
        &self,
        mut spawn: SpawnRequest,
        start: Start,
        new_work: bool,
    ) -> Result<SessionInfo, String> {
        // No spell named (a layout pane, a routing rule): the default tool.
        if spawn.spell.trim().is_empty() {
            spawn.spell = self.default_spell_name(spawn.team.is_some())?;
        }
        let spells = self.spells();
        let spell = spells
            .get(&spawn.spell)
            .ok_or_else(|| format!("unknown spell '{}'", spawn.spell))?;
        let plan_team = new_work && spawn.team.as_deref() == Some("plan");
        let mut extra = self.team_args(&mut spawn, start.id)?;
        crate::adapters::pass_instructions(spell.tool(), spawn.cwd.as_deref(), &mut extra);
        let session = Session::spawn(
            spell,
            spawn,
            start,
            extra,
            &self.socket_addr,
            self.events.clone(),
        )
        .map_err(|e| format!("spawn failed: {e:#}"))?;
        let info = session.info();
        tracing::info!(id = %info.id, spell = %info.spell, "spawned session");
        self.sessions.lock().insert(info.id, session.clone());
        self.publish(DaemonMsg::SessionUpdated {
            session: info.clone(),
        });
        // A planning team starts a piece of work.
        if plan_team {
            let work = self.works.start(&info);
            session.set_work(Some(hex_protocol::WorkTag {
                id: work.id.clone(),
                role: "planner".into(),
            }));
            works::record(
                &work,
                "planning_started",
                Some(&info),
                serde_json::json!({}),
            );
            self.publish(DaemonMsg::WorkUpdated { work });
            return Ok(session.info());
        }
        Ok(info)
    }

    pub(crate) fn publish(&self, msg: DaemonMsg) {
        let _ = self.events.send(msg);
    }

    pub(crate) fn all_sessions(&self) -> Vec<Arc<Session>> {
        self.sessions.lock().values().cloned().collect()
    }

    pub(crate) fn session(&self, id: &SessionId) -> Option<Arc<Session>> {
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
        let (tx, rx, overflow) = outbox::channel(outbox::MAX_QUEUED_BYTES);

        // Wakes the loop below if the writing task ends, so a connection that
        // can no longer be written to is closed (the client reconnects)
        // instead of staying open and silent.
        let writer_done = Arc::new(tokio::sync::Notify::new());
        let mut write_task = tokio::spawn({
            let writer_done = writer_done.clone();
            async move {
                write_loop(rx, &mut writer).await;
                writer_done.notify_one();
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

        let _ = tx.send(DaemonMsg::Limits {
            limits: self.limits.all(),
        });
        // Cards still waiting, for a window that just opened.
        for approval in self.approvals.pending() {
            let _ = tx.send(DaemonMsg::ApprovalRequest { approval });
        }
        let _ = tx.send(DaemonMsg::Works {
            works: self.works.all(),
        });
        // Turns true when this client leaves, withdrawing its approvals.
        let (left, gone) = watch::channel(false);
        let mut window = false;

        let mut attachments: HashMap<SessionId, JoinHandle<()>> = HashMap::new();
        loop {
            let frame = tokio::select! {
                frame = reader.next() => frame,
                // It stopped reading and what is queued for it passed the
                // limit (outbox.rs): drop it; it can reconnect.
                () = overflow.notified() => {
                    tracing::warn!("a client stopped reading; disconnecting it");
                    break;
                }
                () = writer_done.notified() => {
                    tracing::warn!("a client can't be written to; disconnecting it");
                    break;
                }
            };
            let Some(frame) = frame else { break };
            let Ok(frame) = frame else { break };
            match transport::decode::<ClientMsg>(&frame) {
                Ok(msg) => {
                    if let ClientMsg::Hello { client, .. } = &msg
                        && client == "hex-gui"
                        && !window
                    {
                        window = true;
                        self.windows
                            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    }
                    self.handle(msg, &tx, &gone, &mut attachments)
                }
                Err(e) => {
                    let _ = tx.send(unknown_request(&frame, &e.to_string()));
                }
            }
        }

        let _ = left.send(true);
        if window {
            self.windows
                .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
        }
        for (_, task) in attachments {
            task.abort();
        }
        events_task.abort();
        drop(tx);
        // Let what is queued go out, but not for a client that has stopped
        // reading: it would hold this connection (and its queue) open until
        // its process died.
        if tokio::time::timeout(Duration::from_secs(5), &mut write_task)
            .await
            .is_err()
        {
            write_task.abort();
        }
        Ok(())
    }

    fn handle(
        self: &Arc<Self>,
        msg: ClientMsg,
        tx: &Outbox,
        gone: &watch::Receiver<bool>,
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
                // A window that says hello again (its listener started after
                // it connected) missed the readings sent on connect.
                reply(DaemonMsg::Limits {
                    limits: self.limits.all(),
                });
            }
            ClientMsg::Shutdown => {
                tracing::info!("shutting down on request");
                // Record every session as live so the next hexd restores them.
                self.save_manifest();
                // Cloud sessions keep running (a restart resumes them at
                // once); if no hexd comes back, their 30-minute TTL, which
                // only a running hexd extends, stops them.
                std::process::exit(0);
            }
            ClientMsg::Restart { hexd } => {
                tracing::info!("restarting on request");
                self.save_manifest();
                match crate::replace(hexd.map(std::path::PathBuf::from)) {
                    Ok(pid) => {
                        tracing::info!(pid, "started the replacement; exiting");
                        std::process::exit(0);
                    }
                    Err(e) => reply(DaemonMsg::Error {
                        req: None,
                        message: format!("couldn't start a new hexd: {e:#}"),
                    }),
                }
            }
            ClientMsg::ListSessions => reply(DaemonMsg::Sessions {
                sessions: self.list(),
            }),
            // Runs sbx: off the runtime.
            ClientMsg::SandboxStatus { req } => blocking(tx, req, move || {
                let status = crate::sandbox::status();
                let cloud = crate::cloud::status();
                Ok(DaemonMsg::SandboxStatus {
                    req,
                    ready: status.is_ok(),
                    note: status.err(),
                    cloud_ready: cloud.is_ok(),
                    cloud_note: cloud.err(),
                })
            }),
            ClientMsg::ListSandboxes { req } => {
                let sessions = self.list();
                blocking(tx, req, move || {
                    let (mut sandboxes, notes) = crate::sandbox::list();
                    for b in &mut sandboxes {
                        if let Some(s) = sessions.iter().find(|s| Some(s.id) == b.session) {
                            b.live = !matches!(s.state, hex_protocol::AgentState::Exited { .. });
                            b.paused = s.paused;
                        }
                    }
                    Ok(DaemonMsg::Sandboxes {
                        req,
                        sandboxes,
                        notes,
                    })
                })
            }
            ClientMsg::SandboxKits { req, folder } => blocking(tx, req, move || {
                let root = crate::sandbox::project_root(&folder);
                let scratch = crate::workspace::state_dir()
                    .unwrap_or_else(std::env::temp_dir)
                    .join("kit-check")
                    .join(SessionId::new().to_string());
                Ok(DaemonMsg::SandboxKits {
                    req,
                    kits: crate::kit::layers(&root, &scratch),
                })
            }),
            ClientMsg::SandboxAction {
                req,
                name,
                cloud,
                action,
            } => {
                // A running session's sandbox goes with the session.
                let used = self.sessions.lock().values().any(|s| {
                    !s.is_exited()
                        && s.info().sandbox.as_deref() == Some(name.as_str())
                        && s.info().cloud == cloud
                });
                if used {
                    return reply(DaemonMsg::Error {
                        req: Some(req),
                        message: "a running session uses that sandbox: end the session instead"
                            .into(),
                    });
                }
                blocking(tx, req, move || {
                    crate::sandbox::act(&name, cloud, action).map_err(anyhow::Error::msg)?;
                    Ok(DaemonMsg::Done { req })
                })
            }
            ClientMsg::TakeCloudCommits { req, session } => {
                let Some(s) = self.session(&session) else {
                    return reply(missing(session));
                };
                let info = s.info();
                blocking(tx, req, move || {
                    anyhow::ensure!(info.cloud, "that session isn't in Docker's cloud");
                    let cwd = info
                        .cwd
                        .ok_or_else(|| anyhow::anyhow!("that session has no folder"))?;
                    crate::cloud::take_commits(&cwd, &info.id.to_string())
                        .map_err(anyhow::Error::msg)?;
                    Ok(DaemonMsg::Done { req })
                })
            }
            ClientMsg::ListSpells => reply(DaemonMsg::Spells {
                req: None,
                spells: self.spells().infos(),
                teams: self.teams.read().infos(),
            }),
            ClientMsg::SaveSpell { req, name, spell } => {
                let saved =
                    crate::spells::save(&name, spell.as_ref()).and_then(|()| crate::spells::load());
                reply(match saved {
                    Ok(loaded) => {
                        *self.spells.write() = Arc::new(loaded);
                        DaemonMsg::Spells {
                            req: Some(req),
                            spells: self.spells().infos(),
                            teams: self.teams.read().infos(),
                        }
                    }
                    Err(e) => DaemonMsg::Error {
                        req: Some(req),
                        message: format!("couldn't save the spell: {e:#}"),
                    },
                })
            }
            ClientMsg::RefreshLimits => self.read_limits.notify_one(),
            ClientMsg::ListProviders { req } => reply(DaemonMsg::Providers {
                req,
                providers: crate::adapters::providers(&self.spells()),
            }),
            ClientMsg::ListAgents { req } => reply(DaemonMsg::Agents {
                req,
                agents: self.teams.read().agent_infos(),
            }),
            ClientMsg::SaveAgent { req, name, def } => {
                let saved = teams::Teams::save_agent(&name, def.as_ref());
                *self.teams.write() = teams::Teams::load();
                reply(match saved {
                    Ok(()) => DaemonMsg::Agents {
                        req,
                        agents: self.teams.read().agent_infos(),
                    },
                    Err(e) => DaemonMsg::Error {
                        req: Some(req),
                        message: format!("couldn't save the agent: {e:#}"),
                    },
                })
            }
            // A sandbox runs sbx and git first: off the runtime.
            ClientMsg::Spawn { req, spawn } if spawn.runtime != hex_protocol::Runtime::Host => {
                // A project's sandbox kit gets the developer's yes first.
                let daemon = self.clone();
                let tx = tx.clone();
                tokio::spawn(async move {
                    if spawn.runtime == hex_protocol::Runtime::Sandbox
                        && let Err(message) = daemon.approve_kit(spawn.cwd.clone()).await
                    {
                        let _ = tx.send(DaemonMsg::Error {
                            req: Some(req),
                            message,
                        });
                        return;
                    }
                    blocking(&tx, req, move || {
                        daemon
                            .spawn_session(spawn)
                            .map(|session| DaemonMsg::Spawned { req, session })
                            .map_err(anyhow::Error::msg)
                    });
                });
            }
            ClientMsg::Spawn { req, spawn } => reply(match self.spawn_session(spawn) {
                Ok(session) => DaemonMsg::Spawned { req, session },
                Err(message) => DaemonMsg::Error {
                    req: Some(req),
                    message,
                },
            }),
            ClientMsg::Attach { session: id } => {
                let Some(session) = self.session(&id) else {
                    return reply(missing(id));
                };
                let (snapshot, mut output) = session.subscribe();
                for piece in snapshot.chunks(SNAPSHOT_CHUNK) {
                    reply(DaemonMsg::Output {
                        session: id,
                        data: piece.to_vec(),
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
            ClientMsg::KeepAwake { session: id, on } => {
                let Some(s) = self.session(&id) else {
                    return reply(missing(id));
                };
                s.set_keep_awake(on);
                self.publish(DaemonMsg::SessionUpdated { session: s.info() });
                self.save_manifest();
            }
            ClientMsg::SandboxShell { req, session } => reply(match self.sandbox_shell(session) {
                Ok(session) => DaemonMsg::Spawned { req, session },
                Err(message) => DaemonMsg::Error {
                    req: Some(req),
                    message,
                },
            }),
            ClientMsg::EndSessions { req, sessions } => {
                self.end_sessions(&sessions);
                reply(DaemonMsg::Done { req });
            }
            ClientMsg::RemoveWork { req, work } => {
                let Some(w) = self.works.remove(&work) else {
                    return reply(DaemonMsg::Error {
                        req: Some(req),
                        message: format!("there's no piece of work {work}"),
                    });
                };
                let ids: Vec<_> = [w.planner, w.reviewer, w.builder, w.verifier]
                    .into_iter()
                    .flatten()
                    .collect();
                self.end_sessions(&ids);
                crate::works::record(&w, "removed", None, serde_json::json!({}));
                self.publish(DaemonMsg::WorkRemoved { work });
                reply(DaemonMsg::Done { req });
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
                let sessions = self.all_sessions();
                blocking(tx, req, move || {
                    Ok(DaemonMsg::SearchResults {
                        req,
                        hits: tools::search(&sessions, &query, limit, &sources, &only),
                    })
                });
            }
            ClientMsg::AgentAsk {
                req,
                tool,
                model,
                system,
                text,
            } => {
                let daemon = self.clone();
                let tx = tx.clone();
                tokio::spawn(async move {
                    let answer = match daemon.assistant_tool(tool.as_deref(), &model) {
                        Ok((tool, cmd, note)) => {
                            if let Some(note) = note {
                                let _ = tx.send(DaemonMsg::AgentEvent {
                                    ask: req,
                                    event: serde_json::json!({"kind": "text", "text": format!("_{note}_\n\n")})
                                        .to_string(),
                                });
                            }
                            daemon
                                .assistant_used
                                .lock()
                                .insert(tool.id(), crate::session::now_ms());
                            let sessions =
                                || daemon.all_sessions().iter().map(|s| s.info()).collect();
                            let q = crate::assistant::Question {
                                ask: req,
                                tool,
                                cmd: &cmd,
                                model: &model,
                                system: &system,
                                text: &text,
                            };
                            daemon.assistant.ask(q, sessions, &tx).await
                        }
                        Err(e) => Err(e),
                    };
                    let _ = tx.send(match answer {
                        Ok(end) => DaemonMsg::AgentDone {
                            req,
                            end,
                            text: String::new(),
                        },
                        Err(message) => DaemonMsg::Error {
                            req: Some(req),
                            message,
                        },
                    });
                });
            }
            ClientMsg::AgentTest { req, tool, model } => {
                let tx = tx.clone();
                let found = self
                    .assistant_tool(tool.as_deref(), &model)
                    .map(|(t, cmd, _)| (t, cmd));
                tokio::spawn(async move {
                    let answer = match found {
                        Ok((tool, cmd)) => {
                            crate::assistant::Assistant::test(tool, &cmd, &model).await
                        }
                        Err(e) => Err(e),
                    };
                    let _ = tx.send(match answer {
                        Ok(text) => DaemonMsg::AgentDone {
                            req,
                            end: "done".into(),
                            text,
                        },
                        Err(message) => DaemonMsg::Error {
                            req: Some(req),
                            message,
                        },
                    });
                });
            }
            ClientMsg::AgentStop => self.assistant.stop(),
            ClientMsg::Approve {
                id,
                allow,
                choices,
                reason,
            } => self.approvals.answer(id, allow, choices, reason),
            ClientMsg::ListWorks => reply(DaemonMsg::Works {
                works: self.works.all(),
            }),
            ClientMsg::Handover { req, session, tool } => {
                let daemon = self.clone();
                let tx = tx.clone();
                tokio::spawn(async move {
                    let done = daemon
                        .hand_over(session, tool.as_deref(), crate::handover::Why::Asked)
                        .await;
                    let _ = tx.send(match done {
                        Ok(session) => DaemonMsg::Spawned { req, session },
                        Err(message) => DaemonMsg::Error {
                            req: Some(req),
                            message,
                        },
                    });
                });
            }
            ClientMsg::PublishWork { req, work } => {
                let daemon = self.clone();
                let tx = tx.clone();
                tokio::spawn(async move {
                    let _ = tx.send(match daemon.publish_work(&work, true).await {
                        Ok(()) => DaemonMsg::Done { req },
                        Err(message) => DaemonMsg::Error {
                            req: Some(req),
                            message,
                        },
                    });
                });
            }
            ClientMsg::SetGitWorkflow { req, path, on } => blocking(tx, req, move || {
                let notes = crate::gitflow::set(&path, on)?;
                let mut repo = repo::details(&path)?;
                if let Some(git) = repo.git.as_mut() {
                    git.notes = notes;
                }
                Ok(DaemonMsg::Repo { req, repo })
            }),
            ClientMsg::Route { req, teams, from } => reply(DaemonMsg::Routed {
                req,
                route: self.route_info(teams, from.as_deref()),
            }),
            ClientMsg::BuildWork {
                req,
                work,
                verify,
                spell,
                branch,
            } => {
                let daemon = self.clone();
                let tx = tx.clone();
                tokio::spawn(async move {
                    let _ = tx.send(
                        match daemon.build_work(&work, verify, spell, branch).await {
                            Ok(session) => DaemonMsg::Spawned { req, session },
                            Err(message) => DaemonMsg::Error {
                                req: Some(req),
                                message,
                            },
                        },
                    );
                });
            }
            ClientMsg::ReadDoc { req, path } => blocking(tx, req, move || {
                let (text, revision) = docs::read(&path)?;
                Ok(DaemonMsg::Doc {
                    req,
                    path,
                    text,
                    revision,
                })
            }),
            ClientMsg::WriteDoc { req, path, text } => {
                let events = self.events.clone();
                blocking(tx, req, move || {
                    let revision = docs::write(&path, &text)?;
                    let _ = events.send(DaemonMsg::DocUpdated {
                        path: path.clone(),
                        session: None,
                        kind: "edit".into(),
                    });
                    Ok(DaemonMsg::Doc {
                        req,
                        path,
                        text,
                        revision,
                    })
                });
            }
            ClientMsg::PlanRevisions { req, folder } => blocking(tx, req, move || {
                Ok(DaemonMsg::PlanRevisions {
                    req,
                    revisions: plans::revisions(&folder),
                })
            }),
            ClientMsg::ReadPlan {
                req,
                folder,
                revision,
            } => blocking(tx, req, move || {
                let text = plans::revision(&folder, revision)
                    .with_context(|| format!("there's no revision {revision} of that plan"))?;
                Ok(DaemonMsg::Doc {
                    req,
                    path: folder.join("PLAN.md"),
                    text,
                    revision: Some(revision),
                })
            }),
            ClientMsg::BuildFromPlan {
                req,
                folder,
                revision,
                spell,
                team,
                branch,
            } => {
                let daemon = self.clone();
                let tx = tx.clone();
                tokio::spawn(async move {
                    let _ = tx.send(
                        match daemon
                            .build_from_plan(folder, revision, spell, team, None, branch)
                            .await
                        {
                            Ok(session) => DaemonMsg::Spawned { req, session },
                            Err(message) => DaemonMsg::Error {
                                req: Some(req),
                                message,
                            },
                        },
                    );
                });
            }
            ClientMsg::SendText { req, session, text } => {
                let daemon = self.clone();
                let tx = tx.clone();
                tokio::spawn(async move {
                    let _ = tx.send(match daemon.send_text(session, &text).await {
                        Ok(()) => DaemonMsg::Done { req },
                        Err(message) => DaemonMsg::Error {
                            req: Some(req),
                            message,
                        },
                    });
                });
            }
            ClientMsg::RunTool {
                req,
                name,
                input,
                caller,
                session,
            } if !hex_protocol::assistant::is_read(&name) => {
                let daemon = self.clone();
                let tx = tx.clone();
                let gone = gone.clone();
                tokio::spawn(async move {
                    let input = serde_json::from_str(&input).unwrap_or(serde_json::Value::Null);
                    let (output, failed) =
                        match daemon.act(&name, &input, &caller, session, gone).await {
                            Ok(out) => (out, false),
                            Err(e) => (e, true),
                        };
                    let _ = tx.send(DaemonMsg::ToolOutput {
                        req,
                        output,
                        failed,
                    });
                });
            }
            ClientMsg::RunTool {
                req, name, input, ..
            } => {
                let sessions = self.all_sessions();
                blocking(tx, req, move || {
                    let input = serde_json::from_str(&input).unwrap_or(serde_json::Value::Null);
                    let (output, failed) = match tools::run(&name, &input, &sessions) {
                        Ok(out) => (out, false),
                        Err(e) => (e, true),
                    };
                    Ok(DaemonMsg::ToolOutput {
                        req,
                        output,
                        failed,
                    })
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
                    let (total, entries) =
                        tools::read_session(&s, what, limit as usize, skip as usize)?;
                    Ok(DaemonMsg::SessionText {
                        req,
                        total,
                        entries,
                    })
                });
            }
            ClientMsg::GetInstructions { req, cwd, tool } => blocking(tx, req, move || {
                let mut found = instructions::find(&cwd);
                if let Some(t) = tool.as_deref().and_then(crate::adapters::get) {
                    let handoff = crate::adapters::handoff(t, &cwd);
                    found.agents_md_used = matches!(
                        handoff,
                        crate::adapters::Handoff::Native
                            | crate::adapters::Handoff::Imported
                            | crate::adapters::Handoff::Passed(_)
                    );
                    found.handoff = Some(handoff.describe(t));
                }
                Ok(DaemonMsg::Instructions {
                    req,
                    instructions: found,
                })
            }),
            ClientMsg::CreateInstructions { req, dir, name } => blocking(tx, req, move || {
                Ok(DaemonMsg::Created {
                    req,
                    path: instructions::create(&dir, name.as_deref().unwrap_or("AGENTS.md"))?,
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

/// The kit card's title: which kits it asks about, for project `name`.
fn kit_title(name: &str, org: bool, own: usize, project: bool) -> String {
    let yours = if own == 1 {
        "your sandbox kit"
    } else {
        "your sandbox kits"
    };
    match (org, own > 0, project) {
        (true, false, true) => format!("Use the org's and {name}'s sandbox kits?"),
        (true, false, false) => format!("Use the org sandbox kit for {name}?"),
        (false, false, _) => format!("Use {name}'s sandbox kit?"),
        (false, true, false) => format!("Use {yours} for {name}?"),
        (true, true, false) => format!("Use the org's and {yours} for {name}?"),
        (false, true, true) => format!("Use {yours} and {name}'s sandbox kit?"),
        (true, true, true) => format!("Use the org's, {yours} and {name}'s sandbox kit?"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_snapshot_is_cut_into_frames_that_fit() {
        // A big snapshot must not become one frame over transport::MAX_FRAME.
        const _: () = assert!(SNAPSHOT_CHUNK * 2 < transport::MAX_FRAME);
        let snapshot = vec![7u8; SNAPSHOT_CHUNK * 3 + 5];
        let pieces: Vec<_> = snapshot.chunks(SNAPSHOT_CHUNK).collect();
        assert_eq!(pieces.len(), 4);
        assert_eq!(
            pieces.iter().map(|p| p.len()).sum::<usize>(),
            snapshot.len()
        );
        assert!(snapshot[..0].chunks(SNAPSHOT_CHUNK).next().is_none());
    }

    /// A message too big for one frame is dropped on its own; the connection
    /// keeps working for the messages after it.
    #[tokio::test]
    async fn an_oversize_message_does_not_kill_the_writer() {
        let (tx, rx, _overflow) = outbox::channel(outbox::MAX_QUEUED_BYTES);
        let (near, far) = tokio::io::duplex(1 << 16);
        let small_frames = || {
            tokio_util::codec::LengthDelimitedCodec::builder()
                .max_frame_length(1000)
                .new_codec()
        };
        let mut writer = tokio_util::codec::FramedWrite::new(near, small_frames());
        let mut reader = tokio_util::codec::FramedRead::new(far, small_frames());
        let task = tokio::spawn(async move { write_loop(rx, &mut writer).await });

        let id = SessionId::new();
        tx.send(DaemonMsg::Output {
            session: id,
            data: vec![0; 5000],
        })
        .unwrap();
        tx.send(DaemonMsg::Output {
            session: id,
            data: b"after".to_vec(),
        })
        .unwrap();
        drop(tx);

        let frame = reader
            .next()
            .await
            .expect("the small message arrives")
            .unwrap();
        match transport::decode::<DaemonMsg>(&frame).unwrap() {
            DaemonMsg::Output { data, .. } => assert_eq!(data, b"after"),
            other => panic!("unexpected {other:?}"),
        }
        task.await.unwrap();
    }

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
