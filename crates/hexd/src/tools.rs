//! Reading sessions: search across them, read one's conversation or
//! terminal, and the assistant's tools built on those (defined in
//! `hex_protocol::assistant`). The tools run here so the app's model loop
//! and `hexd mcp` (Claude Code) share one implementation.

use crate::{session::Session, transcript, vt};
use hex_protocol::{
    HitSource, ReadWhat, SearchHit, SessionId, SessionInfo, TextEntry,
    assistant::{
        MAX_LINES, MAX_MESSAGES, MAX_SEARCH, ago, label, resolve, session_list, short, source_name,
    },
};
use serde_json::Value;
use std::{
    fmt::Write,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};

/// Longest message `read_session` returns whole; longer ones keep their
/// start and end.
const READ_MESSAGE_CHARS: usize = 6000;

/// Matches for `query` in `sessions` (all of them when `only` is empty),
/// newest first within each session, at most `limit`.
pub fn search(
    sessions: &[Arc<Session>],
    query: &str,
    limit: u32,
    sources: &[HitSource],
    only: &[SessionId],
) -> Vec<SearchHit> {
    let wants = |source: HitSource| sources.is_empty() || sources.contains(&source);
    let sessions: Vec<&Arc<Session>> = sessions
        .iter()
        .filter(|s| only.is_empty() || only.contains(&s.info().id))
        .collect();
    let limit = limit.clamp(1, 1000) as usize;
    // Each session's newest matches, a share of the limit each.
    let per_session = limit.div_ceil(sessions.len().max(1)).max(20);
    let mut hits = Vec::new();
    for s in sessions {
        let session = s.info().id;
        let conversation = wants(HitSource::You) || wants(HitSource::Agent);
        if let Some(path) = s.transcript().filter(|_| conversation) {
            let roles = (wants(HitSource::You), wants(HitSource::Agent));
            for h in transcript::search(&path, query, per_session, roles) {
                hits.push(SearchHit {
                    session,
                    source: match h.role {
                        transcript::Role::You => HitSource::You,
                        transcript::Role::Agent => HitSource::Agent,
                    },
                    lines_ago: 0,
                    time_ms: h.time_ms,
                    text: h.text,
                    at: h.at,
                });
            }
        }
        if wants(HitSource::Terminal) {
            for (lines_ago, text, at) in vt::find(&s.text(), query, per_session, 200) {
                hits.push(SearchHit {
                    session,
                    source: HitSource::Terminal,
                    lines_ago,
                    time_ms: None,
                    text,
                    at,
                });
            }
        }
    }
    hits.truncate(limit);
    hits
}

/// `limit` messages (or lines) of `session`, oldest first, ending `skip`
/// before the newest; plus how many there are in all.
pub fn read_session(
    session: &Session,
    what: ReadWhat,
    limit: usize,
    skip: usize,
) -> anyhow::Result<(u32, Vec<TextEntry>)> {
    let entries: Vec<TextEntry> = match what {
        ReadWhat::Conversation => {
            let path = session.transcript().ok_or_else(|| {
                anyhow::anyhow!(
                    "this session has no conversation to read (only Claude Code sessions do); read its terminal instead"
                )
            })?;
            transcript::messages(&path)
                .into_iter()
                .map(|m| TextEntry {
                    source: match m.role {
                        transcript::Role::You => HitSource::You,
                        transcript::Role::Agent => HitSource::Agent,
                    },
                    text: shorten(&m.text, READ_MESSAGE_CHARS),
                    time_ms: m.time_ms,
                })
                .collect()
        }
        ReadWhat::Terminal => {
            let mut lines = session.text();
            while lines.last().is_some_and(|l| l.trim().is_empty()) {
                lines.pop();
            }
            lines
                .into_iter()
                .map(|text| TextEntry {
                    source: HitSource::Terminal,
                    text,
                    time_ms: None,
                })
                .collect()
        }
    };
    let total = entries.len();
    let end = total.saturating_sub(skip);
    let start = end.saturating_sub(limit.clamp(1, 2000));
    Ok((total as u32, entries[start..end].to_vec()))
}

/// `text` cut to about `max` characters, keeping its start and end.
fn shorten(text: &str, max: usize) -> String {
    let count = text.chars().count();
    if count <= max {
        return text.to_owned();
    }
    let head: String = text.chars().take(max * 2 / 3).collect();
    let tail: String = text.chars().skip(count - max / 3).collect();
    format!("{head}\n[… {} characters left out …]\n{tail}", count - max)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

/// Run the assistant tool `name`; `Err` is shown to the model as a failed
/// call.
pub fn run(name: &str, input: &Value, sessions: &[Arc<Session>]) -> Result<String, String> {
    let now = now_ms();
    let infos: Vec<SessionInfo> = sessions.iter().map(|s| s.info()).collect();
    let num =
        |key: &str, default: u64, max: u64| input[key].as_u64().unwrap_or(default).clamp(1, max);
    let skip = input["skip"].as_u64().unwrap_or(0) as usize;
    match name {
        "list_sessions" => Ok(session_list(&infos, now)),
        "search" => {
            let query = input["query"]
                .as_str()
                .unwrap_or_default()
                .trim()
                .to_owned();
            if query.chars().count() < 2 {
                return Err("query needs at least 2 characters".into());
            }
            let sources: Vec<HitSource> = input["sources"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|s| serde_json::from_value(s.clone()).ok())
                .collect();
            let only = input["sessions"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(|id| resolve(id, &infos).map(|s| s.id))
                .collect::<Result<Vec<_>, _>>()?;
            let hits = search(
                sessions,
                &query,
                num("limit", 40, MAX_SEARCH) as u32,
                &sources,
                &only,
            );
            if hits.is_empty() {
                return Ok(format!("No matches for “{query}”."));
            }
            let mut out = String::new();
            let mut current: Option<SessionId> = None;
            for hit in &hits {
                if current != Some(hit.session) {
                    current = Some(hit.session);
                    let head = infos.iter().find(|s| s.id == hit.session).map_or_else(
                        || short(hit.session),
                        |s| format!("{} ({})", label(s), short(s.id)),
                    );
                    let _ = write!(out, "\n## {head}\n");
                }
                let when = hit
                    .time_ms
                    .map(|t| format!(", {}", ago(now, t)))
                    .unwrap_or_default();
                let _ = writeln!(
                    out,
                    "- [{}{when}] {}",
                    source_name(hit.source),
                    hit.text.trim()
                );
            }
            Ok(format!("{} matches, newest first:\n{out}", hits.len()))
        }
        "read_conversation" | "read_terminal" => {
            let info = resolve(input["session"].as_str().unwrap_or_default(), &infos)?;
            let session = sessions
                .iter()
                .find(|s| s.info().id == info.id)
                .ok_or("that session just closed")?;
            let (what, count) = if name == "read_conversation" {
                (ReadWhat::Conversation, num("last", 20, MAX_MESSAGES))
            } else {
                (ReadWhat::Terminal, num("lines", 80, MAX_LINES))
            };
            let (total, entries) =
                read_session(session, what, count as usize, skip).map_err(|e| e.to_string())?;
            let end = (total as usize).saturating_sub(skip);
            let start = end.saturating_sub(entries.len());
            let mut out = String::new();
            match what {
                ReadWhat::Conversation => {
                    if total == 0 {
                        return Ok(format!("{} has no messages yet.", label(&info)));
                    }
                    let more = if start > 0 {
                        "; skip more to read earlier ones"
                    } else {
                        ""
                    };
                    let _ = writeln!(
                        out,
                        "Messages {}–{end} of {total} in {} (oldest first{more}):",
                        start + 1,
                        label(&info),
                    );
                    for e in entries {
                        let when = e
                            .time_ms
                            .map(|t| format!(", {}", ago(now, t)))
                            .unwrap_or_default();
                        let _ = write!(
                            out,
                            "\n[{}{when}]\n{}\n",
                            source_name(e.source),
                            e.text.trim()
                        );
                    }
                }
                ReadWhat::Terminal => {
                    let _ = writeln!(
                        out,
                        "Lines {}–{end} of {total} in {}'s terminal:\n",
                        start + 1,
                        label(&info)
                    );
                    for e in entries {
                        out.push_str(e.text.trim_end());
                        out.push('\n');
                    }
                }
            }
            Ok(out)
        }
        other => Err(format!("there is no tool called {other}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_messages_keep_both_ends() {
        let text = format!("start{}end", "x".repeat(10_000));
        let short = shorten(&text, 300);
        assert!(
            short.starts_with("start") && short.ends_with("end"),
            "{short}"
        );
        assert!(short.contains("characters left out"));
        assert_eq!(shorten("brief", 300), "brief");
    }

    #[test]
    fn unknown_tools_and_short_queries_fail() {
        assert!(run("delete_everything", &Value::Null, &[]).is_err());
        assert!(run("search", &serde_json::json!({"query": "x"}), &[]).is_err());
        assert_eq!(
            run("list_sessions", &Value::Null, &[]).unwrap(),
            "No sessions are open."
        );
    }
}
