//! Plan limits from Claude Code's own `/usage` command, run headless. It
//! makes no model call (and so costs nothing), and uses Claude's login
//! without hex touching it. The answer is text for people:
//!
//! ```text
//! Current session: 2% used · resets Nov 29, 11:50pm (Europe/London)
//! Current week (all models): 59% used · resets Dec 2, 4am (Europe/London)
//! ```

use super::Claude;
use crate::adapters::{Limits, Reading};
use hex_protocol::LimitWindow;
use serde_json::Value;

impl Limits for Claude {
    fn args(&self) -> Vec<String> {
        [
            "-p",
            "/usage",
            "--output-format",
            "json",
            "--no-session-persistence",
        ]
        .map(str::to_owned)
        .into()
    }

    fn line(&self, line: &str) -> Option<Result<Reading, String>> {
        let v: Value = serde_json::from_str(line).ok()?;
        if v["type"] != "result" {
            return None;
        }
        let text = v["result"].as_str().unwrap_or_default();
        if v["is_error"] == true {
            let why = text.trim();
            return Some(Err(if why.is_empty() {
                "Claude Code couldn't report usage".into()
            } else {
                why.into()
            }));
        }
        Some(Ok(read(text)))
    }
}

/// The `Current …: N% used · resets …` lines. None (an API key, or a
/// wording hex doesn't know) gives no windows.
fn read(text: &str) -> Reading {
    let windows = text
        .lines()
        .filter_map(|l| {
            let rest = l.trim().strip_prefix("Current ")?;
            let (what, rest) = rest.split_once(':')?;
            let (used, rest) = rest.trim().split_once('%')?;
            let used: f64 = used.trim().parse().ok()?;
            let resets = rest
                .split_once("resets")
                .map(|(_, r)| r.trim())
                // The zone is the user's own; drop it.
                .map(|r| r.split(" (").next().unwrap_or(r).trim().to_owned())
                .filter(|r| !r.is_empty());
            let label = match what.trim() {
                "session" => "5h".to_owned(),
                "week (all models)" | "week" => "week".to_owned(),
                other => other.to_owned(),
            };
            Some(LimitWindow {
                label,
                used: used.clamp(0.0, 100.0).round() as u8,
                resets,
                resets_ms: None,
            })
        })
        .collect();
    Reading {
        plan: None,
        windows,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_claude_usage() {
        let text = "You are currently using your subscription to power your Claude Code usage\n\nCurrent session: 2% used · resets Nov 29, 11:50pm (Europe/London)\nCurrent week (all models): 59% used · resets Dec 2, 4am (Europe/London)\nCurrent week (Sonnet only): 12% used · resets Dec 2, 4am (Europe/London)\n\nWhat's contributing to your usage?\n  40%  See what fills your context · run /context\n";
        let line =
            serde_json::json!({"type": "result", "is_error": false, "result": text}).to_string();
        let got = Claude.line(&line).unwrap().unwrap();
        let w = |label: &str, used, resets: &str| LimitWindow {
            label: label.into(),
            used,
            resets: Some(resets.into()),
            resets_ms: None,
        };
        assert_eq!(
            got.windows,
            [
                w("5h", 2, "Nov 29, 11:50pm"),
                w("week", 59, "Dec 2, 4am"),
                w("week (Sonnet only)", 12, "Dec 2, 4am"),
            ]
        );
        // Lines before the result, and an API key's answer.
        assert_eq!(Claude.line(r#"{"type":"system"}"#), None);
        let key = r#"{"type":"result","is_error":false,"result":"You are using an API key."}"#;
        assert_eq!(Claude.line(key), Some(Ok(Reading::default())));
        let err = r#"{"type":"result","is_error":true,"result":"Not logged in"}"#;
        assert_eq!(Claude.line(err), Some(Err("Not logged in".into())));
    }
}
