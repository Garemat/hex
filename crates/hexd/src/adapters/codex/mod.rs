//! Codex: followed by the activity heuristic; its conversations found in
//! its rollouts and resumed with `codex resume <id>` (see `rollout.rs`);
//! trust in `~/.codex/config.toml`; and the model list Codex fetched for
//! your account (`models_cache.json`).

mod assistant;
mod limits;
mod rollout;

use super::{
    Agents, Catalog, Conversations, Headless, Hit, Mcp, Message, Opt, Role, Tool, Tracker,
    agent_name, tokens,
};
use crate::spells::{Launch, Resume};
use crate::teams::{AgentDef, Teams};
use hex_protocol::ModelInfo;
use serde_json::Value;
use std::path::{Path, PathBuf};

pub struct Codex;

impl Tool for Codex {
    fn id(&self) -> &'static str {
        "codex"
    }
    /// As `developer_instructions`: added to a team's brief if the args
    /// already set it, else after any the user configured (`-c` replaces
    /// the configured value).
    fn takes_instructions(&self) -> bool {
        true
    }
    fn add_instructions(&self, args: &mut Vec<String>, text: &str) {
        add_developer_instructions(args, text);
    }
    /// A provider of its own, given inline: `model_provider` plus its
    /// `model_providers.hex-endpoint` table. The key travels in an
    /// environment variable the table names, never on the command line.
    fn endpoint(&self, ep: &super::Endpoint<'_>) -> super::Wiring {
        let q = |s: &str| toml::Value::String(s.to_owned()).to_string();
        let mut table = format!(
            "name = {}, base_url = {}, wire_api = {}",
            q("hex endpoint"),
            q(ep.url),
            q(ep.wire_api.unwrap_or("responses"))
        );
        let mut w = super::Wiring {
            clear: vec!["OPENAI_API_KEY", "CODEX_API_KEY"],
            ..Default::default()
        };
        if let Some(key) = ep.key {
            table.push_str(&format!(", env_key = {}", q(ENDPOINT_KEY)));
            w.env.push((ENDPOINT_KEY.into(), key.into()));
        }
        w.args = vec![
            "-c".into(),
            format!("model_providers.hex-endpoint={{ {table} }}"),
            "-c".into(),
            "model_provider=\"hex-endpoint\"".into(),
        ];
        w
    }
    fn vendor(&self) -> &'static str {
        "OpenAI"
    }
    fn name(&self) -> &'static str {
        "Codex"
    }
    fn program(&self) -> &'static str {
        "codex"
    }

    fn option(&self, option: Opt) -> Option<&'static [&'static str]> {
        Some(match option {
            Opt::Model => &["-m", "{model}"],
            Opt::Effort => &["-c", "model_reasoning_effort=\"{effort}\""],
            Opt::Prompt => &["{prompt}"],
        })
    }

    fn resume(&self) -> Resume {
        Resume::Native
    }

    /// Codex picks its ids, so a new session gets nothing; resuming is
    /// the `resume` subcommand.
    fn conversation_args(&self, launch: Launch, own: &[String]) -> Vec<String> {
        match launch {
            Launch::Resume { id } if !own.iter().any(|a| a == "resume" || a == "fork") => {
                vec!["resume".into(), id.into()]
            }
            _ => Vec::new(),
        }
    }

    fn conversation_args_first(&self) -> bool {
        true
    }

    /// Rollouts only: sign-in and settings stay inside, under sbx.
    fn guest_folders(&self, _cwd: &Path) -> Vec<PathBuf> {
        vec![".codex/sessions".into(), ".codex/archived_sessions".into()]
    }

    fn sandbox_kit(&self) -> &'static str {
        "codex"
    }

    fn guest_instructions(&self) -> Option<&'static str> {
        Some(".codex/AGENTS.md")
    }

    fn guest_trust(&self) -> Option<&'static str> {
        Some(".codex/config.toml")
    }

    fn trust_in(&self, file: &Path, folder: &Path) -> anyhow::Result<bool> {
        trust_codex(file, folder)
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

    fn reads_agents_md(&self) -> bool {
        true
    }

    fn trust(&self, folder: &Path) -> anyhow::Result<bool> {
        match codex_file() {
            Some(file) => trust_codex(&file, folder),
            None => Ok(false),
        }
    }

    fn agents(&self) -> Option<&dyn Agents> {
        Some(self)
    }

    fn headless(&self) -> Option<&dyn Headless> {
        Some(self)
    }

    fn catalog(&self) -> Catalog {
        let cache = codex_home()
            .and_then(|d| std::fs::read_to_string(d.join("models_cache.json")).ok())
            .and_then(|t| serde_json::from_str::<Value>(&t).ok());
        let (models, source) = match &cache {
            Some(v) => (
                codex_models(v),
                "Codex's own list for your account".to_owned(),
            ),
            None => (
                Vec::new(),
                "Codex hasn't fetched its model list yet: run Codex once".to_owned(),
            ),
        };
        let mut efforts: Vec<String> = Vec::new();
        for m in &models {
            for e in &m.efforts {
                if !efforts.contains(e) {
                    efforts.push(e.clone());
                }
            }
        }
        Catalog {
            models,
            efforts,
            source,
        }
    }
}

fn codex_home() -> Option<std::path::PathBuf> {
    std::env::var_os("CODEX_HOME")
        .map(Into::into)
        .or_else(|| dirs::home_dir().map(|h| h.join(".codex")))
}

fn codex_file() -> Option<PathBuf> {
    match std::env::var_os("CODEX_HOME") {
        Some(dir) if !dir.is_empty() => Some(PathBuf::from(dir).join("config.toml")),
        _ => dirs::home_dir().map(|h| h.join(".codex").join("config.toml")),
    }
}

/// Add `[projects."<folder>"] trust_level = "trusted"`, appended so the
/// rest of the file is left exactly as it was.
fn trust_codex(file: &Path, folder: &Path) -> anyhow::Result<bool> {
    // One read-modify-write at a time, or two folders trusted together
    // lose one.
    static WRITING: parking_lot::Mutex<()> = parking_lot::Mutex::new(());
    let _one = WRITING.lock();
    let text = std::fs::read_to_string(file).unwrap_or_default();
    let key = toml::Value::String(folder.to_string_lossy().into_owned()).to_string();
    let header = format!("[projects.{key}]");
    if text.contains(&header) {
        return Ok(true);
    }
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let sep = if text.is_empty() || text.ends_with("\n\n") {
        ""
    } else if text.ends_with('\n') {
        "\n"
    } else {
        "\n\n"
    };
    let added = format!(
        "{text}{sep}# Added by hex for a folder it created.\n{header}\ntrust_level = \"trusted\"\n"
    );
    // Make sure the result still parses before writing it.
    toml::from_str::<toml::Value>(&added)?;
    // Swap the whole file in: Codex (or another hexd) reading it never
    // sees half of it.
    let tmp = file.with_extension(format!("toml.hex-{}", std::process::id()));
    std::fs::write(&tmp, added)?;
    std::fs::rename(&tmp, file)?;
    Ok(true)
}

/// The models Codex lists (hidden ones left out), in its order.
fn codex_models(cache: &Value) -> Vec<ModelInfo> {
    let mut list: Vec<(i64, ModelInfo)> = cache["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| m["visibility"].as_str().unwrap_or("list") == "list")
        .filter_map(|m| {
            let id = m["slug"].as_str()?.to_owned();
            Some((
                m["priority"].as_i64().unwrap_or(i64::MAX),
                ModelInfo {
                    name: m["display_name"].as_str().unwrap_or(&id).to_owned(),
                    description: m["description"].as_str().map(str::to_owned),
                    efforts: m["supported_reasoning_levels"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|e| e["effort"].as_str().map(str::to_owned))
                        .collect(),
                    id,
                },
            ))
        })
        .collect();
    list.sort_by_key(|(p, _)| *p);
    list.into_iter().map(|(_, m)| m).collect()
}

impl Agents for Codex {
    fn write_agents(&self, folder: &Path, agents: &[(&str, &AgentDef)]) -> anyhow::Result<()> {
        write_agents(agents, folder)
    }

    fn session_args(&self, role: Role, mcp: &Mcp, instructions: &str) -> Vec<String> {
        let s = |v: &str| toml::Value::String(v.to_owned()).to_string();
        let c = |v: String| ["-c".to_owned(), v];
        let mut args: Vec<String> = Vec::new();
        match role {
            // The brief as developer instructions, after any the user set
            // (`-c` replaces the configured value).
            Role::Lead { .. } => {
                let brief = match configured_instructions() {
                    Some(own) => format!("{own}\n\n{instructions}"),
                    None => instructions.to_owned(),
                };
                args.extend(c(format!("developer_instructions={}", s(&brief))));
            }
            // Checkers read and run read-only commands, never asking (no
            // one to answer); the hand-back note is in their prompt.
            Role::Reviewer | Role::Verifier => {
                args.extend(["-s", "read-only", "-a", "never"].map(str::to_owned));
            }
        }
        match mcp.gateway {
            Some(url) => {
                args.extend(c(format!("mcp_servers.hex.url={}", s(url))));
                args.extend(c(format!(
                    "mcp_servers.hex.http_headers={{ Authorization = {} }}",
                    s(crate::adapters::GATEWAY_AUTH)
                )));
            }
            None => {
                args.extend(c(format!(
                    "mcp_servers.hex.command={}",
                    s(&mcp.hexd.to_string_lossy())
                )));
                let [a, b] = mcp.args();
                args.extend(c(format!("mcp_servers.hex.args=[{}, {}]", s(a), s(b))));
            }
        }
        // hex's own tools, scoped to this session server-side: don't ask.
        for tool in mcp.approve {
            args.extend(c(format!(
                "mcp_servers.hex.tools.{tool}.approval_mode=\"approve\""
            )));
        }
        if matches!(role, Role::Lead { .. }) {
            // A second opinion can take minutes; Codex's default is 60s.
            args.extend(c("mcp_servers.hex.tool_timeout_sec=1200".to_owned()));
        }
        if mcp.gateway.is_none() {
            args.extend(c(format!(
                "mcp_servers.hex.env={{ HEX_SOCKET = {}, HEX_SESSION_ID = {} }}",
                s(mcp.socket),
                s(&mcp.session.to_string())
            )));
        }
        if role == (Role::Lead { read_only: true }) {
            args.extend(c(r#"sandbox_mode="read-only""#.to_owned()));
        }
        args
    }
}

const DEV_KEY: &str = "developer_instructions=";

/// Add `text` to the `-c developer_instructions=…` in `args`, or add one.
fn add_developer_instructions(args: &mut Vec<String>, text: &str) {
    let s = |v: &str| toml::Value::String(v.to_owned()).to_string();
    let found = args
        .iter()
        .position(|a| a.starts_with(DEV_KEY))
        .filter(|i| *i > 0 && args[i - 1] == "-c");
    if let Some(i) = found {
        let old = toml::from_str::<toml::Value>(&format!("v = {}", &args[i][DEV_KEY.len()..]))
            .ok()
            .and_then(|v| v.get("v").and_then(|v| v.as_str()).map(str::to_owned))
            .unwrap_or_default();
        args[i] = format!("{DEV_KEY}{}", s(&format!("{old}\n\n{text}")));
        return;
    }
    let all = match configured_instructions() {
        Some(own) => format!("{own}\n\n{text}"),
        None => text.to_owned(),
    };
    args.extend(["-c".to_owned(), format!("{DEV_KEY}{}", s(&all))]);
}

/// `developer_instructions` the user set in Codex's config.toml.
fn configured_instructions() -> Option<String> {
    let text = std::fs::read_to_string(codex_home()?.join("config.toml")).ok()?;
    let v: toml::Value = toml::from_str(&text).ok()?;
    v.get("developer_instructions")?
        .as_str()
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(str::to_owned)
}

impl Headless for Codex {
    fn args(&self, folder: &Path, model: Option<&str>, out: &Path) -> Vec<String> {
        let mut args: Vec<String> = [
            "exec",
            "-s",
            "read-only",
            "--ephemeral",
            "--skip-git-repo-check",
            "--json",
            "-C",
        ]
        .map(str::to_owned)
        .into();
        args.push(folder.to_string_lossy().into_owned());
        args.push("-o".into());
        args.push(out.to_string_lossy().into_owned());
        if let Some(m) = model {
            args.extend(["-m".to_owned(), m.to_owned()]);
        }
        args
    }

    fn decode(&self, stdout: &str, out: &Path) -> Result<(String, Option<String>), String> {
        let text = std::fs::read_to_string(out).unwrap_or_default();
        let _ = std::fs::remove_file(out);
        Ok((text, codex_usage(stdout)))
    }
}

/// "148k input (118k cached), 2k output" from Codex's `--json` events.
fn codex_usage(events: &str) -> Option<String> {
    let usage = events
        .lines()
        .rev()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find(|v| v["type"] == "turn.completed")?["usage"]
        .clone();
    Some(tokens(
        usage["input_tokens"].as_u64()?,
        usage["cached_input_tokens"].as_u64().unwrap_or(0),
        usage["output_tokens"].as_u64().unwrap_or(0),
    ))
}

/// Where a custom endpoint's key reaches Codex (its provider's `env_key`).
const ENDPOINT_KEY: &str = "HEX_ENDPOINT_KEY";

/// Codex reads custom agents only from files: write `.codex/agents/hex-*.toml`
/// in the folder and keep them out of commits.
fn write_agents(agents: &[(&str, &AgentDef)], folder: &Path) -> anyhow::Result<()> {
    let name = agent_name;
    if agents.is_empty() {
        return Ok(());
    }
    let dir = folder.join(".codex").join("agents");
    std::fs::create_dir_all(&dir)?;
    for (n, a) in agents {
        let mut file = toml::map::Map::new();
        file.insert("name".into(), name(n).into());
        file.insert("description".into(), a.description.clone().into());
        let mut instructions = a.prompt.clone();
        if a.saves_plan {
            instructions.push_str(
                "\nSave the plan with hex's save_plan tool, with its kind (feat, fix, refactor…).",
            );
        }
        file.insert("developer_instructions".into(), instructions.into());
        if let Some(model) = Teams::model("codex", a) {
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

/// Codex's rollouts: under the sandbox's `home`, or the user's own.
fn sessions_in(home: Option<&Path>) -> Option<PathBuf> {
    match home {
        Some(h) => Some(h.join(".codex").join("sessions")),
        None => rollout::sessions_dir(),
    }
}

impl Conversations for Codex {
    fn live(&self, _pid: u32) -> Option<String> {
        None
    }

    fn discover(
        &self,
        home: Option<&Path>,
        cwd: &Path,
        since_ms: u64,
        taken: &[String],
    ) -> Option<String> {
        rollout::discover_in(&sessions_in(home)?, cwd, since_ms, taken)
    }

    fn transcript(&self, home: Option<&Path>, _cwd: &Path, id: &str) -> Option<PathBuf> {
        rollout::find_in(&sessions_in(home)?, id)
    }

    fn tracker(&self) -> Box<dyn Tracker> {
        Box::new(rollout::Tracker::default())
    }

    fn messages(&self, path: &Path) -> Vec<Message> {
        rollout::messages(path)
    }

    fn search(&self, path: &Path, query: &str, limit: usize, who: (bool, bool)) -> Vec<Hit> {
        rollout::search(path, query, limit, who)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codex_trust_is_appended_once() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("config.toml");
        std::fs::write(&file, "model = \"gpt-5.5\"\n").unwrap();
        trust_codex(&file, Path::new("/work/app")).unwrap();
        trust_codex(&file, Path::new("/work/app")).unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.starts_with("model = \"gpt-5.5\"\n"));
        assert_eq!(text.matches("[projects.").count(), 1, "{text}");
        let v: toml::Value = toml::from_str(&text).unwrap();
        assert_eq!(
            v["projects"]["/work/app"]["trust_level"].as_str(),
            Some("trusted")
        );
    }

    #[test]
    fn codex_lists_visible_models_in_order() {
        let cache = serde_json::json!({"models": [
            {"slug": "b", "display_name": "B", "visibility": "list", "priority": 2,
             "supported_reasoning_levels": [{"effort": "low"}, {"effort": "high"}]},
            {"slug": "hidden", "visibility": "hide", "priority": 0},
            {"slug": "a", "display_name": "A", "visibility": "list", "priority": 1},
        ]});
        let models = codex_models(&cache);
        let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
        assert_eq!(ids, ["a", "b"]);
        assert_eq!(models[1].efforts, ["low", "high"]);
    }

    #[test]
    fn usage_from_exec_events() {
        let events = r#"{"type":"thread.started"}
{"type":"turn.completed","usage":{"input_tokens":147887,"cached_input_tokens":118144,"output_tokens":2104}}"#;
        assert_eq!(
            codex_usage(events).as_deref(),
            Some("147k input (118k cached), 2k output")
        );
    }
}
