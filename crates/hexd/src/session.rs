use crate::{
    activity, hooks, osc, repo,
    spells::{Adapter, Launch, Spell},
    vt,
};
use bytes::Bytes;
use hex_protocol::{
    AgentState, DaemonMsg, ENV_SESSION_ID, ENV_SOCKET, Runtime, SessionId, SessionInfo,
    SpawnRequest,
};
use parking_lot::Mutex;
use portable_pty::{ChildKiller, CommandBuilder, MasterPty, PtySize, native_pty_system};
use std::sync::atomic::Ordering;
use std::{
    io::{self, Read, Write},
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::sync::broadcast;

/// How many rows at the bottom of a screen to look at for a limit stop.
const SCREEN_TAIL: usize = 16;

/// How much input may wait for a program that isn't reading it.
const MAX_QUEUED_INPUT: usize = 4 * 1024 * 1024;

/// Everything written to a session's terminal goes through here, to a thread
/// of its own. Writing to a PTY blocks once the program's input is full (it
/// isn't reading: a long command, a stopped job), and that must not hold up a
/// client's connection or the thread that reads the program's output, which
/// would then stop draining it and wedge the program for good.
struct InputQueue {
    tx: std::sync::mpsc::Sender<Vec<u8>>,
    queued: Arc<std::sync::atomic::AtomicUsize>,
}

impl InputQueue {
    fn start(name: String, mut writer: Box<dyn Write + Send>) -> io::Result<Self> {
        let (tx, rx) = std::sync::mpsc::channel::<Vec<u8>>();
        let queued = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counted = queued.clone();
        std::thread::Builder::new().name(name).spawn(move || {
            while let Ok(data) = rx.recv() {
                let result = writer.write_all(&data).and_then(|()| writer.flush());
                counted.fetch_sub(data.len(), Ordering::SeqCst);
                if let Err(e) = result {
                    tracing::debug!("writing to a session: {e}");
                    break;
                }
            }
        })?;
        Ok(Self { tx, queued })
    }

    /// Queue `data`. Fails if the program has stopped reading and a lot is
    /// already waiting, or if it has gone.
    fn send(&self, data: &[u8]) -> io::Result<()> {
        if self.queued.fetch_add(data.len(), Ordering::SeqCst) + data.len() > MAX_QUEUED_INPUT {
            self.queued.fetch_sub(data.len(), Ordering::SeqCst);
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "the program isn't reading its input",
            ));
        }
        self.tx.send(data.to_vec()).map_err(|_| {
            self.queued.fetch_sub(data.len(), Ordering::SeqCst);
            io::Error::from(io::ErrorKind::BrokenPipe)
        })
    }
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or_default()
}

pub struct Session {
    info: Mutex<SessionInfo>,
    /// hex's own MCP tools this session was started with (a team's, a
    /// checker's); hexd runs no others for it.
    hex_tools: Mutex<&'static [&'static str]>,
    input: InputQueue,
    master: Mutex<Box<dyn MasterPty + Send>>,
    killer: Mutex<Box<dyn ChildKiller + Send + Sync>>,
    /// Guesses state from output, for agents that don't report it.
    heuristic: Option<activity::Heuristic>,
    activity: Mutex<activity::Activity>,
    started: std::time::Instant,
    /// What's on screen and in scrollback, for attach snapshots and search.
    screen: Mutex<vt::Screen>,
    /// The child process (for Claude, its `sessions/<pid>.json`).
    pid: Option<u32>,
    /// The tool it runs, if hex has an adapter for it.
    tool: Option<&'static dyn crate::adapters::Tool>,
    /// Follows its conversation's transcript, where its tool keeps one.
    usage: Mutex<Option<Box<dyn crate::adapters::Tracker>>>,
    /// The agent's transcript, once found (Claude Code).
    transcript: Mutex<Option<std::path::PathBuf>>,
    /// The folder the agent is in, when it has moved from the one it was
    /// started in (Claude Code's worktrees): its transcript is kept under
    /// that folder's project, and it resumes from there.
    agent_cwd: Mutex<Option<std::path::PathBuf>>,
    /// Model and effort it was started with (kept for restore; the first
    /// prompt isn't).
    options: crate::spells::Options,
    output: broadcast::Sender<Bytes>,
    events: broadcast::Sender<DaemonMsg>,
    /// Removed by the user: its exit isn't announced (it's already gone
    /// from every client).
    forgotten: std::sync::atomic::AtomicBool,
    /// Its Docker sandbox, and where its conversation folders are on this
    /// machine (docs/SANDBOX.md).
    sandbox: Option<(String, std::path::PathBuf)>,
    /// That sandbox is in Docker's cloud.
    cloud: bool,
    /// For a sandbox: the commit its checkout was on when last looked at.
    head: Mutex<Option<String>>,
    /// A push of a sandbox's commits is running (see `push_from_sandbox`).
    pushing: Arc<std::sync::atomic::AtomicBool>,
    /// When something was last typed into it, or it last printed (Unix
    /// ms), for pausing an idle cloud session.
    last_input_ms: std::sync::atomic::AtomicU64,
    last_output_ms: std::sync::atomic::AtomicU64,
    /// Its cloud sandbox is being paused.
    pausing: std::sync::atomic::AtomicBool,
}

/// Which session a spawn creates: a new one, or one coming back after a
/// restart (same id, maybe continuing the agent's conversation).
pub struct Start {
    pub id: SessionId,
    pub resume: Option<String>,
    /// hex's MCP tools it may call, beyond a team's (which any session
    /// started as a team gets): a checker's `save_review`.
    pub hex_tools: &'static [&'static str],
}

impl Start {
    pub fn new() -> Self {
        Self {
            id: SessionId::new(),
            resume: None,
            hex_tools: &[],
        }
    }
}

impl Session {
    pub fn spawn(
        spell: &Spell,
        req: SpawnRequest,
        start: Start,
        extra: Vec<String>,
        socket_addr: &str,
        events: broadcast::Sender<DaemonMsg>,
    ) -> anyhow::Result<Arc<Self>> {
        let id = start.id;
        let req_team = req.team.is_some();
        let pty = native_pty_system().openpty(PtySize {
            rows: req.rows.max(1),
            cols: req.cols.max(1),
            pixel_width: 0,
            pixel_height: 0,
        })?;

        let id_text = id.to_string();
        let launch = match &start.resume {
            Some(conversation) => Launch::Resume { id: conversation },
            None => Launch::New { id: &id_text },
        };
        // When we pick the agent's conversation id, we know it from the start.
        let agent_session_id = (!spell.launch_args(launch).is_empty())
            .then(|| start.resume.clone().unwrap_or_else(|| id_text.clone()));
        let mut options = crate::spells::Options::of(&req);
        let mut extra = extra;
        // hex's git workflow: its conventions, for an agent in a repo
        // that has it on.
        if let Some(tool) = spell.tool()
            && let Some(text) = crate::gitflow::workflow_text(req.cwd.as_deref())
        {
            tool.add_instructions(&mut extra, &text);
        }
        options.extra = extra;
        let coauthor = crate::gitflow::coauthor(spell.tool().map(|t| t.id()), req.model.as_deref());
        let cloud = req.runtime == Runtime::Cloud;
        let (mut cmd, cwd, sandbox) = if matches!(req.runtime, Runtime::Sandbox | Runtime::Cloud) {
            // A team reaches hexd's tools through sbx's MCP gateway on this
            // machine; not yet from Docker's cloud, nor checkers
            // (docs/SANDBOX.md).
            if cloud && (req_team || !start.hex_tools.is_empty()) {
                anyhow::bail!(
                    "teams run on this machine or in a local sandbox for now, not in Docker's cloud"
                );
            }
            let cwd = req
                .cwd
                .clone()
                .ok_or_else(|| anyhow::anyhow!("a sandboxed session needs a folder"))?;
            let mut env = vec![(ENV_SESSION_ID.to_owned(), id.to_string())];
            if let Some(c) = coauthor {
                env.push((hex_git::hook::ENV_COAUTHOR.to_owned(), c));
            }
            let p = crate::sandbox::prepare(
                spell,
                crate::sandbox::Request {
                    id,
                    cwd: &cwd,
                    launch,
                    options: &options,
                    env,
                    size: (req.cols, req.rows),
                    cloud,
                    cloud_size: req.cloud_size.as_deref(),
                    // hex's tools it may call: a team's, or a checker's.
                    tools: if req_team {
                        Some(("--team", socket_addr))
                    } else if !start.hex_tools.is_empty() {
                        Some(("--review", socket_addr))
                    } else {
                        None
                    },
                },
            )?;
            let mut cmd = CommandBuilder::new(crate::adapters::hexd_exe()?);
            cmd.arg("sandbox-run");
            cmd.cwd(&cwd);
            cmd.env(crate::sandbox::ENV_PLAN, &p.plan);
            if let Some(key) = &p.key {
                cmd.env(crate::sandbox::ENV_KEY, key);
            }
            (cmd, Some(cwd), Some((p.name, p.home)))
        } else {
            let mut cmd = spell.command(launch, &options)?;
            let cwd = req.cwd.clone().or_else(dirs::home_dir);
            if let Some(cwd) = &cwd {
                cmd.cwd(cwd);
            }
            for (k, v) in crate::gitflow::session_env(req.cwd.as_deref(), coauthor) {
                cmd.env(k, v);
            }
            cmd.env(ENV_SESSION_ID, id.to_string());
            cmd.env(ENV_SOCKET, socket_addr);
            (cmd, cwd, None)
        };
        cmd.env("TERM", "xterm-256color");
        cmd.env("COLORTERM", "truecolor");
        cmd.env("TERM_PROGRAM", "hex");
        cmd.env("TERM_PROGRAM_VERSION", env!("CARGO_PKG_VERSION"));

        let mut child = pty.slave.spawn_command(cmd)?;
        drop(pty.slave);
        let reader = pty.master.try_clone_reader()?;
        let writer = pty.master.take_writer()?;
        let input = InputQueue::start(format!("pty-write-{id}"), writer)?;
        let killer = child.clone_killer();
        let pid = child.process_id();

        let now = now_ms();
        let repo = cwd.as_deref().and_then(repo::detect);
        let state = match spell.adapter() {
            Adapter::None => AgentState::Untracked,
            Adapter::ClaudeHooks | Adapter::Activity => AgentState::Starting,
        };
        let info = SessionInfo {
            sandbox: sandbox.as_ref().map(|(name, _)| name.clone()),
            cloud: cloud && sandbox.is_some(),
            paused: false,
            keep_awake: false,
            id,
            spell: spell.name.clone(),
            title: spell.name.clone(),
            cwd,
            state,
            state_since_ms: now,
            last_activity_ms: None,
            agent_session_id,
            created_ms: now,
            repo,
            usage: None,
            name: None,
            summary: None,
            work: None,
            limit: None,
        };

        let (output, _) = broadcast::channel(1024);
        let session = Arc::new(Self {
            options: crate::spells::Options {
                prompt: None,
                extra: Vec::new(),
                ..options
            },
            info: Mutex::new(info),
            // Set before the program can call back: it starts right away.
            hex_tools: Mutex::new(if req_team {
                hex_protocol::assistant::TEAM_TOOLS
            } else {
                start.hex_tools
            }),
            input,
            master: Mutex::new(pty.master),
            killer: Mutex::new(killer),
            screen: Mutex::new(vt::Screen::new(req.cols, req.rows)),
            heuristic: spell.heuristic(),
            activity: Mutex::default(),
            started: std::time::Instant::now(),
            pid,
            tool: spell.tool(),
            usage: Mutex::default(),
            transcript: Mutex::default(),
            agent_cwd: Mutex::default(),
            output,
            events,
            forgotten: Default::default(),
            cloud: cloud && sandbox.is_some(),
            sandbox,
            head: Mutex::default(),
            pushing: Arc::default(),
            last_input_ms: now.into(),
            last_output_ms: now.into(),
            pausing: Default::default(),
        });

        let s = session.clone();
        std::thread::Builder::new()
            .name(format!("pty-read-{id}"))
            .spawn(move || s.read_loop(reader))?;

        let s = session.clone();
        std::thread::Builder::new()
            .name(format!("pty-wait-{id}"))
            .spawn(move || {
                let code = child.wait().ok().map(|st| st.exit_code() as i32);
                tracing::info!(%id, ?code, "session exited");
                s.set_state(AgentState::Exited { code });
                let forgotten = s.forgotten.load(std::sync::atomic::Ordering::SeqCst);
                if !forgotten {
                    let _ = s
                        .events
                        .send(DaemonMsg::SessionUpdated { session: s.info() });
                }
                // Its sandbox goes with it: stopped (kept for a resume), or
                // removed with the session.
                if let Some((name, _)) = &s.sandbox {
                    if forgotten {
                        crate::sandbox::remove(name);
                    } else {
                        crate::sandbox::stop(name);
                    }
                }
            })?;

        Ok(session)
    }

    fn read_loop(&self, mut reader: Box<dyn Read + Send>) {
        let mut buf = vec![0u8; 16 * 1024];
        let mut scanner = osc::Scanner::default();
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    // Before the GUI sees it: our probe answer must beat the
                    // attached terminal's reply to the probe's DA1 sentinel.
                    for event in scanner.feed(&buf[..n]) {
                        self.on_program_status(event);
                    }
                    let chunk = Bytes::copy_from_slice(&buf[..n]);
                    // Hold the screen lock while broadcasting so `subscribe`
                    // sees each chunk exactly once (in the snapshot or the stream).
                    {
                        let mut screen = self.screen.lock();
                        screen.feed(&chunk);
                        let _ = self.output.send(chunk);
                    }
                    self.last_output_ms.store(now_ms(), Ordering::Relaxed);
                    self.note_output(n);
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
    }

    fn on_program_status(&self, event: osc::Event) {
        let status = match event {
            osc::Event::Probe => {
                if let Err(e) = self.write(osc::PROBE_REPLY) {
                    tracing::debug!("answering OSC 7501 probe: {e}");
                }
                return;
            }
            osc::Event::Status(status) => status,
        };
        // It reports its own state: stop guessing.
        self.activity.lock().reports_itself = true;
        let changed = {
            let mut info = self.info.lock();
            if matches!(info.state, AgentState::Exited { .. }) {
                return;
            }
            let before = info.clone();
            let now = now_ms();
            if status.is_activity() {
                info.last_activity_ms = Some(now);
            }
            if let Some(title) = &status.title {
                info.title.clone_from(title);
            }
            if let Some(state) = status.agent_state()
                && info.state != state
            {
                info.state = state;
                info.state_since_ms = now;
            }
            *info != before
        };
        if changed {
            let _ = self.events.send(DaemonMsg::SessionUpdated {
                session: self.info(),
            });
        }
    }

    /// Scrollback snapshot plus a live receiver, with no gap or overlap.
    pub fn subscribe(&self) -> (Vec<u8>, broadcast::Receiver<Bytes>) {
        let screen = self.screen.lock();
        let rx = self.output.subscribe();
        (screen.snapshot(), rx)
    }

    pub fn transcript(&self) -> Option<std::path::PathBuf> {
        self.transcript.lock().clone()
    }

    /// Lines of output (wrapped rows joined), oldest first.
    pub fn text(&self) -> Vec<String> {
        let lines = self.screen.lock().lines();
        vt::logical(lines)
    }

    /// Model and effort it was started with.
    /// Where the agent is now, if it isn't where it started (see the field).
    pub fn agent_cwd(&self) -> Option<std::path::PathBuf> {
        self.agent_cwd.lock().clone()
    }

    pub fn options(&self) -> &crate::spells::Options {
        &self.options
    }

    /// The program reports its own state (OSC 7501 or hooks), so an idle
    /// state means it really is waiting for a prompt.
    pub fn reports_itself(&self) -> bool {
        self.activity.lock().reports_itself
    }

    /// The program asked for bracketed paste, so pasted text arrives as one
    /// block rather than line by line.
    pub fn bracketed_paste(&self) -> bool {
        self.screen.lock().bracketed_paste()
    }

    pub fn info(&self) -> SessionInfo {
        self.info.lock().clone()
    }

    /// Current terminal size (cols, rows).
    pub fn size(&self) -> (u16, u16) {
        self.master
            .lock()
            .get_size()
            .map(|s| (s.cols, s.rows))
            .unwrap_or((80, 24))
    }

    pub fn is_exited(&self) -> bool {
        matches!(self.info.lock().state, AgentState::Exited { .. })
    }

    /// Tag the session with its piece of work and role, and announce it.
    pub fn tool(&self) -> Option<&'static dyn crate::adapters::Tool> {
        self.tool
    }

    pub fn tool_id(&self) -> Option<&'static str> {
        self.tool.map(|t| t.id())
    }

    /// Notice the agent stopping at a plan limit (its screen says so) or
    /// carrying on (it's working again). Returns whether that changed.
    pub fn check_limit(&self, limits: &crate::limits::Store) -> bool {
        let Some((tool, how)) = self.tool.and_then(|t| t.limits().map(|l| (t, l))) else {
            return false;
        };
        let state = self.info.lock().state.clone();
        let seen = match state {
            AgentState::Working | AgentState::Starting | AgentState::Exited { .. } => None,
            _ => how.stopped(&self.screen.lock().bottom(SCREEN_TAIL)),
        };
        let mut info = self.info.lock();
        match (seen, &info.limit) {
            (None, None) => false,
            // Still the same stop.
            (Some(s), Some(cur)) if s.message == cur.message => false,
            (Some(s), _) => {
                drop(info);
                let stop = limits.stop(tool, s);
                self.info.lock().limit = Some(stop);
                true
            }
            (None, Some(_)) => {
                info.limit = None;
                true
            }
        }
    }

    pub fn allows(&self, tool: &str) -> bool {
        self.hex_tools.lock().contains(&tool)
    }

    pub fn set_work(&self, tag: Option<hex_protocol::WorkTag>) {
        let info = {
            let mut info = self.info.lock();
            info.work = tag;
            info.clone()
        };
        let _ = self
            .events
            .send(DaemonMsg::SessionUpdated { session: info });
    }

    fn set_state(&self, state: AgentState) {
        let mut info = self.info.lock();
        if info.state != state {
            info.state = state;
            info.state_since_ms = now_ms();
        }
    }

    /// Output arrived: for guessed sessions, that means working.
    fn note_output(&self, bytes: usize) {
        if self.heuristic.is_none()
            || !self
                .activity
                .lock()
                .output(bytes, std::time::Instant::now())
        {
            return;
        }
        let changed = {
            let mut info = self.info.lock();
            if matches!(info.state, AgentState::Working | AgentState::Exited { .. }) {
                false
            } else {
                info.state = AgentState::Working;
                info.state_since_ms = now_ms();
                true
            }
        };
        if changed {
            let _ = self.events.send(DaemonMsg::SessionUpdated {
                session: self.info(),
            });
        }
    }

    /// For guessed sessions that went quiet: decide between waiting on you
    /// (a question at the bottom of the screen) and idle. Returns whether
    /// the state changed.
    pub fn settle(&self) -> bool {
        let Some(h) = &self.heuristic else {
            return false;
        };
        {
            let activity = self.activity.lock();
            if activity.reports_itself
                || !activity.quiet(self.started, h.idle_after, std::time::Instant::now())
            {
                return false;
            }
        }
        if !matches!(
            self.info.lock().state,
            AgentState::Working | AgentState::Starting
        ) {
            return false;
        }
        let lines: Vec<String> = self
            .screen
            .lock()
            .lines()
            .into_iter()
            .map(|l| l.text)
            .collect();
        let state = match h.question(&lines) {
            Some(question) => AgentState::NeedsAttention {
                reason: Some(question),
            },
            None => AgentState::Idle,
        };
        let mut info = self.info.lock();
        if !matches!(info.state, AgentState::Working | AgentState::Starting) {
            return false;
        }
        info.state = state;
        info.state_since_ms = now_ms();
        true
    }

    pub fn write(&self, data: &[u8]) -> io::Result<()> {
        self.activity.lock().input(std::time::Instant::now());
        self.last_input_ms.store(now_ms(), Ordering::Relaxed);
        // Paused: this key starts its sandbox again (`hexd sandbox-run`
        // waits for it).
        let resumed = {
            let mut info = self.info.lock();
            std::mem::replace(&mut info.paused, false)
        };
        if resumed {
            let _ = self.events.send(DaemonMsg::SessionUpdated {
                session: self.info(),
            });
        }
        self.input.send(data)
    }

    pub fn resize(&self, cols: u16, rows: u16) -> anyhow::Result<()> {
        self.screen.lock().resize(cols, rows);
        self.master.lock().resize(PtySize {
            rows: rows.max(1),
            cols: cols.max(1),
            pixel_width: 0,
            pixel_height: 0,
        })
    }

    pub fn kill(&self) -> io::Result<()> {
        self.killer.lock().kill()
    }

    /// End it if it's running and stop announcing it (it's being removed).
    pub fn end_quietly(&self) {
        self.forgotten
            .store(true, std::sync::atomic::Ordering::SeqCst);
        if !self.is_exited() {
            if let Err(e) = self.kill() {
                tracing::warn!(id = %self.info().id, "kill failed: {e}");
            }
        } else if let Some((name, _)) = self.sandbox.clone() {
            // Already ended (its sandbox stopped): remove it now.
            std::thread::spawn(move || crate::sandbox::remove(&name));
        }
    }

    /// For a session in a sandbox: push a commit it made, from here (it has
    /// no way to push; docs/SANDBOX.md). The push itself runs on its own
    /// thread; this only looks at the head.
    pub fn push_from_sandbox(&self) {
        // A cloud sandbox's commits come back by sync, not here.
        if self.sandbox.is_none() || self.cloud {
            return;
        }
        let Some(cwd) = self.info.lock().cwd.clone() else {
            return;
        };
        let Some(head) = crate::gitflow::head(&cwd) else {
            return;
        };
        let moved = {
            let mut seen = self.head.lock();
            match seen.as_ref() {
                // The first look only notes where it started.
                None => {
                    *seen = Some(head);
                    return;
                }
                Some(b) => *b != head,
            }
        };
        if !moved {
            return;
        }
        // The push is a network call that can be slow or stuck, and this runs
        // in the loop that tracks every session's usage: push on a thread of
        // its own, one at a time per session. A head that moved while a push
        // was running isn't noted yet, so the next look pushes it.
        if self
            .pushing
            .compare_exchange(
                false,
                true,
                std::sync::atomic::Ordering::SeqCst,
                std::sync::atomic::Ordering::SeqCst,
            )
            .is_err()
        {
            return;
        }
        *self.head.lock() = Some(head);
        let pushing = self.pushing.clone();
        let spawned = std::thread::Builder::new()
            .name("sandbox-push".into())
            .spawn(move || {
                hex_git::hook::push_for_sandbox(&cwd);
                pushing.store(false, std::sync::atomic::Ordering::SeqCst);
            });
        if spawned.is_err() {
            self.pushing
                .store(false, std::sync::atomic::Ordering::SeqCst);
        }
    }

    /// Where it runs.
    pub fn runtime(&self) -> Runtime {
        if self.cloud {
            Runtime::Cloud
        } else if self.sandbox.is_some() {
            Runtime::Sandbox
        } else {
            Runtime::Host
        }
    }

    /// A running cloud session: bring back its commits and transcripts.
    /// Blocks (sbx, git); call it off the async runtime.
    pub fn sync_cloud(&self) {
        if !self.cloud || self.is_exited() || self.is_paused() {
            return;
        }
        if let Some((name, _)) = &self.sandbox {
            crate::sandbox::sync_running(name);
        }
    }

    /// A cloud session that has sat idle for `limit_ms` (waiting on you, or
    /// no sign of work): bring back what it has and stop its sandbox until
    /// a key is typed. Blocks. `true` when it paused.
    pub fn pause_if_idle(&self, limit_ms: u64) -> bool {
        let Some(name) = self.cloud_sandbox().map(str::to_owned) else {
            return false;
        };
        let info = self.info();
        let quiet_since = match info.state {
            AgentState::Idle | AgentState::NeedsAttention { .. } => info.state_since_ms,
            // No state from it: its own output is the only sign of work.
            AgentState::Untracked => self.last_output_ms.load(Ordering::Relaxed),
            AgentState::Starting | AgentState::Working | AgentState::Exited { .. } => {
                return false;
            }
        };
        let quiet_since = [
            quiet_since,
            info.last_activity_ms.unwrap_or(0),
            info.usage.as_ref().map_or(0, |u| u.last_request_ms),
            self.last_input_ms.load(Ordering::Relaxed),
        ]
        .into_iter()
        .max()
        .unwrap_or(0);
        if info.paused || info.keep_awake || now_ms().saturating_sub(quiet_since) < limit_ms {
            return false;
        }
        // Something inside is still busy (a test or build the agent left
        // running, or one started in the sandbox's shell): not idle.
        if crate::cloud::busy(&name) {
            tracing::debug!(sandbox = %name, "idle, but busy inside: not pausing");
            return false;
        }
        if self.pausing.swap(true, Ordering::SeqCst) {
            return false;
        }
        tracing::info!(id = %info.id, sandbox = %name, "pausing an idle cloud session");
        let r = crate::sandbox::pause(&name, info.agent_session_id.as_deref());
        self.pausing.store(false, Ordering::SeqCst);
        if let Err(e) = r {
            tracing::warn!(sandbox = %name, "pausing it: {e}");
            return false;
        }
        {
            let mut i = self.info.lock();
            if matches!(i.state, AgentState::Exited { .. }) {
                return false;
            }
            i.paused = true;
        }
        let _ = self.events.send(DaemonMsg::SessionUpdated {
            session: self.info(),
        });
        true
    }

    /// Never pause it while idle (or let it pause again).
    pub fn set_keep_awake(&self, on: bool) {
        self.info.lock().keep_awake = on;
    }

    /// Paused while idle (its cloud sandbox stopped).
    pub fn is_paused(&self) -> bool {
        self.pausing.load(Ordering::SeqCst) || self.info.lock().paused
    }

    /// Its cloud sandbox's name, for a cloud session.
    pub fn cloud_sandbox(&self) -> Option<&str> {
        self.sandbox
            .as_ref()
            .filter(|_| self.cloud)
            .map(|(n, _)| n.as_str())
    }

    /// For a session in a sandbox: its conversation folders on this
    /// machine.
    pub fn home(&self) -> Option<&std::path::Path> {
        self.sandbox.as_ref().map(|(_, home)| home.as_path())
    }

    /// Apply a hook payload.
    pub fn apply_hook(&self, payload: &str) -> hooks::Outcome {
        let Ok(value) = serde_json::from_str(payload) else {
            tracing::debug!("ignoring non-JSON hook payload");
            return hooks::Outcome::default();
        };
        // Hooks report state: stop guessing.
        self.activity.lock().reports_itself = true;
        let mut info = self.info.lock();
        if matches!(info.state, AgentState::Exited { .. }) {
            return hooks::Outcome::default();
        }
        hooks::apply(&mut info, &value, now_ms())
    }

    /// Its tool's record of its conversations, if the tool keeps one.
    pub fn conversations(&self) -> Option<&'static dyn crate::adapters::Conversations> {
        self.tool.and_then(|t| t.conversations())
    }

    /// Every prompt and reply in its conversation, if its tool keeps one.
    pub fn messages(&self) -> Option<Vec<crate::adapters::Message>> {
        let path = self.transcript()?;
        Some(self.conversations()?.messages(&path))
    }

    /// Its messages containing `query`, newest first.
    pub fn search_conversation(
        &self,
        query: &str,
        limit: usize,
        who: (bool, bool),
    ) -> Vec<crate::adapters::Hit> {
        match (self.conversations(), self.transcript()) {
            (Some(c), Some(path)) => c.search(&path, query, limit, who),
            _ => Vec::new(),
        }
    }

    /// Follow its conversation and read new usage from its transcript
    /// (blocking file IO), where its tool keeps one. Returns whether the
    /// session changed.
    /// `taken`: conversations other sessions are on.
    pub fn refresh_usage(&self, taken: &[String]) -> bool {
        let Some(conversations) = self.conversations() else {
            return false;
        };
        let (cwd, known, since) = {
            let info = self.info.lock();
            if matches!(info.state, AgentState::Exited { .. }) {
                return false;
            }
            (
                info.cwd.clone(),
                info.agent_session_id.clone(),
                info.created_ms,
            )
        };
        let Some(cwd) = cwd else { return false };
        let home = self.home();
        // The agent may have moved on from the folder it started in (Claude
        // Code enters worktrees), taking its transcript with it. Follow it;
        // keep the last folder if the agent stops saying where it is.
        if home.is_none()
            && let Some(dir) = self
                .pid
                .and_then(|pid| conversations.live_cwd(pid))
                .filter(|d| d.is_dir())
        {
            *self.agent_cwd.lock() = (dir != cwd).then_some(dir);
        }
        let here = self.agent_cwd().unwrap_or_else(|| cwd.clone());
        // A process in a sandbox has another pid: keep the id hex chose.
        let live = match home {
            Some(_) => None,
            None => self.pid.and_then(|pid| conversations.live(pid)),
        };
        let Some(conversation) = live
            .or_else(|| known.clone())
            .or_else(|| conversations.discover(home, &cwd, since, taken))
        else {
            return false;
        };
        // The same conversation, and its transcript hasn't moved.
        let cached = (known.as_deref() == Some(&conversation))
            .then(|| self.transcript.lock().clone())
            .flatten()
            .filter(|p| p.is_file());
        let Some(path) = cached.or_else(|| conversations.transcript(home, &here, &conversation))
        else {
            return false;
        };
        // A sandbox writes these files: only a plain file inside its
        // folder, reached without links.
        if let Some(home) = home
            && !crate::adapters::confined(&path, home)
        {
            return false;
        }
        let (usage, name, summary) = {
            let mut tracker = self.usage.lock();
            let tracker = tracker.get_or_insert_with(|| conversations.tracker());
            let usage = tracker.poll(&path);
            (usage, tracker.name(), tracker.summary())
        };
        *self.transcript.lock() = Some(path);
        let mut info = self.info.lock();
        let changed = info.agent_session_id.as_deref() != Some(&conversation)
            || info.usage != usage
            || info.name != name
            || info.summary != summary;
        info.agent_session_id = Some(conversation);
        info.usage = usage;
        info.name = name;
        info.summary = summary;
        changed
    }

    /// Re-read the git branch/repo for the session's cwd (runs git, so call
    /// it off the async runtime). Returns whether it changed.
    pub fn refresh_repo(&self) -> bool {
        let Some(cwd) = self.info.lock().cwd.clone() else {
            return false;
        };
        let repo = repo::detect(&cwd);
        let mut info = self.info.lock();
        if info.repo == repo {
            return false;
        }
        info.repo = repo;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    /// A writer that blocks until told to go: a program not reading its input.
    struct Stuck(std::sync::mpsc::Receiver<()>);
    impl Write for Stuck {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let _ = self.0.recv();
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn input_to_a_program_that_isnt_reading_is_queued_then_refused() {
        let (go, gate) = std::sync::mpsc::channel();
        let queue = InputQueue::start("test-writer".into(), Box::new(Stuck(gate))).unwrap();
        let started = std::time::Instant::now();
        // The first write blocks the writer thread; the caller must not wait.
        queue.send(&[1; 1024]).unwrap();
        queue.send(&vec![2; MAX_QUEUED_INPUT - 2048]).unwrap();
        let full = queue.send(&[3; 4096]).unwrap_err();
        assert_eq!(full.kind(), io::ErrorKind::WouldBlock);
        assert!(started.elapsed() < Duration::from_secs(1), "send blocked");
        // Once the program reads again, room frees up.
        for _ in 0..4 {
            let _ = go.send(());
        }
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while queue.queued.load(Ordering::SeqCst) > 0 {
            assert!(std::time::Instant::now() < deadline, "never drained");
            std::thread::sleep(Duration::from_millis(10));
        }
        queue.send(&[4; 4096]).unwrap();
    }
}
