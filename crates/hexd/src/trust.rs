//! Folder trust for agents started in folders hex creates. Claude Code and
//! Codex ask "do you trust this folder?" the first time they run somewhere.
//! A folder hex just made is empty apart from `git init`, so hex records it
//! as trusted, the way answering the prompt would.
//!
//! Only for folders hex created: in an existing folder the prompt is a real
//! check (a repo can bring hooks, settings and MCP servers), so it stays.

use serde_json::Value;
use std::path::{Path, PathBuf};

/// Record `folder` as trusted by `program` ("claude" or "codex"). Returns
/// whether it did; programs hex doesn't know are left to ask.
pub fn grant(program: Option<&str>, folder: &Path) -> anyhow::Result<bool> {
    let folder = dunce::canonicalize(folder)?;
    match program {
        Some("claude") => match claude_file() {
            Some(file) if file.exists() => trust_claude(&file, &folder),
            _ => Ok(false),
        },
        Some("codex") => match codex_file() {
            Some(file) => trust_codex(&file, &folder),
            None => Ok(false),
        },
        _ => Ok(false),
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

fn codex_file() -> Option<PathBuf> {
    match std::env::var_os("CODEX_HOME") {
        Some(dir) if !dir.is_empty() => Some(PathBuf::from(dir).join("config.toml")),
        _ => dirs::home_dir().map(|h| h.join(".codex").join("config.toml")),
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
}
