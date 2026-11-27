//! The second pass: another provider's model looks at a team's plan, to
//! catch the gotchas one model misses. It costs a lot of tokens, so it's a
//! setting (`[planning.second_pass]` in settings.toml):
//!
//! - `when`: `always`, `ask` (an approval card each time; the default) or
//!   `never` (the tool isn't offered).
//! - `mode`: `review` critiques the plan (cheaper; the default), or
//!   `independent` plans from the same brief without seeing it (wider,
//!   about double the tokens).
//! - `runner`: `codex` (`codex exec`, the default) or `claude`
//!   (`claude -p`). Both run read-only in the session's folder on the
//!   user's own login, through the spell of that name (so a customised
//!   `cmd` is honoured).
//! - `model`: for the runner; empty for its default.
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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum When {
    Always,
    Ask,
    Never,
}

impl Policy {
    pub fn load() -> Self {
        let get = |key: &str| setting_at(&["planning", "second_pass", key]);
        Self {
            when: match get("when").as_deref() {
                Some("always") => When::Always,
                Some("never") => When::Never,
                _ => When::Ask,
            },
            independent: get("mode").as_deref() == Some("independent"),
            runner: get("runner")
                .filter(|r| !r.trim().is_empty())
                .unwrap_or_else(|| "codex".into()),
            model: get("model").filter(|m| !m.trim().is_empty()),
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
             Find what it gets wrong or misses: wrong assumptions, failure modes, security problems, wasted effort, \
             ordering problems, and anything simpler that would do the job. Check claims against the code where \
             you can. {economy}\n\n\
             Output: findings, most important first. Each: a one-line title, why it matters, a concrete fix. \
             Under 700 words. End with 'Agree': decisions you'd keep, one line each."
        )
    }
}

/// A spell that runs the second pass in a terminal, so it can be watched,
/// writing its answer to `out`. `None` where that isn't possible (Windows,
/// for the Claude runner), to run it in the background instead.
pub fn reviewer_spell(
    spells: &Spells,
    policy: &Policy,
    prompt: &str,
    out: &Path,
) -> Option<crate::spells::Spell> {
    let program = spells
        .get(&policy.runner)
        .and_then(|s| s.def.cmd.clone())
        .unwrap_or_else(|| policy.runner.clone());
    let out = out.to_string_lossy().into_owned();
    let (cmd, args) = match policy.runner.as_str() {
        "codex" => {
            let mut args: Vec<String> = [
                "exec",
                "-s",
                "read-only",
                "--ephemeral",
                "--skip-git-repo-check",
                "-o",
            ]
            .map(str::to_owned)
            .into();
            args.push(out);
            if let Some(m) = &policy.model {
                args.extend(["-m".to_owned(), m.clone()]);
            }
            args.push(prompt.to_owned());
            (program, args)
        }
        // `claude -p` prints only its answer: tee shows it and keeps it.
        "claude" if cfg!(unix) => {
            let model = policy
                .model
                .as_ref()
                .map(|m| format!(" --model '{}'", m.replace('\'', "")))
                .unwrap_or_default();
            let script = format!(
                "\"$0\" -p --no-session-persistence --tools Read,Grep,Glob{model} -- \"$1\" | tee \"$2\""
            );
            (
                "sh".to_owned(),
                vec!["-c".to_owned(), script, program, prompt.to_owned(), out],
            )
        }
        _ => return None,
    };
    Some(crate::spells::Spell {
        name: "reviewer".into(),
        def: crate::spells::SpellDef {
            cmd: Some(cmd),
            args,
            env: Default::default(),
            description: Some(format!("Second opinion from {}", policy.who())),
            adapter: Some(crate::spells::Adapter::Activity),
            idle_after_ms: None,
            attention: Some(Vec::new()),
            resume: Some(crate::spells::Resume::None),
            model_args: None,
            effort_args: None,
            prompt_args: None,
        },
    })
}

/// "tokens used\n12,345" at the end of `codex exec`'s output.
pub fn codex_tokens(lines: &[String]) -> Option<String> {
    let at = lines.iter().rposition(|l| l.trim() == "tokens used")?;
    let n = lines.get(at + 1)?.trim().replace(',', "");
    let n: u64 = n.parse().ok()?;
    Some(if n >= 1000 {
        format!("{}k tokens", n / 1000)
    } else {
        format!("{n} tokens")
    })
}

/// A fresh file for the reviewer's answer.
pub fn answer_file() -> std::path::PathBuf {
    tempfile_path(Path::new(""))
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

    #[test]
    fn prompts_fit_the_mode() {
        let mut p = Policy {
            when: When::Ask,
            independent: false,
            runner: "codex".into(),
            model: Some("gpt-5.5".into()),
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
    fn codex_exec_token_line() {
        let lines: Vec<String> = ["working", "tokens used", "9,689", ""]
            .map(str::to_owned)
            .into();
        assert_eq!(codex_tokens(&lines).as_deref(), Some("9k tokens"));
        assert_eq!(codex_tokens(&["nothing".to_owned()]), None);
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
