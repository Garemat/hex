#![cfg(unix)]

//! hex's git workflow end to end, through real git hooks and the built
//! `hex-git`, against a bare remote and stand-in `gh` / `az` CLIs. Nothing
//! here reaches a real host, and the user's own git config is left out.

use std::{
    path::{Path, PathBuf},
    process::{Command, Output},
};

struct Env {
    _tmp: tempfile::TempDir,
    root: PathBuf,
    repo: PathBuf,
    remote: PathBuf,
    config: PathBuf,
    state: PathBuf,
    bin: PathBuf,
}

const BIN: &str = env!("CARGO_BIN_EXE_hex-git");

impl Env {
    fn new(remote_url: Option<&str>) -> Self {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        let (repo, remote, config, state, bin) = (
            root.join("repo"),
            root.join("remote.git"),
            root.join("config"),
            root.join("state"),
            root.join("bin"),
        );
        for d in [&repo, &config, &state, &bin] {
            std::fs::create_dir_all(d).unwrap();
        }
        let env = Self {
            _tmp: tmp,
            root,
            repo,
            remote,
            config,
            state,
            bin,
        };
        env.git_in(
            &env.root,
            &[
                "init",
                "--quiet",
                "--bare",
                "--template=",
                "-b",
                "main",
                "remote.git",
            ],
        );
        env.git(&["init", "--quiet", "--template=", "-b", "main"]);
        env.git(&["config", "user.name", "Test"]);
        env.git(&["config", "user.email", "test@example.com"]);
        env.git(&["config", "commit.gpgsign", "false"]);
        let url = remote_url
            .map(str::to_owned)
            .unwrap_or_else(|| env.remote.to_string_lossy().into_owned());
        env.git(&["remote", "add", "origin", &url]);
        if remote_url.is_some() {
            // Pushes still go to the local bare repo.
            env.git(&[
                "config",
                "remote.origin.pushurl",
                &env.remote.to_string_lossy(),
            ]);
            env.git(&[
                "config",
                &format!("url.{}.insteadOf", env.remote.display()),
                &url,
            ]);
        }
        std::fs::write(env.repo.join("README.md"), "hi\n").unwrap();
        env.git(&["add", "README.md"]);
        env.git(&["commit", "--quiet", "-m", "chore: start"]);
        env.git(&["push", "--quiet", "origin", "main"]);
        env.git(&["remote", "set-head", "origin", "main"]);
        env.git(&["switch", "--quiet", "-c", "feat/x"]);
        env
    }

    fn cmd(&self, program: &str, dir: &Path) -> Command {
        let mut c = Command::new(program);
        c.current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("HEX_CONFIG_DIR", &self.config)
            .env("HEX_STATE_DIR", &self.state)
            .env_remove("HEX_SESSION_ID")
            .env_remove("HEX_COAUTHOR")
            .env(
                "PATH",
                format!(
                    "{}:{}",
                    self.bin.display(),
                    std::env::var("PATH").unwrap_or_default()
                ),
            );
        c
    }

    fn git_in(&self, dir: &Path, args: &[&str]) -> Output {
        let out = self.cmd("git", dir).args(args).output().unwrap();
        assert!(out.status.success(), "git {args:?}: {}", text(&out));
        out
    }

    fn git(&self, args: &[&str]) -> Output {
        self.git_in(&self.repo, args)
    }

    fn try_git(&self, args: &[&str]) -> Output {
        self.cmd("git", &self.repo).args(args).output().unwrap()
    }

    fn hex_git(&self, args: &[&str], stdin: &str) -> Output {
        use std::io::Write;
        let mut child = self
            .cmd(BIN, &self.repo)
            .args(args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(stdin.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    }

    fn settings(&self, toml: &str) {
        std::fs::write(self.config.join("git.toml"), toml).unwrap();
    }

    /// A stand-in CLI: logs its arguments (one per line, then `--`) and
    /// prints `answer` for calls whose arguments contain `when`.
    fn fake(&self, name: &str, answers: &[(&str, &str)]) {
        let log = self.root.join(format!("{name}.log"));
        let mut script = format!(
            "#!/bin/sh\nfor a in \"$@\"; do printf '%s\\n' \"$a\" >> '{}'; done\necho -- >> '{}'\ncase \"$*\" in\n",
            log.display(),
            log.display()
        );
        for (when, answer) in answers {
            script.push_str(&format!("  *'{when}'*) cat <<'EOF'\n{answer}\nEOF\n  ;;\n"));
        }
        script.push_str("esac\n");
        let path = self.bin.join(name);
        std::fs::write(&path, script).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    fn log(&self, name: &str) -> String {
        std::fs::read_to_string(self.root.join(format!("{name}.log"))).unwrap_or_default()
    }

    fn commit(&self, file: &str, message: &str) -> Output {
        std::fs::write(self.repo.join(file), format!("{file}\n")).unwrap();
        self.git(&["add", file]);
        self.try_git(&["commit", "-m", message])
    }

    fn remote_has(&self, branch: &str) -> Option<String> {
        let out = self
            .cmd("git", &self.remote)
            .args([
                "rev-parse",
                "--verify",
                "--quiet",
                &format!("refs/heads/{branch}"),
            ])
            .output()
            .unwrap();
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
    }

    fn head(&self) -> String {
        String::from_utf8_lossy(&self.git(&["rev-parse", "HEAD"]).stdout)
            .trim()
            .to_owned()
    }
}

fn text(out: &Output) -> String {
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

#[cfg(unix)]
#[test]
fn hooks_check_commit_and_push_quietly() {
    if !hex_git::git::has_config_hooks() {
        eprintln!("skipped: git is older than 2.54");
        return;
    }
    let env = Env::new(None);
    env.settings(
        r#"
        [[checks]]
        name = "no TODOs"
        run = "! git grep -q TODO -- '*.txt'"
        when = "commit"
        "#,
    );
    let out = env.hex_git(&["enable"], "");
    assert!(out.status.success(), "{}", text(&out));
    assert!(text(&out).contains("hex: git workflow on"));

    // A good commit: checks pass, it's pushed, one line each.
    let out = env.commit("a.txt", "feat: add a");
    assert!(out.status.success(), "{}", text(&out));
    let said = text(&out);
    assert!(said.contains("hex: 1 check passed"), "{said}");
    assert!(said.contains("hex: pushed feat/x"), "{said}");
    assert_eq!(env.remote_has("feat/x").unwrap(), env.head());

    // A bad message is refused, saying why.
    let out = env.commit("b.txt", "added b");
    assert!(!out.status.success());
    assert!(
        text(&out).contains("hex: commit message: the subject should start with a type"),
        "{}",
        text(&out)
    );

    // A failing check stops the commit and says what failed.
    std::fs::write(env.repo.join("c.txt"), "TODO\n").unwrap();
    env.git(&["add", "c.txt"]);
    let out = env.try_git(&["commit", "-m", "feat: add c"]);
    assert!(!out.status.success());
    let said = text(&out);
    assert!(
        said.contains("hex: 1 of 1 checks failed\n✗ no TODOs"),
        "{said}"
    );
    assert!(said.contains("full log:"), "{said}");
    env.git(&["reset", "--quiet", "--hard"]);

    // The co-author line comes from the session.
    std::fs::write(env.repo.join("d.txt"), "d\n").unwrap();
    env.git(&["add", "d.txt"]);
    let out = env
        .cmd("git", &env.repo)
        .env("HEX_COAUTHOR", "Codex <noreply@openai.com>")
        .args(["commit", "-m", "feat: add d"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out));
    let msg = String::from_utf8_lossy(&env.git(&["log", "-1", "--format=%B"]).stdout).into_owned();
    assert!(
        msg.contains("Co-Authored-By: Codex <noreply@openai.com>"),
        "{msg}"
    );

    // Protected branches refuse commits.
    env.git(&["switch", "--quiet", "main"]);
    let out = env.commit("e.txt", "feat: on main");
    assert!(!out.status.success());
    assert!(
        text(&out).contains("hex: main is protected here"),
        "{}",
        text(&out)
    );
    env.git(&["reset", "--quiet", "--hard"]);
    env.git(&["switch", "--quiet", "feat/x"]);

    // Failures reach hexd through the events file.
    let events = std::fs::read_to_string(env.state.join("git-events.jsonl")).unwrap();
    assert!(events.contains("\"step\":\"commit-msg\""), "{events}");
    assert!(events.contains("\"step\":\"pre-commit\""), "{events}");

    // Off again: no more hex output.
    let out = env.hex_git(&["disable"], "");
    assert!(out.status.success());
    let out = env.commit("f.txt", "not conventional");
    assert!(out.status.success(), "{}", text(&out));
    assert!(!text(&out).contains("hex:"), "{}", text(&out));
}

#[cfg(unix)]
#[test]
fn push_checks_stop_a_push_and_say_so() {
    if !hex_git::git::has_config_hooks() {
        eprintln!("skipped: git is older than 2.54");
        return;
    }
    let env = Env::new(None);
    env.settings(
        r#"
        [[checks]]
        name = "no FIXMEs"
        run = "! grep -rq FIXME --include='*.txt' ."
        when = "push"
        "#,
    );
    env.hex_git(&["enable"], "");
    std::fs::write(env.repo.join("a.txt"), "FIXME\n").unwrap();
    env.git(&["add", "a.txt"]);
    let out = env.try_git(&["commit", "-m", "feat: add a"]);
    assert!(out.status.success(), "the commit stands");
    let said = text(&out);
    assert!(said.contains("hex: push failed"), "{said}");
    assert!(said.contains("✗ no FIXMEs"), "{said}");
    assert!(env.remote_has("feat/x").is_none());
}

const GH_PR: &str = "https://github.com/acme/app/pull/7";

#[cfg(unix)]
#[test]
fn hex_git_pr_opens_one_draft_then_updates_it() {
    if !hex_git::git::has_config_hooks() {
        eprintln!("skipped: git is older than 2.54");
        return;
    }
    let env = Env::new(Some("https://github.com/acme/app.git"));
    env.hex_git(&["enable"], "");
    // The repo's template, on the target branch.
    env.git(&["switch", "--quiet", "main"]);
    std::fs::create_dir_all(env.repo.join(".github")).unwrap();
    std::fs::write(
        env.repo.join(".github/pull_request_template.md"),
        "## Description\n<!-- what and why -->\n\n## Testing\n",
    )
    .unwrap();
    env.git(&["add", ".github"]);
    env.git(&[
        "-c",
        "hex.workflow=false",
        "commit",
        "--quiet",
        "-m",
        "chore: template",
    ]);
    env.git(&["push", "--quiet", "origin", "main"]);
    env.git(&["switch", "--quiet", "feat/x"]);
    env.git(&["rebase", "--quiet", "main"]);
    env.commit("a.txt", "feat: add a");

    // No PR yet: list answers [], create answers the URL.
    env.fake("gh", &[("pr list", "[]"), ("pr create", GH_PR)]);
    let out = env.hex_git(&["pr"], "Adds a.\n\n## Testing\nRan it.");
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(
        text(&out).trim(),
        format!("hex: opened draft PR #7 {GH_PR}")
    );
    let log = env.log("gh");
    assert!(
        log.contains("--repo\nacme/app\n--head\nfeat/x\n--base\nmain"),
        "{log}"
    );
    assert!(log.contains("--draft"), "{log}");
    assert!(log.contains("--title\nfeat: add a"), "{log}");

    // Now one exists: it's updated, keeping what's outside hex's part.
    let body = "Reviewer note.\\n\\n<!-- hex -->\\nold\\n<!-- /hex -->";
    env.fake(
        "gh",
        &[(
            "pr list",
            &format!("[{{\"number\":7,\"url\":\"{GH_PR}\",\"body\":\"{body}\"}}]"),
        )],
    );
    env.commit("b.txt", "fix: b");
    let out = env.hex_git(&["pr"], "");
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(text(&out).trim(), format!("hex: updated PR #7 {GH_PR}"));
    let log = env.log("gh");
    assert!(log.contains("pr\nedit\n7"), "{log}");
}

#[cfg(unix)]
#[test]
fn azure_devops_prs_name_everything_and_link_work_items() {
    if !hex_git::git::has_config_hooks() {
        eprintln!("skipped: git is older than 2.54");
        return;
    }
    let url = "https://acme@dev.azure.com/acme/Infra%20Team/_git/network";
    let env = Env::new(Some(url));
    env.settings(
        r#"
        [profiles.work]
        email = "me@acme.com"
        az_config = "/tmp/hex-test-az-work"
        [[match]]
        remote = "dev.azure.com/acme/**"
        profile = "work"
        "#,
    );
    let out = env.hex_git(&["enable"], "");
    assert!(text(&out).contains("(profile work)"), "{}", text(&out));
    assert_eq!(
        String::from_utf8_lossy(&env.git(&["config", "--local", "user.email"]).stdout).trim(),
        "me@acme.com"
    );
    env.commit("a.txt", "feat: add a for AB#123");
    // The az stand-in logs AZURE_CONFIG_DIR too.
    env.fake(
        "az",
        &[("pr list", "[]"), ("pr create", "{\"pullRequestId\": 55}")],
    );
    let script = std::fs::read_to_string(env.bin.join("az"))
        .unwrap()
        .replacen(
            "#!/bin/sh\n",
            &format!(
                "#!/bin/sh\necho \"AZURE_CONFIG_DIR=$AZURE_CONFIG_DIR\" >> '{}'\n",
                env.root.join("az.log").display()
            ),
            1,
        );
    std::fs::write(env.bin.join("az"), script).unwrap();
    let out = env
        .cmd(BIN, &env.repo)
        .env("AZURE_DEVOPS_EXT_PAT", "should-not-be-used")
        .arg("pr")
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", text(&out));
    assert_eq!(
        text(&out).trim(),
        "hex: opened draft PR #55 https://dev.azure.com/acme/Infra%20Team/_git/network/pullrequest/55"
    );
    let log = env.log("az");
    assert!(
        log.contains("AZURE_CONFIG_DIR=/tmp/hex-test-az-work"),
        "{log}"
    );
    assert!(
        log.contains("--org\nhttps://dev.azure.com/acme\n--project\nInfra Team\n--detect\nfalse"),
        "{log}"
    );
    assert!(
        log.contains("--repository\nnetwork\n--source-branch\nfeat/x\n--target-branch\nmain"),
        "{log}"
    );
    assert!(log.contains("--draft\ntrue"), "{log}");
    assert!(log.contains("--work-items\n123"), "{log}");
}
