//! `hex-hook` — reads a hook payload on stdin and forwards it to hexd.
//!
//! Configure it as a command hook for each event you want tracked. It must
//! never slow down or break the agent: outside a hex session (no
//! `HEX_SESSION_ID`) it exits immediately, it gives up after 500ms, it prints
//! nothing, and it always exits 0.

use futures::SinkExt;
use hex_protocol::{ClientMsg, ENV_SESSION_ID, SessionId, transport};
use std::{io::Read, time::Duration};

fn main() {
    let Some(session) = std::env::var(ENV_SESSION_ID)
        .ok()
        .and_then(|s| s.parse::<SessionId>().ok())
    else {
        return;
    };
    let mut payload = String::new();
    if std::io::stdin().read_to_string(&mut payload).is_err() {
        return;
    }
    let Ok(rt) = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    else {
        return;
    };
    let _ = rt.block_on(tokio::time::timeout(
        Duration::from_millis(500),
        send(session, payload),
    ));
}

async fn send(session: SessionId, payload: String) -> anyhow::Result<()> {
    let (_reader, mut writer) = transport::connect().await?;
    writer
        .send(transport::encode(&ClientMsg::Hook { session, payload })?)
        .await?;
    Ok(())
}
