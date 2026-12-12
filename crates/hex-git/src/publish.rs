//! Publishing a branch: pin the commit, run the push checks on it, push
//! it, then find the open PR for this branch and target (opening a draft
//! if there's none). Each step that fails says which, so it can be retried
//! from there. This is the gate: commit hooks can be skipped, this can't.

use crate::{
    body::{self, Facts},
    git::Git,
    hook, profile,
    push::{self, ENV_CHECKED, Pushed},
    scm::{self, Pr},
    settings::Settings,
};
use regex::Regex;
use std::path::{Path, PathBuf};

#[derive(Debug, Default, Clone)]
pub struct Request {
    pub dir: PathBuf,
    /// The commit to publish; `None` for HEAD. Publishing refuses if the
    /// branch has moved on from it (it was verified at that commit).
    pub commit: Option<String>,
    /// Target branch; `None` for the remote's default branch.
    pub base: Option<String>,
    pub title: Option<String>,
    /// What the agent wrote, in markdown under the template's headings.
    pub prose: String,
    /// e.g. "PLAN.md revision 3: Git workflow".
    pub plan: Option<String>,
    /// e.g. "by Codex, nothing to fix".
    pub verified: Option<String>,
    /// Text to look for work items in (the plan), besides branch and commits.
    pub context: String,
    pub draft: bool,
    pub skip_checks: bool,
    /// A Docker sandbox could have written this checkout (the work was
    /// built in one). Publishing happens on this machine, so what the
    /// sandbox wrote must not run here: checks that run the checkout's code
    /// (a build script, eslint and its plugins, the repo's own
    /// `node_modules/.bin`, a configured command) are skipped, and the push
    /// runs without the repo's hooks, which `core.hooksPath` can point into
    /// the checkout. CI runs what was skipped.
    pub sandboxed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stage {
    Prepare,
    Checks,
    Push,
    Pr,
}

impl Stage {
    pub fn label(self) -> &'static str {
        match self {
            Stage::Prepare => "prepare",
            Stage::Checks => "checks",
            Stage::Push => "push",
            Stage::Pr => "pr",
        }
    }
}

#[derive(Debug, Clone)]
pub struct Failure {
    pub stage: Stage,
    pub message: String,
    /// Pushed before it failed (so a retry needn't check again).
    pub pushed: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Published {
    pub branch: String,
    pub base: String,
    pub commit: String,
    pub provider: &'static str,
    pub pr: Pr,
    pub created: bool,
    /// Said alongside the result, e.g. which checks weren't run.
    pub notes: Vec<String>,
}

impl Published {
    /// The one line the agent or person sees.
    pub fn line(&self) -> String {
        let mut line = if self.created {
            format!("hex: opened draft PR #{} {}", self.pr.number, self.pr.url)
        } else {
            format!("hex: updated PR #{} {}", self.pr.number, self.pr.url)
        };
        for note in &self.notes {
            line.push_str(&format!("\nhex: {note}"));
        }
        line
    }
}

fn fail(stage: Stage, message: impl Into<String>) -> Failure {
    Failure {
        stage,
        message: message.into(),
        pushed: None,
    }
}

/// The remote's default branch.
pub fn default_branch(git: &Git, remote: &str) -> String {
    if let Some(r) = git.ok(&[
        "symbolic-ref",
        "--quiet",
        "--short",
        &format!("refs/remotes/{remote}/HEAD"),
    ]) {
        return r.trim_start_matches(&format!("{remote}/")).to_owned();
    }
    if let Some(out) = git.ok(&["ls-remote", "--symref", remote, "HEAD"])
        && let Some(line) = out.lines().find(|l| l.starts_with("ref:"))
        && let Some(r) = line.split_whitespace().nth(1)
    {
        return r.trim_start_matches("refs/heads/").to_owned();
    }
    for b in ["main", "master"] {
        if git.succeeds(&[
            "rev-parse",
            "--verify",
            "--quiet",
            &format!("refs/remotes/{remote}/{b}"),
        ]) {
            return b.to_owned();
        }
    }
    "main".into()
}

/// Work item ids (`AB#123`) in `texts`, each once.
pub fn work_items(texts: &[&str]) -> Vec<String> {
    let re = Regex::new(r"\bAB#(\d+)\b").unwrap();
    let mut out: Vec<String> = Vec::new();
    for t in texts {
        for c in re.captures_iter(t) {
            let id = c[1].to_owned();
            if !out.contains(&id) {
                out.push(id);
            }
        }
    }
    out
}

/// A title from the branch's commits: the only commit's subject, else the
/// plan's title, else the oldest commit's subject.
pub fn title(commits: &[String], plan_title: Option<&str>, branch: &str) -> String {
    let subject = |c: &String| {
        c.split_once(' ')
            .map(|(_, s)| s.to_owned())
            .unwrap_or_default()
    };
    match (commits.len(), plan_title.filter(|t| !t.trim().is_empty())) {
        (1, _) => subject(&commits[0]),
        (_, Some(t)) => t.trim().to_owned(),
        (0, None) => branch.to_owned(),
        (_, None) => subject(&commits[0]),
    }
}

fn template(git: &Git, remote: &str, base: &str, paths: &[String]) -> Option<String> {
    paths.iter().find_map(|p| {
        git.ok(&["show", &format!("refs/remotes/{remote}/{base}:{p}")])
            .or_else(|| git.ok(&["show", &format!("{base}:{p}")]))
    })
}

/// Files an agent, editor or shell reads commands from when started in a
/// folder (hooks, MCP servers, tasks, direnv). A tool started on this
/// machine in a folder a sandbox wrote would run what these name.
const COMMAND_FILES: &[&str] = &[
    ".claude/settings.json",
    ".claude/settings.local.json",
    ".mcp.json",
    ".codex/config.toml",
    ".cursor/mcp.json",
    ".envrc",
    ".vscode/tasks.json",
];

/// The [`COMMAND_FILES`] that exist in the checkout but aren't what HEAD
/// has: untracked, ignored (`settings.local.json` usually is) or changed.
/// A file that is committed and unchanged went through review with the
/// rest of the branch; these didn't.
pub fn unreviewed_command_files(git: &Git) -> Vec<String> {
    let Some(root) = git.root() else {
        return Vec::new();
    };
    COMMAND_FILES
        .iter()
        .filter(|p| root.join(p).is_file())
        .filter(|p| {
            let committed_and_unchanged = git.succeeds(&["ls-files", "--error-unmatch", "--", p])
                && git.succeeds(&["diff", "--quiet", "HEAD", "--", p]);
            !committed_and_unchanged
        })
        .map(|p| (*p).to_owned())
        .collect()
}

/// Publish. `settings` decide the profile (accounts) and checks.
pub fn publish(req: &Request, settings: &Settings) -> Result<Published, Failure> {
    let ctx = hook::ctx_at(&req.dir, settings.clone()).ok_or_else(|| {
        fail(
            Stage::Prepare,
            format!("{} isn't in a git repo", req.dir.display()),
        )
    })?;
    let git = &ctx.git;
    let branch = git.branch().ok_or_else(|| {
        fail(
            Stage::Prepare,
            "HEAD is detached; check out the branch to publish",
        )
    })?;
    if ctx.is_protected(&branch) {
        return Err(fail(
            Stage::Prepare,
            format!("{branch} is protected; publish from a branch"),
        ));
    }
    if let Some(what) = git.in_progress() {
        return Err(fail(Stage::Prepare, format!("{what} is in progress")));
    }
    let head = git
        .head()
        .ok_or_else(|| fail(Stage::Prepare, "there are no commits yet"))?;
    let commit = req.commit.clone().unwrap_or_else(|| head.clone());
    if commit != head {
        return Err(fail(
            Stage::Prepare,
            format!(
                "{branch} has moved on from {} since it was checked; check it again first",
                &commit[..commit.len().min(8)]
            ),
        ));
    }
    // Checks run in the checkout, so it must be what's committed.
    if let Some(changed) = git
        .ok(&["status", "--porcelain", "--untracked-files=no"])
        .filter(|s| !s.trim().is_empty())
    {
        let n = changed.lines().count();
        return Err(fail(
            Stage::Prepare,
            format!(
                "{n} file{} changed but not committed; commit or discard {} first, so the checks see what's published",
                if n == 1 { " is" } else { "s are" },
                if n == 1 { "it" } else { "them" }
            ),
        ));
    }
    let remote = git
        .push_remote(&branch)
        .ok_or_else(|| fail(Stage::Prepare, "this repo has no remote to publish to"))?;
    let url = git.remote_url(&remote).unwrap_or_default();
    let host = scm::parse(&url, &settings.hosts).ok_or_else(|| {
        fail(
            Stage::Prepare,
            format!(
                "hex doesn't know how to open a PR on {} (add the host under [hosts] in git.toml)",
                scm::normalize(&url)
                    .split('/')
                    .next()
                    .unwrap_or("this host")
            ),
        )
    })?;
    let base = req
        .base
        .clone()
        .unwrap_or_else(|| default_branch(git, &remote));
    if base == branch {
        return Err(fail(
            Stage::Prepare,
            format!("{branch} is the target branch"),
        ));
    }
    let _ = git.output(&["fetch", "--quiet", &remote, &base]);
    let base_ref = format!("refs/remotes/{remote}/{base}");
    let base_known = git.succeeds(&["rev-parse", "--verify", "--quiet", &base_ref]);

    // Checks, on exactly this commit (it's checked out: commit == HEAD).
    let mut notes = Vec::new();
    if !req.skip_checks {
        let from = base_known
            .then(|| git.ok(&["merge-base", &base_ref, &commit]))
            .flatten();
        let files = crate::checks::changed_files(git, from.as_deref(), &commit);
        let report = hook::run_push_checks_trusting(&ctx, &files, !req.sandboxed);
        if !report.ok() {
            return Err(fail(Stage::Checks, report.render()));
        }
        if !report.skipped.is_empty() {
            notes.push(report.skipped_note());
        }
    }

    if req.sandboxed {
        let files = unreviewed_command_files(git);
        if !files.is_empty() {
            notes.push(format!(
                "a Docker sandbox could have written {}: a tool started on this machine in this folder would run what they name, and they aren't in the branch to review. Check them",
                files.join(", ")
            ));
        }
    }

    // Push it (our pre-push step knows it's been checked). Exactly the
    // commit that was checked. For a sandbox's checkout, without the repo's
    // hooks: they can live in the checkout (`core.hooksPath`).
    let pushed = match push::push_as(
        git,
        &branch,
        &commit,
        false,
        &[(ENV_CHECKED, commit.as_str())],
        !req.sandboxed,
    ) {
        Ok(Pushed::Done { commit, .. }) => commit,
        Ok(Pushed::Skipped(why)) => return Err(fail(Stage::Push, why)),
        Err(e) => return Err(fail(Stage::Push, e)),
    };
    let pr_fail = |m: String| Failure {
        stage: Stage::Pr,
        message: m,
        pushed: Some(pushed.clone()),
    };

    // The facts.
    let range = if base_known {
        format!("{base_ref}..{pushed}")
    } else {
        pushed.clone()
    };
    let commits: Vec<String> = git
        .ok(&["log", "--reverse", "--format=%h %s", &range])
        .map(|s| s.lines().map(str::to_owned).collect())
        .unwrap_or_default();
    let diffstat = if base_known {
        git.ok(&["diff", "--shortstat", &format!("{base_ref}...{pushed}")])
            .unwrap_or_default()
    } else {
        String::new()
    };
    let messages = git.ok(&["log", "--format=%B", &range]).unwrap_or_default();
    let items = work_items(&[&branch, &messages, &req.context, &req.prose]);
    let facts = Facts {
        commits: commits.clone(),
        diffstat,
        plan: req.plan.clone(),
        verified: req.verified.clone(),
    };

    // The profile's CLI login.
    let applied = git.local("hex.profile");
    // Never an admin profile: those are for actions the user approves.
    let profile = applied
        .as_deref()
        .and_then(|p| settings.profiles.get(p))
        .or_else(|| profile::matched(settings, git).map(|(_, p)| p))
        .filter(|p| !p.admin);
    let provider = scm::provider(host.kind, profile::cli_env(profile));

    let existing = provider.find(&host, &branch, &base).map_err(&pr_fail)?;
    if let Some(pr) = existing {
        let body = body::refresh(&pr.body, &facts);
        provider.update(&host, &pr, &body).map_err(&pr_fail)?;
        return Ok(Published {
            branch,
            base,
            commit: pushed,
            provider: host.kind.label(),
            pr,
            created: false,
            notes,
        });
    }
    let tpl = template(git, &remote, &base, &provider.templates(&base));
    let body = body::compose(tpl.as_deref(), &req.prose, &facts);
    let plan_title = req
        .plan
        .as_deref()
        .and_then(|p| p.split_once(": ").map(|(_, t)| t));
    let title = req
        .title
        .clone()
        .unwrap_or_else(|| title(&commits, plan_title, &branch));
    let open = scm::Open {
        head: &branch,
        base: &base,
        title: &title,
        body: &body,
        draft: req.draft,
        work_items: &items,
    };
    match provider.create(&host, &open) {
        Ok(pr) => Ok(Published {
            branch,
            base,
            commit: pushed,
            provider: host.kind.label(),
            pr,
            created: true,
            notes,
        }),
        // Someone opened it meanwhile: find it and update it instead.
        Err(e) => match provider.find(&host, &branch, &base) {
            Ok(Some(pr)) => {
                let body = body::refresh(&pr.body, &facts);
                provider.update(&host, &pr, &body).map_err(&pr_fail)?;
                Ok(Published {
                    branch,
                    base,
                    commit: pushed,
                    provider: host.kind.label(),
                    pr,
                    created: false,
                    notes,
                })
            }
            _ => Err(pr_fail(e)),
        },
    }
}

/// Whether hex's workflow is on for the repo at `dir`.
pub fn workflow_on(dir: &Path) -> bool {
    crate::setup::enabled(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_and_work_items() {
        let one = vec!["abc feat: add x".to_owned()];
        assert_eq!(title(&one, Some("Plan"), "b"), "feat: add x");
        let two = vec!["a feat: one".to_owned(), "b fix: two".to_owned()];
        assert_eq!(title(&two, Some("Git workflow"), "b"), "Git workflow");
        assert_eq!(title(&two, None, "b"), "feat: one");
        assert_eq!(
            work_items(&["feat/AB#12-x", "fix: y\n\nAB#12 AB#40", "nope AB#x"]),
            vec!["12", "40"]
        );
    }

    fn write(root: &Path, file: &str, text: &str) {
        let p = root.join(file);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }

    /// Files a tool starts commands from, which a sandbox could have written
    /// into the shared folder and which aren't in the branch to review.
    #[test]
    fn command_files_not_in_the_branch_are_named() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let git = crate::git::test_repo(root);
        // Committed and unchanged: reviewed with the branch.
        write(root, ".envrc", "use flake\n");
        write(root, ".claude/settings.json", "{}\n");
        git.run(&["add", "-A"]).unwrap();
        git.run(&["commit", "--quiet", "--no-verify", "-m", "x"])
            .unwrap();
        assert!(unreviewed_command_files(&git).is_empty());

        // Untracked, and ignored (`settings.local.json` usually is): named.
        write(root, ".mcp.json", "{\"mcpServers\":{}}\n");
        write(root, ".gitignore", ".claude/settings.local.json\n");
        write(root, ".claude/settings.local.json", "{}\n");
        // A tracked one that changed: named.
        write(root, ".claude/settings.json", "{\"hooks\":{}}\n");
        // Not a command file: left out.
        write(root, "README.md", "hi\n");
        let named = unreviewed_command_files(&git);
        assert_eq!(
            named,
            [
                ".claude/settings.json",
                ".claude/settings.local.json",
                ".mcp.json"
            ]
        );
    }

    #[test]
    fn the_notes_are_part_of_the_line() {
        let published = Published {
            branch: "feat/x".into(),
            base: "main".into(),
            commit: "abc".into(),
            provider: "GitHub",
            pr: Pr {
                number: 7,
                url: "https://example.test/pull/7".into(),
                body: String::new(),
            },
            created: true,
            notes: vec!["clippy wasn't run".into()],
        };
        assert_eq!(
            published.line(),
            "hex: opened draft PR #7 https://example.test/pull/7\nhex: clippy wasn't run"
        );
    }
}
