//! Handing a session's work to another tool (see docs/ROUTING.md): when
//! it stops at a plan limit, when its tool is near one, or when the user
//! asks. The new session starts in the same folder, slot, piece of work and
//! team, with a brief hex builds from files (no tokens spent on either
//! tool), and the old one ends. If the new one won't start, the old one is
//! resumed on its own conversation.

use crate::adapters::{Speaker, Tool};
use crate::daemon::Daemon;
use crate::routing;
use crate::session::{Session, Start, now_ms};
use hex_protocol::{
    AgentState, DaemonMsg, Layout, LimitKind, SessionId, SessionInfo, SpawnRequest, WorkInfo,
};
use std::{path::Path, sync::Arc, time::Duration};

/// Longest a user message, and the last reply, run in the brief.
const ASKED_CHARS: usize = 1500;
const REPLY_CHARS: usize = 3000;
/// How many of the latest user messages go in (besides the first).
const LATEST_ASKS: usize = 3;
const STATUS_LINES: usize = 40;
/// How long the old session gets to exit.
const EXIT_WAIT: Duration = Duration::from_secs(10);
/// A reset this close is worth waiting for rather than handing over.
const WAIT_FOR_MS: u64 = 30 * 60_000;

/// Why the work moves, for the brief.
pub enum Why {
    Limit(String),
    Asked,
}

fn cut(text: &str, max: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let head: String = text.chars().take(max).collect();
    format!("{head} […]")
}

fn quote(text: &str) -> String {
    text.lines()
        .map(|l| format!("> {l}"))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The new session's first prompt: what was asked, where it got to, what
/// changed, where the rest is. Built from files.
pub fn brief(
    from: &str,
    why: &Why,
    messages: &[crate::adapters::Message],
    transcript: Option<&Path>,
    work: Option<&WorkInfo>,
    status: Option<&str>,
) -> String {
    let mut out = format!(
        "You're taking over from a {from} session in this folder, which {}. Carry on from where it got to: don't redo work that's done, and check the current state before changing anything.\n",
        match why {
            Why::Limit(limit) => format!("stopped at {limit}"),
            Why::Asked => "the user moved to you".to_owned(),
        }
    );
    let asks: Vec<&str> = messages
        .iter()
        .filter(|m| m.role == Speaker::You && !m.text.trim().is_empty())
        .map(|m| m.text.as_str())
        .collect();
    if let Some(first) = asks.first() {
        out.push_str("\nWhat the user asked, in their words:\n\n");
        out.push_str(&quote(&cut(first, ASKED_CHARS)));
        out.push('\n');
        let later = &asks[1..];
        let skip = later.len().saturating_sub(LATEST_ASKS);
        if skip > 0 {
            out.push_str(&format!("\n({skip} more messages in between.)\n"));
        }
        for ask in &later[skip..] {
            out.push('\n');
            out.push_str(&quote(&cut(ask, ASKED_CHARS)));
            out.push('\n');
        }
    }
    if let Some(reply) = messages
        .iter()
        .rev()
        .find(|m| m.role == Speaker::Agent && !m.text.trim().is_empty())
    {
        out.push_str("\nWhere it got to (its last reply):\n\n");
        out.push_str(&quote(&cut(&reply.text, REPLY_CHARS)));
        out.push('\n');
    }
    if let Some(w) = work {
        let revision = w
            .plan
            .map(|n| format!(" (revision {n})"))
            .unwrap_or_default();
        out.push_str(&match w.stage {
            hex_protocol::Stage::Building | hex_protocol::Stage::Verifying => format!(
                "\nYou're building from PLAN.md{revision}. When the build is done, call finish_build.\n"
            ),
            _ => format!(
                "\nYou're planning: PLAN.md{revision} is the plan so far. Save changes to it with save_plan.\n"
            ),
        });
    }
    match status {
        Some(s) if s.trim().is_empty() => out.push_str("\nNothing is changed in git yet.\n"),
        Some(s) => {
            // Keep git's leading status column (" M", "??").
            let lines: Vec<&str> = s
                .trim_end()
                .lines()
                .filter(|l| !l.trim().is_empty())
                .collect();
            let more = lines.len().saturating_sub(STATUS_LINES);
            out.push_str("\nChanged so far (git status):\n\n");
            for l in lines.iter().take(STATUS_LINES) {
                out.push_str(&format!("    {l}\n"));
            }
            if more > 0 {
                out.push_str(&format!("    … and {more} more\n"));
            }
            out.push_str("\nRun `git diff` to see the changes.\n");
        }
        None => {}
    }
    if let Some(path) = transcript {
        out.push_str(&format!(
            "\nThe whole conversation is in {}, if you need more of it.\n",
            path.display()
        ));
    }
    out
}

/// Replace `old` with `new` wherever a pane shows it. Returns whether any
/// did.
fn repoint(layout: &mut Layout, old: SessionId, new: SessionId) -> bool {
    match layout {
        Layout::Pane { session, .. } => {
            if *session == Some(old) {
                *session = Some(new);
                true
            } else {
                false
            }
        }
        Layout::Split { children, .. } => {
            let mut any = false;
            for c in children {
                any |= repoint(c, old, new);
            }
            any
        }
    }
}

/// Swap session ids in a piece of work.
fn swap(w: &mut WorkInfo, old: SessionId, new: SessionId) {
    for slot in [&mut w.planner, &mut w.builder] {
        if *slot == Some(old) {
            *slot = Some(new);
        }
    }
}

/// A short line for a limit stop: "its 5h plan limit".
pub fn limit_words(kind: &LimitKind) -> String {
    match kind {
        LimitKind::Window { window: Some(w) } => format!("its {w} plan limit"),
        LimitKind::Window { window: None } => "its plan limit".into(),
        LimitKind::Model { model } => format!("its {model} limit"),
        LimitKind::Spend => "its spending limit".into(),
    }
}

impl Daemon {
    /// The tool to hand `info`'s work to: `to` if given, else the routing
    /// order's first other tool with room.
    fn handover_target(
        &self,
        info: &SessionInfo,
        team: bool,
        to: Option<&str>,
    ) -> Result<&'static dyn Tool, String> {
        let current = self.spells().get(&info.spell).and_then(|s| s.tool_id());
        if let Some(id) = to.filter(|t| !t.is_empty()) {
            let tool = crate::adapters::get(id).ok_or_else(|| format!("hex doesn't know {id}"))?;
            if Some(tool.id()) == current {
                return Err(format!("It's already on {}.", tool.name()));
            }
            if !self.spells().has_tool(id) {
                return Err(format!(
                    "{} isn't installed where hex can find it.",
                    tool.name()
                ));
            }
            return Ok(tool);
        }
        let need = routing::Need {
            role: routing::Role::Lead,
            can: if team {
                routing::Can::Teams
            } else {
                routing::Can::Run
            },
            avoid: current,
        };
        self.route(&need)
            .map(|r| r.tool)
            .ok_or_else(|| "There's no other agent tool installed to hand it to.".into())
    }

    /// Hand session `id`'s work to `to` (or the next tool with room). The
    /// old session ends; the new one takes its slot, work and team.
    pub(crate) async fn hand_over(
        self: &Arc<Self>,
        id: SessionId,
        to: Option<&str>,
        why: Why,
    ) -> Result<SessionInfo, String> {
        let old = self.session(&id).ok_or("That session isn't running.")?;
        let info = old.info();
        if matches!(info.state, AgentState::Working | AgentState::Starting) {
            return Err("It's in the middle of a turn. Hand it over once it stops.".into());
        }
        if let Some(tag) = &info.work
            && matches!(tag.role.as_str(), "reviewer" | "verifier")
        {
            return Err(
                "Checkers aren't handed over: rerun it once the build or plan is ready.".into(),
            );
        }
        let cwd = info
            .cwd
            .clone()
            .ok_or("It has no folder to hand over in.")?;
        // One handover per folder at a time.
        let key = dunce::canonicalize(&cwd).unwrap_or_else(|_| cwd.clone());
        if !self.handing_over.lock().insert(key.clone()) {
            return Err("A handover in that folder is already under way.".into());
        }
        let result = self.hand_over_in(old, info, to, why).await;
        self.handing_over.lock().remove(&key);
        result
    }

    async fn hand_over_in(
        self: &Arc<Self>,
        old: Arc<Session>,
        info: SessionInfo,
        to: Option<&str>,
        why: Why,
    ) -> Result<SessionInfo, String> {
        let options = old.options().clone();
        let tool = self.handover_target(&info, options.team.is_some(), to)?;
        let spell = self
            .spell_of(tool)
            .ok_or_else(|| format!("No installed spell runs {}.", tool.name()))?;
        let from = old
            .tool()
            .map_or(info.spell.as_str(), |t| t.name())
            .to_owned();
        let work = info.work.as_ref().and_then(|t| self.works.get(&t.id));
        let cwd = info.cwd.clone().unwrap_or_default();

        // The brief, from files.
        let brief = {
            let old = old.clone();
            let work = work.clone();
            let cwd = cwd.clone();
            tokio::task::spawn_blocking(move || {
                let messages = old.messages().unwrap_or_default();
                let status = crate::repo::git(&cwd, &["status", "--short"]);
                brief(
                    &from,
                    &why,
                    &messages,
                    old.transcript().as_deref(),
                    work.as_ref(),
                    status.as_deref(),
                )
            })
            .await
            .map_err(|e| e.to_string())?
        };

        // Point the work and its slot at the new session before the old one
        // ends, so its exit doesn't move the work on.
        let start = Start::new();
        let new_id = start.id;
        if let Some(w) = &work {
            self.update_work(
                &w.id,
                Some((
                    "handed_over",
                    Some(&info),
                    serde_json::json!({"to": tool.id(), "session": new_id.to_string()}),
                )),
                |w| swap(w, info.id, new_id),
            );
        }
        old.set_work(None);
        if !old.is_exited() {
            let _ = old.kill();
            let deadline = std::time::Instant::now() + EXIT_WAIT;
            while !old.is_exited() && std::time::Instant::now() < deadline {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            if !old.is_exited() {
                self.undo_handover(&info, work.as_ref(), new_id, &old);
                return Err(format!(
                    "{} didn't stop, so nothing was handed over.",
                    info.title
                ));
            }
        }

        let (cols, rows) = old.size();
        let spawn = SpawnRequest {
            runtime: old.runtime(),
            spell,
            cwd: info.cwd.clone(),
            cols,
            rows,
            model: None,
            effort: None,
            prompt: Some(brief),
            team: options.team.clone(),
            second_opinion: options.second_opinion,
        };
        match self.spawn_as(spawn, start, false) {
            Ok(new) => {
                if let Some(tag) = info.work.clone()
                    && let Some(s) = self.session(&new.id)
                {
                    s.set_work(Some(tag));
                }
                // The old session is done: its job moved.
                self.sessions.lock().remove(&info.id);
                self.publish(DaemonMsg::SessionRemoved { session: info.id });
                let mut ws = self.workspace.get();
                // Every tab that shows it (no short cut).
                let mut moved = false;
                for layout in ws.tabs.iter_mut().filter_map(|t| t.layout.as_mut()) {
                    moved |= repoint(layout, info.id, new.id);
                }
                if moved {
                    self.workspace.set(ws.clone());
                    self.publish(DaemonMsg::Workspace {
                        workspace: ws,
                        origin: None,
                    });
                }
                self.save_manifest();
                tracing::info!(from = %info.id, to = %new.id, tool = tool.id(), "handed over");
                Ok(self.session(&new.id).map_or(new, |s| s.info()))
            }
            Err(e) => {
                let resumed = self.resume_session(&info, &options);
                self.undo_handover(&info, work.as_ref(), new_id, &old);
                Err(match resumed {
                    Ok(()) => format!(
                        "Couldn't start {}: {e}. The old session was resumed.",
                        tool.name()
                    ),
                    Err(r) => format!(
                        "Couldn't start {}: {e}. Resuming the old session failed too: {r}",
                        tool.name()
                    ),
                })
            }
        }
    }

    /// Put the work's references and tag back on the old session.
    fn undo_handover(
        &self,
        info: &SessionInfo,
        work: Option<&WorkInfo>,
        new_id: SessionId,
        old: &Arc<Session>,
    ) {
        if let Some(w) = work {
            self.update_work(&w.id, None, |w| swap(w, new_id, info.id));
        }
        if let Some(s) = self.session(&info.id) {
            s.set_work(info.work.clone());
        } else {
            old.set_work(info.work.clone());
        }
    }

    /// Start `info` again under its own id, on its own conversation.
    fn resume_session(
        &self,
        info: &SessionInfo,
        options: &crate::spells::Options,
    ) -> Result<(), String> {
        let spells = self.spells();
        let spell = spells.get(&info.spell).ok_or("its spell is gone")?;
        let resume = match spell.resume() {
            crate::spells::Resume::Native => spell
                .tool()
                .and_then(|t| t.conversations())
                .zip(info.cwd.as_deref())
                .and_then(|(c, cwd)| {
                    let home = info.sandbox.as_deref().and_then(crate::sandbox::home_for);
                    crate::adapters::resumable(
                        c,
                        home.as_deref(),
                        cwd,
                        info.agent_session_id.as_deref(),
                        info.id,
                    )
                }),
            _ => None,
        };
        let spawn = SpawnRequest {
            runtime: if info.sandbox.is_some() {
                hex_protocol::Runtime::Sandbox
            } else {
                hex_protocol::Runtime::Host
            },
            spell: info.spell.clone(),
            cwd: info.cwd.clone(),
            cols: 80,
            rows: 24,
            model: options.model.clone(),
            effort: options.effort.clone(),
            prompt: None,
            team: options.team.clone(),
            second_opinion: options.second_opinion,
        };
        let start = Start {
            id: info.id,
            resume,
            hex_tools: &[],
        };
        self.sessions.lock().remove(&info.id);
        self.spawn_as(spawn, start, false).map(|_| ())
    }

    /// When a session stops at a limit (or its tool is near one at a turn
    /// end), offer to hand it over, or wait. With fallback "auto", hand over
    /// without asking when waiting isn't the better choice.
    pub(crate) fn offer_handover(self: &Arc<Self>, session: Arc<Session>) {
        let info = session.info();
        let settings = routing::Settings::load();
        if settings.fallback == routing::Fallback::Never {
            return;
        }
        if info
            .work
            .as_ref()
            .is_some_and(|t| matches!(t.role.as_str(), "reviewer" | "verifier"))
        {
            return;
        }
        let Some(tool) = session.tool() else {
            return;
        };
        let (what, wait_better, stop_key) = match &info.limit {
            Some(stop) => {
                // Another model of the same tool carries on: nothing to move.
                if matches!(stop.kind, LimitKind::Model { .. }) {
                    return;
                }
                let soon = stop
                    .resets_ms
                    .is_some_and(|r| r.saturating_sub(now_ms()) <= WAIT_FOR_MS);
                let wait = matches!(stop.kind, LimitKind::Window { .. }) && soon;
                (
                    Why::Limit(limit_words(&stop.kind)),
                    wait,
                    format!("stop:{}", stop.message),
                )
            }
            None => {
                // At a turn end, near its limit: offer it early.
                if info.state != AgentState::Idle {
                    return;
                }
                let Err(skip) =
                    self.router
                        .room(&settings, &self.limits, tool, routing::Role::Lead)
                else {
                    return;
                };
                (
                    Why::Limit(format!(
                        "a turn end, with {} near its plan limit",
                        tool.name()
                    )),
                    false,
                    format!("near:{}", skip.resets_ms.unwrap_or(0)),
                )
            }
        };
        let team = session.options().team.is_some();
        let Ok(target) = self.handover_target(&info, team, None) else {
            return;
        };
        // Nowhere better to go (yet: asked again while it's stopped).
        if self
            .router
            .room(&settings, &self.limits, target, routing::Role::Lead)
            .is_err()
        {
            return;
        }
        // Once per session per stop (or episode).
        if !self.offered.lock().insert((info.id, stop_key)) {
            return;
        }
        if settings.fallback == routing::Fallback::Auto {
            if !wait_better {
                let daemon = self.clone();
                let target = target.id();
                tokio::spawn(async move {
                    if let Err(e) = daemon.hand_over(info.id, Some(target), what).await {
                        tracing::warn!(session = %info.id, "handover: {e}");
                    }
                });
            }
            return;
        }
        if !self.has_window() {
            return;
        }
        let place = info
            .cwd
            .as_deref()
            .map(crate::actions::tilde)
            .unwrap_or_default();
        let (title, mut details) = match &info.limit {
            Some(stop) => (
                format!(
                    "{} stopped at {} in {place}",
                    tool.name(),
                    limit_words(&stop.kind)
                ),
                vec![("It says".to_owned(), stop.message.clone())],
            ),
            None => (
                format!("{} is near its plan limit in {place}", tool.name()),
                Vec::new(),
            ),
        };
        if let Some(w) = self
            .router
            .warning(&settings, &self.limits, tool, routing::Role::Lead)
        {
            details.push(("Limits".into(), w));
        }
        let waiting = match &info.limit {
            Some(stop) if stop.waits => "It continues by itself at the reset.",
            Some(_) => "It won't continue by itself: continue it after the reset.",
            None => "It carries on here.",
        };
        details.push((
            "Hand over".into(),
            format!(
                "{} starts in the same folder with a brief: what you asked, where it got to, what changed. This session ends.",
                target.name()
            ),
        ));
        details.push(("Wait".into(), waiting.into()));
        if wait_better {
            details.push((
                "Suggested".into(),
                "Wait: the reset is soon, and the conversation stays as it is.".into(),
            ));
        }
        let labels = hex_protocol::CardLabels {
            allow: format!("Hand over to {}", target.name()),
            reject: if info.limit.is_some() {
                "Wait".into()
            } else {
                "Not now".into()
            },
        };
        // Withdrawn once the session moves on (it continued, or ended).
        let (gone_tx, gone) = tokio::sync::watch::channel(false);
        let watched = session.clone();
        let since = info.limit.as_ref().map(|l| l.since_ms);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(500)).await;
                let now = watched.info();
                let moved = matches!(now.state, AgentState::Working | AgentState::Exited { .. })
                    || now.limit.as_ref().map(|l| l.since_ms) != since;
                if moved || gone_tx.is_closed() {
                    let _ = gone_tx.send(true);
                    return;
                }
            }
        });
        let daemon = self.clone();
        let target = target.id();
        tokio::spawn(async move {
            let answer = daemon
                .approvals
                .ask_labeled(&daemon.events, "hex", title, details, labels, gone)
                .await;
            if answer.is_ok()
                && let Err(e) = daemon.hand_over(info.id, Some(target), what).await
            {
                daemon.publish(DaemonMsg::Error {
                    req: None,
                    message: format!("Couldn't hand over: {e}"),
                });
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::Message;

    fn said(role: Speaker, text: &str) -> Message {
        Message {
            role,
            text: text.into(),
            time_ms: None,
        }
    }

    #[test]
    fn the_brief_carries_the_asks_the_reply_and_the_changes() {
        let mut messages = vec![said(Speaker::You, "Add a --json flag to wordcount")];
        for n in 1..=5 {
            messages.push(said(Speaker::Agent, &format!("step {n}")));
            messages.push(said(Speaker::You, &format!("ask {n}")));
        }
        messages.push(said(Speaker::Agent, "Parser done; tests next."));
        let b = brief(
            "Claude Code",
            &Why::Limit("its 5h plan limit".into()),
            &messages,
            Some(Path::new("/home/me/.claude/projects/x/c.jsonl")),
            None,
            Some(" M src/main.rs\n?? tests/json.rs\n"),
        );
        assert!(b.starts_with("You're taking over from a Claude Code session in this folder, which stopped at its 5h plan limit."), "{b}");
        assert!(b.contains("> Add a --json flag to wordcount"));
        // The first ask, then only the latest three.
        assert!(b.contains("(2 more messages in between.)"), "{b}");
        assert!(!b.contains("> ask 2") && b.contains("> ask 3") && b.contains("> ask 5"));
        assert!(b.contains("its last reply):\n\n> Parser done; tests next."));
        assert!(b.contains("     M src/main.rs") && b.contains("Run `git diff`"));
        assert!(b.contains("/home/me/.claude/projects/x/c.jsonl"));
        // Nothing to say: no sections.
        let bare = brief("Codex", &Why::Asked, &[], None, None, None);
        assert_eq!(bare.lines().count(), 1, "{bare}");
        assert!(bare.contains("the user moved to you"));
    }

    #[test]
    fn long_messages_are_cut() {
        let long = "word ".repeat(2000);
        let b = brief(
            "Codex",
            &Why::Asked,
            &[said(Speaker::You, &long)],
            None,
            None,
            None,
        );
        assert!(b.contains("[…]") && b.len() < 2500, "{}", b.len());
    }

    #[test]
    fn panes_follow_the_new_session() {
        let (a, b, c) = (SessionId::new(), SessionId::new(), SessionId::new());
        let pane = |s| Layout::Pane {
            id: "p".into(),
            session: Some(s),
            doc: None,
            work: None,
        };
        let mut layout = Layout::Split {
            dir: hex_protocol::SplitDir::Row,
            children: vec![pane(a), pane(b)],
            sizes: Vec::new(),
        };
        assert!(repoint(&mut layout, b, c));
        assert!(!repoint(&mut layout, b, c));
        let Layout::Split { children, .. } = &layout else {
            panic!()
        };
        assert_eq!(children[1], pane(c));
    }
}
