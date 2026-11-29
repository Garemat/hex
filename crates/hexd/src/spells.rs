//! Spells: launchable agent profiles, from built-in defaults plus
//! `<config_dir>/hex/spells.toml`.
//!
//! ```toml
//! [spells.local-qwen]
//! description = "Claude Code against a local model"
//! cmd = "claude"
//! adapter = "claude-hooks"
//! env = { ANTHROPIC_BASE_URL = "http://localhost:11434" }
//! resume = "claude"   # how it comes back after a restart (see `Resume`)
//! ```

use anyhow::Context;
use hex_protocol::SpellInfo;
use portable_pty::CommandBuilder;
use serde::Deserialize;
use std::{collections::BTreeMap, path::PathBuf};

/// How hex learns what the agent in a session is doing.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Adapter {
    /// No state tracking. The default for a plain shell.
    #[default]
    None,
    /// Claude Code: OSC 7501 status (and hooks, if installed). The default
    /// for any `cmd` named `claude`.
    ClaudeHooks,
    /// Guess from output: working while it prints, then idle or waiting on
    /// you (a question at the bottom of the screen). The default for any
    /// other agent; see `idle_after_ms` and `attention`.
    Activity,
}

/// How a session of this spell comes back when hexd restarts (e.g. after a
/// reboot).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Resume {
    /// The tool's own conversations: its adapter picks the conversation up
    /// front and resumes it (Claude Code: `--session-id`, `--resume`).
    /// `"claude"`, the old name, still works.
    #[serde(alias = "claude")]
    Native,
    /// Run the spell again in the same folder. The default otherwise.
    Rerun,
    /// Don't bring it back.
    None,
}

/// How to start a session's process.
#[derive(Debug, Clone, Copy)]
pub enum Launch<'a> {
    /// A new session; `id` doubles as the agent's own session id where the
    /// agent lets us choose it.
    New { id: &'a str },
    /// Continue the agent's conversation `id`.
    Resume { id: &'a str },
}

#[derive(Debug, Clone, Deserialize)]
pub struct SpellDef {
    /// Program to run; omitted means the user's default shell.
    pub cmd: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    pub description: Option<String>,
    /// The tool it runs, by adapter id (`claude`, `codex`), for a wrapper
    /// whose program is named something else. Defaults by `cmd`.
    #[serde(default)]
    pub tool: Option<String>,
    /// Defaults by its tool; see [`Adapter`].
    pub adapter: Option<Adapter>,
    /// `activity`: how long the program must be quiet before deciding it's
    /// done or waiting on you (default 2500).
    pub idle_after_ms: Option<u64>,
    /// `activity`: regexes for "your turn" prompts, matched against the last
    /// lines on screen (default: y/n prompts, "Allow …?", and the like).
    pub attention: Option<Vec<String>>,
    /// Defaults by `cmd`; see [`Resume`].
    pub resume: Option<Resume>,
    /// How to pass a model, an effort level and a first prompt, with
    /// `{model}`, `{effort}` and `{prompt}` standing for the value. Known for
    /// Claude Code and Codex; a spell without one can't take that option.
    pub model_args: Option<Vec<String>>,
    pub effort_args: Option<Vec<String>>,
    pub prompt_args: Option<Vec<String>>,
}

/// What to start a session with, beyond the spell itself.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Options {
    pub model: Option<String>,
    pub effort: Option<String>,
    pub prompt: Option<String>,
    /// The team it was started as (kept for restore).
    pub team: Option<String>,
    /// Arguments the team adds (worked out at each launch).
    pub extra: Vec<String>,
    /// The second-opinion choice made when it started (kept for restore).
    pub second_opinion: Option<bool>,
}

impl Options {
    pub fn of(req: &hex_protocol::SpawnRequest) -> Self {
        let keep = |v: &Option<String>| {
            v.as_ref()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
        };
        Self {
            model: keep(&req.model),
            effort: keep(&req.effort),
            prompt: keep(&req.prompt),
            team: keep(&req.team),
            extra: Vec::new(),
            second_opinion: req.second_opinion,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Spell {
    pub name: String,
    pub def: SpellDef,
}

/// Whether `cmd` (a path, or a name looked up on PATH) can be run.
pub fn on_path(cmd: &str) -> bool {
    let path = std::path::Path::new(cmd);
    if path.components().count() > 1 {
        return path.is_file();
    }
    let Some(dirs) = std::env::var_os("PATH") else {
        return false;
    };
    let exts: &[&str] = if cfg!(windows) {
        &["", ".exe", ".cmd", ".bat"]
    } else {
        &[""]
    };
    std::env::split_paths(&dirs).any(|d| exts.iter().any(|e| d.join(format!("{cmd}{e}")).is_file()))
}

impl Spell {
    /// Its program can be found (a shell spell with no `cmd` always can).
    pub fn installed(&self) -> bool {
        self.def.cmd.as_deref().is_none_or(on_path)
    }

    /// The program's name without folder or extension ("claude", "codex").
    pub fn program(&self) -> Option<&str> {
        self.def
            .cmd
            .as_deref()
            .and_then(|cmd| std::path::Path::new(cmd).file_stem())
            .and_then(|s| s.to_str())
    }

    /// The tool it runs: `tool = "<id>"`, else by its program; a spell with
    /// `resume = "claude"` (the old way to mark a Claude wrapper) is Claude.
    pub fn tool(&self) -> Option<&'static dyn crate::adapters::Tool> {
        if let Some(id) = &self.def.tool {
            return crate::adapters::get(id);
        }
        self.program()
            .and_then(crate::adapters::for_program)
            .or_else(|| {
                (self.def.cmd.is_some() && self.def.resume == Some(Resume::Native))
                    .then(|| crate::adapters::get("claude"))
                    .flatten()
            })
    }

    /// Its tool's id ("claude", "codex").
    pub fn tool_id(&self) -> Option<&'static str> {
        self.tool().map(|t| t.id())
    }

    /// The spell's own `*_args`, else what its tool takes.
    fn option_template(&self, option: &str) -> Option<Vec<String>> {
        use crate::adapters::Opt;
        let (own, opt) = match option {
            "model" => (&self.def.model_args, Opt::Model),
            "effort" => (&self.def.effort_args, Opt::Effort),
            _ => (&self.def.prompt_args, Opt::Prompt),
        };
        if let Some(args) = own {
            return Some(args.clone());
        }
        let known = self.tool()?.option(opt)?;
        Some(known.iter().map(|s| (*s).to_owned()).collect())
    }

    /// Arguments for `options`, or what this spell can't take.
    pub fn option_args(&self, options: &Options) -> Result<Vec<String>, String> {
        let mut args = Vec::new();
        // The prompt goes last: CLIs take it as the trailing argument.
        for (name, value) in [
            ("model", &options.model),
            ("effort", &options.effort),
            ("prompt", &options.prompt),
        ] {
            let Some(value) = value else { continue };
            let template = self
                .option_template(name)
                .ok_or_else(|| format!("the {} spell can't be started with a {name}", self.name))?;
            let key = format!("{{{name}}}");
            args.extend(template.iter().map(|a| a.replace(&key, value)));
        }
        Ok(args)
    }

    pub fn adapter(&self) -> Adapter {
        self.def.adapter.unwrap_or(match &self.def.cmd {
            None => Adapter::None,
            Some(_) => self.tool().map_or(Adapter::Activity, |t| t.state()),
        })
    }

    /// The output-based state guesser, for `activity` spells.
    pub fn heuristic(&self) -> Option<crate::activity::Heuristic> {
        (self.adapter() == Adapter::Activity).then(|| {
            crate::activity::Heuristic::new(
                self.def.idle_after_ms.map(std::time::Duration::from_millis),
                self.def.attention.as_deref(),
            )
        })
    }

    pub fn resume(&self) -> Resume {
        self.def
            .resume
            .unwrap_or_else(|| self.tool().map_or(Resume::Rerun, |t| t.resume()))
    }

    /// Extra arguments for `launch`, unless the spell's own args already pick
    /// a conversation.
    pub fn launch_args(&self, launch: Launch) -> Vec<String> {
        if self.resume() != Resume::Native {
            return Vec::new();
        }
        let Some(tool) = self.tool() else {
            return Vec::new();
        };
        // Short flags only pick a conversation when it's the tool itself (a
        // wrapper or a shell may use `-c` for something else).
        let own: Vec<String> = if self.program() == Some(tool.program()) {
            self.def.args.clone()
        } else {
            self.def
                .args
                .iter()
                .filter(|a| a.starts_with("--"))
                .cloned()
                .collect()
        };
        tool.conversation_args(launch, &own)
    }

    pub fn command(&self, launch: Launch, options: &Options) -> anyhow::Result<CommandBuilder> {
        let extra = self.option_args(options).map_err(anyhow::Error::msg)?;
        let mut cmd = match &self.def.cmd {
            Some(program) => {
                let mut cmd = CommandBuilder::new(program);
                let pick = self.launch_args(launch);
                let first = self.tool().is_some_and(|t| t.conversation_args_first());
                if first {
                    cmd.args(&pick);
                }
                cmd.args(&self.def.args);
                if !first {
                    cmd.args(&pick);
                }
                cmd.args(&options.extra);
                cmd.args(extra);
                cmd
            }
            None if !extra.is_empty() || !options.extra.is_empty() => {
                anyhow::bail!("a shell can't be started with a model, prompt or team")
            }
            None => CommandBuilder::new_default_prog(),
        };
        for (k, v) in &self.def.env {
            cmd.env(k, v);
        }
        Ok(cmd)
    }
}

pub struct Spells(Vec<Spell>);

impl Spells {
    pub fn get(&self, name: &str) -> Option<&Spell> {
        self.0.iter().find(|s| s.name == name)
    }

    /// The spell that runs tool `id`: an installed one if there is one.
    pub fn for_tool(&self, id: &str) -> Option<&Spell> {
        let of = |s: &&Spell| s.tool_id() == Some(id);
        self.0
            .iter()
            .filter(of)
            .find(|s| s.installed())
            .or_else(|| self.0.iter().find(of))
    }

    /// The spell to use when none was named: the tool picked in Settings
    /// (`default_tool`), else the first installed spell with a tool that
    /// can do the job (`teams`: run hex's teams). `None` when nothing
    /// installed can.
    pub fn default_spell(&self, teams: bool) -> Option<&Spell> {
        let fits = |s: &&Spell| {
            s.installed()
                && s.tool_id()
                    .is_some_and(|t| !teams || crate::teams::supports(Some(t)))
        };
        let picked = crate::approvals::setting_at(&["default_tool"]).filter(|t| !t.is_empty());
        picked
            .and_then(|t| self.for_tool(&t))
            .filter(fits)
            .or_else(|| self.0.iter().find(fits))
    }

    /// Whether an installed spell runs tool `id`.
    pub fn has_tool(&self, id: &str) -> bool {
        self.0
            .iter()
            .any(|s| s.tool_id() == Some(id) && s.installed())
    }

    pub fn infos(&self) -> Vec<SpellInfo> {
        self.0
            .iter()
            .map(|s| SpellInfo {
                name: s.name.clone(),
                description: s.def.description.clone(),
                teams: crate::teams::supports(s.tool_id()),
                tool: s.tool_id().map(str::to_owned),
                installed: s.installed(),
            })
            .collect()
    }
}

#[derive(Debug, Default, Deserialize)]
struct SpellsFile {
    #[serde(default)]
    spells: BTreeMap<String, SpellDef>,
}

fn defaults() -> Vec<Spell> {
    vec![
        Spell {
            name: "claude".into(),
            def: SpellDef {
                cmd: Some("claude".into()),
                args: vec![],
                env: BTreeMap::new(),
                description: Some("Claude Code".into()),
                tool: None,
                adapter: None,
                idle_after_ms: None,
                attention: None,
                resume: None,
                model_args: None,
                effort_args: None,
                prompt_args: None,
            },
        },
        Spell {
            name: "shell".into(),
            def: SpellDef {
                cmd: None,
                args: vec![],
                env: BTreeMap::new(),
                description: Some("Your default shell".into()),
                tool: None,
                adapter: None,
                idle_after_ms: None,
                attention: None,
                resume: None,
                model_args: None,
                effort_args: None,
                prompt_args: None,
            },
        },
        Spell {
            name: "codex".into(),
            def: SpellDef {
                cmd: Some("codex".into()),
                args: vec![],
                env: BTreeMap::new(),
                description: Some("Codex CLI".into()),
                tool: None,
                adapter: None,
                idle_after_ms: None,
                attention: None,
                resume: None,
                model_args: None,
                effort_args: None,
                prompt_args: None,
            },
        },
    ]
}

/// Overrides hex's config folder (tests, portable setups).
pub const ENV_CONFIG_DIR: &str = "HEX_CONFIG_DIR";

pub fn config_path() -> Option<PathBuf> {
    let dir = match std::env::var_os(ENV_CONFIG_DIR) {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => dirs::config_dir()?.join("hex"),
    };
    Some(dir.join("spells.toml"))
}

fn merge(mut spells: Vec<Spell>, file: SpellsFile) -> Spells {
    for (name, def) in file.spells {
        match spells.iter_mut().find(|s| s.name == name) {
            Some(existing) => existing.def = def,
            None => spells.push(Spell { name, def }),
        }
    }
    Spells(spells)
}

pub fn load() -> anyhow::Result<Spells> {
    let file = match config_path() {
        Some(path) if path.exists() => {
            let text = std::fs::read_to_string(&path)?;
            toml::from_str(&text).with_context(|| format!("parsing {}", path.display()))?
        }
        _ => SpellsFile::default(),
    };
    Ok(merge(defaults(), file))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_spells_override_and_extend_defaults() {
        let file: SpellsFile = toml::from_str(
            r#"
            [spells.claude]
            cmd = "claude"
            args = ["--model", "opus"]
            adapter = "claude-hooks"

            [spells.aider]
            cmd = "aider"
            "#,
        )
        .unwrap();
        let spells = merge(defaults(), file);
        assert_eq!(spells.get("claude").unwrap().def.args, ["--model", "opus"]);
        assert_eq!(
            spells.get("claude").unwrap().adapter(),
            Adapter::ClaudeHooks
        );
        assert_eq!(spells.get("aider").unwrap().adapter(), Adapter::Activity);
        assert_eq!(spells.get("shell").unwrap().adapter(), Adapter::None);
        assert!(spells.get("aider").unwrap().heuristic().is_some());
        assert!(spells.get("shell").is_some());
    }

    /// The exact command lines the built-in tools get today, pinned before
    /// tool knowledge moves into adapters.
    #[test]
    fn launch_argv_is_pinned() {
        let spells = merge(defaults(), SpellsFile::default());
        let argv = |name: &str, launch: Launch, options: &Options| -> Vec<String> {
            spells
                .get(name)
                .unwrap()
                .command(launch, options)
                .unwrap()
                .get_argv()
                .iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect()
        };
        let full = Options {
            model: Some("opus".into()),
            effort: Some("high".into()),
            prompt: Some("Plan it".into()),
            extra: vec!["--extra".into()],
            ..Options::default()
        };
        assert_eq!(
            argv("claude", Launch::New { id: "u1" }, &full),
            [
                "claude",
                "--session-id",
                "u1",
                "--extra",
                "--model",
                "opus",
                "--effort",
                "high",
                "Plan it"
            ]
        );
        assert_eq!(
            argv("claude", Launch::Resume { id: "u2" }, &Options::default()),
            ["claude", "--resume", "u2"]
        );
        assert_eq!(
            argv("codex", Launch::New { id: "u1" }, &full),
            [
                "codex",
                "--extra",
                "-m",
                "opus",
                "-c",
                "model_reasoning_effort=\"high\"",
                "Plan it"
            ]
        );
        // Codex picks its own ids: nothing to pick up front; resume is a
        // subcommand, first.
        assert_eq!(
            argv("codex", Launch::Resume { id: "u2" }, &full),
            [
                "codex",
                "resume",
                "u2",
                "--extra",
                "-m",
                "opus",
                "-c",
                "model_reasoning_effort=\"high\"",
                "Plan it"
            ]
        );
        assert_eq!(spells.get("codex").unwrap().adapter(), Adapter::Activity);
        assert_eq!(spells.get("codex").unwrap().resume(), Resume::Native);
        assert!(
            spells
                .get("shell")
                .unwrap()
                .command(Launch::New { id: "u1" }, &full)
                .is_err()
        );
    }

    // The wrapper is `/bin/sh`, which Windows has no copy of.
    #[cfg(unix)]
    #[test]
    fn wrappers_name_their_tool_and_missing_tools_are_not_offered() {
        let file: SpellsFile = toml::from_str(
            r#"
            [spells.claude]
            cmd = "hex-test-no-such-claude"
            [spells.codex]
            cmd = "hex-test-no-such-codex"
            [spells.my-codex]
            cmd = "/bin/sh"
            tool = "codex"
            "#,
        )
        .unwrap();
        let spells = merge(defaults(), file);
        let wrapped = spells.get("my-codex").unwrap();
        assert_eq!(wrapped.tool_id(), Some("codex"));
        assert_eq!(
            wrapped.option_args(&Options {
                model: Some("m".into()),
                ..Options::default()
            }),
            Ok(vec!["-m".into(), "m".into()])
        );
        // Nothing installed but the wrapper: Claude isn't offered, Codex is
        // (through the wrapper), and plain shells still work.
        assert!(!spells.has_tool("claude"));
        assert!(spells.has_tool("codex"));
        let providers = crate::adapters::providers(&spells);
        let installed = |id: &str| providers.iter().find(|p| p.id == id).unwrap().installed;
        assert!(!installed("claude") && installed("codex"));
        assert!(spells.get("shell").unwrap().installed());
        // Nothing named: the first installed spell whose tool fits.
        assert_eq!(spells.default_spell(true).unwrap().name, "my-codex");
        assert_eq!(spells.for_tool("codex").unwrap().name, "my-codex");
        let none = merge(
            defaults(),
            toml::from_str(
                "[spells.claude]\ncmd = \"hex-test-no-such-claude\"\n[spells.codex]\ncmd = \"hex-test-no-such-codex\"\n",
            )
            .unwrap(),
        );
        assert!(none.default_spell(false).is_none());
    }

    #[test]
    fn claude_spells_pick_their_conversation() {
        let file: SpellsFile = toml::from_str(
            r#"
            [spells.qwen]
            cmd = "/opt/bin/claude"
            [spells.pinned]
            cmd = "claude"
            args = ["--continue"]
            [spells.wrapped]
            cmd = "my-wrapper"
            args = ["-c", "x"]
            resume = "claude"
            "#,
        )
        .unwrap();
        let spells = merge(defaults(), file);
        let args = |name: &str, launch| spells.get(name).unwrap().launch_args(launch);
        let new = Launch::New { id: "u1" };
        assert_eq!(args("claude", new), ["--session-id", "u1"]);
        assert_eq!(
            args("qwen", Launch::Resume { id: "u2" }),
            ["--resume", "u2"]
        );
        assert_eq!(args("wrapped", new), ["--session-id", "u1"]);
        assert!(args("pinned", new).is_empty());
        assert!(args("shell", new).is_empty());
        assert_eq!(spells.get("shell").unwrap().resume(), Resume::Rerun);
        assert_eq!(spells.get("wrapped").unwrap().tool_id(), Some("claude"));
    }
}
