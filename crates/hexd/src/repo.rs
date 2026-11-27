//! Which git repository (and branch) a directory belongs to.
//!
//! Linked worktrees resolve to the main clone they belong to, so every
//! worktree of a repo groups under one project in the GUI.

use hex_protocol::RepoInfo;
use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

/// `None` when `dir` isn't inside a git checkout (or git isn't installed).
pub fn detect(dir: &Path) -> Option<RepoInfo> {
    let out = git(
        dir,
        &[
            "rev-parse",
            "--path-format=absolute",
            "--show-toplevel",
            "--git-common-dir",
        ],
    )?;
    let mut lines = out.lines();
    let worktree = PathBuf::from(lines.next()?);
    let common = PathBuf::from(lines.next()?);
    // `<clone>/.git` for normal clones; a bare repo's common dir is the repo itself.
    let root = if common.file_name().is_some_and(|n| n == ".git") {
        common.parent()?.to_path_buf()
    } else {
        common
    };
    let name = root.file_name()?.to_string_lossy().into_owned();
    // symbolic-ref also works on an unborn branch, where rev-parse HEAD fails.
    let branch = git(dir, &["symbolic-ref", "--quiet", "--short", "HEAD"]);
    Some(RepoInfo {
        root,
        name,
        worktree,
        branch,
    })
}

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8(out.stdout).ok()?;
    let text = text.trim_end();
    (!text.is_empty()).then(|| text.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(dir: &Path, args: &[&str]) {
        let ok = Command::new("git")
            .arg("-C")
            .arg(dir)
            // Isolate from the user's global config (hooks, signing, identity).
            .args([
                "-c",
                "user.name=hex",
                "-c",
                "user.email=hex@example.invalid",
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success();
        assert!(ok, "git {args:?} failed");
    }

    #[test]
    fn worktrees_resolve_to_their_main_clone() {
        let tmp = tempfile::tempdir().unwrap();
        // Canonical: macOS tempdirs live behind a /var -> /private/var symlink.
        let base = tmp.path().canonicalize().unwrap();
        let main = base.join("proj");
        std::fs::create_dir(&main).unwrap();
        run(&main, &["init", "-q", "-b", "main"]);

        // Unborn branch: no commits yet.
        let info = detect(&main).unwrap();
        assert_eq!(info.branch.as_deref(), Some("main"));

        run(&main, &["commit", "-q", "--allow-empty", "-m", "init"]);
        run(
            &main,
            &["worktree", "add", "-q", "../feat-x", "-b", "feat/x"],
        );
        std::fs::create_dir(base.join("feat-x/sub")).unwrap();

        let info = detect(&base.join("feat-x/sub")).unwrap();
        assert_eq!(info.root, main);
        assert_eq!(info.name, "proj");
        assert_eq!(info.worktree, base.join("feat-x"));
        assert_eq!(info.branch.as_deref(), Some("feat/x"));

        assert!(detect(&base).is_none());
    }
}
