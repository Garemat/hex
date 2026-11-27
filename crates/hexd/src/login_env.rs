//! Adopt the user's login-shell environment at startup.
//!
//! hexd may be started from a desktop launcher, a container or a service
//! manager, whose environment often lacks what the user's shell profile sets
//! up (Homebrew, ~/.local/bin, nvm, …). Spells then fail with "not found in
//! PATH". So once, before any threads exist, we ask the login shell for its
//! environment and merge it in: `PATH`-like variables are taken from the shell,
//! and other variables are only added if missing, so anything set explicitly
//! for hexd wins.

/// Variables we take from the login shell even if already set.
#[cfg(unix)]
const PREFER_SHELL: &[&str] = &["PATH", "MANPATH", "INFOPATH"];

/// Variables we never import.
#[cfg(unix)]
const SKIP: &[&str] = &["PWD", "OLDPWD", "SHLVL", "_", "TERM", "COLUMNS", "LINES"];

/// Set to `0` to skip this (used by tests).
#[cfg(unix)]
pub const ENV_LOGIN_ENV: &str = "HEX_LOGIN_ENV";

#[cfg(unix)]
const MARKER: &str = "__HEX_LOGIN_ENV__";

/// Merge the login shell's environment into ours.
///
/// # Safety
/// Must be called before any other threads are started (it calls `set_var`).
#[cfg(unix)]
pub unsafe fn adopt() {
    if std::env::var(ENV_LOGIN_ENV).is_ok_and(|v| v == "0") {
        return;
    }
    let Some(vars) = capture() else { return };
    let mut changed = 0;
    for (k, v) in vars {
        if SKIP.contains(&k.as_str()) || k.starts_with("HEX_") || k.is_empty() || k.contains('=') {
            continue;
        }
        let current = std::env::var_os(&k);
        let take = match &current {
            None => true,
            Some(cur) => PREFER_SHELL.contains(&k.as_str()) && cur.to_str() != Some(v.as_str()),
        };
        if take {
            // SAFETY: caller guarantees we're still single-threaded.
            unsafe { std::env::set_var(&k, &v) };
            changed += 1;
        }
    }
    eprintln!("hexd: adopted {changed} variables from the login shell");
}

#[cfg(not(unix))]
pub unsafe fn adopt() {}

/// Run `$SHELL -l -i -c` and parse its NUL-separated `env -0` output.
#[cfg(unix)]
fn capture() -> Option<Vec<(String, String)>> {
    use std::{
        process::{Command, Stdio},
        time::{Duration, Instant},
    };

    let shell = std::env::var("SHELL").ok().filter(|s| !s.is_empty())?;
    // The marker skips anything profiles print on startup.
    let script = format!("printf '\\0{MARKER}\\0'; env -0");
    let mut child = Command::new(&shell)
        .args(["-l", "-i", "-c", &script])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;

    // Profiles can hang (prompts, network); never block startup for long.
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                eprintln!("hexd: login shell timed out; keeping the inherited environment");
                return None;
            }
        }
    }
    let mut out = Vec::new();
    std::io::Read::read_to_end(&mut child.stdout.take()?, &mut out).ok()?;
    Some(parse(&out))
}

#[cfg(unix)]
fn parse(out: &[u8]) -> Vec<(String, String)> {
    let text = String::from_utf8_lossy(out);
    let Some((_, env)) = text.split_once(&format!("\0{MARKER}\0")) else {
        return Vec::new();
    };
    env.split('\0')
        .filter_map(|kv| kv.split_once('='))
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect()
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn parses_after_marker_only() {
        let out = format!("welcome banner\nPATH=bogus\0{MARKER}\0PATH=/a:/b\0FOO=x=y\0\0");
        let vars = parse(out.as_bytes());
        assert_eq!(
            vars,
            [
                ("PATH".into(), "/a:/b".into()),
                ("FOO".into(), "x=y".into())
            ]
        );
    }
}
