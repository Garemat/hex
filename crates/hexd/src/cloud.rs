//! Sessions in Docker's cloud sandboxes (docs/SANDBOX.md, "Cloud
//! sandboxes"): `sbx --cloud`, which shares nothing with this machine.
//!
//! Code goes in as a git bundle of the session's branch, cloned at the
//! same path as here. Commits come back as bundles, fetched (checked, hooks
//! off) into `refs/hex/cloud/<session>` only, never checked out here; hex
//! pushes that exact commit where the repo pushes after a commit, and the
//! developer brings them into the worktree when they choose. Transcripts
//! are copied out into a staging folder, checked, then moved into the
//! session's folder. No git credentials go to the cloud.

use crate::sandbox::{self, GUEST_HOME, Plan, Record};
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    time::{Duration, Instant},
};

/// How long a cloud sandbox lives without hex extending it; it stops (not
/// deleted) when it lapses, so nothing in it is lost. Short, so one hexd
/// can't extend (it quit, crashed, the machine went down) isn't billed
/// for long.
const TTL: &str = "30m";
/// Extend the TTL by this much when less than [`TTL_LOW`] is left.
const TTL_MORE: &str = "+30m";
const TTL_LOW: u64 = 15 * 60;
/// The most hex copies out at once (a bundle, a transcript folder).
const MAX_COPY: u64 = 512 * 1024 * 1024;
/// Where hex keeps its files inside.
const GUEST_HEX: &str = "/home/agent/.hex";

/// Docker's cloud sizes: name, vCPUs, memory. Billed per second by size.
pub const SIZES: &[(&str, u32, &str)] = &[
    ("micro", 1, "2g"),
    ("small", 2, "4g"),
    ("medium", 4, "8g"),
    ("large", 8, "16g"),
    ("xl", 16, "32g"),
];

/// The size to create a cloud sandbox at: the one asked for, else the
/// spell's, else settings' `[sandbox] cloud_size`, else `small`.
pub fn size(asked: Option<&str>, spell: Option<&str>) -> Result<String, String> {
    let setting = crate::approvals::setting_at(&["sandbox", "cloud_size"]);
    let name = asked
        .or(spell)
        .or(setting.as_deref())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("small")
        .trim()
        .to_ascii_lowercase();
    if SIZES.iter().any(|(n, ..)| *n == name) {
        Ok(name)
    } else {
        Err(format!(
            "{name:?} isn't a Docker cloud size: {}",
            SIZES
                .iter()
                .map(|(n, ..)| *n)
                .collect::<Vec<_>>()
                .join(", ")
        ))
    }
}

/// How long a cloud session sits idle before hex pauses it (stops its
/// sandbox until a key is typed): settings' `[sandbox] cloud_idle_minutes`,
/// else 5; 0 never pauses.
pub fn idle_limit_ms() -> Option<u64> {
    let minutes = crate::approvals::setting_value(&["sandbox", "cloud_idle_minutes"])
        .and_then(|v| v.as_float().or_else(|| v.as_integer().map(|i| i as f64)))
        .unwrap_or(5.0);
    (minutes > 0.0).then_some((minutes * 60_000.0) as u64)
}

/// Whether something inside a cloud sandbox is busy: its one-minute load
/// average is at least [`BUSY_LOAD`] (an agent waiting at its prompt sits
/// near 0; a test run or build doesn't). Unknown counts as not busy.
pub fn busy(name: &str) -> bool {
    let Some(sbx) = sandbox::sbx() else {
        return false;
    };
    exec(&sbx, name, "cat /proc/loadavg", &[], 30)
        .ok()
        .and_then(|out| load(&out))
        .is_some_and(|l| l >= BUSY_LOAD)
}

/// The one-minute load average from `/proc/loadavg`.
fn load(text: &str) -> Option<f64> {
    text.split_whitespace().next()?.parse().ok()
}

const BUSY_LOAD: f64 = 0.5;

/// What a cloud session needs brought in.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CloudPlan {
    pub branch: String,
    /// `user.name` / `user.email` for commits inside (not secrets).
    pub identity: Vec<(String, String)>,
    /// hex's programs it runs (hex-chat, hex-git), copied to the same path.
    pub uploads: Vec<PathBuf>,
    /// The tool's conversation folders (relative to its home).
    pub folders: Vec<PathBuf>,
    /// Hosts it may reach (the endpoint).
    pub allow: Vec<String>,
    /// Its size (one of [`SIZES`]), fixed when it's made.
    #[serde(default)]
    pub size: Option<String>,
}

/// Whether sessions can run in Docker's cloud here, or why not.
pub fn status() -> Result<(), String> {
    if !cfg!(unix) {
        return Err("Docker's cloud sandboxes need Linux or macOS in hex for now".into());
    }
    let sbx = sandbox::sbx().ok_or(
        "Docker Sandboxes (sbx) isn't installed: see docs.docker.com/ai/sandboxes/install",
    )?;
    let out = run_for(
        sandbox::sbx_cmd(&sbx, true).args(["ls", "--json", "--no-input"]),
        Duration::from_secs(20),
    )
    .ok_or("sbx didn't answer")?;
    if out.status.success() {
        return Ok(());
    }
    let err = String::from_utf8_lossy(&out.stderr);
    Err(if err.contains("subscription") {
        "Docker's cloud needs a Docker Agentic Platform account (agentic-platform.docker.com)"
            .into()
    } else {
        err.lines().next().unwrap_or("sbx failed").trim().to_owned()
    })
}

/// The branch checked out in `root`, if it has a commit.
pub fn branch(root: &Path) -> Option<String> {
    let git = hex_git::git::Git::at(root);
    git.head()?;
    git.branch()
}

/// The identity commits are made with here, for inside.
pub fn identity(root: &Path) -> Vec<(String, String)> {
    let git = hex_git::git::Git::at(root);
    ["user.name", "user.email"]
        .iter()
        .filter_map(|k| Some((k.to_string(), git.config(k)?)))
        .collect()
}

fn secret_name(name: &str) -> String {
    format!("hex-key-{}", name.trim_start_matches("hex-"))
}

/// How long to wait for a command's output to end once it has exited. A
/// background job it started can hold the pipes open for good.
const PIPE_GRACE: Duration = Duration::from_secs(1);

/// Run `cmd`, giving up (and killing it, with anything it started) after
/// `limit`. Its output is read while it runs (a pipe that fills would stop
/// it), and what a leftover background process keeps open is not waited for.
pub(crate) fn run_for(cmd: &mut Command, limit: Duration) -> Option<Output> {
    use std::{
        io::Read,
        sync::{Arc, atomic::AtomicBool, atomic::Ordering},
    };
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // Its own process group, so a timeout can take the whole tree.
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(cmd, 0);
    let mut child = cmd.spawn().ok()?;

    fn drain(
        mut pipe: impl Read + Send + 'static,
    ) -> (Arc<parking_lot::Mutex<Vec<u8>>>, Arc<AtomicBool>) {
        let buf = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let done = Arc::new(AtomicBool::new(false));
        let (b, d) = (buf.clone(), done.clone());
        std::thread::spawn(move || {
            let mut chunk = [0u8; 8192];
            while let Ok(n) = pipe.read(&mut chunk) {
                if n == 0 {
                    break;
                }
                b.lock().extend_from_slice(&chunk[..n]);
            }
            d.store(true, Ordering::SeqCst);
        });
        (buf, done)
    }
    let (out, out_done) = drain(child.stdout.take()?);
    let (err, err_done) = drain(child.stderr.take()?);

    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if start.elapsed() < limit => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                kill_tree(&mut child);
                let _ = child.wait();
                return None;
            }
        }
    };
    let grace = Instant::now() + PIPE_GRACE;
    while !(out_done.load(Ordering::SeqCst) && err_done.load(Ordering::SeqCst))
        && Instant::now() < grace
    {
        std::thread::sleep(Duration::from_millis(5));
    }
    let (stdout, stderr) = (
        std::mem::take(&mut *out.lock()),
        std::mem::take(&mut *err.lock()),
    );
    Some(Output {
        status,
        stdout,
        stderr,
    })
}

/// Kill `child` and, on unix, everything in its process group.
fn kill_tree(child: &mut std::process::Child) {
    #[cfg(unix)]
    {
        if let Ok(pid) = i32::try_from(child.id()) {
            // SAFETY: kill(2) with a group id we made (process_group(0)).
            unsafe {
                libc::kill(-pid, libc::SIGKILL);
            }
        }
    }
    let _ = child.kill();
}

/// `sbx --cloud` with `args`, within `secs`.
fn cloud(sbx: &Path, args: &[&str], secs: u64) -> Result<Output, String> {
    let out = run_for(
        sandbox::sbx_cmd(sbx, true).args(args).arg("--no-input"),
        Duration::from_secs(secs),
    )
    .ok_or_else(|| format!("sbx --cloud {} took too long", args.first().unwrap_or(&"")))?;
    if out.status.success() {
        Ok(out)
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_owned())
    }
}

/// A command inside, its arguments passed as `$1…` (never spliced into
/// the script).
fn exec(sbx: &Path, name: &str, script: &str, args: &[&str], secs: u64) -> Result<String, String> {
    let mut all = vec!["exec", name, "sh", "-c", script, "hex"];
    all.extend(args);
    // `exec` takes no --no-input after the command: build it by hand.
    let out = run_for(
        sandbox::sbx_cmd(sbx, true).args(&all),
        Duration::from_secs(secs),
    )
    .ok_or("the sandbox took too long to answer")?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_owned())
    }
}

/// Its state (`running`, `stopped` …), or `None` when there's no such
/// sandbox.
pub fn state(sbx: &Path, name: &str) -> Option<String> {
    let out = cloud(sbx, &["inspect", name, "--format", "json"], 30).ok()?;
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    v["state"].as_str().map(str::to_owned)
}

/// In the session's terminal: create or resume its cloud sandbox and bring
/// in what it needs (`hexd sandbox-run`).
pub fn ready(sbx: &Path, plan: &Plan, key: Option<&str>) -> Result<(), String> {
    let c = plan.cloud.as_ref().ok_or("not a cloud plan")?;
    let name = &plan.name;
    if state(sbx, name).is_some() {
        println!("hex: resuming cloud sandbox {name}…");
        // Just paused, it may still be stopping: sbx says to retry.
        let deadline = Instant::now() + Duration::from_secs(180);
        loop {
            match exec(sbx, name, "true", &[], 120) {
                Ok(_) => return Ok(()),
                Err(e)
                    if (e.contains("stopping")
                        || e.contains("hibernating")
                        || e.contains("retry"))
                        && Instant::now() < deadline =>
                {
                    std::thread::sleep(Duration::from_secs(3));
                }
                Err(e) => return Err(format!("couldn't resume {name}: {e}")),
            }
        }
    }
    // The key first: a cloud secret only reaches a sandbox created after
    // it, and sbx sets its placeholder there.
    if let (Some(s), Some(key)) = (&plan.secret, key) {
        use std::io::Write;
        let secret = secret_name(name);
        let _ = cloud(sbx, &["secret", "rm", &secret, "--sandbox", name, "-f"], 30);
        let ok = sandbox::sbx_cmd(sbx, true)
            .args(["secret", "set-custom", "--name", &secret, "--host", &s.host])
            .args(["--env", &s.env, "--sandbox", name, "--value-stdin"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .is_ok_and(|mut ch| {
                let wrote = ch
                    .stdin
                    .take()
                    .is_some_and(|mut i| i.write_all(key.as_bytes()).is_ok());
                wrote && ch.wait_with_output().is_ok_and(|o| o.status.success())
            });
        if !ok {
            return Err("couldn't give the cloud sandbox the endpoint key".into());
        }
    }
    let size = c.size.as_deref().unwrap_or("small");
    let (cpus, memory) = SIZES
        .iter()
        .find(|(n, ..)| *n == size)
        .map(|(_, c, m)| (*c, *m))
        .unwrap_or((2, "4g"));
    println!(
        "hex: creating cloud sandbox {name}, {size} ({cpus} vCPU, {memory}B; billed per second while it runs)…"
    );
    let cpus = cpus.to_string();
    let mut create = sandbox::sbx_cmd(sbx, true);
    create.args([
        "create",
        "--name",
        name,
        "--ttl",
        TTL,
        "--on-timeout",
        "stop",
        "--cpus",
        &cpus,
        "--memory",
        memory,
    ]);
    for host in &c.allow {
        create.args(["--allow-network", host]);
    }
    create.arg(&plan.kit);
    if !create.status().is_ok_and(|s| s.success()) {
        return Err(format!("couldn't create cloud sandbox {name}"));
    }
    seed(sbx, plan, c)
}

/// A new cloud sandbox: the branch (cloned at the same path as here), the
/// identity, hex's programs, and the session's conversation so far.
fn seed(sbx: &Path, plan: &Plan, c: &CloudPlan) -> Result<(), String> {
    let name = &plan.name;
    let dir = sandbox::dir_for(name).ok_or("no state folder")?;
    let staging = dir.join("out");
    std::fs::create_dir_all(&staging).map_err(|e| e.to_string())?;
    let bundle = staging.join("in.bundle");
    let _ = std::fs::remove_file(&bundle);
    let made = Command::new("git")
        .args(["-c", "core.hooksPath=/dev/null", "bundle", "create"])
        .arg(&bundle)
        .arg(format!("refs/heads/{}", c.branch))
        .current_dir(&plan.cwd)
        .stdin(Stdio::null())
        .output()
        .is_ok_and(|o| o.status.success());
    if !made {
        return Err(format!("couldn't bundle {}", c.branch));
    }
    println!("hex: copying {} in…", c.branch);
    exec(sbx, name, "mkdir -p \"$1\"", &[GUEST_HEX], 60)?;
    let guest_bundle = format!("{GUEST_HEX}/in.bundle");
    cloud(
        sbx,
        &[
            "cp",
            &bundle.display().to_string(),
            &format!("{name}:{guest_bundle}"),
        ],
        600,
    )?;
    let cwd = plan.cwd.display().to_string();
    exec(
        sbx,
        name,
        "sudo mkdir -p \"$1\" && sudo chown \"$(id -u):$(id -g)\" \"$1\" \
         && git clone -q -b \"$2\" \"$3\" \"$1\" && git -C \"$1\" remote remove origin",
        &[&cwd, &c.branch, &guest_bundle],
        600,
    )?;
    for (k, v) in &c.identity {
        exec(
            sbx,
            name,
            "git -C \"$1\" config \"$2\" \"$3\"",
            &[&cwd, k, v],
            60,
        )?;
    }
    for f in &c.uploads {
        let path = f.display().to_string();
        exec(
            sbx,
            name,
            "sudo mkdir -p \"$(dirname \"$1\")\" && sudo chown \"$(id -u):$(id -g)\" \"$(dirname \"$1\")\"",
            &[&path],
            60,
        )?;
        cloud(sbx, &["cp", &path, &format!("{name}:{path}")], 300)?;
        exec(sbx, name, "chmod +x \"$1\"", &[&path], 60)?;
    }
    // The conversation so far (a session coming back to a new sandbox).
    let home = sandbox::home_for(name).ok_or("no state folder")?;
    for rel in &c.folders {
        let here = home.join(rel);
        let has_files = std::fs::read_dir(&here).is_ok_and(|mut d| d.next().is_some());
        if !has_files {
            continue;
        }
        let guest = Path::new(GUEST_HOME).join(rel);
        let parent = guest.parent().unwrap_or(Path::new(GUEST_HOME));
        exec(
            sbx,
            name,
            "mkdir -p \"$1\"",
            &[&parent.display().to_string()],
            60,
        )?;
        cloud(
            sbx,
            &[
                "cp",
                &here.display().to_string(),
                &format!("{name}:{}", guest.display()),
            ],
            300,
        )?;
    }
    Ok(())
}

/// What a sync brought back.
#[derive(Debug, Default)]
pub struct Synced {
    /// The commit now in `refs/hex/cloud/<session>`, when it moved.
    pub imported: Option<String>,
}

/// Bring back a running cloud session's new commits and transcripts, and
/// keep it from lapsing while it runs (`last`: it's ending, so don't).
/// Blocks for at most a few minutes.
pub fn sync(name: &str, last: bool) -> Result<Synced, String> {
    let sbx = sandbox::sbx().ok_or("sbx isn't installed")?;
    let dir = sandbox::dir_for(name).ok_or("no state folder")?;
    let mut record = sandbox::read_record(&dir).ok_or("no record of that sandbox")?;
    if !record.cloud {
        return Err("not a cloud sandbox".into());
    }
    let mut synced = Synced::default();
    if let Some(tip) = import(&sbx, &dir, &record)? {
        record.imported = Some(tip.clone());
        sandbox::write_record(&dir, &record).map_err(|e| e.to_string())?;
        if let (Some(cwd), Some(branch)) = (&record.cwd, &record.branch) {
            hex_git::hook::push_commit_for_sandbox(cwd, branch, &tip);
        }
        synced.imported = Some(tip);
    }
    transcripts(&sbx, &dir, &record)?;
    if !last {
        keep_alive(&sbx, name);
    }
    Ok(synced)
}

/// The cloud branch's tip, fetched into `refs/hex/cloud/<session>` if it
/// moved. Returns it when it did.
fn import(sbx: &Path, dir: &Path, record: &Record) -> Result<Option<String>, String> {
    let (Some(cwd), Some(branch)) = (&record.cwd, &record.branch) else {
        return Ok(None);
    };
    let name = &record.name;
    let guest_cwd = cwd.display().to_string();
    let head = format!("refs/heads/{branch}");
    let tip = exec(
        sbx,
        name,
        "git -C \"$1\" rev-parse --verify -q \"$2\"",
        &[&guest_cwd, &head],
        60,
    )?;
    if !is_sha(&tip) {
        return Err(format!("the cloud's branch tip isn't a commit: {tip:?}"));
    }
    if record.imported.as_deref() == Some(tip.as_str()) {
        return Ok(None);
    }
    // Only what's new since the last import, when that's still its past
    // (else the whole branch: it was rewritten).
    let base = match &record.imported {
        Some(b) if is_sha(b) => exec(
            sbx,
            name,
            "git -C \"$1\" merge-base --is-ancestor \"$2\" \"$3\" && echo yes",
            &[&guest_cwd, b, &tip],
            60,
        )
        .ok()
        .filter(|o| o == "yes")
        .map(|_| b.clone()),
        _ => None,
    };
    let guest_bundle = format!("{GUEST_HEX}/out.bundle");
    let mut args = vec![guest_cwd.as_str(), guest_bundle.as_str(), head.as_str()];
    let not = base.as_ref().map(|b| format!("^{b}"));
    if let Some(n) = &not {
        args.push(n);
    }
    exec(
        sbx,
        name,
        "mkdir -p \"$(dirname \"$2\")\" && c=\"$1\" && b=\"$2\" && shift 2 && git -C \"$c\" bundle create -q \"$b\" \"$@\"",
        &args,
        600,
    )?;
    let staging = dir.join("in");
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging).map_err(|e| e.to_string())?;
    let local = staging.join("out.bundle");
    cloud(
        sbx,
        &[
            "cp",
            &format!("{name}:{guest_bundle}"),
            &local.display().to_string(),
        ],
        600,
    )?;
    let meta = std::fs::symlink_metadata(&local).map_err(|e| e.to_string())?;
    if !meta.file_type().is_file() || meta.len() > MAX_COPY {
        return Err("the cloud's bundle isn't a plain file of a sensible size".into());
    }
    let session = record.session.to_string();
    let ours = format!("refs/hex/cloud/{session}");
    let git = hex_git::git::Git::at(cwd);
    // A rewrite: keep what was there under a dated name.
    if let Some(old) = git.ok(&["rev-parse", "--verify", "-q", &ours])
        && base.is_none()
    {
        let _ = git.run(&[
            "update-ref",
            &format!("{ours}-{}", crate::session::now_ms()),
            &old,
        ]);
    }
    // Data only: checked objects, no hooks, into hex's own ref.
    let fetched = Command::new("git")
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "fetch.fsckObjects=true",
            "-c",
            "transfer.fsckObjects=true",
            "fetch",
            "--quiet",
            "--no-tags",
            "--no-write-fetch-head",
            "--force",
        ])
        .arg(&local)
        .arg(format!("{head}:{ours}"))
        .current_dir(cwd)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| e.to_string())?;
    let _ = std::fs::remove_dir_all(&staging);
    if !fetched.status.success() {
        return Err(format!(
            "fetching the cloud's commits: {}",
            String::from_utf8_lossy(&fetched.stderr).trim()
        ));
    }
    if git.ok(&["rev-parse", "--verify", "-q", &ours]).as_deref() != Some(tip.as_str()) {
        return Err("the cloud's commits didn't match what it reported".into());
    }
    Ok(Some(tip))
}

fn is_sha(s: &str) -> bool {
    (s.len() == 40 || s.len() == 64) && s.chars().all(|c| c.is_ascii_hexdigit())
}

/// The tool's conversation folders: copied out into staging, then only
/// plain files (no links, nothing outside the folder, size-capped) move
/// into the session's folder here, each by rename.
fn transcripts(sbx: &Path, dir: &Path, record: &Record) -> Result<(), String> {
    let home = dir.join("home");
    for rel in &record.folders {
        if rel.is_absolute() || rel.components().any(|c| c.as_os_str() == "..") {
            continue;
        }
        let staging = dir.join("in-t");
        let _ = std::fs::remove_dir_all(&staging);
        std::fs::create_dir_all(&staging).map_err(|e| e.to_string())?;
        let got = staging.join("x");
        let guest = Path::new(GUEST_HOME).join(rel);
        // Not there yet (nothing said): fine.
        if cloud(
            sbx,
            &[
                "cp",
                &format!("{}:{}", record.name, guest.display()),
                &got.display().to_string(),
            ],
            300,
        )
        .is_err()
        {
            let _ = std::fs::remove_dir_all(&staging);
            continue;
        }
        let files = checked_files(&got, MAX_COPY);
        let dest = home.join(rel);
        for f in files {
            let Ok(part) = f.strip_prefix(&got) else {
                continue;
            };
            let to = dest.join(part);
            if let Some(p) = to.parent() {
                let _ = std::fs::create_dir_all(p);
            }
            let _ = std::fs::rename(&f, &to);
        }
        let _ = std::fs::remove_dir_all(&staging);
    }
    Ok(())
}

/// Plain files under `root`, reached without links, within `cap` bytes in
/// all (nothing if over).
fn checked_files(root: &Path, cap: u64) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut total = 0u64;
    let mut stack = vec![root.to_path_buf()];
    let Ok(meta) = std::fs::symlink_metadata(root) else {
        return out;
    };
    if meta.file_type().is_file() {
        return if meta.len() <= cap {
            vec![root.to_path_buf()]
        } else {
            Vec::new()
        };
    }
    while let Some(d) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in entries.flatten() {
            let Ok(t) = e.file_type() else { continue };
            if t.is_dir() {
                stack.push(e.path());
            } else if t.is_file() {
                total += e.metadata().map(|m| m.len()).unwrap_or(0);
                if total > cap {
                    return Vec::new();
                }
                out.push(e.path());
            }
            // Links, sockets, devices: skipped.
        }
    }
    out
}

/// Extend its TTL while the session runs.
fn keep_alive(sbx: &Path, name: &str) {
    let Ok(out) = cloud(sbx, &["ttl", name, "--json"], 30) else {
        return;
    };
    let Ok(v) = serde_json::from_slice::<serde_json::Value>(&out.stdout) else {
        return;
    };
    let left = v["expires_in_seconds"].as_u64().unwrap_or(u64::MAX);
    let room = v["max_remaining_seconds"].as_u64().unwrap_or(0);
    if left < TTL_LOW && room > left && !v["stopped"].as_bool().unwrap_or(false) {
        let _ = cloud(sbx, &["ttl", TTL_MORE, name], 30);
    }
}

/// Stop it (not billed while stopped).
pub fn stop(sbx: &Path, name: &str) -> Result<(), String> {
    cloud(sbx, &["stop", name], 120).map(|_| ())
}

/// Remove it and its secret. `Ok` once both are gone.
pub fn remove(sbx: &Path, name: &str) -> Result<(), String> {
    // Just stopped, it's still settling ("hibernating"): sbx says to retry.
    let deadline = Instant::now() + Duration::from_secs(180);
    loop {
        match cloud(sbx, &["rm", "--force", name], 180) {
            Ok(_) => break,
            Err(e) if e.contains("not found") => break,
            Err(e)
                if (e.contains("hibernating") || e.contains("retry"))
                    && Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_secs(5));
            }
            Err(e) => return Err(e),
        }
    }
    match cloud(
        sbx,
        &["secret", "rm", &secret_name(name), "--sandbox", name, "-f"],
        30,
    ) {
        Ok(_) => Ok(()),
        Err(e) if e.contains("not found") || e.contains("No ") || e.contains("no ") => Ok(()),
        Err(e) => Err(e),
    }
}

/// Bring a cloud session's commits into its worktree here, when the
/// developer asks: a fast-forward only, hooks off.
pub fn take_commits(cwd: &Path, session: &str) -> Result<String, String> {
    let ours = format!("refs/hex/cloud/{session}");
    let out = Command::new("git")
        .args(["-c", "core.hooksPath=/dev/null", "merge", "--ff-only", "-q"])
        .arg(&ours)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| e.to_string())?;
    if out.status.success() {
        return Ok("brought the cloud's commits here".into());
    }
    let err = String::from_utf8_lossy(&out.stderr);
    Err(if err.contains("not something we can merge") {
        "nothing from the cloud yet".into()
    } else if err.contains("Not possible to fast-forward") || err.contains("diverg") {
        format!("this branch and the cloud's have both moved on: merge {ours} yourself")
    } else {
        err.lines()
            .next()
            .unwrap_or("git merge failed")
            .trim()
            .to_owned()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn load_is_read_from_proc() {
        assert_eq!(load("0.62 0.30 0.11 2/180 4321\n"), Some(0.62));
        assert!(load("0.03 0.01 0.00 1/90 77").is_some_and(|l| l < BUSY_LOAD));
        assert_eq!(load(""), None);
    }

    #[test]
    fn only_plain_files_come_back() {
        let t = tempfile::tempdir().unwrap();
        let root = t.path().join("x");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("sub/a.jsonl"), "{}").unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("/etc/passwd", root.join("link")).unwrap();
        let files = checked_files(&root, 1024);
        assert_eq!(files, vec![root.join("sub/a.jsonl")]);
        assert!(checked_files(&root, 1).is_empty(), "over the cap: nothing");
    }

    #[test]
    fn sizes_are_picked_in_order_and_checked() {
        assert_eq!(size(Some("large"), Some("micro")).unwrap(), "large");
        assert_eq!(size(None, Some("Medium")).unwrap(), "medium");
        assert!(
            size(Some("huge"), None)
                .unwrap_err()
                .contains("micro, small")
        );
    }

    #[test]
    fn shas_are_checked() {
        assert!(is_sha(&"a".repeat(40)));
        assert!(!is_sha("main"));
        assert!(!is_sha(&format!("{}\n", "a".repeat(40))));
    }
}

#[cfg(all(test, unix))]
mod run_for_tests {
    use super::*;

    fn sh(script: &str) -> Command {
        let mut c = Command::new("/bin/sh");
        c.args(["-c", script]);
        c
    }

    #[test]
    fn collects_large_output_without_stalling() {
        // More than a pipe buffer (64 KiB): used to look like a hang.
        let out = run_for(
            &mut sh("head -c 300000 /dev/zero | tr '\\0' x"),
            Duration::from_secs(10),
        )
        .expect("finished");
        assert!(out.status.success());
        assert_eq!(out.stdout.len(), 300_000);
    }

    #[test]
    fn a_timeout_kills_what_the_command_started() {
        let started = Instant::now();
        // The shell's child keeps the pipes open; both must be killed.
        let out = run_for(&mut sh("sleep 30 & sleep 30"), Duration::from_millis(300));
        assert!(out.is_none());
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "waited on the pipes"
        );
    }

    #[test]
    fn a_leftover_background_job_does_not_hold_it_up() {
        let started = Instant::now();
        let out =
            run_for(&mut sh("echo hi; sleep 30 &"), Duration::from_secs(10)).expect("finished");
        assert_eq!(out.stdout, b"hi\n");
        assert!(started.elapsed() < Duration::from_secs(5));
        // (the background sleep outlives the test; harmless)
    }
}
