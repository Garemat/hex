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
/// How often near the line, or while a session waits on a reset.
pub const NEAR_MS: u64 = 60_000;
/// Percent used from which a tool counts as near its limit (the default
/// switch point, 90, less 15).
pub const NEAR_PERCENT: u8 = 75;

#[derive(Default)]
pub struct Store {
    /// By tool id, in a stable order.
    limits: Mutex<BTreeMap<String, PlanLimits>>,
}

impl Store {
    pub fn all(&self) -> Vec<PlanLimits> {
        self.limits.lock().values().cloned().collect()
    }

    pub fn get(&self, tool: &str) -> Option<PlanLimits> {
        self.limits.lock().get(tool).cloned()
    }

    /// Make a tool's reading `by` ms older (tests).
    #[cfg(test)]
    pub fn age(&self, tool: &str, by: u64) {
        if let Some(l) = self.limits.lock().get_mut(tool) {
            l.read_ms = l.read_ms.saturating_sub(by);
            l.checked_ms = l.checked_ms.saturating_sub(by);
        }
    }

    pub fn checked_ms(&self, tool: &str) -> Option<u64> {
        self.limits.lock().get(tool).map(|l| l.checked_ms)
    }

    /// Record a reading; returns whether what's shown changed. A failed
    /// read keeps the last windows (and when they were read), with the
    /// error.
    pub fn record(&self, tool: &dyn Tool, read: Result<Reading, String>) -> bool {
        let mut all = self.limits.lock();
        let before = all.get(tool.id()).cloned();
        let mut next = before.clone().unwrap_or_else(|| PlanLimits {
            tool: tool.id().into(),
            name: tool.name().into(),
            plan: None,
            windows: Vec::new(),
            error: None,
            reached: None,
            checked_ms: 0,
            read_ms: 0,
        });
        next.checked_ms = now_ms();
        match read {
            Ok(r) => {
                next.plan = r.plan;
                next.windows = r.windows;
                next.reached = r.reached;
                next.error = None;
                next.read_ms = next.checked_ms;
            }
            Err(e) => next.error = Some(e),
        }
        let shown = |l: &PlanLimits| {
            (
                l.plan.clone(),
                l.windows.clone(),
                l.error.clone(),
                l.reached.clone(),
            )
        };
        let changed = before.as_ref().is_none_or(|b| shown(b) != shown(&next));
        all.insert(tool.id().into(), next);
        changed
    }

    /// The tool is near its limit, or says it has hit one.
    pub fn near(&self, tool: &str) -> bool {
        self.limits.lock().get(tool).is_some_and(|l| {
            l.reached.is_some() || l.windows.iter().any(|w| w.used >= NEAR_PERCENT)
        })
    }

    /// The most used window of a tool, for a stop that doesn't say which.
    pub fn fullest(&self, tool: &str) -> Option<hex_protocol::LimitWindow> {
        let all = self.limits.lock();
        all.get(tool)?
            .windows
            .iter()
            .max_by_key(|w| w.used)
            .cloned()
    }
}

/// When a reset written for people falls, in ms: "3:45pm", "3:45 PM",
/// "Nov 29, 11:50pm (Europe/London)", "Mon 12:00am". The next such moment
/// (a minute's slack) in the zone given, else this computer's.
pub fn reset_ms(text: &str) -> Option<u64> {
    reset_at(text, &jiff::ZonedDateTime::now())
}

fn reset_at(text: &str, now: &jiff::ZonedDateTime) -> Option<u64> {
    use jiff::{ToSpan, civil};
    let (body, zone) = match text.split_once(" (") {
        Some((b, z)) => (b, z.trim_end_matches(')').trim()),
        None => (text, ""),
    };
    let tz = jiff::tz::TimeZone::get(zone).unwrap_or_else(|_| now.time_zone().clone());
    let now = now.with_time_zone(tz.clone());
    let lower = body.to_lowercase().replace(',', " ");
    let words: Vec<&str> = lower.split_whitespace().collect();

    // The time: "3:45pm", "4am", "3:45 pm", "15:40".
    let (mut hour, mut minute, mut at) = (None, 0, None);
    for (i, w) in words.iter().enumerate() {
        let next = words.get(i + 1).copied().unwrap_or("");
        let (digits, half) = if let Some(d) = w.strip_suffix("am") {
            (d, Some(false))
        } else if let Some(d) = w.strip_suffix("pm") {
            (d, Some(true))
        } else if next == "am" || next == "pm" {
            (*w, Some(next == "pm"))
        } else if w.contains(':') {
            (*w, None)
        } else {
            continue;
        };
        let (h, m) = match digits.split_once(':') {
            Some((h, m)) => (h.parse::<i8>().ok(), m.parse::<i8>().ok()),
            None => (digits.parse::<i8>().ok(), Some(0)),
        };
        let (Some(mut h), Some(m)) = (h, m) else {
            continue;
        };
        if let Some(pm) = half {
            if !(1..=12).contains(&h) {
                continue;
            }
            h = h % 12 + if pm { 12 } else { 0 };
        }
        if !(0..24).contains(&h) || !(0..60).contains(&m) {
            continue;
        }
        (hour, minute, at) = (Some(h), m, Some(i));
        break;
    }
    let hour = hour?;
    let before: Vec<&str> = words[..at.unwrap_or(0)].to_vec();

    const MONTHS: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];
    const DAYS: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];
    let month = before
        .iter()
        .position(|w| MONTHS.iter().any(|m| w.starts_with(m)))
        .map(|i| {
            (
                i,
                MONTHS
                    .iter()
                    .position(|m| before[i].starts_with(m))
                    .unwrap(),
            )
        });
    let weekday = before
        .iter()
        .find_map(|w| DAYS.iter().position(|d| w.starts_with(d)));

    let slack = now.timestamp().as_millisecond() - 60_000;
    let ms = |date: civil::Date| -> Option<i64> {
        let z = date
            .at(hour, minute, 0, 0)
            .to_zoned_datetime(tz.clone())
            .ok()?;
        Some(z.timestamp().as_millisecond())
    };
    let today = now.date();
    let found = if let Some((i, m)) = month {
        let day: i8 = before
            .get(i + 1)
            .map(|d| d.trim_end_matches(|c: char| c.is_alphabetic()))?
            .parse()
            .ok()?;
        let year: Option<i16> = before.get(i + 2).and_then(|y| y.parse().ok());
        let at_year = |y: i16| civil::Date::new(y, m as i8 + 1, day).ok().and_then(ms);
        match year {
            Some(y) => at_year(y)?,
            None => {
                let this = at_year(today.year())?;
                if this >= slack {
                    this
                } else {
                    at_year(today.year() + 1)?
                }
            }
        }
    } else {
        let mut date = today;
        let mut found = None;
        for _ in 0..8 {
            let fits = weekday.is_none_or(|d| date.weekday().to_monday_zero_offset() as usize == d);
            if fits && let Some(t) = ms(date).filter(|t| *t >= slack) {
                found = Some(t);
                break;
            }
            date = date.checked_add(1.day()).ok()?;
        }
        found?
    };
    u64::try_from(found).ok()
}

impl Store {
    /// A session's limit stop from what its screen shows: which window
    /// (from the reading when the screen doesn't say) and when it resets.
    pub fn stop(&self, tool: &dyn Tool, seen: crate::adapters::Seen) -> hex_protocol::LimitStop {
        use hex_protocol::LimitKind;
        let mut kind = seen.kind;
        let fullest = self.fullest(tool.id());
        if let LimitKind::Window { window: None } = &kind
            && let Some(w) = &fullest
        {
            kind = LimitKind::Window {
                window: Some(w.label.clone()),
            };
        }
        let resets_ms = seen
            .resets
            .as_deref()
            .and_then(reset_ms)
            .or_else(|| fullest.and_then(|w| w.resets_ms));
        // Claude's own wait skips resets more than a day off.
        let soon = resets_ms.is_some_and(|r| r.saturating_sub(now_ms()) < 24 * 3_600_000);
        let waits = tool.limits().is_some_and(|l| l.waits())
            && matches!(kind, LimitKind::Window { .. })
            && soon;
        hex_protocol::LimitStop {
            kind,
            message: seen.message,
            resets: seen.resets,
            resets_ms,
            waits,
            since_ms: now_ms(),
        }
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

    #[test]
    fn reads_reset_times() {
        // Sat 2026-11-28 14:00 in London.
        let now: jiff::ZonedDateTime = "2026-11-28T14:00[Europe/London]".parse().unwrap();
        let at = |s: &str| {
            let ms = reset_at(s, &now).unwrap_or_else(|| panic!("{s}"));
            jiff::Timestamp::from_millisecond(ms as i64)
                .unwrap()
                .to_zoned_datetime(jiff::tz::TimeZone::get("Europe/London").unwrap())
                .strftime("%a %Y-%m-%d %H:%M")
                .to_string()
        };
        assert_eq!(at("3:45pm"), "Sat 2026-11-28 15:45");
        assert_eq!(at("11:50am (Europe/London)"), "Sun 2026-11-29 11:50");
        assert_eq!(at("3:45 PM"), "Sat 2026-11-28 15:45");
        assert_eq!(
            at("Nov 29, 11:50pm (Europe/London)"),
            "Sun 2026-11-29 23:50"
        );
        assert_eq!(at("Dec 2, 4am (Europe/London)"), "Wed 2026-12-02 04:00");
        assert_eq!(at("Mon 12:00am"), "Mon 2026-11-30 00:00");
        assert_eq!(at("Jan 3, 9am"), "Sun 2027-01-03 09:00");
        // Another zone: 9am in New York is 2pm in London.
        assert_eq!(at("Nov 29, 9am (America/New_York)"), "Sun 2026-11-29 14:00");
        assert_eq!(reset_at("soon", &now), None);
    }

    #[test]
    fn a_failed_read_keeps_when_the_windows_were_read() {
        let store = Store::default();
        let tool = crate::adapters::all()[0];
        let w = hex_protocol::LimitWindow {
            label: "5h".into(),
            used: 40,
            resets: None,
            resets_ms: None,
        };
        let ok = Reading {
            plan: None,
            windows: vec![w.clone()],
            reached: None,
        };
        assert!(store.record(tool, Ok(ok)));
        let first = store.all()[0].clone();
        assert_eq!(first.read_ms, first.checked_ms);
        std::thread::sleep(std::time::Duration::from_millis(5));
        assert!(store.record(tool, Err("offline".into())));
        let after = store.all()[0].clone();
        assert_eq!(after.windows, [w]);
        assert_eq!(after.read_ms, first.read_ms);
        assert!(after.checked_ms > after.read_ms);
        assert_eq!(after.error.as_deref(), Some("offline"));
    }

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
