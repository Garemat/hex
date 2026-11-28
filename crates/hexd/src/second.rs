//! The second pass: another provider's model looks at a team's plan, to
//! catch the gotchas one model misses. It costs a lot of tokens, so when it
//! runs is a setting (`[planning.second_pass]` in settings.toml):
//!
//! - `when`: `always`, `ask` (an approval card each time; the default) or
//!   `never` (the tool isn't offered).
//! - `mode`: `review` critiques the plan (cheaper; the default), or
//!   `independent` plans from the same brief without seeing it (wider,
//!   about double the tokens).
//!
//! Who runs it, on which model and with what instructions is the
//! `second-opinion` agent (see `teams.rs`): by default the other provider
//! from the planner's, read-only in the session's folder on the user's own
//! login, through the spell of that name (so a customised `cmd` is
//! honoured).
//!
//! One run per plan revision: asking again returns the same review.

use crate::{approvals::setting_at, spells::Spells};
use serde_json::Value;
use std::{path::Path, process::Stdio, time::Duration};
use tokio::process::Command;

/// A second pass may take a while, but not forever.
const TIMEOUT: Duration = Duration::from_secs(15 * 60);
/// Longest review handed back to the lead (the file keeps all of it).
const MAX_REPLY: usize = 12_000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Policy {
    pub when: When,
    pub independent: bool,
    pub runner: String,
    pub model: Option<String>,
    /// The agent's instructions for a review.
    pub instructions: String,
    /// Why it can't run (no tool installed to run it on).
    pub missing: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum When {
    Always,
    Ask,
    Never,
}

impl When {
    /// `when` under `[<section…>]` in settings.toml (ask by default).
    pub fn load(section: &[&str]) -> Self {
        let mut path = section.to_vec();
        path.push("when");
        match setting_at(&path).as_deref() {
            Some("always") => When::Always,
            Some("never") => When::Never,
            _ => When::Ask,
        }
    }
}

/// Agent tools hex can run checkers on, in order of preference.
const RUNNERS: &[&str] = &["codex", "claude"];

/// The CLI an agent hex runs on its own uses, next to a session on `lead`
/// (a program name): `other` is an installed provider other than the
/// lead's. `None` when there isn't one installed (e.g. only Claude Code).
pub fn runner_for(
    agent: &crate::teams::AgentDef,
    lead: Option<&str>,
    installed: impl Fn(&str) -> bool,
) -> Option<String> {
    match agent.runs_on.as_deref().map(str::trim) {
        Some(r @ ("claude" | "codex")) => installed(r).then(|| r.to_owned()),
        _ => RUNNERS
            .iter()
            .find(|r| Some(**r) != lead && installed(r))
            .map(|r| (*r).to_owned()),
    }
}

/// Why a checker can't run, for the agent that asked.
pub fn unavailable(agent: &crate::teams::AgentDef) -> String {
    match agent.runs_on.as_deref().map(str::trim) {
        Some(r @ ("claude" | "codex")) => {
            format!("it's set to run on {r}, which isn't installed where hex can find it")
        }
        _ => {
            "it runs on another provider than this session's, and no other agent tool is installed"
                .to_owned()
        }
    }
}

impl Policy {
    /// The second pass on a plan by a session running `lead` (a program).
    pub fn load(teams: &crate::teams::Teams, spells: &Spells, lead: Option<&str>) -> Self {
        Self::for_agent(
            teams,
            spells,
            lead,
            "second-opinion",
            When::load(&["planning", "second_pass"]),
        )
    }

    /// A checker agent's run beside a session on `lead`. With no tool to run
    /// it on, `when` is `Never` and `missing` says why.
    pub fn for_agent(
        teams: &crate::teams::Teams,
        spells: &Spells,
        lead: Option<&str>,
        name: &str,
        when: When,
    ) -> Self {
        let agent = teams.agent(name).cloned().unwrap_or_default();
        let runner = runner_for(&agent, lead, |r| spells.installed(r));
        Self {
            when: if runner.is_some() { when } else { When::Never },
            independent: name == "second-opinion"
                && setting_at(&["planning", "second_pass", "mode"]).as_deref()
                    == Some("independent"),
            model: runner
                .as_deref()
                .and_then(|r| crate::teams::Teams::model(r, &agent)),
            missing: runner.is_none().then(|| unavailable(&agent)),
            runner: runner.unwrap_or_default(),
            instructions: agent.prompt,
        }
    }

    /// "Codex (gpt-5.5)", for cards and replies.
    pub fn who(&self) -> String {
        let name = match self.runner.as_str() {
            "codex" => "Codex",
            "claude" => "Claude Code",
            other => other,
        };
        match &self.model {
            Some(m) => format!("{name} ({m})"),
            None => name.to_owned(),
        }
    }

    /// Where the result goes in the project folder.
    pub fn file_name(&self) -> String {
        if self.independent {
            format!("PLAN-{}.md", self.runner)
        } else {
            "REVIEW.md".into()
        }
    }
}

/// What the second model is asked.
pub fn prompt(policy: &Policy, plan: &str, brief: &str, files: &[String]) -> String {
    let files = if files.is_empty() {
        String::new()
    } else {
        format!("\nFiles worth reading: {}.", files.join(", "))
    };
    let economy = "Read only what you need to check a point; don't survey the whole project.";
    if policy.independent {
        format!(
            "You're planning a piece of software work independently; another model is planning it too, and the \
             two plans will be compared. Don't look at PLAN.md or any other plan.\n\n\
             The brief:\n{brief}{files}\n\n{economy}\n\n\
             Write the plan: goal, decisions and why, steps, risks, open questions. Under 900 words."
        )
    } else {
        format!(
            "You're the second-pass reviewer of a plan written by another model. Critique it; don't rewrite it.\n\n\
             The brief:\n{brief}{files}\n\n\
             The plan (also in PLAN.md):\n\n{plan}\n\n\
             {economy}\n\n{}",
            policy.instructions.trim()
        )
    }
}

/// The second pass as an interactive session, like the planner's, so it can
/// be watched. It hands its review back with hex's `save_review` tool, and
/// hex ends it then.
pub struct Reviewer {
    pub spell: crate::spells::Spell,
    /// Flags for hex's MCP server and a read-only workspace.
    pub extra: Vec<String>,
    pub prompt: String,
}

/// What the reviewer's MCP server needs to reach hexd as this session.
pub struct Ctx<'a> {
    pub session: hex_protocol::SessionId,
    pub socket: &'a str,
    pub hexd: &'a Path,
}

const HAND_BACK: &str = "Don't change any files. When you're done, call hex's save_review tool with the \
     whole review: that's how it reaches the agent whose work you're checking, and hex closes this \
     session then.";

/// `None` when the runner isn't Claude Code or Codex (it runs in the
/// background instead).
pub fn reviewer(
    spells: &Spells,
    policy: &Policy,
    prompt: &str,
    description: String,
    ctx: &Ctx,
) -> Option<Reviewer> {
    let mut spell = spells.get(&policy.runner)?.clone();
    let toml_str = |s: &str| toml::Value::String(s.to_owned()).to_string();
    let program = spell.program().map(str::to_owned);
    let extra = match program.as_deref() {
        Some("codex") => vec![
            "-s".to_owned(),
            "read-only".to_owned(),
            "-a".to_owned(),
            "never".to_owned(),
            "-c".to_owned(),
            format!(
                "mcp_servers.hex.command={}",
                toml_str(&ctx.hexd.to_string_lossy())
            ),
            "-c".to_owned(),
            r#"mcp_servers.hex.args=["mcp", "--review"]"#.to_owned(),
            "-c".to_owned(),
            r#"mcp_servers.hex.tools.save_review.approval_mode="approve""#.to_owned(),
            "-c".to_owned(),
            format!(
                "mcp_servers.hex.env={{ HEX_SOCKET = {}, HEX_SESSION_ID = {} }}",
                toml_str(ctx.socket),
                toml_str(&ctx.session.to_string())
            ),
        ],
        Some("claude") => vec![
            "--mcp-config".to_owned(),
            serde_json::json!({"mcpServers": {"hex": {
                "type": "stdio",
                "command": ctx.hexd,
                "args": ["mcp", "--review"],
                "env": {"HEX_SOCKET": ctx.socket, "HEX_SESSION_ID": ctx.session.to_string()},
            }}})
            .to_string(),
            "--allowedTools".to_owned(),
            "mcp__hex,Read,Grep,Glob".to_owned(),
            "--disallowedTools".to_owned(),
            "Edit,Write,NotebookEdit".to_owned(),
            // Last, and taking one value, so the prompt after it isn't
            // swallowed by the list-taking flags.
            "--append-system-prompt".to_owned(),
            HAND_BACK.to_owned(),
        ],
        _ => return None,
    };
    spell.def.description = Some(description);
    spell.def.resume = Some(crate::spells::Resume::None);
    Some(Reviewer {
        spell,
        extra,
        prompt: format!("{prompt}\n\n{HAND_BACK}"),
    })
}

/// Where a reviewer session's `save_review` puts its answer.
pub fn review_file(session: hex_protocol::SessionId) -> std::path::PathBuf {
    std::env::temp_dir().join(format!("hex-review-{session}.md"))
}

/// The result of a run: the text, and a line about what it used.
#[derive(Debug, PartialEq)]
pub struct Outcome {
    pub text: String,
    pub usage: Option<String>,
}

/// Run the second pass in `folder`.
pub async fn run(
    spells: &Spells,
    policy: &Policy,
    folder: &Path,
    prompt: &str,
) -> Result<Outcome, String> {
    let program = spells
        .get(&policy.runner)
        .and_then(|s| s.def.cmd.clone())
        .unwrap_or_else(|| policy.runner.clone());
    let mut cmd = Command::new(&program);
    let out_file = tempfile_path(folder);
    match policy.runner.as_str() {
        "codex" => {
            cmd.args([
                "exec",
                "-s",
                "read-only",
                "--ephemeral",
                "--skip-git-repo-check",
                "--json",
            ])
            .arg("-C")
            .arg(folder)
            .arg("-o")
            .arg(&out_file);
            if let Some(m) = &policy.model {
                cmd.args(["-m", m]);
            }
        }
        "claude" => {
            cmd.args(["-p", "--output-format", "json", "--no-session-persistence"])
                .args(["--tools", "Read,Grep,Glob"]);
            if let Some(m) = &policy.model {
                cmd.args(["--model", m]);
            }
        }
        other => {
            return Err(format!(
                "unknown second-pass runner '{other}' (use codex or claude)"
            ));
        }
    }
    cmd.arg(prompt)
        .current_dir(folder)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let output = tokio::time::timeout(TIMEOUT, cmd.output())
        .await
        .map_err(|_| format!("{} didn't finish within 15 minutes", policy.who()))?
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => format!(
                "{} isn't installed where hexd can find it ({program})",
                policy.who()
            ),
            _ => format!("couldn't start {}: {e}", policy.who()),
        })?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let outcome = match policy.runner.as_str() {
        "codex" => {
            let text = std::fs::read_to_string(&out_file).unwrap_or_default();
            let _ = std::fs::remove_file(&out_file);
            Outcome {
                text,
                usage: codex_usage(&stdout),
            }
        }
        _ => {
            let v: Value = serde_json::from_str(stdout.trim()).unwrap_or(Value::Null);
            if v["is_error"] == true {
                return Err(format!(
                    "Claude Code: {}",
                    v["result"].as_str().unwrap_or("failed")
                ));
            }
            Outcome {
                text: v["result"].as_str().unwrap_or_default().to_owned(),
                usage: claude_usage(&v),
            }
        }
    };
    if outcome.text.trim().is_empty() {
        let err = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "{} gave no answer: {}",
            policy.who(),
            err.trim().lines().last().unwrap_or("no output")
        ));
    }
    Ok(outcome)
}

/// A fresh file for Codex's last message.
fn tempfile_path(_folder: &Path) -> std::path::PathBuf {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    std::env::temp_dir().join(format!("hex-second-{}-{n}.md", std::process::id()))
}

/// "148k input (118k cached), 2k output" from Codex's `--json` events.
fn codex_usage(events: &str) -> Option<String> {
    let usage = events
        .lines()
        .rev()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .find(|v| v["type"] == "turn.completed")?["usage"]
        .clone();
    Some(tokens(
        usage["input_tokens"].as_u64()?,
        usage["cached_input_tokens"].as_u64().unwrap_or(0),
        usage["output_tokens"].as_u64().unwrap_or(0),
    ))
}

fn claude_usage(v: &Value) -> Option<String> {
    let u = &v["usage"];
    let fresh =
        u["input_tokens"].as_u64()? + u["cache_creation_input_tokens"].as_u64().unwrap_or(0);
    let cached = u["cache_read_input_tokens"].as_u64().unwrap_or(0);
    Some(tokens(
        fresh + cached,
        cached,
        u["output_tokens"].as_u64().unwrap_or(0),
    ))
}

fn tokens(input: u64, cached: u64, output: u64) -> String {
    let k = |n: u64| {
        if n >= 1000 {
            format!("{}k", n / 1000)
        } else {
            n.to_string()
        }
    };
    format!(
        "{} input ({} cached), {} output",
        k(input),
        k(cached),
        k(output)
    )
}

/// The review cut to what the lead needs to read.
pub fn for_lead(text: &str) -> String {
    if text.chars().count() <= MAX_REPLY {
        return text.trim().to_owned();
    }
    let cut: String = text.chars().take(MAX_REPLY).collect();
    format!(
        "{}\n\n[… cut here; the whole review is in the file …]",
        cut.trim_end()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The reviewer sessions' extra arguments, pinned before the move into
    /// adapters.
    #[test]
    fn reviewer_args_are_pinned() {
        let spells = crate::spells::load().unwrap();
        let session = hex_protocol::SessionId::new();
        let ctx = Ctx {
            session,
            socket: "/run/hex.sock",
            hexd: Path::new("/bin/hexd"),
        };
        let policy = |runner: &str| Policy {
            when: When::Always,
            independent: false,
            runner: runner.into(),
            model: None,
            instructions: String::new(),
            missing: None,
        };
        let codex = reviewer(&spells, &policy("codex"), "P", "d".into(), &ctx).unwrap();
        assert_eq!(
            codex.extra,
            [
                "-s".to_owned(),
                "read-only".into(),
                "-a".into(),
                "never".into(),
                "-c".into(),
                "mcp_servers.hex.command=\"/bin/hexd\"".into(),
                "-c".into(),
                r#"mcp_servers.hex.args=["mcp", "--review"]"#.into(),
                "-c".into(),
                r#"mcp_servers.hex.tools.save_review.approval_mode="approve""#.into(),
                "-c".into(),
                format!(
                    "mcp_servers.hex.env={{ HEX_SOCKET = \"/run/hex.sock\", HEX_SESSION_ID = \"{session}\" }}"
                ),
            ]
        );
        assert!(codex.prompt.starts_with("P\n\n") && codex.prompt.contains("save_review"));
        let claude = reviewer(&spells, &policy("claude"), "P", "d".into(), &ctx).unwrap();
        let mcp: Value = serde_json::from_str(&claude.extra[1]).unwrap();
        assert_eq!(mcp["mcpServers"]["hex"]["args"][1], "--review");
        assert_eq!(
            claude.extra[2..6],
            [
                "--allowedTools",
                "mcp__hex,Read,Grep,Glob",
                "--disallowedTools",
                "Edit,Write,NotebookEdit"
            ]
        );
        assert_eq!(claude.extra[6], "--append-system-prompt");
        assert!(reviewer(&spells, &policy("shell"), "P", "d".into(), &ctx).is_none());
    }

    #[test]
    fn checkers_run_on_an_installed_other_provider_or_not_at_all() {
        let other = crate::teams::AgentDef {
            runs_on: Some("other".into()),
            ..Default::default()
        };
        let both = |_: &str| true;
        let only_claude = |r: &str| r == "claude";
        assert_eq!(
            runner_for(&other, Some("claude"), both).as_deref(),
            Some("codex")
        );
        assert_eq!(
            runner_for(&other, Some("codex"), both).as_deref(),
            Some("claude")
        );
        assert_eq!(runner_for(&other, Some("claude"), only_claude), None);
        let pinned = crate::teams::AgentDef {
            runs_on: Some("codex".into()),
            ..Default::default()
        };
        assert_eq!(runner_for(&pinned, Some("claude"), only_claude), None);
        assert!(unavailable(&pinned).contains("codex"));
    }

    #[test]
    fn prompts_fit_the_mode() {
        let mut p = Policy {
            when: When::Ask,
            independent: false,
            runner: "codex".into(),
            model: Some("gpt-5.5".into()),
            instructions: "Find what it gets wrong.".into(),
            missing: None,
        };
        let review = prompt(
            &p,
            "# Plan\nUse GitHub.",
            "Pick an SCM provider.",
            &["README.md".into()],
        );
        assert!(
            review.contains("Use GitHub.")
                && review.contains("Critique it")
                && review.contains("README.md")
        );
        assert_eq!(p.file_name(), "REVIEW.md");
        assert_eq!(p.who(), "Codex (gpt-5.5)");
        p.independent = true;
        let own = prompt(&p, "# Plan\nUse GitHub.", "Pick an SCM provider.", &[]);
        assert!(!own.contains("Use GitHub.") && own.contains("independently"));
        assert_eq!(p.file_name(), "PLAN-codex.md");
    }

    #[test]
    fn usage_lines() {
        let events = r#"{"type":"thread.started"}
{"type":"turn.completed","usage":{"input_tokens":147887,"cached_input_tokens":118144,"output_tokens":2104}}"#;
        assert_eq!(
            codex_usage(events).as_deref(),
            Some("147k input (118k cached), 2k output")
        );
        let v = serde_json::json!({"usage": {"input_tokens": 4, "cache_creation_input_tokens": 3463, "cache_read_input_tokens": 3392, "output_tokens": 63}});
        assert_eq!(
            claude_usage(&v).as_deref(),
            Some("6k input (3k cached), 63 output")
        );
        assert!(for_lead(&"x".repeat(20_000)).ends_with("in the file …]"));
    }
}

#[cfg(test)]
mod live {
    use super::*;

    /// Runs the real Codex CLI on a tiny plan (uses a little of your Codex
    /// plan): `cargo test -p hexd live_codex_review -- --ignored --nocapture`
    #[tokio::test]
    #[ignore]
    async fn live_codex_review() {
        let dir = tempfile::tempdir().unwrap();
        crate::repo::init(dir.path()).unwrap();
        std::fs::write(
            dir.path().join("README.md"),
            "A CLI that syncs two folders.\n",
        )
        .unwrap();
        let policy = Policy {
            when: When::Always,
            independent: false,
            runner: "codex".into(),
            model: None,
            instructions: crate::teams::Teams::load()
                .agent("second-opinion")
                .unwrap()
                .prompt
                .clone(),
            missing: None,
        };
        let plan = "# Plan\n\nSync with `cp -r a/* b/` every minute from cron.";
        let prompt = prompt(
            &policy,
            plan,
            "Keep two folders in sync on one machine. Keep it under 150 words.",
            &["README.md".into()],
        );
        let spells = crate::spells::load().unwrap();
        let out = run(&spells, &policy, dir.path(), &prompt).await.unwrap();
        println!("usage: {:?}\n{}", out.usage, out.text);
        assert!(!out.text.trim().is_empty());
        assert!(out.usage.is_some());
    }
}
