//! Azure DevOps, through `az repos` (the `azure-devops` extension). The
//! organisation, project and repository are always passed, with
//! `--detect false`, so `az` doesn't guess from the folder.

use super::{Open, Pr, Provider, Remote, run};
use serde_json::Value;

pub struct Azure {
    pub env: Vec<(String, String)>,
}

/// Azure DevOps caps a PR description at 4000 characters.
pub const MAX_DESCRIPTION: usize = 4000;

fn s(v: &str) -> String {
    v.to_owned()
}

fn org(r: &Remote) -> String {
    if r.host == "dev.azure.com" {
        format!("https://dev.azure.com/{}", r.owner)
    } else {
        format!("https://{}/{}", r.host, r.owner)
    }
}

fn scope(r: &Remote) -> Vec<String> {
    vec![
        s("--org"),
        org(r),
        s("--project"),
        r.project.clone(),
        s("--detect"),
        s("false"),
        s("--output"),
        s("json"),
    ]
}

fn enc(part: &str) -> String {
    part.replace('%', "%25").replace(' ', "%20")
}

pub fn pr_url(r: &Remote, id: u64) -> String {
    format!(
        "{}/{}/_git/{}/pullrequest/{id}",
        org(r),
        enc(&r.project),
        enc(&r.repo)
    )
}

fn refname(branch: &str) -> String {
    if branch.starts_with("refs/") {
        branch.to_owned()
    } else {
        format!("refs/heads/{branch}")
    }
}

/// The description cut to Azure's limit, keeping hex's block (at the end)
/// whole where it can.
pub fn fit(body: &str) -> String {
    let len = |t: &str| t.chars().count();
    if len(body) <= MAX_DESCRIPTION {
        return body.to_owned();
    }
    let note = "\n\n_(cut to fit Azure DevOps' 4000-character limit)_\n\n";
    let take = |t: &str, n: usize| t.chars().take(n).collect::<String>();
    // Cut the text before hex's block, so the block (and its end marker)
    // stays whole and later updates find it.
    if let (Some(a), Some(b)) = (body.find(crate::body::START), body.find(crate::body::END))
        && b > a
    {
        let block = &body[a..b + crate::body::END.len()];
        let after = &body[b + crate::body::END.len()..];
        let room = MAX_DESCRIPTION.saturating_sub(len(block) + len(after) + len(note));
        if room > 0 {
            return format!("{}{note}{block}{after}", take(&body[..a], room).trim_end());
        }
        return take(block, MAX_DESCRIPTION);
    }
    let note = note.trim_end();
    format!("{}{note}", take(body, MAX_DESCRIPTION - len(note)))
}

/// `az` joins each value given to `--description` with a line break, so
/// each line goes as its own value (an empty line as a single space,
/// which Markdown ignores).
fn description(body: &str) -> Vec<String> {
    let mut args = vec![s("--description")];
    args.extend(
        fit(body)
            .lines()
            .map(|l| if l.is_empty() { s(" ") } else { l.to_owned() }),
    );
    args
}

fn hint(e: String) -> String {
    if e.contains("not in the 'az' command group") || e.contains("misspelled or not recognized") {
        "az: the Azure DevOps extension isn't installed (az extension add -n azure-devops)".into()
    } else if e.contains("az login") || e.contains("Before you can run Azure DevOps commands") {
        format!("{e} (log in from a hex terminal for this profile)")
    } else {
        e
    }
}

impl Provider for Azure {
    fn find(&self, r: &Remote, head: &str, base: &str) -> Result<Option<Pr>, String> {
        let mut args = vec![s("repos"), s("pr"), s("list")];
        args.extend(scope(r));
        args.extend([
            s("--repository"),
            r.repo.clone(),
            s("--source-branch"),
            refname(head),
            s("--target-branch"),
            refname(base),
            s("--status"),
            s("active"),
        ]);
        let out = run("az", &self.env, &args, None).map_err(hint)?;
        let list: Value = serde_json::from_str(&out).map_err(|e| format!("az: odd answer: {e}"))?;
        Ok(list.as_array().and_then(|a| a.first()).map(|p| {
            let id = p["pullRequestId"].as_u64().unwrap_or(0);
            Pr {
                number: id,
                url: pr_url(r, id),
                body: p["description"].as_str().unwrap_or_default().to_owned(),
            }
        }))
    }

    fn create(&self, r: &Remote, pr: &Open) -> Result<Pr, String> {
        let mut args = vec![s("repos"), s("pr"), s("create")];
        args.extend(scope(r));
        args.extend([
            s("--repository"),
            r.repo.clone(),
            s("--source-branch"),
            s(pr.head),
            s("--target-branch"),
            s(pr.base),
            s("--title"),
            s(pr.title),
            s("--draft"),
            s(if pr.draft { "true" } else { "false" }),
        ]);
        if !pr.work_items.is_empty() {
            args.push(s("--work-items"));
            args.extend(pr.work_items.iter().cloned());
        }
        args.extend(description(pr.body));
        let out = run("az", &self.env, &args, None).map_err(hint)?;
        let made: Value = serde_json::from_str(&out).map_err(|e| format!("az: odd answer: {e}"))?;
        let id = made["pullRequestId"].as_u64().unwrap_or(0);
        Ok(Pr {
            number: id,
            url: pr_url(r, id),
            body: pr.body.to_owned(),
        })
    }

    fn update(&self, r: &Remote, pr: &Pr, body: &str) -> Result<(), String> {
        let mut args = vec![
            s("repos"),
            s("pr"),
            s("update"),
            s("--id"),
            pr.number.to_string(),
        ];
        // `update` takes the organisation but not the project.
        args.extend([
            s("--org"),
            org(r),
            s("--detect"),
            s("false"),
            s("--output"),
            s("json"),
        ]);
        args.extend(description(body));
        run("az", &self.env, &args, None).map(drop).map_err(hint)
    }

    fn templates(&self, base: &str) -> Vec<String> {
        let folders = [".azuredevops/", ".vsts/", "docs/", ""];
        let mut out = Vec::new();
        // A template for the target branch wins over the default one.
        for f in folders {
            out.push(format!("{f}pull_request_template/branches/{base}.md"));
            out.push(format!("{f}pull_request_template/branches/{base}.txt"));
        }
        for f in folders {
            out.push(format!("{f}pull_request_template.md"));
            out.push(format!("{f}pull_request_template.txt"));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn descriptions_go_line_by_line_and_fit() {
        let args = description("## Summary\n\nDone.");
        assert_eq!(args, vec!["--description", "## Summary", " ", "Done."]);
        let long = "x".repeat(5000);
        assert_eq!(fit(&long).chars().count(), MAX_DESCRIPTION);
        // hex's block survives the cut whole.
        let body = format!(
            "{}\n\n{}\nfacts\n{}\n",
            "y".repeat(5000),
            crate::body::START,
            crate::body::END
        );
        let cut = fit(&body);
        assert!(cut.chars().count() <= MAX_DESCRIPTION);
        assert!(cut.contains(&format!(
            "{}\nfacts\n{}",
            crate::body::START,
            crate::body::END
        )));
    }

    #[test]
    fn urls_are_built() {
        let r = super::super::parse(
            "https://dev.azure.com/company/My%20Project/_git/infra",
            &Default::default(),
        )
        .unwrap();
        assert_eq!(
            pr_url(&r, 42),
            "https://dev.azure.com/company/My%20Project/_git/infra/pullrequest/42"
        );
    }
}
