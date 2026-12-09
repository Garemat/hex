//! Keep an AppImage's environment out of the things hex starts.
//!
//! An AppImage's launcher (`AppRun`) puts its own bundled libraries and tools
//! first on `LD_LIBRARY_PATH` and `PATH`, and sets `APPDIR` and a handful of
//! others (`GDK_PIXBUF_MODULE_FILE`, `GIO_EXTRA_MODULES`, …) for the GUI.
//! That is right for the GUI and wrong for everything it starts: `hexd`
//! outlives the AppImage's mount, and the agents and shells it spawns would
//! run the system's `git`, `curl` and `grep` against the AppImage's libraries
//! (and fail with symbol lookup errors).
//!
//! [`cleaned`] says what to change; callers apply it to a child's
//! environment, or, in hexd, to its own before any threads exist.

use std::{
    ffi::{OsStr, OsString},
    path::Path,
};

/// Set by `AppRun` alongside `APPDIR`, with nothing to do outside it.
const LAUNCHER_VARS: &[&str] = &["APPDIR", "APPIMAGE", "ARGV0", "OWD"];

/// How to undo the AppImage launcher's changes to `env`: each variable to
/// change, with its new value, or `None` to remove it. Empty when `env`
/// isn't an AppImage's (no `APPDIR`).
///
/// Any variable naming paths inside `APPDIR` loses those paths (entries of
/// `PATH`, `LD_LIBRARY_PATH`, `XDG_DATA_DIRS`, …) and is removed if none
/// remain, which also covers variables holding a single path.
pub fn cleaned(
    env: impl IntoIterator<Item = (OsString, OsString)>,
) -> Vec<(OsString, Option<OsString>)> {
    let env: Vec<_> = env.into_iter().collect();
    let Some(appdir) = env
        .iter()
        .find(|(k, _)| k == "APPDIR")
        .map(|(_, v)| v.clone())
        .filter(|v| !v.is_empty())
    else {
        return Vec::new();
    };
    let appdir = Path::new(&appdir);

    let mut changes = Vec::new();
    for (k, v) in env {
        if LAUNCHER_VARS.iter().any(|n| k == OsStr::new(n)) {
            changes.push((k, None));
            continue;
        }
        let kept: Vec<_> = std::env::split_paths(&v)
            .filter(|p| !p.starts_with(appdir))
            .collect();
        if kept.len() == std::env::split_paths(&v).count() {
            continue;
        }
        let value = std::env::join_paths(kept).ok().filter(|v| !v.is_empty());
        changes.push((k, value));
    }
    changes
}

/// Apply [`cleaned`] to this process's environment.
///
/// # Safety
/// Must be called before any other threads are started (it calls
/// `set_var` and `remove_var`).
pub unsafe fn clean_process_env() {
    for (k, v) in cleaned(std::env::vars_os()) {
        // SAFETY: the caller guarantees no other threads are running.
        unsafe {
            match v {
                Some(v) => std::env::set_var(&k, v),
                None => std::env::remove_var(&k),
            }
        }
    }
}

/// Apply [`cleaned`] to a command about to start, from this process's
/// environment.
pub fn clean_command(cmd: &mut std::process::Command) {
    for (k, v) in cleaned(std::env::vars_os()) {
        match v {
            Some(v) => cmd.env(k, v),
            None => cmd.env_remove(k),
        };
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
        pairs.iter().map(|(k, v)| (k.into(), v.into())).collect()
    }

    fn changes(pairs: &[(&str, &str)]) -> Vec<(String, Option<String>)> {
        let mut out: Vec<_> = cleaned(env(pairs))
            .into_iter()
            .map(|(k, v)| {
                (
                    k.to_string_lossy().into_owned(),
                    v.map(|v| v.to_string_lossy().into_owned()),
                )
            })
            .collect();
        out.sort();
        out
    }

    #[test]
    fn leaves_a_normal_environment_alone() {
        assert!(changes(&[("PATH", "/usr/bin:/bin"), ("HOME", "/home/a")]).is_empty());
    }

    #[test]
    fn drops_the_launchers_own_variables() {
        let got = changes(&[
            ("APPDIR", "/tmp/.mount_hex"),
            ("APPIMAGE", "/home/a/hex.AppImage"),
            ("ARGV0", "hex"),
            ("OWD", "/home/a"),
            ("HOME", "/home/a"),
        ]);
        let names: Vec<_> = got.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(names, ["APPDIR", "APPIMAGE", "ARGV0", "OWD"]);
        assert!(got.iter().all(|(_, v)| v.is_none()));
    }

    #[test]
    fn strips_appdir_entries_from_path_lists() {
        let got = changes(&[
            ("APPDIR", "/tmp/.mount_hex"),
            ("PATH", "/tmp/.mount_hex/usr/bin:/usr/local/bin:/usr/bin"),
            ("LD_LIBRARY_PATH", "/tmp/.mount_hex/usr/lib:/opt/lib"),
        ]);
        assert!(got.contains(&("PATH".into(), Some("/usr/local/bin:/usr/bin".into()))));
        assert!(got.contains(&("LD_LIBRARY_PATH".into(), Some("/opt/lib".into()))));
    }

    #[test]
    fn removes_variables_left_empty() {
        let got = changes(&[
            ("APPDIR", "/tmp/.mount_hex"),
            (
                "LD_LIBRARY_PATH",
                "/tmp/.mount_hex/usr/lib:/tmp/.mount_hex/lib",
            ),
            (
                "GDK_PIXBUF_MODULE_FILE",
                "/tmp/.mount_hex/usr/lib/loaders.cache",
            ),
        ]);
        assert!(got.contains(&("LD_LIBRARY_PATH".into(), None)));
        assert!(got.contains(&("GDK_PIXBUF_MODULE_FILE".into(), None)));
    }

    #[test]
    fn matches_whole_path_components_only() {
        // `/tmp/.mount_hex2` is not inside `/tmp/.mount_hex`.
        let got = changes(&[
            ("APPDIR", "/tmp/.mount_hex"),
            ("PATH", "/tmp/.mount_hex2/bin:/usr/bin"),
        ]);
        assert!(!got.iter().any(|(k, _)| k == "PATH"));
    }
}
