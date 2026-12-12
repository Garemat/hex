//! Claude Code: OSC 7501 status (and hooks), conversations it lets hex
//! name up front (`--session-id`) and resume (`--resume`), trust in
//! `~/.claude.json`, and hex's own model list (Claude Code has none to
//! read; the aliases always mean the latest).

mod assistant;
mod limits;
mod transcript;
mod usage;

use super::{
    Agents, Catalog, Conversations, Headless, Hit, Mcp, Message, Opt, Role, Tool, Tracker,
    agent_name, model, tokens,
};
use crate::spells::{Adapter, Launch, Resume};
use crate::teams::{AgentDef, Teams, Tools};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

const EFFORTS: &[&str] = &["low", "medium", "high", "xhigh", "max"];

pub struct Claude;

impl Tool for Claude {
    fn id(&self) -> &'static str {
        "claude"
    }
    fn vendor(&self) -> &'static str {
        "Anthropic"
    }
    fn name(&self) -> &'static str {
        "Claude Code"
    }
    fn program(&self) -> &'static str {
        "claude"
    }

    /// The project's transcripts only (`projects/<key>`): sign-in and
    /// settings stay inside, under sbx.
    fn guest_folders(&self, cwd: &Path) -> Vec<PathBuf> {
        vec![Path::new(".claude/projects").join(project_key(cwd))]
    }

    fn sandbox_kit(&self) -> &'static str {
        "claude"
    }

    fn guest_instructions(&self) -> Option<&'static str> {
        Some(".claude/CLAUDE.md")
    }

    fn guest_trust(&self) -> Option<&'static str> {
        Some(".claude.json")
    }

    fn trust_in(&self, file: &Path, folder: &Path) -> anyhow::Result<bool> {
        if !file.exists() {
            std::fs::write(file, "{}")?;
        }
        trust_claude(file, folder)
    }

    fn option(&self, option: Opt) -> Option<&'static [&'static str]> {
        Some(match option {
            Opt::Model => &["--model", "{model}"],
            Opt::Effort => &["--effort", "{effort}"],
            Opt::Prompt => &["{prompt}"],
        })
    }

    fn state(&self) -> Adapter {
        Adapter::ClaudeHooks
    }

    /// An Anthropic-compatible endpoint (a gateway such as LiteLLM, or a
    /// local server). The key goes as a bearer token; without one a
    /// placeholder stands in, so the claude.ai login is never sent to the
    /// endpoint.
    fn endpoint(&self, ep: &super::Endpoint<'_>) -> super::Wiring {
        let mut w = super::Wiring {
            clear: vec!["ANTHROPIC_API_KEY", "CLAUDE_CODE_OAUTH_TOKEN"],
            ..Default::default()
        };
        w.env.push(("ANTHROPIC_BASE_URL".into(), ep.url.into()));
        w.env.push((
            "ANTHROPIC_AUTH_TOKEN".into(),
            ep.key.unwrap_or("hex-no-key").into(),
        ));
        if let Some(m) = ep.model {
            w.env.push(("ANTHROPIC_MODEL".into(), m.into()));
        }
        w
    }

    fn resume(&self) -> Resume {
        Resume::Native
    }

    fn conversation_args(&self, launch: Launch, own: &[String]) -> Vec<String> {
        let picks = |a: &String| {
            matches!(
                a.as_str(),
                "--session-id" | "--resume" | "--continue" | "-r" | "-c"
            )
        };
        if own.iter().any(picks) {
            return Vec::new();
        }
        match launch {
            Launch::New { id } => vec!["--session-id".into(), id.into()],
            Launch::Resume { id } => vec!["--resume".into(), id.into()],
        }
    }

    fn trust(&self, folder: &Path) -> anyhow::Result<bool> {
        match claude_file() {
            Some(file) if file.exists() => trust_claude(&file, folder),
            _ => Ok(false),
        }
    }

    fn agents(&self) -> Option<&dyn Agents> {
        Some(self)
    }

    fn conversations(&self) -> Option<&dyn Conversations> {
        Some(self)
    }

    fn assistant(&self) -> Option<&dyn super::Assistant> {
        Some(self)
    }

    fn limits(&self) -> Option<&dyn super::Limits> {
        Some(self)
    }

    fn imports_agents_md(&self, folder: &Path) -> bool {
        crate::instructions::claude_imports_agents_md(folder)
    }

    fn trusts(&self, folder: &Path) -> bool {
        claude_file()
            .and_then(|f| std::fs::read(f).ok())
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
            .is_some_and(|state| trusted_in(&state, folder))
    }

    /// Into the one `--append-system-prompt` (it takes a single value):
    /// after a team's brief if there is one, else a new one at the end.
    fn takes_instructions(&self) -> bool {
        true
    }

    fn add_instructions(&self, args: &mut Vec<String>, text: &str) {
        match args.iter().rposition(|a| a == "--append-system-prompt") {
            Some(i) if i + 1 < args.len() => {
                args[i + 1] = format!("{}\n\n{text}", args[i + 1]);
            }
            _ => args.extend(["--append-system-prompt".to_owned(), text.to_owned()]),
        }
    }

    fn headless(&self) -> Option<&dyn Headless> {
        Some(self)
    }

    fn catalog(&self) -> Catalog {
        Catalog {
            models: vec![
                model(
                    "opus",
                    "Opus (latest)",
                    "Most capable; for planning and hard problems",
                ),
                model("sonnet", "Sonnet (latest)", "Balanced; good for building"),
                model("haiku", "Haiku (latest)", "Fast and cheap; for lookups"),
                model("claude-fable-5-2", "Fable 5.2", ""),
                model("claude-opus-5-5", "Opus 5.5", ""),
                model("claude-sonnet-5-5", "Sonnet 5.5", ""),
                model("claude-haiku-5-5", "Haiku 5.5", ""),
            ],
            efforts: EFFORTS.iter().map(|e| (*e).to_owned()).collect(),
            source:
                "hex's list (Claude Code doesn't publish one); the aliases always mean the latest"
                    .into(),
        }
    }
}

/// Claude Code's state file: `$CLAUDE_CONFIG_DIR/.claude.json`, else
/// `~/.claude.json`.
fn claude_file() -> Option<PathBuf> {
    match std::env::var_os("CLAUDE_CONFIG_DIR") {
        Some(dir) if !dir.is_empty() => Some(PathBuf::from(dir).join(".claude.json")),
        _ => dirs::home_dir().map(|h| h.join(".claude.json")),
    }
}

/// Set `projects[folder].hasTrustDialogAccepted`. Claude rewrites this file
/// often, so read it just before and replace it in one rename.
fn trust_claude(file: &Path, folder: &Path) -> anyhow::Result<bool> {
    // One read-modify-write at a time, or two folders trusted together
    // lose one.
    static WRITING: parking_lot::Mutex<()> = parking_lot::Mutex::new(());
    let _one = WRITING.lock();
    let mut state: Value = serde_json::from_slice(&std::fs::read(file)?)?;
    let key = folder.to_string_lossy().into_owned();
    let Some(root) = state.as_object_mut() else {
        anyhow::bail!("{} isn't a JSON object", file.display());
    };
    let projects = root
        .entry("projects")
        .or_insert_with(|| Value::Object(Default::default()));
    let Some(projects) = projects.as_object_mut() else {
        anyhow::bail!("unexpected `projects` in {}", file.display());
    };
    let entry = projects
        .entry(key)
        .or_insert_with(|| Value::Object(Default::default()));
    if entry["hasTrustDialogAccepted"] == true {
        return Ok(true);
    }
    entry["hasTrustDialogAccepted"] = Value::Bool(true);
    let tmp = file.with_extension(format!("json.hex-{}", std::process::id()));
    std::fs::write(&tmp, serde_json::to_vec_pretty(&state)?)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(&tmp, file)?;
    Ok(true)
}

impl Agents for Claude {
    fn write_agents(&self, folder: &Path, agents: &[(&str, &AgentDef)]) -> anyhow::Result<()> {
        // Interactive Claude Code ignores `--agents` (2.1.326 honours it only
        // with --print), so agents go in files.
        write_agents(agents, folder)
    }

    fn session_args(&self, role: Role, mcp: &Mcp, instructions: &str) -> Vec<String> {
        let checker = !matches!(role, Role::Lead { .. });
        let server = match mcp.gateway {
            Some(url) => json!({
                "type": "http",
                "url": url,
                "headers": {"Authorization": crate::adapters::GATEWAY_AUTH},
            }),
            None => json!({
                "type": "stdio",
                "command": mcp.hexd,
                "args": mcp.args(),
                "env": {"HEX_SOCKET": mcp.socket, "HEX_SESSION_ID": mcp.session.to_string()},
            }),
        };
        let config = json!({"mcpServers": {"hex": server}});
        let mut args = vec![
            "--mcp-config".to_owned(),
            config.to_string(),
            "--allowedTools".to_owned(),
            if checker {
                "mcp__hex,Read,Grep,Glob"
            } else {
                "mcp__hex"
            }
            .to_owned(),
        ];
        // Read-only roles can't edit, and a shell can (`> file`, `sed -i`), so
        // they don't get one either: a reviewer or a read-only lead reads and
        // reports. A verifier keeps Bash (to run tests), which asks first, in
        // the pane being watched.
        if checker || role == (Role::Lead { read_only: true }) {
            let denied = if role == Role::Verifier {
                "Edit,Write,NotebookEdit"
            } else {
                "Edit,Write,NotebookEdit,Bash"
            };
            args.extend(["--disallowedTools".to_owned(), denied.to_owned()]);
        }
        // Last, and taking exactly one value, so a trailing prompt argument
        // isn't swallowed by the list-taking flags above.
        args.extend(["--append-system-prompt".to_owned(), instructions.to_owned()]);
        args
    }
}

impl Headless for Claude {
    fn args(&self, _folder: &Path, model: Option<&str>, _out: &Path) -> Vec<String> {
        let mut args: Vec<String> = [
            "-p",
            "--output-format",
            "json",
            "--no-session-persistence",
            "--tools",
            "Read,Grep,Glob",
        ]
        .map(str::to_owned)
        .into();
        if let Some(m) = model {
            args.extend(["--model".to_owned(), m.to_owned()]);
        }
        args
    }

    fn decode(&self, stdout: &str, _out: &Path) -> Result<(String, Option<String>), String> {
        let v: Value = serde_json::from_str(stdout.trim()).unwrap_or(Value::Null);
        if v["is_error"] == true {
            return Err(format!(
                "Claude Code: {}",
                v["result"].as_str().unwrap_or("failed")
            ));
        }
        Ok((
            v["result"].as_str().unwrap_or_default().to_owned(),
            claude_usage(&v),
        ))
    }
}

fn claude_usage(v: &Value) -> Option<String> {
    let u = &v["usage"];
    let fresh =
        u["input_tokens"].as_u64()? + u["cache_creation_input_tokens"].as_u64().unwrap_or(0);
    let cached = u["cache_read_input_tokens"].as_u64().unwrap_or(0);
    Some(tokens(
        fresh + cached,
        cached,
        u["output_tokens"].as_u64().unwrap_or(0),
    ))
}

/// Claude Code agent files: `.claude/agents/hex-*.md` in the folder, kept
/// out of commits.
fn write_agents(agents: &[(&str, &AgentDef)], folder: &Path) -> anyhow::Result<()> {
    let name = agent_name;
    if agents.is_empty() {
        return Ok(());
    }
    let dir = folder.join(".claude").join("agents");
    std::fs::create_dir_all(&dir)?;
    // JSON strings are valid YAML scalars, which keeps the front matter safe.
    let q = |s: &str| Value::String(s.to_owned()).to_string();
    for (n, a) in agents {
        let mut front = vec![
            format!("name: {}", q(&name(n))),
            format!("description: {}", q(&a.description)),
        ];
        let mut tools: Vec<&str> = match a.tools {
            Tools::Read => vec!["Read", "Grep", "Glob"],
            Tools::Research => vec!["Read", "Grep", "Glob", "WebSearch", "WebFetch"],
            Tools::All => vec![],
        };
        if a.saves_plan && !tools.is_empty() {
            tools.extend(["mcp__hex__save_plan", "mcp__hex__second_opinion"]);
        }
        if !tools.is_empty() {
            front.push(format!("tools: {}", q(&tools.join(", "))));
        }
        if let Some(model) = Teams::model("claude", a) {
            front.push(format!("model: {}", q(&model)));
        }
        if let Some(effort) = &a.effort {
            front.push(format!("effort: {}", q(effort)));
        }
        if let Some(turns) = a.max_turns {
            front.push(format!("maxTurns: {turns}"));
        }
        let text = format!(
            "---\n{}\n---\n\n<!-- Written by hex for the session's team; not committed (see .git/info/exclude). -->\n\n{}\n",
            front.join("\n"),
            a.prompt.trim()
        );
        std::fs::write(dir.join(format!("{}.md", name(n))), text)?;
    }
    crate::repo::exclude(folder, ".claude/agents/hex-*.md")?;
    Ok(())
}

impl Conversations for Claude {
    fn live(&self, pid: u32) -> Option<String> {
        live_conversation_in(&claude_dir()?, pid)
    }

    fn live_cwd(&self, pid: u32) -> Option<PathBuf> {
        live_cwd_in(&claude_dir()?, pid)
    }

    fn transcript(&self, home: Option<&Path>, cwd: &Path, id: &str) -> Option<PathBuf> {
        let root = match home {
            Some(h) => h.join(".claude"),
            None => claude_dir()?,
        };
        Some(transcript_in(&root, cwd, id))
    }

    fn tracker(&self) -> Box<dyn Tracker> {
        Box::new(usage::Tracker::default())
    }

    fn messages(&self, path: &Path) -> Vec<Message> {
        transcript::messages(path)
    }

    fn search(&self, path: &Path, query: &str, limit: usize, who: (bool, bool)) -> Vec<Hit> {
        transcript::search(path, query, limit, who)
    }
}

impl Tracker for usage::Tracker {
    fn poll(&mut self, path: &Path) -> Option<hex_protocol::Usage> {
        usage::Tracker::poll(self, path)
    }
    fn name(&self) -> Option<String> {
        self.name.clone()
    }
    fn summary(&self) -> Option<String> {
        self.summary.clone()
    }
}

/// Where Claude Code keeps transcripts: `$CLAUDE_CONFIG_DIR` or `~/.claude`.
pub fn claude_dir() -> Option<PathBuf> {
    match std::env::var_os("CLAUDE_CONFIG_DIR") {
        Some(dir) if !dir.is_empty() => Some(dir.into()),
        _ => dirs::home_dir().map(|h| h.join(".claude")),
    }
}

/// Claude's folder name for a project: the real path with every
/// non-alphanumeric character replaced by `-`.
fn project_key(cwd: &Path) -> String {
    let real = dunce::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    real.to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect()
}

/// Where Claude keeps conversation `id` for a session run in `cwd`, under
/// `root` (its config folder).
fn transcript_in(root: &Path, cwd: &Path, id: &str) -> PathBuf {
    root.join("projects")
        .join(project_key(cwd))
        .join(format!("{id}.jsonl"))
}

/// What a running Claude process says about itself in `sessions/<pid>.json`,
/// which it keeps up to date (after `/clear`, or a move to a worktree).
fn live_state_in(root: &Path, pid: u32) -> Option<serde_json::Value> {
    let text = std::fs::read_to_string(root.join("sessions").join(format!("{pid}.json"))).ok()?;
    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    (v["pid"].as_u64() == Some(u64::from(pid))).then_some(v)
}

/// The conversation a running Claude process is on right now.
fn live_conversation_in(root: &Path, pid: u32) -> Option<String> {
    live_state_in(root, pid)?["sessionId"]
        .as_str()
        .map(str::to_owned)
}

/// The folder a running Claude process is in right now.
fn live_cwd_in(root: &Path, pid: u32) -> Option<PathBuf> {
    live_state_in(root, pid)?["cwd"]
        .as_str()
        .filter(|c| !c.is_empty())
        .map(PathBuf::from)
}

/// Whether Claude's state trusts `folder` or a folder above it.
fn trusted_in(state: &Value, folder: &Path) -> bool {
    folder.ancestors().any(|dir| {
        state["projects"][dir.to_string_lossy().as_ref()]["hasTrustDialogAccepted"] == true
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use hex_protocol::SessionId;

    fn disallowed(role: Role) -> Option<String> {
        let mcp = Mcp {
            hexd: Path::new("/bin/hexd"),
            socket: "/run/hex.sock",
            session: SessionId::new(),
            review: true,
            approve: &[],
            gateway: None,
        };
        let args = Claude.session_args(role, &mcp, "instructions");
        let at = args.iter().position(|a| a == "--disallowedTools")?;
        args.get(at + 1).cloned()
    }

    /// "Read-only" means it can't write through a shell either, except for a
    /// verifier, who runs the tests.
    #[test]
    fn read_only_roles_have_no_shell_but_a_verifier_does() {
        let tools = |role| disallowed(role).unwrap_or_default();
        assert_eq!(tools(Role::Reviewer), "Edit,Write,NotebookEdit,Bash");
        assert_eq!(
            tools(Role::Lead { read_only: true }),
            "Edit,Write,NotebookEdit,Bash"
        );
        assert_eq!(tools(Role::Verifier), "Edit,Write,NotebookEdit");
        // A builder lead can do anything its settings allow.
        assert_eq!(disallowed(Role::Lead { read_only: false }), None);
    }

    #[test]
    fn claude_trust_is_recorded_and_everything_else_kept() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(".claude.json");
        std::fs::write(
            &file,
            r#"{"numStartups": 3, "projects": {"/a": {"allowedTools": ["x"]}}}"#,
        )
        .unwrap();
        assert!(trust_claude(&file, Path::new("/work/app")).unwrap());
        let v: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        assert_eq!(v["projects"]["/work/app"]["hasTrustDialogAccepted"], true);
        assert_eq!(v["projects"]["/a"]["allowedTools"][0], "x");
        assert_eq!(v["numStartups"], 3);
    }

    #[test]
    fn usage_from_print_json() {
        let v = serde_json::json!({"usage": {"input_tokens": 4, "cache_creation_input_tokens": 3463, "cache_read_input_tokens": 3392, "output_tokens": 63}});
        assert_eq!(
            claude_usage(&v).as_deref(),
            Some("6k input (3k cached), 63 output")
        );
    }

    #[test]
    fn project_keys_match_claude() {
        assert_eq!(
            project_key(Path::new("/no/such/hex.app/x_y")),
            "-no-such-hex-app-x-y"
        );
    }

    #[test]
    fn reads_the_live_conversation_by_pid() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("sessions")).unwrap();
        std::fs::write(
            root.path().join("sessions/42.json"),
            r#"{"pid":42,"sessionId":"abc","cwd":"/x"}"#,
        )
        .unwrap();
        std::fs::write(
            root.path().join("sessions/43.json"),
            r#"{"pid":7,"sessionId":"stale"}"#,
        )
        .unwrap();
        assert_eq!(
            live_conversation_in(root.path(), 42).as_deref(),
            Some("abc")
        );
        assert_eq!(live_conversation_in(root.path(), 43), None);
        assert_eq!(live_conversation_in(root.path(), 44), None);
    }

    #[test]
    fn reads_the_live_folder_by_pid() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("sessions")).unwrap();
        std::fs::write(
            root.path().join("sessions/42.json"),
            r#"{"pid":42,"sessionId":"abc","cwd":"/work/tree"}"#,
        )
        .unwrap();
        std::fs::write(
            root.path().join("sessions/43.json"),
            r#"{"pid":43,"sessionId":"abc"}"#,
        )
        .unwrap();
        std::fs::write(
            root.path().join("sessions/44.json"),
            r#"{"pid":7,"sessionId":"stale","cwd":"/old"}"#,
        )
        .unwrap();
        assert_eq!(
            live_cwd_in(root.path(), 42),
            Some(PathBuf::from("/work/tree"))
        );
        assert_eq!(live_cwd_in(root.path(), 43), None, "no folder recorded");
        assert_eq!(live_cwd_in(root.path(), 44), None, "someone else's file");
        assert_eq!(live_cwd_in(root.path(), 45), None);
    }

    #[test]
    fn transcripts_live_under_the_project_key() {
        let root = Path::new("/home/me/.claude");
        assert_eq!(
            transcript_in(root, Path::new("/no/such/app"), "c0"),
            Path::new("/home/me/.claude/projects/-no-such-app/c0.jsonl")
        );
    }

    #[test]
    fn instructions_join_the_one_system_prompt_flag() {
        let mut team = vec![
            "--x".to_owned(),
            "--append-system-prompt".into(),
            "Brief".into(),
        ];
        Claude.add_instructions(&mut team, "AGENTS");
        assert_eq!(team, ["--x", "--append-system-prompt", "Brief\n\nAGENTS"]);
        let mut plain = vec!["--model".to_owned(), "opus".into()];
        Claude.add_instructions(&mut plain, "AGENTS");
        assert_eq!(
            plain,
            ["--model", "opus", "--append-system-prompt", "AGENTS"]
        );
    }

    #[test]
    fn trust_covers_folders_below() {
        let state = serde_json::json!({"projects": {"/work": {"hasTrustDialogAccepted": true}, "/other": {}}});
        assert!(trusted_in(&state, Path::new("/work/app/src")));
        assert!(!trusted_in(&state, Path::new("/other/app")));
        assert!(!trusted_in(&state, Path::new("/elsewhere")));
    }
}
