//! Local checks before a commit or push: built-in rules by file type (only
//! where the tool is installed, only for changed files) and the checks set
//! in git.toml. Quiet on success (one line), loud on failure (each failed
//! check's first lines and the path to its full log).

use crate::{
    git::Git,
    scm,
    settings::{CheckDef, Settings, folder_matches, glob, state_dir},
};
use regex::Regex;
use std::{
    collections::BTreeSet,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::OnceLock,
    time::{Duration, Instant},
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Commit,
    Push,
}

impl Phase {
    fn limit(self) -> Duration {
        match self {
            Phase::Commit => Duration::from_secs(90),
            Phase::Push => Duration::from_secs(15 * 60),
        }
    }
}

/// One check to run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Job {
    pub name: String,
    pub dir: PathBuf,
    pub program: String,
    pub args: Vec<String>,
    /// Run through the shell (a configured check).
    pub shell: bool,
    /// Runs code from the checkout itself: a build script, a plugin, the
    /// repo's own `node_modules/.bin`, a command the check names. Where a
    /// Docker sandbox could have written the checkout, that is the
    /// sandbox's code running on this machine, so such a check doesn't run
    /// there (see [`run_trusting`]).
    pub runs_repo_code: bool,
}

#[derive(Debug)]
pub struct Failed {
    pub name: String,
    pub excerpt: String,
    pub log: Option<PathBuf>,
}

#[derive(Debug, Default)]
pub struct Report {
    pub ran: usize,
    pub failed: Vec<Failed>,
    /// Checks that weren't run because they'd run the checkout's own code
    /// and a sandbox wrote the checkout.
    pub skipped: Vec<String>,
}

impl Report {
    pub fn ok(&self) -> bool {
        self.failed.is_empty()
    }

    /// The checks that weren't run, in one sentence ("" if none).
    pub fn skipped_note(&self) -> String {
        if self.skipped.is_empty() {
            return String::new();
        }
        format!(
            "not run on this machine, because a Docker sandbox wrote this checkout and they'd run its code here: {} (CI runs them)",
            self.skipped.join(", ")
        )
    }

    /// What the agent (or person) sees: one line when it passed.
    pub fn render(&self) -> String {
        let skipped = self.skipped_note();
        if self.ok() {
            let line = match self.ran {
                0 => String::new(),
                1 => "hex: 1 check passed".into(),
                n => format!("hex: {n} checks passed"),
            };
            return match (line.is_empty(), skipped.is_empty()) {
                (_, true) => line,
                (true, false) => format!("hex: {skipped}"),
                (false, false) => format!("{line}; {skipped}"),
            };
        }
        let mut out = format!("hex: {} of {} checks failed\n", self.failed.len(), self.ran);
        for f in &self.failed {
            out.push_str(&format!("✗ {}\n", f.name));
            for line in f.excerpt.lines() {
                out.push_str(&format!("  {line}\n"));
            }
            if let Some(log) = &f.log {
                out.push_str(&format!("  full log: {}\n", tilde(log)));
            }
        }
        if !skipped.is_empty() {
            out.push_str(&format!("{skipped}\n"));
        }
        out.trim_end().to_owned()
    }
}

fn tilde(p: &Path) -> String {
    if let Some(home) = dirs::home_dir()
        && let Ok(rest) = p.strip_prefix(&home)
    {
        return format!("~/{}", rest.display());
    }
    p.display().to_string()
}

/// Whether `program` can be run (on PATH, or a path that exists).
pub fn installed(program: &str) -> bool {
    let p = Path::new(program);
    if p.components().count() > 1 {
        return p.exists();
    }
    let Some(path) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&path).any(|dir| {
        let f = dir.join(program);
        f.is_file() || (cfg!(windows) && dir.join(format!("{program}.exe")).is_file())
    })
}

/// The nearest folder from `file`'s up to `root` holding `marker`.
fn nearest(root: &Path, file: &Path, marker: &str) -> Option<PathBuf> {
    let mut dir = root.join(file).parent()?.to_path_buf();
    loop {
        if dir.join(marker).exists() {
            return Some(dir);
        }
        if dir == root || !dir.pop() || !dir.starts_with(root) {
            return None;
        }
    }
}

fn any_exists(dir: &Path, names: &[&str]) -> bool {
    names.iter().any(|n| dir.join(n).exists())
}

const PRETTIER: &[&str] = &[
    ".prettierrc",
    ".prettierrc.json",
    ".prettierrc.yml",
    ".prettierrc.yaml",
    ".prettierrc.js",
    ".prettierrc.cjs",
    ".prettierrc.mjs",
    ".prettierrc.toml",
    "prettier.config.js",
    "prettier.config.cjs",
    "prettier.config.mjs",
];
const ESLINT: &[&str] = &[
    "eslint.config.js",
    "eslint.config.mjs",
    "eslint.config.cjs",
    "eslint.config.ts",
    ".eslintrc",
    ".eslintrc.js",
    ".eslintrc.cjs",
    ".eslintrc.json",
    ".eslintrc.yml",
];
const YAMLLINT: &[&str] = &[".yamllint", ".yamllint.yml", ".yamllint.yaml"];

fn ext(f: &Path) -> &str {
    f.extension().and_then(|e| e.to_str()).unwrap_or("")
}

fn rel(files: &[&Path], dir: &Path, root: &Path) -> Vec<String> {
    files
        .iter()
        .filter_map(|f| {
            root.join(f)
                .strip_prefix(dir)
                .ok()
                .map(|p| p.to_string_lossy().into_owned())
        })
        .collect()
}

fn job(name: impl Into<String>, dir: &Path, program: &str, args: &[&str]) -> Job {
    Job {
        name: name.into(),
        dir: dir.to_path_buf(),
        program: program.into(),
        args: args.iter().map(|a| (*a).to_owned()).collect(),
        shell: false,
        runs_repo_code: false,
    }
}

/// A [`job`] that runs code from the checkout itself.
fn code_job(name: impl Into<String>, dir: &Path, program: &str, args: &[&str]) -> Job {
    Job {
        runs_repo_code: true,
        ..job(name, dir, program, args)
    }
}

/// Built-in jobs for `files` (relative to `root`).
/// `list` grouped by the folder each runs in: the nearest with `marker`,
/// or the file's own folder.
fn group_by<'a>(
    root: &Path,
    list: &[&'a Path],
    marker: Option<&str>,
) -> Vec<(PathBuf, Vec<&'a Path>)> {
    let mut groups: Vec<(PathBuf, Vec<&'a Path>)> = Vec::new();
    for f in list {
        let dir = match marker {
            Some(m) => nearest(root, f, m),
            None => root.join(f).parent().map(Path::to_path_buf),
        };
        let Some(dir) = dir else { continue };
        match groups.iter_mut().find(|(d, _)| *d == dir) {
            Some((_, l)) => l.push(f),
            None => groups.push((dir, vec![f])),
        }
    }
    groups
}

pub fn builtin<'a>(
    settings: &Settings,
    root: &Path,
    files: &'a [PathBuf],
    phase: Phase,
) -> Vec<Job> {
    let on = |id: &str| settings.rule_on(id);
    let mut jobs = Vec::new();
    let has = |want: &[&str]| -> Vec<&'a Path> {
        files
            .iter()
            .map(PathBuf::as_path)
            .filter(|f| want.contains(&ext(f)) && root.join(f).exists())
            .collect()
    };
    let group = |list: &[&'a Path], marker: Option<&str>| group_by(root, list, marker);
    let short = |dir: &Path| {
        let r = dir.strip_prefix(root).unwrap_or(dir).display().to_string();
        if r.is_empty() { ".".to_owned() } else { r }
    };

    // Terraform: per folder of .tf files.
    let tf = has(&["tf", "tfvars"]);
    if !tf.is_empty() && installed("terraform") {
        for (dir, _) in group(&tf, None) {
            match phase {
                Phase::Commit if on("terraform-fmt") => jobs.push(job(
                    format!("terraform fmt ({})", short(&dir)),
                    &dir,
                    "terraform",
                    &["fmt", "-check", "-no-color"],
                )),
                Phase::Push if on("terraform-validate") && dir.join(".terraform").exists() => jobs
                    .push(code_job(
                        format!("terraform validate ({})", short(&dir)),
                        &dir,
                        "terraform",
                        &["validate", "-no-color"],
                    )),
                _ => {}
            }
        }
    }
    if phase == Phase::Push && !tf.is_empty() && on("tflint") && installed("tflint") {
        for (dir, _) in group(&tf, None) {
            jobs.push(code_job(
                format!("tflint ({})", short(&dir)),
                &dir,
                "tflint",
                &["--no-color"],
            ));
        }
    }

    // Rust: per package.
    let rs = has(&["rs"]);
    if !rs.is_empty() && installed("cargo") {
        for (dir, _) in group(&rs, Some("Cargo.toml")) {
            match phase {
                Phase::Commit if on("cargo-fmt") => jobs.push(job(
                    format!("cargo fmt ({})", short(&dir)),
                    &dir,
                    "cargo",
                    &["fmt", "--check"],
                )),
                Phase::Push if on("clippy") => jobs.push(code_job(
                    format!("clippy ({})", short(&dir)),
                    &dir,
                    "cargo",
                    &["clippy", "--quiet", "--all-targets", "--", "-D", "warnings"],
                )),
                _ => {}
            }
        }
    }

    // JavaScript / TypeScript: the package's own tools only.
    let js = has(&["ts", "tsx", "js", "jsx", "mjs", "cjs"]);
    for (dir, list) in group(&js, Some("package.json")) {
        let bin = |t: &str| dir.join("node_modules/.bin").join(t);
        let files = rel(&list, &dir, root);
        let files: Vec<&str> = files.iter().map(String::as_str).collect();
        match phase {
            Phase::Commit
                if on("prettier") && any_exists(&dir, PRETTIER) && bin("prettier").exists() =>
            {
                let mut args = vec!["--check"];
                args.extend(&files);
                jobs.push(code_job(
                    format!("prettier ({})", short(&dir)),
                    &dir,
                    &bin("prettier").to_string_lossy(),
                    &args,
                ));
            }
            Phase::Push => {
                if on("eslint") && any_exists(&dir, ESLINT) && bin("eslint").exists() {
                    let mut args = vec!["--no-color"];
                    args.extend(&files);
                    jobs.push(code_job(
                        format!("eslint ({})", short(&dir)),
                        &dir,
                        &bin("eslint").to_string_lossy(),
                        &args,
                    ));
                }
                if on("tsc") && dir.join("tsconfig.json").exists() && bin("tsc").exists() {
                    jobs.push(code_job(
                        format!("tsc ({})", short(&dir)),
                        &dir,
                        &bin("tsc").to_string_lossy(),
                        &["--noEmit", "--pretty", "false"],
                    ));
                }
            }
            _ => {}
        }
    }

    // Python.
    let py = has(&["py"]);
    if !py.is_empty() && installed("ruff") {
        let files: Vec<String> = py
            .iter()
            .map(|f| f.to_string_lossy().into_owned())
            .collect();
        let mut args: Vec<&str> = match phase {
            Phase::Commit if on("ruff-format") => vec!["format", "--check"],
            Phase::Push if on("ruff") => vec!["check", "--no-fix"],
            _ => vec![],
        };
        if !args.is_empty() {
            args.extend(files.iter().map(String::as_str));
            let name = if phase == Phase::Commit {
                "ruff format"
            } else {
                "ruff"
            };
            jobs.push(job(name, root, "ruff", &args));
        }
    }

    // Shell and YAML, at push.
    if phase == Phase::Push {
        let sh = has(&["sh", "bash"]);
        if !sh.is_empty() && on("shellcheck") && installed("shellcheck") {
            let files: Vec<String> = sh
                .iter()
                .map(|f| f.to_string_lossy().into_owned())
                .collect();
            let mut args = vec!["--color=never"];
            args.extend(files.iter().map(String::as_str));
            jobs.push(job("shellcheck", root, "shellcheck", &args));
        }
        let yml = has(&["yml", "yaml"]);
        if !yml.is_empty() && on("yamllint") && any_exists(root, YAMLLINT) && installed("yamllint")
        {
            let files: Vec<String> = yml
                .iter()
                .map(|f| f.to_string_lossy().into_owned())
                .collect();
            let mut args = vec!["--format", "parsable"];
            args.extend(files.iter().map(String::as_str));
            jobs.push(job("yamllint", root, "yamllint", &args));
        }
    }
    jobs
}

/// The checks from git.toml that apply to this repo, phase and files.
pub fn configured(
    settings: &Settings,
    root: &Path,
    remote_urls: &[String],
    files: &[PathBuf],
    phase: Phase,
) -> Vec<Job> {
    settings
        .checks
        .iter()
        .filter(|c| applies(c, root, remote_urls, files, phase, &settings.hosts))
        .map(|c| Job {
            name: c.name.clone(),
            dir: c
                .dir
                .as_deref()
                .map(|d| root.join(d))
                .unwrap_or_else(|| root.to_path_buf()),
            program: c.run.clone(),
            args: vec![],
            shell: true,
            runs_repo_code: true,
        })
        .collect()
}

fn applies(
    c: &CheckDef,
    root: &Path,
    remote_urls: &[String],
    files: &[PathBuf],
    phase: Phase,
    hosts: &std::collections::BTreeMap<String, String>,
) -> bool {
    let want = match c.when.as_deref() {
        Some("commit") => Phase::Commit,
        _ => Phase::Push,
    };
    if want != phase || c.run.trim().is_empty() {
        return false;
    }
    if let Some(pat) = &c.remote {
        let re = glob(pat);
        if !remote_urls.iter().any(|u| {
            re.is_match(&scm::normalize(u))
                || scm::parse(u, hosts).is_some_and(|r| re.is_match(&r.key()))
        }) {
            return false;
        }
    }
    if let Some(pat) = &c.folder
        && !folder_matches(pat, root)
    {
        return false;
    }
    match &c.files {
        Some(pat) => {
            let re = glob(pat);
            files
                .iter()
                .any(|f| re.is_match(&f.to_string_lossy().replace('\\', "/")))
        }
        None => !files.is_empty(),
    }
}

fn ansi() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"\x1b\[[0-9;?]*[ -/]*[@-~]|\x1b\][^\x07]*\x07|\r").unwrap())
}

/// Tokens and secrets taken out of output before it's shown or logged.
pub fn redact(text: &str) -> String {
    static R: OnceLock<Vec<Regex>> = OnceLock::new();
    let rules = R.get_or_init(|| {
        [
            r"gh[pousr]_[A-Za-z0-9]{20,}",
            r"github_pat_[A-Za-z0-9_]{20,}",
            r"(?i)((?:token|password|passwd|secret|pat|api[_-]?key)\s*[:=]\s*)\S+",
            r"(?i)(authorization:\s*(?:bearer|basic)\s+)\S+",
            r"https://[^/\s:@]+:[^/\s@]+@",
        ]
        .iter()
        .map(|r| Regex::new(r).unwrap())
        .collect()
    });
    let mut out = text.to_owned();
    for (i, re) in rules.iter().enumerate() {
        out = match i {
            2 | 3 => re.replace_all(&out, "${1}[hidden]").into_owned(),
            4 => re.replace_all(&out, "https://[hidden]@").into_owned(),
            _ => re.replace_all(&out, "[hidden]").into_owned(),
        };
    }
    out
}

/// The lines that matter: from the first error-looking line, else the
/// start; at most `max` lines.
pub fn excerpt(output: &str, max: usize) -> String {
    let lines: Vec<&str> = output.lines().filter(|l| !l.trim().is_empty()).collect();
    let start = lines
        .iter()
        .position(|l| {
            let l = l.to_lowercase();
            l.contains("error")
                || l.contains("fail")
                || l.contains("warning:")
                || l.starts_with("would reformat")
        })
        .unwrap_or(0);
    let mut out: Vec<&str> = lines[start..].iter().take(max).copied().collect();
    if lines.len() - start > max {
        out.push("…");
    }
    out.join("\n")
}

fn log_path(root: &Path, name: &str) -> Option<PathBuf> {
    let repo = root.file_name()?.to_string_lossy().into_owned();
    let dir = state_dir()?.join("logs").join(repo);
    std::fs::create_dir_all(&dir).ok()?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let slug: String = name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    Some(dir.join(format!("{stamp}-{}-{slug}.log", std::process::id())))
}

/// Run one job: `Ok(())` or its (cleaned) output.
fn run_job(j: &Job, phase: Phase) -> Result<(), String> {
    let mut cmd = if j.shell {
        if cfg!(windows) {
            let mut c = Command::new("cmd");
            c.args(["/C", &j.program]);
            c
        } else {
            let mut c = Command::new("sh");
            c.args(["-c", &j.program]);
            c
        }
    } else {
        let mut c = Command::new(&j.program);
        c.args(&j.args);
        c
    };
    cmd.current_dir(&j.dir)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("GIT_EDITOR", "true")
        .env("NO_COLOR", "1")
        .env("CLICOLOR", "0")
        .env("TERM", "dumb");
    // A check finds its repo from its folder (git's own GIT_DIR is relative
    // to the hook's). The index stays the hook's, so a partial commit's
    // checks see what's being committed; made absolute for other folders.
    let index = std::env::var_os("GIT_INDEX_FILE").map(PathBuf::from);
    for var in crate::git::LOCAL_ENV {
        cmd.env_remove(var);
    }
    if let Some(index) = index {
        let abs = if index.is_absolute() {
            index
        } else {
            std::env::current_dir().unwrap_or_default().join(index)
        };
        cmd.env("GIT_INDEX_FILE", abs);
    }
    run_command(cmd, phase.limit())
}

/// How long to wait for a finished check's output to end. A leftover
/// background process can hold the pipes open for good.
const PIPE_GRACE: Duration = Duration::from_secs(2);

/// Run `cmd` (stdout and stderr piped) for at most `limit`: `Ok(())`, or its
/// cleaned output if it fails or runs out of time. On a timeout the whole
/// process tree is killed (the check's children are in its own process
/// group), not just the program, so a hung test run can't outlive the limit.
fn run_command(mut cmd: Command, limit: Duration) -> Result<(), String> {
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(&mut cmd, 0);
    let mut child = cmd.spawn().map_err(|e| format!("couldn't start: {e}"))?;
    let mut out = child.stdout.take();
    let mut err = child.stderr.take();
    let (otx, orx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut text = String::new();
        if let Some(o) = out.as_mut() {
            let _ = o.read_to_string(&mut text);
        }
        let _ = otx.send(text);
    });
    let (etx, erx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut text = String::new();
        if let Some(e) = err.as_mut() {
            let _ = e.read_to_string(&mut text);
        }
        let _ = etx.send(text);
    });
    let deadline = Instant::now() + limit;
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) if Instant::now() > deadline => {
                kill_tree(&mut child);
                let _ = child.wait();
                break None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(_) => break None,
        }
    };
    let text = format!(
        "{}{}",
        orx.recv_timeout(PIPE_GRACE).unwrap_or_default(),
        erx.recv_timeout(PIPE_GRACE).unwrap_or_default()
    );
    let text = redact(&ansi().replace_all(&text, ""));
    match status {
        Some(s) if s.success() => Ok(()),
        Some(_) => Err(text),
        None => Err(format!("stopped after {}s\n{text}", limit.as_secs())),
    }
}

/// Kill `child` and, on unix, everything in its process group.
fn kill_tree(child: &mut std::process::Child) {
    #[cfg(unix)]
    if let Ok(pid) = i32::try_from(child.id()) {
        // SAFETY: kill(2) on a group id we made with process_group(0).
        unsafe {
            libc::kill(-pid, libc::SIGKILL);
        }
    }
    let _ = child.kill();
}

/// Run `jobs`, collecting failures.
pub fn run(jobs: &[Job], root: &Path, phase: Phase) -> Report {
    run_trusting(jobs, root, phase, true)
}

/// [`run`], but with `trust_checkout` false the checks that would run the
/// checkout's own code are left out and named in [`Report::skipped`]: for a
/// checkout a Docker sandbox could have written (docs/SANDBOX.md).
pub fn run_trusting(jobs: &[Job], root: &Path, phase: Phase, trust_checkout: bool) -> Report {
    let mut report = Report::default();
    for j in jobs {
        if j.runs_repo_code && !trust_checkout {
            report.skipped.push(j.name.clone());
            continue;
        }
        report.ran += 1;
        if let Err(text) = run_job(j, phase) {
            let log = log_path(root, &j.name);
            if let Some(path) = &log {
                let _ = std::fs::write(path, &text);
            }
            report.failed.push(Failed {
                name: j.name.clone(),
                excerpt: excerpt(&text, 20),
                log,
            });
        }
    }
    report
}

/// Files staged for this commit (added, copied, modified, renamed).
pub fn staged_files(git: &Git) -> Vec<PathBuf> {
    git.ok(&[
        "diff",
        "--cached",
        "--name-only",
        "--diff-filter=ACMR",
        "-z",
    ])
    .map(|s| {
        s.split('\0')
            .filter(|f| !f.is_empty())
            .map(PathBuf::from)
            .collect()
    })
    .unwrap_or_default()
}

/// Files changed between `base` (None: the empty tree) and `commit`.
pub fn changed_files(git: &Git, base: Option<&str>, commit: &str) -> Vec<PathBuf> {
    let empty = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";
    let range = [base.unwrap_or(empty), commit];
    git.ok(&[
        "diff",
        "--name-only",
        "--diff-filter=ACMR",
        "-z",
        range[0],
        range[1],
    ])
    .map(|s| {
        s.split('\0')
            .filter(|f| !f.is_empty())
            .map(PathBuf::from)
            .collect()
    })
    .unwrap_or_default()
}

/// While checks run on a commit's staged content, changes that aren't
/// staged (to staged files) are set aside and put back after. hex keeps
/// an exact copy of each such file (not a patch), and puts it back only if
/// nothing else changed the file while the checks ran; otherwise the copy
/// stays in hex's logs folder and the hook says where.
pub struct Aside {
    /// (file in the repo, its copy, what it held once reset to staged).
    kept: Vec<(String, PathBuf, Vec<u8>)>,
    dir: Option<PathBuf>,
}

impl Aside {
    pub fn take(git: &Git, root: &Path, staged: &[PathBuf]) -> Result<Self, String> {
        let unstaged: BTreeSet<String> = git
            .ok(&["diff", "--name-only", "-z"])
            .map(|s| {
                s.split('\0')
                    .filter(|f| !f.is_empty())
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        let files: Vec<String> = staged
            .iter()
            .map(|f| f.to_string_lossy().into_owned())
            .filter(|f| unstaged.contains(f))
            // A file deleted but not staged as deleted is left as it is.
            .filter(|f| root.join(f).is_file())
            .collect();
        if files.is_empty() {
            return Ok(Self {
                kept: vec![],
                dir: None,
            });
        }
        let dir = log_path(root, "unstaged").ok_or("no folder to keep unstaged changes in")?;
        let mut kept = Vec::new();
        for f in &files {
            let copy = dir.join(f);
            if let Some(parent) = copy.parent() {
                std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
            }
            std::fs::copy(root.join(f), &copy)
                .map_err(|e| format!("couldn't keep a copy of {f}: {e}"))?;
            kept.push((f.clone(), copy, Vec::new()));
        }
        let mut args = vec!["restore", "--worktree", "--"];
        args.extend(files.iter().map(String::as_str));
        git.run(&args).map_err(|e| e.to_string())?;
        // What the checks are given, to tell later whether anything else
        // wrote the file meanwhile.
        for (f, _, reset) in &mut kept {
            *reset = std::fs::read(root.join(f.as_str())).unwrap_or_default();
        }
        Ok(Self {
            kept,
            dir: Some(dir),
        })
    }

    /// Where the copies are kept, if any were needed.
    pub fn kept_in(&self) -> Option<&Path> {
        self.dir.as_deref()
    }

    /// Put the unstaged changes back.
    pub fn restore(self, root: &Path) -> Result<(), String> {
        let Some(dir) = &self.dir else {
            return Ok(());
        };
        let mut left = Vec::new();
        let mut lost = Vec::new();
        for (f, copy, reset) in &self.kept {
            // Still what the checks were given? Then nothing else wrote it.
            let now = std::fs::read(root.join(f));
            if !now.as_ref().is_ok_and(|n| n == reset) {
                left.push(f.clone());
            } else if let Err(e) = std::fs::copy(copy, root.join(f)) {
                lost.push(format!("{f} ({e})"));
            }
        }
        if !lost.is_empty() {
            return Err(format!(
                "couldn't put your unstaged edits back to {}; the copies were in {}",
                lost.join(", "),
                tilde(dir)
            ));
        }
        if left.is_empty() {
            let _ = std::fs::remove_dir_all(dir);
            Ok(())
        } else {
            Err(format!(
                "{} changed while the checks ran, so your unstaged edits weren't put back; copies are in {}",
                left.join(", "),
                tilde(dir)
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn a_timeout_ends_the_whole_check() {
        // The shell's own child holds the output pipes open; killing just
        // the shell used to leave the run waiting on them.
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "sleep 30 & sleep 30"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let started = Instant::now();
        let err = run_command(cmd, Duration::from_millis(300)).unwrap_err();
        assert!(err.starts_with("stopped after"), "{err}");
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "waited on the pipes"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_passing_check_with_a_background_job_still_finishes() {
        let mut cmd = Command::new("sh");
        cmd.args(["-c", "sleep 30 & echo ok"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let started = Instant::now();
        assert!(run_command(cmd, Duration::from_secs(10)).is_ok());
        assert!(started.elapsed() < Duration::from_secs(6));
    }
    #[cfg(unix)]
    use crate::git::test_repo;

    /// One state folder for the whole test run (env is process-wide, so a
    /// folder that goes away with one test would pull it from under
    /// another).
    #[cfg(unix)]
    fn test_state_dir() {
        static DIR: OnceLock<PathBuf> = OnceLock::new();
        DIR.get_or_init(|| {
            let d = std::env::temp_dir().join(format!("hex-git-tests-{}", std::process::id()));
            std::fs::create_dir_all(&d).unwrap();
            // SAFETY: set once, before any test reads it through this helper.
            unsafe { std::env::set_var(crate::settings::ENV_STATE_DIR, &d) };
            d
        });
    }

    #[test]
    fn output_is_quiet_on_success_and_short_on_failure() {
        let ok = Report {
            ran: 3,
            failed: vec![],
            skipped: vec![],
        };
        assert_eq!(ok.render(), "hex: 3 checks passed");
        assert_eq!(Report::default().render(), "");
        let long: String = (0..50).map(|i| format!("line {i}\n")).collect();
        let text = format!("compiling\n\x1b[31merror\x1b[0m: bad thing\n{long}");
        let clean = ansi().replace_all(&text, "").into_owned();
        let e = excerpt(&clean, 20);
        assert!(e.starts_with("error: bad thing"));
        assert_eq!(e.lines().count(), 21);
        assert!(e.ends_with('…'));
    }

    #[test]
    fn secrets_are_hidden() {
        let t = redact("token=abc123 ghp_abcdefghijklmnopqrstuvwxyz https://me:pw@host/x");
        assert!(
            !t.contains("abc123") && !t.contains("ghp_") && !t.contains(":pw@"),
            "{t}"
        );
    }

    #[test]
    fn configured_checks_follow_their_filters() {
        let s: Settings = toml::from_str(
            r#"
            [[checks]]
            name = "tf docs"
            run = "true"
            files = "**/*.tf"
            [[checks]]
            name = "work only"
            run = "true"
            remote = "dev.azure.com/company/**"
            [[checks]]
            name = "commit one"
            run = "true"
            when = "commit"
            "#,
        )
        .unwrap();
        let root = Path::new("/r");
        let tf = vec![PathBuf::from("infra/main.tf")];
        let names = |urls: &[String], files: &[PathBuf], phase| {
            configured(&s, root, urls, files, phase)
                .into_iter()
                .map(|j| j.name)
                .collect::<Vec<_>>()
        };
        assert_eq!(names(&[], &tf, Phase::Push), vec!["tf docs"]);
        let work = ["https://dev.azure.com/company/p/_git/r".to_owned()];
        assert_eq!(names(&work, &tf, Phase::Push), vec!["tf docs", "work only"]);
        assert_eq!(
            names(&[], &[PathBuf::from("a.rs")], Phase::Commit),
            vec!["commit one"]
        );
        assert!(
            names(&[], &[], Phase::Commit).is_empty(),
            "nothing changed, nothing runs"
        );
    }

    // The checks are `sh` commands.
    #[cfg(unix)]
    #[test]
    fn checks_see_only_what_is_staged_and_unstaged_work_comes_back() {
        test_state_dir();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let git = test_repo(root);
        std::fs::write(root.join("a.txt"), "one\n").unwrap();
        git.run(&["add", "a.txt"]).unwrap();
        std::fs::write(root.join("a.txt"), "one\nunstaged\n").unwrap();
        let staged = staged_files(&git);
        assert_eq!(staged, vec![PathBuf::from("a.txt")]);
        let aside = Aside::take(&git, root, &staged).unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join("a.txt")).unwrap(),
            "one\n"
        );
        let jobs = vec![Job {
            name: "no unstaged".into(),
            dir: root.to_path_buf(),
            program: "! grep -q unstaged a.txt".into(),
            args: vec![],
            shell: true,
            runs_repo_code: true,
        }];
        let report = run(&jobs, root, Phase::Commit);
        assert!(report.ok(), "{}", report.render());
        aside.restore(root).unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join("a.txt")).unwrap(),
            "one\nunstaged\n"
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_edit_made_while_checks_run_is_never_overwritten() {
        test_state_dir();
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let git = test_repo(root);
        std::fs::write(root.join("a.txt"), "one\n").unwrap();
        git.run(&["add", "a.txt"]).unwrap();
        std::fs::write(root.join("a.txt"), "one\nmine\n").unwrap();
        let aside = Aside::take(&git, root, &staged_files(&git)).unwrap();
        let kept_in = aside.kept_in().unwrap().to_path_buf();
        // Something writes the file while the checks run.
        std::fs::write(root.join("a.txt"), "theirs\n").unwrap();
        let err = aside.restore(root).unwrap_err();
        assert!(err.contains("a.txt changed while the checks ran"), "{err}");
        assert_eq!(
            std::fs::read_to_string(root.join("a.txt")).unwrap(),
            "theirs\n"
        );
        // And the unstaged edit is still kept.
        let kept = walk(&kept_in);
        assert!(
            kept.iter()
                .any(|p| std::fs::read_to_string(p).ok().as_deref() == Some("one\nmine\n")),
            "{kept:?}"
        );
    }

    #[cfg(unix)]
    fn walk(dir: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                out.extend(walk(&p));
            } else {
                out.push(p);
            }
        }
        out
    }

    // The checks are `sh` commands.
    #[cfg(unix)]
    #[test]
    fn failing_checks_are_reported_with_a_log() {
        let dir = tempfile::tempdir().unwrap();
        let jobs = vec![
            Job {
                name: "good".into(),
                dir: dir.path().to_path_buf(),
                program: "true".into(),
                args: vec![],
                shell: true,
                runs_repo_code: true,
            },
            Job {
                name: "bad".into(),
                dir: dir.path().to_path_buf(),
                program: "echo 'error: it broke'; exit 3".into(),
                args: vec![],
                shell: true,
                runs_repo_code: true,
            },
        ];
        test_state_dir();
        let report = run(&jobs, dir.path(), Phase::Push);
        assert_eq!(report.ran, 2);
        let text = report.render();
        assert!(
            text.starts_with("hex: 1 of 2 checks failed\n✗ bad\n  error: it broke"),
            "{text}"
        );
        assert!(text.contains("full log:"));
    }

    fn touch_job(name: &str, dir: &Path, marker: &str, code: bool) -> Job {
        Job {
            name: name.into(),
            dir: dir.to_path_buf(),
            program: format!("touch {marker}"),
            args: vec![],
            shell: true,
            runs_repo_code: code,
        }
    }

    /// A checkout a sandbox wrote must not run its own code on this machine:
    /// the checks that would are left out, named, and never started.
    #[test]
    fn an_untrusted_checkout_does_not_run_its_own_code() {
        let dir = tempfile::tempdir().unwrap();
        let jobs = vec![
            touch_job("fmt", dir.path(), "fmt-ran", false),
            touch_job("clippy", dir.path(), "clippy-ran", true),
            touch_job("eslint", dir.path(), "eslint-ran", true),
        ];
        let report = run_trusting(&jobs, dir.path(), Phase::Push, false);
        assert!(report.ok());
        assert_eq!(report.ran, 1);
        assert_eq!(report.skipped, ["clippy", "eslint"]);
        assert!(dir.path().join("fmt-ran").exists());
        assert!(!dir.path().join("clippy-ran").exists());
        assert!(!dir.path().join("eslint-ran").exists());
        let said = report.render();
        assert!(
            said.starts_with("hex: 1 check passed; not run on this machine"),
            "{said}"
        );
        assert!(
            said.contains("clippy, eslint") && said.contains("CI runs them"),
            "{said}"
        );

        // Trusted, everything runs and nothing is said about skipping.
        let all = run(&jobs, dir.path(), Phase::Push);
        assert_eq!((all.ran, all.skipped.len()), (3, 0));
        assert!(dir.path().join("clippy-ran").exists());
        assert_eq!(all.render(), "hex: 3 checks passed");
    }

    #[test]
    fn skipped_checks_are_said_even_when_nothing_else_ran() {
        let report = Report {
            ran: 0,
            failed: vec![],
            skipped: vec!["clippy (.)".into()],
        };
        assert!(
            report.render().starts_with("hex: not run on this machine"),
            "{}",
            report.render()
        );
        // And on failure they come after the failures.
        let failed = Report {
            ran: 1,
            failed: vec![Failed {
                name: "cargo fmt".into(),
                excerpt: "bad".into(),
                log: None,
            }],
            skipped: vec!["eslint (.)".into()],
        };
        let text = failed.render();
        assert!(
            text.contains("✗ cargo fmt") && text.ends_with("(CI runs them)"),
            "{text}"
        );
    }

    /// Which built-in checks run code from the checkout itself (a build
    /// script, a plugin, the repo's own `node_modules/.bin`) and so can't
    /// run for a checkout a sandbox wrote.
    #[test]
    fn built_in_checks_that_run_the_checkouts_code_are_marked() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::write(root.join("Cargo.toml"), "[package]\nname='x'\n").unwrap();
        std::fs::write(root.join("a.rs"), "").unwrap();
        std::fs::write(root.join("package.json"), "{}").unwrap();
        std::fs::write(root.join("a.ts"), "").unwrap();
        std::fs::write(root.join("tsconfig.json"), "{}").unwrap();
        std::fs::write(root.join("eslint.config.js"), "").unwrap();
        std::fs::create_dir_all(root.join("node_modules/.bin")).unwrap();
        for tool in ["eslint", "tsc", "prettier"] {
            std::fs::write(root.join("node_modules/.bin").join(tool), "").unwrap();
        }
        std::fs::write(root.join(".prettierrc"), "{}").unwrap();
        std::fs::write(root.join("a.sh"), "").unwrap();
        std::fs::write(root.join("a.py"), "").unwrap();
        let files: Vec<PathBuf> = ["a.rs", "a.ts", "a.sh", "a.py"].map(PathBuf::from).into();
        let settings = Settings::default();

        let push = builtin(&settings, root, &files, Phase::Push);
        let commit = builtin(&settings, root, &files, Phase::Commit);
        let named = |jobs: &[Job], what: &str| {
            jobs.iter()
                .find(|j| j.name.starts_with(what))
                .unwrap_or_else(|| {
                    panic!(
                        "no {what} job in {:?}",
                        jobs.iter().map(|j| &j.name).collect::<Vec<_>>()
                    )
                })
                .runs_repo_code
        };
        // They run the checkout's code: build.rs and proc macros, plugins and
        // config, the repo's own binaries.
        if installed("cargo") {
            assert!(named(&push, "clippy"));
        }
        assert!(named(&push, "eslint"));
        assert!(named(&push, "tsc"));
        assert!(named(&commit, "prettier"));
        // They run an installed tool on files and data-only config.
        if installed("cargo") {
            assert!(!named(&commit, "cargo fmt"));
        }
        if installed("shellcheck") {
            assert!(!named(&push, "shellcheck"));
        }
        if installed("ruff") {
            assert!(!named(&push, "ruff"));
        }
    }

    /// Checks from git.toml run commands in the checkout.
    #[test]
    fn configured_checks_count_as_running_the_checkouts_code() {
        let dir = tempfile::tempdir().unwrap();
        let settings = Settings {
            checks: vec![CheckDef {
                name: "tests".into(),
                run: "npm test".into(),
                ..CheckDef::default()
            }],
            ..Settings::default()
        };
        let jobs = configured(
            &settings,
            dir.path(),
            &[],
            &[PathBuf::from("a.txt")],
            Phase::Push,
        );
        assert_eq!(jobs.len(), 1);
        assert!(jobs[0].runs_repo_code);
    }
}
