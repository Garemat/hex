//! The model providers hex can run agents on, and their models, for the
//! dropdowns in Settings. One entry per agent tool, keyed by its program
//! (`claude`, `codex`), the same keys agents use for their models.
//!
//! - Claude Code has no model list to read, so hex keeps one: the aliases
//!   (`opus`, `sonnet`, `haiku`, which always mean the latest) and the
//!   current versions by id.
//! - Codex keeps the list it fetched for your account in
//!   `~/.codex/models_cache.json` (`$CODEX_HOME`); hex reads that, so it's
//!   as current as Codex is.
//!
//! More providers (local models, Copilot) slot in here.

use hex_protocol::{ModelInfo, ProviderInfo};
use serde_json::Value;

const CLAUDE_EFFORTS: &[&str] = &["low", "medium", "high", "xhigh", "max"];

/// The providers, each marked installed or not (its spell's program can
/// be found): a tool you don't use isn't offered.
pub fn list(spells: &crate::spells::Spells) -> Vec<ProviderInfo> {
    let mut list = vec![claude(), codex()];
    for p in &mut list {
        p.installed = spells.installed(&p.id);
    }
    list
}

fn model(id: &str, name: &str, description: &str) -> ModelInfo {
    ModelInfo {
        id: id.into(),
        name: name.into(),
        description: (!description.is_empty()).then(|| description.into()),
        efforts: Vec::new(),
    }
}

fn claude() -> ProviderInfo {
    ProviderInfo {
        id: "claude".into(),
        name: "Anthropic".into(),
        tool: "Claude Code".into(),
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
        efforts: CLAUDE_EFFORTS.iter().map(|e| (*e).to_owned()).collect(),
        source: "hex's list (Claude Code doesn't publish one); the aliases always mean the latest"
            .into(),
        installed: true,
    }
}

fn codex_home() -> Option<std::path::PathBuf> {
    std::env::var_os("CODEX_HOME")
        .map(Into::into)
        .or_else(|| dirs::home_dir().map(|h| h.join(".codex")))
}

fn codex() -> ProviderInfo {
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
    ProviderInfo {
        id: "codex".into(),
        name: "OpenAI".into(),
        tool: "Codex".into(),
        models,
        efforts,
        source,
        installed: true,
    }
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
