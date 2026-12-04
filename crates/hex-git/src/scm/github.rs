//! GitHub, through `gh`. Every call names the repo, head and base itself,
//! so `gh` never guesses (or pushes, or forks).

use super::{Open, Pr, Provider, Remote, run};
use serde_json::Value;

pub struct GitHub {
    pub env: Vec<(String, String)>,
}

fn repo(r: &Remote) -> String {
    if r.host == "github.com" {
        format!("{}/{}", r.owner, r.repo)
    } else {
        format!("{}/{}/{}", r.host, r.owner, r.repo)
    }
}

fn s(v: &str) -> String {
    v.to_owned()
}

/// The PR number at the end of its URL.
fn number(url: &str) -> u64 {
    url.trim_end_matches('/')
        .rsplit('/')
        .next()
        .and_then(|n| n.parse().ok())
        .unwrap_or(0)
}

fn body_file(body: &str) -> Result<tempfile_lite::TempFile, String> {
    tempfile_lite::TempFile::with(body).map_err(|e| format!("couldn't write the PR body: {e}"))
}

impl Provider for GitHub {
    fn find(&self, r: &Remote, head: &str, base: &str) -> Result<Option<Pr>, String> {
        let out = run(
            "gh",
            &self.env,
            &[
                s("pr"),
                s("list"),
                s("--repo"),
                repo(r),
                s("--head"),
                s(head),
                s("--base"),
                s(base),
                s("--state"),
                s("open"),
                s("--json"),
                s("number,url,body,headRepositoryOwner,isCrossRepository"),
                s("--limit"),
                s("20"),
            ],
            None,
        )?;
        let list: Value = serde_json::from_str(&out).map_err(|e| format!("gh: odd answer: {e}"))?;
        // `--head` matches the branch name in forks too: only this repo's.
        let ours = |p: &&Value| {
            p["isCrossRepository"].as_bool() != Some(true)
                && p["headRepositoryOwner"]["login"]
                    .as_str()
                    .is_none_or(|o| o.eq_ignore_ascii_case(&r.owner))
        };
        Ok(list
            .as_array()
            .and_then(|a| a.iter().find(ours))
            .map(|p| Pr {
                number: p["number"].as_u64().unwrap_or(0),
                url: p["url"].as_str().unwrap_or_default().to_owned(),
                body: p["body"].as_str().unwrap_or_default().to_owned(),
            }))
    }

    fn create(&self, r: &Remote, pr: &Open) -> Result<Pr, String> {
        let file = body_file(pr.body)?;
        let mut args = vec![
            s("pr"),
            s("create"),
            s("--repo"),
            repo(r),
            s("--head"),
            s(pr.head),
            s("--base"),
            s(pr.base),
            s("--title"),
            s(pr.title),
            s("--body-file"),
            file.path().to_string_lossy().into_owned(),
        ];
        if pr.draft {
            args.push(s("--draft"));
        }
        let out = run("gh", &self.env, &args, None)?;
        let url = out
            .lines()
            .rev()
            .find(|l| l.starts_with("http"))
            .unwrap_or_default()
            .trim()
            .to_owned();
        Ok(Pr {
            number: number(&url),
            url,
            body: pr.body.to_owned(),
        })
    }

    fn update(&self, r: &Remote, pr: &Pr, body: &str) -> Result<(), String> {
        let file = body_file(body)?;
        run(
            "gh",
            &self.env,
            &[
                s("pr"),
                s("edit"),
                pr.number.to_string(),
                s("--repo"),
                repo(r),
                s("--body-file"),
                file.path().to_string_lossy().into_owned(),
            ],
            None,
        )
        .map(drop)
    }

    fn templates(&self, _base: &str) -> Vec<String> {
        [
            ".github/pull_request_template.md",
            ".github/PULL_REQUEST_TEMPLATE.md",
            "docs/pull_request_template.md",
            "docs/PULL_REQUEST_TEMPLATE.md",
            "pull_request_template.md",
            "PULL_REQUEST_TEMPLATE.md",
        ]
        .map(str::to_owned)
        .to_vec()
    }
}

/// A file that's removed when dropped (no extra dependency for one use).
pub(crate) mod tempfile_lite {
    use std::path::{Path, PathBuf};

    pub struct TempFile(PathBuf);

    impl TempFile {
        pub fn with(text: &str) -> std::io::Result<Self> {
            let dir = std::env::temp_dir();
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0);
            let path = dir.join(format!("hex-git-{}-{nanos}.md", std::process::id()));
            std::fs::write(&path, text)?;
            Ok(Self(path))
        }

        pub fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TempFile {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
        }
    }
}
