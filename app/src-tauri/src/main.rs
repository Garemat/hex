#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod assistant;
mod autostart;
mod config;
mod daemon;
mod gestures;
mod system;
mod update;

use daemon::DaemonClient;
use hex_protocol::{
    Instructions, ProjectInfo, RepoDetails, SessionId, SessionInfo, SpawnRequest, Workspace,
};
use std::path::PathBuf;
use tauri::{
    Manager, State,
    ipc::{Channel, InvokeResponseBody},
};

type CmdResult<T> = Result<T, String>;

/// Ask the daemon to (re)send the session and spell lists as events.
#[tauri::command]
fn refresh(client: State<'_, DaemonClient>) -> CmdResult<()> {
    client.refresh()
}

#[tauri::command]
fn is_connected(client: State<'_, DaemonClient>) -> bool {
    client.is_connected()
}

#[tauri::command]
#[allow(clippy::too_many_arguments)] // a Tauri command takes its arguments one by one
async fn spawn_session(
    client: State<'_, DaemonClient>,
    spell: String,
    cwd: Option<String>,
    cols: u16,
    rows: u16,
    team: Option<String>,
    second_opinion: Option<bool>,
    runtime: Option<String>,
    cloud_size: Option<String>,
) -> CmdResult<SessionInfo> {
    client
        .spawn(SpawnRequest {
            spell,
            cwd: cwd.filter(|c| !c.is_empty()).map(Into::into),
            cols,
            rows,
            team: team.filter(|t| !t.is_empty()),
            second_opinion,
            runtime: match runtime.as_deref() {
                Some("sandbox") => hex_protocol::Runtime::Sandbox,
                Some("cloud") => hex_protocol::Runtime::Cloud,
                _ => hex_protocol::Runtime::Host,
            },
            cloud_size: cloud_size.filter(|s| !s.is_empty()),
            ..SpawnRequest::default()
        })
        .await
}

/// Stream a session's output (raw bytes) into `on_output`.
#[tauri::command]
fn attach_session(
    client: State<'_, DaemonClient>,
    session: SessionId,
    on_output: Channel<InvokeResponseBody>,
) -> CmdResult<()> {
    client.attach(session, on_output)
}

#[tauri::command]
fn detach_session(client: State<'_, DaemonClient>, session: SessionId) -> CmdResult<()> {
    client.detach(session)
}

#[tauri::command]
fn write_input(client: State<'_, DaemonClient>, session: SessionId, data: String) -> CmdResult<()> {
    client.input(session, data.into_bytes())
}

#[tauri::command]
fn resize_session(
    client: State<'_, DaemonClient>,
    session: SessionId,
    cols: u16,
    rows: u16,
) -> CmdResult<()> {
    client.resize(session, cols, rows)
}

/// Store the tabs/layouts in hexd (persisted, and broadcast to other windows).
#[tauri::command]
fn set_workspace(
    client: State<'_, DaemonClient>,
    workspace: Workspace,
    origin: String,
) -> CmdResult<()> {
    client.set_workspace(workspace, origin)
}

/// Git projects for the cast dialog (scanned, plus the repos of `extra` folders).
#[tauri::command]
async fn list_projects(
    client: State<'_, DaemonClient>,
    extra: Vec<PathBuf>,
) -> CmdResult<Vec<ProjectInfo>> {
    client.list_projects(extra).await
}

#[tauri::command]
async fn get_repo(client: State<'_, DaemonClient>, path: PathBuf) -> CmdResult<RepoDetails> {
    client.get_repo(path).await
}

/// Turn hex's git workflow on or off for the repo at `path`.
#[tauri::command]
async fn set_git_workflow(
    client: State<'_, DaemonClient>,
    path: PathBuf,
    on: bool,
) -> CmdResult<RepoDetails> {
    client.set_git_workflow(path, on).await
}

/// Publish a built piece of work: checks, push, then its draft PR.
#[tauri::command]
async fn publish_work(client: State<'_, DaemonClient>, work: String) -> CmdResult<()> {
    client.publish_work(work).await
}

/// Find text across every session (terminals and Claude conversations).
#[tauri::command]
async fn search(
    client: State<'_, DaemonClient>,
    query: String,
    limit: u32,
    sources: Vec<hex_protocol::HitSource>,
    sessions: Vec<SessionId>,
) -> CmdResult<Vec<hex_protocol::SearchHit>> {
    client.search(query, limit, sources, sessions).await
}

/// The CLAUDE.md stack for an agent in `cwd`.
#[tauri::command]
async fn get_instructions(
    client: State<'_, DaemonClient>,
    cwd: PathBuf,
    tool: Option<String>,
) -> CmdResult<Instructions> {
    client.get_instructions(cwd, tool).await
}

/// Create `dir/<name>` (AGENTS.md by default) if missing; returns its path.
#[tauri::command]
async fn create_instructions(
    client: State<'_, DaemonClient>,
    dir: PathBuf,
    name: Option<String>,
) -> CmdResult<PathBuf> {
    client.create_instructions(dir, name).await
}

/// A shell in a session's Docker sandbox, as a session of its own.
#[tauri::command]
async fn sandbox_shell(
    client: State<'_, DaemonClient>,
    session: hex_protocol::SessionId,
) -> CmdResult<SessionInfo> {
    client.sandbox_shell(session).await
}

/// Whether sessions can run in Docker sandboxes (here and in Docker's
/// cloud), or why not.
#[tauri::command]
async fn sandbox_status(client: State<'_, DaemonClient>) -> CmdResult<daemon::SandboxReadiness> {
    client.sandbox_status().await
}

/// Every Docker sandbox, here and in Docker's cloud.
#[tauri::command]
async fn list_sandboxes(client: State<'_, DaemonClient>) -> CmdResult<daemon::SandboxList> {
    client.list_sandboxes().await
}

/// The kits a new local sandbox for `folder` would start with.
#[tauri::command]
async fn sandbox_kits(
    client: State<'_, DaemonClient>,
    folder: PathBuf,
) -> CmdResult<Vec<hex_protocol::KitLayer>> {
    client.sandbox_kits(folder).await
}

/// Stop or remove a sandbox no running session uses.
#[tauri::command]
async fn sandbox_action(
    client: State<'_, DaemonClient>,
    name: String,
    cloud: bool,
    action: hex_protocol::SandboxAction,
) -> CmdResult<()> {
    client.sandbox_action(name, cloud, action).await
}

/// Bring a cloud session's commits into its worktree here.
#[tauri::command]
async fn take_cloud_commits(
    client: State<'_, DaemonClient>,
    session: hex_protocol::SessionId,
) -> CmdResult<()> {
    client.take_cloud_commits(session).await
}

/// Create (or find) the worktree for `branch`; returns its folder.
#[tauri::command]
async fn create_worktree(
    client: State<'_, DaemonClient>,
    repo: PathBuf,
    branch: String,
    new_branch: bool,
) -> CmdResult<PathBuf> {
    client.create_worktree(repo, branch, new_branch).await
}

/// Keep a cloud session running while idle, or let it pause again.
#[tauri::command]
fn keep_awake(client: State<'_, DaemonClient>, session: SessionId, on: bool) -> CmdResult<()> {
    client.keep_awake(session, on)
}

#[tauri::command]
fn kill_session(client: State<'_, DaemonClient>, session: SessionId) -> CmdResult<()> {
    client.kill(session)
}

/// A markdown document for a doc pane, with a plan's revision.
#[derive(serde::Serialize)]
struct Doc {
    text: String,
    revision: Option<u32>,
}

#[tauri::command]
async fn read_doc(client: State<'_, DaemonClient>, path: PathBuf) -> CmdResult<Doc> {
    let (text, revision) = client.doc(path, None).await?;
    Ok(Doc { text, revision })
}

/// Save a document; a PLAN.md becomes a new plan revision.
#[tauri::command]
async fn write_doc(client: State<'_, DaemonClient>, path: PathBuf, text: String) -> CmdResult<Doc> {
    let (text, revision) = client.doc(path, Some(text)).await?;
    Ok(Doc { text, revision })
}

/// The saved revisions of the plan in `folder`.
#[tauri::command]
async fn plan_revisions(
    client: State<'_, DaemonClient>,
    folder: PathBuf,
) -> CmdResult<Vec<hex_protocol::PlanRevision>> {
    client.plan_revisions(folder).await
}

/// Read the plan limits now (they arrive as a `limits` event).
#[tauri::command]
fn refresh_limits(client: State<'_, DaemonClient>) -> CmdResult<()> {
    client.refresh_limits()
}

/// Model providers and their models, for the dropdowns.
#[tauri::command]
async fn list_providers(
    client: State<'_, DaemonClient>,
) -> CmdResult<Vec<hex_protocol::ProviderInfo>> {
    client.providers().await
}

/// hex's agents, for Settings.
#[tauri::command]
async fn list_agents(client: State<'_, DaemonClient>) -> CmdResult<Vec<hex_protocol::AgentInfo>> {
    client.agents().await
}

/// Change an agent, or reset it (`def` left out).
#[tauri::command]
async fn end_sessions(
    client: State<'_, DaemonClient>,
    sessions: Vec<hex_protocol::SessionId>,
) -> CmdResult<()> {
    client.end_sessions(sessions).await
}

#[tauri::command]
async fn remove_work(client: State<'_, DaemonClient>, work: String) -> CmdResult<()> {
    client.remove_work(work).await
}

#[tauri::command]
async fn save_spell(
    client: State<'_, DaemonClient>,
    name: String,
    spell: Option<hex_protocol::SpellEdit>,
) -> CmdResult<Vec<hex_protocol::SpellInfo>> {
    client.save_spell(name, spell).await
}

#[tauri::command]
async fn save_agent(
    client: State<'_, DaemonClient>,
    name: String,
    def: Option<hex_protocol::AgentDef>,
) -> CmdResult<Vec<hex_protocol::AgentInfo>> {
    client.save_agent(name, def).await
}

#[tauri::command]
async fn read_plan(
    client: State<'_, DaemonClient>,
    folder: PathBuf,
    revision: u32,
) -> CmdResult<String> {
    client.read_plan(folder, revision).await
}

/// Build a piece of work that's ready: its planner ends, a builder starts.
#[tauri::command]
async fn build_work(
    client: State<'_, DaemonClient>,
    work: String,
    verify: Option<bool>,
    spell: Option<String>,
    branch: Option<String>,
) -> CmdResult<SessionInfo> {
    client.build_work(work, verify, spell, branch).await
}

/// Hand a session's work to another tool (the next with room when `tool`
/// is absent).
#[tauri::command]
async fn handover(
    client: State<'_, DaemonClient>,
    session: SessionId,
    tool: Option<String>,
) -> CmdResult<SessionInfo> {
    client.handover(session, tool).await
}

/// Where new work would start, by the routing order and plan limits.
#[tauri::command]
async fn route(
    client: State<'_, DaemonClient>,
    teams: bool,
    from: Option<String>,
) -> CmdResult<hex_protocol::RouteInfo> {
    client.route(teams, from).await
}

/// Start a builder from a plan revision (the latest when absent).
#[tauri::command]
async fn build_from_plan(
    client: State<'_, DaemonClient>,
    folder: PathBuf,
    revision: Option<u32>,
    spell: Option<String>,
    branch: Option<String>,
) -> CmdResult<SessionInfo> {
    client
        .build_from_plan(folder, revision, spell, branch)
        .await
}

/// Type a message into a session as the user (its agent must be waiting).
#[tauri::command]
async fn send_text(
    client: State<'_, DaemonClient>,
    session: SessionId,
    text: String,
) -> CmdResult<()> {
    client.send_text(session, text).await
}

/// Allow or refuse an action a model asked for.
#[tauri::command]
fn approve(
    client: State<'_, DaemonClient>,
    id: u64,
    allow: bool,
    choices: Option<std::collections::BTreeMap<String, bool>>,
    reason: Option<String>,
) -> CmdResult<()> {
    client.approve(id, allow, choices.unwrap_or_default(), reason)
}

/// This build's id, to compare with the running hexd's.
#[tauri::command]
fn app_build() -> &'static str {
    hex_protocol::BUILD
}

/// Replace the running hexd. It starts its own replacement (this app's
/// hexd when the app may start one, else its own program rebuilt), so a
/// restart works whoever started it. An older hexd doesn't know how: ask it
/// to exit (or end it) and the reconnect loop starts ours.
#[tauri::command]
async fn restart_daemon(client: State<'_, DaemonClient>, pid: u32) -> CmdResult<()> {
    let hexd = daemon::may_spawn().then(|| daemon::hexd_path().display().to_string());
    let before = client.connection();
    client.restart(hexd)?;
    if gone(&client, before, 3000).await {
        return Ok(());
    }
    let _ = client.shutdown();
    if !gone(&client, before, 800).await {
        system::end_process(pid)?;
    }
    Ok(())
}

/// Whether the connection to hexd drops (or is already a new one) within `ms`.
async fn gone(client: &DaemonClient, before: u64, ms: u64) -> bool {
    let dropped = || !client.is_connected() || client.connection() != before;
    for _ in 0..ms / 100 {
        if dropped() {
            return true;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    dropped()
}

/// The profile this window and its hexd run under (`HEX_PROFILE`), if any.
#[tauri::command]
fn app_profile() -> Option<String> {
    hex_protocol::profile::name()
}

fn main() {
    // SAFETY: no other threads exist yet.
    unsafe {
        hex_protocol::profile::leave_session();
        // A dev build is the dev profile unless told otherwise
        // (`HEX_PROFILE=` for the usual hex), so it never takes over the
        // installed hex's hexd. hexd inherits the choice.
        if cfg!(debug_assertions) && std::env::var_os(hex_protocol::profile::ENV_PROFILE).is_none()
        {
            std::env::set_var(hex_protocol::profile::ENV_PROFILE, "dev");
        }
    }
    // Start-at-login runs `hex --daemon`: start hexd and exit, no window.
    if std::env::args().any(|a| a == autostart::DAEMON_FLAG) {
        if let Err(e) = daemon::spawn_daemon() {
            eprintln!("hex: {e:#}");
            std::process::exit(1);
        }
        return;
    }
    tauri::Builder::default()
        .plugin(tauri_plugin_clipboard_manager::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .setup(|app| {
            app.manage(DaemonClient::start(app.handle().clone()));
            app.manage(assistant::Assistant::default());
            config::watch(app.handle().clone());
            if let Some(window) = app.get_webview_window("main") {
                gestures::install(&window);
                if let Some(p) = hex_protocol::profile::name() {
                    let _ = window.set_title(&format!("hex ({p})"));
                }
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            app_profile,
            update::update_check,
            update::update_install,
            update::take_updated,
            refresh,
            is_connected,
            spawn_session,
            attach_session,
            detach_session,
            write_input,
            resize_session,
            kill_session,
            set_workspace,
            list_projects,
            get_repo,
            set_git_workflow,
            publish_work,
            get_instructions,
            search,
            app_build,
            approve,
            read_doc,
            write_doc,
            send_text,
            plan_revisions,
            list_agents,
            list_providers,
            refresh_limits,
            route,
            handover,
            save_agent,
            save_spell,
            end_sessions,
            remove_work,
            read_plan,
            build_from_plan,
            build_work,
            restart_daemon,
            assistant::assistant_ask,
            assistant::assistant_stop,
            assistant::assistant_reset,
            assistant::assistant_test,
            assistant::assistant_key_status,
            assistant::assistant_set_key,
            autostart::autostart_status,
            autostart::set_autostart,
            create_instructions,
            create_worktree,
            sandbox_status,
            list_sandboxes,
            sandbox_kits,
            sandbox_action,
            sandbox_shell,
            take_cloud_commits,
            keep_awake,
            system::open_url,
            system::open_path,
            system::reveal_path,
            system::clipboard_read,
            system::clipboard_write,
            system::resolve_paths,
            config::list_themes,
            config::customise_theme,
            config::ensure_themes_dir,
            config::sandbox_notes,
            config::save_sandbox_notes,
            config::get_settings,
            config::set_settings,
            config::list_layouts,
            config::new_layout_file,
        ])
        .run(tauri::generate_context!())
        .expect("error while running hex");
}
