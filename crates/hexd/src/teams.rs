//! Teams: a session started with a lead model, a brief, and a few agents it
//! can hand work to, each on its own model. hex defines teams once,
//! vendor-neutrally, and translates them for the agent CLI running the
//! session:
//!
//! - Claude Code: `--agents <json>` (subagents with their own model,
//!   effort and tools), `--append-system-prompt <brief>`, and hex's MCP
//!   server for `save_plan`.
//! - Codex: agent files in `.codex/agents/` (kept out of commits through
//!   `.git/info/exclude`), `-c developer_instructions=<brief>` and an MCP
//!   server set with `-c mcp_servers.hex.*`.
//!
//! Models are named by role (planner, builder, quick), and each CLI maps
//! roles to its own model names in `teams.toml`, so swapping vendors or
//! models never means editing teams. Built-in teams: `plan` and `build`.
//! `~/.config/hex/teams.toml` adds teams or replaces them by name.

use hex_protocol::{SessionId, TeamInfo};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Member {
    /// A role from `[models.<cli>]`; unmapped roles use the CLI's default.
    pub role: Option<String>,
    pub effort: Option<String>,
}

/// What an agent may do. Portable names, mapped per CLI.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Tools {
    /// Read and search the code.
    #[default]
    Read,
    /// Also search and fetch the web.
    Research,
    /// Whatever the lead has.
    All,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgentDef {
    /// When the lead should use it (the CLIs delegate by this).
    pub description: String,
    /// Its instructions.
    pub prompt: String,
    pub role: Option<String>,
    pub effort: Option<String>,
    #[serde(default)]
    pub tools: Tools,
    /// It may save the plan (hex's `save_plan` tool).
    #[serde(default)]
    pub saves_plan: bool,
    /// Turn limit, where the CLI supports one.
    pub max_turns: Option<u32>,
}

impl AgentDef {
    fn member(&self) -> Member {
        Member {
            role: self.role.clone(),
            effort: self.effort.clone(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TeamDef {
    pub description: String,
    #[serde(default)]
    pub lead: Member,
    /// Added to the lead's instructions.
    #[serde(default)]
    pub brief: String,
    /// The lead doesn't edit files (it plans; the plan is saved by hex).
    #[serde(default)]
    pub read_only: bool,
    #[serde(default)]
    pub agents: BTreeMap<String, AgentDef>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct TeamsFile {
    /// Role → model, per CLI (`[models.claude]`, `[models.codex]`).
    #[serde(default)]
    models: BTreeMap<String, BTreeMap<String, String>>,
    #[serde(default)]
    teams: BTreeMap<String, TeamDef>,
}

pub struct Teams {
    models: BTreeMap<String, BTreeMap<String, String>>,
    teams: BTreeMap<String, TeamDef>,
}

/// Agent CLIs that can run teams.
pub fn supports(program: Option<&str>) -> bool {
    matches!(program, Some("claude" | "codex"))
}

const DEFAULTS: &str = r#"
[models.claude]
planner = "opus"
builder = "sonnet"
quick = "haiku"

# Codex uses its configured model unless roles are mapped here, e.g.
# [models.codex]
# planner = "gpt-5.5"

[teams.plan]
description = "Plan work before building it: a strong model plans and saves PLAN.md; a cheap researcher does lookups"
lead = { role = "planner", effort = "high" }
read_only = true
brief = """
You are planning, not building. Work out the goal, look at what exists, make the decisions, then save the \
plan with hex's save_plan tool (it writes PLAN.md). Keep the plan short and concrete: goal, decisions and \
why, steps, risks, open questions.

Once the plan is saved, if a second_opinion tool is available, call it once with a complete brief (goal, \
constraints, what's decided, the files that matter), then reconcile its findings into the plan with \
save_plan.

Spend tokens where they change the answer. Read only what the plan needs. Hand the researcher a precise \
question only when a lookup would otherwise take you many steps (docs, comparing libraries); never to \
repeat reading you've done. Don't edit code."""

[teams.plan.agents.researcher]
description = "Answers a specific factual question: library or API docs, comparing options, what the code does somewhere. Give it a precise question."
prompt = "Answer the question you're given, briefly, with sources or file paths. Don't plan or decide; report what you found."
role = "quick"
effort = "low"
tools = "research"
max_turns = 20

[teams.build]
description = "Build with a planner on hand: big or unclear work goes to a planning agent first, keeping this session's context for building"
lead = { role = "builder", effort = "medium" }
brief = """
When the user asks to plan, or the work needs a design across several steps or files, hand it to the \
planner agent with a complete brief (goal, constraints, what's decided), then build from PLAN.md. Don't \
delegate small changes; just make them."""

[teams.build.agents.planner]
description = "Plans multi-step work before it's built. Use proactively when the user asks to plan or the change spans several steps or files. Give it the goal, constraints and what's decided."
prompt = "You plan software work. Look at what exists, decide, then save the plan with hex's save_plan tool: goal, decisions and why, steps, risks, open questions. If a second_opinion tool is available, call it once with a complete brief, then reconcile its findings into the plan with save_plan. Reply with a short summary and say it's in PLAN.md."
role = "planner"
effort = "high"
tools = "research"
saves_plan = true
max_turns = 40

[teams.build.agents.researcher]
description = "Answers a specific factual question: library or API docs, comparing options, what the code does somewhere. Give it a precise question."
prompt = "Answer the question you're given, briefly, with sources or file paths. Don't plan or decide; report what you found."
role = "quick"
effort = "low"
tools = "research"
max_turns = 20
"#;

pub fn config_path() -> Option<PathBuf> {
    crate::spells::config_path().map(|p| p.with_file_name("teams.toml"))
}

/// Everything a team launch needs to know about the session.
pub struct Ctx<'a> {
    pub session: SessionId,
    pub socket: &'a str,
    pub folder: &'a Path,
}

/// What a team adds to a session: model and effort for the lead (unless
/// the request named its own) and extra arguments.
#[derive(Debug, Default, PartialEq)]
pub struct Launch {
    pub model: Option<String>,
    pub effort: Option<String>,
    pub args: Vec<String>,
}

impl Teams {
    pub fn load() -> Self {
        let mut file: TeamsFile = toml::from_str(DEFAULTS).expect("built-in teams parse");
        if let Some(path) = config_path().filter(|p| p.exists()) {
            match std::fs::read_to_string(&path)
                .map_err(anyhow::Error::from)
                .and_then(|t| Ok(toml::from_str::<TeamsFile>(&t)?))
            {
                Ok(user) => {
                    for (cli, roles) in user.models {
                        file.models.entry(cli).or_default().extend(roles);
                    }
                    file.teams.extend(user.teams);
                }
                Err(e) => tracing::warn!("ignoring {}: {e:#}", path.display()),
            }
        }
        Self {
            models: file.models,
            teams: file.teams,
        }
    }

    pub fn infos(&self) -> Vec<TeamInfo> {
        self.teams
            .iter()
            .map(|(name, t)| TeamInfo {
                name: name.clone(),
                description: t.description.clone(),
            })
            .collect()
    }

    pub fn get(&self, name: &str) -> Option<&TeamDef> {
        self.teams.get(name)
    }

    fn model(&self, program: &str, member: &Member) -> Option<String> {
        let role = member.role.as_deref()?;
        self.models.get(program)?.get(role).cloned()
    }

    /// A short line per agent, for approval cards: "researcher (haiku, low)".
    pub fn describe_agents(&self, team: &TeamDef, program: &str) -> String {
        team.agents
            .iter()
            .map(|(name, a)| {
                let parts: Vec<String> = [self.model(program, &a.member()), a.effort.clone()]
                    .into_iter()
                    .flatten()
                    .collect();
                if parts.is_empty() {
                    name.clone()
                } else {
                    format!("{name} ({})", parts.join(", "))
                }
            })
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// The lead's model, as a CLI would be told it.
    pub fn lead_model(&self, team: &TeamDef, program: &str) -> Option<String> {
        self.model(program, &team.lead)
    }

    /// Translate team `name` for `program`. For Codex this also writes its
    /// agent files into the folder.
    pub fn launch(&self, name: &str, program: Option<&str>, ctx: &Ctx) -> Result<Launch, String> {
        let team = self.get(name).ok_or_else(|| {
            let names: Vec<&str> = self.teams.keys().map(String::as_str).collect();
            format!(
                "there's no team called {name}; there are: {}",
                names.join(", ")
            )
        })?;
        let hexd = crate::claude_code::hexd_exe().map_err(|e| e.to_string())?;
        let mut launch = Launch {
            model: None,
            effort: team.lead.effort.clone(),
            args: Vec::new(),
        };
        match program {
            Some("claude") => {
                launch.model = self.model("claude", &team.lead);
                launch.args = self.claude_args(team, ctx, &hexd)?;
            }
            Some("codex") => {
                launch.model = self.model("codex", &team.lead);
                launch.args = self.codex_args(team, ctx, &hexd)?;
            }
            _ => return Err("teams run on Claude Code or Codex".into()),
        }
        Ok(launch)
    }

    fn brief(team: &TeamDef, names: impl Fn(&str) -> String) -> String {
        let mut brief = team.brief.trim().to_owned();
        brief.push_str(
            "\n\nhex's save_plan tool writes PLAN.md for you, outside any sandbox, so use it even if your \
             workspace is read-only.",
        );
        if !team.agents.is_empty() {
            brief.push_str("\n\nAgents you can hand work to (only when it saves work overall):");
            for (name, a) in &team.agents {
                brief.push_str(&format!("\n- {}: {}", names(name), a.description));
            }
        }
        brief
    }

    fn claude_args(&self, team: &TeamDef, ctx: &Ctx, hexd: &Path) -> Result<Vec<String>, String> {
        let name = |n: &str| format!("hex-{n}");
        // Interactive Claude Code ignores `--agents` (2.1.326 honours it only
        // with --print), so agents go in files, as for Codex.
        write_claude_agents(self, team, ctx.folder, name)
            .map_err(|e| format!("couldn't write Claude Code's agent files: {e:#}"))?;
        let mut args = vec![
            "--mcp-config".to_owned(),
            mcp_json(hexd, ctx).to_string(),
            "--allowedTools".to_owned(),
            "mcp__hex".to_owned(),
        ];
        if team.read_only {
            args.extend([
                "--disallowedTools".to_owned(),
                "Edit,Write,NotebookEdit".to_owned(),
            ]);
        }
        // Last, and taking exactly one value, so a trailing prompt argument
        // isn't swallowed by the list-taking flags above.
        args.extend(["--append-system-prompt".to_owned(), Self::brief(team, name)]);
        Ok(args)
    }

    fn codex_args(&self, team: &TeamDef, ctx: &Ctx, hexd: &Path) -> Result<Vec<String>, String> {
        let name = |n: &str| format!("hex-{n}");
        write_codex_agents(self, team, ctx.folder, name)
            .map_err(|e| format!("couldn't write Codex's agent files: {e:#}"))?;
        let toml_str = |s: &str| toml::Value::String(s.to_owned()).to_string();
        let mut args = vec![
            "-c".to_owned(),
            format!(
                "developer_instructions={}",
                toml_str(&Self::brief(team, name))
            ),
            "-c".to_owned(),
            format!(
                "mcp_servers.hex.command={}",
                toml_str(&hexd.to_string_lossy())
            ),
            "-c".to_owned(),
            r#"mcp_servers.hex.args=["mcp", "--team"]"#.to_owned(),
            // hex's own tool, scoped to this session's folder: don't ask.
            "-c".to_owned(),
            r#"mcp_servers.hex.tools.save_plan.approval_mode="approve""#.to_owned(),
            "-c".to_owned(),
            r#"mcp_servers.hex.tools.second_opinion.approval_mode="approve""#.to_owned(),
            // A second opinion can take minutes; Codex's default is 60s.
            "-c".to_owned(),
            "mcp_servers.hex.tool_timeout_sec=1200".to_owned(),
            "-c".to_owned(),
            format!(
                "mcp_servers.hex.env={{ HEX_SOCKET = {}, HEX_SESSION_ID = {} }}",
                toml_str(ctx.socket),
                toml_str(&ctx.session.to_string())
            ),
        ];
        if team.read_only {
            args.extend(["-c".to_owned(), r#"sandbox_mode="read-only""#.to_owned()]);
        }
        Ok(args)
    }
}

/// hex's MCP server in team scope, for Claude Code's `--mcp-config`.
fn mcp_json(hexd: &Path, ctx: &Ctx) -> Value {
    json!({"mcpServers": {"hex": {
        "type": "stdio",
        "command": hexd,
        "args": ["mcp", "--team"],
        "env": {"HEX_SOCKET": ctx.socket, "HEX_SESSION_ID": ctx.session.to_string()},
    }}})
}

/// Claude Code agent files: `.claude/agents/hex-*.md` in the folder, kept
/// out of commits.
fn write_claude_agents(
    teams: &Teams,
    team: &TeamDef,
    folder: &Path,
    name: impl Fn(&str) -> String,
) -> anyhow::Result<()> {
    if team.agents.is_empty() {
        return Ok(());
    }
    let dir = folder.join(".claude").join("agents");
    std::fs::create_dir_all(&dir)?;
    // JSON strings are valid YAML scalars, which keeps the front matter safe.
    let q = |s: &str| Value::String(s.to_owned()).to_string();
    for (n, a) in &team.agents {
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
        if let Some(model) = teams.model("claude", &a.member()) {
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

/// Codex reads custom agents only from files: write `.codex/agents/hex-*.toml`
/// in the folder and keep them out of commits.
fn write_codex_agents(
    teams: &Teams,
    team: &TeamDef,
    folder: &Path,
    name: impl Fn(&str) -> String,
) -> anyhow::Result<()> {
    if team.agents.is_empty() {
        return Ok(());
    }
    let dir = folder.join(".codex").join("agents");
    std::fs::create_dir_all(&dir)?;
    for (n, a) in &team.agents {
        let mut file = toml::map::Map::new();
        file.insert("name".into(), name(n).into());
        file.insert("description".into(), a.description.clone().into());
        let mut instructions = a.prompt.clone();
        if a.saves_plan {
            instructions.push_str("\nSave the plan with hex's save_plan tool.");
        }
        file.insert("developer_instructions".into(), instructions.into());
        if let Some(model) = teams.model("codex", &a.member()) {
            file.insert("model".into(), model.into());
        }
        if let Some(effort) = &a.effort {
            file.insert("model_reasoning_effort".into(), effort.clone().into());
        }
        let text = format!(
            "# Written by hex for the session's team; not committed (see .git/info/exclude).\n{}",
            toml::to_string(&toml::Value::Table(file))?
        );
        std::fs::write(dir.join(format!("{}.toml", name(n))), text)?;
    }
    crate::repo::exclude(folder, ".codex/agents/hex-*.toml")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn teams() -> Teams {
        let file: TeamsFile = toml::from_str(DEFAULTS).unwrap();
        Teams {
            models: file.models,
            teams: file.teams,
        }
    }

    #[test]
    fn built_in_teams_translate_for_claude() {
        let t = teams();
        let dir = tempfile::tempdir().unwrap();
        let ctx = Ctx {
            session: SessionId::new(),
            socket: "/run/hex.sock",
            folder: dir.path(),
        };
        let launch = t.launch("plan", Some("claude"), &ctx).unwrap();
        assert_eq!(launch.model.as_deref(), Some("opus"));
        assert_eq!(launch.effort.as_deref(), Some("high"));
        let args = &launch.args;
        let at = |flag: &str| args.iter().position(|a| a == flag).unwrap();
        assert_eq!(args[at("--disallowedTools") + 1], "Edit,Write,NotebookEdit");
        assert_eq!(
            args[args.len() - 2],
            "--append-system-prompt",
            "a one-value flag goes last"
        );
        assert!(args.last().unwrap().contains("- hex-researcher:"));
        let mcp: Value = serde_json::from_str(&args[at("--mcp-config") + 1]).unwrap();
        assert_eq!(mcp["mcpServers"]["hex"]["args"][1], "--team");
        assert_eq!(
            mcp["mcpServers"]["hex"]["env"]["HEX_SESSION_ID"],
            ctx.session.to_string()
        );
        let agent =
            std::fs::read_to_string(dir.path().join(".claude/agents/hex-researcher.md")).unwrap();
        assert!(
            agent.starts_with("---\nname: \"hex-researcher\"\n"),
            "{agent}"
        );
        assert!(
            agent.contains("model: \"haiku\"")
                && agent.contains("effort: \"low\"")
                && agent.contains("maxTurns: 20")
        );
        assert!(agent.contains("tools: \"Read, Grep, Glob, WebSearch, WebFetch\""));

        t.launch("build", Some("claude"), &ctx).unwrap();
        let planner =
            std::fs::read_to_string(dir.path().join(".claude/agents/hex-planner.md")).unwrap();
        assert!(
            planner.contains("model: \"opus\"") && planner.contains("mcp__hex__save_plan"),
            "{planner}"
        );

        assert!(t.launch("plan", Some("bash"), &ctx).is_err());
        assert!(
            t.launch("nope", Some("claude"), &ctx)
                .unwrap_err()
                .contains("plan")
        );
    }

    #[test]
    fn codex_gets_agent_files_kept_out_of_commits() {
        let t = teams();
        let dir = tempfile::tempdir().unwrap();
        crate::repo::init(dir.path()).unwrap();
        let ctx = Ctx {
            session: SessionId::new(),
            socket: "/run/hex.sock",
            folder: dir.path(),
        };
        let launch = t.launch("plan", Some("codex"), &ctx).unwrap();
        assert_eq!(
            launch.model, None,
            "Codex keeps its own model unless mapped"
        );
        let file =
            std::fs::read_to_string(dir.path().join(".codex/agents/hex-researcher.toml")).unwrap();
        let v: toml::Value = toml::from_str(&file).unwrap();
        assert_eq!(v["name"].as_str(), Some("hex-researcher"));
        assert_eq!(v["model_reasoning_effort"].as_str(), Some("low"));
        let exclude = std::fs::read_to_string(dir.path().join(".git/info/exclude")).unwrap();
        assert!(exclude.contains(".codex/agents/hex-*.toml"));
        // Every -c value parses as TOML.
        for pair in launch.args.iter().skip(1).step_by(2) {
            let (_, value) = pair.split_once('=').unwrap();
            toml::from_str::<toml::Value>(&format!("v = {value}"))
                .unwrap_or_else(|e| panic!("{pair}: {e}"));
        }
        assert!(
            launch.args.iter().any(|a| a.contains("hex-researcher:")),
            "brief names Codex's agents"
        );
    }
}
