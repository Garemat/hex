//! Where a repo is hosted, and opening pull requests there through the
//! host's own CLI (so hex never holds a credential): GitHub with `gh`,
//! Azure DevOps with `az repos`.

pub mod azure;
pub mod github;

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

/// How long a `gh` or `az` call may take.
const CLI_LIMIT: std::time::Duration = std::time::Duration::from_secs(120);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    GitHub,
    Azure,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::GitHub => "GitHub",
            Kind::Azure => "Azure DevOps",
        }
    }
}

/// A remote, understood.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Remote {
    pub kind: Kind,
    pub host: String,
    /// GitHub: the owner. Azure: the organisation.
    pub owner: String,
    /// Azure only.
    pub project: String,
    pub repo: String,
}

impl Remote {
    /// `host/owner/repo` or `dev.azure.com/org/project/_git/repo`, for
    /// matching profiles and showing.
    pub fn key(&self) -> String {
        match self.kind {
            Kind::GitHub => format!("{}/{}/{}", self.host, self.owner, self.repo),
            Kind::Azure => format!(
                "dev.azure.com/{}/{}/_git/{}",
                self.owner, self.project, self.repo
            ),
        }
    }
}

/// `https://user@host/path.git`, `git@host:path.git` and
/// `ssh://git@host:22/path` all become `host/path`.
pub fn normalize(url: &str) -> String {
    let url = url.trim();
    let rest = match url.split_once("://") {
        Some((_, rest)) => rest.to_owned(),
        // scp-style: git@host:path
        None => match url.split_once(':') {
            Some((host, path)) if !host.contains('/') => format!("{host}/{path}"),
            _ => url.to_owned(),
        },
    };
    let rest = match rest.split_once('@') {
        Some((user, rest)) if !user.contains('/') => rest.to_owned(),
        _ => rest,
    };
    let (host, path) = rest.split_once('/').unwrap_or((&rest, ""));
    let host = host.split(':').next().unwrap_or(host).to_lowercase();
    let path = path.trim_end_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let path = path.strip_prefix("v3/").unwrap_or(path);
    format!("{host}/{path}")
}

fn decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3])
            && let Ok(b) = u8::from_str_radix(hex, 16)
        {
            out.push(b);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Which host a remote URL is on, if it's one hex can open PRs on.
/// `hosts` adds self-hosted ones (host → "github" or "azure").
pub fn parse(url: &str, hosts: &BTreeMap<String, String>) -> Option<Remote> {
    let norm = normalize(url);
    let (host, path) = norm.split_once('/')?;
    let parts: Vec<String> = path.split('/').map(decode).collect();
    let configured = hosts.get(host).map(String::as_str);
    let azure = |org: &str, project: &str, repo: &str| {
        Some(Remote {
            kind: Kind::Azure,
            host: "dev.azure.com".into(),
            owner: org.to_owned(),
            project: project.to_owned(),
            repo: repo.to_owned(),
        })
    };
    if host == "dev.azure.com" {
        // org/project/_git/repo
        return match parts.as_slice() {
            [org, project, g, repo] if g == "_git" => azure(org, project, repo),
            _ => None,
        };
    }
    if host == "ssh.dev.azure.com" {
        // v3/org/project/repo (v3 already stripped)
        return match parts.as_slice() {
            [org, project, repo] => azure(org, project, repo),
            _ => None,
        };
    }
    if let Some(org) = host
        .strip_suffix(".visualstudio.com")
        .map(|o| o.trim_start_matches("vs-ssh."))
    {
        return match parts.as_slice() {
            [org2, project, repo] if host.starts_with("vs-ssh.") => azure(org2, project, repo),
            [c, project, g, repo] if g == "_git" && c == "DefaultCollection" => {
                azure(org, project, repo)
            }
            [project, g, repo] if g == "_git" => azure(org, project, repo),
            _ => None,
        };
    }
    if host == "github.com" || configured == Some("github") {
        return match parts.as_slice() {
            [owner, repo] => Some(Remote {
                kind: Kind::GitHub,
                host: host.to_owned(),
                owner: owner.clone(),
                project: String::new(),
                repo: repo.clone(),
            }),
            _ => None,
        };
    }
    if configured == Some("azure") {
        // Azure DevOps Server: collection/project/_git/repo
        return match parts.as_slice() {
            [.., org, project, g, repo] if g == "_git" => Some(Remote {
                kind: Kind::Azure,
                host: host.to_owned(),
                owner: org.clone(),
                project: project.clone(),
                repo: repo.clone(),
            }),
            _ => None,
        };
    }
    None
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pr {
    pub number: u64,
    pub url: String,
    pub body: String,
}

/// What a provider needs to know about the PR to open.
pub struct Open<'a> {
    pub head: &'a str,
    pub base: &'a str,
    pub title: &'a str,
    pub body: &'a str,
    pub draft: bool,
    pub work_items: &'a [String],
}

pub trait Provider {
    fn find(&self, remote: &Remote, head: &str, base: &str) -> Result<Option<Pr>, String>;
    fn create(&self, remote: &Remote, pr: &Open) -> Result<Pr, String>;
    fn update(&self, remote: &Remote, pr: &Pr, body: &str) -> Result<(), String>;
    /// Template files to look for, most specific first.
    fn templates(&self, base: &str) -> Vec<String>;
}

/// The provider for `kind`, running its CLI with `env` (the profile's
/// config dirs) and without tokens inherited from elsewhere.
pub fn provider(kind: Kind, env: Vec<(String, String)>) -> Box<dyn Provider> {
    match kind {
        Kind::GitHub => Box::new(github::GitHub { env }),
        Kind::Azure => Box::new(azure::Azure { env }),
    }
}

/// Tokens that would override the profile's own login.
pub const TOKEN_ENV: &[&str] = &[
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "GH_ENTERPRISE_TOKEN",
    "GITHUB_ENTERPRISE_TOKEN",
    "AZURE_DEVOPS_EXT_PAT",
];

pub(crate) fn cli(program: &str, env: &[(String, String)], args: &[String]) -> Command {
    let mut cmd = Command::new(program);
    for var in TOKEN_ENV {
        cmd.env_remove(var);
    }
    for var in crate::git::LOCAL_ENV {
        cmd.env_remove(var);
    }
    for (k, v) in env {
        cmd.env(k, v);
    }
    cmd.args(args).stdin(std::process::Stdio::null());
    cmd
}

/// Run a CLI: stdout, or its error message.
pub(crate) fn run(
    program: &str,
    env: &[(String, String)],
    args: &[String],
    dir: Option<&Path>,
) -> Result<String, String> {
    let mut cmd = cli(program, env, args);
    if let Some(d) = dir {
        cmd.current_dir(d);
    }
    let out = crate::exec::output_within(&mut cmd, CLI_LIMIT).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => format!("{program} isn't installed"),
        std::io::ErrorKind::TimedOut => format!("{program} {e}"),
        _ => format!("couldn't run {program}: {e}"),
    })?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    } else {
        let err = String::from_utf8_lossy(&out.stderr);
        let line = err
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty() && !l.starts_with("WARNING"))
            .unwrap_or("failed with no message");
        Err(format!("{program}: {line}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn p(url: &str) -> Option<Remote> {
        parse(url, &BTreeMap::new())
    }

    #[test]
    fn remotes_are_understood() {
        let gh = p("git@github.com:Garemat/hex.git").unwrap();
        assert_eq!(
            (gh.kind, gh.owner.as_str(), gh.repo.as_str()),
            (Kind::GitHub, "Garemat", "hex")
        );
        assert_eq!(p("https://github.com/Garemat/hex").unwrap(), gh);
        assert_eq!(p("ssh://git@github.com:22/Garemat/hex.git").unwrap(), gh);

        let az = p("https://company@dev.azure.com/company/My%20Project/_git/infra").unwrap();
        assert_eq!(az.kind, Kind::Azure);
        assert_eq!(
            (az.owner.as_str(), az.project.as_str(), az.repo.as_str()),
            ("company", "My Project", "infra")
        );
        assert_eq!(
            p("git@ssh.dev.azure.com:v3/company/My%20Project/infra").unwrap(),
            az
        );
        assert_eq!(
            p("https://company.visualstudio.com/My%20Project/_git/infra").unwrap(),
            az
        );
        assert_eq!(
            p("https://company.visualstudio.com/DefaultCollection/My%20Project/_git/infra")
                .unwrap(),
            az
        );
        assert_eq!(
            p("company@vs-ssh.visualstudio.com:v3/company/My%20Project/infra").unwrap(),
            az
        );
        assert_eq!(az.key(), "dev.azure.com/company/My Project/_git/infra");

        assert!(p("https://gitlab.com/a/b").is_none());
        let mut hosts = BTreeMap::new();
        hosts.insert("git.corp".to_owned(), "github".to_owned());
        assert_eq!(
            parse("https://git.corp/a/b.git", &hosts).unwrap().kind,
            Kind::GitHub
        );
    }

    #[test]
    fn urls_normalize() {
        assert_eq!(
            normalize("https://me@dev.azure.com/o/p/_git/r"),
            "dev.azure.com/o/p/_git/r"
        );
        assert_eq!(normalize("git@github.com:a/b.git"), "github.com/a/b");
    }
}
