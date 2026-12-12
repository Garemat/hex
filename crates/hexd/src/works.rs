//! Pieces of work: a plan written by a planner, maybe reviewed by another
//! provider, then built, all in one folder. hexd follows each through its
//! stages (the GUI shows one slot per piece of work whose face follows the
//! stage) and keeps an append-only ledger per project of who did what, with
//! session and conversation ids, so older work can be found and resumed.

use hex_protocol::{SessionId, SessionInfo, Stage, WorkInfo};
use parking_lot::Mutex;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

pub struct Works {
    path: Option<PathBuf>,
    list: Mutex<Vec<WorkInfo>>,
}

/// Which role `session` plays in `work`, if any.
pub fn role_of(work: &WorkInfo, session: SessionId) -> Option<&'static str> {
    if work.planner == Some(session) {
        Some("planner")
    } else if work.reviewer == Some(session) {
        Some("reviewer")
    } else if work.builder == Some(session) {
        Some("builder")
    } else {
        None
    }
}

impl Works {
    pub fn load() -> Self {
        let path = crate::workspace::state_dir().map(|d| d.join("works.json"));
        let mut list: Vec<WorkInfo> = path
            .as_ref()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        // A publish that was running when hexd stopped didn't finish.
        for w in &mut list {
            if let Some(p) = w.publish.as_mut()
                && p.state == "publishing"
            {
                p.state = "failed".into();
                p.stage = Some("prepare".into());
                p.message = Some("hex stopped while publishing this; try again".into());
            }
        }
        Self {
            path,
            list: Mutex::new(list),
        }
    }

    #[cfg(test)]
    pub fn empty() -> Self {
        Self {
            path: None,
            list: Mutex::default(),
        }
    }

    fn persist(&self, list: &[WorkInfo]) {
        let Some(path) = &self.path else { return };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let tmp = path.with_extension("json.tmp");
        if let Ok(bytes) = serde_json::to_vec_pretty(list)
            && std::fs::write(&tmp, bytes).is_ok()
        {
            let _ = std::fs::rename(&tmp, path);
        }
    }

    pub fn all(&self) -> Vec<WorkInfo> {
        self.list.lock().clone()
    }

    pub fn get(&self, id: &str) -> Option<WorkInfo> {
        self.list.lock().iter().find(|w| w.id == id).cloned()
    }

    /// The work `session` belongs to (any role).
    pub fn of_session(&self, session: SessionId) -> Option<WorkInfo> {
        self.list
            .lock()
            .iter()
            .find(|w| role_of(w, session).is_some())
            .cloned()
    }

    /// Start a piece of work around `planner`.
    pub fn start(&self, planner: &SessionInfo) -> WorkInfo {
        let work = WorkInfo {
            id: uuid_short(),
            folder: planner.cwd.clone().unwrap_or_default(),
            repo: planner.repo.clone(),
            title: String::new(),
            stage: Stage::Planning,
            planner: Some(planner.id),
            reviewer: None,
            builder: None,
            plan: None,
            reviewed: false,
            created_ms: crate::session::now_ms(),
            verifier: None,
            verify: false,
            verified: false,
            built_commit: None,
            verify_note: None,
            pr_text: None,
            publish: None,
            sandboxed: false,
        };
        let mut list = self.list.lock();
        list.push(work.clone());
        self.persist(&list);
        work
    }

    /// Drop work `id`; returns it if there was one.
    pub fn remove(&self, id: &str) -> Option<WorkInfo> {
        let mut list = self.list.lock();
        let i = list.iter().position(|w| w.id == id)?;
        let work = list.remove(i);
        self.persist(&list);
        Some(work)
    }

    /// Change work `id`; returns it as changed (None if there's no such work
    /// or nothing changed).
    pub fn update(&self, id: &str, change: impl FnOnce(&mut WorkInfo)) -> Option<WorkInfo> {
        let mut list = self.list.lock();
        let work = list.iter_mut().find(|w| w.id == id)?;
        let before = work.clone();
        change(work);
        if *work == before {
            return None;
        }
        let out = work.clone();
        self.persist(&list);
        Some(out)
    }
}

fn uuid_short() -> String {
    SessionId::new().to_string().chars().take(8).collect()
}

/// The ledger for `folder`'s project: one JSON line per event.
fn ledger_path(folder: &Path) -> Option<PathBuf> {
    crate::plans::dir_for(folder).map(|d| d.join("ledger.jsonl"))
}

/// Record `event` for `work` in its project's ledger: what happened, which
/// session (and the agent's own conversation id, to resume it later).
pub fn record(work: &WorkInfo, event: &str, session: Option<&SessionInfo>, detail: Value) {
    let Some(path) = ledger_path(&work.folder) else {
        return;
    };
    let mut entry = json!({
        "ts": crate::session::now_ms(),
        "work": work.id,
        "event": event,
    });
    if let Some(s) = session {
        entry["session"] = json!(s.id);
        entry["spell"] = json!(s.spell);
        if let Some(c) = &s.agent_session_id {
            entry["conversation"] = json!(c);
        }
        if let Some(role) = role_of(work, s.id) {
            entry["role"] = json!(role);
        }
    }
    if let Value::Object(extra) = detail {
        for (k, v) in extra {
            entry[k] = v;
        }
    }
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    use std::io::Write;
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let _ = writeln!(f, "{entry}");
    }
}

/// The stage `work` moves to when its planner's state changes, if any:
/// a planner that goes idle with a plan saved (and no review running) is
/// done, and one that starts working again on a ready plan is planning.
pub fn after_planner(work: &WorkInfo, planner: &SessionInfo) -> Option<Stage> {
    use hex_protocol::AgentState::*;
    match (&planner.state, work.stage) {
        (Idle, Stage::Planning | Stage::Reconciling)
            if work.plan.is_some() && work.reviewer.is_none() =>
        {
            Some(Stage::Ready)
        }
        (Working, Stage::Ready) => Some(Stage::Planning),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hex_protocol::AgentState;

    fn planner(state: AgentState) -> SessionInfo {
        SessionInfo {
            sandbox: None,
            cloud: false,
            paused: false,
            keep_awake: false,
            id: SessionId::new(),
            spell: "claude".into(),
            title: "claude".into(),
            cwd: Some("/w".into()),
            state,
            state_since_ms: 0,
            last_activity_ms: None,
            agent_session_id: Some("conv".into()),
            created_ms: 0,
            repo: None,
            usage: None,
            name: None,
            summary: None,
            work: None,
            limit: None,
        }
    }

    #[test]
    fn stages_follow_the_planner() {
        let works = Works::empty();
        let p = planner(AgentState::Working);
        let w = works.start(&p);
        assert_eq!(w.stage, Stage::Planning);
        assert_eq!(works.of_session(p.id).unwrap().id, w.id);
        // Idle before any plan: still planning (it may be asking something).
        assert_eq!(after_planner(&w, &planner(AgentState::Idle)), None);
        let w = works.update(&w.id, |w| w.plan = Some(1)).unwrap();
        assert_eq!(
            after_planner(&w, &planner(AgentState::Idle)),
            Some(Stage::Ready)
        );
        // A review running holds it back.
        let reviewing = WorkInfo {
            reviewer: Some(SessionId::new()),
            stage: Stage::Reviewing,
            ..w.clone()
        };
        assert_eq!(after_planner(&reviewing, &planner(AgentState::Idle)), None);
        let ready = works.update(&w.id, |w| w.stage = Stage::Ready).unwrap();
        assert_eq!(
            after_planner(&ready, &planner(AgentState::Working)),
            Some(Stage::Planning)
        );
        assert!(
            works.update(&w.id, |w| w.stage = Stage::Ready).is_none(),
            "no change, no update"
        );
    }
}
