//! Plan limits from Codex's app server (`codex app-server`, JSON-RPC over
//! stdio): `account/rateLimits/read` answers with the 5 hour (`primary`) and
//! weekly (`secondary`) windows, on Codex's own login.

use super::Codex;
use crate::adapters::{Limits, Reading, Seen, bare};
use hex_protocol::{LimitKind, LimitWindow};
use serde_json::{Value, json};

const READ: u64 = 2;

impl Limits for Codex {
    fn args(&self) -> Vec<String> {
        vec!["app-server".into()]
    }

    fn input(&self) -> Option<String> {
        let version = env!("CARGO_PKG_VERSION");
        let lines = [
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize",
                   "params": {"clientInfo": {"name": "hex", "version": version}}}),
            json!({"jsonrpc": "2.0", "method": "initialized"}),
            json!({"jsonrpc": "2.0", "id": READ, "method": "account/rateLimits/read"}),
        ];
        Some(lines.iter().map(|l| format!("{l}\n")).collect())
    }

    fn line(&self, line: &str) -> Option<Result<Reading, String>> {
        let v: Value = serde_json::from_str(line).ok()?;
        if v["id"] != READ {
            return None;
        }
        if let Some(e) = v["error"]["message"].as_str() {
            return Some(Err(format!("Codex: {e}")));
        }
        Some(Ok(read(&v["result"])))
    }

    fn stopped(&self, screen: &[String]) -> Option<Seen> {
        screen.iter().rev().find_map(|l| stop(bare(l)))
    }
}

/// "You've hit your usage limit. Upgrade to Plus … or try again at 3:45
/// PM." Which window isn't said; the reading tells.
fn stop(line: &str) -> Option<Seen> {
    let line = line.replace('\u{2019}', "'");
    let rest = line.strip_prefix("You've hit your usage limit")?;
    let kind = match rest.strip_prefix(" for ") {
        Some(model) => LimitKind::Model {
            model: model.split('.').next().unwrap_or(model).trim().to_owned(),
        },
        None => LimitKind::Window { window: None },
    };
    let at = "try again at ";
    let resets = line
        .to_lowercase()
        .find(at)
        .map(|i| line[i + at.len()..].trim().trim_end_matches('.').to_owned());
    Some(Seen {
        kind,
        message: line.clone(),
        resets,
    })
}

/// `account/rateLimits/read`'s result: the main limit, other buckets (a
/// model's own), and whether one has been reached.
fn read(result: &Value) -> Reading {
    let main = &result["rateLimits"];
    let main_id = main["limitId"].as_str().unwrap_or_default();
    let mut reading = windows(main, "");
    if let Some(buckets) = result["rateLimitsByLimitId"].as_object() {
        for (id, bucket) in buckets {
            if id != main_id {
                let name = bucket["limitName"].as_str().unwrap_or(id);
                let more = windows(bucket, name);
                reading.windows.extend(more.windows);
                reading.reached = reading.reached.or(more.reached);
            }
        }
    }
    reading
}

fn windows(limits: &Value, bucket: &str) -> Reading {
    let window = |w: &Value| -> Option<LimitWindow> {
        let used = w["usedPercent"].as_f64()?;
        let label = match w["windowDurationMins"].as_u64() {
            Some(300) => "5h".to_owned(),
            Some(10080) => "week".to_owned(),
            Some(m) if m % 1440 == 0 => format!("{}d", m / 1440),
            Some(m) if m % 60 == 0 => format!("{}h", m / 60),
            Some(m) => format!("{m}m"),
            None => "limit".to_owned(),
        };
        let label = if bucket.is_empty() {
            label
        } else {
            format!("{label} ({bucket})")
        };
        Some(LimitWindow {
            label,
            // Down, so 100 means spent.
            used: used.clamp(0.0, 100.0).floor() as u8,
            resets: None,
            resets_ms: w["resetsAt"].as_u64().map(|s| s * 1000),
        })
    };
    Reading {
        plan: limits["planType"].as_str().map(str::to_owned),
        windows: [&limits["primary"], &limits["secondary"]]
            .into_iter()
            .filter_map(window)
            .collect(),
        reached: limits["rateLimitReachedType"].as_str().map(str::to_owned),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_codex_rate_limits() {
        let answer = r#"{"id":2,"result":{"ordinaryUsageAllowed":true,"rateLimits":{"limitId":"codex","primary":{"usedPercent":0,"windowDurationMins":300,"resetsAt":1795996810},"secondary":{"usedPercent":1.4,"windowDurationMins":10080,"resetsAt":1796402224},"planType":"plus"}}}"#;
        let got = Codex.line(answer).unwrap().unwrap();
        assert_eq!(got.plan.as_deref(), Some("plus"));
        assert_eq!(
            got.windows,
            [
                LimitWindow {
                    label: "5h".into(),
                    used: 0,
                    resets: None,
                    resets_ms: Some(1_795_996_810_000),
                },
                LimitWindow {
                    label: "week".into(),
                    used: 1,
                    resets: None,
                    resets_ms: Some(1_796_402_224_000),
                },
            ]
        );
        assert_eq!(got.reached, None);
        let out = r#"{"id":2,"result":{"rateLimits":{"limitId":"codex","primary":{"usedPercent":99.6,"windowDurationMins":300},"rateLimitReachedType":"usage_limit_reached"},"rateLimitsByLimitId":{"codex":{},"gpt-5-pro":{"limitId":"gpt-5-pro","limitName":"GPT-5 Pro","primary":{"usedPercent":40,"windowDurationMins":10080}}}}}"#;
        let got = Codex.line(out).unwrap().unwrap();
        assert_eq!(got.reached.as_deref(), Some("usage_limit_reached"));
        let shown: Vec<_> = got
            .windows
            .iter()
            .map(|w| (w.label.as_str(), w.used))
            .collect();
        assert_eq!(shown, [("5h", 99), ("week (GPT-5 Pro)", 40)]);
        assert_eq!(Codex.line(r#"{"id":1,"result":{}}"#), None);
        assert_eq!(Codex.line(r#"{"method":"configWarning"}"#), None);
        assert!(matches!(
            Codex.line(r#"{"id":2,"error":{"message":"not logged in"}}"#),
            Some(Err(_))
        ));
        let screen = [
            "■ You've hit your usage limit. Upgrade to Plus to continue using Codex (https://chatgpt.com/explore/plus), or try again at 3:45 PM.".to_owned(),
            "› ".to_owned(),
        ];
        let seen = Codex.stopped(&screen).unwrap();
        assert_eq!(seen.kind, LimitKind::Window { window: None });
        assert_eq!(seen.resets.as_deref(), Some("3:45 PM"));
        assert_eq!(Codex.stopped(&["› hit your usage limit?".to_owned()]), None);
        // Each line of input is a JSON-RPC message.
        for l in Codex.input().unwrap().lines() {
            serde_json::from_str::<Value>(l).unwrap();
        }
    }
}
