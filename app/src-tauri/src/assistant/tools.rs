//! The assistant's tools, as the app's model loop uses them. They are
//! defined in `hex_protocol::assistant` and run in hexd (which also serves
//! them to Claude Code over MCP), so this only forwards calls.

use crate::daemon::DaemonClient;
use serde_json::Value;

pub use hex_protocol::assistant::{describe, label, session_list, short, specs};

/// Run a tool in hexd; `Err` is shown to the model as a failed call.
pub async fn run(client: &DaemonClient, name: &str, input: &Value) -> Result<String, String> {
    let (output, failed) = client.run_tool(name, input).await?;
    if failed { Err(output) } else { Ok(output) }
}
