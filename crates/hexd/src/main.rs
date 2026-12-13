//! `hexd` — the hex session daemon.
//!
//! Owns every PTY so sessions outlive the GUI. Clients connect over a local
//! socket (see `hex_protocol::transport`).

mod actions;
mod activity;
mod adapters;
mod approvals;
mod assistant;
mod cloud;
mod daemon;
mod docs;
mod gitflow;
mod handover;
mod hooks;
mod instructions;
mod limits;
mod login_env;
mod mcp;
mod osc;
mod outbox;
mod plans;

mod kit;
mod repo;
mod restore;
mod routing;
mod sandbox;
mod second;
mod session;
mod spells;
mod teams;
mod tools;

mod vt;
mod works;
mod workspace;

use anyhow::Context;
use hex_protocol::transport;
use interprocess::local_socket::{ListenerOptions, tokio::prelude::*};
use std::{path::PathBuf, time::Duration};
use tracing_subscriber::EnvFilter;

fn main() -> anyhow::Result<()> {
    // `hexd mcp`: the assistant's tools for MCP clients, over stdio.
    if std::env::args().nth(1).as_deref() == Some("mcp") {
        // Set by hex where sbx runs it for a sandboxed session (rather than
        // taken from what the caller's environment says).
        let args: Vec<String> = std::env::args().collect();
        let after = |flag: &str| {
            args.iter()
                .position(|a| a == flag)
                .and_then(|i| args.get(i + 1))
                .cloned()
        };
        // SAFETY: no other threads exist yet.
        unsafe {
            if let Some(id) = after("--session") {
                std::env::set_var(hex_protocol::ENV_SESSION_ID, id);
            }
            if let Some(socket) = after("--socket") {
                std::env::set_var(hex_protocol::ENV_SOCKET, socket);
            }
        }
        return tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(mcp::serve(mcp::Scope {
                read_only: std::env::args().any(|a| a == "--read-only"),
                team: std::env::args().any(|a| a == "--team"),
                review: std::env::args().any(|a| a == "--review"),
                gateway: std::env::args().any(|a| a == "--gateway"),
            }));
    }
    // `hexd sandbox-run`: a sandboxed session's terminal (docs/SANDBOX.md).
    if std::env::args().nth(1).as_deref() == Some("sandbox-run") {
        std::process::exit(sandbox::run());
    }
    // SAFETY: no other threads exist yet; the tokio runtime starts below.
    unsafe {
        // Before the login shell is asked for its environment, which would
        // otherwise inherit an AppImage's library paths.
        hex_protocol::appimage::clean_process_env();
        login_env::adopt();
        forget_parent_agent();
        hex_protocol::profile::leave_session();
    }
    raise_fd_limit();
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(run())
}

async fn run() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("hexd=info")),
        )
        .with_writer(std::io::stderr)
        .init();

    let addr = transport::socket_address();
    // A replacement waits for the hexd it replaces to let go of the socket.
    let replacing = std::env::args().any(|a| a == REPLACE_FLAG);
    let mut waited = 0;
    while let Err(e) = prepare_address(&addr).await {
        if !replacing || waited >= 100 {
            return Err(e);
        }
        waited += 1;
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    let options = ListenerOptions::new().name(transport::socket_name(&addr)?);
    // Windows: the default security descriptor lets any user read the pipe.
    #[cfg(windows)]
    let options = {
        use interprocess::os::windows::local_socket::ListenerOptionsExt;
        options.security_descriptor(
            hex_protocol::winsec::owner_only_security_descriptor()
                .context("making the pipe owner-only")?,
        )
    };
    let listener = options
        .create_tokio()
        .with_context(|| format!("binding {addr}"))?;
    tracing::info!(%addr, pid = std::process::id(), "hexd listening");
    write_pid();

    let daemon = daemon::Daemon::new(spells::load()?, addr);
    // Each connection is a task, a queue and a terminal's worth of buffers:
    // a program that opens connections without end must not take the
    // machine with it. A hook, the GUI and each MCP server count; this is
    // far more than any of them need.
    let slots = std::sync::Arc::new(tokio::sync::Semaphore::new(MAX_CLIENTS));
    let mut failures = 0u32;
    let mut last_warned: Option<std::time::Instant> = None;
    loop {
        match listener.accept().await {
            Ok(stream) => {
                failures = 0;
                // Not another user's, whatever the pipe's access says.
                let peer = transport::peer_is_current_user(&stream);
                if !transport::accept_peer(&peer) {
                    tracing::warn!(?peer, "refusing a connection from another user");
                    continue;
                }
                if let Err(e) = &peer {
                    tracing::debug!("couldn't check who connected (it may have exited): {e}");
                }
                let Ok(slot) = slots.clone().try_acquire_owned() else {
                    tracing::warn!("too many clients connected; refusing one");
                    continue;
                };
                let daemon = daemon.clone();
                tokio::spawn(async move {
                    let _slot = slot;
                    if let Err(e) = daemon.serve(stream).await {
                        tracing::debug!("client disconnected: {e:#}");
                    }
                });
            }
            Err(e) => {
                // Out of descriptors, say: the connection stays queued and
                // accept fails again at once. Without a pause this loop
                // spins and fills the log.
                failures = failures.saturating_add(1);
                if last_warned.is_none_or(|t| t.elapsed() >= Duration::from_secs(30)) {
                    tracing::warn!(failures, "accept failed: {e}");
                    last_warned = Some(std::time::Instant::now());
                }
                tokio::time::sleep(accept_backoff(failures)).await;
            }
        }
    }
}

/// How long to wait after the `n`th accept failure in a row: 50 ms, doubling
/// up to 2 s.
fn accept_backoff(n: u32) -> Duration {
    Duration::from_millis(50u64 << n.saturating_sub(1).min(6)).min(Duration::from_secs(2))
}

/// Lets hexd hold more descriptors than a GUI app's default soft limit (256
/// on macOS, 1024 on Linux). A session costs about three (the PTY and its
/// reader and writer) and every client one, so 60-odd sessions could
/// otherwise stop it accepting. Capped well below "unlimited": programs
/// started from a session inherit the limit, and some loop over every
/// descriptor up to it.
#[cfg(unix)]
fn raise_fd_limit() {
    const WANT: libc::rlim_t = 8192;
    // SAFETY: `rlimit` is a plain struct that getrlimit fills and setrlimit
    // reads; both are called with a valid pointer to it.
    unsafe {
        let mut limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) != 0 {
            return;
        }
        let target = limit.rlim_max.min(WANT);
        if target > limit.rlim_cur {
            limit.rlim_cur = target;
            if libc::setrlimit(libc::RLIMIT_NOFILE, &limit) != 0 {
                tracing::debug!("couldn't raise the descriptor limit");
            }
        }
    }
}

#[cfg(not(unix))]
fn raise_fd_limit() {}

/// Markers Claude Code sets on processes it runs. If hexd was started from
/// inside a Claude session, sessions would inherit them and Claude would
/// treat each one as its child: no transcript, no `--agents`. User settings
/// (`CLAUDE_CONFIG_DIR`, `CLAUDE_CODE_USE_BEDROCK`, ...) are kept.
const PARENT_AGENT_MARKERS: &[&str] = &[
    "CLAUDECODE",
    "CLAUDE_CODE_CHILD_SESSION",
    "CLAUDE_CODE_ENTRYPOINT",
    "CLAUDE_CODE_EXECPATH",
    "CLAUDE_CODE_MESSAGING_SOCKET",
    "CLAUDE_CODE_MESSAGING_TOKEN",
    "CLAUDE_CODE_SESSION_ATTENDED",
    "CLAUDE_CODE_SESSION_ID",
    "CLAUDE_EFFORT",
    "CLAUDE_PID",
];

/// # Safety
/// Call before any other thread starts.
unsafe fn forget_parent_agent() {
    for name in PARENT_AGENT_MARKERS {
        // SAFETY: the caller guarantees no other threads are running.
        unsafe { std::env::remove_var(name) };
    }
}

/// The most clients (GUI windows, hooks, MCP servers) connected at once.
const MAX_CLIENTS: usize = 256;

/// Marks a hexd started by another to take its place (`ClientMsg::Restart`).
const REPLACE_FLAG: &str = "--replace";

/// Start the hexd that replaces this one: `exe`, else this program (as it
/// is on disk now, so a rebuild is picked up). Its pid.
pub(crate) fn replace(exe: Option<PathBuf>) -> anyhow::Result<u32> {
    let exe = match exe {
        Some(e) => e,
        None => {
            let me = std::env::current_exe()?;
            // Linux names a replaced binary "<path> (deleted)".
            let s = me.to_string_lossy();
            PathBuf::from(s.strip_suffix(" (deleted)").unwrap_or(&s).to_owned())
        }
    };
    let mut cmd = std::process::Command::new(&exe);
    cmd.arg(REPLACE_FLAG)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }
    let child = cmd
        .spawn()
        .with_context(|| format!("starting {}", exe.display()))?;
    Ok(child.id())
}

/// `hexd.pid` in the state folder, so this profile's hexd can be restarted
/// without touching another's (`kill $(cat ~/.local/share/hex-dev/hexd.pid)`).
fn write_pid() {
    if let Some(dir) = workspace::state_dir() {
        let _ = std::fs::create_dir_all(&dir);
        let _ = std::fs::write(dir.join("hexd.pid"), format!("{}\n", std::process::id()));
    }
}

/// Make sure the socket directory exists (owner-only) and clear a stale socket.
#[cfg(unix)]
async fn prepare_address(addr: &str) -> anyhow::Result<()> {
    let path = std::path::Path::new(addr);
    if let Some(dir) = path.parent() {
        // Ours and a real folder before it is trusted with anything: in the
        // `/tmp` fallback another user can have made it first.
        transport::claim_socket_dir(dir)?;
    }
    if path.exists() {
        if transport::connect().await.is_ok() {
            anyhow::bail!("another hexd is already listening on {addr}");
        }
        std::fs::remove_file(path).with_context(|| format!("removing stale {addr}"))?;
    }
    Ok(())
}

#[cfg(windows)]
async fn prepare_address(addr: &str) -> anyhow::Result<()> {
    if transport::connect().await.is_ok() {
        anyhow::bail!("another hexd is already listening on {addr}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accept_failures_back_off_to_a_ceiling() {
        assert_eq!(accept_backoff(1), Duration::from_millis(50));
        assert_eq!(accept_backoff(2), Duration::from_millis(100));
        assert_eq!(accept_backoff(5), Duration::from_millis(800));
        assert_eq!(accept_backoff(7), Duration::from_secs(2));
        assert_eq!(accept_backoff(u32::MAX), Duration::from_secs(2));
        assert!(accept_backoff(0) >= Duration::from_millis(50));
    }
}
