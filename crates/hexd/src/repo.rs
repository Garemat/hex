//! Which git repository (and branch) a directory belongs to.
//!
//! Linked worktrees resolve to the main clone they belong to, so every
//! worktree of a repo groups under one project in the GUI.

use anyhow::{Context, bail};
use hex_protocol::{BranchInfo, ProjectInfo, RepoDetails, RepoInfo};
use std::{
    path::{Path, PathBuf},
    process::Stdio,
};

/// `None` when `dir` isn't inside a git checkout (or git isn't installed).
/// A path printed by git, in this platform's canonical form (on Windows git
/// prints `C:/x`; `dunce` gives `C:\x` rather than `\\?\C:\x`).
fn git_path(s: &str) -> PathBuf {
    let p = PathBuf::from(s);
    dunce::canonicalize(&p).unwrap_or(p)
}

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
    let worktree = git_path(lines.next()?);
    let common = git_path(lines.next()?);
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

/// Folders never worth descending into when looking for projects.
const SKIP_DIRS: &[&str] = &[
    "node_modules",
    "target",
    "dist",
    "build",
    "vendor",
    "Library",
    "go",
    "snap",
];
/// Bound the scan so a huge home folder can't stall the cast dialog.
const MAX_DIRS_VISITED: usize = 20_000;

/// Git projects (main clones) up to `depth` folders below `root`, plus the
/// repos `extra` folders belong to. Sorted by name, no duplicates.
pub fn find_projects(root: &Path, depth: usize, extra: &[PathBuf]) -> Vec<ProjectInfo> {
    let mut found = std::collections::BTreeMap::<PathBuf, ProjectInfo>::new();
    let mut add = |root: PathBuf| {
        let root = dunce::canonicalize(&root).unwrap_or(root);
        if let Some(name) = root.file_name().map(|n| n.to_string_lossy().into_owned()) {
            found
                .entry(root.clone())
                .or_insert(ProjectInfo { root, name });
        }
    };

    let mut stack = vec![(root.to_path_buf(), 0usize)];
    let mut visited = 0;
    while let Some((dir, level)) = stack.pop() {
        visited += 1;
        if visited > MAX_DIRS_VISITED {
            tracing::warn!("project scan stopped after {MAX_DIRS_VISITED} folders");
            break;
        }
        // A `.git` folder marks a main clone; linked worktrees have a `.git` file.
        if dir.join(".git").is_dir() {
            add(dir);
            continue;
        }
        if level >= depth {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with('.') || SKIP_DIRS.contains(&name.as_ref()) {
                continue;
            }
            // file_type() doesn't follow symlinks, which keeps us out of loops.
            if entry.file_type().is_ok_and(|t| t.is_dir()) {
                stack.push((entry.path(), level + 1));
            }
        }
    }
    for dir in extra {
        if let Some(info) = detect(dir) {
            add(info.root);
        }
    }

    let mut list: Vec<_> = found.into_values().collect();
    list.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then(a.root.cmp(&b.root))
    });
    list
}

/// Branches of the repo containing `path`, with where each is checked out.
pub fn details(path: &Path) -> anyhow::Result<RepoDetails> {
    let info =
        detect(path).with_context(|| format!("{} is not in a git repository", path.display()))?;
    let root = info.root;
    let head = git(&root, &["symbolic-ref", "--quiet", "--short", "HEAD"]);

    let mut checked_out = std::collections::HashMap::new();
    if let Some(list) = git(&root, &["worktree", "list", "--porcelain"]) {
        let mut path = None;
        for line in list.lines() {
            if let Some(p) = line.strip_prefix("worktree ") {
                path = Some(git_path(p));
            } else if let Some(b) = line.strip_prefix("branch refs/heads/")
                && let Some(p) = path.take()
            {
                checked_out.insert(b.to_owned(), p);
            }
        }
    }

    let refs = git(
        &root,
        &[
            "for-each-ref",
            "--sort=-committerdate",
            "--format=%(refname:short)%09%(committerdate:unix)",
            "refs/heads",
        ],
    )
    .unwrap_or_default();
    let mut branches: Vec<BranchInfo> = refs
        .lines()
        .filter_map(|line| {
            let (name, when) = line.split_once('\t')?;
            Some(BranchInfo {
                name: name.to_owned(),
                worktree: checked_out.get(name).cloned(),
                last_commit_ms: when.parse::<u64>().ok().map(|s| s * 1000),
            })
        })
        .collect();
    // An unborn HEAD has no ref yet but is still "the" branch.
    if let Some(h) = &head
        && !branches.iter().any(|b| &b.name == h)
    {
        branches.insert(
            0,
            BranchInfo {
                name: h.clone(),
                worktree: Some(root.clone()),
                last_commit_ms: None,
            },
        );
    }
    let git_status = crate::gitflow::status(&root);
    Ok(RepoDetails {
        root,
        name: info.name,
        head,
        branches,
        git: Some(git_status),
    })
}

/// Where a worktree for `branch` goes: next to the main clone, `/` → `-`
/// (`~/hex/hex` + `feat/x` → `~/hex/feat-x`).
pub fn worktree_path(root: &Path, branch: &str) -> PathBuf {
    let dir = branch.replace(['/', '\\'], "-");
    root.parent().unwrap_or(root).join(dir)
}

/// Check `branch` out in a new worktree next to the main clone.
pub fn create_worktree(repo: &Path, branch: &str, new_branch: bool) -> anyhow::Result<PathBuf> {
    let details = details(repo)?;
    let root = &details.root;
    run_git(root, &["check-ref-format", "--branch", branch])
        .map_err(|_| anyhow::anyhow!("\"{branch}\" isn't a valid branch name"))?;

    let existing = details.branches.iter().find(|b| b.name == branch);
    match (new_branch, existing) {
        (true, Some(_)) => {
            bail!("branch {branch} already exists; pick it under \"Existing branch\"")
        }
        (false, None) => bail!("there is no branch called {branch}"),
        (false, Some(b)) if b.worktree.is_some() => return Ok(b.worktree.clone().unwrap()),
        _ => {}
    }

    let path = worktree_path(root, branch);
    if path.exists() {
        bail!("{} already exists", path.display());
    }
    let target = path.to_string_lossy();
    if new_branch {
        // The main clone's branch has no commits yet: nothing to branch
        // off, so the new branch starts empty too.
        let unborn = run_git(root, &["rev-parse", "--verify", "--quiet", "HEAD"]).is_err();
        if unborn {
            run_git(
                root,
                &[
                    "worktree", "add", "--quiet", "--orphan", "-b", branch, &target,
                ],
            )?;
        } else {
            run_git(root, &["worktree", "add", "--quiet", &target, "-b", branch])?;
        }
    } else {
        run_git(root, &["worktree", "add", "--quiet", &target, branch])?;
    }
    Ok(path)
}

/// Run git, turning a failure into its stderr.
/// Keep `pattern` out of commits in the repository holding `dir`, through
/// its `.git/info/exclude` (local, never committed). Not a repository: no-op.
pub fn exclude(dir: &Path, pattern: &str) -> anyhow::Result<()> {
    let Ok(path) = run_git(dir, &["rev-parse", "--git-path", "info/exclude"]) else {
        return Ok(());
    };
    let path = dir.join(path.trim());
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    if text.lines().any(|l| l.trim() == pattern) {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let sep = if text.is_empty() || text.ends_with('\n') {
        ""
    } else {
        "\n"
    };
    std::fs::write(&path, format!("{text}{sep}{pattern}\n"))?;
    Ok(())
}

/// Make `dir` a new git repository.
pub fn init(dir: &Path) -> anyhow::Result<()> {
    run_git(dir, &["init", "--quiet"]).map(|_| ())
}

fn run_git(dir: &Path, args: &[&str]) -> anyhow::Result<String> {
    // Through hex-git's `Git`, which runs git for a folder a sandbox shares
    // as pinned (docs/SANDBOX.md).
    let out = hex_git::git::Git::at(dir)
        .cmd(args)
        .stdin(Stdio::null())
        .output()
        .context("running git (is it installed?)")?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        bail!("git {}: {}", args.first().unwrap_or(&""), err.trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim_end().to_owned())
}

pub(crate) fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = hex_git::git::Git::at(dir)
        .cmd(args)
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
    use std::process::Command;

    /// A project with no commits yet: a new worktree gets a new, empty
    /// branch rather than "invalid reference: HEAD".
    #[test]
    fn a_new_worktree_works_before_the_first_commit() {
        let t = tempfile::tempdir().unwrap();
        let main = t.path().join("main");
        std::fs::create_dir_all(&main).unwrap();
        let ok = std::process::Command::new("git")
            .args(["init", "-q", "-b", "master", "--template="])
            .current_dir(&main)
            .status()
            .unwrap();
        assert!(ok.success());
        let path = create_worktree(&main, "feat/first", true).unwrap();
        assert!(path.is_dir());
        let head = run_git(&path, &["symbolic-ref", "--short", "HEAD"]).unwrap();
        assert_eq!(head.trim(), "feat/first");
    }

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
        let base = dunce::canonicalize(tmp.path()).unwrap();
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

    /// `base/proj` with one commit on main.
    fn project() -> (tempfile::TempDir, PathBuf, PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let base = dunce::canonicalize(tmp.path()).unwrap();
        let main = base.join("proj");
        std::fs::create_dir(&main).unwrap();
        run(&main, &["init", "-q", "-b", "main"]);
        run(&main, &["commit", "-q", "--allow-empty", "-m", "init"]);
        (tmp, base, main)
    }

    #[test]
    fn creates_worktrees_next_to_the_main_clone() {
        let (_tmp, base, main) = project();

        let path = create_worktree(&main, "feat/cast", true).unwrap();
        assert_eq!(path, base.join("feat-cast"));
        assert_eq!(detect(&path).unwrap().branch.as_deref(), Some("feat/cast"));

        // Existing + already checked out: hand back the same folder.
        assert_eq!(create_worktree(&main, "feat/cast", false).unwrap(), path);
        // Existing branch without a worktree gets one.
        run(&main, &["branch", "fix/old"]);
        let old = create_worktree(&path, "fix/old", false).unwrap();
        assert_eq!(old, base.join("fix-old"));

        assert!(create_worktree(&main, "feat/cast", true).is_err());
        assert!(create_worktree(&main, "nope", false).is_err());
        assert!(create_worktree(&main, "bad..name", true).is_err());

        let d = details(&old).unwrap();
        assert_eq!(d.root, main);
        assert_eq!(d.head.as_deref(), Some("main"));
        let names: Vec<_> = d.branches.iter().map(|b| b.name.as_str()).collect();
        assert!(
            names.contains(&"main") && names.contains(&"feat/cast") && names.contains(&"fix/old")
        );
        let main_branch = d.branches.iter().find(|b| b.name == "main").unwrap();
        assert_eq!(main_branch.worktree.as_deref(), Some(main.as_path()));
    }

    #[test]
    fn finds_projects_but_not_worktrees() {
        let (_tmp, base, main) = project();
        create_worktree(&main, "feat/x", true).unwrap();
        std::fs::create_dir_all(base.join("deep/a/b/c")).unwrap();
        run(&base.join("deep/a/b/c"), &["init", "-q"]);
        std::fs::create_dir_all(base.join("node_modules/pkg")).unwrap();
        run(&base.join("node_modules/pkg"), &["init", "-q"]);

        let found = find_projects(&base, 2, &[]);
        let roots: Vec<_> = found.iter().map(|p| p.root.as_path()).collect();
        assert_eq!(roots, [main.as_path()]);

        // Too deep for the scan, but named as a recent folder.
        let found = find_projects(&base, 2, &[base.join("deep/a/b/c"), base.join("feat-x")]);
        let names: Vec<_> = found.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, ["c", "proj"]);
    }
}
