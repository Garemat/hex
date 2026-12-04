//! The instruction files (CLAUDE.md and friends) an agent loads, found the
//! way Claude Code finds them, so the GUI can show the stack for a session.
//!
//! Load order, broadest first: managed policy, the user's `~/.claude`, then
//! every folder from the filesystem root down to the session's folder
//! (`CLAUDE.md`, `.claude/CLAUDE.md`, `.claude/rules/*.md`,
//! `CLAUDE.local.md`). `@path` lines import other files, up to five deep.
//! `AGENTS.md` files come last: other agents read them, Claude only when a
//! CLAUDE.md imports one (or hex passes them in; see `adapters`).
//!
//! [`agents_md`] reads the AGENTS.md text the way Codex does, for tools
//! that don't read it themselves.

use crate::{adapters::claude_dir, repo};
use hex_protocol::{InstructionFile, InstructionScope as Scope, Instructions};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

/// Longest text sent to the GUI per file.
const TEXT_LIMIT: usize = 128 * 1024;
/// Claude Code follows imports this deep.
const MAX_IMPORT_DEPTH: u8 = 5;

fn managed_file() -> PathBuf {
    if cfg!(target_os = "macos") {
        "/Library/Application Support/ClaudeCode/CLAUDE.md".into()
    } else if cfg!(windows) {
        r"C:\Program Files\ClaudeCode\CLAUDE.md".into()
    } else {
        "/etc/claude-code/CLAUDE.md".into()
    }
}

pub fn find(cwd: &Path) -> Instructions {
    find_with(
        cwd,
        &managed_file(),
        claude_dir().as_deref(),
        dirs::home_dir().as_deref(),
    )
}

fn find_with(cwd: &Path, managed: &Path, user: Option<&Path>, home: Option<&Path>) -> Instructions {
    let cwd = dunce::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let mut top: Vec<(PathBuf, Scope)> = vec![(managed.to_path_buf(), Scope::Managed)];
    if let Some(user) = user {
        top.push((user.join("CLAUDE.md"), Scope::User));
        top.extend(
            rules(&user.join("rules"))
                .into_iter()
                .map(|p| (p, Scope::User)),
        );
    }
    let mut folders: Vec<&Path> = cwd.ancestors().collect();
    folders.reverse();
    for dir in &folders {
        top.push((dir.join("CLAUDE.md"), Scope::Project));
        top.push((dir.join(".claude/CLAUDE.md"), Scope::Project));
        top.extend(
            rules(&dir.join(".claude/rules"))
                .into_iter()
                .map(|p| (p, Scope::Rules)),
        );
        top.push((dir.join("CLAUDE.local.md"), Scope::Local));
    }

    let mut seen = HashSet::new();
    let mut files = Vec::new();
    for (path, scope) in top {
        add(&path, scope, 0, home, &mut seen, &mut files);
    }
    for dir in &folders {
        add(
            &dir.join("AGENTS.md"),
            Scope::Agents,
            0,
            home,
            &mut seen,
            &mut files,
        );
    }

    let suggested = repo::detect(&cwd)
        .map(|r| r.worktree)
        .unwrap_or_else(|| cwd.clone());
    Instructions {
        cwd,
        files,
        suggested,
        handoff: None,
        agents_md_used: false,
    }
}

/// Codex's limit on project instructions, which hex keeps to for the
/// tools it passes them to.
pub const AGENTS_MD_MAX: usize = 32 * 1024;

/// The project's AGENTS.md text for an agent in `cwd`, found the way Codex
/// finds it: every folder from the checkout's top down to `cwd`, each
/// folder's `AGENTS.override.md` if it has one, else its `AGENTS.md`,
/// broadest first, cut at [`AGENTS_MD_MAX`]. `None` without any.
pub fn agents_md(cwd: &Path) -> Option<String> {
    let cwd = dunce::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let top = repo::detect(&cwd).map_or_else(|| cwd.clone(), |r| r.worktree);
    let mut folders: Vec<&Path> = cwd
        .ancestors()
        .take_while(|d| d.starts_with(&top))
        .collect();
    folders.reverse();
    let mut text = String::new();
    for dir in folders {
        let file = ["AGENTS.override.md", "AGENTS.md"]
            .iter()
            .map(|n| dir.join(n))
            .find(|p| p.is_file());
        let Some(body) = file.and_then(|p| std::fs::read_to_string(p).ok()) else {
            continue;
        };
        if body.trim().is_empty() {
            continue;
        }
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        text.push_str(body.trim());
    }
    if text.len() > AGENTS_MD_MAX {
        let mut end = AGENTS_MD_MAX;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text.truncate(end);
    }
    (!text.is_empty()).then_some(text)
}

/// Whether Claude Code's own instruction files in `cwd` already pull in an
/// AGENTS.md (a `CLAUDE.md` with `@AGENTS.md`).
pub fn claude_imports_agents_md(cwd: &Path) -> bool {
    find(cwd).files.iter().any(|f| {
        f.scope == Scope::Import
            && f.path
                .file_name()
                .is_some_and(|n| n == "AGENTS.md" || n == "AGENTS.override.md")
    })
}

/// Markdown files under a rules folder, sorted, recursively.
fn rules(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            out.extend(rules(&path));
        } else if path.extension().is_some_and(|e| e == "md") {
            out.push(path);
        }
    }
    out.sort();
    out
}

/// Add `path` (if it's a readable file not seen yet), then its imports.
fn add(
    path: &Path,
    scope: Scope,
    depth: u8,
    home: Option<&Path>,
    seen: &mut HashSet<PathBuf>,
    files: &mut Vec<InstructionFile>,
) {
    if !path.is_file() {
        return;
    }
    let real = dunce::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    if !seen.insert(real) {
        return;
    }
    let Ok(bytes) = std::fs::read(path) else {
        return;
    };
    let full = String::from_utf8_lossy(&bytes);
    let truncated = bytes.len() > TEXT_LIMIT;
    let text = if truncated {
        String::from_utf8_lossy(&bytes[..TEXT_LIMIT]).into_owned()
    } else {
        full.clone().into_owned()
    };
    files.push(InstructionFile {
        path: path.to_path_buf(),
        scope,
        depth,
        bytes: bytes.len() as u64,
        lines: full.lines().count() as u32,
        conditional: scope == Scope::Rules && has_paths_front_matter(&full),
        text,
        truncated,
    });
    if depth >= MAX_IMPORT_DEPTH {
        return;
    }
    let base = path.parent().unwrap_or(Path::new("/"));
    for import in imports(&full) {
        let target = match (import.strip_prefix("~/"), home) {
            (Some(rest), Some(home)) => home.join(rest),
            _ => base.join(import),
        };
        add(&target, Scope::Import, depth + 1, home, seen, files);
    }
}

/// `@path` references outside code: an `@` at the start of a word, then the
/// path up to whitespace, minus trailing punctuation.
fn imports(text: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let mut fenced = false;
    for line in text.lines() {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
            continue;
        }
        if fenced {
            continue;
        }
        let mut in_code = false;
        let mut prev = ' ';
        for (i, c) in line.char_indices() {
            if c == '`' {
                in_code = !in_code;
            } else if c == '@' && !in_code && prev.is_whitespace() {
                let rest = &line[i + 1..];
                let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
                let path = rest[..end].trim_end_matches(['.', ',', ';', ':', ')', ']', '!', '?']);
                if !path.is_empty() && !path.starts_with('@') {
                    out.push(path);
                }
            }
            prev = c;
        }
    }
    out
}

fn has_paths_front_matter(text: &str) -> bool {
    let Some(rest) = text.strip_prefix("---") else {
        return false;
    };
    let Some(end) = rest.find("\n---") else {
        return false;
    };
    rest[..end]
        .lines()
        .any(|l| l.trim_start().starts_with("paths:"))
}

/// Create `dir/CLAUDE.md` if missing, and return its path either way.
/// Create `dir/<name>` (CLAUDE.md or AGENTS.md) if missing.
pub fn create(dir: &Path, name: &str) -> anyhow::Result<PathBuf> {
    anyhow::ensure!(
        matches!(name, "AGENTS.md" | "CLAUDE.md"),
        "hex only creates AGENTS.md or CLAUDE.md"
    );
    let path = dir.join(name);
    if !path.exists() {
        let name = dir
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        std::fs::write(&path, format!("# {name}\n\n"))?;
    }
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn finds_imports_outside_code() {
        let text = "See @docs/a.md and @~/x.md.\n`@not/this` email a@b.c\n```\n@nor/this\n```\n(@c.md) @d.md";
        assert_eq!(imports(text), ["docs/a.md", "~/x.md", "d.md"]);
    }

    #[test]
    fn stack_in_load_order() {
        let t = tempfile::tempdir().unwrap();
        let root = dunce::canonicalize(t.path()).unwrap();
        let (user, home, project) = (root.join("u"), root.join("h"), root.join("p"));
        let cwd = project.join("sub");
        std::fs::create_dir_all(&cwd).unwrap();
        write(&root.join("managed.md"), "policy");
        write(&user.join("CLAUDE.md"), "me @~/notes.md");
        write(&home.join("notes.md"), "notes");
        write(&user.join("rules/z.md"), "z");
        write(&project.join("CLAUDE.md"), "# p\n@AGENTS.md\n@a.md");
        write(&project.join("a.md"), "@b.md");
        write(&project.join("b.md"), "@a.md");
        write(&project.join("AGENTS.md"), "agents");
        write(
            &project.join(".claude/rules/r.md"),
            "---\npaths:\n  - src/**\n---\nrule",
        );
        write(&cwd.join("CLAUDE.local.md"), "mine");
        write(&cwd.join("AGENTS.md"), "more agents");

        let got = find_with(&cwd, &root.join("managed.md"), Some(&user), Some(&home));
        let names: Vec<(String, Scope, u8)> = got
            .files
            .iter()
            .map(|f| {
                (
                    // Joined with `/` on every platform.
                    f.path
                        .strip_prefix(&root)
                        .unwrap()
                        .iter()
                        .map(|c| c.to_string_lossy())
                        .collect::<Vec<_>>()
                        .join("/"),
                    f.scope,
                    f.depth,
                )
            })
            .collect();
        let want = [
            ("managed.md", Scope::Managed, 0),
            ("u/CLAUDE.md", Scope::User, 0),
            ("h/notes.md", Scope::Import, 1),
            ("u/rules/z.md", Scope::User, 0),
            ("p/CLAUDE.md", Scope::Project, 0),
            ("p/AGENTS.md", Scope::Import, 1),
            ("p/a.md", Scope::Import, 1),
            ("p/b.md", Scope::Import, 2),
            ("p/.claude/rules/r.md", Scope::Rules, 0),
            ("p/sub/CLAUDE.local.md", Scope::Local, 0),
            ("p/sub/AGENTS.md", Scope::Agents, 0),
        ];
        let want: Vec<(String, Scope, u8)> = want
            .iter()
            .map(|(p, s, d)| (p.to_string(), *s, *d))
            .collect();
        assert_eq!(names, want);
        assert!(
            got.files
                .iter()
                .find(|f| f.path.ends_with("r.md"))
                .unwrap()
                .conditional
        );
        assert_eq!(got.suggested, cwd);
    }

    #[test]
    fn create_keeps_an_existing_file() {
        let t = tempfile::tempdir().unwrap();
        let path = create(t.path(), "CLAUDE.md").unwrap();
        assert!(std::fs::read_to_string(&path).unwrap().starts_with("# "));
        std::fs::write(&path, "mine").unwrap();
        create(t.path(), "CLAUDE.md").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "mine");
    }

    #[test]
    fn agents_md_is_found_the_way_codex_finds_it() {
        let t = tempfile::tempdir().unwrap();
        let top = t.path();
        crate::repo::init(top).unwrap();
        let sub = top.join("app/src");
        std::fs::create_dir_all(&sub).unwrap();
        assert_eq!(agents_md(&sub), None);
        write(&top.join("AGENTS.md"), "Use pnpm.\n");
        write(&top.join("app/AGENTS.md"), "App rules.\n");
        write(&top.join("app/AGENTS.override.md"), "Override wins.\n");
        assert_eq!(
            agents_md(&sub).as_deref(),
            Some("Use pnpm.\n\nOverride wins.")
        );
        // A CLAUDE.md importing it: Claude gets it already.
        assert!(!claude_imports_agents_md(top));
        write(&top.join("CLAUDE.md"), "@AGENTS.md\n");
        assert!(claude_imports_agents_md(top));
    }
}
