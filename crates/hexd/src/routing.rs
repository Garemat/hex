//! Which tool new work starts on: the user's order (`[routing] order`),
//! skipping a tool that's near its plan limit (see docs/ROUTING.md).
//!
//! Only what wasn't chosen is routed. A spell, tool or model the user (or
//! the asking agent) named is kept; at most the card warns about it.
//! Readings older than [`FRESH_MS`], or none at all, mean "unknown", which
//! counts as room: hex never switches on stale data.

use crate::adapters::Tool;
use crate::limits::Store;
use crate::session::now_ms;
use parking_lot::Mutex;
use std::collections::{BTreeMap, HashMap};

/// Readings older than this don't count.
pub const FRESH_MS: u64 = 15 * 60_000;
/// The default switch point, percent used.
const SWITCH_AT: u8 = 90;
/// How far below its switch point a tool must drop to count as having
/// room again before its reset (so routing doesn't flap).
const HYSTERESIS: u8 = 10;
/// hex's own agents switch this much earlier by default.
const RESERVE: u8 = 15;
/// The windows that drive routing. Others (a model's own week) only show.
const WINDOWS: [&str; 2] = ["5h", "week"];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fallback {
    /// A choice on the card that's shown anyway, ticked to switch.
    Ask,
    /// Switch, and say so on the card.
    Auto,
    /// Use the order as it is.
    Never,
}

/// `[routing]` in settings.toml.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    /// Tool ids, most preferred first; every known tool is in it (the ones
    /// the user didn't list go last, in the adapters' order).
    pub order: Vec<String>,
    pub fallback: Fallback,
    /// Percent used per window ("5h", "week").
    pub switch_at: BTreeMap<String, u8>,
    /// Per-tool overrides of `switch_at`.
    pub tools: BTreeMap<String, BTreeMap<String, u8>>,
    pub reserve: u8,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            order: Self::full_order(Vec::new()),
            fallback: Fallback::Ask,
            switch_at: BTreeMap::new(),
            tools: BTreeMap::new(),
            reserve: RESERVE,
        }
    }
}

fn percents(v: Option<&toml::Value>) -> BTreeMap<String, u8> {
    v.and_then(|v| v.as_table())
        .map(|t| {
            t.iter()
                .filter_map(|(k, v)| Some((k.clone(), v.as_integer()?.clamp(1, 100) as u8)))
                .collect()
        })
        .unwrap_or_default()
}

impl Settings {
    pub fn load() -> Self {
        let table = crate::approvals::setting_value(&["routing"]);
        let get = |k: &str| table.as_ref().and_then(|t| t.get(k));
        let mut order: Vec<String> = get("order")
            .and_then(|v| v.as_array())
            .map(|a| {
                a.iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        // Before [routing], the one tool picked was `default_tool`.
        if order.is_empty()
            && let Some(t) =
                crate::approvals::setting_at(&["default_tool"]).filter(|t| !t.is_empty())
        {
            order.push(t);
        }
        let tools = get("tools")
            .and_then(|v| v.as_table())
            .map(|t| {
                t.iter()
                    .map(|(id, v)| (id.clone(), percents(v.get("switch_at"))))
                    .collect()
            })
            .unwrap_or_default();
        Self {
            order: Self::full_order(order),
            fallback: match get("fallback").and_then(|v| v.as_str()) {
                Some("auto") => Fallback::Auto,
                Some("never") => Fallback::Never,
                _ => Fallback::Ask,
            },
            switch_at: percents(get("switch_at")),
            tools,
            reserve: get("reserve")
                .and_then(|v| v.as_integer())
                .map_or(RESERVE, |r| r.clamp(0, 50) as u8),
        }
    }

    /// The user's order, then every other tool hex knows.
    fn full_order(mut order: Vec<String>) -> Vec<String> {
        order.retain(|id| crate::adapters::get(id).is_some());
        order.dedup();
        for t in crate::adapters::all() {
            if !order.iter().any(|o| o == t.id()) {
                order.push(t.id().to_owned());
            }
        }
        order
    }

    /// Percent used at which `tool` counts as near its `window` limit.
    pub fn threshold(&self, tool: &str, window: &str, role: Role) -> u8 {
        let base = self
            .tools
            .get(tool)
            .and_then(|t| t.get(window))
            .or_else(|| self.switch_at.get(window))
            .copied()
            .unwrap_or(SWITCH_AT);
        match role {
            Role::Lead => base,
            Role::Helper => base.saturating_sub(self.reserve).max(1),
        }
    }
}

/// Whose work it is: the user's own sessions, or hex's own agents (the
/// assistant, second opinion, verifier), which leave the last of a tool to
/// the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Lead,
    Helper,
}

/// What the work needs of a tool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Can {
    /// Any agent tool.
    Run,
    /// hex's teams and checkers (`Tool::agents`).
    Teams,
    /// hex's assistant.
    Assistant,
}

impl Can {
    fn fits(self, tool: &dyn Tool) -> bool {
        match self {
            Can::Run => true,
            Can::Teams => tool.agents().is_some(),
            Can::Assistant => tool.assistant().is_some(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct Need<'a> {
    pub role: Role,
    pub can: Can,
    /// Not this tool (a checker runs beside a session on it).
    pub avoid: Option<&'a str>,
}

/// A tool passed over, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skip {
    pub tool: &'static str,
    /// "Claude Code is at 93% of its 5h limit (resets 15:40)".
    pub why: String,
    /// When the window that's near resets, if known.
    pub resets_ms: Option<u64>,
}

#[derive(Clone)]
pub struct Route {
    /// The tool to use.
    pub tool: &'static dyn Tool,
    /// The one the order would have used.
    pub preferred: &'static dyn Tool,
    /// Tools before `tool` in the order that were near their limits.
    pub skipped: Vec<Skip>,
    /// Every tool that could do it is near its limit; `tool` has the most
    /// left.
    pub all_near: bool,
    pub fallback: Fallback,
}

impl std::fmt::Debug for Route {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Route")
            .field("tool", &self.tool.id())
            .field("preferred", &self.preferred.id())
            .field("skipped", &self.skipped)
            .field("all_near", &self.all_near)
            .finish()
    }
}

impl Route {
    /// Starting somewhere other than the order's first choice.
    pub fn switched(&self) -> bool {
        self.tool.id() != self.preferred.id()
    }

    /// Why, in a sentence, when it matters: "Claude Code is at 93% of its
    /// 5h limit (resets 15:40), so this starts on Codex."
    pub fn note(&self) -> Option<String> {
        let whys: Vec<&str> = self.skipped.iter().map(|s| s.why.as_str()).collect();
        if self.all_near {
            return Some(format!(
                "Every tool that can do this is near its limit ({}); {} has the most left.",
                whys.join("; "),
                self.tool.name()
            ));
        }
        (!whys.is_empty()).then(|| {
            format!(
                "{}, so this starts on {}.",
                whys.join("; "),
                self.tool.name()
            )
        })
    }

    /// The card's choice for a switch, when the user is asked.
    pub fn choice(&self, router: &Router) -> Option<hex_protocol::Choice> {
        (self.fallback == Fallback::Ask && self.switched() && !self.all_near).then(|| {
            let why = self
                .skipped
                .iter()
                .find(|s| s.tool == self.preferred.id())
                .map(|s| s.why.clone())
                .unwrap_or_default();
            hex_protocol::Choice {
                key: CHOICE.into(),
                label: format!(
                    "Start on {} instead of {}: {why}",
                    self.tool.name(),
                    self.preferred.name()
                ),
                on: router
                    .remembered(self.preferred.id(), self.tool.id())
                    .unwrap_or(true),
            }
        })
    }

    /// The tool to use given the card's answer, remembering it until the
    /// preferred tool's window resets.
    pub fn answered(
        &self,
        router: &Router,
        picked: &std::collections::BTreeMap<String, bool>,
    ) -> &'static dyn Tool {
        match picked.get(CHOICE) {
            Some(&yes) => {
                let until = self
                    .skipped
                    .iter()
                    .find(|s| s.tool == self.preferred.id())
                    .and_then(|s| s.resets_ms);
                router.remember(self.preferred.id(), self.tool.id(), yes, until);
                if yes { self.tool } else { self.preferred }
            }
            None if self.fallback == Fallback::Never => self.preferred,
            None => self.tool,
        }
    }
}

/// The card choice's key.
pub const CHOICE: &str = "route";

/// What the router keeps between choices.
#[derive(Default)]
pub struct Router {
    /// (tool, window) → its reset (0 when unknown), while it's near.
    episodes: Mutex<HashMap<(String, String), u64>>,
    /// (preferred, fallback) → (switch?, until when).
    answers: Mutex<HashMap<(String, String), (bool, u64)>>,
}

/// "15:40", or "Mon 04:00" when it's a day or more off.
fn clock(ms: u64) -> String {
    let Ok(at) = jiff::Timestamp::from_millisecond(ms as i64) else {
        return String::new();
    };
    let at = at.to_zoned_datetime(jiff::tz::TimeZone::system());
    if ms.saturating_sub(now_ms()) < 20 * 3_600_000 {
        at.strftime("%H:%M").to_string()
    } else {
        at.strftime("%a %H:%M").to_string()
    }
}

impl Router {
    /// The answer given for switching `from` → `to`, until its window
    /// resets.
    pub fn remembered(&self, from: &str, to: &str) -> Option<bool> {
        let mut answers = self.answers.lock();
        let key = (from.to_owned(), to.to_owned());
        match answers.get(&key) {
            Some(&(yes, until)) if now_ms() < until => Some(yes),
            Some(_) => {
                answers.remove(&key);
                None
            }
            None => None,
        }
    }

    /// Without a reset time, an answer lasts an hour.
    fn remember(&self, from: &str, to: &str, yes: bool, until: Option<u64>) {
        let until = until.unwrap_or_else(|| now_ms() + 3_600_000);
        self.answers
            .lock()
            .insert((from.to_owned(), to.to_owned()), (yes, until));
    }

    /// Whether `tool` has room for `role`'s work, from fresh readings.
    /// `Err` says why not.
    pub fn room(
        &self,
        settings: &Settings,
        limits: &Store,
        tool: &dyn Tool,
        role: Role,
    ) -> Result<(), Skip> {
        let Some(l) = limits.get(tool.id()) else {
            return Ok(());
        };
        let now = now_ms();
        if l.read_ms == 0 || now.saturating_sub(l.read_ms) > FRESH_MS {
            return Ok(());
        }
        let mut episodes = self.episodes.lock();
        let mut worst: Option<Skip> = None;
        for w in l
            .windows
            .iter()
            .filter(|w| WINDOWS.contains(&w.label.as_str()))
        {
            let at = settings.threshold(tool.id(), &w.label, role);
            let key = (tool.id().to_owned(), w.label.clone());
            // Still in an episode: not reset yet, and not well below the line.
            let episode = episodes
                .get(&key)
                .is_some_and(|&until| (until == 0 || now < until) && w.used + HYSTERESIS >= at);
            if w.used >= at || episode {
                episodes.insert(key, w.resets_ms.unwrap_or(0));
                let resets = w
                    .resets_ms
                    .map(|ms| format!(" (resets {})", clock(ms)))
                    .unwrap_or_default();
                let skip = Skip {
                    tool: tool.id(),
                    why: format!(
                        "{} is at {}% of its {} limit{resets}",
                        tool.name(),
                        w.used,
                        w.label
                    ),
                    resets_ms: w.resets_ms,
                };
                // The window that's out longest decides when it's back.
                if worst.as_ref().is_none_or(|s| s.resets_ms < skip.resets_ms) {
                    worst = Some(skip);
                }
            } else {
                episodes.remove(&key);
            }
        }
        if worst.is_none()
            && let Some(r) = &l.reached
        {
            worst = Some(Skip {
                tool: tool.id(),
                why: format!(
                    "{} says a limit is reached ({})",
                    tool.name(),
                    r.replace('_', " ")
                ),
                resets_ms: None,
            });
        }
        worst.map_or(Ok(()), Err)
    }

    /// The tool for `need`: the first in the order that's installed, can do
    /// it, and has room. `None` when nothing installed can do it.
    pub fn route(
        &self,
        settings: &Settings,
        limits: &Store,
        need: &Need,
        installed: impl Fn(&str) -> bool,
    ) -> Option<Route> {
        let candidates: Vec<&'static dyn Tool> = settings
            .order
            .iter()
            .filter_map(|id| crate::adapters::get(id))
            .filter(|t| need.can.fits(*t) && installed(t.id()) && Some(t.id()) != need.avoid)
            .collect();
        let preferred = *candidates.first()?;
        let route = |tool, skipped, all_near| Route {
            tool,
            preferred,
            skipped,
            all_near,
            fallback: settings.fallback,
        };
        if settings.fallback == Fallback::Never {
            return Some(route(preferred, Vec::new(), false));
        }
        let mut skipped = Vec::new();
        for &tool in &candidates {
            match self.room(settings, limits, tool, need.role) {
                Ok(()) => return Some(route(tool, skipped, false)),
                Err(skip) => skipped.push(skip),
            }
        }
        // All near: the one with the most left.
        let most_left = candidates
            .iter()
            .copied()
            .min_by_key(|t| {
                limits
                    .get(t.id())
                    .map(|l| {
                        l.windows
                            .iter()
                            .filter(|w| WINDOWS.contains(&w.label.as_str()))
                            .map(|w| w.used)
                            .max()
                            .unwrap_or(0)
                    })
                    .unwrap_or(0)
            })
            .unwrap_or(preferred);
        Some(route(most_left, skipped, true))
    }

    /// A warning for a tool that was named (so not routed) but is near its
    /// limit.
    pub fn warning(
        &self,
        settings: &Settings,
        limits: &Store,
        tool: &dyn Tool,
        role: Role,
    ) -> Option<String> {
        self.room(settings, limits, tool, role).err().map(|s| s.why)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::{Reading, get};
    use hex_protocol::LimitWindow;

    fn reading(used_5h: u8, used_week: u8) -> Reading {
        let w = |label: &str, used| LimitWindow {
            label: label.into(),
            used,
            resets: None,
            resets_ms: Some(now_ms() + 3_600_000),
        };
        Reading {
            plan: None,
            windows: vec![w("5h", used_5h), w("week", used_week)],
            reached: None,
        }
    }

    fn settings(order: &[&str]) -> Settings {
        Settings {
            order: Settings::full_order(order.iter().map(|s| (*s).to_owned()).collect()),
            ..Settings::default()
        }
    }

    const LEAD: Need = Need {
        role: Role::Lead,
        can: Can::Teams,
        avoid: None,
    };
    const ALL: fn(&str) -> bool = |_| true;

    #[test]
    fn follows_the_order_while_there_is_room() {
        let (router, limits) = (Router::default(), Store::default());
        let s = settings(&["codex", "claude"]);
        // No readings: unknown counts as room.
        let r = router.route(&s, &limits, &LEAD, ALL).unwrap();
        assert_eq!((r.tool.id(), r.switched()), ("codex", false));
        limits.record(get("codex").unwrap(), Ok(reading(50, 20)));
        assert_eq!(
            router.route(&s, &limits, &LEAD, ALL).unwrap().tool.id(),
            "codex"
        );
        // Only what's installed.
        let r = router.route(&s, &limits, &LEAD, |t| t == "claude").unwrap();
        assert_eq!(r.tool.id(), "claude");
        assert!(router.route(&s, &limits, &LEAD, |_| false).is_none());
    }

    #[test]
    fn skips_a_tool_near_its_limit_and_says_why() {
        let (router, limits) = (Router::default(), Store::default());
        let s = settings(&["claude", "codex"]);
        limits.record(get("claude").unwrap(), Ok(reading(93, 40)));
        limits.record(get("codex").unwrap(), Ok(reading(10, 5)));
        let r = router.route(&s, &limits, &LEAD, ALL).unwrap();
        assert_eq!((r.tool.id(), r.preferred.id()), ("codex", "claude"));
        let note = r.note().unwrap();
        assert!(
            note.starts_with("Claude Code is at 93% of its 5h limit (resets "),
            "{note}"
        );
        assert!(note.ends_with("so this starts on Codex."), "{note}");
        // The weekly window counts too.
        limits.record(get("claude").unwrap(), Ok(reading(10, 95)));
        let router = Router::default();
        assert_eq!(
            router.route(&s, &limits, &LEAD, ALL).unwrap().tool.id(),
            "codex"
        );
    }

    #[test]
    fn helpers_leave_a_reserve() {
        let (router, limits) = (Router::default(), Store::default());
        let s = settings(&["claude", "codex"]);
        limits.record(get("claude").unwrap(), Ok(reading(80, 10)));
        let helper = Need {
            role: Role::Helper,
            ..LEAD
        };
        assert_eq!(
            router.route(&s, &limits, &LEAD, ALL).unwrap().tool.id(),
            "claude"
        );
        assert_eq!(
            router.route(&s, &limits, &helper, ALL).unwrap().tool.id(),
            "codex"
        );
        // A checker beside a Codex session, with Claude short: nothing else
        // can, so it's every-tool-near on Claude.
        let beside = Need {
            avoid: Some("codex"),
            ..helper
        };
        let r = router.route(&s, &limits, &beside, ALL).unwrap();
        assert_eq!((r.tool.id(), r.all_near), ("claude", true));
    }

    #[test]
    fn stays_switched_until_well_below_or_reset() {
        let (router, limits) = (Router::default(), Store::default());
        let s = settings(&["claude", "codex"]);
        let claude = get("claude").unwrap();
        limits.record(claude, Ok(reading(91, 10)));
        assert_eq!(
            router.route(&s, &limits, &LEAD, ALL).unwrap().tool.id(),
            "codex"
        );
        // 85 is under 90 but not well under: still switched.
        limits.record(claude, Ok(reading(85, 10)));
        assert_eq!(
            router.route(&s, &limits, &LEAD, ALL).unwrap().tool.id(),
            "codex"
        );
        limits.record(claude, Ok(reading(70, 10)));
        assert_eq!(
            router.route(&s, &limits, &LEAD, ALL).unwrap().tool.id(),
            "claude"
        );
    }

    #[test]
    fn stale_or_failed_readings_never_switch() {
        let (router, limits) = (Router::default(), Store::default());
        let s = settings(&["claude", "codex"]);
        let claude = get("claude").unwrap();
        limits.record(claude, Ok(reading(95, 10)));
        limits.age(claude.id(), FRESH_MS + 1);
        assert_eq!(
            router.route(&s, &limits, &LEAD, ALL).unwrap().tool.id(),
            "claude"
        );
    }

    #[test]
    fn never_uses_the_order_as_is() {
        let (router, limits) = (Router::default(), Store::default());
        let mut s = settings(&["claude", "codex"]);
        s.fallback = Fallback::Never;
        limits.record(get("claude").unwrap(), Ok(reading(99, 10)));
        assert_eq!(
            router.route(&s, &limits, &LEAD, ALL).unwrap().tool.id(),
            "claude"
        );
    }

    #[test]
    fn the_card_answer_is_remembered_until_the_reset() {
        let (router, limits) = (Router::default(), Store::default());
        let s = settings(&["claude", "codex"]);
        limits.record(get("claude").unwrap(), Ok(reading(93, 10)));
        let r = router.route(&s, &limits, &LEAD, ALL).unwrap();
        let choice = r.choice(&router).unwrap();
        assert!(choice.on);
        assert!(
            choice
                .label
                .starts_with("Start on Codex instead of Claude Code: Claude Code is at 93%")
        );
        let no = [(CHOICE.to_owned(), false)].into();
        assert_eq!(r.answered(&router, &no).id(), "claude");
        // Next time the box starts unticked.
        assert!(!r.choice(&router).unwrap().on);
        // Auto: no choice, it just switches.
        let auto = Route {
            fallback: Fallback::Auto,
            ..r.clone()
        };
        assert!(auto.choice(&router).is_none());
        assert_eq!(auto.answered(&router, &Default::default()).id(), "codex");
    }

    #[test]
    fn order_reads_settings_and_fills_in_the_rest() {
        assert_eq!(settings(&["codex"]).order, ["codex", "claude"]);
        assert_eq!(settings(&["nope", "claude"]).order, ["claude", "codex"]);
        let mut s = settings(&[]);
        s.switch_at.insert("5h".into(), 80);
        s.tools
            .insert("codex".into(), [("5h".to_owned(), 97)].into());
        assert_eq!(s.threshold("claude", "5h", Role::Lead), 80);
        assert_eq!(s.threshold("claude", "5h", Role::Helper), 65);
        assert_eq!(s.threshold("codex", "5h", Role::Lead), 97);
        assert_eq!(s.threshold("codex", "week", Role::Lead), 90);
    }
}
