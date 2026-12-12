//! The assistant's tools that do something: start a session, send a
//! message to one, bring one into view. The first two wait for the user's
//! approval (see `approvals.rs`), unless settings say not to ask.
//!
//! Each action is resolved fully before it's shown (spell, folder, model,
//! the exact text), and what was shown is what runs.

use crate::daemon::Daemon;
use crate::{approvals, repo, session::Session, spells::Options};
use crate::{plans, routing, second, works};
use hex_protocol::{
    AgentState, DaemonMsg, SessionId, SessionInfo, SpawnRequest,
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
pub(crate) fn tilde(path: &Path) -> String {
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
    team: Option<String>,
    second_opinion: Option<bool>,
    /// How the spell was picked, when none was named (for the card).
    route: Option<routing::Route>,
}

impl Daemon {
    /// The router's pick for `need`, from settings.toml's `[routing]` and
    /// the latest plan limits.
    pub(crate) fn route(&self, need: &routing::Need) -> Option<routing::Route> {
        self.router
            .route(&routing::Settings::load(), &self.limits, need, |t| {
                self.spells().has_tool(t)
            })
    }

    /// The installed spell that runs `tool`.
    pub(crate) fn spell_of(&self, tool: &dyn crate::adapters::Tool) -> Option<String> {
        self.spells()
            .for_tool(tool.id())
            .filter(|s| s.installed())
            .map(|s| s.name.clone())
    }

    /// The first spell in the order that can do it, limits aside.
    fn first_spell_name(&self, teams: bool) -> Result<String, String> {
        self.spells()
            .default_spell(teams)
            .map(|s| s.name.clone())
            .ok_or_else(|| {
                "No agent tool hex can use for this is installed (Claude Code or Codex, say). Install one, or name a spell.".to_owned()
            })
    }

    /// The spell to use when none was named, routed by plan limits, and
    /// the route (for a card to show, and offer to undo).
    pub(crate) fn routed_spell(
        &self,
        teams: bool,
    ) -> Result<(String, Option<routing::Route>), String> {
        let need = routing::Need {
            role: routing::Role::Lead,
            can: if teams {
                routing::Can::Teams
            } else {
                routing::Can::Run
            },
            avoid: None,
        };
        if let Some(route) = self.route(&need)
            && let Some(spell) = self.spell_of(route.tool)
        {
            return Ok((spell, Some(route)));
        }
        self.first_spell_name(teams).map(|s| (s, None))
    }

    /// The spell to use when none was named and there's no card to ask
    /// on: routed, switching when a tool is near its limit.
    pub(crate) fn default_spell_name(&self, teams: bool) -> Result<String, String> {
        let (spell, route) = self.routed_spell(teams)?;
        if let Some(note) = route.and_then(|r| r.note()) {
            tracing::info!("routing: {note}");
        }
        Ok(spell)
    }

    /// Where new work would start, for the app: routed when `from` is
    /// `None`; else `from`, unless it's near its limit and another tool has
    /// room.
    pub(crate) fn route_info(&self, teams: bool, from: Option<&str>) -> hex_protocol::RouteInfo {
        let settings = routing::Settings::load();
        let need = routing::Need {
            role: routing::Role::Lead,
            can: if teams {
                routing::Can::Teams
            } else {
                routing::Can::Run
            },
            avoid: None,
        };
        let info =
            |tool: &dyn crate::adapters::Tool, preferred: &dyn crate::adapters::Tool, note| {
                hex_protocol::RouteInfo {
                    tool: Some(tool.id().to_owned()),
                    spell: self.spell_of(tool),
                    preferred: Some(preferred.id().to_owned()),
                    note,
                    ask: settings.fallback == routing::Fallback::Ask,
                }
            };
        let from = from.and_then(crate::adapters::get);
        match from {
            Some(f) => match self
                .router
                .room(&settings, &self.limits, f, routing::Role::Lead)
            {
                Ok(()) => info(f, f, None),
                Err(skip) => match self.route(&need) {
                    Some(r)
                        if r.tool.id() != f.id()
                            && !r.all_near
                            && settings.fallback != routing::Fallback::Never =>
                    {
                        let note = format!(
                            "{}, so this can start on {} instead.",
                            skip.why,
                            r.tool.name()
                        );
                        info(r.tool, f, Some(note))
                    }
                    _ => info(f, f, Some(skip.why)),
                },
            },
            None => match self.route(&need) {
                Some(r) => info(r.tool, r.preferred, r.note()),
                None => hex_protocol::RouteInfo::default(),
            },
        }
    }

    /// For a spell that was named (so not routed): its tool is near its
    /// limit.
    fn limit_warning(&self, spell: &str) -> Option<String> {
        let tool = self.spells().get(spell)?.tool()?;
        self.router.warning(
            &routing::Settings::load(),
            &self.limits,
            tool,
            routing::Role::Lead,
        )
    }

    /// The card's lines and choice for how the tool was picked.
    fn route_on_card(
        &self,
        route: Option<&routing::Route>,
        spell: &str,
        details: &mut Vec<(String, String)>,
        choices: &mut Vec<hex_protocol::Choice>,
    ) {
        match route {
            Some(r) => {
                if let Some(note) = r.note() {
                    details.push(("Limits".into(), note));
                }
                choices.extend(r.choice(&self.router));
            }
            None => {
                if let Some(warning) = self.limit_warning(spell) {
                    details.push(("Limits".into(), warning));
                }
            }
        }
    }

    /// The spell after the card: the routed one, or (unticked) the one the
    /// order would have used.
    fn route_answered(
        &self,
        route: Option<&routing::Route>,
        spell: String,
        picked: &std::collections::BTreeMap<String, bool>,
    ) -> String {
        let Some(r) = route else {
            return spell;
        };
        let tool = r.answered(&self.router, picked);
        let current = self.spells().get(&spell).and_then(|s| s.tool_id());
        if current == Some(tool.id()) {
            return spell;
        }
        self.spell_of(tool).unwrap_or(spell)
    }

    /// The second pass on a plan made by a session of `spell`.
    fn second_policy(&self, spell: &str) -> second::Policy {
        let program = self.spells().get(spell).and_then(|s| s.tool_id());
        second::Policy::load(
            &self.teams.read(),
            &self.spells(),
            program,
            Some(&|need| self.route(need)),
        )
    }

    /// Run the action tool `name` for `caller`.
    pub(crate) async fn act(
        self: &Arc<Self>,
        name: &str,
        input: &Value,
        caller: &str,
        from: Option<SessionId>,
        gone: watch::Receiver<bool>,
    ) -> Result<String, String> {
        // A team's or a checker's tool: only from a session started with it
        // (the MCP server's scope is only what the session was given; hexd
        // checks it here, by the calling session's role).
        let own = |list: &[&str]| list.contains(&name);
        if own(hex_protocol::assistant::TEAM_TOOLS) || own(hex_protocol::assistant::REVIEW_TOOLS) {
            // A session's program can call before hexd has registered it.
            let mut session = None;
            for _ in 0..20 {
                session = from.and_then(|id| self.session(&id));
                if session.is_some() || from.is_none() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            let allowed = session.is_some_and(|s| s.allows(name));
            if !allowed {
                return Err(format!(
                    "{name} is only for the sessions hex starts for it (a team's, or a checker's)"
                ));
            }
        }
        let infos: Vec<SessionInfo> = self.all_sessions().iter().map(|s| s.info()).collect();
        let text = |key: &str| input[key].as_str().map(str::trim).filter(|s| !s.is_empty());
        match name {
            "show_session" => {
                let info = resolve(text("session").unwrap_or_default(), &infos)?;
                self.publish(DaemonMsg::ShowSession { session: info.id });
                Ok(format!("{} is now in view.", label(&info)))
            }
            "cast_session" => {
                let mut cast = self.resolve_cast(input, &infos)?;
                let (title, mut details) = self.describe_cast(&cast);
                if let Some(why) = text("reason") {
                    details.insert(0, ("Why".into(), why.to_owned()));
                }
                // A team's second opinion is decided here, once, rather than
                // with another card when its plan is ready.
                let policy = self.second_policy(&cast.spell);
                let mut choices = match &cast.team {
                    Some(_) if policy.when != second::When::Never => vec![hex_protocol::Choice {
                        key: "second_opinion".into(),
                        label: format!("Get a second opinion on the plan from {}", policy.who()),
                        on: cast
                            .second_opinion
                            .unwrap_or(policy.when == second::When::Always),
                    }],
                    _ => Vec::new(),
                };
                self.route_on_card(cast.route.as_ref(), &cast.spell, &mut details, &mut choices);
                if let (Some(_), Some(note)) = (&cast.team, &policy.note) {
                    details.push(("Second opinion".into(), note.clone()));
                }
                let picked = self
                    .approve_with(caller, title, details, choices, gone)
                    .await?;
                if let Some(on) = picked.get("second_opinion") {
                    cast.second_opinion = Some(*on);
                }
                cast.spell = self.route_answered(cast.route.as_ref(), cast.spell, &picked);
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
                check_typeable(&message)?;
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
            "finish_build" => {
                let from = from.ok_or("finish_build only works inside a session hex started")?;
                let summary = text("summary").unwrap_or_default().to_owned();
                let pr = text("pr")
                    .map(str::to_owned)
                    .filter(|t| !t.trim().is_empty());
                self.finish_build(from, &summary, pr).await
            }
            "save_review" => {
                let from = from.ok_or("save_review only works inside a session hex started")?;
                let review = input["review"]
                    .as_str()
                    .unwrap_or_default()
                    .trim()
                    .to_owned();
                if review.is_empty() {
                    return Err("the review is empty".into());
                }
                std::fs::write(second::review_file(from), review)
                    .map_err(|e| format!("couldn't save the review: {e}"))?;
                Ok("Saved; the planner has it now. hex will close this session.".into())
            }
            "save_plan" => {
                let from = from.ok_or("save_plan only works inside a session hex started")?;
                let info = self.session(&from).ok_or("that session has closed")?.info();
                let folder = info.cwd.clone().ok_or("this session has no folder")?;
                let plan = input["plan"].as_str().unwrap_or_default().trim().to_owned();
                if plan.is_empty() {
                    return Err("the plan is empty".into());
                }
                let kind = match input["kind"].as_str().map(str::trim) {
                    None | Some("") => None,
                    Some(k) if hex_protocol::PLAN_KINDS.contains(&k) => Some(k.to_owned()),
                    Some(k) => {
                        return Err(format!(
                            "kind {k:?} isn't one of {}",
                            hex_protocol::PLAN_KINDS.join(", ")
                        ));
                    }
                };
                let path = folder.join("PLAN.md");
                let revision = tokio::task::spawn_blocking(move || {
                    let n = plans::save(&folder, &plan)?;
                    if let Some(k) = kind {
                        plans::save_kind(&folder, n, &k)?;
                    }
                    anyhow::Ok(n)
                })
                .await
                .map_err(|e| e.to_string())?
                .map_err(|e| format!("couldn't save the plan: {e:#}"))?;
                if let Some(work) = self.works.of_session(from) {
                    let title = std::fs::read_to_string(&path)
                        .ok()
                        .and_then(|t| {
                            t.lines()
                                .map(|l| l.trim_start_matches('#').trim().to_owned())
                                .find(|l| !l.is_empty())
                        })
                        .unwrap_or_default();
                    self.update_work(
                        &work.id,
                        Some((
                            "plan_saved",
                            Some(&info),
                            serde_json::json!({"revision": revision}),
                        )),
                        |w| {
                            w.plan = Some(revision);
                            w.title = title;
                        },
                    );
                }
                self.publish(DaemonMsg::DocUpdated {
                    path,
                    session: Some(from),
                    kind: "plan".into(),
                });
                Ok(format!(
                    "Saved as PLAN.md (revision {revision}) in {}. Refer to PLAN.md rather than repeating it.",
                    info.cwd.as_deref().map(tilde).unwrap_or_default()
                ))
            }
            "second_opinion" => {
                let from = from.ok_or("second_opinion only works inside a session hex started")?;
                let info = self.session(&from).ok_or("that session has closed")?.info();
                let folder = info.cwd.clone().ok_or("this session has no folder")?;
                let policy = self.second_policy(&info.spell);
                if policy.when == second::When::Never {
                    // Not an error: the plan is fine without one.
                    return Ok(match &policy.missing {
                        Some(why) => format!("No second opinion: {why}. Carry on without it."),
                        None => "The second opinion is turned off in hex's settings; carry on without it.".into(),
                    });
                }
                let (revision, plan) =
                    plans::latest(&folder).ok_or("save the plan with save_plan first")?;
                if let Some(done) = plans::review(&folder, revision) {
                    return Ok(format!(
                        "Revision {revision} already had its second opinion (one per revision):\n\n{}",
                        second::for_lead(&done)
                    ));
                }
                let brief = text("brief").unwrap_or("(no brief given)").to_owned();
                let files: Vec<String> = input["files"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|f| f.as_str().map(str::to_owned))
                    .collect();
                let mode = if policy.independent {
                    "independent plan"
                } else {
                    "review"
                };
                // The choice made when the session started wins over asking.
                let chosen = self.session(&from).and_then(|s| s.options().second_opinion);
                if chosen == Some(false) {
                    return Err(
                        "The user chose no second opinion for this session; carry on without it."
                            .into(),
                    );
                }
                if policy.when == second::When::Ask && chosen != Some(true) {
                    let details = vec![
                        (
                            "Session".into(),
                            format!("{} ({})", label(&info), short(info.id)),
                        ),
                        ("Plan".into(), format!("PLAN.md, revision {revision}")),
                        ("Mode".into(), mode.into()),
                        (
                            "Runs".into(),
                            format!("{}, read-only, in {}", policy.who(), tilde(&folder)),
                        ),
                        ("Brief".into(), brief.clone()),
                    ];
                    let mut details = details;
                    if let Some(note) = &policy.note {
                        details.push(("Limits".into(), note.clone()));
                    }
                    let title = format!("Get a second opinion from {}", policy.who());
                    // "ask" asks even when other actions don't: it's spend on
                    // another subscription.
                    if !self.has_window() {
                        return Err("The second pass needs approval and no hex window is open; carry on without it.".into());
                    }
                    self.approvals
                        .ask(&self.events, caller, title, details, gone)
                        .await?;
                }
                let prompt = second::prompt(&policy, &plan, &brief, &files);
                let file = policy.file_name();
                let task = |state: &str, detail: String| DaemonMsg::Task {
                    task: hex_protocol::TaskInfo {
                        id: revision as u64 ^ (from.0.as_u128() as u64),
                        title: format!(
                            "{} is giving a second opinion on {}",
                            policy.who(),
                            label(&info)
                        ),
                        detail,
                        state: state.into(),
                        path: (state == "done").then(|| folder.join(&file)),
                        session: Some(from),
                    },
                };
                // A piece of work shows its review in its own slot; only a
                // failure needs a card there.
                let work = self.works.of_session(from);
                let card = |msg: DaemonMsg| {
                    if work.is_none() {
                        self.publish(msg);
                    }
                };
                card(task(
                    "running",
                    format!("{mode} of PLAN.md revision {revision}, read-only"),
                ));
                let outcome = match self
                    .review_in_session(
                        &policy,
                        &folder,
                        &prompt,
                        work.as_ref(),
                        info.runtime(),
                        "reviewer",
                        serde_json::json!({"revision": revision, "runner": policy.who()}),
                    )
                    .await
                {
                    Ok(o) => o,
                    Err(e) => {
                        self.publish(task("failed", e.clone()));
                        if let Some(w) = &work {
                            self.update_work(
                                &w.id,
                                Some(("review_failed", None, serde_json::json!({"error": e}))),
                                |w| {
                                    w.reviewer = None;
                                    w.stage = hex_protocol::Stage::Reconciling;
                                },
                            );
                        }
                        return Err(e);
                    }
                };
                if let Some(w) = &work {
                    self.update_work(
                        &w.id,
                        Some((
                            "review_finished",
                            None,
                            serde_json::json!({"revision": revision, "runner": policy.who(), "usage": outcome.usage}),
                        )),
                        |w| {
                            w.reviewer = None;
                            w.reviewed = true;
                            w.stage = hex_protocol::Stage::Reconciling;
                        },
                    );
                }
                let detail = match &outcome.usage {
                    Some(u) => format!("Done: {u}. Saved to {file}."),
                    None => format!("Done. Saved to {file}."),
                };
                let saved = {
                    let (folder, file, text) = (folder.clone(), file.clone(), outcome.text.clone());
                    tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
                        std::fs::write(folder.join(&file), format!("{}\n", text.trim_end()))?;
                        plans::save_review(&folder, revision, &text)
                    })
                    .await
                    .map_err(|e| e.to_string())?
                };
                if let Err(e) = saved {
                    tracing::warn!("couldn't save the second opinion: {e:#}");
                }
                card(task("done", detail));
                self.publish(DaemonMsg::DocUpdated {
                    path: folder.join(&file),
                    session: Some(from),
                    kind: "review".into(),
                });
                let used = outcome
                    .usage
                    .map(|u| format!(", using {u}"))
                    .unwrap_or_default();
                Ok(format!(
                    "{} gave its {mode} of revision {revision}{used}; saved to {file}.\n\n{}\n\n\
                     Now reconcile: update the plan with save_plan where it's right, and say briefly where you \
                     disagree and why. Don't ask for another second opinion on the same plan.",
                    policy.who(),
                    second::for_lead(&outcome.text)
                ))
            }
            "build_from_plan" => {
                let folder = if let Some(id) = text("session") {
                    resolve(id, &infos)?
                        .cwd
                        .ok_or("that session has no folder")?
                } else if let Some(folder) = text("folder") {
                    expand(folder)
                } else if let Some(project) = text("project") {
                    infos
                        .iter()
                        .filter_map(|s| s.repo.as_ref())
                        .find(|r| r.name.eq_ignore_ascii_case(project))
                        .map(|r| r.root.clone())
                        .ok_or_else(|| format!("no project called {project} is open in hex"))?
                } else {
                    return Err(
                        "say which plan: session (the planning session), folder or project".into(),
                    );
                };
                let revision = input["revision"].as_u64().map(|n| n as u32);
                let (n, plan) = Self::plan_for_build(&folder, revision)?;
                let (spell, route) = match text("spell") {
                    Some(s) => (s.to_owned(), None),
                    None => self.routed_spell(true)?,
                };
                let team_for = |spell: &str| {
                    text("team").map(str::to_owned).or_else(|| {
                        let program = self.spells().get(spell).and_then(|s| s.tool_id());
                        crate::teams::supports(program).then(|| "build".to_owned())
                    })
                };
                let team = team_for(&spell);
                let title_line = plan
                    .lines()
                    .map(|l| l.trim_start_matches('#').trim())
                    .find(|l| !l.is_empty())
                    .unwrap_or("the plan")
                    .to_owned();
                let mut details = vec![
                    ("Plan".into(), format!("PLAN.md revision {n}: {title_line}")),
                    ("Folder".into(), tilde(&folder)),
                    ("Runs".into(), spell.clone()),
                ];
                if let Some(t) = &team {
                    details.push(("Team".into(), t.clone()));
                }
                // A plan on the main clone is built on a branch of its own.
                let branch = {
                    let f = folder.clone();
                    let on_main = tokio::task::spawn_blocking(move || {
                        repo::details(&f).ok().is_some_and(|d| {
                            dunce::canonicalize(&d.root).ok() == dunce::canonicalize(&f).ok()
                        })
                    })
                    .await
                    .unwrap_or(false);
                    on_main.then(|| {
                        text("branch").map(str::to_owned).unwrap_or_else(|| {
                            plans::branch_for(&title_line, plans::kind(&folder, n).as_deref())
                        })
                    })
                };
                if let Some(b) = &branch {
                    details.push((
                        "Branch".into(),
                        format!(
                            "{b}, new, in {} (the plan is on the main clone)",
                            tilde(&repo::worktree_path(&folder, b))
                        ),
                    ));
                }
                details.push(("First message".into(), build_brief(n, "")));
                // Whether the build gets verified is decided here, once.
                let verify = self.verify_policy(&spell);
                let mut choices = match (&team, verify.when) {
                    (Some(_), w) if w != second::When::Never => vec![hex_protocol::Choice {
                        key: "verify".into(),
                        label: format!("Verify the build when it's done, on {}", verify.who()),
                        on: input["verify"]
                            .as_bool()
                            .unwrap_or(w == second::When::Always),
                    }],
                    _ => Vec::new(),
                };
                self.route_on_card(route.as_ref(), &spell, &mut details, &mut choices);
                if let (Some(_), Some(note)) = (&team, &verify.note) {
                    details.push(("Verifier".into(), note.clone()));
                }
                let picked = self
                    .approve_with(
                        caller,
                        format!("Start building from the plan in {}", tilde(&folder)),
                        details,
                        choices,
                        gone,
                    )
                    .await?;
                let spell = self.route_answered(route.as_ref(), spell, &picked);
                let team = team_for(&spell);
                let info = self
                    .build_from_plan(
                        folder,
                        Some(n),
                        Some(spell),
                        team,
                        picked.get("verify").copied(),
                        branch,
                    )
                    .await?;
                self.publish(DaemonMsg::ShowSession { session: info.id });
                Ok(format!(
                    "Started the builder {} ({}) from revision {n}.",
                    label(&info),
                    short(info.id)
                ))
            }
            other => Err(format!("there is no tool called {other}")),
        }
    }

    /// Run the second pass in a session of its own, beside the planner, so it
    /// can be watched; falls back to running it in the background where a
    /// terminal can't show it.
    /// Run a checker (`role`: the second opinion's "reviewer", or the
    /// "verifier") as a session in `folder`, beside the work it checks, and
    /// wait for its answer. `started` goes in the ledger.
    #[allow(clippy::too_many_arguments)]
    async fn review_in_session(
        &self,
        policy: &second::Policy,
        folder: &Path,
        prompt: &str,
        work: Option<&hex_protocol::WorkInfo>,
        runtime: hex_protocol::Runtime,
        role: &str,
        started: serde_json::Value,
    ) -> Result<second::Outcome, String> {
        // Checkers reach hex's tools from a local sandbox, not yet from
        // Docker's cloud: those run here.
        let runtime = match runtime {
            hex_protocol::Runtime::Cloud => hex_protocol::Runtime::Host,
            r => r,
        };
        let start = crate::session::Start::new();
        let hexd = crate::adapters::hexd_exe().map_err(|e| e.to_string())?;
        let ctx = second::Ctx {
            session: start.id,
            socket: &self.socket_addr,
            hexd: &hexd,
            gateway: (runtime == hex_protocol::Runtime::Sandbox)
                .then_some(crate::sandbox::MCP_GATEWAY),
        };
        let description = match role {
            "verifier" => format!("Verifying the build, on {}", policy.who()),
            _ => format!("Second opinion from {}", policy.who()),
        };
        let as_role = if role == "verifier" {
            crate::adapters::Role::Verifier
        } else {
            crate::adapters::Role::Reviewer
        };
        let Some(r) = second::reviewer(&self.spells(), policy, as_role, prompt, description, &ctx)
        else {
            return second::run(&self.spells(), policy, folder, prompt).await;
        };
        if let Err(e) = crate::adapters::trust(r.spell.tool_id(), folder) {
            tracing::warn!(
                "couldn't trust {} for the reviewer: {e:#}",
                folder.display()
            );
        }
        let out = second::review_file(start.id);
        let _ = std::fs::remove_file(&out);
        let request = SpawnRequest {
            spell: r.spell.name.clone(),
            cwd: Some(folder.to_path_buf()),
            cols: COLS,
            rows: ROWS,
            model: policy.model.clone(),
            prompt: Some(r.prompt.clone()),
            runtime,
            ..SpawnRequest::default()
        };
        let start = crate::session::Start {
            hex_tools: hex_protocol::assistant::REVIEW_TOOLS,
            ..start
        };
        let mut extra = r.extra;
        crate::adapters::pass_instructions(r.spell.tool(), Some(folder), &mut extra);
        let reviewer = self.spawn_spell(&r.spell, request, start, extra)?;
        if let Some(w) = work {
            if let Some(s) = self.session(&reviewer.id) {
                s.set_work(Some(hex_protocol::WorkTag {
                    id: w.id.clone(),
                    role: role.into(),
                }));
            }
            let info = self.session(&reviewer.id).map(|s| s.info());
            let verifying = role == "verifier";
            self.update_work(
                &w.id,
                Some((
                    if verifying {
                        "verify_started"
                    } else {
                        "review_started"
                    },
                    info.as_ref(),
                    started,
                )),
                |w| {
                    if verifying {
                        w.verifier = Some(reviewer.id);
                        w.stage = hex_protocol::Stage::Verifying;
                    } else {
                        w.reviewer = Some(reviewer.id);
                        w.stage = hex_protocol::Stage::Reviewing;
                    }
                },
            );
        }
        // Wait for its save_review (or for it to end, or the time limit),
        // then end it: it has nothing more to do.
        let deadline = std::time::Instant::now() + Duration::from_secs(20 * 60);
        let text = loop {
            let text = std::fs::read_to_string(&out).unwrap_or_default();
            let session = self.session(&reviewer.id);
            if !text.trim().is_empty() {
                if let Some(s) = session {
                    let _ = s.kill();
                }
                break text;
            }
            match session {
                Some(s) if !s.is_exited() => {
                    if std::time::Instant::now() > deadline {
                        let _ = s.kill();
                        return Err(format!("{} didn't finish within 20 minutes", policy.who()));
                    }
                }
                _ => {
                    return Err(format!("{} ended without saving a review", policy.who()));
                }
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        };
        let _ = std::fs::remove_file(&out);
        Ok(second::Outcome { text, usage: None })
    }

    /// Build a piece of work that's ready: its planner ends and a builder
    /// starts from the latest plan, in the same slot.
    pub(crate) async fn build_work(
        &self,
        id: &str,
        verify: Option<bool>,
        spell: Option<String>,
        branch: Option<String>,
    ) -> Result<SessionInfo, String> {
        use hex_protocol::Stage;
        let work = self.works.get(id).ok_or("that piece of work isn't known")?;
        match work.stage {
            Stage::Ready => {}
            Stage::Planning | Stage::Reconciling => {
                return Err(
                    "The planner is still working on the plan; build once it's done.".into(),
                );
            }
            Stage::Reviewing => {
                return Err("The second opinion is still running; build once it's in.".into());
            }
            Stage::Building | Stage::Verifying | Stage::Done => {
                return Err("This is already being built.".into());
            }
        }
        // The planner's tool, unless the user picked another (its limits).
        let spell = spell.filter(|s| !s.is_empty()).or_else(|| {
            work.planner
                .and_then(|p| self.session(&p))
                .map(|s| s.info().spell)
        });
        self.build_from_plan(work.folder.clone(), None, spell, None, verify, branch)
            .await
    }

    /// The plan revision to build from (the latest when `None`): (n, text).
    fn plan_for_build(folder: &Path, revision: Option<u32>) -> Result<(u32, String), String> {
        let latest =
            plans::latest(folder).ok_or_else(|| format!("{} has no saved plan", tilde(folder)))?;
        match revision {
            None => Ok(latest),
            Some(n) => plans::revision(folder, n)
                .map(|text| (n, text))
                .ok_or_else(|| {
                    format!(
                        "there's no revision {n} of the plan (the latest is {})",
                        latest.0
                    )
                }),
        }
    }

    /// Start a builder in `folder` from plan `revision`. An older revision is
    /// restored as PLAN.md first, so the builder reads exactly that plan.
    pub(crate) async fn build_from_plan(
        &self,
        folder: PathBuf,
        revision: Option<u32>,
        spell: Option<String>,
        team: Option<String>,
        verify: Option<bool>,
        branch: Option<String>,
    ) -> Result<SessionInfo, String> {
        let (n, text) = Self::plan_for_build(&folder, revision)?;
        // The piece of work this plan belongs to: the builder runs where its
        // planner did (a sandboxed plan is built in a sandbox).
        let real = dunce::canonicalize(&folder).unwrap_or_else(|_| folder.clone());
        let work = self.works.all().into_iter().rev().find(|w| {
            !matches!(
                w.stage,
                hex_protocol::Stage::Building | hex_protocol::Stage::Done
            ) && dunce::canonicalize(&w.folder).unwrap_or_else(|_| w.folder.clone()) == real
        });
        let runtime = work
            .as_ref()
            .and_then(|w| w.planner)
            .and_then(|p| self.session(&p))
            .map_or_else(Default::default, |p| p.info().runtime());
        // A plan made on the main clone is built on a branch of its own:
        // a new worktree, with the plan (and its kind) as its first revision.
        let (folder, n) = match branch
            .map(|b| b.trim().to_owned())
            .filter(|b| !b.is_empty())
        {
            None => (folder, n),
            Some(branch) => {
                let (from, plan, kind) = (folder.clone(), text.clone(), plans::kind(&folder, n));
                let moved = tokio::task::spawn_blocking(move || {
                    let wt = crate::repo::create_worktree(&from, &branch, true)?;
                    let first = plans::save(&wt, &plan)?;
                    if let Some(k) = kind {
                        plans::save_kind(&wt, first, &k)?;
                    }
                    anyhow::Ok((wt, first))
                })
                .await
                .map_err(|e| e.to_string())?
                .map_err(|e| format!("couldn't make the build's worktree: {e:#}"))?;
                if let Some(w) = &work {
                    let to = moved.0.clone();
                    self.update_work(
                        &w.id,
                        Some((
                            "moved_to_worktree",
                            None,
                            serde_json::json!({"folder": to, "revision": n}),
                        )),
                        |w| w.folder = to,
                    );
                }
                moved
            }
        };
        let work = work.and_then(|w| self.works.get(&w.id));
        let current = std::fs::read_to_string(folder.join("PLAN.md")).unwrap_or_default();
        let (built_from, note) = if current.trim_end() == text.trim_end() {
            (n, String::new())
        } else {
            let (f, t) = (folder.clone(), text.clone());
            let restored = tokio::task::spawn_blocking(move || plans::save(&f, &t))
                .await
                .map_err(|e| e.to_string())?
                .map_err(|e| format!("couldn't restore revision {n}: {e:#}"))?;
            self.publish(DaemonMsg::DocUpdated {
                path: folder.join("PLAN.md"),
                session: None,
                kind: "edit".into(),
            });
            (restored, format!(", restored from revision {n}"))
        };
        let spell = match spell {
            Some(s) => s,
            None => self.default_spell_name(true)?,
        };
        // Verifying needs the builder to say when it's done (finish_build,
        // a team tool), so only a team build can be verified.
        // (And only when there's a tool to run the verifier on.)
        let policy = self.verify_policy(&spell);
        let verify =
            policy.missing.is_none() && verify.unwrap_or(policy.when == second::When::Always);
        let team = team.or_else(|| {
            let program = self.spells().get(&spell).and_then(|s| s.tool_id());
            crate::teams::supports(program).then(|| "build".to_owned())
        });
        let builder = self.spawn_session(SpawnRequest {
            spell,
            cwd: Some(folder.clone()),
            cols: COLS,
            rows: ROWS,
            prompt: Some(build_brief(built_from, &note)),
            team,
            runtime,
            ..SpawnRequest::default()
        })?;
        // It moves on: the planner's job is done (end it; its conversation
        // id is in the ledger), and the builder takes its place.
        let Some(work) = work else { return Ok(builder) };
        if let Some(planner) = work.planner.and_then(|p| self.session(&p)) {
            works::record(
                &work,
                "planner_ended",
                Some(&planner.info()),
                serde_json::json!({}),
            );
            if let Err(e) = planner.kill() {
                tracing::warn!("couldn't end the planner: {e}");
            }
        }
        let session = self
            .session(&builder.id)
            .ok_or("the builder exited at once")?;
        session.set_work(Some(hex_protocol::WorkTag {
            id: work.id.clone(),
            role: "builder".into(),
        }));
        let info = session.info();
        self.update_work(
            &work.id,
            Some((
                "build_started",
                Some(&info),
                serde_json::json!({"revision": built_from}),
            )),
            |w| {
                w.builder = Some(builder.id);
                w.stage = hex_protocol::Stage::Building;
                w.verify = verify;
                w.verified = false;
                // Sticky: once a sandbox has had the folder, it has.
                w.sandboxed |= runtime == hex_protocol::Runtime::Sandbox;
            },
        );
        Ok(info)
    }

    /// The verifier for a build by a session of `spell`.
    fn verify_policy(&self, spell: &str) -> second::Policy {
        let program = self.spells().get(spell).and_then(|s| s.tool_id());
        second::Policy::for_agent(
            &self.teams.read(),
            &self.spells(),
            program,
            "verifier",
            second::When::load(&["build", "verify"]),
            Some(&|need| self.route(need)),
        )
    }

    /// The builder of a piece of work said it's finished: verify the build
    /// (once), sending the findings settings pick back to the builder, or
    /// call it done.
    async fn finish_build(
        self: &Arc<Self>,
        from: SessionId,
        summary: &str,
        pr: Option<String>,
    ) -> Result<String, String> {
        use hex_protocol::Stage;
        let Some(work) = self
            .works
            .of_session(from)
            .filter(|w| w.builder == Some(from))
        else {
            return Ok("Noted.".into());
        };
        // A verify that didn't finish (built, not verified) can be retried.
        let unverified = |w: &hex_protocol::WorkInfo| {
            w.stage == Stage::Done && w.verify && !w.verified && w.verifier.is_none()
        };
        if work.stage != Stage::Building && !unverified(&work) {
            return Ok("Noted.".into());
        }
        let info = self.session(&from).map(|s| s.info());
        let spell = info.as_ref().map(|i| i.spell.clone()).unwrap_or_default();
        let policy = self.verify_policy(&spell);
        // One verify round per build (the fixes for its findings aren't
        // re-checked: the push checks still run on what's published).
        let verify = work.verify && !work.verified && policy.missing.is_none();
        if verify {
            // Claim it before anything waits, so a second call doesn't
            // start another verifier.
            let mut claimed = false;
            self.update_work(&work.id, None, |w| {
                if w.stage == Stage::Building || unverified(w) {
                    w.stage = Stage::Verifying;
                    claimed = true;
                }
            });
            if !claimed {
                return Ok("hex is already verifying this build; wait for what it sends.".into());
            }
        }
        // What gets verified and published: the commit it finished at.
        let folder = work.folder.clone();
        let commit = tokio::task::spawn_blocking(move || hex_git::git::Git::at(&folder).head())
            .await
            .ok()
            .flatten();
        let pr_text = pr.unwrap_or_else(|| format!("## Summary\n\n{}", summary.trim()));
        if !verify {
            let Some(work) = self.update_work(
                &work.id,
                Some((
                    "build_finished",
                    info.as_ref(),
                    serde_json::json!({"summary": summary, "commit": commit}),
                )),
                |w| {
                    w.stage = Stage::Done;
                    w.built_commit = commit.clone();
                    w.pr_text = Some(pr_text.clone());
                },
            ) else {
                return Ok("Thanks; hex has marked this work as built.".into());
            };
            return Ok(match self.auto_publish(&work) {
                true => "Thanks; hex has marked this work as built and is publishing it (checks, push, PR). Don't push or open a PR yourself.".into(),
                false => "Thanks; hex has marked this work as built.".into(),
            });
        }
        self.update_work(&work.id, None, |w| {
            w.built_commit = commit.clone();
            w.pr_text = Some(pr_text.clone());
        });
        let (revision, _) = plans::latest(&work.folder).unwrap_or((0, String::new()));
        let prompt = format!(
            "You're verifying a build another model just finished, from the plan in PLAN.md (revision \
             {revision}). Check the work; don't change anything.\n\n\
             The builder's summary (it says where the work is, e.g. a branch or worktree):\n{summary}\n\n\
             Read only what you need to check a point.\n\n{}\n\n\
             Write each finding as its own top-level bullet starting with its tag, e.g. \
             `- [blocker] …`.",
            policy.instructions.trim()
        );
        let daemon = self.clone();
        let who = policy.who();
        tokio::spawn(async move {
            daemon.verify(work, policy, prompt, from).await;
        });
        Ok(format!(
            "Thanks. {who} is verifying the build now; if it finds something to fix, you'll get it as \
             the next message. Don't call finish_build again until you've fixed what it sends."
        ))
    }

    async fn verify(
        self: &Arc<Self>,
        work: hex_protocol::WorkInfo,
        policy: second::Policy,
        prompt: String,
        builder: SessionId,
    ) {
        use hex_protocol::Stage;
        let folder = work.folder.clone();
        // Where the builder ran: a sandboxed build is checked (its tests
        // run) in a sandbox too.
        let runtime = self
            .session(&builder)
            .map_or_else(Default::default, |s| s.info().runtime());
        let outcome = self
            .review_in_session(
                &policy,
                &folder,
                &prompt,
                Some(&work),
                runtime,
                "verifier",
                serde_json::json!({"runner": policy.who()}),
            )
            .await;
        let text = match outcome {
            Ok(o) => o.text,
            Err(e) => {
                self.update_work(
                    &work.id,
                    Some(("verify_failed", None, serde_json::json!({"error": e}))),
                    |w| {
                        // Not verified: the next finish_build tries again,
                        // and nothing is published automatically.
                        w.verifier = None;
                        w.verified = false;
                        w.verify_note = None;
                        w.stage = Stage::Done;
                    },
                );
                self.publish(DaemonMsg::Task {
                    task: hex_protocol::TaskInfo {
                        id: crate::session::now_ms(),
                        title: format!("Couldn't verify the build in {}", tilde(&folder)),
                        detail: e,
                        state: "failed".into(),
                        path: None,
                        session: Some(builder),
                    },
                });
                return;
            }
        };
        let path = folder.join("VERIFY.md");
        if let Err(e) = std::fs::write(&path, format!("{}\n", text.trim_end())) {
            tracing::warn!("couldn't write VERIFY.md: {e}");
        }
        self.publish(DaemonMsg::DocUpdated {
            path: path.clone(),
            session: Some(builder),
            kind: "verify".into(),
        });
        let fix = crate::approvals::setting_list(&["build", "verify", "fix"])
            .unwrap_or_else(|| vec!["blocker".into(), "suggestion".into()]);
        let findings = findings(&text, &fix);
        let counts = serde_json::json!({
            "sent": findings.len(),
            "runner": policy.who(),
        });
        if findings.is_empty() {
            let note = format!("by {}, nothing to fix", policy.who());
            if let Some(work) = self.update_work(&work.id, Some(("verified", None, counts)), |w| {
                w.verifier = None;
                w.verified = true;
                w.verify_note = Some(note);
                w.stage = Stage::Done;
            }) {
                self.auto_publish(&work);
            }
            return;
        }
        let note = format!(
            "by {}; {} finding{} sent to the builder and fixed after",
            policy.who(),
            findings.len(),
            if findings.len() == 1 { "" } else { "s" }
        );
        self.update_work(&work.id, Some(("verified", None, counts)), |w| {
            w.verifier = None;
            w.verified = true;
            w.verify_note = Some(note);
            w.stage = Stage::Building;
        });
        let message = format!(
            "{} verified the build and found these to fix:\n\n{}\n\nFix them, commit, then call finish_build \
             again with a short summary. The full report is in VERIFY.md.",
            policy.who(),
            findings.join("\n")
        );
        // The builder may still be finishing its turn: wait for its prompt.
        for _ in 0..240 {
            match self.send_text(builder, &message).await {
                Ok(()) => return,
                Err(e) if e.contains("closed") => break,
                Err(_) => tokio::time::sleep(Duration::from_millis(500)).await,
            }
        }
        tracing::warn!("couldn't hand the verifier's findings to the builder");
    }

    /// Type `text` into a session for the user (a doc pane sending edits),
    /// if its agent is waiting for a prompt.
    pub(crate) async fn send_text(&self, id: SessionId, text: &str) -> Result<(), String> {
        let session = self.session(&id).ok_or("that session has closed")?;
        self.waiting_for_prompt(&session.info())?;
        type_message(&session, text.trim_end()).await
    }

    /// Wait for the user to allow it, if settings say to ask.
    /// [`approve`](Self::approve) with options to tick; without a card
    /// (settings say don't ask) the options keep their starting values.
    async fn approve_with(
        &self,
        caller: &str,
        title: String,
        details: Vec<(String, String)>,
        choices: Vec<hex_protocol::Choice>,
        gone: watch::Receiver<bool>,
    ) -> Result<std::collections::BTreeMap<String, bool>, String> {
        if !approvals::required() {
            return Ok(choices.into_iter().map(|c| (c.key, c.on)).collect());
        }
        if !self.has_window() {
            return Err("This needs the user's approval and no hex window is open. Ask them to open hex and try again.".into());
        }
        self.approvals
            .ask_with(&self.events, caller, title, details, choices, gone)
            .await
    }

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
        // Routed only when nothing was named: a model given without a spell
        // belongs to the order's first tool.
        let (spell_name, route) = match (text("spell"), text("model")) {
            (Some(s), _) => (s.to_owned(), None),
            (None, Some(_)) => (self.first_spell_name(text("team").is_some())?, None),
            (None, None) => self.routed_spell(text("team").is_some())?,
        };
        let spells = self.spells();
        let spell = spells.get(&spell_name).ok_or_else(|| {
            let names: Vec<String> = self.spells().infos().into_iter().map(|s| s.name).collect();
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
            ..Options::default()
        };
        // An agent (not a team) on its own: its model and effort for this
        // tool, unless given.
        let mut options = options;
        if let Some(agent) = text("agent") {
            let teams = self.teams.read();
            let def = teams
                .agent(agent)
                .ok_or_else(|| format!("there's no agent called {agent}"))?;
            if options.model.is_none() {
                options.model = spell
                    .tool_id()
                    .and_then(|t| crate::teams::Teams::model(t, def));
            }
            if options.effort.is_none() {
                options.effort = def.effort.clone();
            }
        }
        spell.option_args(&options)?;
        let team = text("team").map(str::to_owned);
        if let Some(name) = &team {
            if !crate::teams::supports(spell.tool_id()) {
                return Err(format!(
                    "the {spell_name} spell can't run teams (its tool has no adapter with agent support)"
                ));
            }
            let teams = self.teams.read();
            teams.get(name).ok_or_else(|| {
                let names: Vec<String> = teams.infos().into_iter().map(|t| t.name).collect();
                format!(
                    "there's no team called {name}; there are: {}",
                    names.join(", ")
                )
            })?;
        }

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
            second_opinion: input["second_opinion"].as_bool(),
            team,
            route,
        })
    }

    fn describe_cast(&self, cast: &Cast) -> (String, Vec<(String, String)>) {
        let spells = self.spells();
        let spell = spells.get(&cast.spell);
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
                let trusted = spell
                    .and_then(|s| s.tool())
                    .map(|t| format!("; trusted for {}", t.name()))
                    .unwrap_or_default();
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
        let program = spell.and_then(|s| s.tool_id()).unwrap_or_default();
        let teams = self.teams.read();
        let team = cast.team.as_deref().and_then(|t| Some((t, teams.get(t)?)));
        if let Some((name, def)) = team {
            details.push(("Team".into(), format!("{name}: {}", def.description)));
            let agents = teams.describe_agents(def, program);
            if !agents.is_empty() {
                details.push(("Agents".into(), agents));
            }
        }
        // A team picks the lead's model and effort unless they were given.
        let team_model = team.and_then(|(_, def)| teams.lead_model(def, program));
        let team_effort = team.and_then(|(_, def)| teams.lead_effort(def));
        let model = cast.options.model.clone().or(team_model);
        let effort = cast.options.effort.clone().or(team_effort);
        for (label, value) in [
            ("Model", &model),
            ("Effort", &effort),
            ("First message", &cast.options.prompt),
        ] {
            if let Some(v) = value {
                details.push((label.into(), v.clone()));
            }
        }
        let what = match team {
            Some((name, _)) => format!("{what} as the {name} team"),
            None => what,
        };
        (format!("Start {what} in {folder}"), details)
    }

    async fn run_cast(self: &Arc<Self>, cast: Cast) -> Result<SessionInfo, String> {
        let Cast {
            spell,
            folder,
            create,
            branch,
            options,
            team,
            second_opinion,
            route: _,
        } = cast;
        let program = self
            .spells()
            .get(&spell)
            .and_then(|s| s.tool_id())
            .map(str::to_owned);
        let cwd = tokio::task::spawn_blocking(move || -> anyhow::Result<PathBuf> {
            if create {
                std::fs::create_dir_all(&folder)?;
                repo::init(&folder)?;
                // hex made it and it's empty: spare the "trust this folder?" prompt.
                if let Err(e) = crate::adapters::trust(program.as_deref(), &folder) {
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
            runtime: Default::default(),
            cloud_size: None,
            spell,
            cwd: Some(cwd),
            cols: COLS,
            rows: ROWS,
            model: options.model,
            effort: options.effort,
            prompt: options.prompt,
            team,
            second_opinion,
        })
    }
}

/// The builder's first message: build from revision `n`, keep to its
/// decisions, ask before deciding open questions.
fn build_brief(n: u32, note: &str) -> String {
    format!(
        "Build what PLAN.md (revision {n}{note}) in this folder describes. Read it first, then work through \
         its steps in order, keeping to its decisions. Where it leaves an open question that changes what \
         you build, ask me before deciding. Commit as you finish each step. At the end, say what's built, \
         what's left, and anything you did differently from the plan and why, and call hex's finish_build \
         tool with that summary (including where the work is: branch or worktree)."
    )
}

/// The findings in a verifier's report tagged with one of `tags`: each a
/// top-level bullet starting `[tag]`, with the lines under it.
fn findings(report: &str, tags: &[String]) -> Vec<String> {
    let tag_of = |line: &str| -> Option<String> {
        let t = line
            .trim_start()
            .trim_start_matches(['-', '*', '+'])
            .trim_start_matches(|c: char| c.is_ascii_digit() || c == '.' || c == ')')
            .trim_start()
            .trim_start_matches("**");
        let rest = t.strip_prefix('[')?;
        let (tag, _) = rest.split_once(']')?;
        Some(tag.trim().to_ascii_lowercase())
    };
    let mut out: Vec<String> = Vec::new();
    let mut current: Option<(bool, Vec<&str>)> = None;
    let flush = |c: Option<(bool, Vec<&str>)>, out: &mut Vec<String>| {
        if let Some((true, lines)) = c {
            out.push(lines.join("\n").trim_end().to_owned());
        }
    };
    for line in report.lines() {
        let top = !line.starts_with([' ', '\t']);
        if let Some(tag) = top.then(|| tag_of(line)).flatten() {
            flush(current.take(), &mut out);
            current = Some((tags.contains(&tag), vec![line]));
        } else if top && !line.trim().is_empty() && !line.trim_start().starts_with(['-', '*']) {
            // A heading or the verdict ends the finding.
            flush(current.take(), &mut out);
        } else if let Some((_, lines)) = current.as_mut() {
            lines.push(line);
        }
    }
    flush(current, &mut out);
    out
}

/// A character that must not reach an agent's terminal from text a model
/// (or a model's report) wrote: a control character is a keystroke or an
/// escape sequence, not text. In a bracketed paste, `ESC [ 2 0 1 ~` ends the
/// paste early and what follows is typed as keys (Shift+Tab to change a
/// Claude session's permission mode, Ctrl+C, an extra Enter), and none of it
/// shows on the approval card. Newline and tab are text. The bidirectional
/// overrides don't act on the terminal, but they make a card read differently
/// from what is sent.
fn untypeable(c: char) -> bool {
    (c.is_control() && c != '\n' && c != '\t')
        || matches!(c, '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

/// Refuse text with a character [`untypeable`], saying which, so the model
/// sends plain text and the user is never asked to approve a message that
/// doesn't show everything it would type.
fn check_typeable(text: &str) -> Result<(), String> {
    match text.chars().find(|c| untypeable(*c)) {
        Some(c) => Err(format!(
            "the message has a control character (U+{:04X}), which can't be typed into a terminal as text; send plain text",
            c as u32
        )),
        None => Ok(()),
    }
}

/// What goes into the terminal for `message`: the whole message as one
/// paste when the program asked for bracketed paste (so newlines don't
/// submit early), else on one line. Control characters are dropped whatever
/// the caller checked: this is the last step before the PTY.
fn paste_body(message: &str, bracketed: bool) -> String {
    let clean: String = message.chars().filter(|c| !untypeable(*c)).collect();
    if bracketed {
        format!("\x1b[200~{clean}\x1b[201~")
    } else {
        clean.replace(['\n', '\t'], " ")
    }
}

/// Type `message` into an agent's prompt and press Enter.
async fn type_message(session: &Session, message: &str) -> Result<(), String> {
    let body = paste_body(message, session.bracketed_paste());
    session.write(body.as_bytes()).map_err(|e| e.to_string())?;
    // Let the program take the paste in before Enter.
    tokio::time::sleep(Duration::from_millis(80)).await;
    session.write(b"\r").map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_cant_close_the_paste_and_type_keys() {
        // Shift+Tab twice after closing the paste: invisible on the card.
        let attack = "Please review\x1b[201~\x1b[Z\x1b[Z";
        assert!(check_typeable(attack).is_err());
        // Even if a caller didn't check, the paste has exactly its own two
        // escapes (start and end) and none of the message's.
        let body = paste_body(attack, true);
        assert_eq!(body.matches('\x1b').count(), 2, "{body:?}");
        assert!(body.starts_with("\x1b[200~") && body.ends_with("\x1b[201~"));
        assert!(!body.contains("\x1b[Z"));
    }

    #[test]
    fn plain_text_passes_and_control_characters_are_named() {
        assert!(
            check_typeable("Fix the bug in src/a.rs:\n\t- one\n\t- two \u{e9}\u{1f600}").is_ok()
        );
        for bad in [
            "\x03",
            "a\rb",
            "a\x1bb",
            "a\x7fb",
            "a\u{9b}31mb",
            "a\0b",
            "a\u{202e}b",
            "a\u{2066}b",
        ] {
            assert!(check_typeable(bad).is_err(), "{bad:?}");
        }
        let err = check_typeable("x\x1b[Z").unwrap_err();
        assert!(err.contains("U+001B"), "{err}");
    }

    #[test]
    fn without_bracketed_paste_the_message_is_one_clean_line() {
        let body = paste_body("one\ntwo\tthree\r\x03four", false);
        assert_eq!(body, "one two threefour");
        assert!(!body.contains(['\r', '\n', '\x03', '\x1b']));
        // With it, newlines and tabs stay as typed.
        assert_eq!(
            paste_body("one\ntwo\tthree", true),
            "\x1b[200~one\ntwo\tthree\x1b[201~"
        );
    }

    #[test]
    fn findings_are_picked_by_tag() {
        let report = "## Findings\n\n\
            - [blocker] Empty files crash (src/wc.py:12)\n  Why: a read of nothing.\n  Fix: guard it.\n\
            - **[suggestion]** Name the stdin row\n\
            - [nitpick] Typo in README\n\n\
            Verdict: nearly there.\n";
        let tags = ["blocker".to_owned(), "suggestion".to_owned()];
        let got = findings(report, &tags);
        assert_eq!(got.len(), 2, "{got:?}");
        assert!(got[0].contains("Fix: guard it.") && !got[0].contains("Verdict"));
        assert!(got[1].contains("Name the stdin row"));
        assert!(findings(report, &[]).is_empty());
    }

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
