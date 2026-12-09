//! Connection from the GUI to hexd.
//!
//! A supervisor task keeps the connection alive: it connects (starting hexd
//! if nothing is listening), runs until the connection drops, then retries
//! with backoff. The frontend gets `connected` / `disconnected` events and
//! re-attaches its terminals on `connected`.

use anyhow::Context;
use futures::{SinkExt, StreamExt};
use hex_protocol::{
    AgentState, ClientMsg, DaemonMsg, HitSource, Instructions, PROTOCOL_VERSION, ProjectInfo,
    RepoDetails, SearchHit, SessionId, SessionInfo, SpawnRequest, Workspace, transport,
};
use parking_lot::Mutex;
use serde_json::json;
use std::{
    collections::HashMap,
    path::PathBuf,
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tauri::{
    AppHandle, Emitter, Manager,
    ipc::{Channel, InvokeResponseBody},
};
use tokio::sync::{mpsc, oneshot};

/// Event carrying non-output `DaemonMsg`s (as JSON) to the frontend, plus
/// `{type: "connected"}` / `{type: "disconnected"}`.
pub const DAEMON_EVENT: &str = "hex://daemon";

/// Set to `0` to never start hexd from the GUI (e.g. when developing in a
/// container with hexd running on the host).
const ENV_SPAWN_DAEMON: &str = "HEX_SPAWN_DAEMON";

const BACKOFF_MIN: Duration = Duration::from_millis(250);
const BACKOFF_MAX: Duration = Duration::from_secs(3);
/// Don't start another hexd more often than this while it's coming up.
const SPAWN_COOLDOWN: Duration = Duration::from_secs(5);

/// A request awaiting its reply (or its `Error`).
type Pending = oneshot::Sender<Result<DaemonMsg, String>>;

#[derive(Default)]
struct Shared {
    connected: AtomicBool,
    /// Counts connections, so a caller can tell a reconnect happened.
    connections: AtomicU64,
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
    /// Start the connection supervisor. Returns immediately.
    pub fn start(app: AppHandle) -> Self {
        let (tx, rx) = mpsc::unbounded_channel();
        let shared = Arc::new(Shared::default());
        tauri::async_runtime::spawn(supervise(app, shared.clone(), rx));
        Self {
            tx,
            shared,
            next_req: AtomicU64::new(1),
        }
    }

    pub fn is_connected(&self) -> bool {
        self.shared.connected.load(Ordering::SeqCst)
    }

    /// Which connection this is (it goes up on every reconnect).
    pub fn connection(&self) -> u64 {
        self.shared.connections.load(Ordering::SeqCst)
    }

    fn send(&self, msg: ClientMsg) -> Result<(), String> {
        if !self.is_connected() {
            return Err("not connected to hexd".into());
        }
        self.tx
            .send(msg)
            .map_err(|_| "daemon disconnected".to_string())
    }

    pub fn refresh(&self) -> Result<(), String> {
        self.send(ClientMsg::Hello {
            client: "hex-gui".into(),
            version: PROTOCOL_VERSION,
        })?;
        self.send(ClientMsg::ListSpells)?;
        self.send(ClientMsg::ListSessions)?;
        self.send(ClientMsg::GetWorkspace)
    }

    pub fn set_workspace(&self, workspace: Workspace, origin: String) -> Result<(), String> {
        self.send(ClientMsg::SetWorkspace { workspace, origin })
    }

    /// Send a request built around a fresh `req` id and wait for its reply.
    async fn request(
        &self,
        timeout: Duration,
        build: impl FnOnce(u64) -> ClientMsg,
    ) -> Result<DaemonMsg, String> {
        let req = self.next_req.fetch_add(1, Ordering::Relaxed);
        let (done, wait) = oneshot::channel();
        self.shared.pending.lock().insert(req, done);
        if let Err(e) = self.send(build(req)) {
            self.shared.pending.lock().remove(&req);
            return Err(e);
        }
        match tokio::time::timeout(timeout, wait).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err("daemon disconnected".into()),
            Err(_) => {
                self.shared.pending.lock().remove(&req);
                Err("timed out waiting for the daemon".into())
            }
        }
    }

    pub async fn spawn(&self, spawn: SpawnRequest) -> Result<SessionInfo, String> {
        match self
            .request(Duration::from_secs(10), |req| ClientMsg::Spawn {
                req,
                spawn,
            })
            .await?
        {
            DaemonMsg::Spawned { session, .. } => Ok(session),
            other => Err(unexpected(&other)),
        }
    }

    pub async fn list_projects(&self, extra: Vec<PathBuf>) -> Result<Vec<ProjectInfo>, String> {
        match self
            .request(Duration::from_secs(30), |req| ClientMsg::ListProjects {
                req,
                extra,
            })
            .await?
        {
            DaemonMsg::Projects { projects, .. } => Ok(projects),
            other => Err(unexpected(&other)),
        }
    }

    pub async fn search(
        &self,
        query: String,
        limit: u32,
        sources: Vec<HitSource>,
        sessions: Vec<SessionId>,
    ) -> Result<Vec<SearchHit>, String> {
        match self
            .request(Duration::from_secs(10), |req| ClientMsg::Search {
                req,
                query,
                limit,
                sources,
                sessions,
            })
            .await?
        {
            DaemonMsg::SearchResults { hits, .. } => Ok(hits),
            other => Err(unexpected(&other)),
        }
    }

    /// Run one of the assistant's tools in hexd: (output, failed).
    pub async fn run_tool(
        &self,
        name: &str,
        input: &serde_json::Value,
    ) -> Result<(String, bool), String> {
        // Actions wait for the user's approval (up to 10 minutes).
        let wait = if hex_protocol::assistant::is_read(name) {
            30
        } else {
            11 * 60
        };
        match self
            .request(Duration::from_secs(wait), |req| ClientMsg::RunTool {
                req,
                name: name.to_owned(),
                input: input.to_string(),
                caller: "Ask hex".into(),
                session: None,
            })
            .await?
        {
            DaemonMsg::ToolOutput { output, failed, .. } => Ok((output, failed)),
            other => Err(unexpected(&other)),
        }
    }

    /// Ask the assistant on an agent tool (run by hexd; `tool` empty for
    /// the default) a question; progress arrives as assistant events.
    /// Returns how the answer ended.
    pub async fn agent_ask(
        &self,
        tool: String,
        model: String,
        system: String,
        text: String,
    ) -> Result<String, String> {
        match self
            .request(Duration::from_secs(15 * 60), |req| ClientMsg::AgentAsk {
                req,
                tool: Some(tool).filter(|t| !t.is_empty()),
                model,
                system,
                text,
            })
            .await?
        {
            DaemonMsg::AgentDone { end, .. } => Ok(end),
            other => Err(unexpected(&other)),
        }
    }

    /// Send the tool one tiny prompt; returns its answer.
    pub async fn agent_test(&self, tool: String, model: String) -> Result<String, String> {
        match self
            .request(Duration::from_secs(120), |req| ClientMsg::AgentTest {
                req,
                tool: Some(tool).filter(|t| !t.is_empty()),
                model,
            })
            .await?
        {
            DaemonMsg::AgentDone { text, .. } => Ok(text),
            other => Err(unexpected(&other)),
        }
    }

    /// Read or save a markdown document for a doc pane: (text, plan revision).
    pub async fn doc(
        &self,
        path: PathBuf,
        text: Option<String>,
    ) -> Result<(String, Option<u32>), String> {
        let msg = self
            .request(Duration::from_secs(10), |req| match text {
                Some(text) => ClientMsg::WriteDoc { req, path, text },
                None => ClientMsg::ReadDoc { req, path },
            })
            .await?;
        match msg {
            DaemonMsg::Doc { text, revision, .. } => Ok((text, revision)),
            other => Err(unexpected(&other)),
        }
    }

    pub async fn plan_revisions(
        &self,
        folder: PathBuf,
    ) -> Result<Vec<hex_protocol::PlanRevision>, String> {
        match self
            .request(Duration::from_secs(10), |req| ClientMsg::PlanRevisions {
                req,
                folder,
            })
            .await?
        {
            DaemonMsg::PlanRevisions { revisions, .. } => Ok(revisions),
            other => Err(unexpected(&other)),
        }
    }

    /// Hand a session's work to another tool; returns the new session.
    pub async fn handover(
        &self,
        session: SessionId,
        tool: Option<String>,
    ) -> Result<SessionInfo, String> {
        match self
            .request(Duration::from_secs(60), |req| ClientMsg::Handover {
                req,
                session,
                tool,
            })
            .await?
        {
            DaemonMsg::Spawned { session, .. } => Ok(session),
            other => Err(unexpected(&other)),
        }
    }

    /// Where new work would start (see `ClientMsg::Route`).
    pub async fn route(
        &self,
        teams: bool,
        from: Option<String>,
    ) -> Result<hex_protocol::RouteInfo, String> {
        match self
            .request(Duration::from_secs(10), |req| ClientMsg::Route {
                req,
                teams,
                from,
            })
            .await?
        {
            DaemonMsg::Routed { route, .. } => Ok(route),
            other => Err(unexpected(&other)),
        }
    }

    /// Model providers and their models.
    pub async fn providers(&self) -> Result<Vec<hex_protocol::ProviderInfo>, String> {
        match self
            .request(Duration::from_secs(10), |req| ClientMsg::ListProviders {
                req,
            })
            .await?
        {
            DaemonMsg::Providers { providers, .. } => Ok(providers),
            other => Err(unexpected(&other)),
        }
    }

    /// The agents, built-in and the user's.
    pub async fn agents(&self) -> Result<Vec<hex_protocol::AgentInfo>, String> {
        match self
            .request(Duration::from_secs(10), |req| ClientMsg::ListAgents { req })
            .await?
        {
            DaemonMsg::Agents { agents, .. } => Ok(agents),
            other => Err(unexpected(&other)),
        }
    }

    /// Change an agent (`None`: back to hex's own / remove the user's).
    pub async fn save_agent(
        &self,
        name: String,
        def: Option<hex_protocol::AgentDef>,
    ) -> Result<Vec<hex_protocol::AgentInfo>, String> {
        match self
            .request(Duration::from_secs(10), |req| ClientMsg::SaveAgent {
                req,
                name,
                def,
            })
            .await?
        {
            DaemonMsg::Agents { agents, .. } => Ok(agents),
            other => Err(unexpected(&other)),
        }
    }

    pub async fn end_sessions(&self, sessions: Vec<hex_protocol::SessionId>) -> Result<(), String> {
        match self
            .request(Duration::from_secs(10), |req| ClientMsg::EndSessions {
                req,
                sessions,
            })
            .await?
        {
            DaemonMsg::Done { .. } => Ok(()),
            other => Err(unexpected(&other)),
        }
    }

    pub async fn remove_work(&self, work: String) -> Result<(), String> {
        match self
            .request(Duration::from_secs(10), |req| ClientMsg::RemoveWork {
                req,
                work,
            })
            .await?
        {
            DaemonMsg::Done { .. } => Ok(()),
            other => Err(unexpected(&other)),
        }
    }

    pub async fn save_spell(
        &self,
        name: String,
        spell: Option<hex_protocol::SpellEdit>,
    ) -> Result<Vec<hex_protocol::SpellInfo>, String> {
        match self
            .request(Duration::from_secs(10), |req| ClientMsg::SaveSpell {
                req,
                name,
                spell,
            })
            .await?
        {
            DaemonMsg::Spells { spells, .. } => Ok(spells),
            other => Err(unexpected(&other)),
        }
    }

    pub async fn read_plan(&self, folder: PathBuf, revision: u32) -> Result<String, String> {
        match self
            .request(Duration::from_secs(10), |req| ClientMsg::ReadPlan {
                req,
                folder,
                revision,
            })
            .await?
        {
            DaemonMsg::Doc { text, .. } => Ok(text),
            other => Err(unexpected(&other)),
        }
    }

    pub async fn build_from_plan(
        &self,
        folder: PathBuf,
        revision: Option<u32>,
        spell: Option<String>,
        branch: Option<String>,
    ) -> Result<SessionInfo, String> {
        match self
            .request(Duration::from_secs(30), |req| ClientMsg::BuildFromPlan {
                req,
                folder,
                revision,
                spell,
                team: None,
                branch,
            })
            .await?
        {
            DaemonMsg::Spawned { session, .. } => Ok(session),
            other => Err(unexpected(&other)),
        }
    }

    /// Build a piece of work that's ready (ends its planner).
    pub async fn build_work(
        &self,
        work: String,
        verify: Option<bool>,
        spell: Option<String>,
        branch: Option<String>,
    ) -> Result<SessionInfo, String> {
        match self
            .request(Duration::from_secs(30), |req| ClientMsg::BuildWork {
                req,
                work,
                verify,
                spell,
                branch,
            })
            .await?
        {
            DaemonMsg::Spawned { session, .. } => Ok(session),
            other => Err(unexpected(&other)),
        }
    }

    /// Type `text` into a session for the user.
    pub async fn send_text(&self, session: SessionId, text: String) -> Result<(), String> {
        match self
            .request(Duration::from_secs(10), |req| ClientMsg::SendText {
                req,
                session,
                text,
            })
            .await?
        {
            DaemonMsg::Done { .. } => Ok(()),
            other => Err(unexpected(&other)),
        }
    }

    /// Allow or refuse a pending approval.
    pub fn approve(
        &self,
        id: u64,
        allow: bool,
        choices: std::collections::BTreeMap<String, bool>,
        reason: Option<String>,
    ) -> Result<(), String> {
        self.send(ClientMsg::Approve {
            id,
            allow,
            choices,
            reason,
        })
    }

    /// Ask hexd to read every tool's plan limits now.
    pub fn refresh_limits(&self) -> Result<(), String> {
        self.send(ClientMsg::RefreshLimits)
    }

    pub fn claude_stop(&self) {
        let _ = self.send(ClientMsg::AgentStop);
    }

    /// The sessions as last reported by hexd.
    pub fn sessions(&self) -> Vec<SessionInfo> {
        self.shared.sessions.lock().values().cloned().collect()
    }

    pub async fn get_instructions(
        &self,
        cwd: PathBuf,
        tool: Option<String>,
    ) -> Result<Instructions, String> {
        match self
            .request(Duration::from_secs(10), |req| ClientMsg::GetInstructions {
                req,
                cwd,
                tool,
            })
            .await?
        {
            DaemonMsg::Instructions { instructions, .. } => Ok(instructions),
            other => Err(unexpected(&other)),
        }
    }

    pub async fn create_instructions(
        &self,
        dir: PathBuf,
        name: Option<String>,
    ) -> Result<PathBuf, String> {
        match self
            .request(Duration::from_secs(10), |req| {
                ClientMsg::CreateInstructions { req, dir, name }
            })
            .await?
        {
            DaemonMsg::Created { path, .. } => Ok(path),
            other => Err(unexpected(&other)),
        }
    }

    pub async fn get_repo(&self, path: PathBuf) -> Result<RepoDetails, String> {
        match self
            .request(Duration::from_secs(10), |req| ClientMsg::GetRepo {
                req,
                path,
            })
            .await?
        {
            DaemonMsg::Repo { repo, .. } => Ok(repo),
            other => Err(unexpected(&other)),
        }
    }

    /// Turn hex's git workflow on or off for a repo; its details after.
    pub async fn set_git_workflow(&self, path: PathBuf, on: bool) -> Result<RepoDetails, String> {
        match self
            .request(Duration::from_secs(30), |req| ClientMsg::SetGitWorkflow {
                req,
                path,
                on,
            })
            .await?
        {
            DaemonMsg::Repo { repo, .. } => Ok(repo),
            other => Err(unexpected(&other)),
        }
    }

    /// Publish a built piece of work (checks, push, PR); can take minutes.
    pub async fn publish_work(&self, work: String) -> Result<(), String> {
        match self
            .request(Duration::from_secs(20 * 60), |req| ClientMsg::PublishWork {
                req,
                work,
            })
            .await?
        {
            DaemonMsg::Done { .. } => Ok(()),
            other => Err(unexpected(&other)),
        }
    }

    /// A shell in a session's sandbox, as a session of its own.
    pub async fn sandbox_shell(&self, session: SessionId) -> Result<SessionInfo, String> {
        match self
            .request(Duration::from_secs(10), |req| ClientMsg::SandboxShell {
                req,
                session,
            })
            .await?
        {
            DaemonMsg::Spawned { session, .. } => Ok(session),
            other => Err(unexpected(&other)),
        }
    }

    /// Whether sessions can run in Docker sandboxes, or why not.
    pub async fn sandbox_status(&self) -> Result<SandboxReadiness, String> {
        match self
            .request(Duration::from_secs(45), |req| ClientMsg::SandboxStatus {
                req,
            })
            .await?
        {
            DaemonMsg::SandboxStatus {
                ready,
                note,
                cloud_ready,
                cloud_note,
                ..
            } => Ok(SandboxReadiness {
                ready,
                note,
                cloud_ready,
                cloud_note,
            }),
            other => Err(unexpected(&other)),
        }
    }

    /// Every Docker sandbox, here and in Docker's cloud.
    pub async fn list_sandboxes(&self) -> Result<SandboxList, String> {
        match self
            .request(Duration::from_secs(75), |req| ClientMsg::ListSandboxes {
                req,
            })
            .await?
        {
            DaemonMsg::Sandboxes {
                sandboxes, notes, ..
            } => Ok(SandboxList { sandboxes, notes }),
            other => Err(unexpected(&other)),
        }
    }

    /// The kits a new local sandbox for `folder` would start with.
    pub async fn sandbox_kits(
        &self,
        folder: PathBuf,
    ) -> Result<Vec<hex_protocol::KitLayer>, String> {
        match self
            .request(Duration::from_secs(30), |req| ClientMsg::SandboxKits {
                req,
                folder,
            })
            .await?
        {
            DaemonMsg::SandboxKits { kits, .. } => Ok(kits),
            other => Err(unexpected(&other)),
        }
    }

    /// Stop or remove a sandbox no running session uses.
    pub async fn sandbox_action(
        &self,
        name: String,
        cloud: bool,
        action: hex_protocol::SandboxAction,
    ) -> Result<(), String> {
        match self
            .request(Duration::from_secs(300), |req| ClientMsg::SandboxAction {
                req,
                name,
                cloud,
                action,
            })
            .await?
        {
            DaemonMsg::Done { .. } => Ok(()),
            other => Err(unexpected(&other)),
        }
    }

    /// Bring a cloud session's commits into its worktree here.
    pub async fn take_cloud_commits(&self, session: SessionId) -> Result<(), String> {
        match self
            .request(Duration::from_secs(60), |req| ClientMsg::TakeCloudCommits {
                req,
                session,
            })
            .await?
        {
            DaemonMsg::Done { .. } => Ok(()),
            other => Err(unexpected(&other)),
        }
    }

    pub async fn create_worktree(
        &self,
        repo: PathBuf,
        branch: String,
        new_branch: bool,
    ) -> Result<PathBuf, String> {
        let msg = self
            .request(Duration::from_secs(60), |req| ClientMsg::CreateWorktree {
                req,
                repo,
                branch,
                new_branch,
            })
            .await?;
        match msg {
            DaemonMsg::WorktreeReady { path, .. } => Ok(path),
            other => Err(unexpected(&other)),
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

    pub fn keep_awake(&self, session: SessionId, on: bool) -> Result<(), String> {
        self.send(ClientMsg::KeepAwake { session, on })
    }

    pub fn kill(&self, session: SessionId) -> Result<(), String> {
        self.send(ClientMsg::Kill { session })
    }

    /// Ask hexd to exit; the reconnect loop starts a fresh one.
    pub fn shutdown(&self) -> Result<(), String> {
        self.send(ClientMsg::Shutdown)
    }

    /// Ask hexd to replace itself with `hexd` (none: its own program).
    pub fn restart(&self, hexd: Option<String>) -> Result<(), String> {
        self.send(ClientMsg::Restart { hexd })
    }
}

/// Whether this window starts hexd itself (`HEX_SPAWN_DAEMON=0` says no).
pub fn may_spawn() -> bool {
    std::env::var(ENV_SPAWN_DAEMON).map_or(true, |v| v != "0")
}

/// Connect, serve, and reconnect forever.
async fn supervise(
    app: AppHandle,
    shared: Arc<Shared>,
    mut rx: mpsc::UnboundedReceiver<ClientMsg>,
) {
    let may_spawn = may_spawn();
    let mut last_spawn: Option<Instant> = None;
    let mut backoff = BACKOFF_MIN;

    loop {
        let (reader, writer) = match transport::connect().await {
            Ok(conn) => conn,
            Err(_) => {
                if may_spawn && last_spawn.is_none_or(|t| t.elapsed() >= SPAWN_COOLDOWN) {
                    last_spawn = Some(Instant::now());
                    if let Err(e) = spawn_daemon() {
                        eprintln!("hex: {e:#}");
                    }
                }
                // Anything queued while offline is stale (keystrokes, resizes).
                while rx.try_recv().is_ok() {}
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(BACKOFF_MAX);
                continue;
            }
        };
        backoff = BACKOFF_MIN;
        last_spawn = None;

        // Outputs are re-registered by the frontend when it re-attaches.
        shared.outputs.lock().clear();
        shared.connections.fetch_add(1, Ordering::SeqCst);
        shared.connected.store(true, Ordering::SeqCst);
        let _ = app.emit(DAEMON_EVENT, json!({ "type": "connected" }));

        serve(&app, &shared, &mut rx, reader, writer).await;

        shared.connected.store(false, Ordering::SeqCst);
        for (_, done) in shared.pending.lock().drain() {
            let _ = done.send(Err("daemon disconnected".into()));
        }
        let _ = app.emit(DAEMON_EVENT, json!({ "type": "disconnected" }));
    }
}

/// Pump one connection until either direction fails.
async fn serve(
    app: &AppHandle,
    shared: &Shared,
    rx: &mut mpsc::UnboundedReceiver<ClientMsg>,
    mut reader: transport::Reader,
    mut writer: transport::Writer,
) {
    let hello = ClientMsg::Hello {
        client: "hex-gui".into(),
        version: PROTOCOL_VERSION,
    };
    for msg in [
        hello,
        ClientMsg::ListSpells,
        ClientMsg::ListSessions,
        ClientMsg::GetWorkspace,
    ] {
        let Ok(bytes) = transport::encode(&msg) else {
            return;
        };
        if writer.send(bytes).await.is_err() {
            return;
        }
    }

    let outgoing = async {
        while let Some(msg) = rx.recv().await {
            match transport::encode(&msg) {
                Ok(bytes) => {
                    if writer.send(bytes).await.is_err() {
                        return;
                    }
                }
                Err(e) => eprintln!("hex: encode failed: {e}"),
            }
        }
    };
    let incoming = async {
        while let Some(Ok(frame)) = reader.next().await {
            match transport::decode::<DaemonMsg>(&frame) {
                Ok(msg) => shared.dispatch(app, msg),
                Err(e) => eprintln!("hex: bad daemon message: {e}"),
            }
        }
    };
    tokio::select! {
        () = outgoing => {}
        () = incoming => {}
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
            DaemonMsg::AgentEvent { event, .. } => {
                if let Ok(event) = serde_json::from_str::<serde_json::Value>(&event) {
                    let _ = app.emit(crate::assistant::EVENT, event);
                }
            }
            reply
                if reply
                    .req()
                    .is_some_and(|r| self.pending.lock().contains_key(&r)) =>
            {
                let req = reply.req().unwrap_or_default();
                if let Some(done) = self.pending.lock().remove(&req) {
                    let _ = done.send(match reply {
                        DaemonMsg::Error { message, .. } => Err(message),
                        ok => Ok(ok),
                    });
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

/// The hexd binary to run: the one shipped beside this executable, else
/// `hexd` on PATH.
///
/// An AppImage's files vanish when the app exits (its mount goes away), but
/// hexd must outlive the window, so from an AppImage we run a copy kept in
/// the data folder, one per build.
pub fn hexd_path() -> PathBuf {
    let exe = if cfg!(windows) { "hexd.exe" } else { "hexd" };
    let Some(bundled) = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|dir| dir.join(exe)))
        .filter(|p| p.exists())
    else {
        return exe.into();
    };
    if std::env::var_os("APPIMAGE").is_none() {
        return bundled;
    }
    let Some(dir) = dirs::data_local_dir().map(|d| d.join("hex/bin").join(hex_protocol::BUILD))
    else {
        return bundled;
    };
    let copy = dir.join(exe);
    if copy.exists() {
        return copy;
    }
    // Copy then rename, so a half-written binary is never run.
    let copied = std::fs::create_dir_all(&dir).and_then(|_| {
        let tmp = dir.join(format!("{exe}.tmp"));
        std::fs::copy(&bundled, &tmp)?;
        std::fs::rename(&tmp, &copy)
    });
    match copied {
        Ok(()) => copy,
        Err(e) => {
            eprintln!("hex: couldn't copy hexd out of the AppImage: {e}");
            bundled
        }
    }
}

/// Start hexd detached from this process so it outlives the GUI.
pub fn spawn_daemon() -> anyhow::Result<()> {
    let path = hexd_path();

    let log = dirs::data_local_dir()
        .map(|d| d.join(hex_protocol::profile::named("hex")))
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
    // hexd outlives an AppImage, and so must not inherit its library paths.
    hex_protocol::appimage::clean_command(&mut cmd);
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
    let mut child = cmd
        .spawn()
        .with_context(|| format!("starting {}", path.display()))?;
    // Reap it if it exits while we're alive (e.g. another hexd already won).
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

fn unexpected(msg: &DaemonMsg) -> String {
    format!("unexpected reply from the daemon: {msg:?}")
}

/// Every Docker sandbox; `notes` say what couldn't be listed.
#[derive(Debug, Clone, serde::Serialize)]
pub struct SandboxList {
    pub sandboxes: Vec<hex_protocol::SandboxEntry>,
    pub notes: Vec<String>,
}

/// Whether sessions can run in Docker sandboxes, here and in Docker's
/// cloud, or why not.
#[derive(Debug, Clone, serde::Serialize)]
pub struct SandboxReadiness {
    pub ready: bool,
    pub note: Option<String>,
    pub cloud_ready: bool,
    pub cloud_note: Option<String>,
}
