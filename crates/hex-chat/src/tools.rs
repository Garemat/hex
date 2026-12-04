//! The tools hex-chat offers the hosted agent, run on this machine: what
//! each needs approval for, and running them. Reads inside the project go
//! ahead; changes, commands and anything outside the project ask first.

use hex_protocol::assistant::ToolSpec;
use serde_json::{Value, json};
use std::path::{Component, Path, PathBuf};
use std::time::Duration;

/// Most of a tool's output that goes back to the agent.
pub const MAX_OUTPUT: usize = 30_000;
/// How long a command may run.
pub const COMMAND_TIMEOUT: Duration = Duration::from_secs(600);
const MAX_LIST: usize = 500;
const MAX_MATCHES: usize = 200;
const READ_LINES: usize = 2000;

pub fn specs() -> Vec<ToolSpec> {
    vec![
        ToolSpec {
            name: "read_file",
            description: "Read a text file on the developer's machine. Paths are relative to the project folder. For big files, pass `offset` (first line, from 1) and `limit` (lines).",
            schema: json!({"type": "object", "properties": {
                "path": {"type": "string"},
                "offset": {"type": "integer", "minimum": 1},
                "limit": {"type": "integer", "minimum": 1},
            }, "required": ["path"]}),
        },
        ToolSpec {
            name: "list_files",
            description: "List files in the project matching a glob such as `src/**/*.rs` (default: all). Ignores what .gitignore ignores.",
            schema: json!({"type": "object", "properties": {
                "pattern": {"type": "string"},
            }}),
        },
        ToolSpec {
            name: "search",
            description: "Search file contents in the project with a regular expression. Returns `path:line: text` matches. Narrow it with `glob` (e.g. `*.ts`).",
            schema: json!({"type": "object", "properties": {
                "pattern": {"type": "string"},
                "glob": {"type": "string"},
            }, "required": ["pattern"]}),
        },
        ToolSpec {
            name: "write_file",
            description: "Create a file, or replace a file's whole content. The developer approves it first.",
            schema: json!({"type": "object", "properties": {
                "path": {"type": "string"},
                "content": {"type": "string"},
            }, "required": ["path", "content"]}),
        },
        ToolSpec {
            name: "edit_file",
            description: "Replace `old_text` with `new_text` in a file. `old_text` must appear exactly once; include enough surrounding lines to make it unique. The developer approves it first.",
            schema: json!({"type": "object", "properties": {
                "path": {"type": "string"},
                "old_text": {"type": "string"},
                "new_text": {"type": "string"},
            }, "required": ["path", "old_text", "new_text"]}),
        },
        ToolSpec {
            name: "run_command",
            description: "Run a shell command in the project folder (sh on Linux and macOS, cmd on Windows) and return its output and exit code. The developer approves it first. Times out after 10 minutes.",
            schema: json!({"type": "object", "properties": {
                "command": {"type": "string"},
            }, "required": ["command"]}),
        },
    ]
}

/// The kinds of action approvals are remembered for ("always for this
/// session").
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    /// Reading a file outside the project, or a file that may hold secrets.
    SensitiveRead,
    Change,
    Command,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::SensitiveRead => "reading files outside the project or that may hold secrets",
            Kind::Change => "file changes",
            Kind::Command => "commands",
        }
    }
}

/// A tool call, checked: what it would do, and whether it needs the
/// developer's approval.
#[derive(Debug)]
pub struct Plan {
    pub call: Call,
    /// `Some` when it asks first.
    pub ask: Option<Kind>,
    /// What to show the developer: the command, the change, the file.
    pub summary: String,
}

#[derive(Debug)]
pub enum Call {
    Read {
        path: PathBuf,
        offset: usize,
        limit: usize,
    },
    List {
        pattern: String,
    },
    Search {
        pattern: regex::Regex,
        glob: Option<String>,
    },
    Write {
        path: PathBuf,
        content: String,
    },
    Edit {
        path: PathBuf,
        old: String,
        new: String,
    },
    Run {
        command: String,
    },
}

/// The project: the folder tools work in and are confined to.
pub struct Project {
    pub root: PathBuf,
}

impl Project {
    /// The git root of `dir`, or `dir` itself.
    pub fn at(dir: &Path) -> Self {
        let dir = dunce(dir);
        let root = dir
            .ancestors()
            .find(|d| d.join(".git").exists())
            .map(Path::to_path_buf)
            .unwrap_or(dir);
        Self { root }
    }

    /// `path` made absolute (relative to the project) and normalised, and
    /// whether it's inside the project. Symlinks are followed where the
    /// path exists, so a link can't lead outside unnoticed.
    pub fn resolve(&self, path: &str) -> (PathBuf, bool) {
        let p = Path::new(path.trim());
        let joined = if p.is_absolute() {
            p.to_path_buf()
        } else {
            self.root.join(p)
        };
        let full = real(&normalise(&joined));
        let inside = full.starts_with(&self.root);
        (full, inside)
    }

    /// Check a call the agent asked for.
    pub fn plan(&self, name: &str, input: &Value) -> Result<Plan, String> {
        let s = |k: &str| input[k].as_str().map(str::to_owned);
        let need = |k: &str| s(k).ok_or_else(|| format!("`{k}` is missing"));
        match name {
            "read_file" => {
                let (path, inside) = self.resolve(&need("path")?);
                let offset = input["offset"].as_u64().unwrap_or(1).max(1) as usize;
                let limit = input["limit"]
                    .as_u64()
                    .map_or(READ_LINES, |l| l as usize)
                    .max(1);
                let ask = (!inside || sensitive(&path)).then_some(Kind::SensitiveRead);
                Ok(Plan {
                    summary: format!("Read {}", self.show(&path)),
                    call: Call::Read {
                        path,
                        offset,
                        limit,
                    },
                    ask,
                })
            }
            "list_files" => {
                let pattern = s("pattern")
                    .filter(|p| !p.trim().is_empty())
                    .unwrap_or_else(|| "**".into());
                Ok(Plan {
                    summary: format!("List files matching {pattern}"),
                    call: Call::List { pattern },
                    ask: None,
                })
            }
            "search" => {
                let text = need("pattern")?;
                let pattern =
                    regex::Regex::new(&text).map_err(|e| format!("bad regular expression: {e}"))?;
                Ok(Plan {
                    summary: format!("Search for /{text}/"),
                    call: Call::Search {
                        pattern,
                        glob: s("glob").filter(|g| !g.trim().is_empty()),
                    },
                    ask: None,
                })
            }
            "write_file" => {
                let (path, _) = self.resolve(&need("path")?);
                let content = need("content")?;
                let summary = match std::fs::read_to_string(&path) {
                    Ok(old) => format!(
                        "Replace {} ({} lines → {} lines)\n{}",
                        self.show(&path),
                        old.lines().count(),
                        content.lines().count(),
                        preview(&content)
                    ),
                    Err(_) => format!(
                        "Create {} ({} lines)\n{}",
                        self.show(&path),
                        content.lines().count(),
                        preview(&content)
                    ),
                };
                Ok(Plan {
                    call: Call::Write { path, content },
                    ask: Some(Kind::Change),
                    summary,
                })
            }
            "edit_file" => {
                let (path, _) = self.resolve(&need("path")?);
                let old = need("old_text")?;
                let new = need("new_text")?;
                let summary = format!("Edit {}\n{}", self.show(&path), diff(&old, &new));
                Ok(Plan {
                    call: Call::Edit { path, old, new },
                    ask: Some(Kind::Change),
                    summary,
                })
            }
            "run_command" => {
                let command = need("command")?;
                Ok(Plan {
                    summary: format!("Run in {}:\n  {command}", self.root.display()),
                    call: Call::Run { command },
                    ask: Some(Kind::Command),
                })
            }
            other => Err(format!("hex-chat has no tool called {other}")),
        }
    }

    /// A path as the developer reads it: relative inside the project,
    /// with `/` between parts on every platform.
    pub fn show(&self, path: &Path) -> String {
        path.strip_prefix(&self.root)
            .map(|p| {
                p.components()
                    .map(|c| c.as_os_str().to_string_lossy())
                    .collect::<Vec<_>>()
                    .join("/")
            })
            .unwrap_or_else(|_| path.display().to_string())
    }

    /// Run an approved call (commands are run by the caller, which shows
    /// their output as it comes).
    pub fn run(&self, call: &Call) -> Result<String, String> {
        match call {
            Call::Read {
                path,
                offset,
                limit,
            } => read(path, *offset, *limit),
            Call::List { pattern } => self.list(pattern),
            Call::Search { pattern, glob } => self.search(pattern, glob.as_deref()),
            Call::Write { path, content } => {
                if let Some(dir) = path.parent() {
                    std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
                }
                std::fs::write(path, content).map_err(|e| e.to_string())?;
                Ok(format!(
                    "Wrote {} ({} lines)",
                    self.show(path),
                    content.lines().count()
                ))
            }
            Call::Edit { path, old, new } => {
                let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
                match text.matches(old.as_str()).count() {
                    0 => Err(
                        "`old_text` isn't in the file; read it again and copy the text exactly"
                            .into(),
                    ),
                    1 => {
                        std::fs::write(path, text.replacen(old.as_str(), new, 1))
                            .map_err(|e| e.to_string())?;
                        Ok(format!("Edited {}", self.show(path)))
                    }
                    n => Err(format!(
                        "`old_text` appears {n} times; include more surrounding text so it appears once"
                    )),
                }
            }
            Call::Run { .. } => Err("commands are run by the caller".into()),
        }
    }

    fn walker(&self) -> ignore::WalkBuilder {
        let mut w = ignore::WalkBuilder::new(&self.root);
        w.hidden(false).filter_entry(|e| e.file_name() != ".git");
        w
    }

    fn list(&self, pattern: &str) -> Result<String, String> {
        let glob = glob_matcher(&self.root, pattern)?;
        let mut out = Vec::new();
        let mut more = 0;
        for entry in self.walker().build().flatten() {
            if !entry.file_type().is_some_and(|t| t.is_file()) {
                continue;
            }
            let rel = self.show(entry.path());
            if !glob.matched(&rel, false).is_whitelist() {
                continue;
            }
            if out.len() < MAX_LIST {
                out.push(rel);
            } else {
                more += 1;
            }
        }
        out.sort();
        if more > 0 {
            out.push(format!("… and {more} more (narrow the pattern)"));
        }
        Ok(if out.is_empty() {
            "No files match.".into()
        } else {
            out.join("\n")
        })
    }

    fn search(&self, pattern: &regex::Regex, glob: Option<&str>) -> Result<String, String> {
        let glob = glob.map(|g| glob_matcher(&self.root, g)).transpose()?;
        let mut out = Vec::new();
        'files: for entry in self.walker().build().flatten() {
            if !entry.file_type().is_some_and(|t| t.is_file()) || sensitive(entry.path()) {
                continue;
            }
            let rel = self.show(entry.path());
            if let Some(g) = &glob {
                let name = entry.file_name().to_string_lossy();
                if !g.matched(&rel, false).is_whitelist()
                    && !g.matched(name.as_ref(), false).is_whitelist()
                {
                    continue;
                }
            }
            let Ok(bytes) = std::fs::read(entry.path()) else {
                continue;
            };
            if bytes.iter().take(8192).any(|&b| b == 0) {
                continue;
            }
            for (n, line) in String::from_utf8_lossy(&bytes).lines().enumerate() {
                if pattern.is_match(line) {
                    if out.len() == MAX_MATCHES {
                        out.push(format!(
                            "… stopped at {MAX_MATCHES} matches (narrow the search)"
                        ));
                        break 'files;
                    }
                    let line: String = line.trim().chars().take(300).collect();
                    out.push(format!("{rel}:{}: {line}", n + 1));
                }
            }
        }
        Ok(if out.is_empty() {
            "No matches.".into()
        } else {
            out.join("\n")
        })
    }
}

fn glob_matcher(root: &Path, pattern: &str) -> Result<ignore::overrides::Override, String> {
    let mut b = ignore::overrides::OverrideBuilder::new(root);
    b.add(pattern).map_err(|e| format!("bad glob: {e}"))?;
    b.build().map_err(|e| format!("bad glob: {e}"))
}

fn read(path: &Path, offset: usize, limit: usize) -> Result<String, String> {
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    if bytes.iter().take(8192).any(|&b| b == 0) {
        return Err("it's a binary file".into());
    }
    let text = String::from_utf8_lossy(&bytes);
    let total = text.lines().count();
    let lines: Vec<String> = text
        .lines()
        .enumerate()
        .skip(offset - 1)
        .take(limit)
        .map(|(n, l)| format!("{:>5}  {l}", n + 1))
        .collect();
    let mut out = lines.join("\n");
    let shown_to = (offset - 1 + lines.len()).min(total);
    if shown_to < total || offset > 1 {
        out.push_str(&format!("\n(lines {offset}-{shown_to} of {total})"));
    }
    Ok(out)
}

/// Files that may hold secrets: reading one asks first, even inside the
/// project, and search skips them.
pub fn sensitive(path: &Path) -> bool {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    name == ".env"
        || name.starts_with(".env.")
        || name.ends_with(".pem")
        || name.ends_with(".key")
        || name.ends_with(".p12")
        || name.ends_with(".pfx")
        || name.starts_with("id_rsa")
        || name.starts_with("id_ed25519")
        || name.starts_with("id_ecdsa")
        || matches!(
            name.as_str(),
            ".netrc" | ".npmrc" | ".pypirc" | "credentials" | ".git-credentials"
        )
        || path.components().any(
            |c| matches!(c, Component::Normal(n) if n == ".ssh" || n == ".aws" || n == ".gnupg"),
        )
}

/// Output for the agent: secrets hidden, and capped (head and tail kept).
pub fn for_agent(text: &str) -> String {
    let text = redact(text);
    if text.len() <= MAX_OUTPUT {
        return text;
    }
    let cut = |s: &str, at: usize, from_end: bool| -> String {
        let mut i = if from_end { s.len() - at } else { at };
        while !s.is_char_boundary(i) {
            i += 1;
        }
        if from_end {
            s[i..].to_owned()
        } else {
            s[..i].to_owned()
        }
    };
    let head = cut(&text, MAX_OUTPUT * 2 / 3, false);
    let tail = cut(&text, MAX_OUTPUT / 3, true);
    let dropped = text.len() - head.len() - tail.len();
    format!("{head}\n… [{dropped} bytes cut] …\n{tail}")
}

/// hex-git's redaction, plus keys hex-chat is likely to meet in files.
pub fn redact(text: &str) -> String {
    static R: std::sync::OnceLock<Vec<regex::Regex>> = std::sync::OnceLock::new();
    let rules = R.get_or_init(|| {
        [
            r"(?s)-----BEGIN [A-Z ]*PRIVATE KEY-----.*?-----END [A-Z ]*PRIVATE KEY-----",
            r"\bAKIA[0-9A-Z]{16}\b",
            r"\bsk-[A-Za-z0-9_-]{20,}",
            r"\bxox[abposr]-[A-Za-z0-9-]{10,}",
        ]
        .iter()
        .map(|r| regex::Regex::new(r).unwrap())
        .collect()
    });
    let mut out = hex_git::checks::redact(text);
    for re in rules {
        out = re.replace_all(&out, "[hidden]").into_owned();
    }
    out
}

fn preview(content: &str) -> String {
    let lines: Vec<&str> = content.lines().collect();
    let mut out: Vec<String> = lines.iter().take(12).map(|l| format!("  + {l}")).collect();
    if lines.len() > 12 {
        out.push(format!("  … {} more lines", lines.len() - 12));
    }
    out.join("\n")
}

fn diff(old: &str, new: &str) -> String {
    let mut out: Vec<String> = old.lines().map(|l| format!("  - {l}")).collect();
    out.extend(new.lines().map(|l| format!("  + {l}")));
    if out.len() > 40 {
        let more = out.len() - 40;
        out.truncate(40);
        out.push(format!("  … {more} more lines"));
    }
    out.join("\n")
}

/// `.` and `..` taken out, without touching the disk.
fn normalise(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            c => out.push(c),
        }
    }
    out
}

/// The real path: the longest existing ancestor canonicalised (links
/// followed), with the rest added back.
fn real(p: &Path) -> PathBuf {
    let mut rest = Vec::new();
    let mut cur = p.to_path_buf();
    loop {
        if let Ok(c) = std::fs::canonicalize(&cur) {
            let mut out = dunce(&c);
            for part in rest.iter().rev() {
                out.push(part);
            }
            return out;
        }
        match (cur.file_name().map(|n| n.to_owned()), cur.parent()) {
            (Some(name), Some(parent)) => {
                rest.push(name);
                cur = parent.to_path_buf();
            }
            _ => return p.to_path_buf(),
        }
    }
}

/// Canonical without Windows' `\\?\` prefix.
fn dunce(p: &Path) -> PathBuf {
    let c = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    #[cfg(windows)]
    {
        let s = c.to_string_lossy();
        if let Some(rest) = s.strip_prefix(r"\\?\")
            && !rest.starts_with("UNC")
        {
            return PathBuf::from(rest);
        }
    }
    c
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project() -> (tempfile::TempDir, Project) {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join(".git")).unwrap();
        std::fs::create_dir_all(dir.path().join("src")).unwrap();
        std::fs::write(
            dir.path().join("src/main.rs"),
            "fn main() {\n    println!(\"hi\");\n}\n",
        )
        .unwrap();
        std::fs::write(dir.path().join(".env"), "TOKEN=abc\n").unwrap();
        std::fs::write(dir.path().join(".gitignore"), "target/\n").unwrap();
        std::fs::create_dir_all(dir.path().join("target")).unwrap();
        std::fs::write(dir.path().join("target/junk.rs"), "fn junk() {}\n").unwrap();
        let p = Project::at(&dir.path().join("src"));
        (dir, p)
    }

    #[test]
    fn reads_inside_go_ahead_and_the_rest_asks() {
        let (_d, p) = project();
        let plan = |name: &str, input: Value| p.plan(name, &input).unwrap().ask;
        assert_eq!(plan("read_file", json!({"path": "src/main.rs"})), None);
        assert_eq!(
            plan("read_file", json!({"path": "src/../src/main.rs"})),
            None
        );
        assert_eq!(
            plan("read_file", json!({"path": "../outside.txt"})),
            Some(Kind::SensitiveRead)
        );
        assert_eq!(
            plan("read_file", json!({"path": "/etc/hostname"})),
            Some(Kind::SensitiveRead)
        );
        assert_eq!(
            plan("read_file", json!({"path": ".env"})),
            Some(Kind::SensitiveRead)
        );
        assert_eq!(plan("list_files", json!({})), None);
        assert_eq!(plan("search", json!({"pattern": "fn"})), None);
        assert_eq!(
            plan("write_file", json!({"path": "a.txt", "content": "x"})),
            Some(Kind::Change)
        );
        assert_eq!(
            plan(
                "edit_file",
                json!({"path": "a", "old_text": "x", "new_text": "y"})
            ),
            Some(Kind::Change)
        );
        assert_eq!(
            plan("run_command", json!({"command": "ls"})),
            Some(Kind::Command)
        );
        assert!(p.plan("delete_everything", &json!({})).is_err());
        assert!(p.plan("read_file", &json!({})).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn a_link_out_of_the_project_counts_as_outside() {
        let (d, p) = project();
        let outside = tempfile::tempdir().unwrap();
        std::fs::write(outside.path().join("secret.txt"), "s").unwrap();
        std::os::unix::fs::symlink(outside.path(), d.path().join("escape")).unwrap();
        let plan = p
            .plan("read_file", &json!({"path": "escape/secret.txt"}))
            .unwrap();
        assert_eq!(plan.ask, Some(Kind::SensitiveRead));
    }

    #[test]
    fn tools_do_what_they_say() {
        let (d, p) = project();
        let run = |name: &str, input: Value| p.run(&p.plan(name, &input).unwrap().call);
        let listed = run("list_files", json!({"pattern": "**/*.rs"})).unwrap();
        assert_eq!(listed, "src/main.rs", "gitignored files stay out");
        let found = run("search", json!({"pattern": "println", "glob": "*.rs"})).unwrap();
        assert_eq!(found, "src/main.rs:2: println!(\"hi\");");
        assert!(
            !run("search", json!({"pattern": "TOKEN"}))
                .unwrap()
                .contains(".env")
        );
        assert!(
            run(
                "read_file",
                json!({"path": "src/main.rs", "offset": 2, "limit": 1})
            )
            .unwrap()
            .contains("println")
        );

        run(
            "edit_file",
            json!({"path": "src/main.rs", "old_text": "\"hi\"", "new_text": "\"hello\""}),
        )
        .unwrap();
        assert!(
            std::fs::read_to_string(d.path().join("src/main.rs"))
                .unwrap()
                .contains("hello")
        );
        let twice = run(
            "edit_file",
            json!({"path": "src/main.rs", "old_text": "\n", "new_text": ""}),
        );
        assert!(twice.unwrap_err().contains("times"));
        run(
            "write_file",
            json!({"path": "docs/new.md", "content": "# New\n"}),
        )
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(d.path().join("docs/new.md")).unwrap(),
            "# New\n"
        );
    }

    #[test]
    fn output_is_redacted_and_capped() {
        let key = "-----BEGIN OPENSSH PRIVATE KEY-----\nabc\n-----END OPENSSH PRIVATE KEY-----";
        let out = for_agent(&format!(
            "x {key} y AKIAABCDEFGHIJKLMNOP sk-abcdefghijklmnopqrstuvwx"
        ));
        assert_eq!(out, "x [hidden] y [hidden] [hidden]");
        let big = "é".repeat(MAX_OUTPUT);
        let capped = for_agent(&big);
        assert!(capped.len() < big.len() && capped.contains("bytes cut"));
    }
}
