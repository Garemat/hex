//! Plan limits from Claude Code's own `/usage` command, run headless. It
//! makes no model call (and so costs nothing), and uses Claude's login
//! without hex touching it. The answer is text for people:
//!
//! ```text
//! Current session: 2% used · resets Nov 29, 11:50pm (Europe/London)
//! Current week (all models): 59% used · resets Dec 2, 4am (Europe/London)
//! ```

use super::Claude;
use crate::adapters::{Limits, Reading, Seen, bare};
use hex_protocol::{LimitKind, LimitWindow};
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

    fn stopped(&self, screen: &[String]) -> Option<Seen> {
        screen.iter().rev().find_map(|l| stop(bare(l)))
    }

    /// Claude Code waits at a limit and continues at the reset, unless
    /// `autoContinueAtUsageLimit` is off in its settings.
    fn waits(&self) -> bool {
        let settings = super::claude_dir()
            .and_then(|d| std::fs::read(d.join("settings.json")).ok())
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok());
        settings.is_none_or(|s| s["autoContinueAtUsageLimit"] != false)
    }
}

/// "You've hit your session limit · resets 3:45pm", "… weekly limit …",
/// "… Opus limit …", "You're out of usage credits".
fn stop(line: &str) -> Option<Seen> {
    let line = line.replace('\u{2019}', "'");
    let seen = |kind| Seen {
        kind,
        message: line.clone(),
        resets: resets(&line),
    };
    if line.starts_with("You're out of usage credits")
        || line.starts_with("You're out of extra usage")
    {
        return Some(seen(LimitKind::Spend));
    }
    let what = line.strip_prefix("You've hit your ")?;
    let what = what
        .split(['·', '.', '\u{2014}'])
        .next()
        .unwrap_or_default()
        .trim();
    let name = what.strip_suffix("limit")?.trim();
    let kind = match name {
        "session" | "5-hour" => LimitKind::Window {
            window: Some("5h".into()),
        },
        "weekly" => LimitKind::Window {
            window: Some("week".into()),
        },
        "" => LimitKind::Window { window: None },
        n if n.contains("spend") || n.contains("monthly") => LimitKind::Spend,
        n => LimitKind::Model { model: n.into() },
    };
    Some(seen(kind))
}

/// "· resets 3:45pm (Europe/London)", ". It resets Mon 12:00am."
fn resets(line: &str) -> Option<String> {
    let (_, r) = line.split_once("resets ")?;
    let r = r.trim().trim_end_matches('.').trim();
    (!r.is_empty()).then(|| r.to_owned())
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
                .map(|(_, r)| r.trim().to_owned())
                .filter(|r| !r.is_empty());
            let label = match what.trim() {
                "session" => "5h".to_owned(),
                "week (all models)" | "week" => "week".to_owned(),
                other => other.to_owned(),
            };
            let resets_ms = resets.as_deref().and_then(crate::limits::reset_ms);
            Some(LimitWindow {
                label,
                // Down, so 100 means spent.
                used: used.clamp(0.0, 100.0).floor() as u8,
                resets,
                resets_ms,
            })
        })
        .collect();
    Reading {
        plan: None,
        windows,
        reached: None,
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
        let shown: Vec<_> = got
            .windows
            .iter()
            .map(|w| (w.label.as_str(), w.used, w.resets.as_deref().unwrap_or("")))
            .collect();
        assert_eq!(
            shown,
            [
                ("5h", 2, "Nov 29, 11:50pm (Europe/London)"),
                ("week", 59, "Dec 2, 4am (Europe/London)"),
                ("week (Sonnet only)", 12, "Dec 2, 4am (Europe/London)"),
            ]
        );
        assert!(got.windows.iter().all(|w| w.resets_ms.is_some()));
        // Lines before the result, and an API key's answer.
        assert_eq!(Claude.line(r#"{"type":"system"}"#), None);
        let key = r#"{"type":"result","is_error":false,"result":"You are using an API key."}"#;
        assert_eq!(Claude.line(key), Some(Ok(Reading::default())));
        let err = r#"{"type":"result","is_error":true,"result":"Not logged in"}"#;
        assert_eq!(Claude.line(err), Some(Err("Not logged in".into())));
    }

    #[test]
    fn sees_a_limit_stop_on_screen() {
        let screen = |l: &str| {
            vec![
                "⏺ Done with the parser.".to_owned(),
                format!("  ⎿  {l}"),
                "────────────".to_owned(),
                "> ".to_owned(),
            ]
        };
        let got = Claude
            .stopped(&screen(
                "You've hit your session limit · resets 3:45pm (Europe/London)",
            ))
            .unwrap();
        assert_eq!(
            got.kind,
            LimitKind::Window {
                window: Some("5h".into())
            }
        );
        assert_eq!(got.resets.as_deref(), Some("3:45pm (Europe/London)"));
        let week = Claude
            .stopped(&screen(
                "You\u{2019}ve hit your weekly limit · resets Mon 12:00am",
            ))
            .unwrap();
        assert_eq!(
            week.kind,
            LimitKind::Window {
                window: Some("week".into())
            }
        );
        assert_eq!(
            Claude
                .stopped(&screen("You've hit your Opus limit · resets 3:45pm"))
                .unwrap()
                .kind,
            LimitKind::Model {
                model: "Opus".into()
            }
        );
        assert_eq!(
            Claude
                .stopped(&screen(
                    "You're out of usage credits. /model to switch models."
                ))
                .unwrap()
                .kind,
            LimitKind::Spend
        );
        // The early warning, and the agent talking about limits.
        assert_eq!(
            Claude.stopped(&screen("You've used 85% of your session limit")),
            None
        );
        assert_eq!(
            Claude.stopped(&screen("I'll check whether you've hit your session limit")),
            None
        );
    }
}
