//! Claude Code: OSC 7501 status (and hooks), conversations it lets hex
//! name up front (`--session-id`) and resume (`--resume`), trust in
//! `~/.claude.json`, and hex's own model list (Claude Code has none to
//! read; the aliases always mean the latest).

use super::{Catalog, Opt, Tool, model};
use crate::spells::{Adapter, Launch, Resume};
use serde_json::Value;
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
}
