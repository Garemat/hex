//! Turning hex's git workflow on or off for a repo: hex's hooks go into
//! the repo's local config (`hook.hex-*`), beside whatever hooks the repo
//! has; old copies of the user's template hooks that did the same job are
//! moved aside; the matched profile is applied.

use crate::{git::Git, profile, settings::Settings};
use std::path::{Path, PathBuf};

pub const HOOKS: &[&str] = &[
    "pre-commit",
    "commit-msg",
    "prepare-commit-msg",
    "post-commit",
    "pre-push",
];

fn section(hook: &str) -> String {
    format!("hook.hex-{hook}")
}

/// Template hooks hex replaces: the user's old auto-push and
/// block-main hooks, recognised by what they say.
fn replaces(hook: &str, text: &str) -> bool {
    match hook {
        "post-commit" => text.contains("git push") && text.contains("hook: pushed"),
        "pre-commit" => {
            (text.contains("main") || text.contains("master"))
                && !text.contains("pre-commit run")
                && !text.contains("husky")
                && !text.contains("lefthook")
                && text.lines().count() < 40
                && (text.contains("Direct commits")
                    || text.contains("protected")
                    || text.contains("not allowed"))
        }
        _ => false,
    }
}

/// Whether `text` is the user's git template copy of `hook` (copied into
/// every repo at init) and that template does one of hex's jobs.
fn same_as_template(git: &Git, hook: &str, text: &str) -> bool {
    let Some(dir) = git.config("init.templateDir") else {
        return false;
    };
    let template = crate::settings::expand(&dir).join("hooks").join(hook);
    std::fs::read_to_string(template).is_ok_and(|t| t == text && replaces_loosely(hook, &t))
}

fn replaces_loosely(hook: &str, text: &str) -> bool {
    match hook {
        "post-commit" => text.contains("git push"),
        "pre-commit" => text.contains("main") || text.contains("master"),
        _ => false,
    }
}

/// Whether the repo's own post-commit hook pushes after each commit (the
/// user's template auto-push): hex does that job for a Docker sandbox,
/// where the hook doesn't run.
pub fn pushes_after_commit(git: &Git) -> bool {
    let Some(hooks) = git.ok(&["rev-parse", "--path-format=absolute", "--git-path", "hooks"])
    else {
        return false;
    };
    std::fs::read_to_string(Path::new(&hooks).join("post-commit"))
        .is_ok_and(|t| replaces_loosely("post-commit", &t))
}

#[derive(Debug, Default)]
pub struct Enabled {
    /// Old hooks moved aside (their new names).
    pub moved: Vec<PathBuf>,
    pub profile: Option<String>,
    pub notes: Vec<String>,
}

fn quote(path: &Path) -> String {
    let p = path.to_string_lossy();
    if cfg!(windows) {
        format!("\"{p}\"")
    } else {
        format!("'{}'", p.replace('\'', "'\\''"))
    }
}

/// Turn it on in the repo at `dir`, with hooks that run `bin`.
pub fn enable(dir: &Path, bin: &Path, settings: &Settings) -> anyhow::Result<Enabled> {
    if !crate::git::has_config_hooks() {
        let (a, b) = crate::git::CONFIG_HOOKS;
        let have = crate::git::version()
            .map(|(x, y)| format!("{x}.{y}"))
            .unwrap_or_else(|| "none found".into());
        anyhow::bail!(
            "hex's git workflow needs git {a}.{b} or newer (hooks set in config); this git is {have}"
        );
    }
    let git = Git::at(dir);
    let root = git
        .root()
        .ok_or_else(|| anyhow::anyhow!("{} isn't in a git repo", dir.display()))?;
    let git = Git::at(&root);
    let mut out = Enabled::default();
    for hook in HOOKS {
        let s = section(hook);
        git.set_local(&format!("{s}.event"), hook)?;
        git.set_local(
            &format!("{s}.command"),
            &format!("{} hook {hook}", quote(bin)),
        )?;
    }
    git.set_local("hex.workflow", "true")?;
    // Old template copies (the repo's .git/hooks; worktrees share it).
    if let Some(common) = git.common_dir() {
        for hook in ["pre-commit", "post-commit"] {
            let path = common.join("hooks").join(hook);
            if let Ok(text) = std::fs::read_to_string(&path)
                && (replaces(hook, &text) || same_as_template(&git, hook, &text))
            {
                let aside = path.with_file_name(format!("{hook}.hex-old"));
                if !aside.exists() && std::fs::rename(&path, &aside).is_ok() {
                    out.moved.push(aside);
                }
            }
        }
    }
    if let Some((name, p)) = profile::matched(settings, &git) {
        let applied = profile::apply(&git, settings, name, p);
        out.notes.extend(applied.notes);
        out.profile = Some(name.to_owned());
    }
    Ok(out)
}

/// Turn it off: hex's hooks and profile come out, moved hooks go back.
pub fn disable(dir: &Path) -> anyhow::Result<()> {
    let git = Git::at(dir);
    let root = git
        .root()
        .ok_or_else(|| anyhow::anyhow!("{} isn't in a git repo", dir.display()))?;
    let git = Git::at(&root);
    for hook in HOOKS {
        git.remove_section(&section(hook));
    }
    git.unset_local("hex.workflow");
    profile::clear(&git);
    if let Some(common) = git.common_dir() {
        for hook in ["pre-commit", "post-commit"] {
            let path = common.join("hooks").join(hook);
            let aside = path.with_file_name(format!("{hook}.hex-old"));
            if aside.exists() && !path.exists() {
                let _ = std::fs::rename(&aside, &path);
            }
        }
    }
    Ok(())
}

pub fn enabled(dir: &Path) -> bool {
    Git::at(dir).config_bool("hex.workflow") == Some(true)
}

/// Whether the hooks point at `bin` (it may have moved since).
pub fn points_at(dir: &Path, bin: &Path) -> bool {
    Git::at(dir)
        .local(&format!("{}.command", section("pre-commit")))
        .is_some_and(|c| c.starts_with(&quote(bin)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::test_repo;

    #[test]
    fn enabling_writes_config_hooks_and_moves_old_template_copies() {
        if !crate::git::has_config_hooks() {
            eprintln!("skipped: git is older than 2.54");
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let git = test_repo(dir.path());
        let hooks = git.common_dir().unwrap().join("hooks");
        std::fs::create_dir_all(&hooks).unwrap();
        let push = "#!/usr/bin/env bash\n# Auto-push\nif git push -u origin \"$b\"; then\n  echo \"hook: pushed $b to remote\"\nfi\n";
        std::fs::write(hooks.join("post-commit"), push).unwrap();
        std::fs::write(
            hooks.join("pre-commit"),
            "#!/bin/sh\nnpx lefthook run pre-commit\n",
        )
        .unwrap();
        let bin = Path::new("/opt/hex/hex-git");
        let done = enable(dir.path(), bin, &Settings::default()).unwrap();
        assert_eq!(
            done.moved.len(),
            1,
            "only the auto-push hook is hex's to replace"
        );
        assert!(
            hooks.join("pre-commit").exists(),
            "the repo's own hook stays"
        );
        assert!(enabled(dir.path()));
        assert!(points_at(dir.path(), bin));
        let list = git.ok(&["hook", "list", "pre-commit"]).unwrap_or_default();
        assert!(list.contains("hex-pre-commit"), "{list}");
        disable(dir.path()).unwrap();
        assert!(!enabled(dir.path()));
        assert!(hooks.join("post-commit").exists(), "moved back");
        assert!(git.local("hook.hex-pre-commit.command").is_none());
    }
}
