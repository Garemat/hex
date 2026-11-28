//! Claude Code: OSC 7501 status (and hooks), conversations it lets hex
//! name up front (`--session-id`) and resume (`--resume`), trust in
//! `~/.claude.json`, and hex's own model list (Claude Code has none to
//! read; the aliases always mean the latest).

use super::{Agents, Catalog, Headless, Mcp, Opt, Role, Tool, agent_name, model, tokens};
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
        let config = json!({"mcpServers": {"hex": {
            "type": "stdio",
            "command": mcp.hexd,
            "args": mcp.args(),
            "env": {"HEX_SOCKET": mcp.socket, "HEX_SESSION_ID": mcp.session.to_string()},
        }}});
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
        // Read-only roles can't edit; a verifier keeps Bash (to run tests),
        // which asks first, in the pane being watched.
        if checker || role == (Role::Lead { read_only: true }) {
            args.extend([
                "--disallowedTools".to_owned(),
                "Edit,Write,NotebookEdit".to_owned(),
            ]);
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
