//! Updates. hex checks its GitHub releases (Tauri's updater, with releases
//! signed by hex's key) and either installs the new version itself or, when
//! a package manager owns the install, says which command updates it:
//!
//! - AppImage, macOS app from the .dmg, Windows installer (and winget, which
//!   runs the same installer): installed here, then hex restarts.
//! - Homebrew (macOS or Linux): `brew upgrade --cask hex`.
//! - deb or rpm: download it from the release page.
//!
//! After installing, the next window to start replaces hexd with the new
//! build's (sessions come back), so the two stay in step.

use serde::Serialize;
use std::path::PathBuf;
use tauri::AppHandle;
use tauri_plugin_updater::UpdaterExt;

const RELEASES: &str = "https://github.com/Garemat/hex/releases/latest";

#[derive(Debug, Serialize)]
pub struct Available {
    pub version: String,
    /// The release notes.
    pub notes: Option<String>,
    pub how: How,
}

/// How this install gets the new version.
#[derive(Debug, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum How {
    /// hex installs it and restarts.
    Install,
    /// A package manager updates it: run this.
    Command { command: String },
    /// Download it yourself from here.
    Download { url: String },
}

fn how() -> How {
    let exe = std::env::current_exe().unwrap_or_default();
    let appimage = std::env::var_os("APPIMAGE").is_some();
    how_for(&exe.to_string_lossy(), appimage, cfg!(target_os = "linux"))
}

fn how_for(exe: &str, appimage: bool, linux: bool) -> How {
    if exe.contains("/Caskroom/") || brew_app(exe) {
        How::Command {
            command: "brew upgrade --cask hex".into(),
        }
    } else if linux && !appimage {
        How::Download {
            url: RELEASES.into(),
        }
    } else {
        How::Install
    }
}

/// Homebrew moves a cask's macOS app to /Applications and keeps its record
/// in the Caskroom.
fn brew_app(exe: &str) -> bool {
    cfg!(target_os = "macos")
        && exe.starts_with("/Applications/hex.app/")
        && ["/opt/homebrew/Caskroom/hex", "/usr/local/Caskroom/hex"]
            .iter()
            .any(|p| std::path::Path::new(p).exists())
}

/// A newer release, if there is one. Dev builds never update.
#[tauri::command]
pub async fn update_check(app: AppHandle) -> Result<Option<Available>, String> {
    if cfg!(debug_assertions) {
        return Ok(None);
    }
    let update = app
        .updater()
        .map_err(|e| e.to_string())?
        .check()
        .await
        .map_err(|e| e.to_string())?;
    Ok(update.map(|u| Available {
        version: u.version,
        notes: u.body,
        how: how(),
    }))
}

/// Download, check the signature, install, and restart hex.
#[tauri::command]
pub async fn update_install(app: AppHandle) -> Result<(), String> {
    if how() != How::Install {
        return Err("this copy of hex is updated by its package manager".into());
    }
    let update = app
        .updater()
        .map_err(|e| e.to_string())?
        .check()
        .await
        .map_err(|e| e.to_string())?
        .ok_or("hex is already up to date")?;
    // Windows' installer closes hex itself: leave the note first.
    if let Some(m) = marker() {
        let _ = std::fs::write(m, &update.version);
    }
    update
        .download_and_install(|_, _| {}, || {})
        .await
        .map_err(|e| e.to_string())?;
    app.restart();
}

/// Whether hex was just updated (once): then hexd should follow.
#[tauri::command]
pub fn take_updated() -> bool {
    marker().is_some_and(|m| std::fs::remove_file(m).is_ok())
}

fn marker() -> Option<PathBuf> {
    let dir = dirs::data_local_dir()?.join(hex_protocol::profile::named("hex"));
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir.join("updated"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn package_managers_keep_their_installs() {
        let brew = How::Command {
            command: "brew upgrade --cask hex".into(),
        };
        assert_eq!(
            how_for(
                "/home/linuxbrew/.linuxbrew/Caskroom/hex/0.2.1/squashfs-root/usr/bin/hex",
                false,
                true
            ),
            brew
        );
        assert_eq!(
            how_for("/tmp/.mount_hexAb/usr/bin/hex", true, true),
            How::Install
        );
        assert!(matches!(
            how_for("/usr/bin/hex", false, true),
            How::Download { .. }
        ));
        assert_eq!(
            how_for(r"C:\Users\me\AppData\Local\hex\hex.exe", false, false),
            How::Install
        );
    }
}
