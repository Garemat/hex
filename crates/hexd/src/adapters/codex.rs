//! Codex: followed by the activity heuristic, re-run on restore (its
//! conversation ids are its own; see docs/ADAPTERS.md), trust in
//! `~/.codex/config.toml`, and the model list Codex fetched for your
//! account (`models_cache.json`).

use super::{Catalog, Opt, Tool};
use crate::spells::Resume;
use hex_protocol::ModelInfo;
use serde_json::Value;
use std::path::{Path, PathBuf};

pub struct Codex;

impl Tool for Codex {
    fn id(&self) -> &'static str {
        "codex"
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
        Resume::None
    }

    fn trust(&self, folder: &Path) -> anyhow::Result<bool> {
        match codex_file() {
            Some(file) => trust_codex(&file, folder),
            None => Ok(false),
        }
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
    std::fs::write(file, added)?;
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
}
