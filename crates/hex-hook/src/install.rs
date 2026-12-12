//! `hex-hook install` / `uninstall`: register hex-hook in Claude Code's
//! user settings without disturbing anything else in them.

use anyhow::{Context, bail};
use serde_json::{Map, Value, json};
use std::path::{Path, PathBuf};

/// The events hex reads state from (see hexd's hooks.rs).
pub const EVENTS: &[&str] = &[
    "SessionStart",
    "UserPromptSubmit",
    "PreToolUse",
    "PostToolUse",
    "PermissionRequest",
    "Notification",
    "Stop",
];

const MARKER: &str = "hex-hook";

/// `path` as Claude Code will run it: it runs a hook's command through a
/// shell, so a path with a space in it (`C:\Users\Jane Doe\...`) or another
/// character a shell reads would break. Left as it is when it needs no
/// quoting, so the usual path stays the same.
fn command_for(path: &Path) -> String {
    let p = path.to_string_lossy();
    let plain = p
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || "/\\:._-+@%=,~".contains(c));
    if plain {
        p.into_owned()
    } else if cfg!(windows) {
        format!("\"{p}\"")
    } else {
        format!("'{}'", p.replace('\'', "'\\''"))
    }
}

fn is_ours(hook: &Value) -> bool {
    hook.get("command")
        .and_then(Value::as_str)
        .is_some_and(|c| c.contains(MARKER))
}

/// Add (or repoint) our hook for every event. Returns how many events changed.
pub fn add_hooks(settings: &mut Value, command: &str) -> anyhow::Result<usize> {
    let Some(root) = settings.as_object_mut() else {
        bail!("settings.json is not a JSON object");
    };
    let hooks = root
        .entry("hooks")
        .or_insert_with(|| Value::Object(Map::new()));
    let Some(hooks) = hooks.as_object_mut() else {
        bail!("\"hooks\" in settings.json is not an object");
    };
    let mut changed = 0;
    for event in EVENTS {
        let groups = hooks
            .entry(*event)
            .or_insert_with(|| Value::Array(Vec::new()));
        let Some(groups) = groups.as_array_mut() else {
            bail!("\"hooks.{event}\" in settings.json is not a list");
        };
        let mut found = false;
        for group in groups.iter_mut() {
            let Some(list) = group.get_mut("hooks").and_then(Value::as_array_mut) else {
                continue;
            };
            for hook in list.iter_mut().filter(|h| is_ours(h)) {
                found = true;
                if hook["command"] != command {
                    hook["command"] = json!(command);
                    changed += 1;
                }
            }
        }
        if !found {
            groups.push(json!({ "hooks": [{ "type": "command", "command": command }] }));
            changed += 1;
        }
    }
    Ok(changed)
}

/// Remove our hooks, and any groups/events left empty by that.
pub fn remove_hooks(settings: &mut Value) -> usize {
    let Some(hooks) = settings.get_mut("hooks").and_then(Value::as_object_mut) else {
        return 0;
    };
    let mut removed = 0;
    for groups in hooks.values_mut() {
        let Some(groups) = groups.as_array_mut() else {
            continue;
        };
        for group in groups.iter_mut() {
            if let Some(list) = group.get_mut("hooks").and_then(Value::as_array_mut) {
                let before = list.len();
                list.retain(|h| !is_ours(h));
                removed += before - list.len();
            }
        }
        groups.retain(|g| {
            g.get("hooks")
                .and_then(Value::as_array)
                .is_none_or(|l| !l.is_empty())
        });
    }
    hooks.retain(|_, g| g.as_array().is_none_or(|a| !a.is_empty()));
    removed
}

/// `~/.claude/settings.json`, honouring `CLAUDE_CONFIG_DIR`; symlinks resolved
/// so we edit the real file and keep the link.
fn settings_path() -> anyhow::Result<PathBuf> {
    let dir = match std::env::var_os("CLAUDE_CONFIG_DIR") {
        Some(d) if !d.is_empty() => PathBuf::from(d),
        _ => dirs::home_dir()
            .context("no home directory")?
            .join(".claude"),
    };
    let path = dir.join("settings.json");
    Ok(std::fs::canonicalize(&path).unwrap_or(path))
}

/// Where the installed copy of hex-hook lives, so the hook outlives build dirs.
fn install_dir() -> anyhow::Result<PathBuf> {
    if cfg!(windows) {
        Ok(dirs::data_local_dir()
            .context("no local data directory")?
            .join("hex")
            .join("bin"))
    } else {
        Ok(dirs::home_dir()
            .context("no home directory")?
            .join(".local")
            .join("bin"))
    }
}

fn read(path: &Path) -> anyhow::Result<Value> {
    match std::fs::read(path) {
        Ok(bytes) if bytes.iter().all(u8::is_ascii_whitespace) => Ok(json!({})),
        Ok(bytes) => serde_json::from_slice(&bytes)
            .with_context(|| format!("{} is not valid JSON; not touching it", path.display())),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(json!({})),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

/// Keep the original once, then write via a temp file and rename.
fn write(path: &Path, settings: &Value) -> anyhow::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let backup = path.with_extension("json.hex-backup");
    if path.exists() && !backup.exists() {
        std::fs::copy(path, &backup)
            .with_context(|| format!("backing up to {}", backup.display()))?;
        println!("Backed up the original to {}", backup.display());
    }
    let tmp = path.with_extension("json.hex-tmp");
    let mut text = serde_json::to_string_pretty(settings)?;
    text.push('\n');
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

pub fn install() -> anyhow::Result<()> {
    let exe = std::env::current_exe()?.canonicalize()?;
    let dir = install_dir()?;
    let target = dir.join(exe.file_name().context("odd executable path")?);
    if exe != target.canonicalize().unwrap_or_else(|_| target.clone()) {
        std::fs::create_dir_all(&dir)?;
        // Copy to a temp name first: the old copy may be running right now.
        let tmp = target.with_extension("hex-new");
        std::fs::copy(&exe, &tmp).with_context(|| format!("copying to {}", dir.display()))?;
        std::fs::rename(&tmp, &target)?;
        println!("Installed {}", target.display());
    }

    let path = settings_path()?;
    let mut settings = read(&path)?;
    let command = command_for(&target);
    let changed = add_hooks(&mut settings, &command)?;
    if changed == 0 {
        println!("Claude Code hooks already point at {command}; nothing to do.");
        return Ok(());
    }
    write(&path, &settings)?;
    println!(
        "Registered hex-hook for {} in {}.\nSessions started from now on report their state to hex.",
        EVENTS.join(", "),
        path.display()
    );
    Ok(())
}

pub fn uninstall() -> anyhow::Result<()> {
    let path = settings_path()?;
    let mut settings = read(&path)?;
    let removed = remove_hooks(&mut settings);
    if removed == 0 {
        println!("No hex-hook entries in {}.", path.display());
        return Ok(());
    }
    write(&path, &settings)?;
    println!(
        "Removed {removed} hex-hook entries from {}.",
        path.display()
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn existing() -> Value {
        json!({
            "model": "opus",
            "hooks": {
                "PreToolUse": [{
                    "matcher": "Bash",
                    "hooks": [{ "type": "command", "command": "check-sql" }]
                }]
            }
        })
    }

    #[test]
    fn install_keeps_other_hooks_and_is_idempotent() {
        let mut s = existing();
        assert_eq!(
            add_hooks(&mut s, "/h/.local/bin/hex-hook").unwrap(),
            EVENTS.len()
        );
        let pre = s["hooks"]["PreToolUse"].as_array().unwrap();
        assert_eq!(pre.len(), 2);
        assert_eq!(pre[0]["hooks"][0]["command"], "check-sql");
        assert_eq!(pre[1]["hooks"][0]["command"], "/h/.local/bin/hex-hook");
        assert_eq!(s["model"], "opus");

        assert_eq!(add_hooks(&mut s, "/h/.local/bin/hex-hook").unwrap(), 0);
        // A moved binary gets repointed rather than duplicated.
        assert_eq!(add_hooks(&mut s, "/other/hex-hook").unwrap(), EVENTS.len());
        assert_eq!(s["hooks"]["Stop"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn the_command_is_quoted_only_when_a_shell_would_misread_the_path() {
        // The usual paths are left exactly as they are.
        assert_eq!(
            command_for(Path::new("/home/jane/.local/bin/hex-hook")),
            "/home/jane/.local/bin/hex-hook"
        );
        assert_eq!(
            command_for(Path::new(
                "C:\\Users\\jane\\AppData\\Local\\hex\\bin\\hex-hook.exe"
            )),
            "C:\\Users\\jane\\AppData\\Local\\hex\\bin\\hex-hook.exe"
        );
        // A space (or anything else a shell reads) is quoted.
        let spaced = command_for(Path::new("/home/jane doe/bin/hex-hook"));
        let quote = if cfg!(windows) { '"' } else { '\'' };
        assert_eq!(spaced, format!("{quote}/home/jane doe/bin/hex-hook{quote}"));
        if !cfg!(windows) {
            assert_eq!(
                command_for(Path::new("/h/it's $HOME/hex-hook")),
                "'/h/it'\\''s $HOME/hex-hook'"
            );
        }
    }

    #[test]
    fn a_quoted_command_is_still_ours_and_replaces_an_unquoted_one() {
        let mut s = existing();
        add_hooks(&mut s, "/home/jane doe/bin/hex-hook").unwrap();
        // The old, unquoted registration is repointed, not duplicated.
        let quoted = command_for(Path::new("/home/jane doe/bin/hex-hook"));
        assert_eq!(add_hooks(&mut s, &quoted).unwrap(), EVENTS.len());
        assert_eq!(s["hooks"]["Stop"].as_array().unwrap().len(), 1);
        assert_eq!(
            s["hooks"]["Stop"][0]["hooks"][0]["command"],
            quoted.as_str()
        );
        // And uninstall still finds it.
        assert_eq!(remove_hooks(&mut s), EVENTS.len());
    }

    #[test]
    fn uninstall_removes_only_ours() {
        let mut s = existing();
        add_hooks(&mut s, "hex-hook").unwrap();
        assert_eq!(remove_hooks(&mut s), EVENTS.len());
        assert_eq!(s, existing());
    }

    #[test]
    fn refuses_odd_shapes() {
        assert!(add_hooks(&mut json!([]), "hex-hook").is_err());
        assert!(add_hooks(&mut json!({"hooks": {"Stop": {}}}), "hex-hook").is_err());
    }
}
