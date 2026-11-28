//! Token use and prompt-cache timing, read from Claude Code transcripts.
//!
//! Each API response is written to the session's transcript
//! (`~/.claude/projects/<folder>/<conversation>.jsonl`) as `assistant` lines
//! carrying the model, `usage` and a timestamp; a response with several
//! content blocks repeats the same `requestId`, so we keep the latest usage
//! per request. Subagent (sidechain) requests are left out: they have their
//! own caches.
//!
//! The file only grows, so we read it incrementally from where we stopped.

use hex_protocol::{ModelUsage, Usage};
use serde_json::Value;
use std::{
    collections::HashMap,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
};

const FIVE_MINUTES: u64 = 5 * 60_000;
const ONE_HOUR: u64 = 60 * 60_000;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Request {
    order: usize,
    model: Option<String>,
    input: u64,
    output: u64,
    cache_read: u64,
    cache_write: u64,
    /// The part of `cache_write` that went to the 1 hour cache.
    cache_write_1h: u64,
    finished_ms: u64,
    ttl_ms: u64,
}

impl Request {
    fn context(&self) -> u64 {
        self.input + self.cache_read + self.cache_write
    }
}

#[derive(Default)]
pub struct Tracker {
    path: Option<PathBuf>,
    offset: u64,
    /// An incomplete last line, waiting for the rest.
    partial: Vec<u8>,
    requests: HashMap<String, Request>,
    /// Cache lifetime of the last request that said (reads don't).
    ttl_ms: u64,
    /// The conversation's name from `/rename`, and Claude's own title.
    pub name: Option<String>,
    pub summary: Option<String>,
}

impl Tracker {
    /// Read whatever `path` gained since last time (starting over if it's a
    /// different file). Returns the usage, or `None` before any request.
    pub fn poll(&mut self, path: &Path) -> Option<Usage> {
        if self.path.as_deref() != Some(path) {
            *self = Self {
                path: Some(path.to_path_buf()),
                ..Self::default()
            };
        }
        if let Ok(mut file) = std::fs::File::open(path) {
            let len = file.metadata().map(|m| m.len()).unwrap_or(0);
            if len < self.offset {
                // Rewritten from scratch; read it again.
                *self = Self {
                    path: Some(path.to_path_buf()),
                    ..Self::default()
                };
            }
            let mut fresh = Vec::new();
            if file.seek(SeekFrom::Start(self.offset)).is_ok()
                && file.read_to_end(&mut fresh).is_ok()
            {
                self.offset += fresh.len() as u64;
                self.feed(&fresh);
            }
        }
        self.usage()
    }

    fn feed(&mut self, bytes: &[u8]) {
        self.partial.extend_from_slice(bytes);
        let Some(end) = self.partial.iter().rposition(|&b| b == b'\n') else {
            return;
        };
        let complete: Vec<u8> = self.partial.drain(..=end).collect();
        for line in complete.split(|&b| b == b'\n') {
            // Most lines aren't API responses; skip them before parsing.
            if line.windows(7).any(|w| w == b"\"usage\"") {
                self.line(line);
            } else if line.windows(7).any(|w| w == b"-title\"") {
                self.title(line);
            }
        }
    }

    /// `{"type":"custom-title","customTitle":…}` (`/rename`) or
    /// `{"type":"ai-title","aiTitle":…}`; the latest of each wins.
    fn title(&mut self, line: &[u8]) {
        let Ok(v) = serde_json::from_slice::<Value>(line) else {
            return;
        };
        let text = |key: &str| {
            v[key]
                .as_str()
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(str::to_owned)
        };
        match v["type"].as_str() {
            Some("custom-title") => self.name = text("customTitle"),
            Some("ai-title") => self.summary = text("aiTitle").or(self.summary.take()),
            _ => {}
        }
    }

    fn line(&mut self, line: &[u8]) {
        let Ok(v) = serde_json::from_slice::<Value>(line) else {
            return;
        };
        if v["type"] != "assistant" || v["isSidechain"] == true {
            return;
        }
        let message = &v["message"];
        let usage = &message["usage"];
        if !usage.is_object() {
            return;
        }
        let n = |v: &Value| v.as_u64().unwrap_or(0);
        let creation = &usage["cache_creation"];
        let ttl_ms = match v["promptCacheRequested"].as_str() {
            Some("1h") => Some(ONE_HOUR),
            Some("5m") => Some(FIVE_MINUTES),
            _ if n(&creation["ephemeral_1h_input_tokens"]) > 0 => Some(ONE_HOUR),
            _ if n(&creation["ephemeral_5m_input_tokens"]) > 0 => Some(FIVE_MINUTES),
            _ => None,
        };
        if let Some(ttl) = ttl_ms {
            self.ttl_ms = ttl;
        }
        let key = v["requestId"]
            .as_str()
            .or_else(|| message["id"].as_str())
            .or_else(|| v["uuid"].as_str())
            .unwrap_or_default()
            .to_owned();
        let write = n(&usage["cache_creation_input_tokens"]);
        let write_1h = match creation["ephemeral_1h_input_tokens"].as_u64() {
            Some(t) => t,
            // No breakdown: it went wherever this request's cache lives.
            None if ttl_ms.unwrap_or(self.ttl_ms) == ONE_HOUR => write,
            None => 0,
        };
        let order = self
            .requests
            .get(&key)
            .map_or(self.requests.len(), |r| r.order);
        self.requests.insert(
            key,
            Request {
                order,
                model: message["model"].as_str().map(str::to_owned),
                input: n(&usage["input_tokens"]),
                output: n(&usage["output_tokens"]),
                cache_read: n(&usage["cache_read_input_tokens"]),
                cache_write: write,
                cache_write_1h: write_1h.min(write),
                finished_ms: v["timestamp"].as_str().and_then(parse_time_ms).unwrap_or(0),
                ttl_ms: ttl_ms.unwrap_or(self.ttl_ms),
            },
        );
    }

    fn usage(&self) -> Option<Usage> {
        let last = self.requests.values().max_by_key(|r| r.order)?;
        let mut u = Usage {
            model: last.model.clone(),
            context_tokens: last.context(),
            requests: self.requests.len() as u32,
            last_request_ms: self
                .requests
                .values()
                .map(|r| r.finished_ms)
                .max()
                .unwrap_or(0),
            cache_ttl_ms: if last.ttl_ms > 0 {
                last.ttl_ms
            } else {
                FIVE_MINUTES
            },
            ..Usage::default()
        };
        let mut requests: Vec<&Request> = self.requests.values().collect();
        requests.sort_by_key(|r| r.order);
        for r in requests {
            u.input_tokens += r.input;
            u.output_tokens += r.output;
            u.cache_read_tokens += r.cache_read;
            u.cache_write_tokens += r.cache_write;
            let model = r.model.clone().unwrap_or_default();
            let i = match u.by_model.iter().position(|m| m.model == model) {
                Some(i) => i,
                None => {
                    u.by_model.push(ModelUsage {
                        model,
                        ..ModelUsage::default()
                    });
                    u.by_model.len() - 1
                }
            };
            let m = &mut u.by_model[i];
            m.requests += 1;
            m.input_tokens += r.input;
            m.output_tokens += r.output;
            m.cache_read_tokens += r.cache_read;
            m.cache_write_1h_tokens += r.cache_write_1h;
            m.cache_write_5m_tokens += r.cache_write - r.cache_write_1h;
        }
        Some(u)
    }
}

/// `2026-11-27T10:53:31.117Z` → Unix ms. Only UTC (`Z`), which is what
/// Claude Code writes.
pub fn parse_time_ms(s: &str) -> Option<u64> {
    let s = s.strip_suffix('Z')?;
    let (date, time) = s.split_once('T')?;
    let mut d = date.splitn(3, '-').map(|p| p.parse::<i64>().ok());
    let (y, m, day) = (d.next()??, d.next()??, d.next()??);
    let (hms, frac) = time.split_once('.').unwrap_or((time, "0"));
    let mut t = hms.splitn(3, ':').map(|p| p.parse::<i64>().ok());
    let (hh, mm, ss) = (t.next()??, t.next()??, t.next()??);
    let ms: i64 = format!("{frac:0<3}")[..3].parse().ok()?;
    // Days from 1970-01-01 (Howard Hinnant's days_from_civil).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let total = ((days * 24 + hh) * 60 + mm) * 60 + ss;
    u64::try_from(total * 1000 + ms).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn titles_from_rename_and_claude() {
        let mut t = Tracker::default();
        t.feed(b"{\"type\":\"ai-title\",\"aiTitle\":\"Word count CLI\"}\n");
        assert_eq!(t.summary.as_deref(), Some("Word count CLI"));
        assert_eq!(t.name, None);
        t.feed(b"{\"type\":\"custom-title\",\"customTitle\":\"wc build\"}\n");
        assert_eq!(t.name.as_deref(), Some("wc build"));
    }

    #[test]
    fn parses_claude_timestamps() {
        assert_eq!(parse_time_ms("1970-01-01T00:00:00.000Z"), Some(0));
        assert_eq!(
            parse_time_ms("2026-11-27T10:53:31.117Z"),
            Some(1_795_776_811_117)
        );
        assert_eq!(parse_time_ms("2000-03-01T00:00:01Z"), Some(951_868_801_000));
        assert_eq!(parse_time_ms("2026-11-27T10:53:31+01:00"), None);
    }

    fn assistant(
        req: &str,
        ts: &str,
        cache: &str,
        input: u64,
        read: u64,
        write: u64,
        output: u64,
    ) -> String {
        format!(
            r#"{{"type":"assistant","requestId":"{req}","timestamp":"{ts}","promptCacheRequested":"{cache}","message":{{"model":"claude-opus-5-5","usage":{{"input_tokens":{input},"cache_read_input_tokens":{read},"cache_creation_input_tokens":{write},"output_tokens":{output}}}}}}}"#
        )
    }

    #[test]
    fn follows_a_growing_transcript() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("c.jsonl");
        let mut f = std::fs::File::create(&path).unwrap();
        let mut t = Tracker::default();
        assert_eq!(t.poll(&path), None);

        writeln!(f, r#"{{"type":"user","message":{{"content":"hi"}}}}"#).unwrap();
        writeln!(
            f,
            "{}",
            assistant("r1", "2026-11-27T10:00:00.000Z", "1h", 10, 0, 5000, 100)
        )
        .unwrap();
        // A second block of the same response, then half of the next line.
        writeln!(
            f,
            "{}",
            assistant("r1", "2026-11-27T10:00:01.000Z", "1h", 10, 0, 5000, 150)
        )
        .unwrap();
        let next = assistant("r2", "2026-11-27T10:02:00.000Z", "5m", 2, 5000, 300, 40);
        write!(f, "{}", &next[..30]).unwrap();
        f.flush().unwrap();

        let u = t.poll(&path).unwrap();
        assert_eq!(
            (u.requests, u.output_tokens, u.context_tokens),
            (1, 150, 5010)
        );
        assert_eq!(u.cache_ttl_ms, ONE_HOUR);

        writeln!(f, "{}", &next[30..]).unwrap();
        // Subagent requests don't count.
        writeln!(f, r#"{{"type":"assistant","isSidechain":true,"requestId":"s","message":{{"usage":{{"output_tokens":999}}}}}}"#).unwrap();
        f.flush().unwrap();
        let u = t.poll(&path).unwrap();
        assert_eq!(u.requests, 2);
        assert_eq!(u.output_tokens, 190);
        assert_eq!(u.context_tokens, 5302);
        assert_eq!(u.cache_read_tokens, 5000);
        assert_eq!(u.cache_write_tokens, 5300);
        assert_eq!(u.cache_ttl_ms, FIVE_MINUTES);
        assert_eq!(
            u.last_request_ms,
            parse_time_ms("2026-11-27T10:02:00.000Z").unwrap()
        );
        assert_eq!(u.model.as_deref(), Some("claude-opus-5-5"));
        // r1 wrote to the 1h cache, r2 to the 5m one (no breakdown in these lines).
        assert_eq!(u.by_model.len(), 1);
        assert_eq!(
            (
                u.by_model[0].cache_write_1h_tokens,
                u.by_model[0].cache_write_5m_tokens
            ),
            (5000, 300)
        );
        assert_eq!(u.by_model[0].requests, 2);

        // Another file starts over.
        let other = dir.path().join("d.jsonl");
        std::fs::write(&other, "").unwrap();
        assert_eq!(t.poll(&other), None);
    }
}
