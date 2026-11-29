//! Plan limits from Codex's app server (`codex app-server`, JSON-RPC over
//! stdio): `account/rateLimits/read` answers with the 5 hour (`primary`) and
//! weekly (`secondary`) windows, on Codex's own login.

use super::Codex;
use crate::adapters::{Limits, Reading};
use hex_protocol::LimitWindow;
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
        Some(Ok(read(&v["result"]["rateLimits"])))
    }
}

fn read(limits: &Value) -> Reading {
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
        Some(LimitWindow {
            label,
            used: used.clamp(0.0, 100.0).round() as u8,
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
        assert_eq!(Codex.line(r#"{"id":1,"result":{}}"#), None);
        assert_eq!(Codex.line(r#"{"method":"configWarning"}"#), None);
        assert!(matches!(
            Codex.line(r#"{"id":2,"error":{"message":"not logged in"}}"#),
            Some(Err(_))
        ));
        // Each line of input is a JSON-RPC message.
        for l in Codex.input().unwrap().lines() {
            serde_json::from_str::<Value>(l).unwrap();
        }
    }
}
