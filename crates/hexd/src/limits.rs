//! The account's plan limits for each agent tool, read with the tool's own
//! command (see `adapters::Limits`) and kept here, so hex shows one view of
//! them instead of one per session.
//!
//! A tool is read when hexd starts, then while it has a session open: every
//! few minutes, and soon after one of its sessions finishes a turn.

use crate::adapters::{Reading, Tool};
use crate::session::now_ms;
use hex_protocol::PlanLimits;
use parking_lot::Mutex;
use std::{collections::BTreeMap, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::Command,
};

const TIMEOUT: Duration = Duration::from_secs(30);
/// How often while a tool has sessions open.
pub const EVERY_MS: u64 = 5 * 60_000;
/// How soon again after a turn ends.
pub const AFTER_TURN_MS: u64 = 60_000;

#[derive(Default)]
pub struct Store {
    /// By tool id, in a stable order.
    limits: Mutex<BTreeMap<String, PlanLimits>>,
}

impl Store {
    pub fn all(&self) -> Vec<PlanLimits> {
        self.limits.lock().values().cloned().collect()
    }

    pub fn checked_ms(&self, tool: &str) -> Option<u64> {
        self.limits.lock().get(tool).map(|l| l.checked_ms)
    }

    /// Record a reading; returns whether what's shown changed. A failed
    /// read keeps the last windows, with the error.
    pub fn record(&self, tool: &dyn Tool, read: Result<Reading, String>) -> bool {
        let mut all = self.limits.lock();
        let before = all.get(tool.id()).cloned();
        let mut next = before.clone().unwrap_or_else(|| PlanLimits {
            tool: tool.id().into(),
            name: tool.name().into(),
            plan: None,
            windows: Vec::new(),
            error: None,
            checked_ms: 0,
        });
        next.checked_ms = now_ms();
        match read {
            Ok(r) => {
                next.plan = r.plan;
                next.windows = r.windows;
                next.error = None;
            }
            Err(e) => next.error = Some(e),
        }
        let changed = before.as_ref().is_none_or(|b| {
            (&b.plan, &b.windows, &b.error) != (&next.plan, &next.windows, &next.error)
        });
        all.insert(tool.id().into(), next);
        changed
    }
}

/// Run the tool's limits command (`cmd` is its program) and read its answer.
pub async fn read(tool: &dyn Tool, cmd: &str) -> Result<Reading, String> {
    let how = tool
        .limits()
        .ok_or_else(|| format!("{} doesn't report plan limits", tool.name()))?;
    let input = how.input();
    let mut child = Command::new(crate::assistant::program(cmd))
        .args(how.args())
        .current_dir(crate::assistant::workdir())
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("Couldn't start {}: {e}", tool.name()))?;
    // Kept until the answer: some tools stop when their stdin closes.
    let mut stdin = child.stdin.take();
    if let (Some(pipe), Some(text)) = (stdin.as_mut(), input) {
        pipe.write_all(text.as_bytes())
            .await
            .map_err(|e| format!("{}: {e}", tool.name()))?;
        let _ = pipe.flush().await;
    }
    let stdout = child.stdout.take().ok_or("no stdout")?;
    let mut lines = BufReader::new(stdout).lines();
    let answer = async {
        while let Ok(Some(line)) = lines.next_line().await {
            if let Some(answer) = how.line(&line) {
                return answer;
            }
        }
        Err(format!("{} gave no usage", tool.name()))
    };
    let answer = tokio::time::timeout(TIMEOUT, answer)
        .await
        .unwrap_or_else(|_| Err(format!("{} didn't report usage in time", tool.name())));
    drop(stdin);
    let _ = child.kill().await;
    answer
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reads the real limits of each tool on PATH (run with `--ignored`).
    #[tokio::test]
    #[ignore = "runs the real claude and codex"]
    async fn live_plan_limits_are_read() {
        for tool in crate::adapters::all() {
            if tool.limits().is_none() || !crate::spells::on_path(tool.program()) {
                continue;
            }
            let got = read(tool, tool.program()).await;
            println!("{}: {got:?}", tool.id());
            let got = got.unwrap_or_else(|e| panic!("{}: {e}", tool.id()));
            assert!(!got.windows.is_empty(), "{} gave no windows", tool.id());
        }
    }
}
