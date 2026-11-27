//! State for agents that don't report it (no OSC 7501, no hooks): Working
//! while the program prints, then, once it has been quiet for a while,
//! Needs you if the bottom of the screen looks like a question, else Idle.
//!
//! Keystrokes echoed back don't count as work. An agent that does report
//! its state (OSC 7501) takes over and the guessing stops.

use regex::Regex;
use std::time::{Duration, Instant};

/// How long a program must be quiet before we decide what it's waiting for.
pub const DEFAULT_IDLE_AFTER: Duration = Duration::from_millis(2500);

/// Prompts that mean "your turn", matched against the last lines on screen.
pub const DEFAULT_ATTENTION: &[&str] = &[
    r"(?i)\((y/n|yes/no)\)",
    r"(?i)\[(y/n)\]",
    r"(?i)^\W*(allow|approve|confirm|proceed|continue|run|apply|do you want to)\b.*\?\W*$",
    r"(?i)press enter to (continue|confirm)",
];

/// Output this soon after a keystroke, and this small, is the echo.
const ECHO_WINDOW: Duration = Duration::from_millis(150);
const ECHO_BYTES: usize = 32;
/// How many lines from the bottom to look at for a question.
const LOOK_BACK: usize = 6;

#[derive(Debug)]
pub struct Heuristic {
    pub idle_after: Duration,
    pub attention: Vec<Regex>,
}

impl Heuristic {
    /// Compile `patterns` (or the defaults); bad patterns are logged and skipped.
    pub fn new(idle_after: Option<Duration>, patterns: Option<&[String]>) -> Self {
        let defaults: Vec<String> = DEFAULT_ATTENTION.iter().map(|p| (*p).to_owned()).collect();
        let attention = patterns
            .unwrap_or(&defaults)
            .iter()
            .filter_map(|p| match Regex::new(p) {
                Ok(r) => Some(r),
                Err(e) => {
                    tracing::warn!("ignoring attention pattern {p:?}: {e}");
                    None
                }
            })
            .collect();
        Self {
            idle_after: idle_after.unwrap_or(DEFAULT_IDLE_AFTER),
            attention,
        }
    }

    /// The question on screen, if the last non-empty lines hold one.
    pub fn question(&self, lines: &[String]) -> Option<String> {
        lines
            .iter()
            .rev()
            .filter(|l| !l.trim().is_empty())
            .take(LOOK_BACK)
            .find(|l| self.attention.iter().any(|r| r.is_match(l)))
            .map(|l| {
                let line = l.trim();
                match line.char_indices().nth(80) {
                    Some((i, _)) => format!("{}…", &line[..i]),
                    None => line.to_owned(),
                }
            })
    }
}

/// What a session's program has been doing.
#[derive(Debug, Default)]
pub struct Activity {
    last_output: Option<Instant>,
    last_input: Option<Instant>,
    /// The program reports its own state; stop guessing.
    pub reports_itself: bool,
}

impl Activity {
    pub fn input(&mut self, now: Instant) {
        self.last_input = Some(now);
    }

    /// Record output; returns whether it counts as the program working.
    pub fn output(&mut self, bytes: usize, now: Instant) -> bool {
        let echo = bytes <= ECHO_BYTES
            && self
                .last_input
                .is_some_and(|t| now.duration_since(t) <= ECHO_WINDOW);
        if !echo {
            self.last_output = Some(now);
        }
        !echo && !self.reports_itself
    }

    /// Whether the program has been quiet for `idle_after` (since it last
    /// printed, or since `started` if it never has).
    pub fn quiet(&self, started: Instant, idle_after: Duration, now: Instant) -> bool {
        now.duration_since(self.last_output.unwrap_or(started)) >= idle_after
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(text: &str) -> Vec<String> {
        text.lines().map(str::to_owned).collect()
    }

    #[test]
    fn finds_questions_near_the_bottom() {
        let h = Heuristic::new(None, None);
        assert_eq!(
            h.question(&lines("Edit src/main.rs\nApply these changes? (y/n)\n\n"))
                .as_deref(),
            Some("Apply these changes? (y/n)")
        );
        assert!(
            h.question(&lines("> Allow running `cargo test`?\n"))
                .is_some()
        );
        assert!(h.question(&lines("Do you want to proceed?")).is_some());
        assert!(h.question(&lines("Tests passed.\n> ")).is_none());
        // Too far up to be the current prompt.
        let old = format!("Overwrite file? [y/N]\n{}", "output\n".repeat(10));
        assert!(h.question(&lines(&old)).is_none());
    }

    #[test]
    fn custom_patterns_replace_the_defaults() {
        let h = Heuristic::new(
            Some(Duration::from_secs(1)),
            Some(&["^>>> $".to_owned(), "(".to_owned()]),
        );
        assert_eq!(h.attention.len(), 1, "the bad pattern is skipped");
        assert!(h.question(&lines("hi\n>>> ")).is_some());
        assert!(h.question(&lines("Continue? (y/n)")).is_none());
        assert_eq!(h.idle_after, Duration::from_secs(1));
    }

    #[test]
    fn echo_is_not_work_and_quiet_means_settled() {
        let t0 = Instant::now();
        let mut a = Activity::default();
        assert!(!a.quiet(t0, DEFAULT_IDLE_AFTER, t0 + Duration::from_secs(1)));
        assert!(a.quiet(t0, DEFAULT_IDLE_AFTER, t0 + Duration::from_secs(3)));

        a.input(t0);
        assert!(
            !a.output(1, t0 + Duration::from_millis(20)),
            "the typed character echoing back"
        );
        assert!(
            a.output(4000, t0 + Duration::from_millis(40)),
            "a burst of real output"
        );
        assert!(
            a.output(5, t0 + Duration::from_secs(2)),
            "small output long after typing"
        );

        a.reports_itself = true;
        assert!(!a.output(4000, t0 + Duration::from_secs(3)));
    }
}
