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

/// Open `target` (a URL or a path) with the system's handler for it.
///
/// From an AppImage the plugin would run `xdg-open` with the AppImage's
/// library paths, which break the system's own tools (a Flatpak browser's
/// `flatpak run` dies with a symbol lookup error), so there we run it
/// ourselves with that environment removed.
fn open_with_system(app: &AppHandle, target: String, url: bool) -> CmdResult<()> {
    #[cfg(target_os = "linux")]
    if std::env::var_os("APPDIR").is_some() {
        use std::process::{Command, Stdio};
        let mut cmd = Command::new("xdg-open");
        hex_protocol::appimage::clean_command(&mut cmd);
        let mut child = cmd
            .arg(&target)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("couldn't run xdg-open: {e}"))?;
        std::thread::spawn(move || {
            let _ = child.wait();
        });
        return Ok(());
    }
    if url {
        app.opener().open_url(target, None::<&str>)
    } else {
        app.opener().open_path(target, None::<&str>)
    }
    .map_err(|e| e.to_string())
}

/// Links hex opens in the system's browser or mail app. Not `file://`: a
/// local file link from a terminal is turned into a path and goes through
/// [`open_path`], and one naming another computer (`file://host/share`, a
/// UNC path on Windows: an SMB connection that leaks the user's NTLM hash)
/// isn't opened at all.
const URL_SCHEMES: &[&str] = &["http://", "https://", "mailto:"];

fn allowed_url(url: &str) -> bool {
    let lower = url.to_ascii_lowercase();
    URL_SCHEMES.iter().any(|s| lower.starts_with(s))
}

#[tauri::command]
pub fn open_url(app: AppHandle, url: String) -> CmdResult<()> {
    if !allowed_url(&url) {
        return Err(format!("not opening {url}: only web and mail links"));
    }
    open_with_system(&app, url, true)
}

/// A path on another computer or a device, which this machine would connect
/// to just to look at it (`//host/share/x`, `\\host\share`, `\\?\`,
/// `\\.\`). Output in a terminal is anyone's text, so it can't be allowed
/// to name one, not even to check that it exists.
fn is_remote_path(path: &str) -> bool {
    path.replace('\\', "/").starts_with("//")
}

/// Extensions the system runs or installs when asked to open them.
const PROGRAM_EXTENSIONS: &[&str] = &[
    "exe",
    "com",
    "bat",
    "cmd",
    "ps1",
    "psm1",
    "vbs",
    "vbe",
    "wsf",
    "wsh",
    "hta",
    "scr",
    "msi",
    "msp",
    "msc",
    "reg",
    "lnk",
    "jar",
    "cpl",
    "gadget",
    "appref-ms",
    "desktop",
    "sh",
    "bash",
    "zsh",
    "fish",
    "command",
    "tool",
    "run",
    "bin",
    "appimage",
    "app",
    "pkg",
    "mpkg",
    "scpt",
    "workflow",
    "action",
];

/// Why hex won't open `path` with its default handler: opening a program
/// runs it, and the link that led here came from terminal output.
fn program_reason(path: &Path) -> Option<String> {
    let ext = path.extension()?.to_string_lossy().to_ascii_lowercase();
    PROGRAM_EXTENSIONS
        .contains(&ext.as_str())
        .then(|| format!("a .{ext} file is a program"))
}

#[cfg(unix)]
fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_executable_file(_: &Path) -> bool {
    false
}

/// Open a file with its default app, or a folder in the file manager. Not a
/// program (it would run) and not on another computer; those can be shown in
/// the file manager instead.
#[tauri::command]
pub fn open_path(app: AppHandle, path: String) -> CmdResult<()> {
    if is_remote_path(&path) {
        return Err(format!(
            "not opening {path}: it is on another computer or a device"
        ));
    }
    let p = Path::new(&path);
    if let Some(why) = program_reason(p)
        .or_else(|| is_executable_file(p).then(|| "it has the executable permission".to_owned()))
    {
        return Err(format!(
            "not opening {path}: {why}, and opening it would run it. Use Show in folder instead"
        ));
    }
    open_with_system(&app, path, false)
}

/// Show the file selected in the file manager.
#[tauri::command]
pub fn reveal_path(app: AppHandle, path: String) -> CmdResult<()> {
    if is_remote_path(&path) {
        return Err(format!(
            "not opening {path}: it is on another computer or a device"
        ));
    }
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
    // Checking that a path exists connects to its host: never for text a
    // program printed that names another computer.
    if is_remote_path(text) {
        return None;
    }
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
    fn only_web_and_mail_urls_are_opened() {
        for ok in ["https://example.com", "HTTP://x.dev/a", "mailto:a@b.c"] {
            assert!(allowed_url(ok), "{ok}");
        }
        for bad in [
            "file:///home/me/a.md",
            "file://host/share/x.exe",
            "ssh://host",
            "vscode://file/x",
            "javascript:alert(1)",
            "smb://host/share",
            "/etc/passwd",
        ] {
            assert!(!allowed_url(bad), "{bad}");
        }
    }

    #[test]
    fn paths_on_other_computers_are_recognised_whatever_the_slashes() {
        for remote in [
            "//host/share/x.txt",
            "\\\\host\\share\\x.txt",
            "\\\\?\\C:\\x",
            "\\\\.\\pipe\\x",
            // Windows reads a slash then a backslash as UNC too.
            "/\\host/share",
        ] {
            assert!(is_remote_path(remote), "{remote}");
        }
        for local in [
            "/home/me/x",
            "C:\\code\\x",
            "src/a.rs",
            "~/x",
            "./x//y",
            "a//b",
        ] {
            assert!(!is_remote_path(local), "{local}");
        }
    }

    #[test]
    fn text_naming_another_computer_is_not_even_looked_up() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path();
        assert_eq!(resolve(Some(base), None, "//host/share/x.rs:3"), None);
        assert_eq!(resolve(Some(base), None, "\\\\host\\share\\x"), None);
    }

    #[test]
    fn programs_are_not_opened_but_documents_and_folders_are() {
        for prog in [
            "run.exe",
            "a/b.BAT",
            "x.ps1",
            "deploy.sh",
            "x.desktop",
            "x.lnk",
            "Hex.AppImage",
            "Hex.app",
            "a.command",
            "x.jar",
            "x.msi",
            "x.hta",
            "x.scpt",
        ] {
            assert!(program_reason(Path::new(prog)).is_some(), "{prog}");
        }
        for doc in [
            "README.md",
            "a/b.rs",
            "notes.txt",
            "pic.png",
            "doc.pdf",
            "src",
            "Makefile",
        ] {
            assert!(program_reason(Path::new(doc)).is_none(), "{doc}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_file_with_the_executable_permission_counts_as_a_program() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let plain = dir.path().join("notes");
        let tool = dir.path().join("tool");
        std::fs::write(&plain, "x").unwrap();
        std::fs::write(&tool, "x").unwrap();
        std::fs::set_permissions(&plain, std::fs::Permissions::from_mode(0o644)).unwrap();
        std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(!is_executable_file(&plain));
        assert!(is_executable_file(&tool));
        // A folder is opened in the file manager, whatever its mode.
        assert!(!is_executable_file(dir.path()));
    }

    #[test]
    fn strips_line_and_column() {
        assert_eq!(strip_position("a.rs:1:2"), "a.rs");
        assert_eq!(strip_position("a.rs:10"), "a.rs");
        assert_eq!(strip_position("C:"), "C:");
        assert_eq!(strip_position("a.rs"), "a.rs");
    }
}
