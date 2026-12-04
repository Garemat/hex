//! `~/.config/hex/git.toml`: profiles (accounts), which repos use which,
//! extra checks, and the defaults for hex's git steps. Each repo's own
//! choices (workflow on, push after commit, protected branches) live in its
//! local git config under `hex.*`, so they travel with the repo's settings.

use regex::Regex;
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

pub const ENV_CONFIG_DIR: &str = "HEX_CONFIG_DIR";
pub const ENV_STATE_DIR: &str = "HEX_STATE_DIR";

pub fn config_dir() -> Option<PathBuf> {
    match std::env::var_os(ENV_CONFIG_DIR) {
        Some(d) if !d.is_empty() => Some(d.into()),
        _ => dirs::config_dir().map(|d| d.join("hex")),
    }
}

/// Where hex keeps state (logs, the events file): `hex`, or `hex-<name>`
/// under a profile (`HEX_PROFILE`, as hex-protocol reads it).
pub fn state_dir() -> Option<PathBuf> {
    match std::env::var_os(ENV_STATE_DIR) {
        Some(d) if !d.is_empty() => Some(d.into()),
        _ => dirs::data_local_dir().map(|d| d.join(folder(std::env::var("HEX_PROFILE").ok()))),
    }
}

fn folder(profile: Option<String>) -> String {
    let p: String = profile
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .take(16)
        .collect();
    match p.trim_matches('-') {
        "" => "hex".into(),
        p => format!("hex-{p}"),
    }
}

pub fn path() -> Option<PathBuf> {
    config_dir().map(|d| d.join("git.toml"))
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub profiles: BTreeMap<String, Profile>,
    #[serde(rename = "match")]
    pub matches: Vec<Match>,
    pub checks: Vec<CheckDef>,
    /// Built-in rules by id (`clippy`, `tflint`, …): `false` turns one off.
    pub rules: BTreeMap<String, bool>,
    /// Branches nothing commits to directly; a repo's `hex.protected`
    /// replaces this list.
    pub protected: Option<Vec<String>>,
    /// Push after each commit (a repo's `hex.push` wins).
    pub push_after_commit: Option<bool>,
    /// Conventional-commit types allowed in a subject.
    pub commit_types: Option<Vec<String>>,
    /// Hosts that aren't github.com or dev.azure.com: host → "github" or "azure".
    pub hosts: BTreeMap<String, String>,
    /// Replaces the conventions text hex gives agents.
    pub workflow: Option<String>,
}

/// One account: who commits, and which logins git and the CLIs use.
#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct Profile {
    pub name: Option<String>,
    pub email: Option<String>,
    /// `gpg.format`: "ssh", "openpgp" or "x509".
    pub signing: Option<String>,
    pub signing_key: Option<String>,
    /// For SSH remotes.
    pub ssh_key: Option<String>,
    /// The Azure DevOps login Git Credential Manager binds this repo to.
    pub azure_user: Option<String>,
    /// AZURE_CONFIG_DIR for `az`.
    pub az_config: Option<String>,
    /// GH_CONFIG_DIR for `gh`.
    pub gh_config: Option<String>,
    /// Never matched to a repo; used only for actions you allow, each time.
    pub admin: bool,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct Match {
    /// A folder glob (`~/work/**`).
    pub folder: Option<String>,
    /// A remote glob without the scheme (`dev.azure.com/company/**`).
    pub remote: Option<String>,
    pub profile: String,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
#[serde(default)]
pub struct CheckDef {
    pub name: String,
    /// A shell command.
    pub run: String,
    /// "commit" or "push" (the default).
    pub when: Option<String>,
    /// Only when a changed file matches this glob (from the repo's top).
    pub files: Option<String>,
    /// Where to run it, from the repo's top.
    pub dir: Option<String>,
    /// Only in repos whose remote matches (glob, like `[[match]]`).
    pub remote: Option<String>,
    /// Only in repos under this folder glob.
    pub folder: Option<String>,
}

impl Settings {
    pub fn load() -> Self {
        let Some(path) = path() else {
            return Self::default();
        };
        Self::read(&path).unwrap_or_default()
    }

    /// `Err` with a message when the file exists but doesn't parse.
    pub fn read(path: &Path) -> Result<Self, String> {
        match std::fs::read_to_string(path) {
            Ok(text) => toml::from_str(&text).map_err(|e| format!("{}: {e}", path.display())),
            Err(_) => Ok(Self::default()),
        }
    }

    pub fn protected(&self) -> Vec<String> {
        self.protected
            .clone()
            .unwrap_or_else(|| vec!["main".into(), "master".into()])
    }

    pub fn commit_types(&self) -> Vec<String> {
        self.commit_types.clone().unwrap_or_else(|| {
            [
                "feat", "fix", "docs", "chore", "refactor", "perf", "test", "ci", "build", "style",
                "revert",
            ]
            .map(str::to_owned)
            .to_vec()
        })
    }

    pub fn rule_on(&self, id: &str) -> bool {
        self.rules.get(id).copied().unwrap_or(true)
    }
}

/// `~/x` → the home folder.
pub fn expand(path: &str) -> PathBuf {
    if let Some(rest) = path.strip_prefix("~/")
        && let Some(home) = dirs::home_dir()
    {
        return home.join(rest);
    }
    if path == "~"
        && let Some(home) = dirs::home_dir()
    {
        return home;
    }
    PathBuf::from(path)
}

/// A glob as a regex: `**` any run of characters, `*` within one path
/// part, `?` one character. A trailing `/**` also matches the folder itself.
pub fn glob(pattern: &str) -> Regex {
    let mut out = String::from("^");
    let chars: Vec<char> = pattern.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c == '*' && chars.get(i + 1) == Some(&'*') {
            // `/**` at the end: the folder or anything in it.
            if out.ends_with('/') && i + 2 == chars.len() {
                out.pop();
                out.push_str("(/.*)?");
            } else {
                out.push_str(".*");
            }
            i += 2;
            // `**/` matches zero or more folders.
            if chars.get(i) == Some(&'/') && out.ends_with(".*") {
                out.truncate(out.len() - 2);
                out.push_str("(.*/)?");
                i += 1;
            }
            continue;
        }
        match c {
            '*' => out.push_str("[^/]*"),
            '?' => out.push_str("[^/]"),
            c => out.push_str(&regex::escape(&c.to_string())),
        }
        i += 1;
    }
    out.push('$');
    Regex::new(&out).unwrap_or_else(|_| Regex::new("^$").unwrap())
}

/// Whether `folder` is matched by a folder glob (which may start with `~`).
pub fn folder_matches(pattern: &str, folder: &Path) -> bool {
    let pattern = expand(pattern).to_string_lossy().replace('\\', "/");
    let folder = folder.to_string_lossy().replace('\\', "/");
    glob(&pattern).is_match(&folder)
        // Bazzite and friends: /home is a link to /var/home.
        || folder
            .strip_prefix("/var")
            .is_some_and(|f| glob(&pattern).is_match(f))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globs_match_like_shells() {
        assert!(glob("dev.azure.com/company/**").is_match("dev.azure.com/company/p/_git/r"));
        assert!(glob("dev.azure.com/company/**").is_match("dev.azure.com/company"));
        assert!(!glob("dev.azure.com/company/**").is_match("dev.azure.com/companyx/p"));
        assert!(glob("*.tf").is_match("main.tf"));
        assert!(!glob("*.tf").is_match("mod/main.tf"));
        assert!(glob("**/*.tf").is_match("mod/main.tf"));
        assert!(glob("**/*.tf").is_match("main.tf"));
        assert!(glob("infra/**/*.tf").is_match("infra/a/b/main.tf"));
    }

    #[test]
    fn settings_parse() {
        let s: Settings = toml::from_str(
            r#"
            protected = ["main", "release/*"]
            [profiles.work]
            email = "me@company.com"
            azure_user = "me@company.com"
            [profiles.admin]
            azure_user = "admin@company.com"
            admin = true
            [[match]]
            remote = "dev.azure.com/company/**"
            profile = "work"
            [[checks]]
            name = "terraform docs"
            run = "terraform-docs --check ."
            when = "push"
            files = "**/*.tf"
            [rules]
            clippy = false
            "#,
        )
        .unwrap();
        assert_eq!(s.profiles.len(), 2);
        assert!(s.profiles["admin"].admin);
        assert_eq!(s.matches[0].profile, "work");
        assert!(!s.rule_on("clippy"));
        assert!(s.rule_on("tflint"));
        assert_eq!(s.protected(), vec!["main", "release/*"]);
    }
}
