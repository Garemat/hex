//! Desktop integration for terminal links and copy/paste: opening URLs and
//! files, revealing files, the clipboard, and checking which path-like text
//! in a terminal names a real file.
//!
//! These are Rust commands (not the plugins' JS APIs) so the frontend needs
//! no broad filesystem scopes: it can only open what it asks for here.

use std::path::{Path, PathBuf};
use tauri::AppHandle;
use tauri_plugin_clipboard_manager::ClipboardExt;
use tauri_plugin_opener::OpenerExt;

type CmdResult<T> = Result<T, String>;

const URL_SCHEMES: &[&str] = &["http://", "https://", "mailto:", "file://"];

#[tauri::command]
pub fn open_url(app: AppHandle, url: String) -> CmdResult<()> {
    let lower = url.to_ascii_lowercase();
    if !URL_SCHEMES.iter().any(|s| lower.starts_with(s)) {
        return Err(format!("not opening {url}: only web, mail and file links"));
    }
    app.opener()
        .open_url(url, None::<&str>)
        .map_err(|e| e.to_string())
}

/// Open a file with its default app, or a folder in the file manager.
#[tauri::command]
pub fn open_path(app: AppHandle, path: String) -> CmdResult<()> {
    app.opener()
        .open_path(path, None::<&str>)
        .map_err(|e| e.to_string())
}

/// Show the file selected in the file manager.
#[tauri::command]
pub fn reveal_path(app: AppHandle, path: String) -> CmdResult<()> {
    app.opener()
        .reveal_item_in_dir(path)
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn clipboard_read(app: AppHandle) -> CmdResult<String> {
    app.clipboard().read_text().map_err(|e| e.to_string())
}

#[tauri::command]
pub fn clipboard_write(app: AppHandle, text: String) -> CmdResult<()> {
    app.clipboard().write_text(text).map_err(|e| e.to_string())
}

/// For each candidate (as written in the terminal, e.g. `src/x.rs:12`), the
/// absolute path it names if that exists. Relative paths resolve against `base`.
#[tauri::command]
pub async fn resolve_paths(base: Option<String>, candidates: Vec<String>) -> Vec<Option<String>> {
    let home = dirs::home_dir();
    let base = base.map(PathBuf::from);
    candidates
        .iter()
        .map(|c| {
            resolve(base.as_deref(), home.as_deref(), c).map(|p| p.to_string_lossy().into_owned())
        })
        .collect()
}

fn resolve(base: Option<&Path>, home: Option<&Path>, candidate: &str) -> Option<PathBuf> {
    let text = strip_position(candidate);
    let path = if text == "~" {
        home?.to_path_buf()
    } else if let Some(rest) = text.strip_prefix("~/") {
        home?.join(rest)
    } else {
        let p = PathBuf::from(text);
        if p.is_absolute() { p } else { base?.join(p) }
    };
    path.exists().then_some(path)
}

/// `file.rs:12:4` → `file.rs`.
fn strip_position(s: &str) -> &str {
    let mut s = s;
    for _ in 0..2 {
        match s.rsplit_once(':') {
            Some((head, tail)) if !tail.is_empty() && tail.bytes().all(|b| b.is_ascii_digit()) => {
                s = head
            }
            _ => break,
        }
    }
    s
}

/// End a process by id (used to stop an old hexd that predates `Shutdown`).
pub fn end_process(pid: u32) -> Result<(), String> {
    #[cfg(unix)]
    let status = std::process::Command::new("kill")
        .arg(pid.to_string())
        .status();
    #[cfg(windows)]
    let status = std::process::Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/F"])
        .status();
    match status {
        Ok(s) if s.success() => Ok(()),
        Ok(_) => Err(format!("couldn't stop process {pid}")),
        Err(e) => Err(e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_relative_home_and_positions() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        std::fs::create_dir(base.join("src")).unwrap();
        std::fs::write(base.join("src/main.rs"), "").unwrap();

        let home = Some(base);
        assert_eq!(
            resolve(Some(base), home, "src/main.rs:12:4"),
            Some(base.join("src/main.rs"))
        );
        assert_eq!(resolve(Some(base), home, "./src"), Some(base.join("./src")));
        assert_eq!(
            resolve(None, home, "~/src/main.rs"),
            Some(base.join("src/main.rs"))
        );
        let abs = base.join("src/main.rs");
        assert_eq!(
            resolve(None, None, abs.to_str().unwrap()),
            Some(abs.clone())
        );
        assert_eq!(resolve(Some(base), home, "src/missing.rs"), None);
        assert_eq!(resolve(None, home, "src/main.rs"), None);
    }

    #[test]
    fn strips_line_and_column() {
        assert_eq!(strip_position("a.rs:1:2"), "a.rs");
        assert_eq!(strip_position("a.rs:10"), "a.rs");
        assert_eq!(strip_position("C:"), "C:");
        assert_eq!(strip_position("a.rs"), "a.rs");
    }
}
