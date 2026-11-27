//! OSC 7501 "program status": agents report what they're doing straight into
//! the terminal stream, so hex needs no per-agent configuration.
//!
//! Claude Code first asks `ESC ] 7501 ; ? ST` and only reports if the terminal
//! answers (with anything starting `?`). Reports look like
//! `ESC ] 7501 ; state=blocked:app=claude-code:kind=…:msg=<base64> ST`, with
//! `state` one of working, blocked, done, idle, error or clear, and `title` /
//! `msg` base64-encoded. ST is `ESC \` or BEL.
//!
//! hexd answers the probe itself (not the GUI), so it works with no window
//! attached and before any attached terminal answers the probe's DA1 sentinel.

use base64::{Engine, engine::general_purpose::STANDARD};
use hex_protocol::AgentState;

const START: &[u8] = b"\x1b]7501;";
/// Our answer to the probe.
pub const PROBE_REPLY: &[u8] = b"\x1b]7501;?\x1b\\";
/// Give up on a sequence that never terminates.
const MAX_SEQUENCE: usize = 8 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    /// The program asked whether we speak the protocol.
    Probe,
    Status(Status),
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Status {
    pub state: String,
    pub app: Option<String>,
    pub kind: Option<String>,
    pub progress: Option<u8>,
    pub title: Option<String>,
    pub msg: Option<String>,
}

impl Status {
    /// The agent state this maps to, or `None` for states we don't track (`clear`).
    pub fn agent_state(&self) -> Option<AgentState> {
        let reason = || self.msg.clone().or_else(|| self.kind.clone());
        Some(match self.state.as_str() {
            "working" => AgentState::Working,
            "blocked" => AgentState::NeedsAttention { reason: reason() },
            "error" => AgentState::NeedsAttention {
                reason: Some(self.msg.clone().unwrap_or_else(|| "error".into())),
            },
            "done" | "idle" => AgentState::Idle,
            _ => return None,
        })
    }

    /// Working and finishing both mean a model call just happened.
    pub fn is_activity(&self) -> bool {
        matches!(self.state.as_str(), "working" | "done")
    }
}

fn parse(data: &[u8]) -> Option<Event> {
    if data.first() == Some(&b'?') {
        return Some(Event::Probe);
    }
    let text = std::str::from_utf8(data).ok()?;
    let mut status = Status::default();
    let decode = |v: &str| {
        STANDARD
            .decode(v)
            .ok()
            .and_then(|b| String::from_utf8(b).ok())
            .map(|s| s.trim().to_owned())
            .filter(|s| !s.is_empty())
    };
    for field in text.split(':') {
        let Some((k, v)) = field.split_once('=') else {
            continue;
        };
        match k {
            "state" => status.state = v.to_owned(),
            "app" => status.app = Some(v.to_owned()),
            "kind" => status.kind = Some(v.to_owned()),
            "progress" => status.progress = v.parse().ok(),
            "title" => status.title = decode(v),
            "msg" => status.msg = decode(v),
            _ => {}
        }
    }
    (!status.state.is_empty()).then_some(Event::Status(status))
}

/// Finds OSC 7501 sequences in PTY output, including ones split across reads.
#[derive(Default)]
pub struct Scanner {
    carry: Vec<u8>,
}

impl Scanner {
    pub fn feed(&mut self, chunk: &[u8]) -> Vec<Event> {
        let owned;
        let buf: &[u8] = if self.carry.is_empty() {
            chunk
        } else {
            self.carry.extend_from_slice(chunk);
            owned = std::mem::take(&mut self.carry);
            &owned
        };

        let mut events = Vec::new();
        let mut pos = 0;
        while let Some(off) = find(&buf[pos..], START) {
            let body = pos + off + START.len();
            match terminator(&buf[body..]) {
                Some((len, skip)) => {
                    events.extend(parse(&buf[body..body + len]));
                    pos = body + len + skip;
                }
                None => {
                    // Unfinished: keep it for the next read (unless it's absurd).
                    if buf.len() - (pos + off) <= MAX_SEQUENCE {
                        self.carry = buf[pos + off..].to_vec();
                    }
                    return events;
                }
            }
        }
        // The tail may be the start of a sequence cut mid-marker.
        let tail = partial_prefix(&buf[pos..]);
        self.carry = buf[buf.len() - tail..].to_vec();
        events
    }
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// Length of the body and of its terminator (BEL, or ESC `\`).
fn terminator(body: &[u8]) -> Option<(usize, usize)> {
    for (i, &b) in body.iter().enumerate() {
        match b {
            0x07 => return Some((i, 1)),
            0x1b => {
                return match body.get(i + 1) {
                    Some(b'\\') => Some((i, 2)),
                    // Another escape starts: treat this one as cut short.
                    Some(_) => Some((i, 0)),
                    None => None,
                };
            }
            _ => {}
        }
    }
    None
}

/// How many trailing bytes of `buf` are a proper prefix of `START`.
fn partial_prefix(buf: &[u8]) -> usize {
    (1..START.len())
        .rev()
        .find(|&n| buf.len() >= n && buf[buf.len() - n..] == START[..n])
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(state: &str) -> Status {
        Status {
            state: state.into(),
            ..Default::default()
        }
    }

    #[test]
    fn finds_probe_and_reports() {
        let mut s = Scanner::default();
        let out = s.feed(
            b"hello\x1b]7501;?\x1b\\more\x1b[0m\x1b]7501;state=blocked:app=claude-code:kind=permission:msg=QWxsb3cgQmFzaD8=\x07tail",
        );
        assert_eq!(
            out,
            [
                Event::Probe,
                Event::Status(Status {
                    state: "blocked".into(),
                    app: Some("claude-code".into()),
                    kind: Some("permission".into()),
                    msg: Some("Allow Bash?".into()),
                    ..Default::default()
                })
            ]
        );
    }

    #[test]
    fn handles_sequences_split_across_reads() {
        let whole = b"ab\x1b]7501;state=working:progress=40\x1b\\cd";
        for cut in 1..whole.len() {
            let mut s = Scanner::default();
            let mut out = s.feed(&whole[..cut]);
            out.extend(s.feed(&whole[cut..]));
            assert_eq!(
                out,
                [Event::Status(Status {
                    progress: Some(40),
                    ..status("working")
                })],
                "cut at {cut}"
            );
        }
    }

    #[test]
    fn drops_runaway_sequences() {
        let mut s = Scanner::default();
        let mut junk = b"\x1b]7501;state=".to_vec();
        junk.extend(std::iter::repeat_n(b'x', MAX_SEQUENCE + 10));
        assert!(s.feed(&junk).is_empty());
        assert_eq!(
            s.feed(b"\x1b]7501;state=idle\x07"),
            [Event::Status(status("idle"))]
        );
    }

    #[test]
    fn maps_states() {
        assert_eq!(status("working").agent_state(), Some(AgentState::Working));
        assert_eq!(status("done").agent_state(), Some(AgentState::Idle));
        assert_eq!(status("clear").agent_state(), None);
        let blocked = Status {
            kind: Some("question".into()),
            ..status("blocked")
        };
        assert_eq!(
            blocked.agent_state(),
            Some(AgentState::NeedsAttention {
                reason: Some("question".into())
            })
        );
    }
}
