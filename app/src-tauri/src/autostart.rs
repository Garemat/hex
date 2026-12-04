//! "Start at login": registers `hex --daemon`, which starts hexd (and so
//! brings sessions back) without opening a window.
//!
//! The entry runs the app rather than hexd directly because hexd's own path
//! isn't stable everywhere (inside an AppImage it changes every launch).
//! Linux uses XDG autostart, macOS a LaunchAgent, Windows the per-user Run key.

use serde::Serialize;
use std::path::PathBuf;

/// The flag that makes the app start hexd and exit.
pub const DAEMON_FLAG: &str = "--daemon";

#[derive(Debug, Serialize)]
pub struct Status {
    pub enabled: bool,
    /// What runs at login.
    pub command: String,
}

/// The app to launch at login: the AppImage file itself when running from
/// one, else this executable.
fn app_path() -> Result<PathBuf, String> {
    if let Some(appimage) = std::env::var_os("APPIMAGE") {
        return Ok(appimage.into());
    }
    std::env::current_exe().map_err(|e| e.to_string())
}

fn command() -> Result<String, String> {
    Ok(format!("\"{}\" {DAEMON_FLAG}", app_path()?.display()))
}

#[tauri::command]
pub fn autostart_status() -> Result<Status, String> {
    Ok(Status {
        enabled: platform::is_enabled(),
        command: command()?,
    })
}

#[tauri::command]
pub fn set_autostart(enabled: bool) -> Result<Status, String> {
    // The login entry is the usual hex's; a profile mustn't replace or
    // remove it.
    if let Some(p) = hex_protocol::profile::name() {
        return Err(format!(
            "Start at login is for the installed hex, not the {p} profile."
        ));
    }
    if enabled {
        platform::enable(&app_path()?)?;
    } else {
        platform::disable()?;
    }
    autostart_status()
}

#[cfg(target_os = "linux")]
mod platform {
    use super::DAEMON_FLAG;
    use std::path::{Path, PathBuf};

    fn entry() -> Option<PathBuf> {
        dirs::config_dir().map(|d| d.join("autostart/hex-daemon.desktop"))
    }

    /// Quote for a desktop entry's Exec key.
    pub(super) fn quote(path: &Path) -> String {
        let mut out = String::from("\"");
        for c in path.to_string_lossy().chars() {
            if matches!(c, '"' | '`' | '$' | '\\') {
                out.push('\\');
            }
            out.push(c);
        }
        out.push('"');
        out
    }

    pub fn is_enabled() -> bool {
        entry().is_some_and(|p| p.exists())
    }

    pub fn enable(app: &Path) -> Result<(), String> {
        let path = entry().ok_or("no config folder")?;
        std::fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
        let text = format!(
            "[Desktop Entry]\nType=Application\nName=hex sessions\nComment=Brings back your hex sessions after you log in\nExec={} {DAEMON_FLAG}\nTerminal=false\nNoDisplay=true\nX-GNOME-Autostart-enabled=true\n",
            quote(app)
        );
        std::fs::write(&path, text).map_err(|e| e.to_string())
    }

    pub fn disable() -> Result<(), String> {
        match entry() {
            Some(p) if p.exists() => std::fs::remove_file(p).map_err(|e| e.to_string()),
            _ => Ok(()),
        }
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::DAEMON_FLAG;
    use std::path::{Path, PathBuf};

    const LABEL: &str = "dev.garemat.hex.daemon";

    fn entry() -> Option<PathBuf> {
        dirs::home_dir().map(|h| h.join(format!("Library/LaunchAgents/{LABEL}.plist")))
    }

    fn xml(s: &str) -> String {
        s.replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;")
    }

    pub fn is_enabled() -> bool {
        entry().is_some_and(|p| p.exists())
    }

    pub fn enable(app: &Path) -> Result<(), String> {
        let path = entry().ok_or("no home folder")?;
        std::fs::create_dir_all(path.parent().unwrap()).map_err(|e| e.to_string())?;
        let text = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{LABEL}</string>
  <key>ProgramArguments</key>
  <array><string>{}</string><string>{DAEMON_FLAG}</string></array>
  <key>RunAtLoad</key><true/>
</dict>
</plist>
"#,
            xml(&app.to_string_lossy())
        );
        std::fs::write(&path, text).map_err(|e| e.to_string())
    }

    pub fn disable() -> Result<(), String> {
        match entry() {
            Some(p) if p.exists() => std::fs::remove_file(p).map_err(|e| e.to_string()),
            _ => Ok(()),
        }
    }
}

#[cfg(windows)]
mod platform {
    use super::DAEMON_FLAG;
    use std::{path::Path, process::Command};

    const KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\Run";
    const VALUE: &str = "hex-daemon";

    fn reg(args: &[&str]) -> Result<bool, String> {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        Command::new("reg")
            .args(args)
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map(|o| o.status.success())
            .map_err(|e| e.to_string())
    }

    pub fn is_enabled() -> bool {
        reg(&["query", KEY, "/v", VALUE]).unwrap_or(false)
    }

    pub fn enable(app: &Path) -> Result<(), String> {
        let data = format!("\"{}\" {DAEMON_FLAG}", app.display());
        match reg(&["add", KEY, "/v", VALUE, "/t", "REG_SZ", "/d", &data, "/f"])? {
            true => Ok(()),
            false => Err("couldn't write the Run registry key".into()),
        }
    }

    pub fn disable() -> Result<(), String> {
        if is_enabled() {
            reg(&["delete", KEY, "/v", VALUE, "/f"])?;
        }
        Ok(())
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    #[test]
    fn desktop_exec_quoting() {
        let q = super::platform::quote(std::path::Path::new("/a b/$x\"y"));
        assert_eq!(q, r#""/a b/\$x\"y""#);
    }
}
