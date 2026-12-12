//! hexd's side of hex's git workflow (the `hex-git` crate does the work):
//! a repo's status for the project panel, turning the workflow on with
//! hooks that run an installed copy of `hex-git`, what sessions get (the
//! co-author line, the profile's CLI logins, the conventions text), and
//! watching the events file the hooks write.

use crate::daemon::Daemon;
use hex_git::{Settings, git::Git, profile, scm, setup};
use hex_protocol::{DaemonMsg, GitWorkflow, PublishInfo, SessionId, Stage, TaskInfo, WorkInfo};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Points hooks at this `hex-git` instead (tests).
pub const ENV_BIN: &str = "HEX_GIT_BIN";

fn exe(name: &str) -> String {
    if cfg!(windows) {
        format!("{name}.exe")
    } else {
        name.to_owned()
    }
}

/// Where the installed copy lives, so hooks outlive build folders and app
/// updates (like hex-hook's).
fn install_dir() -> Option<PathBuf> {
    if cfg!(windows) {
        dirs::data_local_dir().map(|d| d.join("hex").join("bin"))
    } else {
        dirs::home_dir().map(|d| d.join(".local").join("bin"))
    }
}

/// The `hex-git` beside this hexd (the app ships them together).
fn sibling() -> Option<PathBuf> {
    let me = std::env::current_exe().ok()?;
    let path = me.with_file_name(exe("hex-git"));
    path.exists().then_some(path)
}

/// The `hex-git` hooks run: installed from beside hexd when that one is
/// newer, so a moved or rebuilt app doesn't break every repo's hooks.
pub fn bin() -> anyhow::Result<PathBuf> {
    if let Some(p) = std::env::var_os(ENV_BIN).filter(|p| !p.is_empty()) {
        return Ok(PathBuf::from(p));
    }
    let dir = install_dir().ok_or_else(|| anyhow::anyhow!("no folder to install hex-git in"))?;
    let target = dir.join(exe("hex-git"));
    // Under a profile (a dev build) the installed copy stays the usual
    // hex's: repos' hooks run it, so a dev build mustn't replace it.
    if hex_protocol::profile::name().is_some() {
        if target.exists() {
            return Ok(target);
        }
        return sibling().ok_or_else(|| anyhow::anyhow!("hex-git isn't installed next to hexd"));
    }
    if let Some(src) = sibling() {
        let newer = match (std::fs::metadata(&src), std::fs::metadata(&target)) {
            (Ok(s), Ok(t)) => s.len() != t.len() || s.modified().ok() > t.modified().ok(),
            (Ok(_), Err(_)) => true,
            _ => false,
        };
        if newer {
            std::fs::create_dir_all(&dir)?;
            // A temp name first: the old copy may be running a hook now.
            let tmp = target.with_extension("hex-new");
            std::fs::copy(&src, &tmp)?;
            std::fs::rename(&tmp, &target)?;
        }
    }
    if target.exists() {
        Ok(target)
    } else {
        anyhow::bail!("hex-git isn't installed next to hexd")
    }
}

/// A repo's workflow status, for the project panel.
pub fn status(root: &Path) -> GitWorkflow {
    let settings = Settings::load();
    let git = Git::at(root);
    let on = setup::enabled(root);
    let profile = git.local("hex.profile");
    let matched = profile::matched(&settings, &git)
        .map(|(n, _)| n.to_owned())
        .filter(|m| profile.as_deref() != Some(m.as_str()));
    let provider = git
        .branch()
        .and_then(|b| git.push_remote(&b))
        .or_else(|| git.remotes().into_iter().next())
        .and_then(|r| git.remote_url(&r))
        .and_then(|u| scm::parse(&u, &settings.hosts))
        .map(|r| r.kind.label().to_owned());
    let mut warnings = if on {
        profile::warnings(&git, &settings)
    } else {
        vec![]
    };
    if on
        && let Ok(b) = bin()
        && !setup::points_at(root, &b)
    {
        warnings
            .push("hex's hooks here point at an old hex-git; turn the workflow off and on.".into());
    }
    if let Some(p) = hex_git::settings::path()
        && let Err(e) = Settings::read(&p)
    {
        warnings.push(format!("git.toml doesn't parse: {e}"));
    }
    GitWorkflow {
        on,
        profile,
        matched,
        provider,
        warnings,
        notes: vec![],
    }
}

/// Turn the workflow on or off for the repo at `path`; notes to show.
pub fn set(path: &Path, on: bool) -> anyhow::Result<Vec<String>> {
    if !on {
        setup::disable(path)?;
        return Ok(vec![]);
    }
    let settings = Settings::load();
    let done = setup::enable(path, &bin()?, &settings)?;
    let mut notes = done.notes;
    for m in done.moved {
        notes.push(format!(
            "Moved the old hook aside (hex does its job now): {}",
            m.display()
        ));
    }
    Ok(notes)
}

/// `Name <email>` for the agent in a session of `tool`, on `model`.
pub fn coauthor(tool: Option<&str>, model: Option<&str>) -> Option<String> {
    let (name, email) = match tool? {
        "claude" => ("Claude", "noreply@anthropic.com"),
        "codex" => ("Codex", "noreply@openai.com"),
        _ => return None,
    };
    // A pinned model's name (from the tool's catalog), not an alias.
    let label = model.and_then(|m| {
        crate::adapters::get(tool?)?
            .catalog()
            .models
            .into_iter()
            .find(|i| i.id == m && !i.name.contains('('))
            .map(|i| i.name)
    });
    Some(match label {
        Some(l) if !l.starts_with(name) => format!("{name} {l} <{email}>"),
        Some(l) => format!("{l} <{email}>"),
        None => format!("{name} <{email}>"),
    })
}

/// Environment for a session started in `cwd`: the co-author line, and
/// where the repo's workflow is on, its profile's CLI logins.
pub fn session_env(cwd: Option<&Path>, coauthor: Option<String>) -> Vec<(String, String)> {
    let mut env = Vec::new();
    if let Some(c) = coauthor {
        env.push((hex_git::hook::ENV_COAUTHOR.to_owned(), c));
    }
    let Some(cwd) = cwd else { return env };
    if !setup::enabled(cwd) {
        return env;
    }
    let settings = Settings::load();
    let git = Git::at(cwd);
    let profile = git
        .local("hex.profile")
        .and_then(|p| settings.profiles.get(&p).cloned())
        .filter(|p| !p.admin);
    env.extend(profile::cli_env(profile.as_ref()));
    env
}

/// The conventions text for an agent started in `cwd`, where the workflow
/// is on.
pub fn workflow_text(cwd: Option<&Path>) -> Option<String> {
    let cwd = cwd?;
    if !setup::enabled(cwd) {
        return None;
    }
    let text = hex_git::workflow::text(&Settings::load());
    // The installed copy may not be on the agent's PATH (Windows): name it.
    Some(match bin() {
        Ok(b) if !cfg!(unix) || !on_path("hex-git") => {
            text.replace("`hex-git pr`", &format!("`\"{}\" pr`", b.display()))
        }
        _ => text,
    })
}

fn on_path(program: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|p| std::env::split_paths(&p).any(|d| d.join(exe(program)).is_file()))
}

fn now() -> u64 {
    crate::session::now_ms()
}

fn short(sha: &str) -> &str {
    &sha[..sha.len().min(8)]
}

impl Daemon {
    /// Publish `work` now if its repo has hex's git workflow on; whether it
    /// started.
    pub(crate) fn auto_publish(self: &Arc<Self>, work: &WorkInfo) -> bool {
        // Verification was asked for and didn't pass: the user decides.
        if !setup::enabled(&work.folder) || (work.verify && !work.verified) {
            return false;
        }
        let daemon = self.clone();
        let id = work.id.clone();
        tokio::spawn(async move {
            if let Err(e) = daemon.publish_work(&id, false).await {
                tracing::warn!("couldn't publish work {id}: {e}");
            }
        });
        true
    }

    /// Publish a built piece of work: checks, push, then its PR. `manual`
    /// (the user asked): publish the branch as it is now, rather than only
    /// the commit the build finished at.
    pub(crate) async fn publish_work(
        self: &Arc<Self>,
        id: &str,
        manual: bool,
    ) -> Result<(), String> {
        let work = self.works.get(id).ok_or("there's no such piece of work")?;
        if work.stage != Stage::Done {
            return Err("it isn't built yet".into());
        }
        if !setup::enabled(&work.folder) {
            return Err("hex's git workflow is off for this repo; turn it on first (right-click the project in the sidebar)".into());
        }
        let mut began = false;
        self.update_work(id, None, |w| {
            if w.publish.as_ref().map(|p| p.state.as_str()) != Some("publishing") {
                w.publish = Some(PublishInfo {
                    state: "publishing".into(),
                    stage: None,
                    message: None,
                    branch: w.publish.as_ref().and_then(|p| p.branch.clone()),
                    commit: w.built_commit.clone(),
                    pr_number: w.publish.as_ref().and_then(|p| p.pr_number),
                    pr_url: w.publish.as_ref().and_then(|p| p.pr_url.clone()),
                    updated_ms: now(),
                });
                began = true;
            }
        });
        if !began {
            return Err("it's already being published".into());
        }
        let plan = crate::plans::latest(&work.folder);
        let verified = match (&work.verify_note, work.verify, work.verified) {
            (Some(n), _, true) => Some(n.clone()),
            (_, false, _) => Some("not verified (verification was off for this build)".into()),
            _ => Some("not verified (the verifier didn't finish)".into()),
        };
        let mut verified = verified;
        if manual && let (Some(built), Some(v)) = (&work.built_commit, verified.as_mut()) {
            v.push_str(&format!(" at {}", short(built)));
        }
        let req = hex_git::publish::Request {
            dir: work.folder.clone(),
            commit: if manual {
                None
            } else {
                work.built_commit.clone()
            },
            base: None,
            title: None,
            prose: work.pr_text.clone().unwrap_or_default(),
            plan: work.plan.map(|n| {
                if work.title.trim().is_empty() {
                    format!("PLAN.md revision {n}")
                } else {
                    format!("PLAN.md revision {n}: {}", work.title.trim())
                }
            }),
            verified,
            context: plan.map(|(_, t)| t).unwrap_or_default(),
            draft: true,
            skip_checks: false,
            sandboxed: work.sandboxed,
        };
        let result =
            tokio::task::spawn_blocking(move || hex_git::publish::publish(&req, &Settings::load()))
                .await
                .unwrap_or_else(|e| {
                    Err(hex_git::publish::Failure {
                        stage: hex_git::publish::Stage::Prepare,
                        message: format!("publishing stopped unexpectedly: {e}"),
                        pushed: None,
                    })
                });
        let builder = work.builder;
        match result {
            Ok(p) => {
                let line = p.line();
                self.update_work(
                    id,
                    Some((
                        "published",
                        None,
                        serde_json::json!({
                            "pr": p.pr.url, "number": p.pr.number, "commit": p.commit,
                            "branch": p.branch, "created": p.created,
                        }),
                    )),
                    |w| {
                        w.publish = Some(PublishInfo {
                            state: "published".into(),
                            stage: None,
                            message: Some(line.clone()),
                            branch: Some(p.branch.clone()),
                            commit: Some(p.commit.clone()),
                            pr_number: Some(p.pr.number),
                            pr_url: Some(p.pr.url.clone()),
                            updated_ms: now(),
                        })
                    },
                );
                Ok(())
            }
            Err(f) => {
                let stage = f.stage.label().to_owned();
                self.update_work(
                    id,
                    Some((
                        "publish_failed",
                        None,
                        serde_json::json!({"stage": stage, "error": f.message}),
                    )),
                    |w| {
                        let old = w.publish.clone();
                        w.publish = Some(PublishInfo {
                            state: "failed".into(),
                            stage: Some(stage.clone()),
                            message: Some(f.message.clone()),
                            branch: old.as_ref().and_then(|p| p.branch.clone()),
                            commit: f.pushed.clone().or(w.built_commit.clone()),
                            pr_number: old.as_ref().and_then(|p| p.pr_number),
                            pr_url: old.as_ref().and_then(|p| p.pr_url.clone()),
                            updated_ms: now(),
                        })
                    },
                );
                self.publish(DaemonMsg::Task {
                    task: TaskInfo {
                        id: now(),
                        title: format!("Couldn't publish {}", label_of(&work)),
                        detail: f.message.clone(),
                        state: "failed".into(),
                        path: None,
                        session: builder,
                    },
                });
                Err(f.message)
            }
        }
    }

    /// Follow the events hex's git hooks write: show failures on the
    /// session's pane, add them to its work's ledger, and pick up PRs an
    /// agent opened with `hex-git pr`.
    pub(crate) async fn follow_git_events(self: Arc<Self>) {
        hex_git::events::trim();
        // Only what happens from now on.
        let (_, mut offset) = hex_git::events::read_from(0);
        loop {
            tokio::time::sleep(std::time::Duration::from_secs(2)).await;
            let (events, next) =
                match tokio::task::spawn_blocking(move || hex_git::events::read_from(offset)).await
                {
                    Ok(r) => r,
                    Err(_) => continue,
                };
            offset = next;
            for e in events {
                self.git_event(e);
            }
        }
    }

    fn git_event(self: &Arc<Self>, e: hex_git::events::Event) {
        let session: Option<SessionId> = e.session.as_deref().and_then(|s| s.parse().ok());
        let work = session.and_then(|s| self.works.of_session(s));
        if let Some(w) = &work {
            crate::works::record(
                w,
                &format!("git_{}", e.step.replace('-', "_")),
                session
                    .and_then(|s| self.session(&s))
                    .map(|s| s.info())
                    .as_ref(),
                serde_json::json!({"ok": e.ok, "summary": e.summary}),
            );
        }
        if e.step == "publish" && e.ok {
            if let Some(w) = work {
                let url = e.detail.clone();
                let number = url
                    .as_deref()
                    .and_then(|u| u.trim_end_matches('/').rsplit('/').next())
                    .and_then(|n| n.parse().ok());
                self.update_work(&w.id, None, |w| {
                    w.publish = Some(PublishInfo {
                        state: "published".into(),
                        stage: None,
                        message: Some(e.summary.clone()),
                        branch: e.branch.clone(),
                        commit: None,
                        pr_number: number,
                        pr_url: url,
                        updated_ms: now(),
                    })
                });
            }
            return;
        }
        if e.ok {
            return;
        }
        let place = e
            .repo
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        self.publish(DaemonMsg::Task {
            task: TaskInfo {
                id: now(),
                title: format!("{} ({place})", capitalise(&e.summary)),
                detail: e.detail.unwrap_or(e.summary),
                state: "failed".into(),
                path: None,
                session,
            },
        });
    }
}

fn capitalise(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().collect::<String>() + c.as_str(),
        None => String::new(),
    }
}

fn label_of(work: &WorkInfo) -> String {
    if work.title.trim().is_empty() {
        crate::actions::tilde(&work.folder)
    } else {
        format!("\"{}\"", work.title.trim())
    }
}

/// The commit `dir`'s checkout is on.
pub fn head(dir: &Path) -> Option<String> {
    Git::at(dir).head()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coauthors_name_the_tool_and_a_pinned_model() {
        assert_eq!(
            coauthor(Some("codex"), None).unwrap(),
            "Codex <noreply@openai.com>"
        );
        assert_eq!(
            coauthor(Some("claude"), Some("claude-opus-5-5")).unwrap(),
            "Claude Opus 5.5 <noreply@anthropic.com>"
        );
        assert_eq!(
            coauthor(Some("claude"), Some("opus")).unwrap(),
            "Claude <noreply@anthropic.com>",
            "an alias isn't a model name"
        );
        assert!(coauthor(Some("other"), None).is_none());
    }
}
