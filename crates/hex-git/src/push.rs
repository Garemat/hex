//! Pushing a branch: one at a time per remote and branch (across
//! processes, so two worktrees of one repo don't race), the newest commit
//! when several wait, and never forced.

use crate::git::{Git, first_line};
use std::{fs::File, path::PathBuf, time::Duration};

/// How long a `git push` may take, pre-push hook included.
const PUSH_LIMIT: Duration = Duration::from_secs(20 * 60);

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

/// Push `branch`'s `commit` to its remote. After a commit, `newest`
/// pushes a newer commit on the branch instead, if one arrived while
/// waiting for another push; publishing pushes exactly what it checked.
/// `env` goes to git (e.g. [`ENV_CHECKED`]).
pub fn push(
    git: &Git,
    branch: &str,
    commit: &str,
    newest: bool,
    env: &[(&str, &str)],
) -> Result<Pushed, String> {
    push_as(git, branch, commit, newest, env, true)
}

/// [`push`], with the repo's hooks run (`verify`) or not: hex pushes for
/// a Docker sandbox from the host, where the hooks would run code the
/// sandbox could have changed (docs/SANDBOX.md).
pub fn push_as(
    git: &Git,
    branch: &str,
    commit: &str,
    newest: bool,
    env: &[(&str, &str)],
    verify: bool,
) -> Result<Pushed, String> {
    let Some(remote) = git.push_remote(branch) else {
        return Ok(Pushed::Skipped("no remote".into()));
    };
    // One push per remote branch at a time; without a lock (an odd
    // filesystem) pushes still work, just unserialised.
    let lock = lock_path(git, &remote, branch).and_then(|p| File::create(p).ok());
    if let Some(f) = &lock {
        let _ = f.lock();
    }
    let tip = if newest {
        git.ok(&[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/heads/{branch}"),
        ])
        .filter(|t| t != commit && git.is_ancestor(commit, t))
        .unwrap_or_else(|| commit.to_owned())
    } else {
        commit.to_owned()
    };
    // Always ask the remote: a tracking ref can be stale. A push of what's
    // already there costs one round trip.
    let refspec = format!("{tip}:refs/heads/{branch}");
    let mut args = vec!["push", "--quiet", "--porcelain"];
    if !verify {
        args.push("--no-verify");
    }
    args.extend([remote.as_str(), refspec.as_str()]);
    let mut cmd = git.cmd(&args);
    for (k, v) in env {
        cmd.env(k, v);
    }
    // Long enough for a pre-push hook (a full test run), short enough that a
    // dead connection or a prompt doesn't leave the work "publishing" for good.
    let out = crate::exec::output_within(&mut cmd, PUSH_LIMIT).map_err(|e| {
        if e.kind() == std::io::ErrorKind::TimedOut {
            format!("git push {e}")
        } else {
            format!("couldn't run git push: {e}")
        }
    })?;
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
            push(&git, "feat/x", "abc", true, &[]).unwrap(),
            Pushed::Skipped("no remote".into())
        );
        git.run(&["remote", "add", "origin", &remote.path().to_string_lossy()])
            .unwrap();
        let first = commit(dir.path(), "a");
        let second = commit(dir.path(), "b");
        // Pushing the older commit sends the branch's newer tip.
        let done = push(&git, "feat/x", &first, true, &[]).unwrap();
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
        let err = push(&git, "feat/x", &other, false, &[]).unwrap_err();
        assert!(err.contains("force-with-lease"), "{err}");
    }
}
