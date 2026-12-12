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
//!
//! [spells.work-gpt]       # Codex against a company endpoint
//! cmd = "codex"
//! endpoint = { url = "https://llm.example.com/v1", key_cmd = "secret-tool lookup hex work-gpt", model = "gpt-5" }
//! ```
//!
//! An `endpoint` points the tool at another API (see
//! [`crate::adapters::Tool::endpoint`]); its key is looked up at each launch
//! and given only to that session.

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
    /// A custom API for the tool to talk to.
    #[serde(default)]
    pub endpoint: Option<hex_protocol::Endpoint>,
    /// Its size in Docker's cloud (`micro`, `small`, `medium`, `large`,
    /// `xl`), for a build-heavy spell, say.
    #[serde(default)]
    pub cloud_size: Option<String>,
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

/// hex's own programs (`hex-chat`) ship beside hexd: a bare name that
/// isn't on PATH is found there.
pub fn locate(cmd: &str) -> Option<PathBuf> {
    if on_path(cmd) {
        return Some(PathBuf::from(cmd));
    }
    if std::path::Path::new(cmd).components().count() > 1 {
        return None;
    }
    let dir = crate::adapters::hexd_exe().ok()?.parent()?.to_path_buf();
    let exe = if cfg!(windows) {
        format!("{cmd}.exe")
    } else {
        cmd.to_owned()
    };
    let beside = dir.join(exe);
    (cmd.starts_with("hex-") && beside.is_file()).then_some(beside)
}

impl Spell {
    /// Its program can be found (a shell spell with no `cmd` always can).
    pub fn installed(&self) -> bool {
        self.def.cmd.as_deref().is_none_or(|c| locate(c).is_some())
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
            // The prompt is one argument, usually the last, and a CLI reads
            // one that starts with `-` as an option: `--dangerously-skip-
            // permissions` or `--settings ...` from a model's cast_session
            // would be flags to claude or codex. A leading space makes it
            // text for every CLI (a prompt that starts with a space reads the
            // same).
            let value = if name == "prompt" && value.starts_with('-') {
                format!(" {value}")
            } else {
                value.clone()
            };
            args.extend(template.iter().map(|a| a.replace(&key, &value)));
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
        let key = self.endpoint_key()?;
        let spec = self.launch_spec(launch, options, key.as_deref(), |url| url.to_owned())?;
        let mut cmd = match &spec.program {
            Some(program) => {
                let mut cmd =
                    CommandBuilder::new(locate(program).unwrap_or_else(|| program.into()));
                cmd.args(&spec.args);
                cmd
            }
            None => CommandBuilder::new_default_prog(),
        };
        for k in &spec.clear {
            cmd.env_remove(k);
        }
        for (k, v) in &spec.env {
            cmd.env(k, v);
        }
        Ok(cmd)
    }

    /// What to run, without resolving anything on this machine: the
    /// program as named (`None`: a shell), its arguments in the order its
    /// tool wants, and the environment it adds or clears. `key` is the
    /// endpoint's key (or a stand-in for it); `url` maps the endpoint's URL
    /// (a sandbox reaches the host's `localhost` by another name).
    pub fn launch_spec(
        &self,
        launch: Launch,
        options: &Options,
        key: Option<&str>,
        url: impl Fn(&str) -> String,
    ) -> anyhow::Result<LaunchSpec> {
        let wiring = self.def.endpoint.as_ref().map(|ep| {
            let url = url(&ep.url);
            let e = crate::adapters::Endpoint {
                url: &url,
                key,
                model: ep.model.as_deref(),
                wire_api: ep.wire_api.as_deref(),
            };
            match self.tool() {
                Some(tool) => tool.endpoint(&e),
                None => crate::adapters::openai_wiring(&e),
            }
        });
        // The endpoint's model, unless one was picked.
        let defaulted;
        let options = match self.def.endpoint.as_ref().and_then(|e| e.model.as_ref()) {
            Some(m) if options.model.is_none() && self.option_template("model").is_some() => {
                defaulted = Options {
                    model: Some(m.clone()),
                    ..options.clone()
                };
                &defaulted
            }
            _ => options,
        };
        let extra = self.option_args(options).map_err(anyhow::Error::msg)?;
        let mut spec = LaunchSpec::default();
        match &self.def.cmd {
            Some(program) => {
                spec.program = Some(program.clone());
                let pick = self.launch_args(launch);
                let first = self.tool().is_some_and(|t| t.conversation_args_first());
                if first {
                    spec.args.extend(pick.iter().cloned());
                }
                spec.args.extend(self.def.args.iter().cloned());
                if let Some(w) = &wiring {
                    spec.args.extend(w.args.iter().cloned());
                }
                if !first {
                    spec.args.extend(pick);
                }
                spec.args.extend(options.extra.iter().cloned());
                spec.args.extend(extra);
            }
            None if !extra.is_empty() || !options.extra.is_empty() => {
                anyhow::bail!("a shell can't be started with a model, prompt or team")
            }
            None => {}
        }
        spec.env
            .extend(self.def.env.iter().map(|(k, v)| (k.clone(), v.clone())));
        if let Some(w) = wiring {
            spec.clear.extend(w.clear.iter().map(|k| (*k).to_owned()));
            spec.env.extend(w.env);
        }
        Ok(spec)
    }

    /// The endpoint's key, looked up now (`None` without an endpoint or a
    /// key).
    pub fn endpoint_key(&self) -> anyhow::Result<Option<String>> {
        match &self.def.endpoint {
            Some(ep) => endpoint_key(ep),
            None => Ok(None),
        }
    }
}

/// What a session runs, before anything is looked up on a machine.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LaunchSpec {
    /// `None`: the default shell.
    pub program: Option<String>,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    /// Variables to remove from what it inherits.
    pub clear: Vec<String>,
}

/// An endpoint's key, from its variable or command. It's never written
/// anywhere or put in an error message.
fn endpoint_key(ep: &hex_protocol::Endpoint) -> anyhow::Result<Option<String>> {
    let set = |v: &Option<String>| {
        v.as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
    };
    if let Some(name) = set(&ep.key_env) {
        return match std::env::var(&name) {
            Ok(key) if !key.trim().is_empty() => Ok(Some(key.trim().to_owned())),
            _ => anyhow::bail!(
                "the endpoint's key variable {name} isn't set for hexd (it takes your login shell's variables when it starts, so restart hexd after setting it, or use a key command)"
            ),
        };
    }
    if let Some(line) = set(&ep.key_cmd) {
        let mut cmd = if cfg!(windows) {
            let mut c = std::process::Command::new("cmd");
            c.args(["/C", &line]);
            c
        } else {
            let mut c = std::process::Command::new("sh");
            c.args(["-c", &line]);
            c
        };
        let out = cmd
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .with_context(|| format!("running the endpoint's key command `{line}`"))?;
        anyhow::ensure!(
            out.status.success(),
            "the endpoint's key command `{line}` failed ({})",
            out.status
        );
        let key = String::from_utf8(out.stdout)
            .unwrap_or_default()
            .trim()
            .to_owned();
        anyhow::ensure!(
            !key.is_empty(),
            "the endpoint's key command `{line}` printed nothing"
        );
        return Ok(Some(key));
    }
    Ok(None)
}

/// hex's own spells, which Settings doesn't replace or remove.
const BUILT_IN: &[&str] = &["claude", "codex", "shell"];

/// Agent tools hex has no adapter for yet: offered when installed, as a
/// plain terminal (no state, resume, teams or limits), so they can be
/// cast and tried. (program, name people know it by)
const BASIC: &[(&str, &str)] = &[
    ("copilot", "GitHub Copilot CLI"),
    ("gemini", "Gemini CLI"),
    ("opencode", "OpenCode"),
    ("cursor-agent", "Cursor Agent"),
    ("aider", "Aider"),
];

/// The basic-support spells for the tools `found` says are installed.
fn basic_tools(found: impl Fn(&str) -> bool) -> Vec<Spell> {
    BASIC
        .iter()
        .filter(|(cmd, _)| found(cmd))
        .map(|(cmd, name)| Spell {
            name: (*cmd).into(),
            def: SpellDef {
                cmd: Some((*cmd).into()),
                args: vec![],
                env: BTreeMap::new(),
                description: Some(format!(
                    "{name} · basic support: a plain terminal, without hex's state, resume or teams"
                )),
                tool: None,
                adapter: None,
                idle_after_ms: None,
                attention: None,
                resume: None,
                model_args: None,
                effort_args: None,
                prompt_args: None,
                endpoint: None,
                cloud_size: None,
            },
        })
        .collect()
}

/// Add or change the user's spell `name` in spells.toml (keeping the keys
/// Settings doesn't edit, and the file's comments), or remove it.
pub fn save(name: &str, edit: Option<&hex_protocol::SpellEdit>) -> anyhow::Result<()> {
    let path = config_path().ok_or_else(|| anyhow::anyhow!("no config folder"))?;
    save_to(&path, name, edit)
}

fn save_to(
    path: &std::path::Path,
    name: &str,
    edit: Option<&hex_protocol::SpellEdit>,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        !name.is_empty()
            && name
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
        "spell names are letters, digits, - and _"
    );
    anyhow::ensure!(
        !BUILT_IN.contains(&name),
        "{name} is one of hex's own; pick another name"
    );
    let text = std::fs::read_to_string(path).unwrap_or_default();
    let mut doc: toml_edit::DocumentMut = text
        .parse()
        .with_context(|| format!("parsing {}", path.display()))?;
    if !doc.contains_key("spells") {
        let mut t = toml_edit::Table::new();
        t.set_implicit(true);
        doc.insert("spells", toml_edit::Item::Table(t));
    }
    let spells = doc["spells"]
        .as_table_mut()
        .ok_or_else(|| anyhow::anyhow!("[spells] in {} isn't a table", path.display()))?;
    match edit {
        None => {
            spells.remove(name);
        }
        Some(edit) => {
            let ep = edit.endpoint.as_ref();
            if let Some(ep) = ep {
                let url = ep.url.trim();
                anyhow::ensure!(
                    url.starts_with("http://") || url.starts_with("https://"),
                    "the endpoint's URL starts with http:// or https://"
                );
                anyhow::ensure!(
                    ep.key_env.is_none() || ep.key_cmd.is_none(),
                    "give the key as a variable or a command, not both"
                );
            }
            let cmd = match edit.tool.as_deref() {
                Some(t @ ("claude" | "codex")) => Some(
                    edit.cmd
                        .clone()
                        .filter(|c| !c.trim().is_empty())
                        .unwrap_or_else(|| t.to_owned()),
                ),
                Some(t) => anyhow::bail!("hex doesn't know the tool {t}"),
                None => edit.cmd.clone().filter(|c| !c.trim().is_empty()),
            };
            if !spells.contains_key(name) {
                spells.insert(name, toml_edit::Item::Table(toml_edit::Table::new()));
            }
            let t = spells[name]
                .as_table_like_mut()
                .ok_or_else(|| anyhow::anyhow!("spells.{name} isn't a table"))?;
            let mut put = |k: &str, v: Option<String>| match v.filter(|v| !v.trim().is_empty()) {
                Some(v) => {
                    t.insert(k, toml_edit::value(v.trim()));
                }
                None => {
                    t.remove(k);
                }
            };
            put("description", edit.description.clone());
            put("cmd", cmd);
            // A wrapper named something else still says which tool it runs.
            put("tool", edit.tool.clone());
            match ep {
                Some(ep) => {
                    let mut it = toml_edit::InlineTable::new();
                    it.insert("url", ep.url.trim().into());
                    for (k, v) in [
                        ("key_env", &ep.key_env),
                        ("key_cmd", &ep.key_cmd),
                        ("model", &ep.model),
                        ("wire_api", &ep.wire_api),
                    ] {
                        if let Some(v) = v.as_deref().map(str::trim).filter(|v| !v.is_empty()) {
                            it.insert(k, v.into());
                        }
                    }
                    t.insert("endpoint", toml_edit::Item::Value(it.into()));
                }
                None => {
                    t.remove("endpoint");
                }
            }
        }
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let out = doc.to_string();
    // Check it still loads before replacing the file.
    toml::from_str::<SpellsFile>(&out).context("the result wouldn't load")?;
    std::fs::write(path, out)?;
    Ok(())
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
                cmd: s.def.cmd.clone(),
                endpoint: s.def.endpoint.clone(),
                cloud_size: s.def.cloud_size.clone(),
                custom: !BUILT_IN.contains(&s.name.as_str())
                    && !BASIC.iter().any(|(cmd, _)| *cmd == s.name),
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
    let mut spells = vec![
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
                endpoint: None,
                cloud_size: None,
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
                endpoint: None,
                cloud_size: None,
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
                endpoint: None,
                cloud_size: None,
            },
        },
    ];
    spells.extend(basic_tools(|cmd| locate(cmd).is_some()));
    spells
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
    fn known_tools_without_an_adapter_are_offered_as_plain_terminals() {
        let found = basic_tools(|cmd| cmd == "gemini");
        assert_eq!(found.len(), 1);
        let gemini = &found[0];
        assert_eq!(gemini.name, "gemini");
        assert!(gemini.tool().is_none(), "no adapter: a plain terminal");
        assert!(
            gemini
                .def
                .description
                .as_deref()
                .unwrap()
                .contains("basic support")
        );
        assert!(basic_tools(|_| false).is_empty());
    }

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
    fn a_prompt_that_starts_with_a_dash_is_text_not_a_flag() {
        let file: SpellsFile =
            toml::from_str("[spells.my-claude]\ncmd = \"/bin/sh\"\ntool = \"claude\"\n").unwrap();
        let spells = merge(defaults(), file);
        let spell = spells.get("my-claude").unwrap();
        let args = |prompt: &str| {
            spell
                .option_args(&Options {
                    prompt: Some(prompt.into()),
                    ..Options::default()
                })
                .unwrap()
        };
        // A model's cast_session could otherwise pick claude's or codex's flags.
        assert_eq!(
            args("--dangerously-skip-permissions"),
            [" --dangerously-skip-permissions"]
        );
        assert_eq!(args("--settings {\"x\":1}"), [" --settings {\"x\":1}"]);
        assert_eq!(args("- fix the bug"), [" - fix the bug"]);
        // Anything else is untouched.
        assert_eq!(args("fix the bug"), ["fix the bug"]);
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

    fn ep_spells(toml: &str) -> Spells {
        merge(defaults(), toml::from_str(toml).unwrap())
    }

    fn env_of(cmd: &CommandBuilder, k: &str) -> Option<String> {
        cmd.get_env(k).map(|v| v.to_string_lossy().into_owned())
    }

    fn argv_of(cmd: &CommandBuilder) -> Vec<String> {
        cmd.get_argv()
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn endpoints_are_wired_per_tool() {
        let spells = ep_spells(
            r#"
            [spells.gw]
            cmd = "claude"
            endpoint = { url = "https://gw.example/anthropic", model = "big" }
            [spells.gpt]
            cmd = "codex"
            endpoint = { url = "https://llm.example/v1", key_cmd = "echo sk-test", wire_api = "chat" }
            [spells.term]
            endpoint = { url = "http://localhost:8080/v1", key_cmd = "printf ' sk-shell\n'" }
            "#,
        );
        let new = Launch::New { id: "u1" };
        let none = Options::default();

        let c = spells.get("gw").unwrap().command(new, &none).unwrap();
        assert_eq!(
            env_of(&c, "ANTHROPIC_BASE_URL").as_deref(),
            Some("https://gw.example/anthropic")
        );
        // No key: a placeholder, so the claude.ai login never goes there.
        assert_eq!(
            env_of(&c, "ANTHROPIC_AUTH_TOKEN").as_deref(),
            Some("hex-no-key")
        );
        assert_eq!(env_of(&c, "ANTHROPIC_MODEL").as_deref(), Some("big"));
        assert_eq!(env_of(&c, "ANTHROPIC_API_KEY"), None);
        // The endpoint's model unless one is picked.
        assert_eq!(
            argv_of(&c),
            ["claude", "--session-id", "u1", "--model", "big"]
        );
        let picked = Options {
            model: Some("small".into()),
            ..Options::default()
        };
        let c = spells.get("gw").unwrap().command(new, &picked).unwrap();
        assert!(argv_of(&c).ends_with(&["--model".into(), "small".into()]));

        if cfg!(unix) {
            let c = spells.get("gpt").unwrap().command(new, &none).unwrap();
            assert_eq!(
                argv_of(&c),
                [
                    "codex",
                    "-c",
                    r#"model_providers.hex-endpoint={ name = "hex endpoint", base_url = "https://llm.example/v1", wire_api = "chat", env_key = "HEX_ENDPOINT_KEY" }"#,
                    "-c",
                    r#"model_provider="hex-endpoint""#,
                ]
            );
            // The key travels in the environment, never the arguments.
            assert_eq!(env_of(&c, "HEX_ENDPOINT_KEY").as_deref(), Some("sk-test"));
            assert_eq!(env_of(&c, "OPENAI_API_KEY"), None);

            let c = spells.get("term").unwrap().command(new, &none).unwrap();
            assert_eq!(
                env_of(&c, "OPENAI_BASE_URL").as_deref(),
                Some("http://localhost:8080/v1")
            );
            assert_eq!(env_of(&c, "OPENAI_API_KEY").as_deref(), Some("sk-shell"));
        }
    }

    #[test]
    fn a_missing_key_stops_the_launch_without_showing_it() {
        let spells = ep_spells(
            r#"
            [spells.a]
            cmd = "codex"
            endpoint = { url = "https://x.example", key_env = "HEX_TEST_SURELY_UNSET_KEY" }
            [spells.b]
            cmd = "codex"
            endpoint = { url = "https://x.example", key_cmd = "exit 3" }
            "#,
        );
        let new = Launch::New { id: "u1" };
        let e = spells
            .get("a")
            .unwrap()
            .command(new, &Options::default())
            .unwrap_err();
        assert!(e.to_string().contains("HEX_TEST_SURELY_UNSET_KEY"), "{e}");
        if cfg!(unix) {
            let e = spells
                .get("b")
                .unwrap()
                .command(new, &Options::default())
                .unwrap_err();
            assert!(e.to_string().contains("failed"), "{e}");
        }
    }

    #[test]
    fn settings_edits_a_spell_and_keeps_the_rest_of_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("spells.toml");
        std::fs::write(
            &path,
            "# mine\n[spells.gpt]\ncmd = \"codex\"\nargs = [\"--full-auto\"] # keep\n",
        )
        .unwrap();
        let edit = hex_protocol::SpellEdit {
            description: Some("Work GPT".into()),
            tool: Some("codex".into()),
            cmd: None,
            endpoint: Some(hex_protocol::Endpoint {
                url: "https://llm.example/v1".into(),
                key_cmd: Some("secret-tool lookup hex gpt".into()),
                model: Some("gpt-5".into()),
                ..Default::default()
            }),
        };
        save_to(&path, "gpt", Some(&edit)).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("# mine"), "{text}");
        assert!(text.contains("# keep"), "{text}");
        let loaded = ep_spells(&text);
        let s = loaded.get("gpt").unwrap();
        assert_eq!(s.def.args, ["--full-auto"]);
        assert_eq!(s.tool_id(), Some("codex"));
        assert_eq!(s.def.endpoint, edit.endpoint);
        assert_eq!(s.def.description.as_deref(), Some("Work GPT"));

        assert!(
            save_to(&path, "claude", Some(&edit)).is_err(),
            "built-ins stay"
        );
        let mut bad = edit.clone();
        bad.endpoint.as_mut().unwrap().url = "llm.example".into();
        assert!(save_to(&path, "gpt", Some(&bad)).is_err());

        save_to(&path, "gpt", None).unwrap();
        assert!(
            ep_spells(&std::fs::read_to_string(&path).unwrap())
                .get("gpt")
                .is_none()
        );
    }

    #[test]
    fn hex_chat_keeps_its_conversation_and_gets_the_endpoint() {
        let spells = ep_spells(
            r#"
            [spells.work-agent]
            cmd = "hex-chat"
            tool = "hex-chat"
            endpoint = { url = "https://agent.example/v1", model = "company-agent" }
            "#,
        );
        let s = spells.get("work-agent").unwrap();
        assert_eq!(s.tool_id(), Some("hex-chat"));
        assert_eq!(s.resume(), Resume::Native);
        for launch in [Launch::New { id: "u1" }, Launch::Resume { id: "u1" }] {
            let c = s.command(launch, &Options::default()).unwrap();
            let argv = argv_of(&c);
            assert_eq!(&argv[1..], ["--session", "u1", "--model", "company-agent"]);
            assert_eq!(
                env_of(&c, "OPENAI_BASE_URL").as_deref(),
                Some("https://agent.example/v1")
            );
            assert_eq!(env_of(&c, "OPENAI_MODEL").as_deref(), Some("company-agent"));
        }
    }
}
