//! Sessions in Docker sandboxes (docs/SANDBOX.md): one `sbx` microVM per
//! session, sharing only the session's repo (with git's configuration
//! covered), its own conversation folders and hex's programs.
//!
//! hexd works out a [`Plan`] and writes it to the sandbox's folder in hex's
//! state (`sandbox/<name>/`). The session's terminal then runs
//! `hexd sandbox-run` ([`run`]), which creates or starts the sandbox where
//! the user can see it, sets its network rules and secret, and becomes
//! `sbx exec` for the agent. When the session ends hexd stops the sandbox;
//! when it's forgotten hexd removes it.

use crate::spells::{Launch, Options, Spell};
use hex_protocol::SessionId;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, LazyLock},
};

/// The agent's home inside Docker's sandbox kits.
pub const GUEST_HOME: &str = "/home/agent";
/// For `hexd sandbox-run`: the plan's path, and the endpoint key (only in
/// that process on this machine; it goes to sbx's secret store).
pub const ENV_PLAN: &str = "HEX_SANDBOX_PLAN";
pub const ENV_KEY: &str = "HEX_SANDBOX_KEY";
/// Set inside a sandbox, for hex's programs there (hex-git leaves pushing
/// to the host).
pub const ENV_SANDBOX: &str = "HEX_SANDBOX";
/// What an agent in a sandbox is told, in place of the ~20 KB Docker's kits
/// add to every turn (much of it about pushing from inside, which hex
/// doesn't do). `sandbox.md` in hex's config folder is added after it.
const INSTRUCTIONS: &str = hex_protocol::SANDBOX_NOTES;

/// hex's instructions for agents in sandboxes, then the developer's own
/// (`sandbox.md` in hex's config folder), so hex's stay current.
fn instructions() -> String {
    let own = crate::spells::config_path()
        .and_then(|p| std::fs::read_to_string(p.with_file_name("sandbox.md")).ok());
    with_own(own.as_deref())
}

fn with_own(own: Option<&str>) -> String {
    match own.map(str::trim).filter(|t| !t.is_empty()) {
        Some(own) => format!("{INSTRUCTIONS}\n{own}\n"),
        None => INSTRUCTIONS.to_owned(),
    }
}

/// sbx's MCP gateway, as a sandbox reaches it: the MCP servers registered
/// for it (`sbx mcp add`, run on the host), hex's own among them.
pub const MCP_GATEWAY: &str = "http://mcp-gateway.docker.internal/mcp";

/// The host as a sandbox reaches it.
const GUEST_HOST: &str = "host.docker.internal";
/// Stands in for the endpoint key while working out where a tool wants it.
const KEY_STAND_IN: &str = "hex-sandbox-key-stand-in";
/// `sbx`'s own install folder, when it isn't on PATH.
const SBX_HOME: &str = ".docker/sbx/bin/sbx";

/// The `sbx` program: `HEX_SBX`, else on PATH, else where its installer
/// puts it.
pub fn sbx() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("HEX_SBX").filter(|p| !p.is_empty()) {
        return Some(PathBuf::from(p));
    }
    if let Some(dirs) = std::env::var_os("PATH") {
        for d in std::env::split_paths(&dirs) {
            let p = d.join("sbx");
            if p.is_file() {
                return Some(p);
            }
        }
    }
    let p = dirs::home_dir()?.join(SBX_HOME);
    p.is_file().then_some(p)
}

/// Whether sessions can run in sandboxes here, or why not.
pub fn status() -> Result<(), String> {
    if !cfg!(target_os = "linux") {
        return Err("Docker sandboxes are Linux-only in hex for now".into());
    }
    let sbx = sbx().ok_or(
        "Docker Sandboxes (sbx) isn't installed: see docs.docker.com/ai/sandboxes/install",
    )?;
    let out = Command::new(&sbx)
        .args(["ls", "--json", "--no-input"])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("couldn't run sbx: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    let err = String::from_utf8_lossy(&out.stderr);
    let first = err.lines().next().unwrap_or("sbx failed").trim();
    Err(if err.contains("login") || err.contains("sign in") {
        format!("sbx needs you to sign in: run `{} login`", sbx.display())
    } else {
        first.to_owned()
    })
}

/// The sandbox a session runs in: readable in `sbx ls`, and unique.
pub fn name_for(cwd: &Path, id: SessionId) -> String {
    let project: String = cwd
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("session")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .take(24)
        .collect();
    let project = project.trim_matches('-');
    let short: String = id
        .to_string()
        .chars()
        .filter(|c| *c != '-')
        .take(8)
        .collect();
    format!(
        "{}{project}-{short}",
        hex_protocol::profile::sandbox_prefix()
    )
}

/// Its folder in hex's state.
pub fn dir_for(name: &str) -> Option<PathBuf> {
    Some(crate::workspace::state_dir()?.join("sandbox").join(name))
}

/// Where the session's conversation folders live on this machine (the
/// agent's home, as far as hex shares it).
pub fn home_for(name: &str) -> Option<PathBuf> {
    Some(dir_for(name)?.join("home"))
}

/// hex made this sandbox, for this session: written before any `sbx` call,
/// so a restart can tidy up after a launch cut short.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct Record {
    pub name: String,
    pub session: SessionId,
    pub kit: String,
    pub created_ms: u64,
    /// In Docker's cloud.
    #[serde(default)]
    pub cloud: bool,
    /// Cloud: the branch it works on, and the last commit hex brought back.
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub imported: Option<String>,
    /// Cloud: hex synced it when it stopped it (else it stopped by itself,
    /// and is resumed briefly to sync before removal).
    #[serde(default)]
    pub synced: bool,
    /// Cloud: the folder here (the same path inside) and the tool's
    /// conversation folders, for syncing without the session.
    #[serde(default)]
    pub cwd: Option<PathBuf>,
    #[serde(default)]
    pub folders: Vec<PathBuf>,
    /// Cloud: the size it was made at (kept for a remake on resume).
    #[serde(default)]
    pub size: Option<String>,
    /// The project kit it was made with, if any.
    #[serde(default)]
    pub project_kit: Option<crate::kit::Applied>,
    /// The org's kit it was made with, if any.
    #[serde(default)]
    pub org_kit: Option<crate::kit::OrgApplied>,
    /// The developer's own kits it was made with.
    #[serde(default)]
    pub own_kits: Vec<crate::kit::Applied>,
}

/// What `hexd sandbox-run` does.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plan {
    pub name: String,
    pub kit: String,
    /// `sbx create` folders: the repo first (writable), then the rest.
    pub shares: Vec<String>,
    /// `host:port` the sandbox may reach (the endpoint).
    pub rules: Vec<String>,
    /// The endpoint key, kept by sbx and put into requests to `host`.
    pub secret: Option<Secret>,
    pub cwd: PathBuf,
    pub env: Vec<(String, String)>,
    /// Variables the kit sets that the tool must not see.
    pub unset: Vec<String>,
    pub argv: Vec<String>,
    pub cols: u16,
    pub rows: u16,
    /// hex's instructions, written over the kit's own file (relative to
    /// the agent's home) before the agent starts.
    #[serde(default)]
    pub instructions: Option<(String, String)>,
    /// In Docker's cloud: what to bring in, since nothing is shared.
    #[serde(default)]
    pub cloud: Option<crate::cloud::CloudPlan>,
    /// The tool, and the file inside where it records trusted folders.
    #[serde(default)]
    pub trust: Option<(String, String)>,
    /// Cloud: the agent's arguments to carry on after a pause, with
    /// [`CONVERSATION`] for its conversation's id (`None`: start it again).
    #[serde(default)]
    pub resume_args: Option<Vec<String>>,
    /// hex's tools for a team session: the command sbx runs on this
    /// machine for it (`sbx mcp add`), the sandbox's only MCP server.
    #[serde(default)]
    pub mcp: Option<(PathBuf, Vec<String>)>,
    /// The project's sandbox kit as it is now (approved), for a sandbox
    /// made from this plan: hex's staged copy and what it installs.
    #[serde(default)]
    pub project_kit: Option<(PathBuf, crate::kit::Applied)>,
    /// The org's kit (signature checked, approved), beneath the project's.
    #[serde(default)]
    pub org_kit: Option<crate::kit::OrgApplied>,
    /// The developer's own kits (approved), between the org's and the
    /// project's: hex's staged copies.
    #[serde(default)]
    pub own_kits: Vec<(PathBuf, crate::kit::Applied)>,
    /// Said in the terminal before the agent starts.
    #[serde(default)]
    pub notes: Vec<String>,
}

/// Where a project's kit and approvals are keyed: the worktree's top, or
/// the folder itself outside git.
pub fn project_root(cwd: &Path) -> PathBuf {
    let cwd = dunce::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    Repo::of(&cwd).map_or(cwd, |r| r.root)
}

/// What a spawn says when the project's kit needs the developer's yes.
pub const KIT_UNAPPROVED: &str = "this project's sandbox kit hasn't been approved";

/// The MCP server hex registers with sbx for a sandbox's session.
pub fn mcp_name(sandbox: &str) -> String {
    format!("{sandbox}-tools")
}

/// Stands for the conversation's id in [`Plan::resume_args`].
pub const CONVERSATION: &str = "{hex-conversation}";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Secret {
    pub host: String,
    pub env: String,
    /// What the agent sees in `env`; sbx swaps it for the key in request
    /// headers to `host`. Not secret.
    pub placeholder: String,
}

/// A session ready to start in its sandbox.
pub struct Prepared {
    pub name: String,
    pub home: PathBuf,
    pub plan: PathBuf,
    /// The endpoint key, for `hexd sandbox-run` only.
    pub key: Option<String>,
}

/// What a session needs from hexd besides its spell.
pub struct Request<'a> {
    pub id: SessionId,
    pub cwd: &'a Path,
    pub launch: Launch<'a>,
    pub options: &'a Options,
    /// hex's variables (session id, co-author).
    pub env: Vec<(String, String)>,
    pub size: (u16, u16),
    /// In Docker's cloud rather than on this machine.
    pub cloud: bool,
    /// The cloud size asked for (else the spell's, settings', `small`).
    pub cloud_size: Option<&'a str>,
    /// hex's tools for it (`hexd mcp`): `--team` or `--review`, and
    /// hexd's socket.
    pub tools: Option<(&'a str, &'a str)>,
}

/// Work out the session's sandbox and write its plan.
pub fn prepare(spell: &Spell, req: Request) -> anyhow::Result<Prepared> {
    if req.cloud {
        crate::cloud::status()
    } else {
        status()
    }
    .map_err(anyhow::Error::msg)?;
    let cwd =
        dunce::canonicalize(req.cwd).map_err(|e| anyhow::anyhow!("{}: {e}", req.cwd.display()))?;
    let repo = if req.cloud {
        Repo::of(&cwd)
    } else {
        pinned_repo(req.id, &cwd)
    };
    let root = repo.as_ref().map_or(cwd.clone(), |r| r.root.clone());
    refuse(&root)?;
    // The cloud starts from a branch's last commit: it needs one.
    let branch = match (&repo, req.cloud) {
        (_, false) => None,
        (None, true) => anyhow::bail!("a cloud session needs a git project"),
        (Some(_), true) => Some(
            crate::cloud::branch(&root)
                .ok_or_else(|| {
                    anyhow::anyhow!(
                        "Docker's cloud starts from the branch's last commit, and this branch has none yet: commit something first, or run it on your machine"
                    )
                })?,
        ),
    };
    let name = name_for(&root, req.id);
    let dir = dir_for(&name).ok_or_else(|| anyhow::anyhow!("no state folder"))?;
    private_dir(&dir)?;
    let kit = spell.tool().map_or("shell", |t| t.sandbox_kit()).to_owned();
    // Coming back: keep what the record knows (the last import).
    let mut record = read_record(&dir).filter(|r| r.session == req.id && r.kit == kit);
    // Made before (coming back): its sandbox keeps the kit it was made
    // with.
    let made = record.clone();
    if record.is_none() {
        record = Some(Record {
            name: name.clone(),
            session: req.id,
            kit: kit.clone(),
            created_ms: crate::session::now_ms(),
            cloud: req.cloud,
            branch: branch.clone(),
            imported: None,
            synced: false,
            cwd: None,
            folders: Vec::new(),
            size: None,
            project_kit: None,
            org_kit: None,
            own_kits: Vec::new(),
        });
    }
    let mut record = record.unwrap_or_else(|| unreachable!());
    record.synced = false;
    write_record(&dir, &record)?;
    let _ = std::fs::remove_file(dir.join(PAUSED));
    // The project's sandbox kit, staged as it is now (docs/KITS.md).
    let mut notes = Vec::new();
    let current = if req.cloud {
        if crate::kit::find(&root).is_some() {
            notes.push("this project's sandbox kit isn't used in Docker's cloud yet".to_owned());
        }
        None
    } else {
        crate::kit::stage(&root, &dir.join("kit"))?
    };
    let approved = current
        .as_ref()
        .is_some_and(|k| crate::kit::is_approved(&root, &k.hash));
    if let Some(k) = &current
        && !approved
        && made.is_none()
    {
        anyhow::bail!("{KIT_UNAPPROVED} ({})", k.source.display());
    }
    if let Some(m) = &made {
        let then = m.project_kit.as_ref().map(|a| a.hash.as_str());
        let now = current.as_ref().map(|k| k.hash.as_str());
        if then != now {
            notes.push(
                match (then, now) {
                    (None, Some(_)) => "this project has a sandbox kit now, but this session's sandbox was made without it",
                    (Some(_), None) => "this project no longer has a sandbox kit; this session's sandbox keeps the tools it was made with",
                    _ => "this project's sandbox kit has changed since this session's sandbox was made; it keeps the old tools",
                }
                .to_owned()
                    + ": start a new session to use the kit as it is now",
            );
        }
    }
    let kit_plan = current
        .filter(|_| approved)
        .map(|k| (k.staged.clone(), k.applied()));
    // The developer's own kits for this folder, between the org's and the
    // project's.
    let mut own_plan = Vec::new();
    if req.cloud {
        if !crate::kit::own_for(&root).is_empty() {
            notes.push("your sandbox kits aren't used in Docker's cloud yet".to_owned());
        }
    } else {
        let _ = std::fs::remove_dir_all(dir.join("own-kits"));
        for (i, source) in crate::kit::own_for(&root).iter().enumerate() {
            let k = crate::kit::stage_personal(source, &dir.join("own-kits").join(i.to_string()))?;
            if !crate::kit::own_approved(source, &k.hash) {
                if made.is_none() {
                    anyhow::bail!("{KIT_UNAPPROVED} (your kit {})", source.display());
                }
                continue;
            }
            own_plan.push((k.staged.clone(), k.applied()));
        }
    }
    if let Some(m) = &made {
        let then: Vec<&str> = m.own_kits.iter().map(|a| a.hash.as_str()).collect();
        let now: Vec<&str> = own_plan.iter().map(|(_, a)| a.hash.as_str()).collect();
        if then != now {
            notes.push(
                "your sandbox kits for this folder have changed since this session's sandbox was made; it keeps what it was made with: start a new session to use them as they are now"
                    .to_owned(),
            );
        }
    }
    // The org's kit beneath it: its signature checked each time a sandbox
    // is made from it.
    let org = if req.cloud {
        None
    } else {
        crate::kit::org_for(&root).map_err(anyhow::Error::msg)?
    };
    let org_plan = match &org {
        Some(o) if made.is_none() => {
            if !crate::kit::org_approved(&o.reference) {
                anyhow::bail!("{KIT_UNAPPROVED} (the org kit {})", o.reference);
            }
            Some(crate::kit::check_org(o).map_err(anyhow::Error::msg)?)
        }
        _ => None,
    };
    if let Some(m) = &made {
        let then = m.org_kit.as_ref().map(|o| o.reference.as_str());
        let now = org.as_ref().map(|o| o.reference.as_str());
        if then != now {
            notes.push(
                "the org sandbox kit for this project has changed since this session's sandbox was made; it keeps the old one: start a new session to use the kit as it is now"
                    .to_owned(),
            );
        }
    }
    if req.cloud
        && let Some(ep) = &spell.def.endpoint
        && guest_url(&ep.url).0.contains(GUEST_HOST)
    {
        anyhow::bail!("an endpoint on this machine can't be reached from Docker's cloud");
    }

    // The endpoint: a stand-in for the key shows where the tool wants it.
    let key = spell.endpoint_key()?;
    let rules = spell
        .def
        .endpoint
        .as_ref()
        .map(|ep| guest_url(&ep.url).1)
        .unwrap_or_default();
    let spec = spell.launch_spec(
        req.launch,
        req.options,
        key.as_ref().map(|_| KEY_STAND_IN),
        |url| guest_url(url).0,
    )?;
    if spec.args.iter().any(|a| a.contains(KEY_STAND_IN)) {
        anyhow::bail!(
            "this tool takes the endpoint key as an argument, which would put it inside the sandbox"
        );
    }
    // After an idle pause (cloud): the same agent, carrying on with its
    // conversation where the tool can, without the first prompt again.
    let again = Options {
        prompt: None,
        ..req.options.clone()
    };
    let resume_args = match spell.resume() {
        crate::spells::Resume::Native => {
            spell
                .launch_spec(
                    Launch::Resume { id: CONVERSATION },
                    &again,
                    key.as_ref().map(|_| KEY_STAND_IN),
                    |url| guest_url(url).0,
                )?
                .args
        }
        _ => {
            spell
                .launch_spec(
                    req.launch,
                    &again,
                    key.as_ref().map(|_| KEY_STAND_IN),
                    |url| guest_url(url).0,
                )?
                .args
        }
    };
    let secret_env: Vec<String> = spec
        .env
        .iter()
        .filter(|(_, v)| v.contains(KEY_STAND_IN))
        .map(|(k, _)| k.clone())
        .collect();
    // sbx puts the key into requests that leave through its proxy, which
    // an endpoint on this machine (plain HTTP to the host) doesn't: those
    // get no key in a sandbox (they're for testing, and rarely need one).
    let secret = match (&key, secret_env.as_slice(), &spell.def.endpoint) {
        (Some(_), [one], Some(ep)) => {
            let host = host_port(&guest_url(&ep.url).0)
                .map(|(h, _)| h)
                .ok_or_else(|| anyhow::anyhow!("the endpoint's URL has no host"))?;
            (host != GUEST_HOST).then(|| Secret {
                host,
                env: one.clone(),
                placeholder: format!("hex-key-{}", name.trim_start_matches("hex-")),
            })
        }
        (Some(_), [], _) => None,
        (Some(_), _, _) => anyhow::bail!("the endpoint key goes in more than one variable"),
        (None, _, _) => None,
    };

    // Shares: the repo, git's shared folder for a worktree, the covers
    // over git's configuration, hex's programs, the conversation folders.
    let mut shares = vec![root.display().to_string()];
    let mut program_files = Vec::new();
    if let Some(r) = &repo {
        if !r.common.starts_with(&r.root) {
            shares.push(r.common.display().to_string());
        }
        shares.extend(git_covers(&dir, r)?);
        program_files.extend(r.hook_program());
    }
    let home = dir.join("home");
    let mut argv = Vec::new();
    match &spec.program {
        None => argv.push("bash".into()),
        Some(p) => {
            // A tool the kit installs runs as the kit names it; hex's own
            // programs are shared from this machine.
            let program = match spell.tool() {
                Some(t) if t.sandbox_kit() != "shell" => t.program().to_owned(),
                _ => match crate::spells::locate(p).and_then(|l| absolute(&l)) {
                    Some(l) if p.starts_with("hex-") => {
                        program_files.push(l.clone());
                        l.display().to_string()
                    }
                    _ => p.clone(),
                },
            };
            argv.push(program);
        }
    }
    argv.extend(spec.args.iter().cloned());
    program_files.sort();
    program_files.dedup();
    let mut folders = Vec::new();
    for rel in spell
        .tool()
        .map(|t| t.guest_folders(&cwd))
        .unwrap_or_default()
    {
        if rel.is_absolute() || rel.components().any(|c| c.as_os_str() == "..") {
            continue;
        }
        let host = home.join(&rel);
        std::fs::create_dir_all(&host)?;
        folders.push(rel);
    }
    let mut cloud = None;
    if req.cloud {
        record.cwd = Some(cwd.clone());
        record.folders = folders.clone();
        record.branch = branch.clone();
        // Fixed when made: a session coming back keeps its size.
        if record.size.is_none() {
            record.size = Some(
                crate::cloud::size(req.cloud_size, spell.def.cloud_size.as_deref())
                    .map_err(anyhow::Error::msg)?,
            );
        }
        write_record(&dir, &record)?;
        // Nothing is shared: the branch, hex's programs and the
        // conversation folders are copied in.
        shares.clear();
        cloud = Some(crate::cloud::CloudPlan {
            branch: branch.clone().unwrap_or_default(),
            identity: crate::cloud::identity(&root),
            uploads: program_files,
            folders,
            allow: rules
                .iter()
                .filter_map(|r| r.rsplit_once(':').map(|(h, _)| h.to_owned()))
                .collect(),
            size: record.size.clone(),
        });
    } else {
        for f in program_files {
            shares.push(format!("{}:ro", f.display()));
        }
        for rel in folders {
            shares.push(format!(
                "{}:{}",
                home.join(&rel).display(),
                Path::new(GUEST_HOME).join(&rel).display()
            ));
        }
    }

    // Only what it needs: no variables from this machine, no git
    // accounts, no way back to hexd.
    let mut env: Vec<(String, String)> = spec
        .env
        .into_iter()
        .filter(|(k, _)| !secret_env.contains(k))
        .collect();
    env.extend(req.env);
    env.push((ENV_SANDBOX.into(), "1".into()));
    // sbx's own GitHub placeholder: pushing is the host's job.
    env.push(("GH_TOKEN".into(), String::new()));
    for (k, v) in [
        ("TERM", "xterm-256color"),
        ("COLORTERM", "truecolor"),
        ("TERM_PROGRAM", "hex"),
    ] {
        env.push((k.into(), v.into()));
    }
    // What the kit set that the tool mustn't use, but not what hex sets.
    let unset = spec
        .clear
        .into_iter()
        .filter(|k| !env.iter().any(|(e, _)| e == k) && !secret_env.contains(k))
        .collect();
    let plan = Plan {
        name: name.clone(),
        kit,
        shares,
        rules,
        secret,
        cwd,
        env,
        unset,
        argv,
        cols: req.size.0.max(1),
        rows: req.size.1.max(1),
        instructions: spell
            .tool()
            .and_then(|t| t.guest_instructions())
            .map(|rel| (rel.to_owned(), instructions())),
        cloud,
        trust: spell
            .tool()
            .and_then(|t| Some((t.id().to_owned(), t.guest_trust()?.to_owned()))),
        resume_args: req.cloud.then_some(resume_args),
        project_kit: kit_plan,
        org_kit: org_plan,
        own_kits: own_plan,
        notes,
        mcp: match req.tools {
            Some((scope, socket)) => Some((
                crate::adapters::hexd_exe()?,
                [
                    "mcp",
                    scope,
                    "--gateway",
                    "--session",
                    &req.id.to_string(),
                    "--socket",
                    socket,
                ]
                .map(str::to_owned)
                .to_vec(),
            )),
            None => None,
        },
    };
    let plan_path = dir.join("launch.json");
    write_private(&plan_path, &serde_json::to_vec_pretty(&plan)?)?;
    Ok(Prepared {
        name,
        home,
        plan: plan_path,
        key,
    })
}

/// Folders a sandbox may not have: the home folder, the root, hex's state,
/// or anything holding them.
fn refuse(folder: &Path) -> anyhow::Result<()> {
    let mut off: Vec<PathBuf> = vec![PathBuf::from("/")];
    off.extend(dirs::home_dir().and_then(|h| dunce::canonicalize(h).ok()));
    off.extend(
        crate::workspace::state_dir().and_then(|s| dunce::canonicalize(&s).ok().or(Some(s))),
    );
    for o in off {
        if o.starts_with(folder) {
            anyhow::bail!(
                "a sandbox can't have {}: pick a project folder",
                folder.display()
            );
        }
    }
    Ok(())
}

/// A local sandbox session's git folders as they were before it started
/// (see [`hex_git::git::Pin`]). Kept in hex's state, which no sandbox
/// shares, by session id: a relaunch after a restart must not ask a folder
/// the sandbox has had its hands on where git's folders are.
#[derive(Serialize, Deserialize)]
struct PinFile {
    /// The session's folder (a pin is for exactly this and the repo's top).
    cwd: PathBuf,
    pin: hex_git::git::Pin,
}

impl PinFile {
    /// Run git for the session's folders as the pin says.
    fn apply(&self) {
        hex_git::git::pin(&[&self.cwd, &self.pin.root], self.pin.clone());
    }
}

fn pins_dir() -> Option<PathBuf> {
    Some(crate::workspace::state_dir()?.join("sandbox-pins"))
}

fn read_pin(path: &Path) -> Option<PinFile> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// The pin noted for this session, or failing that for another session in
/// the same folder (the first one's note is the one to trust).
fn load_pin(dir: &Path, id: SessionId, cwd: &Path) -> Option<PinFile> {
    let usable = |f: &PinFile| f.cwd == cwd && f.pin.git_dir.is_dir() && f.pin.common.is_dir();
    read_pin(&dir.join(format!("{id}.json")))
        .filter(usable)
        .or_else(|| {
            std::fs::read_dir(dir)
                .ok()?
                .flatten()
                .find_map(|e| read_pin(&e.path()).filter(usable))
        })
}

fn save_pin(dir: &Path, id: SessionId, file: &PinFile) -> anyhow::Result<()> {
    private_dir(dir)?;
    write_private(
        &dir.join(format!("{id}.json")),
        &serde_json::to_vec_pretty(file)?,
    )?;
    Ok(())
}

/// The session is gone: forget its pin (the folder may be pinned for
/// another session still).
fn drop_pin(dir: &Path, id: SessionId) {
    let path = dir.join(format!("{id}.json"));
    let gone = read_pin(&path);
    let _ = std::fs::remove_file(&path);
    if let Some(f) = gone
        && load_pin(dir, id, &f.cwd).is_none()
    {
        hex_git::git::unpin(&f.cwd);
        hex_git::git::unpin(&f.pin.root);
    }
}

/// The repo a local sandbox session's folder is in. The first launch asks
/// git, before the sandbox can have changed anything, and notes the answer;
/// after that, a relaunch uses the note. From then on every git command hex
/// runs for the folder is told where git's folders are, so what the sandbox
/// writes into the shared folder can't redirect it to a config of its own
/// (which could name a program for git to run: `core.sshCommand`, a
/// credential helper).
fn pinned_repo(id: SessionId, cwd: &Path) -> Option<Repo> {
    match pins_dir() {
        Some(dir) => pinned_repo_in(&dir, id, cwd),
        None => Repo::of(cwd),
    }
}

fn pinned_repo_in(dir: &Path, id: SessionId, cwd: &Path) -> Option<Repo> {
    if let Some(file) = load_pin(dir, id, cwd) {
        file.apply();
        let _ = save_pin(dir, id, &file);
        return Some(Repo::from_pin(&file.pin));
    }
    let repo = Repo::of(cwd)?;
    let file = PinFile {
        cwd: cwd.to_path_buf(),
        pin: repo.pin(),
    };
    if let Err(e) = save_pin(dir, id, &file) {
        tracing::warn!("couldn't note where git's folders are: {e}");
    }
    file.apply();
    Some(repo)
}

/// The repo a folder is in, as git sees it.
struct Repo {
    root: PathBuf,
    /// This checkout's own git folder (`.git/worktrees/<name>` for a
    /// worktree).
    git_dir: PathBuf,
    /// The folder every checkout shares (the main clone's `.git`).
    common: PathBuf,
}

impl Repo {
    fn from_pin(p: &hex_git::git::Pin) -> Self {
        Self {
            root: p.root.clone(),
            git_dir: p.git_dir.clone(),
            common: p.common.clone(),
        }
    }

    fn pin(&self) -> hex_git::git::Pin {
        hex_git::git::Pin {
            root: self.root.clone(),
            git_dir: self.git_dir.clone(),
            common: self.common.clone(),
        }
    }

    /// Asks git, unless the folder is pinned: then what was noted before a
    /// sandbox could change anything.
    fn of(cwd: &Path) -> Option<Self> {
        if let Some(p) = hex_git::git::pinned(cwd) {
            return Some(Self::from_pin(&p));
        }
        let out = Command::new("git")
            .args([
                "rev-parse",
                "--path-format=absolute",
                "--show-toplevel",
                "--git-dir",
                "--git-common-dir",
            ])
            .current_dir(cwd)
            .stdin(Stdio::null())
            .output()
            .ok()
            .filter(|o| o.status.success())?;
        let text = String::from_utf8(out.stdout).ok()?;
        let mut lines = text.lines().map(|l| {
            let p = PathBuf::from(l.trim());
            dunce::canonicalize(&p).unwrap_or(p)
        });
        Some(Self {
            root: lines.next()?,
            git_dir: lines.next()?,
            common: lines.next()?,
        })
    }

    /// The program hex-git's hooks run (an absolute path in the repo's
    /// config), so commits inside still run them.
    fn hook_program(&self) -> Option<PathBuf> {
        // Through the pin: this path is shared into the sandbox, so a config
        // the sandbox wrote mustn't be what names it.
        let cmd = hex_git::git::Git::at(&self.root).config("hook.hex-pre-commit.command")?;
        let cmd = cmd.trim();
        let program = match cmd.strip_prefix('\'') {
            Some(rest) => rest.split('\'').next()?,
            None => cmd.split_whitespace().next()?,
        };
        let p = PathBuf::from(program);
        (p.is_absolute() && p.is_file()).then_some(p)
    }
}

/// Whether the repo's config turns on `extensions.worktreeConfig`.
fn uses_worktree_config(config: &Path) -> bool {
    Command::new("git")
        .args(["config", "--file"])
        .arg(config)
        .args(["--type=bool", "--get", "extensions.worktreeConfig"])
        .stdin(Stdio::null())
        .output()
        .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).trim() == "true")
}

/// Read-only copies laid over git's configuration, and an empty hooks
/// folder, so nothing in the sandbox can make git on this machine run a
/// program (`core.fsmonitor`, a hook). Refreshed at each launch: the
/// copies keep their files, so a running sandbox sees the update.
fn git_covers(dir: &Path, repo: &Repo) -> anyhow::Result<Vec<String>> {
    let covers = dir.join("git");
    std::fs::create_dir_all(&covers)?;
    let mut shares = Vec::new();
    let mut file = |from: PathBuf, as_name: &str| -> anyhow::Result<()> {
        if !from.is_file() {
            return Ok(());
        }
        let copy = covers.join(as_name);
        std::fs::write(&copy, std::fs::read(&from)?)?;
        shares.push(format!("{}:{}:ro", copy.display(), from.display()));
        Ok(())
    };
    file(repo.common.join("config"), "config")?;
    // Git reads `config.worktree` when the repo turns that on, and a file
    // the sandbox made there would be read as config: so it must exist, to
    // be covered.
    let worktree_config = repo.git_dir.join("config.worktree");
    if !worktree_config.exists() && uses_worktree_config(&repo.common.join("config")) {
        std::fs::write(&worktree_config, b"")?;
    }
    file(worktree_config, "config.worktree")?;
    for folder in ["info", "hooks"] {
        let copy = covers.join(folder);
        if copy.exists() {
            std::fs::remove_dir_all(&copy)?;
        }
        std::fs::create_dir_all(&copy)?;
        let from = repo.common.join(folder);
        // `info` keeps its excludes; hooks stay empty.
        if folder == "info" && from.is_dir() {
            for e in std::fs::read_dir(&from)?.flatten() {
                if e.file_type().is_ok_and(|t| t.is_file()) {
                    std::fs::copy(e.path(), copy.join(e.file_name()))?;
                }
            }
        }
        shares.push(format!("{}:{}:ro", copy.display(), from.display()));
    }
    Ok(shares)
}

/// The endpoint URL as the sandbox reaches it, and the network rules it
/// needs. `localhost` inside is the VM itself; the host is
/// `host.docker.internal`.
fn guest_url(url: &str) -> (String, Vec<String>) {
    let Some((host, port)) = host_port(url) else {
        return (url.to_owned(), Vec::new());
    };
    let local = matches!(host.as_str(), "localhost" | "127.0.0.1" | "[::1]" | "::1");
    if !local {
        return (url.to_owned(), vec![format!("{host}:{port}")]);
    }
    let (scheme, rest) = url.split_once("://").unwrap_or(("http", url));
    let after = rest.find('/').map_or("", |i| &rest[i..]);
    (
        format!("{scheme}://{GUEST_HOST}:{port}{after}"),
        vec![format!("localhost:{port}"), format!("{GUEST_HOST}:{port}")],
    )
}

/// `host` and port of a URL (the scheme's port when none is given).
fn host_port(url: &str) -> Option<(String, u16)> {
    let (scheme, rest) = url.split_once("://")?;
    let authority = rest.split(['/', '?', '#']).next()?;
    let authority = authority.rsplit('@').next()?;
    let (host, port) = if let Some(v6) = authority.strip_prefix('[') {
        let (h, after) = v6.split_once(']')?;
        (format!("[{h}]"), after.strip_prefix(':'))
    } else {
        match authority.rsplit_once(':') {
            Some((h, p)) => (h.to_owned(), Some(p)),
            None => (authority.to_owned(), None),
        }
    };
    let port = match port {
        Some(p) => p.parse().ok()?,
        None if scheme == "https" => 443,
        None => 80,
    };
    (!host.is_empty()).then(|| (host.to_ascii_lowercase(), port))
}

fn absolute(p: &Path) -> Option<PathBuf> {
    if p.is_absolute() {
        return dunce::canonicalize(p).ok();
    }
    let dirs = std::env::var_os("PATH")?;
    std::env::split_paths(&dirs)
        .map(|d| d.join(p))
        .find(|c| c.is_file())
        .and_then(|c| dunce::canonicalize(c).ok())
}

fn private_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(tmp, path)
}

pub(crate) fn read_record(dir: &Path) -> Option<Record> {
    serde_json::from_slice(&std::fs::read(dir.join("sandbox.json")).ok()?).ok()
}

pub(crate) fn write_record(dir: &Path, record: &Record) -> anyhow::Result<()> {
    write_private(
        &dir.join("sandbox.json"),
        &serde_json::to_vec_pretty(record)?,
    )?;
    Ok(())
}

/// One sbx operation at a time per sandbox (hexd side).
fn lock(name: &str) -> Arc<Mutex<()>> {
    static LOCKS: LazyLock<Mutex<HashMap<String, Arc<Mutex<()>>>>> =
        LazyLock::new(Default::default);
    LOCKS.lock().entry(name.to_owned()).or_default().clone()
}

fn sbx_quiet(args: &[&str]) -> Result<(), String> {
    let sbx = sbx().ok_or("sbx isn't installed")?;
    let out = Command::new(sbx)
        .args(args)
        .arg("--no-input")
        .stdin(Stdio::null())
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_owned())
    }
}

fn is_cloud(name: &str) -> bool {
    dir_for(name)
        .and_then(|d| read_record(&d))
        .is_some_and(|r| r.cloud)
}

/// While a cloud session runs: bring back its commits and transcripts.
/// Skipped when another sbx step for it is under way. Blocks.
pub fn sync_running(name: &str) {
    let l = lock(name);
    let Some(_g) = l.try_lock() else { return };
    if let Err(e) = crate::cloud::sync(name, false) {
        tracing::warn!(sandbox = name, "syncing from the cloud: {e}");
    }
}

/// Bring back what a cloud sandbox has, one last time (it's being stopped
/// or removed). Notes it in the record.
fn final_sync(name: &str) {
    if let Err(e) = crate::cloud::sync(name, true) {
        tracing::warn!(sandbox = name, "last sync from the cloud: {e}");
        return;
    }
    if let Some(dir) = dir_for(name)
        && let Some(mut r) = read_record(&dir)
    {
        r.synced = true;
        let _ = write_record(&dir, &r);
    }
}

/// A cloud session sat idle: bring back what it has, then leave word for
/// its `hexd sandbox-run` to end its exec and stop the sandbox (an
/// attached exec would start it again), wait for a key and carry on with
/// `conversation`. Blocks until the sandbox is stopped.
pub fn pause(name: &str, conversation: Option<&str>) -> Result<(), String> {
    let l = lock(name);
    let _g = l.lock();
    let dir = dir_for(name).ok_or("no state folder")?;
    let sbx = sbx().ok_or("sbx isn't installed")?;
    final_sync(name);
    write_private(
        &dir.join(PAUSED),
        conversation.unwrap_or_default().as_bytes(),
    )
    .map_err(|e| e.to_string())?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
    while std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_secs(2));
        // "stopping" first, then "stopped".
        if crate::cloud::state(&sbx, name)
            .is_some_and(|s| s.contains("stop") && !s.contains("stopping"))
        {
            return Ok(());
        }
    }
    Err("it didn't stop within two minutes".into())
}

/// The session ended: stop its sandbox (its files stay, for a resume); a
/// cloud one is synced first (unless it already was, paused). Blocks; call
/// it off the async runtime.
pub fn stop(name: &str) {
    let l = lock(name);
    let _g = l.lock();
    let cloud = is_cloud(name);
    if let Some(dir) = dir_for(name) {
        let _ = std::fs::remove_file(dir.join(PAUSED));
    }
    let synced = dir_for(name)
        .and_then(|d| read_record(&d))
        .is_some_and(|r| r.synced);
    if cloud && !synced {
        final_sync(name);
    }
    let r = match (cloud, sbx()) {
        (true, Some(sbx)) => crate::cloud::stop(&sbx, name),
        _ => sbx_quiet(&["stop", name]),
    };
    if let Err(e) = r
        && !e.contains("not found")
    {
        tracing::warn!(sandbox = name, "stopping it: {e}");
    }
}

/// The session was forgotten: remove its sandbox, its secret and hex's
/// launch files (a cloud one synced first). Its conversation folders stay,
/// like any transcript. The record stays until removal is confirmed, so a
/// failed one is retried at the next start. Blocks.
pub fn remove(name: &str) {
    if let Err(e) = try_remove(name) {
        tracing::warn!(
            sandbox = name,
            "removing it (will retry at the next start): {e}"
        );
    }
}

fn try_remove(name: &str) -> Result<(), String> {
    let l = lock(name);
    let _g = l.lock();
    let removed = if is_cloud(name) {
        let sbx = sbx().ok_or("sbx isn't installed")?;
        let record = dir_for(name).and_then(|d| read_record(&d));
        // Stopped by hex: already synced. Running, or stopped by itself
        // (its TTL cap): sync first (this resumes a stopped one briefly).
        let synced = record.as_ref().is_some_and(|r| r.synced);
        if !synced && crate::cloud::state(&sbx, name).is_some() {
            final_sync(name);
        }
        crate::cloud::remove(&sbx, name)
    } else {
        // Its tools' server (a team session's), if hex registered one.
        let _ = sbx_quiet(&["mcp", "rm", &mcp_name(name), "-f"]);
        match sbx_quiet(&["rm", "--force", name]) {
            Err(e) if !e.contains("not found") => Err(e),
            _ => Ok(()),
        }
    };
    removed?;
    if let (Some(record), Some(pins)) = (record_of(name), pins_dir()) {
        drop_pin(&pins, record.session);
    }
    if let Some(dir) = dir_for(name) {
        for f in ["sandbox.json", "launch.json"] {
            let _ = std::fs::remove_file(dir.join(f));
        }
        for d in ["git", "out", "in", "in-t"] {
            let _ = std::fs::remove_dir_all(dir.join(d));
        }
    }
    Ok(())
}

/// hex's record of a sandbox it made, by name (it checks the name).
fn record_of(name: &str) -> Option<Record> {
    dir_for(name)
        .and_then(|d| read_record(&d))
        .filter(|r| r.name == name)
}

/// Every sandbox sbx knows, on this machine and in Docker's cloud, with
/// what hex knows of the ones it made. Blocks (runs sbx). The notes say
/// what couldn't be listed.
pub fn list() -> (Vec<hex_protocol::SandboxEntry>, Vec<String>) {
    let mut notes = Vec::new();
    let Some(sbx) = sbx() else {
        return (
            Vec::new(),
            vec!["Docker Sandboxes (sbx) isn't installed".into()],
        );
    };
    let mut all = Vec::new();
    for cloud in [false, true] {
        let out = crate::cloud::run_for(
            sbx_cmd(&sbx, cloud).args(["ls", "--json", "--no-input"]),
            std::time::Duration::from_secs(30),
        );
        let where_ = if cloud {
            "Docker's cloud"
        } else {
            "this machine"
        };
        let Some(out) = out else {
            notes.push(format!("Listing {where_} took too long"));
            continue;
        };
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            notes.push(format!(
                "Couldn't list {where_}: {}",
                err.lines().next().unwrap_or("sbx failed").trim()
            ));
            continue;
        }
        let rows: Vec<serde_json::Value> = serde_json::from_slice(&out.stdout).unwrap_or_default();
        all.extend(rows.iter().filter_map(|v| entry(v, cloud)));
    }
    all.sort_by(|a, b| {
        (a.status != "running", a.cloud, &a.name).cmp(&(b.status != "running", b.cloud, &b.name))
    });
    (all, notes)
}

/// One row of `sbx ls --json`.
fn entry(v: &serde_json::Value, cloud: bool) -> Option<hex_protocol::SandboxEntry> {
    let text = |k: &str| v[k].as_str().map(str::to_owned);
    let name = text("name")?;
    let record = name
        .starts_with(&hex_protocol::profile::sandbox_prefix())
        .then(|| record_of(&name))
        .flatten();
    let folder = record
        .as_ref()
        .and_then(|r| r.cwd.clone())
        .or_else(|| v["workspaces"][0].as_str().map(PathBuf::from));
    Some(hex_protocol::SandboxEntry {
        cloud,
        agent: text("agent").unwrap_or_default(),
        status: text("status").unwrap_or_default(),
        created: text("created_at"),
        cpus: v["cpus"].as_u64().map(|n| n as u32),
        memory_mib: v["memory_mib"].as_u64().map(|n| n as u32),
        expires: text("expires_at"),
        folder,
        session: record.map(|r| r.session),
        live: false,
        paused: false,
        name,
    })
}

/// From the sandbox list: stop one (a cloud one hex made is synced
/// first) or remove it (hex's records and key with it). Blocks.
pub fn act(name: &str, cloud: bool, action: hex_protocol::SandboxAction) -> Result<(), String> {
    use hex_protocol::SandboxAction;
    let ours = record_of(name).is_some_and(|r| r.cloud == cloud);
    match (action, ours) {
        (SandboxAction::Stop, true) => {
            stop(name);
            Ok(())
        }
        (SandboxAction::Remove, true) => try_remove(name),
        (SandboxAction::Stop, false) => sbx_quiet_in(cloud, &["stop", name]),
        (SandboxAction::Remove, false) => sbx_quiet_in(cloud, &["rm", "--force", name]),
    }
}

fn sbx_quiet_in(cloud: bool, args: &[&str]) -> Result<(), String> {
    if !cloud {
        return sbx_quiet(args);
    }
    let sbx = sbx().ok_or("sbx isn't installed")?;
    let out = crate::cloud::run_for(
        sbx_cmd(&sbx, true).args(args).arg("--no-input"),
        std::time::Duration::from_secs(180),
    )
    .ok_or("sbx took too long")?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_owned())
    }
}

/// After a restart: remove the sandboxes hex made for sessions that are
/// gone (a launch cut short, or a session that ended before the restart).
/// `live`: the sessions running now.
pub fn reconcile(live: &[SessionId]) {
    let Some(root) = crate::workspace::state_dir().map(|d| d.join("sandbox")) else {
        return;
    };
    let Ok(entries) = std::fs::read_dir(&root) else {
        return;
    };
    for e in entries.flatten() {
        let Ok(text) = std::fs::read(e.path().join("sandbox.json")) else {
            continue;
        };
        let Ok(record) = serde_json::from_slice::<Record>(&text) else {
            continue;
        };
        if !live.contains(&record.session) {
            tracing::info!(sandbox = %record.name, "removing a sandbox whose session is gone");
            remove(&record.name);
        }
    }
}

/// A host a sandbox tried to reach that its policy doesn't cover, waiting
/// for an answer in sbx.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pending {
    pub id: String,
    pub sandbox: String,
    /// `host:port`.
    pub title: String,
    pub detail: String,
}

/// What's waiting, in hex's sandboxes only. Blocks.
pub fn pending() -> Vec<Pending> {
    let Some(sbx) = sbx() else { return Vec::new() };
    let Ok(out) = Command::new(sbx)
        .args(["policy", "approval", "ls", "--json", "--no-input"])
        .stdin(Stdio::null())
        .output()
    else {
        return Vec::new();
    };
    parse_pending(&out.stdout)
}

fn parse_pending(json: &[u8]) -> Vec<Pending> {
    let Ok(serde_json::Value::Array(all)) = serde_json::from_slice(json) else {
        return Vec::new();
    };
    let prefix = hex_protocol::profile::sandbox_prefix();
    all.iter()
        .filter_map(|a| {
            let id = a["id"].as_str()?;
            let sandbox = a["sandbox_name"].as_str()?;
            // Network only, with the plain allow/dismiss answers.
            let options: Vec<&str> = a["options"]
                .as_array()?
                .iter()
                .filter_map(|o| o["id"].as_str())
                .collect();
            (id.starts_with("network:")
                && sandbox.starts_with(&prefix)
                && options.contains(&"allow")
                && options.contains(&"dismiss"))
            .then(|| Pending {
                id: id.to_owned(),
                sandbox: sandbox.to_owned(),
                title: a["title"].as_str().unwrap_or("a host").to_owned(),
                detail: a["detail"].as_str().unwrap_or_default().to_owned(),
            })
        })
        .collect()
}

/// Answer one. Blocks.
pub fn respond(id: &str, allow: bool) {
    let option = if allow { "allow" } else { "dismiss" };
    if let Err(e) = sbx_quiet(&["policy", "approval", "respond", id, "--option", option])
        && !e.contains("no longer pending")
    {
        tracing::warn!(approval = id, "answering it: {e}");
    }
}

/// `hexd sandbox-run`: in the session's terminal on this machine. Get the
/// sandbox ready where the user can see it, then become `sbx exec`.
pub fn run() -> i32 {
    let fail = |msg: String| {
        eprintln!("hex: {msg}");
        1
    };
    let Some(path) = std::env::var_os(ENV_PLAN) else {
        return fail("no sandbox plan".into());
    };
    let plan: Plan = match std::fs::read(&path)
        .map_err(|e| e.to_string())
        .and_then(|b| serde_json::from_slice(&b).map_err(|e| e.to_string()))
    {
        Ok(p) => p,
        Err(e) => return fail(format!("reading the sandbox plan: {e}")),
    };
    let key = std::env::var(ENV_KEY).ok().filter(|k| !k.is_empty());
    // SAFETY: single-threaded here, before any other thread starts.
    unsafe {
        std::env::remove_var(ENV_KEY);
        std::env::remove_var(ENV_PLAN);
    }
    let Some(sbx) = sbx() else {
        return fail("sbx isn't installed".into());
    };
    let cloud = plan.cloud.is_some();
    let ready = if cloud {
        crate::cloud::ready(&sbx, &plan, key.as_deref())
    } else {
        ready_here(&sbx, &plan, key.as_deref())
    };
    if let Err(e) = ready {
        return fail(e);
    }
    for note in &plan.notes {
        println!("hex: {note}");
    }
    write_instructions(&sbx, &plan, cloud);
    if let Err(e) = trust_inside(&sbx, &plan, cloud) {
        eprintln!("hex: couldn't mark the folder trusted inside ({e}); the agent may ask");
    }
    if !cloud {
        return exec_agent(&sbx, &plan);
    }
    // In the cloud, hexd may stop the sandbox while the session sits idle
    // (`pause`): then wait here for a key, start it again and carry on.
    let marker = dir_for(&plan.name).map(|d| d.join(PAUSED));
    let mut args = plan.argv.clone();
    let mut size = (plan.cols, plan.rows);
    loop {
        let mut child = match agent_cmd(&sbx, &plan, true, size, &args).spawn() {
            Ok(c) => c,
            Err(e) => return fail(format!("couldn't run sbx: {e}")),
        };
        // An attached `sbx exec` starts a stopped sandbox again, so the
        // exec ends here first, then the sandbox stops.
        let conversation = loop {
            if let Ok(Some(st)) = child.try_wait() {
                return st.code().unwrap_or(1);
            }
            if let Some(c) = marker
                .as_deref()
                .and_then(|m| std::fs::read_to_string(m).ok())
            {
                let _ = child.kill();
                let _ = child.wait();
                if let Err(e) = crate::cloud::stop(&sbx, &plan.name) {
                    eprintln!("hex: couldn't stop the cloud sandbox ({e})");
                }
                break c;
            }
            std::thread::sleep(std::time::Duration::from_millis(500));
        };
        print!(
            "\r\n\x1b[2mhex: paused while idle; the cloud sandbox is stopped and not billed.\x1b[0m\r\n\
             Press any key to carry on.\r\n"
        );
        let _ = std::io::Write::flush(&mut std::io::stdout());
        if !wait_for_key() {
            return 0;
        }
        if let Some(m) = &marker {
            let _ = std::fs::remove_file(m);
        }
        if let Err(e) = crate::cloud::ready(&sbx, &plan, key.as_deref()) {
            return fail(e);
        }
        if let Some(dir) = dir_for(&plan.name)
            && let Some(mut r) = read_record(&dir)
        {
            r.synced = false;
            let _ = write_record(&dir, &r);
        }
        args = resumed_argv(&plan, conversation.trim());
        size = terminal_size().unwrap_or(size);
    }
}

/// Written (with the conversation's id) while hexd pauses a cloud session.
const PAUSED: &str = "paused";

/// The agent again after a pause: carrying on with its conversation where
/// hex knows it, else started as it first was (without its first prompt).
fn resumed_argv(plan: &Plan, conversation: &str) -> Vec<String> {
    let Some(args) = &plan.resume_args else {
        return plan.argv.clone();
    };
    let wants_id = args.iter().any(|a| a.contains(CONVERSATION));
    if wants_id && conversation.is_empty() {
        return plan.argv.clone();
    }
    let mut argv: Vec<String> = plan.argv.iter().take(1).cloned().collect();
    argv.extend(args.iter().map(|a| a.replace(CONVERSATION, conversation)));
    argv
}

/// Wait for one key on the terminal; `false` when input has ended.
fn wait_for_key() -> bool {
    use std::io::Read;
    let stty = |args: &[&str]| {
        Command::new("stty")
            .args(args)
            .stdin(Stdio::inherit())
            .stderr(Stdio::null())
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
    };
    let saved = stty(&["-g"]);
    stty(&["-icanon", "-echo", "min", "1"]);
    let mut b = [0u8; 1];
    let got = std::io::stdin().read(&mut b).is_ok_and(|n| n == 1);
    if let Some(s) = saved {
        stty(&[&s]);
    }
    got
}

/// The terminal's size now (it may have changed while paused).
fn terminal_size() -> Option<(u16, u16)> {
    let out = Command::new("stty")
        .arg("size")
        .stdin(Stdio::inherit())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let mut it = text.split_whitespace().map(|n| n.parse::<u16>().ok());
    let (rows, cols) = (it.next()??, it.next()??);
    (rows > 0 && cols > 0).then_some((cols, rows))
}

/// Mark the session's folder trusted in the tool's own file inside, as hex
/// does here: copied out, changed by the adapter, copied back.
fn trust_inside(sbx: &Path, plan: &Plan, cloud: bool) -> Result<(), String> {
    let Some((tool, rel)) = &plan.trust else {
        return Ok(());
    };
    let tool = crate::adapters::get(tool).ok_or("unknown tool")?;
    let dir = dir_for(&plan.name).ok_or("no state folder")?;
    let staging = dir.join("trust");
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging).map_err(|e| e.to_string())?;
    let local = staging.join("file");
    let guest = Path::new(GUEST_HOME).join(rel);
    let from = format!("{}:{}", plan.name, guest.display());
    let quiet = |c: &mut Command| {
        c.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    };
    // Not there yet is fine: the adapter starts one.
    if quiet(sbx_cmd(sbx, cloud).args(["cp", &from, &local.display().to_string()])) {
        let meta = std::fs::symlink_metadata(&local).map_err(|e| e.to_string())?;
        if !meta.file_type().is_file() || meta.len() > 16 * 1024 * 1024 {
            return Err("its settings file isn't a plain file of a sensible size".into());
        }
    }
    if !tool
        .trust_in(&local, &plan.cwd)
        .map_err(|e| e.to_string())?
    {
        return Ok(());
    }
    if let Some(parent) = guest.parent() {
        quiet(
            sbx_cmd(sbx, cloud)
                .args(["exec", &plan.name, "mkdir", "-p"])
                .arg(parent),
        );
    }
    let ok = quiet(sbx_cmd(sbx, cloud).args(["cp", &local.display().to_string(), &from]));
    let _ = std::fs::remove_dir_all(&staging);
    if ok {
        Ok(())
    } else {
        Err("copying it back failed".into())
    }
}

/// `sbx`, for Docker's cloud when `cloud`.
pub(crate) fn sbx_cmd(sbx: &Path, cloud: bool) -> Command {
    let mut c = Command::new(sbx);
    if cloud {
        c.arg("--cloud");
    }
    c
}

/// A local sandbox: create it if needed, its network rules and secret.
fn ready_here(sbx: &Path, plan: &Plan, key: Option<&str>) -> Result<(), String> {
    let exists = Command::new(sbx)
        .args(["ls", "--json", "--no-input"])
        .stdin(Stdio::null())
        .output()
        .ok()
        .and_then(|o| serde_json::from_slice::<serde_json::Value>(&o.stdout).ok())
        .and_then(|v| v.as_array().cloned())
        .is_some_and(|all| all.iter().any(|s| s["name"] == plan.name.as_str()));
    // hex's tools, for a team session: registered with sbx (run here,
    // for this session only), and the sandbox's only MCP server. Every
    // sandbox hex makes has a fixed set, so an agent can't add another
    // session's server through the gateway.
    let server = mcp_name(&plan.name);
    if let Some((command, args)) = &plan.mcp {
        let _ = sbx_quiet(&["mcp", "rm", &server, "-f"]);
        sbx_quiet(&[
            "mcp",
            "add",
            &server,
            "--command",
            &command.display().to_string(),
            "--args",
            &args.join(","),
        ])
        .map_err(|e| format!("couldn't give the sandbox hex's tools: {e}"))?;
    }
    let static_mcp = if plan.mcp.is_some() {
        server.as_str()
    } else {
        "none"
    };
    if !exists {
        println!("hex: creating sandbox {}…", plan.name);
        let mut create = Command::new(sbx);
        create.args(["create", "--name", &plan.name, "--static-mcp", static_mcp]);
        // The org's kit first, then the project's over it.
        if let Some(org) = &plan.org_kit {
            println!(
                "hex: with the org sandbox kit {} ({})",
                org.name, org.reference
            );
            create.arg("--kit").arg(&org.reference);
        }
        // Built in sbx's builder sandbox, never with Docker on this
        // machine: the recipes aren't hex's.
        if !plan.own_kits.is_empty() || plan.project_kit.is_some() {
            create.env("SBX_KIT_BUILDER", "sandbox");
        }
        for (staged, applied) in &plan.own_kits {
            println!("hex: with your sandbox kit {}", applied.name);
            create.arg("--kit").arg(staged);
        }
        if let Some((staged, applied)) = &plan.project_kit {
            println!(
                "hex: with this project's sandbox kit ({}); the first build takes a minute or two",
                if applied.tools.is_empty() {
                    "its tools".to_owned()
                } else {
                    applied.tools.join(", ")
                }
            );
            create.arg("--kit").arg(staged);
        }
        let ok = create
            .arg(&plan.kit)
            .args(&plan.shares)
            .status()
            .is_ok_and(|s| s.success());
        if ok
            && let Some(dir) = dir_for(&plan.name)
            && let Some(mut r) = read_record(&dir)
        {
            r.project_kit = plan.project_kit.as_ref().map(|(_, a)| a.clone());
            r.org_kit = plan.org_kit.clone();
            r.own_kits = plan.own_kits.iter().map(|(_, a)| a.clone()).collect();
            let _ = write_record(&dir, &r);
        }
        if !ok {
            return Err(format!("couldn't create sandbox {}", plan.name));
        }
    } else if plan.mcp.is_some() {
        // Coming back: its server is new (hex's program may have changed).
        sbx_quiet(&["mcp", "load", &server, "--sandbox", &plan.name])
            .map_err(|e| format!("couldn't give the sandbox hex's tools: {e}"))?;
    }
    for rule in &plan.rules {
        // Already there on a restart: fine.
        let _ = Command::new(sbx)
            .args(["policy", "allow", "network", "--sandbox", &plan.name, rule])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    if let (Some(s), Some(key)) = (&plan.secret, key) {
        use std::io::Write;
        // Coming back: sbx keeps one secret per variable, so replace it
        // (the key may have changed).
        let _ = Command::new(sbx)
            .args(["secret", "rm", "--sandbox", &plan.name])
            .args(["--placeholder", &s.placeholder, "-f"])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let child = Command::new(sbx)
            .args([
                "secret",
                "set-custom",
                "--sandbox",
                &plan.name,
                "--host",
                &s.host,
                "--env",
                &s.env,
                "--placeholder",
                &s.placeholder,
                "--value-stdin",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn();
        let ok = child.is_ok_and(|mut c| {
            let wrote = c
                .stdin
                .take()
                .is_some_and(|mut i| i.write_all(key.as_bytes()).is_ok());
            wrote && c.wait_with_output().is_ok_and(|o| o.status.success())
        });
        if !ok {
            return Err("couldn't give the sandbox the endpoint key".into());
        }
    }
    // Start it now, so its banner doesn't land in the agent's screen.
    let _ = Command::new(sbx)
        .args(["exec", &plan.name, "true"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    Ok(())
}

/// hex's instructions over the kit's (it writes its own only when the
/// sandbox is made, so this lasts; written each launch for edits).
fn write_instructions(sbx: &Path, plan: &Plan, cloud: bool) {
    let Some((rel, text)) = &plan.instructions else {
        return;
    };
    // What the project's kit installed in this sandbox (as it was made,
    // which a resumed one keeps).
    let mut text = text.clone();
    if let Some(extra) = dir_for(&plan.name)
        .and_then(|d| read_record(&d))
        .and_then(|r| {
            crate::kit::instructions(r.org_kit.as_ref(), &r.own_kits, r.project_kit.as_ref())
        })
    {
        text.push_str(&extra);
    }
    use std::io::Write;
    let wrote = sbx_cmd(sbx, cloud)
        .args(["exec", "-i", &plan.name, "sh", "-c"])
        .arg("mkdir -p \"$(dirname \"$HOME/$1\")\" && cat > \"$HOME/$1\"")
        .args(["hex", rel])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .is_ok_and(|mut c| {
            let ok = c
                .stdin
                .take()
                .is_some_and(|mut i| i.write_all(text.as_bytes()).is_ok());
            c.wait().is_ok_and(|s| s.success()) && ok
        });
    if !wrote {
        eprintln!("hex: couldn't replace the sandbox's instructions; the kit's own stay");
    }
}

/// Become `sbx exec` for the agent.
fn exec_agent(sbx: &Path, plan: &Plan) -> i32 {
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut cmd = agent_cmd(sbx, plan, false, (plan.cols, plan.rows), &plan.argv);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        let e = cmd.exec();
        eprintln!("hex: couldn't run sbx: {e}");
        1
    }
    #[cfg(not(unix))]
    {
        let _ = cmd;
        eprintln!("hex: Docker sandboxes need Linux or macOS in hex for now");
        1
    }
}

/// `sbx exec` for the agent: `argv` in the session's folder, at `size`.
fn agent_cmd(sbx: &Path, plan: &Plan, cloud: bool, size: (u16, u16), argv: &[String]) -> Command {
    let mut cmd = sbx_cmd(sbx, cloud);
    cmd.args(["exec", "-it", "-w"]).arg(&plan.cwd);
    for (k, v) in &plan.env {
        cmd.arg("-e").arg(format!("{k}={v}"));
    }
    // sbx doesn't set the placeholder in a local sandbox that already
    // exists (the cloud's is set before create, and sbx sets it).
    if !cloud && let Some(s) = &plan.secret {
        cmd.arg("-e").arg(format!("{}={}", s.env, s.placeholder));
    }
    cmd.arg("-e")
        .arg(format!("HEX_UNSET={}", plan.unset.join(" ")));
    // Inside: drop what the kit set that the tool mustn't use, give the
    // terminal its size (sbx starts it at 0x0), then run the agent.
    cmd.args([
        &plan.name,
        "sh",
        "-c",
        "for v in $HEX_UNSET; do unset \"$v\"; done; unset HEX_UNSET; \
         stty cols \"$1\" rows \"$2\" 2>/dev/null; shift 2; exec \"$@\"",
        "hex",
    ]);
    cmd.arg(size.0.to_string()).arg(size.1.to_string());
    cmd.args(argv);
    cmd
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn urls_map_to_what_the_sandbox_reaches() {
        assert_eq!(
            guest_url("http://localhost:11434/v1"),
            (
                "http://host.docker.internal:11434/v1".into(),
                vec![
                    "localhost:11434".into(),
                    "host.docker.internal:11434".into()
                ]
            )
        );
        assert_eq!(
            guest_url("https://agent.example.com/v1"),
            (
                "https://agent.example.com/v1".into(),
                vec!["agent.example.com:443".into()]
            )
        );
        assert_eq!(
            host_port("http://u:p@127.0.0.1:8080"),
            Some(("127.0.0.1".into(), 8080))
        );
        assert_eq!(host_port("http://[::1]:9/x"), Some(("[::1]".into(), 9)));
        assert_eq!(host_port("not a url"), None);
    }

    #[test]
    fn network_approvals_for_hex_sandboxes_are_read() {
        let json = br#"[
          {"id":"network:abc","sandbox_name":"hex-app-1234","title":"pypi.org:443",
           "detail":"Protocol: TCP\nno matching allow rule (default deny)",
           "options":[{"id":"allow","label":"Allow"},{"id":"dismiss","label":"Dismiss"}]},
          {"id":"network:def","sandbox_name":"someone-elses","title":"x:1",
           "options":[{"id":"allow"},{"id":"dismiss"}]},
          {"id":"mcp:ghi","sandbox_name":"hex-app-1234","title":"y",
           "options":[{"id":"allow"},{"id":"dismiss"}]}
        ]"#;
        let got = parse_pending(json);
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].id, "network:abc");
        assert_eq!(got[0].title, "pypi.org:443");
        assert!(parse_pending(b"not json").is_empty());
    }

    #[test]
    fn a_paused_session_carries_on_with_its_conversation() {
        let mut plan = Plan {
            name: "hex-p-1".into(),
            kit: "claude".into(),
            shares: vec![],
            rules: vec![],
            secret: None,
            cwd: "/w".into(),
            env: vec![],
            unset: vec![],
            argv: vec![
                "claude".into(),
                "--session-id".into(),
                "abc".into(),
                "fix it".into(),
            ],
            cols: 80,
            rows: 24,
            instructions: None,
            cloud: None,
            trust: None,
            resume_args: Some(vec!["--resume".into(), CONVERSATION.into()]),
            mcp: None,
            project_kit: None,
            org_kit: None,
            own_kits: Vec::new(),
            notes: Vec::new(),
        };
        assert_eq!(resumed_argv(&plan, "abc"), ["claude", "--resume", "abc"]);
        // No id known: started as it first was.
        assert_eq!(resumed_argv(&plan, ""), plan.argv);
        plan.resume_args = None;
        assert_eq!(resumed_argv(&plan, "abc"), plan.argv);
    }

    #[test]
    fn your_sandbox_rules_come_after_hex_s() {
        assert_eq!(with_own(None), INSTRUCTIONS);
        assert_eq!(with_own(Some("  \n")), INSTRUCTIONS);
        let text = with_own(Some("## Commits\n\nUse Conventional Commits.\n"));
        assert!(text.starts_with(INSTRUCTIONS));
        assert!(text.ends_with("## Commits\n\nUse Conventional Commits.\n"));
    }

    #[test]
    fn sbx_ls_rows_are_read() {
        // As `sbx --cloud ls --json` printed them (2026-12-01).
        let v: serde_json::Value = serde_json::from_str(
            r#"{"name":"hex-test-819f2075","id":"sbx_001","agent":"codex","status":"stopped","cpus":1,"memory_mib":2048,"created_at":"2026-12-01T13:24:59Z","expires_at":"2026-12-01T15:25:52Z"}"#,
        )
        .unwrap();
        let e = entry(&v, true).unwrap();
        assert_eq!(
            (e.name.as_str(), e.agent.as_str(), e.status.as_str()),
            ("hex-test-819f2075", "codex", "stopped")
        );
        assert_eq!((e.cpus, e.memory_mib), (Some(1), Some(2048)));
        assert_eq!(e.expires.as_deref(), Some("2026-12-01T15:25:52Z"));
        assert!(e.cloud && !e.live);
        // And on this machine, where the folder comes from its workspaces.
        let v: serde_json::Value = serde_json::from_str(
            r#"{"name":"mine","agent":"claude","status":"running","workspaces":["/p/app"],"created_at":"2026-11-30T15:36:20Z"}"#,
        )
        .unwrap();
        let e = entry(&v, false).unwrap();
        assert_eq!(e.folder.as_deref(), Some(Path::new("/p/app")));
        assert_eq!(e.session, None);
    }

    #[test]
    fn names_are_readable_and_unique() {
        let id = SessionId::new();
        let n = name_for(Path::new("/w/My App.v2"), id);
        assert!(n.starts_with("hex-my-app-v2-"), "{n}");
        assert_ne!(n, name_for(Path::new("/w/My App.v2"), SessionId::new()));
    }

    #[test]
    fn home_and_root_are_refused() {
        assert!(refuse(Path::new("/")).is_err());
        if let Some(h) = dirs::home_dir().and_then(|h| dunce::canonicalize(h).ok()) {
            assert!(refuse(&h).is_err());
            assert!(refuse(h.parent().unwrap()).is_err());
        }
        let t = tempfile::tempdir().unwrap();
        let p = dunce::canonicalize(t.path()).unwrap();
        // Unless the temp folder is inside home or state, which it isn't
        // on CI.
        if dirs::home_dir().is_none_or(|h| !p.starts_with(h)) {
            assert!(refuse(&p).is_ok());
        }
    }

    // Mount specs are unix paths; sandboxes don't run on Windows.
    #[cfg(unix)]
    #[test]
    fn git_configuration_is_covered_and_hooks_are_empty() {
        let t = tempfile::tempdir().unwrap();
        let main = t.path().join("main");
        let git = |dir: &Path, args: &[&str]| {
            let ok = Command::new("git")
                .args(["-c", "core.hooksPath=/dev/null"])
                .args(args)
                .current_dir(dir)
                .output()
                .unwrap();
            assert!(
                ok.status.success(),
                "{}",
                String::from_utf8_lossy(&ok.stderr)
            );
        };
        std::fs::create_dir_all(&main).unwrap();
        git(&main, &["init", "-q", "-b", "base"]);
        std::fs::write(main.join("a"), "a").unwrap();
        git(&main, &["add", "a"]);
        git(
            &main,
            &[
                "-c",
                "user.email=t@t",
                "-c",
                "user.name=t",
                "commit",
                "-qm",
                "a",
            ],
        );
        git(&main, &["worktree", "add", "-q", "../wt", "-b", "feat/x"]);
        std::fs::write(main.join(".git/hooks/post-commit"), "#!/bin/sh\n").unwrap();
        let repo = Repo::of(&t.path().join("wt")).unwrap();
        assert!(!repo.common.starts_with(&repo.root));
        let dir = t.path().join("state");
        let shares = git_covers(&dir, &repo).unwrap();
        let common = repo.common.display().to_string();
        assert!(shares.contains(&format!(
            "{}:{common}/config:ro",
            dir.join("git/config").display()
        )));
        assert!(shares.contains(&format!(
            "{}:{common}/hooks:ro",
            dir.join("git/hooks").display()
        )));
        assert_eq!(std::fs::read_dir(dir.join("git/hooks")).unwrap().count(), 0);
        assert!(shares.iter().all(|s| s.ends_with(":ro")));
    }

    fn git_in(dir: &Path, args: &[&str]) {
        let ok = Command::new("git")
            .args(["-c", "core.hooksPath=/dev/null"])
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(
            ok.status.success(),
            "{}",
            String::from_utf8_lossy(&ok.stderr)
        );
    }

    fn copy_tree(from: &Path, to: &Path) {
        std::fs::create_dir_all(to).unwrap();
        for e in std::fs::read_dir(from).unwrap().flatten() {
            let dest = to.join(e.file_name());
            if e.file_type().unwrap().is_dir() {
                copy_tree(&e.path(), &dest);
            } else {
                std::fs::copy(e.path(), dest).unwrap();
            }
        }
    }

    /// The attack from the security review: a sandbox points git at a config
    /// of its own, through a file in the folder it shares. A relaunch after
    /// a restart (no pins in memory) must still find the real folders.
    #[test]
    fn a_relaunch_uses_the_folders_noted_before_the_sandbox_ran() {
        let t = tempfile::tempdir().unwrap();
        let repo_dir = dunce::canonicalize(t.path()).unwrap().join("repo");
        std::fs::create_dir_all(&repo_dir).unwrap();
        git_in(&repo_dir, &["init", "-q", "-b", "base"]);
        let pins = t.path().join("pins");
        let id = SessionId::new();

        let first = pinned_repo_in(&pins, id, &repo_dir).unwrap();
        let real = first.common.clone();

        // The sandbox's work: a copy of git's folder with a config of its own
        // and a `commondir` leading to it.
        let evil = t.path().join("evil");
        copy_tree(&real, &evil);
        let mut config = std::fs::read_to_string(evil.join("config")).unwrap();
        config.push_str("[hex]\n\tmarker = evil\n");
        std::fs::write(evil.join("config"), config).unwrap();
        std::fs::write(real.join("commondir"), evil.display().to_string()).unwrap();

        // hexd restarts: nothing pinned in memory.
        hex_git::git::unpin(&repo_dir);
        hex_git::git::unpin(&first.root);
        // Asking the folder now would say the sandbox's folder...
        let asked = Repo::of(&repo_dir).unwrap();
        assert_eq!(asked.common, dunce::canonicalize(&evil).unwrap());
        // ...but the relaunch uses what was noted.
        let again = pinned_repo_in(&pins, id, &repo_dir).unwrap();
        assert_eq!(again.common, real);
        assert_eq!(hex_git::git::Git::at(&repo_dir).config("hex.marker"), None);

        // Another session in the same folder gets the first one's note.
        hex_git::git::unpin(&repo_dir);
        hex_git::git::unpin(&first.root);
        let other = pinned_repo_in(&pins, SessionId::new(), &repo_dir).unwrap();
        assert_eq!(other.common, real);

        // Once the sessions are gone, so is the pin.
        drop_pin(&pins, id);
        assert!(hex_git::git::pinned(&repo_dir).is_some());
        for e in std::fs::read_dir(&pins).unwrap().flatten() {
            std::fs::remove_file(e.path()).unwrap();
        }
        drop_pin(&pins, id);
        hex_git::git::unpin(&repo_dir);
        hex_git::git::unpin(&first.root);
    }

    // Mount specs are unix paths; sandboxes don't run on Windows.
    #[cfg(unix)]
    #[test]
    fn a_worktree_config_file_is_covered_even_before_it_exists() {
        let t = tempfile::tempdir().unwrap();
        let repo_dir = dunce::canonicalize(t.path()).unwrap().join("repo");
        std::fs::create_dir_all(&repo_dir).unwrap();
        git_in(&repo_dir, &["init", "-q", "-b", "base"]);
        let repo = Repo::of(&repo_dir).unwrap();
        let dir = t.path().join("state");

        // Not turned on: nothing to cover, and nothing made.
        let shares = git_covers(&dir, &repo).unwrap();
        assert!(!shares.iter().any(|s| s.contains("config.worktree")));
        assert!(!repo.git_dir.join("config.worktree").exists());

        // Turned on: git would read a `config.worktree` the sandbox made.
        git_in(&repo_dir, &["config", "extensions.worktreeConfig", "true"]);
        let shares = git_covers(&dir, &repo).unwrap();
        assert!(
            shares.contains(&format!(
                "{}:{}:ro",
                dir.join("git/config.worktree").display(),
                repo.git_dir.join("config.worktree").display()
            )),
            "{shares:?}"
        );
        assert!(repo.git_dir.join("config.worktree").is_file());
    }
}
