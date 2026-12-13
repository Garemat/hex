//! Running an outside program with a time limit.
//!
//! `Command::output` waits for as long as the program does: a `git push`
//! stuck on a dead connection, a credential prompt, or `gh` waiting on a
//! login would hold whatever called it (a publish, the hexd usage loop) for
//! good. [`output_within`] gives up after a limit and takes the whole process
//! tree with it.

use std::{
    io::{self, Read},
    process::{Command, Output, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

/// How long to wait for output to end once the program has exited: a
/// background process it left behind can hold the pipes open for good.
const PIPE_GRACE: Duration = Duration::from_secs(1);

type Drain = (Arc<std::sync::Mutex<Vec<u8>>>, Arc<AtomicBool>);

fn drain(mut pipe: impl Read + Send + 'static) -> Drain {
    let buf = Arc::new(std::sync::Mutex::new(Vec::new()));
    let done = Arc::new(AtomicBool::new(false));
    let (b, d) = (buf.clone(), done.clone());
    std::thread::spawn(move || {
        let mut chunk = [0u8; 8192];
        while let Ok(n) = pipe.read(&mut chunk) {
            if n == 0 {
                break;
            }
            if let Ok(mut b) = b.lock() {
                b.extend_from_slice(&chunk[..n]);
            }
        }
        d.store(true, Ordering::SeqCst);
    });
    (buf, done)
}

fn take(buf: &std::sync::Mutex<Vec<u8>>) -> Vec<u8> {
    buf.lock()
        .map(|mut b| std::mem::take(&mut *b))
        .unwrap_or_default()
}

/// [`Command::output`] with a limit: stdout and stderr are collected as it
/// runs (a full pipe would stop it), and past `limit` the program and what
/// it started are killed and an [`io::ErrorKind::TimedOut`] error returned.
/// The command's own stdin setting is kept.
pub fn output_within(cmd: &mut Command, limit: Duration) -> io::Result<Output> {
    cmd.stdout(Stdio::piped()).stderr(Stdio::piped());
    // Its own process group, so a timeout can take the whole tree.
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(cmd, 0);
    let mut child = cmd.spawn()?;
    let (out, out_done) = drain(child.stdout.take().expect("stdout is piped"));
    let (err, err_done) = drain(child.stderr.take().expect("stderr is piped"));

    let start = Instant::now();
    let status = loop {
        match child.try_wait()? {
            Some(status) => break status,
            None if start.elapsed() < limit => std::thread::sleep(Duration::from_millis(20)),
            None => {
                kill_tree(&mut child);
                let _ = child.wait();
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("took longer than {}s", limit.as_secs()),
                ));
            }
        }
    };
    let grace = Instant::now() + PIPE_GRACE;
    while !(out_done.load(Ordering::SeqCst) && err_done.load(Ordering::SeqCst))
        && Instant::now() < grace
    {
        std::thread::sleep(Duration::from_millis(5));
    }
    Ok(Output {
        status,
        stdout: take(&out),
        stderr: take(&err),
    })
}

/// Kill `child` and, on unix, everything in its process group.
pub(crate) fn kill_tree(child: &mut std::process::Child) {
    #[cfg(unix)]
    if let Ok(pid) = i32::try_from(child.id()) {
        // SAFETY: kill(2) on a group id made with process_group(0).
        unsafe {
            libc::kill(-pid, libc::SIGKILL);
        }
    }
    let _ = child.kill();
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn sh(script: &str) -> Command {
        let mut c = Command::new("sh");
        c.args(["-c", script]);
        c
    }

    #[test]
    fn collects_output_bigger_than_a_pipe() {
        let out = output_within(
            &mut sh("head -c 300000 /dev/zero | tr '\\0' x"),
            Duration::from_secs(10),
        )
        .unwrap();
        assert_eq!(out.stdout.len(), 300_000);
    }

    #[test]
    fn a_hung_program_and_its_children_are_stopped() {
        let started = Instant::now();
        let err =
            output_within(&mut sh("sleep 30 & sleep 30"), Duration::from_millis(300)).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(5));
    }
}
