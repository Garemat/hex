//! Pushing a branch: one at a time per remote and branch (across
//! processes, so two worktrees of one repo don't race), the newest commit
//! when several wait, and never forced.

use crate::git::{Git, first_line};
use std::{fs::File, path::PathBuf};

/// Set by whoever already ran the push checks on a commit (publishing),
/// so the pre-push hook doesn't run them again.
pub const ENV_CHECKED: &str = "HEX_GIT_CHECKED";

#[derive(Debug, PartialEq, Eq)]
pub enum Pushed {
    /// Pushed (or it was already there).
    Done { branch: String, commit: String },
    /// Not pushed, and that's fine (no remote, protected branch, …).
    Skipped(String),
}

fn lock_path(git: &Git, remote: &str, branch: &str) -> Option<PathBuf> {
    let dir = git.common_dir()?;
    let slug: String = format!("{remote}-{branch}")
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    Some(dir.join(format!("hex-push-{slug}.lock")))
}

/// Why a push failed, in one line, with what to do about it.
fn explain(stderr: &str) -> String {
    let hex: Vec<&str> = stderr
        .lines()
        .filter(|l| l.trim_start().starts_with("hex:") || l.trim_start().starts_with('✗'))
        .collect();
    if !hex.is_empty() {
        // Our own pre-push checks failed: show what they said.
        return stderr
            .lines()
            .skip_while(|l| !l.trim_start().starts_with("hex:"))
            .take_while(|l| !l.starts_with("error: failed to push"))
            .collect::<Vec<_>>()
            .join("\n");
    }
    if stderr.contains("[rejected]")
        || stderr.contains("non-fast-forward")
        || stderr.contains("fetch first")
    {
        return "the remote has commits this branch doesn't; pull or rebase, then push (if you rebased on purpose, run git push --force-with-lease yourself)".into();
    }
    if stderr.contains("hook declined") {
        return "the repo's pre-push hook refused it".into();
    }
    if stderr.contains("terminal prompts disabled")
        || stderr.contains("Authentication failed")
        || stderr.contains("could not read Username")
    {
        return "git needs a login for this remote; check the repo's profile in hex".into();
    }
    first_line(stderr).to_owned()
}

/// Push `branch`'s `commit` (or a newer commit on the branch, if one
/// arrived while waiting) to its remote. `env` goes to git (e.g.
/// [`ENV_CHECKED`]).
pub fn push(git: &Git, branch: &str, commit: &str, env: &[(&str, &str)]) -> Result<Pushed, String> {
    let Some(remote) = git.push_remote(branch) else {
        return Ok(Pushed::Skipped("no remote".into()));
    };
    let lock = lock_path(git, &remote, branch).and_then(|p| File::create(p).ok());
    if let Some(f) = &lock {
        let _ = f.lock();
    }
    // Waiting may have let a newer commit land on the branch: push that.
    let tip = git
        .ok(&[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}"),
        ])
        .filter(|t| t != commit && git.is_ancestor(commit, t))
        .unwrap_or_else(|| commit.to_owned());
    // Already there (someone else pushed it while we waited).
    let tracking = format!("refs/remotes/{remote}/{branch}");
    if let Some(remote_tip) = git.ok(&["rev-parse", "--verify", "--quiet", &tracking])
        && (remote_tip == tip || git.is_ancestor(&tip, &remote_tip))
    {
        return Ok(Pushed::Done {
            branch: branch.to_owned(),
            commit: tip,
        });
    }
    let refspec = format!("{tip}:refs/heads/{branch}");
    let mut cmd = git.cmd(&["push", "--quiet", "--porcelain", &remote, &refspec]);
    for (k, v) in env {
        cmd.env(k, v);
    }
    let out = cmd
        .output()
        .map_err(|e| format!("couldn't run git push: {e}"))?;
    drop(lock);
    if !out.status.success() {
        // --porcelain puts the rejected line on stdout; hooks write to stderr.
        return Err(explain(&format!(
            "{}\n{}",
            String::from_utf8_lossy(&out.stderr),
            String::from_utf8_lossy(&out.stdout)
        )));
    }
    // A first push: track the remote branch, as `push -u` would.
    if git.config(&format!("branch.{branch}.remote")).is_none() {
        let _ = git.run(&[
            "config",
            "--local",
            &format!("branch.{branch}.remote"),
            &remote,
        ]);
        let _ = git.run(&[
            "config",
            "--local",
            &format!("branch.{branch}.merge"),
            &format!("refs/heads/{branch}"),
        ]);
    }
    Ok(Pushed::Done {
        branch: branch.to_owned(),
        commit: tip,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::test_repo;
    use std::process::Command;

    fn commit(dir: &std::path::Path, file: &str) -> String {
        std::fs::write(dir.join(file), file).unwrap();
        let git = Git::at(dir);
        git.run(&["add", file]).unwrap();
        git.run(&["commit", "--quiet", "--no-verify", "-m", "test: x"])
            .unwrap();
        git.head().unwrap()
    }

    #[test]
    fn pushes_track_and_coalesce() {
        let remote = tempfile::tempdir().unwrap();
        let out = Command::new("git")
            .args(["init", "--quiet", "--bare", "--template="])
            .arg(remote.path())
            .output()
            .unwrap();
        assert!(out.status.success());
        let dir = tempfile::tempdir().unwrap();
        let git = test_repo(dir.path());
        assert_eq!(
            push(&git, "feat/x", "abc", &[]).unwrap(),
            Pushed::Skipped("no remote".into())
        );
        git.run(&["remote", "add", "origin", &remote.path().to_string_lossy()])
            .unwrap();
        let first = commit(dir.path(), "a");
        let second = commit(dir.path(), "b");
        // Pushing the older commit sends the branch's newer tip.
        let done = push(&git, "feat/x", &first, &[]).unwrap();
        assert_eq!(
            done,
            Pushed::Done {
                branch: "feat/x".into(),
                commit: second.clone()
            }
        );
        assert_eq!(git.config("branch.feat/x.remote").unwrap(), "origin");
        let bare = Git::at(remote.path());
        assert_eq!(
            bare.ok(&["rev-parse", "refs/heads/feat/x"]).unwrap(),
            second
        );

        // A rewritten branch isn't forced.
        git.run(&["reset", "--quiet", "--hard", &first]).unwrap();
        let other = commit(dir.path(), "c");
        let err = push(&git, "feat/x", &other, &[]).unwrap_err();
        assert!(err.contains("force-with-lease"), "{err}");
    }
}
