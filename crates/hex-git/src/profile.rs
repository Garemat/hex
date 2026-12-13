//! Profiles: which account a repo uses. hex writes the matched profile
//! into the repo's local config (so every git command there uses it, in
//! hex or not) and binds Git Credential Manager to the Azure DevOps login,
//! instead of rewriting remote URLs. What it wrote is recorded under
//! `hex.wrote`, so switching profiles takes the old values out first.

use crate::{
    git::Git,
    scm::{self, Kind},
    settings::{Profile, Settings, expand, folder_matches, glob},
};
use std::path::Path;

/// The profile settings choose for the repo at `git`: by remote first,
/// then by folder. Admin profiles are never matched.
pub fn matched<'a>(settings: &'a Settings, git: &Git) -> Option<(&'a str, &'a Profile)> {
    let remotes: Vec<String> = git
        .remotes()
        .iter()
        .filter_map(|r| git.remote_url(r))
        .collect();
    let folder = git.root().unwrap_or_else(|| git.dir());
    matched_for(settings, &folder, &remotes)
}

pub fn matched_for<'a>(
    settings: &'a Settings,
    folder: &Path,
    remote_urls: &[String],
) -> Option<(&'a str, &'a Profile)> {
    for m in &settings.matches {
        let Some((name, profile)) = settings.profiles.get_key_value(&m.profile) else {
            continue;
        };
        if profile.admin {
            continue;
        }
        let by_remote = m.remote.as_deref().is_some_and(|pat| {
            let re = glob(pat.trim_start_matches("https://"));
            remote_urls.iter().any(|u| {
                let norm = scm::normalize(u);
                re.is_match(&norm)
                    || scm::parse(u, &settings.hosts).is_some_and(|r| re.is_match(&r.key()))
            })
        });
        let by_folder = m
            .folder
            .as_deref()
            .is_some_and(|pat| folder_matches(pat, folder));
        if by_remote || by_folder {
            return Some((name.as_str(), profile));
        }
    }
    None
}

/// The environment the profile's CLIs run with.
pub fn cli_env(profile: Option<&Profile>) -> Vec<(String, String)> {
    let mut env = Vec::new();
    if let Some(p) = profile {
        if let Some(d) = &p.az_config {
            env.push((
                "AZURE_CONFIG_DIR".into(),
                expand(d).to_string_lossy().into_owned(),
            ));
        }
        if let Some(d) = &p.gh_config {
            env.push((
                "GH_CONFIG_DIR".into(),
                expand(d).to_string_lossy().into_owned(),
            ));
        }
    }
    env
}

/// The Azure DevOps organisations among the repo's remotes.
fn azure_orgs(git: &Git, settings: &Settings) -> Vec<String> {
    let mut orgs: Vec<String> = git
        .remotes()
        .iter()
        .filter_map(|r| git.remote_url(r))
        .filter(|u| u.starts_with("http"))
        .filter_map(|u| scm::parse(&u, &settings.hosts))
        .filter(|r| r.kind == Kind::Azure)
        .map(|r| r.owner)
        .collect();
    orgs.sort();
    orgs.dedup();
    orgs
}

/// What applying a profile did, and anything that needs the user.
#[derive(Debug, Default)]
pub struct Applied {
    pub notes: Vec<String>,
}

const GCM: &str = "git-credential-manager";
/// Binding a repo to an account is a local config write; a prompt means stuck.
const GCM_LIMIT: std::time::Duration = std::time::Duration::from_secs(30);

/// Write `profile` into the repo's local config, replacing what hex wrote
/// before for another profile.
pub fn apply(git: &Git, settings: &Settings, name: &str, profile: &Profile) -> Applied {
    let mut applied = Applied::default();
    clear(git);
    let set = |key: &str, value: &str| {
        // Keep what the repo had, to put back when the profile goes.
        keep(git, key);
        if git.set_local(key, value).is_ok() {
            let _ = git.add_local("hex.wrote", key);
        }
    };
    if let Some(v) = &profile.name {
        set("user.name", v);
    }
    if let Some(v) = &profile.email {
        set("user.email", v);
    }
    if let Some(v) = &profile.signing {
        set("gpg.format", v);
    }
    if let Some(v) = &profile.signing_key {
        set("user.signingkey", &expand(v).to_string_lossy());
    }
    if let Some(key) = &profile.ssh_key {
        let key = expand(key).to_string_lossy().replace('\'', "");
        set(
            "core.sshCommand",
            &format!("ssh -i '{key}' -o IdentitiesOnly=yes"),
        );
    }
    if let Some(user) = &profile.azure_user {
        let orgs = azure_orgs(git, settings);
        if !orgs.is_empty() {
            set("credential.https://dev.azure.com.useHttpPath", "true");
        }
        for org in orgs {
            // A binding the repo already had comes back with `clear`.
            keep(git, &format!("credential.azrepos:org/{org}.username"));
            let ok = crate::exec::output_within(
                std::process::Command::new(GCM)
                    .args(["azure-repos", "bind", "--local", &org, user])
                    .current_dir(git.dir())
                    .stdin(std::process::Stdio::null()),
                GCM_LIMIT,
            );
            match ok {
                Ok(o) if o.status.success() => {
                    let _ = git.add_local("hex.bound", &org);
                }
                Ok(o) => applied.notes.push(format!(
                    "Couldn't bind {org} to {user}: {}",
                    crate::git::first_line(&String::from_utf8_lossy(&o.stderr))
                )),
                Err(_) => applied.notes.push(format!(
                    "Git Credential Manager isn't installed, so {user} isn't bound to {org}."
                )),
            }
        }
    }
    let _ = git.set_local("hex.profile", name);
    applied
}

/// Take out what hex wrote for a profile.
/// Note `key`'s value before hex changes it (JSON, so empty and
/// multi-line values survive), once.
fn keep(git: &Git, key: &str) {
    let Some(old) = git.local_raw(key) else {
        return;
    };
    let prefix = format!("{key}\t");
    if git
        .local_all("hex.was")
        .iter()
        .any(|w| w.starts_with(&prefix))
    {
        return;
    }
    let value = serde_json::to_string(&old).unwrap_or_default();
    let _ = git.add_local("hex.was", &format!("{prefix}{value}"));
}

pub fn clear(git: &Git) {
    for key in git.local_all("hex.wrote") {
        git.unset_local(&key);
    }
    git.unset_local("hex.wrote");
    for org in git.local_all("hex.bound") {
        let _ = crate::exec::output_within(
            std::process::Command::new(GCM)
                .args(["azure-repos", "unbind", "--local", &org])
                .current_dir(git.dir())
                .stdin(std::process::Stdio::null()),
            GCM_LIMIT,
        );
    }
    git.unset_local("hex.bound");
    // What the repo had before, bindings included.
    for was in git.local_all("hex.was") {
        if let Some((key, value)) = was.split_once('\t') {
            let value = serde_json::from_str::<String>(value).unwrap_or_else(|_| value.to_owned());
            let _ = git.set_local(key, &value);
        }
    }
    git.unset_local("hex.was");
    git.unset_local("hex.profile");
}

/// Where the repo's account doesn't match its profile.
pub fn warnings(git: &Git, settings: &Settings) -> Vec<String> {
    let mut out = Vec::new();
    let applied = git.local("hex.profile");
    let want = matched(settings, git);
    match (&applied, want) {
        (None, Some((name, _))) => out.push(format!(
            "Profile {name} matches this repo but isn't applied yet."
        )),
        (Some(a), Some((name, _))) if a != name => out.push(format!(
            "This repo uses profile {a}, but {name} matches it now."
        )),
        (Some(a), _) if !settings.profiles.contains_key(a) => out.push(format!(
            "This repo uses profile {a}, which git.toml no longer has."
        )),
        _ => {}
    }
    let Some(profile) = applied.as_deref().and_then(|a| settings.profiles.get(a)) else {
        return out;
    };
    if let Some(email) = &profile.email
        && git.config("user.email").as_deref() != Some(email.as_str())
    {
        out.push(format!(
            "Commits here would be made as {}, not {email}.",
            git.config("user.email").unwrap_or_else(|| "nobody".into())
        ));
    }
    if profile.azure_user.is_some() && git.local_all("hex.bound").is_empty() {
        let orgs = azure_orgs(git, settings);
        if !orgs.is_empty() {
            out.push("The Azure DevOps login isn't bound for this repo.".into());
        }
    }
    for (var, dir) in cli_env(Some(profile)) {
        if !Path::new(&dir).exists() {
            let cli = if var.starts_with("AZURE") {
                "az login"
            } else {
                "gh auth login"
            };
            out.push(format!(
                "Not logged in yet: run {cli} from a hex terminal for this profile."
            ));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::git::test_repo;

    fn settings() -> Settings {
        toml::from_str(
            r#"
            [profiles.work]
            name = "Me"
            email = "me@company.com"
            ssh_key = "/keys/work"
            [profiles.other]
            email = "other@company.com"
            [profiles.admin]
            email = "admin@company.com"
            admin = true
            [[match]]
            remote = "dev.azure.com/company/**"
            profile = "admin"
            [[match]]
            remote = "dev.azure.com/company/**"
            profile = "work"
            [[match]]
            folder = "/elsewhere/**"
            profile = "other"
            "#,
        )
        .unwrap()
    }

    #[test]
    fn profiles_match_by_remote_or_folder_and_never_admin() {
        let s = settings();
        let azure = ["https://company@dev.azure.com/company/P/_git/r".to_owned()];
        assert_eq!(matched_for(&s, Path::new("/x"), &azure).unwrap().0, "work");
        let ssh = ["git@ssh.dev.azure.com:v3/company/P/r".to_owned()];
        assert_eq!(matched_for(&s, Path::new("/x"), &ssh).unwrap().0, "work");
        assert_eq!(
            matched_for(&s, Path::new("/elsewhere/r"), &[]).unwrap().0,
            "other"
        );
        assert!(matched_for(&s, Path::new("/x"), &[]).is_none());
    }

    #[test]
    fn applying_a_profile_replaces_the_last_one() {
        let dir = tempfile::tempdir().unwrap();
        let git = test_repo(dir.path());
        let s = settings();
        apply(&git, &s, "work", &s.profiles["work"]);
        assert_eq!(git.local("user.email").unwrap(), "me@company.com");
        assert_eq!(
            git.local("core.sshCommand").unwrap(),
            "ssh -i '/keys/work' -o IdentitiesOnly=yes"
        );
        assert!(warnings(&git, &s).iter().all(|w| !w.contains("made as")));
        apply(&git, &s, "other", &s.profiles["other"]);
        assert_eq!(git.local("user.email").unwrap(), "other@company.com");
        assert!(
            git.local("core.sshCommand").is_none(),
            "old profile's key is gone"
        );
        assert_eq!(
            git.local("user.name").unwrap(),
            "Test",
            "the repo's own name is back"
        );
        assert_eq!(git.local("hex.profile").unwrap(), "other");
        clear(&git);
        assert!(git.local("hex.profile").is_none());
        // An empty value the repo set itself comes back too.
        git.set_local("user.signingkey", "").unwrap();
        apply(
            &git,
            &s,
            "work",
            &Profile {
                signing_key: Some("/k".into()),
                ..s.profiles["work"].clone()
            },
        );
        assert_eq!(git.local("user.signingkey").unwrap(), "/k");
        clear(&git);
        assert_eq!(git.local_raw("user.signingkey").as_deref(), Some(""));
        // The repo's own values come back.
        assert_eq!(git.local("user.email").unwrap(), "test@example.com");
        assert_eq!(git.local("user.name").unwrap(), "Test");
    }
}
