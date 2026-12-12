//! `hex-git hook <name>`: hex's steps for one git hook, set in the repo's
//! config (`hook.hex-*`), so they run beside the repo's own hooks. Quiet
//! when all is well; on a problem, a few lines saying what and how to fix
//! it. Returns the exit code git should see.

use crate::{
    checks::{self, Aside, Phase},
    events::{self, Event},
    git::{Git, is_zero},
    push::{self, ENV_CHECKED, Pushed},
    settings::{Settings, glob},
};
use regex::Regex;
use std::path::{Path, PathBuf};

/// The hex session a command ran in (set in every session hex starts).
pub const ENV_SESSION: &str = "HEX_SESSION_ID";
/// `Name <email>` for the agent working in a session.
pub const ENV_COAUTHOR: &str = "HEX_COAUTHOR";
/// Set in a Docker sandbox: there's no way to push from there, and hex
/// pushes from the host instead (docs/SANDBOX.md).
pub const ENV_SANDBOX: &str = "HEX_SANDBOX";

/// Whether this runs in one of hex's Docker sandboxes.
pub fn in_sandbox() -> bool {
    std::env::var_os(ENV_SANDBOX).is_some_and(|v| !v.is_empty())
}

pub struct Ctx {
    pub git: Git,
    pub root: PathBuf,
    pub settings: Settings,
}

impl Ctx {
    fn event(&self, step: &str, ok: bool, summary: String, detail: Option<String>) {
        events::record(&Event {
            ts: events::now_ms(),
            repo: self.root.clone(),
            step: step.into(),
            ok,
            summary,
            detail,
            branch: self.git.branch(),
            session: std::env::var(ENV_SESSION).ok().filter(|s| !s.is_empty()),
        });
    }

    fn protected(&self) -> Vec<String> {
        let local = self.git.config_all("hex.protected");
        if local.is_empty() {
            self.settings.protected()
        } else {
            local
                .iter()
                .flat_map(|v| v.split(','))
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect()
        }
    }

    pub fn is_protected(&self, branch: &str) -> bool {
        self.protected().iter().any(|p| glob(p).is_match(branch))
    }

    fn remote_urls(&self) -> Vec<String> {
        self.git
            .remotes()
            .iter()
            .filter_map(|r| self.git.remote_url(r))
            .collect()
    }
}

pub fn run(name: &str, args: &[String]) -> i32 {
    let git = Git::here();
    // Left behind in a repo that turned hex's workflow off: do nothing.
    if git.config_bool("hex.workflow") != Some(true) {
        return 0;
    }
    let Some(root) = git.root() else { return 0 };
    let ctx = Ctx {
        git,
        root,
        settings: Settings::load(),
    };
    match name {
        "pre-commit" => pre_commit(&ctx),
        "commit-msg" => commit_msg(&ctx, args.first().map(PathBuf::from)),
        "prepare-commit-msg" => prepare(&ctx, args),
        "post-commit" => post_commit(&ctx),
        "pre-push" => pre_push(&ctx, args.first().map(String::as_str).unwrap_or("origin")),
        _ => 0,
    }
}

fn pre_commit(ctx: &Ctx) -> i32 {
    if let Some(branch) = ctx.git.branch()
        && ctx.is_protected(&branch)
        && ctx.git.in_progress().is_none()
    {
        eprintln!(
            "hex: {branch} is protected here; commit on a branch instead (git switch -c feat/<name>)"
        );
        ctx.event(
            "pre-commit",
            false,
            format!("refused a commit on {branch}"),
            None,
        );
        return 1;
    }
    let staged = checks::staged_files(&ctx.git);
    let mut jobs = checks::builtin(&ctx.settings, &ctx.root, &staged, Phase::Commit);
    jobs.extend(checks::configured(
        &ctx.settings,
        &ctx.root,
        &ctx.remote_urls(),
        &staged,
        Phase::Commit,
    ));
    if jobs.is_empty() {
        return 0;
    }
    let aside = match Aside::take(&ctx.git, &ctx.root, &staged) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("hex: couldn't check only what's staged: {e}");
            return 1;
        }
    };
    let report = checks::run(&jobs, &ctx.root, Phase::Commit);
    let restored = aside.restore(&ctx.root);
    let text = report.render();
    if !text.is_empty() {
        if report.ok() {
            println!("{text}");
        } else {
            eprintln!("{text}");
        }
    }
    if let Err(e) = &restored {
        eprintln!("hex: {e}");
    }
    if !report.ok() {
        ctx.event(
            "pre-commit",
            false,
            format!(
                "{} of {} commit checks failed",
                report.failed.len(),
                report.ran
            ),
            Some(text),
        );
        return 1;
    }
    0
}

/// Lines git leaves out of a commit message.
fn message_lines(text: &str) -> impl Iterator<Item = &str> {
    text.lines()
        .take_while(|l| !l.starts_with("# ------------------------ >8"))
        .filter(|l| !l.starts_with('#'))
}

/// Why `subject` isn't a conventional commit, if it isn't.
pub fn subject_problem(subject: &str, types: &[String]) -> Option<String> {
    let skip = [
        "Merge ",
        "Revert ",
        "fixup! ",
        "squash! ",
        "amend! ",
        "Initial commit",
    ];
    if skip.iter().any(|p| subject.starts_with(p)) {
        return None;
    }
    let re = Regex::new(r"^([a-z]+)(\([^)]+\))?!?: \S").unwrap();
    let Some(caps) = re.captures(subject) else {
        return Some(
            "the subject should start with a type, like `feat: …` or `fix(scope): …`".into(),
        );
    };
    let kind = &caps[1];
    if !types.iter().any(|t| t == kind) {
        return Some(format!(
            "`{kind}` isn't one of the types ({})",
            types.join(", ")
        ));
    }
    let len = subject.chars().count();
    if len > 72 {
        return Some(format!("the subject is {len} characters; keep it to 72"));
    }
    None
}

fn commit_msg(ctx: &Ctx, file: Option<PathBuf>) -> i32 {
    if ctx.git.config_bool("hex.commitMsg") == Some(false) {
        return 0;
    }
    let Some(text) = file.and_then(|f| std::fs::read_to_string(f).ok()) else {
        return 0;
    };
    let Some(subject) = message_lines(&text).map(str::trim).find(|l| !l.is_empty()) else {
        return 0;
    };
    match subject_problem(subject, &ctx.settings.commit_types()) {
        None => 0,
        Some(why) => {
            eprintln!("hex: commit message: {why}\n  got: {subject}");
            ctx.event("commit-msg", false, why, Some(subject.to_owned()));
            1
        }
    }
}

/// The `Co-Authored-By:` line for this session's agent, unless the message
/// already credits that address.
pub fn coauthor_line(message: &str, coauthor: &str) -> Option<String> {
    let email = coauthor
        .rsplit_once('<')
        .map(|(_, e)| e.trim_end_matches('>').trim().to_lowercase())?;
    let credited = message_lines(message).any(|l| {
        let l = l.to_lowercase();
        l.starts_with("co-authored-by:") && l.contains(&email)
    });
    (!credited).then(|| format!("Co-Authored-By: {coauthor}"))
}

fn prepare(ctx: &Ctx, args: &[String]) -> i32 {
    let Some(coauthor) = std::env::var(ENV_COAUTHOR).ok().filter(|c| c.contains('<')) else {
        return 0;
    };
    let Some(file) = args.first() else { return 0 };
    let source = args.get(1).map(String::as_str).unwrap_or("");
    if source == "merge" || source == "squash" {
        return 0;
    }
    let Ok(text) = std::fs::read_to_string(file) else {
        return 0;
    };
    let Some(line) = coauthor_line(&text, &coauthor) else {
        return 0;
    };
    // git puts the trailer in the right place (before comments, after
    // other trailers).
    let _ = ctx
        .git
        .output(&["interpret-trailers", "--in-place", "--trailer", &line, file]);
    0
}

fn post_commit(ctx: &Ctx) -> i32 {
    if in_sandbox() {
        // hexd sees the new commit and pushes it from the host.
        return 0;
    }
    push_after_commit(ctx, true);
    // The commit is made whatever happened to the push.
    0
}

/// From the host, for a Docker sandbox's commit in `dir`: push it as the
/// post-commit step would, without running the repo's hooks (the sandbox
/// could have changed what they run). Where hex's workflow is on, or the
/// repo's own post-commit hook pushes after each commit (it doesn't run
/// in the sandbox). Quiet; failures go to hex's events.
pub fn push_for_sandbox(dir: &Path) {
    let git = Git::at(dir);
    if git.config_bool("hex.workflow") != Some(true) && !crate::setup::pushes_after_commit(&git) {
        return;
    }
    let Some(root) = git.root() else { return };
    let ctx = Ctx {
        git: Git::at(&root),
        root,
        settings: Settings::load(),
    };
    push_after_commit(&ctx, false);
}

/// From the host, for a commit brought back from a cloud sandbox (it's in
/// `refs/hex/cloud/…`, not checked out): push exactly `commit` to
/// `branch`'s remote branch, where the repo pushes after a commit (hex's
/// workflow, or its own hook), unless the branch is protected. No force,
/// no hooks: nothing from the cloud runs here. Quiet; failures go to hex's
/// events.
pub fn push_commit_for_sandbox(dir: &Path, branch: &str, commit: &str) {
    let git = Git::at(dir);
    if git.config_bool("hex.workflow") != Some(true) && !crate::setup::pushes_after_commit(&git) {
        return;
    }
    let Some(root) = git.root() else { return };
    let ctx = Ctx {
        git: Git::at(&root),
        root,
        settings: Settings::load(),
    };
    if ctx.is_protected(branch) {
        return;
    }
    let on = ctx
        .git
        .config_bool("hex.push")
        .or(ctx.settings.push_after_commit)
        .unwrap_or(true);
    if !on {
        return;
    }
    if let Err(why) = push::push_as(&ctx.git, branch, commit, false, &[], false) {
        let one = why.lines().next().unwrap_or_default().to_owned();
        ctx.event(
            "push",
            false,
            format!("push of the cloud's commits failed: {one}"),
            Some(why),
        );
    }
}

fn push_after_commit(ctx: &Ctx, verify: bool) {
    let on = ctx
        .git
        .config_bool("hex.push")
        .or(ctx.settings.push_after_commit)
        .unwrap_or(true);
    if !on {
        return;
    }
    let Some(branch) = ctx.git.branch() else {
        return;
    };
    if ctx.is_protected(&branch) || ctx.git.in_progress().is_some() {
        return;
    }
    let Some(commit) = ctx.git.head() else {
        return;
    };
    match push::push_as(&ctx.git, &branch, &commit, true, &[], verify) {
        Ok(Pushed::Done { branch, .. }) => {
            println!("hex: pushed {branch}");
        }
        Ok(Pushed::Skipped(_)) => {}
        Err(why) => {
            let one = why.lines().next().unwrap_or_default().to_owned();
            if why.contains('\n') {
                eprintln!("hex: push failed\n{why}");
            } else {
                eprintln!("hex: push failed: {why}");
            }
            eprintln!("hex: the commit is made; fix that and push again (git push)");
            ctx.event("push", false, format!("push failed: {one}"), Some(why));
        }
    }
}

/// The base to diff a pushed commit against: what the remote had, or
/// where the new commits leave what's already on the remote.
fn push_base(git: &Git, remote: &str, local: &str, remote_sha: &str) -> Option<String> {
    if !is_zero(remote_sha)
        && git.succeeds(&["cat-file", "-e", &format!("{remote_sha}^{{commit}}")])
    {
        return Some(remote_sha.to_owned());
    }
    let new = git.ok(&[
        "rev-list",
        "--reverse",
        local,
        "--not",
        &format!("--remotes={remote}"),
    ])?;
    let oldest = new.lines().next()?;
    git.ok(&["rev-parse", "--verify", "--quiet", &format!("{oldest}^")])
}

fn pre_push(ctx: &Ctx, remote: &str) -> i32 {
    let checked = std::env::var(ENV_CHECKED).unwrap_or_default();
    let head = ctx.git.head();
    let stdin = std::io::stdin();
    let mut files: Vec<PathBuf> = Vec::new();
    let mut skipped = Vec::new();
    // Bytes, not UTF-8 lines: an odd ref name mustn't end the loop early.
    let mut raw = Vec::new();
    let _ = std::io::Read::read_to_end(&mut stdin.lock(), &mut raw);
    for line in String::from_utf8_lossy(&raw).lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        let [local_ref, local, _remote_ref, remote_sha] = parts[..] else {
            continue;
        };
        if is_zero(local) || local == checked {
            continue; // a deletion, or already checked by publishing
        }
        if head.as_deref() != Some(local) {
            // Checks run on the checkout; another commit isn't checked out.
            skipped.push(local_ref.trim_start_matches("refs/heads/").to_owned());
            continue;
        }
        let base = push_base(&ctx.git, remote, local, remote_sha);
        if base.is_none() && !is_zero(remote_sha) {
            continue;
        }
        for f in checks::changed_files(&ctx.git, base.as_deref(), local) {
            if !files.contains(&f) {
                files.push(f);
            }
        }
    }
    if !skipped.is_empty() {
        println!(
            "hex: push checks skipped for {} (not checked out here)",
            skipped.join(", ")
        );
    }
    let report = run_push_checks(ctx, &files);
    let text = report.render();
    if report.ok() {
        if !text.is_empty() {
            println!("{text}");
        }
        return 0;
    }
    eprintln!("{text}");
    ctx.event(
        "pre-push",
        false,
        format!(
            "{} of {} push checks failed",
            report.failed.len(),
            report.ran
        ),
        Some(text),
    );
    1
}

pub fn run_push_checks(ctx: &Ctx, files: &[PathBuf]) -> checks::Report {
    run_push_checks_trusting(ctx, files, true)
}

/// [`run_push_checks`], without the checks that would run the checkout's
/// own code when `trust_checkout` is false (a sandbox wrote it).
pub fn run_push_checks_trusting(
    ctx: &Ctx,
    files: &[PathBuf],
    trust_checkout: bool,
) -> checks::Report {
    let mut jobs = checks::builtin(&ctx.settings, &ctx.root, files, Phase::Push);
    jobs.extend(checks::configured(
        &ctx.settings,
        &ctx.root,
        &ctx.remote_urls(),
        files,
        Phase::Push,
    ));
    checks::run_trusting(&jobs, &ctx.root, Phase::Push, trust_checkout)
}

/// The context for a checkout from outside a hook (publishing).
pub fn ctx_at(dir: &Path, settings: Settings) -> Option<Ctx> {
    let git = Git::at(dir);
    let root = git.root()?;
    Some(Ctx {
        git: Git::at(&root),
        root,
        settings,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A sandbox's commit is pushed from the host where the repo's own
    /// post-commit hook would have pushed it, or hex's workflow is on;
    /// otherwise not. The repo's hooks don't run for that push.
    #[test]
    fn a_sandbox_commit_is_pushed_from_the_host_where_the_repo_would() {
        use std::process::Command;
        let remote = tempfile::tempdir().unwrap();
        assert!(
            Command::new("git")
                .args(["init", "--quiet", "--bare", "--template="])
                .arg(remote.path())
                .status()
                .unwrap()
                .success()
        );
        let dir = tempfile::tempdir().unwrap();
        let git = crate::git::test_repo(dir.path());
        git.run(&["remote", "add", "origin", remote.path().to_str().unwrap()])
            .unwrap();
        git.run(&["commit", "--quiet", "--allow-empty", "-m", "a"])
            .unwrap();
        let pushed = || {
            Command::new("git")
                .args(["rev-parse", "--verify", "--quiet", "refs/heads/feat/x"])
                .current_dir(remote.path())
                .output()
                .unwrap()
                .status
                .success()
        };
        // Nothing would push it here.
        push_for_sandbox(dir.path());
        assert!(!pushed());
        // The repo's own auto-push hook (which would fail the push if run).
        let hooks = dir.path().join(".git/hooks");
        std::fs::create_dir_all(&hooks).unwrap();
        std::fs::write(
            hooks.join("post-commit"),
            "#!/bin/sh\ngit push -u origin HEAD\n",
        )
        .unwrap();
        std::fs::write(hooks.join("pre-push"), "#!/bin/sh\nexit 1\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            for h in ["post-commit", "pre-push"] {
                std::fs::set_permissions(hooks.join(h), std::fs::Permissions::from_mode(0o755))
                    .unwrap();
            }
        }
        push_for_sandbox(dir.path());
        assert!(pushed(), "not pushed (or the pre-push hook ran)");
    }

    #[test]
    fn subjects_are_checked() {
        let types = Settings::default().commit_types();
        assert_eq!(subject_problem("feat: add a thing", &types), None);
        assert_eq!(subject_problem("fix(hexd)!: break it", &types), None);
        assert_eq!(subject_problem("Merge branch 'main'", &types), None);
        assert!(
            subject_problem("added stuff", &types)
                .unwrap()
                .contains("type")
        );
        assert!(
            subject_problem("feature: x", &types)
                .unwrap()
                .contains("isn't one")
        );
        let long = format!("feat: {}", "x".repeat(80));
        assert!(subject_problem(&long, &types).unwrap().contains("72"));
    }

    #[test]
    fn coauthors_are_added_once_per_address() {
        let c = "Claude Opus 5.5 <noreply@anthropic.com>";
        assert_eq!(
            coauthor_line("feat: x\n", c).unwrap(),
            "Co-Authored-By: Claude Opus 5.5 <noreply@anthropic.com>"
        );
        // Claude Code wrote its own line, with another model name.
        assert!(
            coauthor_line(
                "feat: x\n\nCo-authored-by: Claude <noreply@anthropic.com>\n",
                c
            )
            .is_none()
        );
        // A commented line doesn't count.
        assert!(
            coauthor_line("feat: x\n# Co-Authored-By: x <noreply@anthropic.com>\n", c).is_some()
        );
    }
}
