//! `hexd` — the hex session daemon.
//!
//! Owns every PTY so sessions outlive the GUI. Clients connect over a local
//! socket (see `hex_protocol::transport`).

mod actions;
mod activity;
mod approvals;
mod claude_code;
mod daemon;
mod hooks;
mod instructions;
mod login_env;
mod mcp;
mod osc;
mod repo;
mod restore;
mod session;
mod spells;
mod tools;
mod transcript;
mod trust;
mod usage;
mod vt;
mod workspace;

use anyhow::Context;
use hex_protocol::transport;
use interprocess::local_socket::{ListenerOptions, tokio::prelude::*};
use tracing_subscriber::EnvFilter;

fn main() -> anyhow::Result<()> {
    // `hexd mcp`: the assistant's tools for MCP clients, over stdio.
    if std::env::args().nth(1).as_deref() == Some("mcp") {
        return tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(mcp::serve(mcp::Scope {
                read_only: std::env::args().any(|a| a == "--read-only"),
            }));
    }
    // SAFETY: no other threads exist yet; the tokio runtime starts below.
    unsafe { login_env::adopt() };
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
    prepare_address(&addr).await?;
    let listener = ListenerOptions::new()
        .name(transport::socket_name(&addr)?)
        .create_tokio()
        .with_context(|| format!("binding {addr}"))?;
    tracing::info!(%addr, pid = std::process::id(), "hexd listening");

    let daemon = daemon::Daemon::new(spells::load()?, addr);
    loop {
        match listener.accept().await {
            Ok(stream) => {
                let daemon = daemon.clone();
                tokio::spawn(async move {
                    if let Err(e) = daemon.serve(stream).await {
                        tracing::debug!("client disconnected: {e:#}");
                    }
                });
            }
            Err(e) => tracing::warn!("accept failed: {e}"),
        }
    }
}

/// Make sure the socket directory exists (owner-only) and clear a stale socket.
#[cfg(unix)]
async fn prepare_address(addr: &str) -> anyhow::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let path = std::path::Path::new(addr);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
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
async fn prepare_address(_addr: &str) -> anyhow::Result<()> {
    Ok(())
}
