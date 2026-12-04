//! `hex-git`: hex's git workflow from the command line.
//!
//! - `hex-git hook <name> [args]`: what the repo's `hook.hex-*` config runs.
//! - `hex-git pr [--base B] [--title T] [--ready] [--no-checks]`: publish
//!   the current branch (checks, push, find or open the PR), with the PR
//!   text on stdin. Prints one line.
//! - `hex-git enable|disable|status [folder]`.

use hex_git::{events, hook, publish, settings::Settings, setup};
use std::io::{IsTerminal, Read};
use std::path::PathBuf;

fn usage() -> ! {
    eprintln!(
        "usage: hex-git hook <name> [args] | pr [--base B] [--title T] [--ready] [--no-checks] | enable|disable|status [folder]"
    );
    std::process::exit(2);
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(cmd) = args.first() else { usage() };
    let code = match cmd.as_str() {
        "hook" => {
            let Some(name) = args.get(1) else { usage() };
            hook::run(name, &args[2..])
        }
        "pr" => pr(&args[1..]),
        "enable" | "disable" | "status" => {
            let dir = args
                .get(1)
                .map(PathBuf::from)
                .unwrap_or_else(|| std::env::current_dir().unwrap_or_default());
            repo(cmd, &dir)
        }
        _ => usage(),
    };
    std::process::exit(code);
}

fn pr(args: &[String]) -> i32 {
    if hook::in_sandbox() {
        eprintln!(
            "hex: publishing runs on the host, not in a sandbox: ask the developer to open the PR from hex"
        );
        return 1;
    }
    let mut req = publish::Request {
        dir: std::env::current_dir().unwrap_or_default(),
        draft: true,
        ..Default::default()
    };
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--base" => {
                i += 1;
                req.base = args.get(i).cloned();
            }
            "--title" => {
                i += 1;
                req.title = args.get(i).cloned();
            }
            "--ready" => req.draft = false,
            "--no-checks" => req.skip_checks = true,
            _ => usage(),
        }
        i += 1;
    }
    if !std::io::stdin().is_terminal() {
        let _ = std::io::stdin().read_to_string(&mut req.prose);
    }
    let settings = Settings::load();
    let result = publish::publish(&req, &settings);
    let root = hex_git::git::Git::at(&req.dir)
        .root()
        .unwrap_or(req.dir.clone());
    let session = std::env::var(hook::ENV_SESSION)
        .ok()
        .filter(|s| !s.is_empty());
    match result {
        Ok(p) => {
            let line = p.line();
            println!("{line}");
            events::record(&events::Event {
                ts: events::now_ms(),
                repo: root,
                step: "publish".into(),
                ok: true,
                summary: line,
                detail: Some(p.pr.url.clone()),
                branch: Some(p.branch.clone()),
                session,
            });
            0
        }
        Err(f) => {
            let first = f.message.lines().next().unwrap_or_default().to_owned();
            if f.message.contains('\n') {
                eprintln!("hex: couldn't publish ({})\n{}", f.stage.label(), f.message);
            } else {
                eprintln!("hex: couldn't publish ({}): {}", f.stage.label(), f.message);
            }
            events::record(&events::Event {
                ts: events::now_ms(),
                repo: root,
                step: "publish".into(),
                ok: false,
                summary: format!("couldn't publish ({}): {first}", f.stage.label()),
                detail: Some(f.message),
                branch: hex_git::git::Git::at(&req.dir).branch(),
                session,
            });
            1
        }
    }
}

fn repo(cmd: &str, dir: &std::path::Path) -> i32 {
    let settings = Settings::load();
    let result = match cmd {
        "enable" => {
            let bin = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("hex-git"));
            setup::enable(dir, &bin, &settings).map(|e| {
                println!(
                    "hex: git workflow on{}",
                    e.profile
                        .map(|p| format!(" (profile {p})"))
                        .unwrap_or_default()
                );
                for m in e.moved {
                    println!("hex: moved the old hook aside: {}", m.display());
                }
                for n in e.notes {
                    println!("hex: {n}");
                }
            })
        }
        "disable" => setup::disable(dir).map(|()| println!("hex: git workflow off")),
        _ => {
            let git = hex_git::git::Git::at(dir);
            println!(
                "workflow: {}",
                if setup::enabled(dir) { "on" } else { "off" }
            );
            println!(
                "profile: {}",
                git.local("hex.profile").unwrap_or_else(|| "none".into())
            );
            for w in hex_git::profile::warnings(&git, &settings) {
                println!("warning: {w}");
            }
            Ok(())
        }
    };
    match result {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("hex: {e:#}");
            1
        }
    }
}
