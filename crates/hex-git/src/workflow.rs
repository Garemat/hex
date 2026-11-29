//! The conventions text hex gives every agent it starts in a repo with
//! hex's git workflow on, instead of repeating it in each CLAUDE.md and
//! AGENTS.md. It says what hex already does, so agents don't push again
//! or wonder why nothing is left to push.

use crate::settings::Settings;

pub const DEFAULT: &str = "\
Git in this repo (hex runs the workflow):
- Commit on a branch, never on main/master (named like feat/<name>, fix/<name>).
- Commit messages: Conventional Commits, `<type>: <description>`, subject at most 72 characters; types feat, fix, docs, chore, refactor, perf, test, ci, build, style.
- hex pushes after each commit and prints `hex: pushed <branch>`. Don't push yourself, and don't check that it pushed.
- hex runs checks when you commit and push. When it prints `hex: … checks failed`, fix what it shows and commit again. Never skip them (no --no-verify).
- hex adds the Co-Authored-By line itself.
- To open or update a pull request, run `hex-git pr` with the description on stdin, under the headings `## Summary` and `## Testing` (and any the repo's PR template has). hex fills in commits, changes and checks, and prints one line with the PR's link.";

/// The text for agents: settings' own, or hex's.
pub fn text(settings: &Settings) -> String {
    settings
        .workflow
        .clone()
        .filter(|t| !t.trim().is_empty())
        .unwrap_or_else(|| DEFAULT.to_owned())
}
