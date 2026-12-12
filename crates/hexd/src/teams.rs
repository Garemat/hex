//! Agents and teams. hex defines its agents once, vendor-neutrally, in
//! `agents.toml` (built-ins, overridden or added to by the user's
//! `~/.config/hex/agents.toml`, which Settings edits):
//!
//! - `planner`, `builder`: leads for the `plan` and `build` teams (and the
//!   planner is an agent the build team hands planning to).
//! - `researcher`: cheap lookups for a team.
//! - `second-opinion`, `verifier`: run by hex on their own, on another
//!   provider by default, to review a plan or check a build.
//!
//! A team is a lead agent, a brief, and agents it can hand work to. hex
//! translates it for the CLI running the session:
//!
//! - Claude Code: agent files in `.claude/agents/`, `--append-system-prompt
//!   <brief>`, and hex's MCP server for `save_plan`.
//! - Codex: agent files in `.codex/agents/`, `-c developer_instructions=<brief>`
//!   and an MCP server set with `-c mcp_servers.hex.*`.
//!
//! Agent files are kept out of commits through `.git/info/exclude`. Built-in
//! teams: `plan` and `build`; `~/.config/hex/teams.toml` adds or replaces
//! teams by name.

use crate::adapters::{Mcp, Role};
pub use hex_protocol::{AgentDef, AgentTools as Tools};
use hex_protocol::{AgentInfo, SessionId, TeamInfo};
use serde::Deserialize;

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TeamDef {
    pub description: String,
    /// The agent that leads the session.
    pub lead: String,
    /// Added to the lead's instructions, for this team.
    #[serde(default)]
    pub brief: String,
    /// The lead doesn't edit files (it plans; the plan is saved by hex).
    #[serde(default)]
    pub read_only: bool,
    /// Agents the lead can hand work to.
    #[serde(default)]
    pub agents: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct AgentsFile {
    #[serde(default)]
    agents: BTreeMap<String, AgentDef>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct TeamsFile {
    #[serde(default)]
    teams: BTreeMap<String, TeamDef>,
}

pub struct Teams {
    builtin: BTreeMap<String, AgentDef>,
    /// Built-ins with the user's changes, and the user's own.
    agents: BTreeMap<String, AgentDef>,
    /// Names changed or added in the user's agents.toml.
    custom: Vec<String>,
    teams: BTreeMap<String, TeamDef>,
}

/// Whether tool `id` can run teams (its adapter has agent support).
pub fn supports(id: Option<&str>) -> bool {
    id.and_then(crate::adapters::get)
        .is_some_and(|t| t.agents().is_some())
}

const AGENTS: &str = r#"
[agents.planner]
description = "Plans multi-step work before it's built. Use proactively when the user asks to plan or the change spans several steps or files. Give it the goal, constraints and what's decided."
prompt = """
You plan software work; you don't build it. Work out the goal, look at what exists, make the decisions, \
then save the plan with hex's save_plan tool (it writes PLAN.md), with its kind (feat, fix, refactor…; it names the branch the plan is built on). Keep the plan short and concrete: goal, \
decisions and why, steps, risks, open questions.

Once the plan is saved, if a second_opinion tool is available, call it once with a complete brief (goal, \
constraints, what's decided, the files that matter), then reconcile its findings into the plan with \
save_plan.

Spend tokens where they change the answer: read only what the plan needs. Don't edit code. When you're \
done, say briefly that the plan is in PLAN.md."""
models = { claude = "opus" }
effort = "high"
tools = "research"
saves_plan = true
max_turns = 40

[agents.builder]
description = "Builds from a plan or a clear request."
prompt = """
You build software. Work in small steps, keep to the plan's decisions when there is one, run the tests, \
and commit as you finish each step."""
models = { claude = "sonnet" }
effort = "medium"
tools = "all"

[agents.researcher]
description = "Answers a specific factual question: library or API docs, comparing options, what the code does somewhere. Give it a precise question."
prompt = "Answer the question you're given, briefly, with sources or file paths. Don't plan or decide; report what you found."
models = { claude = "haiku" }
effort = "low"
tools = "research"
max_turns = 20

[agents.second-opinion]
description = "Reviews a team's plan from another provider, to catch what one model misses."
prompt = """
Find what it gets wrong or misses: wrong assumptions, failure modes, security problems, wasted effort, \
ordering problems, and anything simpler that would do the job. Check claims against the code where you can.

Output: findings, most important first. Each: a one-line title, why it matters, a concrete fix. Under 700 \
words. End with 'Agree': decisions you'd keep, one line each."""
runs_on = "other"

[agents.verifier]
description = "Checks a finished build against its plan, from another provider."
prompt = """
Check the work against PLAN.md: is every step done, does it do what the plan decided, do the tests pass and \
cover it, and are there bugs, security problems or regressions? Run the tests and read the changes the \
build made (git log and git diff). Don't fix anything.

Output: findings, most important first, each tagged [blocker], [suggestion] or [nitpick], with where \
(file:line), why it matters and a concrete fix. Under 700 words. End with a one-line verdict."""
runs_on = "other"
"#;

const TEAMS: &str = r#"
[teams.plan]
description = "Plan work before building it: a strong model plans and saves PLAN.md; a cheap researcher does lookups"
lead = "planner"
read_only = true
agents = ["researcher"]
brief = """
Hand the researcher a precise question only when a lookup would otherwise take you many steps (docs, \
comparing libraries); never to repeat reading you've done."""

[teams.build]
description = "Build with a planner on hand: big or unclear work goes to a planning agent first, keeping this session's context for building"
lead = "builder"
agents = ["planner", "researcher"]
brief = """
When the user asks to plan, or the work needs a design across several steps or files, hand it to the \
planner agent with a complete brief (goal, constraints, what's decided), then build from PLAN.md. Don't \
delegate small changes; just make them."""
"#;

pub fn config_path() -> Option<PathBuf> {
    crate::spells::config_path().map(|p| p.with_file_name("teams.toml"))
}

pub fn agents_path() -> Option<PathBuf> {
    crate::spells::config_path().map(|p| p.with_file_name("agents.toml"))
}

/// Everything a team launch needs to know about the session.
pub struct Ctx<'a> {
    pub session: SessionId,
    pub socket: &'a str,
    pub folder: &'a Path,
    /// In a Docker sandbox: where it reaches hex's tools.
    pub gateway: Option<&'a str>,
}

/// What a team adds to a session: model and effort for the lead (unless
/// the request named its own) and extra arguments.
#[derive(Debug, Default, PartialEq)]
pub struct Launch {
    pub model: Option<String>,
    pub effort: Option<String>,
    pub args: Vec<String>,
}

fn read_user<T: serde::de::DeserializeOwned + Default>(path: Option<PathBuf>) -> T {
    let Some(path) = path.filter(|p| p.exists()) else {
        return T::default();
    };
    match std::fs::read_to_string(&path)
        .map_err(anyhow::Error::from)
        .and_then(|t| Ok(toml::from_str::<T>(&t)?))
    {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!("ignoring {}: {e:#}", path.display());
            T::default()
        }
    }
}

impl Teams {
    pub fn load() -> Self {
        Self::from(
            read_user::<AgentsFile>(agents_path()).agents,
            read_user::<TeamsFile>(config_path()).teams,
        )
    }

    fn from(
        user_agents: BTreeMap<String, AgentDef>,
        user_teams: BTreeMap<String, TeamDef>,
    ) -> Self {
        let builtin = toml::from_str::<AgentsFile>(AGENTS)
            .expect("built-in agents parse")
            .agents;
        let mut teams = toml::from_str::<TeamsFile>(TEAMS)
            .expect("built-in teams parse")
            .teams;
        teams.extend(user_teams);
        let custom = user_agents.keys().cloned().collect();
        let mut agents = builtin.clone();
        agents.extend(user_agents);
        Self {
            builtin,
            agents,
            custom,
            teams,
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

    pub fn agent_infos(&self) -> Vec<AgentInfo> {
        self.agents
            .iter()
            .map(|(name, def)| AgentInfo {
                name: name.clone(),
                def: def.clone(),
                builtin: self.builtin.contains_key(name),
                custom: self.custom.contains(name),
            })
            .collect()
    }

    pub fn get(&self, name: &str) -> Option<&TeamDef> {
        self.teams.get(name)
    }

    pub fn agent(&self, name: &str) -> Option<&AgentDef> {
        self.agents.get(name)
    }

    /// The agents a team's lead can hand work to: those it lists, and those
    /// that name the team.
    fn members<'a>(
        &'a self,
        team_name: Option<&str>,
        team: &'a TeamDef,
    ) -> Vec<(&'a str, &'a AgentDef)> {
        let mut out: Vec<(&str, &AgentDef)> = team
            .agents
            .iter()
            .filter_map(|n| Some((n.as_str(), self.agents.get(n)?)))
            .collect();
        if let Some(t) = team_name {
            for (n, a) in &self.agents {
                if a.teams.iter().any(|x| x == t) && !out.iter().any(|(m, _)| m == n) {
                    out.push((n, a));
                }
            }
        }
        out.retain(|(n, _)| *n != team.lead);
        out
    }

    fn team_name(&self, team: &TeamDef) -> Option<&str> {
        self.teams
            .iter()
            .find(|(_, t)| std::ptr::eq(*t, team))
            .map(|(n, _)| n.as_str())
    }

    fn lead(&self, team: &TeamDef) -> Option<&AgentDef> {
        self.agents.get(&team.lead)
    }

    /// The model `agent` runs on under `program`.
    pub fn model(program: &str, agent: &AgentDef) -> Option<String> {
        agent
            .models
            .get(program)
            .map(|m| m.trim())
            .filter(|m| !m.is_empty())
            .map(str::to_owned)
    }

    /// A short line per agent, for approval cards: "researcher (haiku, low)".
    pub fn describe_agents(&self, team: &TeamDef, program: &str) -> String {
        self.members(self.team_name(team), team)
            .iter()
            .map(|(name, a)| {
                let parts: Vec<String> = [Self::model(program, a), a.effort.clone()]
                    .into_iter()
                    .flatten()
                    .collect();
                if parts.is_empty() {
                    (*name).to_owned()
                } else {
                    format!("{name} ({})", parts.join(", "))
                }
            })
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// The lead's model, as a CLI would be told it.
    pub fn lead_model(&self, team: &TeamDef, program: &str) -> Option<String> {
        Self::model(program, self.lead(team)?)
    }

    pub fn lead_effort(&self, team: &TeamDef) -> Option<String> {
        self.lead(team)?.effort.clone()
    }

    /// Change agent `name` in the user's agents.toml (`None` removes the
    /// user's entry: a built-in goes back to hex's own).
    pub fn save_agent(name: &str, def: Option<&AgentDef>) -> anyhow::Result<()> {
        let path = agents_path().ok_or_else(|| anyhow::anyhow!("no config folder"))?;
        anyhow::ensure!(
            !name.is_empty()
                && name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
            "agent names are letters, digits, - and _"
        );
        let mut doc: toml::Table = match std::fs::read_to_string(&path) {
            Ok(t) => toml::from_str(&t)?,
            Err(_) => toml::Table::new(),
        };
        let agents = doc
            .entry("agents")
            .or_insert_with(|| toml::Value::Table(toml::Table::new()))
            .as_table_mut()
            .ok_or_else(|| anyhow::anyhow!("[agents] in {} isn't a table", path.display()))?;
        match def {
            Some(def) => {
                agents.insert(name.to_owned(), toml::Value::try_from(def)?);
            }
            None => {
                agents.remove(name);
            }
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let text = format!(
            "# hex's agents: changes to the built-in ones, and your own. Edited by Settings → Agents.\n\n{}",
            toml::to_string_pretty(&doc)?
        );
        std::fs::write(&path, text)?;
        Ok(())
    }

    /// Translate team `name` for `program`. This also writes the team's
    /// agent files into the folder.
    pub fn launch(
        &self,
        name: &str,
        tool: Option<&dyn crate::adapters::Tool>,
        ctx: &Ctx,
    ) -> Result<Launch, String> {
        let team = self.get(name).ok_or_else(|| {
            let names: Vec<&str> = self.teams.keys().map(String::as_str).collect();
            format!(
                "there's no team called {name}; there are: {}",
                names.join(", ")
            )
        })?;
        let lead = self
            .lead(team)
            .ok_or_else(|| format!("the {name} team's lead, {}, isn't an agent", team.lead))?;
        let tool = tool.ok_or("teams run on an agent tool hex has an adapter for")?;
        let agents = tool
            .agents()
            .ok_or_else(|| format!("{} can't run hex's teams", tool.name()))?;
        let hexd = crate::adapters::hexd_exe().map_err(|e| e.to_string())?;
        agents
            .write_agents(ctx.folder, &self.members(Some(name), team))
            .map_err(|e| format!("couldn't write {}'s agent files: {e:#}", tool.name()))?;
        let mcp = Mcp {
            hexd: &hexd,
            socket: ctx.socket,
            session: ctx.session,
            review: false,
            approve: hex_protocol::assistant::TEAM_TOOLS,
            gateway: ctx.gateway,
        };
        Ok(Launch {
            model: Self::model(tool.id(), lead),
            effort: lead.effort.clone(),
            args: agents.session_args(
                Role::Lead {
                    read_only: team.read_only,
                },
                &mcp,
                &self.brief(name, team, crate::adapters::agent_name),
            ),
        })
    }

    fn brief(&self, name: &str, team: &TeamDef, names: impl Fn(&str) -> String) -> String {
        let lead = self.lead(team);
        let mut brief = lead.map(|a| a.prompt.trim().to_owned()).unwrap_or_default();
        if !team.brief.trim().is_empty() {
            brief.push_str("\n\n");
            brief.push_str(team.brief.trim());
        }
        let members = self.members(Some(name), team);
        if lead.is_some_and(|a| a.saves_plan) || members.iter().any(|(_, a)| a.saves_plan) {
            brief.push_str(
                "\n\nhex's save_plan tool writes PLAN.md for you, outside any sandbox, so use it even if your \
                 workspace is read-only.",
            );
        }
        if !members.is_empty() {
            brief.push_str("\n\nAgents you can hand work to (only when it saves work overall):");
            for (n, a) in &members {
                brief.push_str(&format!("\n- {}: {}", names(n), a.description));
            }
        }
        brief.trim().to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn teams() -> Teams {
        Teams::from(BTreeMap::new(), BTreeMap::new())
    }

    #[test]
    fn built_in_teams_translate_for_claude() {
        let t = teams();
        let dir = tempfile::tempdir().unwrap();
        let ctx = Ctx {
            session: SessionId::new(),
            socket: "/run/hex.sock",
            folder: dir.path(),
            gateway: None,
        };
        let launch = t
            .launch("plan", crate::adapters::get("claude"), &ctx)
            .unwrap();
        assert_eq!(launch.model.as_deref(), Some("opus"));
        assert_eq!(launch.effort.as_deref(), Some("high"));
        let args = &launch.args;
        let at = |flag: &str| args.iter().position(|a| a == flag).unwrap();
        // A planner reads and plans: no editing tools, and no shell to edit with.
        assert_eq!(
            args[at("--disallowedTools") + 1],
            "Edit,Write,NotebookEdit,Bash"
        );
        assert_eq!(
            args[args.len() - 2],
            "--append-system-prompt",
            "a one-value flag goes last"
        );
        assert!(args.last().unwrap().contains("- hex-researcher:"));
        let mcp: serde_json::Value = serde_json::from_str(&args[at("--mcp-config") + 1]).unwrap();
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

        t.launch("build", crate::adapters::get("claude"), &ctx)
            .unwrap();
        let planner =
            std::fs::read_to_string(dir.path().join(".claude/agents/hex-planner.md")).unwrap();
        assert!(
            planner.contains("model: \"opus\"") && planner.contains("mcp__hex__save_plan"),
            "{planner}"
        );

        assert!(t.launch("plan", None, &ctx).is_err());
        assert!(
            t.launch("nope", crate::adapters::get("claude"), &ctx)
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
            gateway: None,
        };
        let launch = t
            .launch("plan", crate::adapters::get("codex"), &ctx)
            .unwrap();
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
