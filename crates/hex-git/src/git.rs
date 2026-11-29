//! Running git: in a hook (where git's own environment points at the right
//! repo and index) or in a folder from outside (where any inherited git
//! environment must be cleared first).

use anyhow::{Context, bail};
use std::{
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
};

/// The variables `git rev-parse --local-env-vars` lists: they tie a git
/// command to one repo, so they must not leak into a command meant for
/// another checkout.
pub const LOCAL_ENV: &[&str] = &[
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_CONFIG",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_OBJECT_DIRECTORY",
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_IMPLICIT_WORK_TREE",
    "GIT_GRAFT_FILE",
    "GIT_INDEX_FILE",
    "GIT_NO_REPLACE_OBJECTS",
    "GIT_REPLACE_REF_BASE",
    "GIT_PREFIX",
    "GIT_INTERNAL_SUPER_PREFIX",
    "GIT_SHALLOW_FILE",
    "GIT_COMMON_DIR",
];

/// The all-zero object id git uses for "no commit" (e.g. in pre-push).
pub fn is_zero(sha: &str) -> bool {
    !sha.is_empty() && sha.bytes().all(|b| b == b'0')
}

#[derive(Debug, Clone)]
pub struct Git {
    /// `None`: the current directory, with git's environment as inherited
    /// (a hook). `Some`: that folder, with git's environment cleared.
    dir: Option<PathBuf>,
}

impl Git {
    /// Inside a hook: same repo, same index, as git set them up.
    pub fn here() -> Self {
        Self { dir: None }
    }

    /// A checkout in `dir`, from outside it.
    pub fn at(dir: &Path) -> Self {
        Self {
            dir: Some(dir.to_path_buf()),
        }
    }

    pub fn dir(&self) -> PathBuf {
        match &self.dir {
            Some(d) => d.clone(),
            None => std::env::current_dir().unwrap_or_default(),
        }
    }

    pub fn cmd(&self, args: &[&str]) -> Command {
        let mut cmd = Command::new("git");
        if let Some(dir) = &self.dir {
            cmd.current_dir(dir);
            for var in LOCAL_ENV {
                cmd.env_remove(var);
            }
        }
        // Never stop to ask for a password: fail and say so instead.
        cmd.env("GIT_TERMINAL_PROMPT", "0");
        cmd.args(args).stdin(Stdio::null());
        cmd
    }

    pub fn output(&self, args: &[&str]) -> anyhow::Result<Output> {
        self.cmd(args)
            .output()
            .with_context(|| format!("running git {}", args.join(" ")))
    }

    /// stdout, trimmed; an error with git's message when it fails.
    pub fn run(&self, args: &[&str]) -> anyhow::Result<String> {
        let out = self.output(args)?;
        if !out.status.success() {
            let err = String::from_utf8_lossy(&out.stderr);
            let err = err.trim();
            bail!(
                "git {} failed{}{}",
                args.first().unwrap_or(&""),
                if err.is_empty() { "" } else { ": " },
                first_line(err)
            );
        }
        Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_owned())
    }

    /// stdout when it succeeds (and isn't empty).
    pub fn ok(&self, args: &[&str]) -> Option<String> {
        self.run(args).ok().filter(|s| !s.is_empty())
    }

    pub fn succeeds(&self, args: &[&str]) -> bool {
        self.output(args).is_ok_and(|o| o.status.success())
    }

    pub fn config(&self, key: &str) -> Option<String> {
        self.ok(&["config", "--get", key])
    }

    pub fn config_all(&self, key: &str) -> Vec<String> {
        self.ok(&["config", "--get-all", key])
            .map(|s| s.lines().map(str::to_owned).collect())
            .unwrap_or_default()
    }

    pub fn config_bool(&self, key: &str) -> Option<bool> {
        self.ok(&["config", "--type=bool", "--get", key])
            .map(|v| v == "true")
    }

    /// The repo's own (local) value only.
    pub fn local(&self, key: &str) -> Option<String> {
        self.ok(&["config", "--local", "--get", key])
    }

    /// The repo's own value, empty included.
    pub fn local_raw(&self, key: &str) -> Option<String> {
        let out = self.output(&["config", "--local", "--get", key]).ok()?;
        out.status.success().then(|| {
            let v = String::from_utf8_lossy(&out.stdout).into_owned();
            v.strip_suffix('\n').map(str::to_owned).unwrap_or(v)
        })
    }

    pub fn local_all(&self, key: &str) -> Vec<String> {
        self.ok(&["config", "--local", "--get-all", key])
            .map(|s| s.lines().map(str::to_owned).collect())
            .unwrap_or_default()
    }

    pub fn set_local(&self, key: &str, value: &str) -> anyhow::Result<()> {
        self.run(&["config", "--local", key, value]).map(drop)
    }

    pub fn add_local(&self, key: &str, value: &str) -> anyhow::Result<()> {
        self.run(&["config", "--local", "--add", key, value])
            .map(drop)
    }

    /// Remove every local value of `key` (fine if there were none).
    pub fn unset_local(&self, key: &str) {
        let _ = self.output(&["config", "--local", "--unset-all", key]);
    }

    pub fn remove_section(&self, section: &str) {
        let _ = self.output(&["config", "--local", "--remove-section", section]);
    }

    /// The repo's top folder.
    pub fn root(&self) -> Option<PathBuf> {
        self.ok(&["rev-parse", "--show-toplevel"])
            .map(PathBuf::from)
    }

    /// This checkout's git dir (a linked worktree has its own).
    pub fn git_dir(&self) -> Option<PathBuf> {
        let dir = self.ok(&["rev-parse", "--absolute-git-dir"])?;
        Some(PathBuf::from(dir))
    }

    /// The git dir every worktree of the repo shares.
    pub fn common_dir(&self) -> Option<PathBuf> {
        let dir = self.ok(&["rev-parse", "--git-common-dir"])?;
        let path = PathBuf::from(&dir);
        Some(if path.is_absolute() {
            path
        } else {
            self.dir().join(path)
        })
    }

    /// The branch checked out, or `None` on a detached HEAD.
    pub fn branch(&self) -> Option<String> {
        self.ok(&["symbolic-ref", "--quiet", "--short", "HEAD"])
    }

    pub fn head(&self) -> Option<String> {
        self.ok(&["rev-parse", "--verify", "--quiet", "HEAD"])
    }

    pub fn remotes(&self) -> Vec<String> {
        self.ok(&["remote"])
            .map(|s| s.lines().map(str::to_owned).collect())
            .unwrap_or_default()
    }

    pub fn remote_url(&self, remote: &str) -> Option<String> {
        self.config(&format!("remote.{remote}.url"))
    }

    /// The remote `branch` pushes to: its own, else `origin`, else the only one.
    pub fn push_remote(&self, branch: &str) -> Option<String> {
        if let Some(r) = self
            .config(&format!("branch.{branch}.pushRemote"))
            .or_else(|| self.config("remote.pushDefault"))
            .or_else(|| self.config(&format!("branch.{branch}.remote")))
            .filter(|r| r != ".")
        {
            return Some(r);
        }
        let remotes = self.remotes();
        if remotes.iter().any(|r| r == "origin") {
            return Some("origin".into());
        }
        (remotes.len() == 1).then(|| remotes[0].clone())
    }

    /// Something in progress that a push or check shouldn't run in the
    /// middle of: a rebase, merge, cherry-pick, revert or bisect.
    pub fn in_progress(&self) -> Option<&'static str> {
        let dir = self.git_dir()?;
        let has = |p: &str| dir.join(p).exists();
        if has("rebase-merge") || has("rebase-apply") {
            Some("a rebase")
        } else if has("MERGE_HEAD") {
            Some("a merge")
        } else if has("CHERRY_PICK_HEAD") || has("sequencer") {
            Some("a cherry-pick")
        } else if has("REVERT_HEAD") {
            Some("a revert")
        } else if has("BISECT_LOG") {
            Some("a bisect")
        } else {
            None
        }
    }

    pub fn is_ancestor(&self, a: &str, b: &str) -> bool {
        self.succeeds(&["merge-base", "--is-ancestor", a, b])
    }
}

/// Hooks set in git config arrived in git 2.54.
pub const CONFIG_HOOKS: (u32, u32) = (2, 54);

/// The installed git's (major, minor) version.
pub fn version() -> Option<(u32, u32)> {
    let out = Command::new("git").arg("--version").output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let v = text.split_whitespace().nth(2)?;
    let mut parts = v.split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts
        .next()?
        .trim_end_matches(|c: char| !c.is_ascii_digit())
        .parse()
        .ok()?;
    Some((major, minor))
}

/// Whether this git runs hooks set in config.
pub fn has_config_hooks() -> bool {
    version().is_some_and(|v| v >= CONFIG_HOOKS)
}

pub fn first_line(s: &str) -> &str {
    s.lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("")
}

/// A scratch repo for tests: no template hooks (the user's own would
/// push), committer set, signing off.
#[cfg(test)]
pub fn test_repo(dir: &Path) -> Git {
    let git = Git::at(dir);
    let run = |args: &[&str]| {
        let out = Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run(&["init", "--quiet", "--template=", "-b", "feat/x"]);
    run(&["config", "user.name", "Test"]);
    run(&["config", "user.email", "test@example.com"]);
    run(&["config", "commit.gpgsign", "false"]);
    git
}
