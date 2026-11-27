//! The assistant's tools that do something: start a session, send a
//! message to one, bring one into view. The first two wait for the user's
//! approval (see `approvals.rs`), unless settings say not to ask.
//!
//! Each action is resolved fully before it's shown (spell, folder, model,
//! the exact text), and what was shown is what runs.

use crate::daemon::Daemon;
use crate::{approvals, repo, session::Session, spells::Options};
use hex_protocol::{
    AgentState, DaemonMsg, SessionInfo, SpawnRequest,
    assistant::{label, resolve, short},
};
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::sync::watch;

/// Size of a session started by the assistant, until a window shows it.
const COLS: u16 = 120;
const ROWS: u16 = 36;

/// `~` for the home folder, for display.
fn tilde(path: &Path) -> String {
    match dirs::home_dir().and_then(|h| path.strip_prefix(&h).ok().map(Path::to_path_buf)) {
        Some(rest) if rest.as_os_str().is_empty() => "~".into(),
        Some(rest) => format!("~/{}", rest.display()),
        None => path.display().to_string(),
    }
}

fn expand(path: &str) -> PathBuf {
    match (path.strip_prefix("~/"), dirs::home_dir()) {
        (Some(rest), Some(home)) => home.join(rest),
        _ if path == "~" => dirs::home_dir().unwrap_or_default(),
        _ => PathBuf::from(path),
    }
}

/// Where new projects go: settings.toml's `assistant.work_folder`, else
/// `~/hex/work`.
fn work_root() -> PathBuf {
    approvals::setting("work_folder")
        .filter(|s| !s.trim().is_empty())
        .map(|s| expand(s.trim()))
        .or_else(|| dirs::home_dir().map(|h| h.join("hex").join("work")))
        .unwrap_or_else(|| PathBuf::from("hex-work"))
}

/// "Lunachron calendar!" → "lunachron-calendar".
fn slug(name: &str) -> String {
    let mut out = String::new();
    for c in name.trim().chars() {
        if c.is_alphanumeric() {
            out.extend(c.to_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    let out = out
        .trim_end_matches('-')
        .chars()
        .take(48)
        .collect::<String>();
    if out.is_empty() {
        "project".into()
    } else {
        out
    }
}

/// A free folder for a new project called `name` under `root`.
fn new_project_folder(root: &Path, name: &str) -> PathBuf {
    let base = slug(name);
    let empty = |p: &Path| !p.exists() || p.read_dir().is_ok_and(|mut d| d.next().is_none());
    (1..)
        .map(|n| {
            root.join(if n == 1 {
                base.clone()
            } else {
                format!("{base}-{n}")
            })
        })
        .find(|p| empty(p))
        .expect("some name is free")
}

/// A session start, resolved and checked, ready to show and run.
struct Cast {
    spell: String,
    folder: PathBuf,
    /// Make the folder and `git init` it first.
    create: bool,
    branch: Option<(String, bool)>,
    options: Options,
}

impl Daemon {
    /// Run the action tool `name` for `caller`.
    pub(crate) async fn act(
        self: &Arc<Self>,
        name: &str,
        input: &Value,
        caller: &str,
        gone: watch::Receiver<bool>,
    ) -> Result<String, String> {
        let infos: Vec<SessionInfo> = self.all_sessions().iter().map(|s| s.info()).collect();
        let text = |key: &str| input[key].as_str().map(str::trim).filter(|s| !s.is_empty());
        match name {
            "show_session" => {
                let info = resolve(text("session").unwrap_or_default(), &infos)?;
                self.publish(DaemonMsg::ShowSession { session: info.id });
                Ok(format!("{} is now in view.", label(&info)))
            }
            "cast_session" => {
                let cast = self.resolve_cast(input, &infos)?;
                let (title, details) = self.describe_cast(&cast);
                self.approve(caller, title, details, gone).await?;
                let info = self.run_cast(cast).await?;
                self.publish(DaemonMsg::ShowSession { session: info.id });
                Ok(format!(
                    "Started {} ({}) in {}; it's now in view.",
                    label(&info),
                    short(info.id),
                    info.cwd.as_deref().map(tilde).unwrap_or_default()
                ))
            }
            "send_prompt" => {
                let info = resolve(text("session").unwrap_or_default(), &infos)?;
                let message = input["text"]
                    .as_str()
                    .unwrap_or_default()
                    .trim_end()
                    .to_owned();
                if message.trim().is_empty() {
                    return Err("text is empty".into());
                }
                self.waiting_for_prompt(&info)?;
                let title = format!("Send a message to {}", label(&info));
                let details = vec![
                    (
                        "Session".into(),
                        format!("{} ({})", label(&info), short(info.id)),
                    ),
                    ("Message".into(), message.clone()),
                ];
                self.approve(caller, title, details, gone).await?;
                // Things may have moved on while the card was up.
                let current = self
                    .session(&info.id)
                    .ok_or("that session has closed")?
                    .info();
                self.waiting_for_prompt(&current)?;
                let session = self.session(&info.id).ok_or("that session has closed")?;
                type_message(&session, &message).await?;
                Ok(format!("Sent to {}.", label(&info)))
            }
            other => Err(format!("there is no tool called {other}")),
        }
    }

    /// Wait for the user to allow it, if settings say to ask.
    async fn approve(
        &self,
        caller: &str,
        title: String,
        details: Vec<(String, String)>,
        gone: watch::Receiver<bool>,
    ) -> Result<(), String> {
        if !approvals::required() {
            return Ok(());
        }
        if !self.has_window() {
            return Err("This needs the user's approval and no hex window is open. Ask them to open hex and try again.".into());
        }
        self.approvals
            .ask(&self.events, caller, title, details, gone)
            .await
    }

    /// Only an agent that reports its own state, and says it's idle, is
    /// known to be waiting for a prompt; otherwise typed text could land in
    /// a shell or a permission prompt.
    fn waiting_for_prompt(&self, info: &SessionInfo) -> Result<(), String> {
        let session = self.session(&info.id).ok_or("that session has closed")?;
        if !session.reports_itself() {
            return Err(format!(
                "{} doesn't report whether it's waiting for a prompt, so hex won't type into it",
                label(info)
            ));
        }
        match &info.state {
            AgentState::Idle => Ok(()),
            AgentState::Working => {
                Err(format!("{} is busy; try again when it's idle", label(info)))
            }
            AgentState::NeedsAttention { reason } => Err(format!(
                "{} is waiting on the user{}, not for a prompt",
                label(info),
                reason
                    .as_deref()
                    .map(|r| format!(" ({r})"))
                    .unwrap_or_default()
            )),
            other => Err(format!(
                "{} isn't waiting for a prompt ({other:?})",
                label(info)
            )),
        }
    }

    fn resolve_cast(&self, input: &Value, infos: &[SessionInfo]) -> Result<Cast, String> {
        let text = |key: &str| input[key].as_str().map(str::trim).filter(|s| !s.is_empty());
        let spell_name = text("spell").unwrap_or("claude").to_owned();
        let spell = self.spells.get(&spell_name).ok_or_else(|| {
            let names: Vec<String> = self.spells.infos().into_iter().map(|s| s.name).collect();
            format!(
                "there's no spell called {spell_name}; there are: {}",
                names.join(", ")
            )
        })?;
        let options = Options {
            model: text("model").map(str::to_owned),
            effort: text("effort").map(str::to_owned),
            prompt: input["prompt"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
        };
        spell.option_args(&options)?;

        let (folder, create) = if let Some(name) = text("new_project") {
            (new_project_folder(&work_root(), name), true)
        } else if let Some(project) = text("project") {
            let root = infos
                .iter()
                .filter_map(|s| s.repo.as_ref())
                .find(|r| r.name.eq_ignore_ascii_case(project))
                .map(|r| r.root.clone())
                .ok_or_else(|| {
                    format!("no project called {project} is open in hex; give a folder instead")
                })?;
            (root, false)
        } else if let Some(folder) = text("folder") {
            let path = expand(folder);
            if !path.is_dir() {
                return Err(format!("{} isn't a folder", tilde(&path)));
            }
            (dunce::canonicalize(&path).unwrap_or(path), false)
        } else {
            return Err("say where to start it: folder, project, or new_project".into());
        };

        let branch = text("branch").map(|b| (b.to_owned(), input["new_branch"] == true));
        if branch.is_some() && create {
            return Err("a new project starts on its first branch; leave branch out".into());
        }
        Ok(Cast {
            spell: spell_name,
            folder,
            create,
            branch,
            options,
        })
    }

    fn describe_cast(&self, cast: &Cast) -> (String, Vec<(String, String)>) {
        let spell = self.spells.get(&cast.spell);
        let what = spell
            .and_then(|s| s.def.description.clone())
            .unwrap_or_else(|| cast.spell.clone());
        let mut details = vec![(
            "Runs".to_owned(),
            match spell.and_then(|s| s.def.cmd.clone()) {
                Some(cmd) => format!("{} ({cmd})", cast.spell),
                None => cast.spell.clone(),
            },
        )];
        let folder = tilde(&cast.folder);
        details.push((
            "Folder".into(),
            if cast.create {
                let trusted = match spell.and_then(|s| s.program()) {
                    Some("claude") => "; trusted for Claude Code",
                    Some("codex") => "; trusted for Codex",
                    _ => "",
                };
                format!("{folder} (new, empty git folder{trusted})")
            } else {
                folder.clone()
            },
        ));
        if let Some((branch, new)) = &cast.branch {
            details.push((
                "Branch".into(),
                format!(
                    "{branch} in its worktree{}",
                    if *new { " (new branch)" } else { "" }
                ),
            ));
        }
        for (label, value) in [
            ("Model", &cast.options.model),
            ("Effort", &cast.options.effort),
            ("First message", &cast.options.prompt),
        ] {
            if let Some(v) = value {
                details.push((label.into(), v.clone()));
            }
        }
        (format!("Start {what} in {folder}"), details)
    }

    async fn run_cast(self: &Arc<Self>, cast: Cast) -> Result<SessionInfo, String> {
        let Cast {
            spell,
            folder,
            create,
            branch,
            options,
        } = cast;
        let program = self
            .spells
            .get(&spell)
            .and_then(|s| s.program())
            .map(str::to_owned);
        let cwd = tokio::task::spawn_blocking(move || -> anyhow::Result<PathBuf> {
            if create {
                std::fs::create_dir_all(&folder)?;
                repo::init(&folder)?;
                // hex made it and it's empty: spare the "trust this folder?" prompt.
                if let Err(e) = crate::trust::grant(program.as_deref(), &folder) {
                    tracing::warn!("couldn't mark {} as trusted: {e:#}", folder.display());
                }
            }
            match branch {
                Some((branch, new)) => repo::create_worktree(&folder, &branch, new),
                None => Ok(folder),
            }
        })
        .await
        .map_err(|e| e.to_string())?
        .map_err(|e| format!("{e:#}"))?;
        self.spawn_session(SpawnRequest {
            spell,
            cwd: Some(cwd),
            cols: COLS,
            rows: ROWS,
            model: options.model,
            effort: options.effort,
            prompt: options.prompt,
        })
    }
}

/// Type `message` into an agent's prompt and press Enter: as one paste
/// when the program asked for bracketed paste, so newlines don't submit
/// early.
async fn type_message(session: &Session, message: &str) -> Result<(), String> {
    let body = if session.bracketed_paste() {
        format!("\x1b[200~{message}\x1b[201~")
    } else {
        message.replace('\n', " ")
    };
    session.write(body.as_bytes()).map_err(|e| e.to_string())?;
    // Let the program take the paste in before Enter.
    tokio::time::sleep(Duration::from_millis(80)).await;
    session.write(b"\r").map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn project_folders_get_tidy_free_names() {
        assert_eq!(slug("Lunachron calendar!"), "lunachron-calendar");
        assert_eq!(slug("  ...  "), "project");
        let root = tempfile::tempdir().unwrap();
        assert_eq!(
            new_project_folder(root.path(), "App"),
            root.path().join("app")
        );
        std::fs::create_dir_all(root.path().join("app")).unwrap();
        assert_eq!(
            new_project_folder(root.path(), "App"),
            root.path().join("app"),
            "empty is reused"
        );
        std::fs::write(root.path().join("app/x"), "").unwrap();
        assert_eq!(
            new_project_folder(root.path(), "App"),
            root.path().join("app-2")
        );
    }
}
