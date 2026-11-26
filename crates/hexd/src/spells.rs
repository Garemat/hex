//! Spells: launchable agent profiles, from built-in defaults plus
//! `<config_dir>/hex/spells.toml`.
//!
//! ```toml
//! [spells.local-qwen]
//! description = "Claude Code against a local model"
//! cmd = "claude"
//! adapter = "claude-hooks"
//! env = { ANTHROPIC_BASE_URL = "http://localhost:11434" }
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
    /// No state tracking (plain shells).
    #[default]
    None,
    /// Claude Code hooks via `hex-hook`.
    ClaudeHooks,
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
    #[serde(default)]
    pub adapter: Adapter,
}

#[derive(Debug, Clone)]
pub struct Spell {
    pub name: String,
    pub def: SpellDef,
}

impl Spell {
    pub fn command(&self) -> CommandBuilder {
        let mut cmd = match &self.def.cmd {
            Some(program) => {
                let mut cmd = CommandBuilder::new(program);
                cmd.args(&self.def.args);
                cmd
            }
            None => CommandBuilder::new_default_prog(),
        };
        for (k, v) in &self.def.env {
            cmd.env(k, v);
        }
        cmd
    }
}

pub struct Spells(Vec<Spell>);

impl Spells {
    pub fn get(&self, name: &str) -> Option<&Spell> {
        self.0.iter().find(|s| s.name == name)
    }

    pub fn infos(&self) -> Vec<SpellInfo> {
        self.0
            .iter()
            .map(|s| SpellInfo {
                name: s.name.clone(),
                description: s.def.description.clone(),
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
                adapter: Adapter::ClaudeHooks,
            },
        },
        Spell {
            name: "shell".into(),
            def: SpellDef {
                cmd: None,
                args: vec![],
                env: BTreeMap::new(),
                description: Some("Your default shell".into()),
                adapter: Adapter::None,
            },
        },
    ]
}

pub fn config_path() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("hex").join("spells.toml"))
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
        assert_eq!(spells.get("aider").unwrap().def.adapter, Adapter::None);
        assert!(spells.get("shell").is_some());
    }
}
