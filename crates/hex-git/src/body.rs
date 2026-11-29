//! A pull request's description: the repo's template (or hex's), its
//! sections filled from what the agent wrote, and hex's facts (commits,
//! changes, plan, verification) between `<!-- hex -->` markers. An update
//! rewrites only the marked part, so edits made on the PR stay.

pub const START: &str = "<!-- hex -->";
pub const END: &str = "<!-- /hex -->";

/// hex's own template when the repo has none.
pub const DEFAULT: &str = "## Summary\n\n## Testing\n";

/// Sections of markdown: (heading text, body), with any text before the
/// first heading under "".
pub fn sections(md: &str) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = vec![(String::new(), String::new())];
    for line in md.lines() {
        if let Some(h) = heading(line) {
            out.push((h.to_owned(), String::new()));
        } else if let Some(last) = out.last_mut() {
            last.1.push_str(line);
            last.1.push('\n');
        }
    }
    if out[0].1.trim().is_empty() {
        out.remove(0);
    }
    out
}

fn heading(line: &str) -> Option<&str> {
    let t = line.trim_start();
    let hashes = t.chars().take_while(|c| *c == '#').count();
    (1..=4)
        .contains(&hashes)
        .then(|| t[hashes..].trim())
        .filter(|h| !h.is_empty() && t[hashes..].starts_with(' '))
}

/// A heading reduced to what it's about, so "Summary of changes" and
/// "Description" both fill a template's "What" section, say.
fn topic(h: &str) -> &'static str {
    let h = h.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| h.contains(w));
    if has(&[
        "summary",
        "description",
        "what",
        "changes",
        "overview",
        "why",
        "context",
    ]) {
        "summary"
    } else if has(&["test", "verif", "validat", "how to check", "qa"]) {
        "testing"
    } else if has(&["risk", "rollback", "impact", "breaking"]) {
        "risks"
    } else if has(&["note", "review", "reviewer"]) {
        "notes"
    } else if has(&["work item", "ticket", "issue", "link"]) {
        "links"
    } else if has(&["checklist", "check list"]) {
        "checklist"
    } else {
        "other"
    }
}

/// Text that's only template guidance (comments, empty) counts as empty.
fn is_blank(text: &str) -> bool {
    let mut t = text.to_owned();
    while let (Some(a), Some(b)) = (t.find("<!--"), t.find("-->")) {
        if b < a {
            break;
        }
        t.replace_range(a..b + 3, "");
    }
    t.trim().is_empty()
}

/// The facts hex adds.
#[derive(Debug, Default, Clone)]
pub struct Facts {
    /// `abc1234 subject`, oldest first.
    pub commits: Vec<String>,
    /// e.g. "4 files changed, 120 insertions(+), 8 deletions(-)".
    pub diffstat: String,
    pub plan: Option<String>,
    pub verified: Option<String>,
}

pub fn block(f: &Facts) -> String {
    let mut out = format!("{START}\n");
    if !f.commits.is_empty() {
        out.push_str("**Commits**\n");
        for c in f.commits.iter().take(30) {
            out.push_str(&format!("- {c}\n"));
        }
        if f.commits.len() > 30 {
            out.push_str(&format!("- … and {} more\n", f.commits.len() - 30));
        }
        out.push('\n');
    }
    if !f.diffstat.is_empty() {
        out.push_str(&format!("**Changes:** {}\n", f.diffstat.trim()));
    }
    if let Some(p) = &f.plan {
        out.push_str(&format!("**Plan:** {p}\n"));
    }
    if let Some(v) = &f.verified {
        out.push_str(&format!("**Verified:** {v}\n"));
    }
    out.push_str("\n_Opened by hex._\n");
    out.push_str(END);
    out
}

/// The whole description for a new PR.
pub fn compose(template: Option<&str>, prose: &str, facts: &Facts) -> String {
    let template = template.filter(|t| !t.trim().is_empty()).unwrap_or(DEFAULT);
    let mut given = sections(prose);
    // Text with no heading is the summary.
    if let Some(first) = given.first_mut()
        && first.0.is_empty()
    {
        first.0 = "Summary".into();
    }
    let mut used = vec![false; given.len()];
    let mut out = String::new();
    let tsections = sections(template);
    for (h, body) in &tsections {
        if h.is_empty() {
            out.push_str(body);
            continue;
        }
        out.push_str(&format!("## {h}\n"));
        let want = topic(h);
        let fill = given
            .iter()
            .enumerate()
            .find(|(i, (gh, gb))| {
                !used[*i]
                    && !is_blank(gb)
                    && (gh.eq_ignore_ascii_case(h) || (want != "other" && topic(gh) == want))
            })
            .map(|(i, _)| i);
        match fill {
            Some(i) => {
                used[i] = true;
                out.push_str(&format!("\n{}\n\n", given[i].1.trim()));
            }
            None => {
                let kept = body.trim_end();
                out.push_str(if kept.is_empty() { "\n" } else { "" });
                if !kept.is_empty() {
                    out.push_str(&format!("{kept}\n\n"));
                }
            }
        }
    }
    // Anything the template had no place for.
    for (i, (h, b)) in given.iter().enumerate() {
        if !used[i] && !is_blank(b) {
            out.push_str(&format!("## {h}\n\n{}\n\n", b.trim()));
        }
    }
    format!("{}\n\n{}\n", out.trim_end(), block(facts))
}

/// An existing description with hex's part replaced (or added).
pub fn refresh(existing: &str, facts: &Facts) -> String {
    let new = block(facts);
    match (existing.find(START), existing.find(END)) {
        (Some(a), Some(b)) if b > a => {
            format!("{}{new}{}", &existing[..a], &existing[b + END.len()..])
        }
        _ => format!("{}\n\n{new}\n", existing.trim_end()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn templates_are_filled_by_topic() {
        let template = "## Description\n<!-- What and why -->\n\n## How was this tested?\n\n## Checklist\n- [ ] Docs updated\n";
        let prose = "Adds hex's git workflow.\n\n## Testing\nUnit tests, and a scratch repo.\n\n## Risks\nNone known.";
        let facts = Facts {
            commits: vec!["abc1234 feat: x".into()],
            diffstat: "2 files changed".into(),
            plan: Some("revision 3".into()),
            verified: Some("by Codex, nothing to fix".into()),
        };
        let body = compose(Some(template), prose, &facts);
        assert!(body.starts_with("## Description\n\nAdds hex's git workflow.\n\n## How was this tested?\n\nUnit tests"), "{body}");
        assert!(body.contains("## Checklist\n- [ ] Docs updated"), "{body}");
        assert!(body.contains("## Risks\n\nNone known."), "{body}");
        assert!(body.contains("- abc1234 feat: x"));
        assert!(body.trim_end().ends_with(END));
    }

    #[test]
    fn updates_keep_edits_outside_hex_s_part() {
        let facts = Facts {
            commits: vec!["a feat: one".into()],
            ..Default::default()
        };
        let body = compose(None, "Did it.", &facts);
        let edited = format!("Reviewer: please look at x.\n\n{body}");
        let facts2 = Facts {
            commits: vec!["a feat: one".into(), "b fix: two".into()],
            ..Default::default()
        };
        let updated = refresh(&edited, &facts2);
        assert!(updated.starts_with("Reviewer: please look at x."));
        assert!(updated.contains("- b fix: two"));
        assert_eq!(updated.matches(START).count(), 1);
        assert!(refresh("Hand-written.", &facts2).contains(START));
    }
}
