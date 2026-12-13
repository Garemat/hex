//! End-to-end: run the real hexd binary on a private socket and drive it.

#![cfg(unix)]

use futures::{SinkExt, StreamExt};
use hex_protocol::{
    AgentState, ClientMsg, DaemonMsg, Layout, SessionId, SpawnRequest, Tab, Workspace, transport,
};
use std::{process::Stdio, time::Duration};
use tokio::time::timeout;

/// A deterministic test spell: read one line, echo it back, then `cat` until EOF.
const SPELLS: &str = r#"
[spells.echo]
cmd = "/bin/sh"
args = ["-c", "read line; echo got-$line; exec cat"]

# Speaks OSC 7501 like Claude Code: probe, wait for the 10-byte answer, report.
[spells.osc]
cmd = "/bin/sh"
args = ["-c", "stty raw -echo; printf '\\033]7501;?\\007'; head -c 10 >/dev/null; printf '\\033]7501;state=blocked:app=t:kind=permission:msg=QmFzaA==\\033\\\\'; exec cat"]

# An agent with no state reporting: works, then asks and waits.
# Waits a moment first, so its Working update can't arrive before Spawned.
[spells.ask]
cmd = "/bin/sh"
args = ["-c", "sleep 0.5; for i in 1 2 3 4 5 6 7 8 9 10; do echo thinking $i; sleep 0.1; done; printf 'Apply these changes? (y/n) '; exec cat"]
idle_after_ms = 400

# A quiet Claude Code stand-in that goes idle (for handovers).
[spells.idleclaude]
cmd = "/bin/sh"
args = ["-c", "echo ready; exec cat"]
tool = "claude"
adapter = "activity"
idle_after_ms = 300
resume = "none"

# A Claude Code stand-in that stops at its session limit.
[spells.limitclaude]
cmd = "/bin/sh"
args = ["-c", "echo working; sleep 0.3; printf '  You\\047ve hit your session limit \\302\\267 resets 3:45pm\\n> '; exec cat"]
tool = "claude"
adapter = "activity"
idle_after_ms = 300
resume = "none"

# For a Docker sandbox (a stand-in sbx runs it here): shows what it gets.
[spells.boxed]
cmd = "/bin/sh"
args = ["-c", "echo in:$HEX_SANDBOX:${HEX_SOCKET:-nosock}:${GH_TOKEN:-nogh}:$(stty size):${OPENAI_API_KEY:-nokey}:${OPENAI_BASE_URL:-nourl}; exec cat"]
endpoint = { url = "https://agent.example.test/v1", key_cmd = "printf sk-boxed; printf -- -test" }

# Live in a real sandbox: what git lets it do there.
[spells.livebox]
cmd = "/bin/sh"
args = ["-c", "echo x >> .git/config 2>/dev/null && echo config:written || echo config:readonly; ls -A \"$(git rev-parse --git-common-dir)/hooks\" | wc -l | sed 's/^/hooks:/'; echo boxed > boxed.txt; git add boxed.txt; git -c user.email=b@b -c user.name=b commit -qm boxed && echo commit:ok; echo done:boxed; exec cat"]

# Live in Docker's cloud: commits on the branch it was given.
[spells.livecloud]
cmd = "/bin/sh"
args = ["-c", "git --no-pager log -1 --format=had:%s; echo cloud > cloud.txt; git add cloud.txt; git commit -qm 'from the cloud' && echo commit:ok; echo done:cloud; exec cat"]

# Live in Docker's cloud: says it's up, then waits (paused when idle).
[spells.livepause]
cmd = "/bin/sh"
args = ["-c", "echo up:cloud; exec cat"]

# Live: the real Claude Code, from its sandbox kit.
[spells.liveclaude]
cmd = "claude"

# Stands in for Claude Code: shows the conversation args hexd passes.
[spells.argv]
cmd = "/bin/sh"
args = ["-c", "echo args:$*; exec cat", "sh"]
resume = "claude"
"#;

struct Daemon {
    child: std::process::Child,
    addr: String,
    dir: Option<tempfile::TempDir>,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Daemon {
    /// Stop hexd and start a fresh one on the same config and state.
    async fn restart(mut self) -> Daemon {
        let _ = self.child.kill();
        let _ = self.child.wait();
        start_in(self.dir.take().unwrap()).await
    }
}

async fn start() -> Daemon {
    start_in(tempfile::tempdir().unwrap()).await
}

async fn start_in(dir: tempfile::TempDir) -> Daemon {
    start_with(dir, false).await
}

/// `real_claude`: let Claude Code use the user's own config and login
/// (and PATH), instead of an empty one.
async fn start_with(dir: tempfile::TempDir, real_claude: bool) -> Daemon {
    std::fs::create_dir_all(dir.path().join("hex")).unwrap();
    // A stand-in for Claude Code: a script called `claude` that shows its
    // arguments (teams are worked out from the program's name).
    let bin = dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let fake = bin.join("claude");
    std::fs::write(
        &fake,
        "#!/bin/sh\nprintf 'args:'; printf '[%s]' \"$@\"; echo; exec cat\n",
    )
    .unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    // And for Codex as a second-pass reviewer: note the arguments, hand the
    // review back with save_review over hex's MCP server, then wait.
    let codex = bin.join("codex");
    std::fs::write(
        &codex,
        concat!(
            "#!/bin/sh\necho \"$@\" >> \"$(dirname \"$0\")/codex-calls\"\n",
            "hexd=''\nfor a in \"$@\"; do case \"$a\" in mcp_servers.hex.command=*) hexd=$(echo \"${a#*=}\" | tr -d '\"');; esac; done\n",
            "echo reviewing...\n",
            "review=$(cat \"$(dirname \"$0\")/codex-review\" 2>/dev/null || echo 'Finding: no rollback plan.')\n",
            "printf '{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"tools/call\",\"params\":{\"name\":\"save_review\",\"arguments\":{\"review\":\"%s\"}}}\\n' \"$review\" | \"$hexd\" mcp --review\n",
            "sleep 30\n",
        ),
    )
    .unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    // With the real tools, Codex is the real one (and its default model).
    let spells = if real_claude {
        format!(
            "{SPELLS}\n[spells.fakeclaude]\ncmd = {:?}\nresume = \"none\"\n",
            fake.to_string_lossy(),
        )
    } else {
        format!(
            "{SPELLS}\n[spells.fakeclaude]\ncmd = {:?}\nresume = \"none\"\n\n[spells.codex]\ncmd = {:?}\nresume = \"none\"\n",
            fake.to_string_lossy(),
            codex.to_string_lossy()
        )
    };
    std::fs::write(
        dir.path().join("hex/settings.toml"),
        "[planning.second_pass]\nwhen = \"always\"\n",
    )
    .unwrap();
    if !real_claude {
        std::fs::write(
            dir.path().join("hex/agents.toml"),
        "[agents.second-opinion]\ndescription = \"Reviews plans\"\nprompt = \"Find what it gets wrong.\"\nruns_on = \"other\"\nmodels = { codex = \"gpt-test\" }\n",
        )
        .unwrap();
    }
    std::fs::write(dir.path().join("hex/spells.toml"), spells).unwrap();
    let addr = dir.path().join("hexd.sock").to_string_lossy().into_owned();

    // hex's git workflow: hooks run a stub (publishing doesn't need them),
    // and `gh` is a stand-in that only `gitbin` holds.
    let gitbin = dir.path().join("gitbin");
    std::fs::create_dir_all(&gitbin).unwrap();
    let stub = bin.join("hex-git");
    std::fs::write(&stub, "#!/bin/sh\nexit 0\n").unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    // A stand-in for Docker Sandboxes' sbx: notes each call (and a secret
    // given on stdin), and runs `exec` here.
    let sbx = bin.join("sbx");
    std::fs::write(
        &sbx,
        r#"#!/bin/sh
d=$(dirname "$0")
echo "$@" >> "$d/sbx-calls"
[ -n "$SBX_KIT_BUILDER" ] && echo "env SBX_KIT_BUILDER=$SBX_KIT_BUILDER" >> "$d/sbx-calls"
case "$1" in
  ls) cat "$d/sbx-ls" 2>/dev/null || echo '[]';;
  secret) cat > "$d/sbx-secret";;
  kit)
    if [ "$2" = verify ]; then
      if [ -e "$d/sbx-kit-unsigned" ]; then echo '{"verified":false,"error":"kit is not signed"}'; exit 1; fi
      echo '{"verified":true}'
    fi
    if [ "$2" = inspect ]; then
      echo '{"kind":"mixin","displayName":"Acme devbox","permissions":{"network":{"allow":["git.acme.test:443"]}},"agentInstructions":{"content":"Acme tools are in /opt/acme."}}'
    fi;;
  policy)
    if [ "$2" = approval ] && [ "$3" = ls ]; then cat "$d/sbx-approvals" 2>/dev/null || echo '[]'; fi
    if [ "$2" = approval ] && [ "$3" = respond ]; then rm -f "$d/sbx-approvals"; fi;;
  exec)
    # A VM: none of this machine's variables.
    for v in $(env | cut -d= -f1); do case "$v" in PATH|HOME) ;; *) unset "$v" 2>/dev/null;; esac; done
    # The kit's agent is the stand-in here, never the real one.
    PATH="$d:$PATH"
    shift
    while [ $# -gt 0 ]; do case "$1" in -it) shift;; -w) shift 2;; -e) export "$2"; shift 2;; *) break;; esac; done
    shift; exec "$@";;
esac
"#,
    )
    .unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&sbx, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let mut cmd = std::process::Command::new(env!("CARGO_BIN_EXE_hexd"));
    // HEX_LIVE_SBX: the real one (live tests).
    if std::env::var_os("HEX_LIVE_SBX").is_none() {
        cmd.env("HEX_SBX", &sbx);
    }
    cmd.env("HEX_GIT_BIN", &stub).env(
        "PATH",
        format!(
            "{}:{}",
            gitbin.display(),
            std::env::var("PATH").unwrap_or_default()
        ),
    );
    // Run inside a hex session, the test would inherit that session's id,
    // and hexd (which forgets a session's id and socket at startup) would
    // then ignore the socket given here and go for the real one.
    cmd.env_remove(hex_protocol::ENV_SESSION_ID);
    cmd.env("HEX_SOCKET", &addr)
        .env("HEX_PLAN_LIMITS", "0")
        .env("HEX_CONFIG_DIR", dir.path().join("hex"))
        .env("HEX_STATE_DIR", dir.path().join("state"));
    if !real_claude {
        cmd.env("HEX_LOGIN_ENV", "0")
            .env("CLAUDE_CONFIG_DIR", dir.path().join("claude"))
            .env("CODEX_HOME", dir.path().join("codex"));
    }
    #[allow(clippy::zombie_processes)] // reaped in Drop
    let child = cmd
        .stdout(Stdio::null())
        .stderr(if std::env::var_os("HEXD_TEST_LOG").is_some() {
            Stdio::inherit()
        } else {
            Stdio::null()
        })
        .spawn()
        .unwrap();
    for _ in 0..100 {
        if transport::connect_to(&addr).await.is_ok() {
            return Daemon {
                child,
                addr,
                dir: Some(dir),
            };
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("hexd did not start");
}

async fn send(w: &mut transport::Writer, msg: ClientMsg) {
    w.send(transport::encode(&msg).unwrap()).await.unwrap();
}

/// Read messages until `pred` matches one, or fail after 30s. A message that
/// is coming arrives in milliseconds; the limit is long because shared macOS
/// CI runners sometimes stall for several seconds, and a pass costs nothing.
#[track_caller]
fn expect<'a, T: 'a>(
    r: &'a mut transport::Reader,
    mut pred: impl FnMut(DaemonMsg) -> Option<T> + 'a,
) -> impl std::future::Future<Output = T> + 'a {
    // Where it was called from, and what arrived instead, for a timeout.
    let caller = std::panic::Location::caller();
    async move {
        let mut seen: Vec<String> = Vec::new();
        let got = timeout(Duration::from_secs(30), async {
            loop {
                let frame = r.next().await.expect("daemon closed").unwrap();
                let msg: DaemonMsg = transport::decode(&frame).unwrap();
                let text = format!("{msg:?}");
                if let Some(t) = pred(msg) {
                    return t;
                }
                seen.push(text.chars().take(240).collect());
            }
        })
        .await;
        match got {
            Ok(t) => t,
            Err(_) => {
                let last = seen.len().saturating_sub(12);
                panic!(
                    "timed out waiting for a daemon message (expect at {caller}); the last of {} that came instead:\n{}",
                    seen.len(),
                    seen[last..].join("\n")
                )
            }
        }
    }
}

/// Wait until the accumulated output of `session` contains `needle`.
async fn expect_output(r: &mut transport::Reader, session: SessionId, needle: &str) {
    let mut seen = Vec::new();
    expect(r, |m| match m {
        DaemonMsg::Output { session: s, data } if s == session => {
            seen.extend(data);
            String::from_utf8_lossy(&seen)
                .contains(needle)
                .then_some(())
        }
        _ => None,
    })
    .await
}

#[tokio::test]
async fn spawn_io_hooks_and_reattach() {
    let d = start().await;
    let (mut r, mut w) = transport::connect_to(&d.addr).await.unwrap();

    send(
        &mut w,
        ClientMsg::Spawn {
            req: 7,
            spawn: SpawnRequest {
                spell: "echo".into(),
                cwd: None,
                cols: 80,
                rows: 24,
                ..SpawnRequest::default()
            },
        },
    )
    .await;
    let info = expect(&mut r, |m| match m {
        DaemonMsg::Spawned { req: 7, session } => Some(session),
        DaemonMsg::Error { message, .. } => panic!("{message}"),
        _ => None,
    })
    .await;
    // A non-Claude command gets its state guessed from output.
    assert_eq!(info.state, AgentState::Starting);
    let id = info.id;

    // Input reaches the process and its output streams back.
    send(&mut w, ClientMsg::Attach { session: id }).await;
    send(
        &mut w,
        ClientMsg::Input {
            session: id,
            data: b"hex42\n".to_vec(),
        },
    )
    .await;
    expect_output(&mut r, id, "got-hex42").await;

    // A hook payload updates state and is broadcast.
    let payload =
        r#"{"hook_event_name":"PermissionRequest","tool_name":"Bash","session_id":"abc"}"#;
    send(
        &mut w,
        ClientMsg::Hook {
            session: id,
            payload: payload.into(),
        },
    )
    .await;
    // Other updates (output, activity) can come first; wait for the hook's.
    let updated = expect(&mut r, |m| match m {
        DaemonMsg::SessionUpdated { session }
            if session.id == id && matches!(session.state, AgentState::NeedsAttention { .. }) =>
        {
            Some(session)
        }
        _ => None,
    })
    .await;
    assert_eq!(updated.agent_session_id.as_deref(), Some("abc"));

    // A new client (e.g. a restarted GUI) sees the session and gets scrollback.
    drop((r, w));
    let (mut r, mut w) = transport::connect_to(&d.addr).await.unwrap();
    send(&mut w, ClientMsg::ListSessions).await;
    let sessions = expect(&mut r, |m| match m {
        DaemonMsg::Sessions { sessions } => Some(sessions),
        _ => None,
    })
    .await;
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].id, id);
    send(&mut w, ClientMsg::Attach { session: id }).await;
    expect_output(&mut r, id, "got-hex42").await;

    // EOF ends `cat`; the session reports exit, then Kill removes it.
    send(
        &mut w,
        ClientMsg::Input {
            session: id,
            data: vec![4],
        },
    )
    .await;
    expect(&mut r, |m| match m {
        DaemonMsg::SessionUpdated { session } => {
            matches!(session.state, AgentState::Exited { code: Some(0) }).then_some(())
        }
        _ => None,
    })
    .await;
    send(&mut w, ClientMsg::Kill { session: id }).await;
    expect(&mut r, |m| {
        matches!(m, DaemonMsg::SessionRemoved { .. }).then_some(())
    })
    .await;
}

#[tokio::test]
async fn workspace_is_shared_and_persisted() {
    let d = start().await;
    let (mut r1, mut w1) = transport::connect_to(&d.addr).await.unwrap();
    let (mut r2, mut w2) = transport::connect_to(&d.addr).await.unwrap();

    send(&mut w1, ClientMsg::GetWorkspace).await;
    let empty = expect(&mut r1, |m| match m {
        DaemonMsg::Workspace {
            workspace,
            origin: None,
        } => Some(workspace),
        _ => None,
    })
    .await;
    assert_eq!(empty, Workspace::default());

    // Make sure client 2 is subscribed before the change goes out.
    send(&mut w2, ClientMsg::ListSpells).await;
    expect(&mut r2, |m| {
        matches!(m, DaemonMsg::Spells { .. }).then_some(())
    })
    .await;

    let ws = Workspace {
        tabs: vec![Tab {
            id: "t1".into(),
            name: "hex + side projects".into(),
            layout: Some(Layout::Pane {
                id: "p1".into(),
                session: None,
                doc: None,
                work: None,
            }),
            focused: Some("p1".into()),
        }],
        active: 0,
    };
    send(
        &mut w1,
        ClientMsg::SetWorkspace {
            workspace: ws.clone(),
            origin: "gui-1".into(),
        },
    )
    .await;
    let (seen, origin) = expect(&mut r2, |m| match m {
        DaemonMsg::Workspace { workspace, origin } => Some((workspace, origin)),
        _ => None,
    })
    .await;
    assert_eq!(seen, ws);
    assert_eq!(origin.as_deref(), Some("gui-1"));

    drop((r1, w1, r2, w2));
    let d = d.restart().await;
    let (mut r, mut w) = transport::connect_to(&d.addr).await.unwrap();
    send(&mut w, ClientMsg::GetWorkspace).await;
    let back = expect(&mut r, |m| match m {
        DaemonMsg::Workspace { workspace, .. } => Some(workspace),
        _ => None,
    })
    .await;
    assert_eq!(back, ws);
}

#[tokio::test]
async fn program_status_osc_drives_state() {
    let d = start().await;
    let (mut r, mut w) = transport::connect_to(&d.addr).await.unwrap();
    send(
        &mut w,
        ClientMsg::Spawn {
            req: 1,
            spawn: SpawnRequest {
                spell: "osc".into(),
                cwd: None,
                cols: 80,
                rows: 24,
                ..SpawnRequest::default()
            },
        },
    )
    .await;
    let id = expect(&mut r, |m| match m {
        DaemonMsg::Spawned { req: 1, session } => Some(session.id),
        DaemonMsg::Error { message, .. } => panic!("{message}"),
        _ => None,
    })
    .await;
    // Only reached if hexd answered the probe (head -c 10 waits for it).
    let state = expect(&mut r, |m| match m {
        DaemonMsg::SessionUpdated { session } if session.id == id => {
            matches!(session.state, AgentState::NeedsAttention { .. }).then_some(session.state)
        }
        _ => None,
    })
    .await;
    assert_eq!(
        state,
        AgentState::NeedsAttention {
            reason: Some("Bash".into())
        }
    );
}

async fn spawn(
    r: &mut transport::Reader,
    w: &mut transport::Writer,
    req: u64,
    spell: &str,
    cwd: &std::path::Path,
) -> SessionId {
    send(
        w,
        ClientMsg::Spawn {
            req,
            spawn: SpawnRequest {
                spell: spell.into(),
                cwd: Some(cwd.to_path_buf()),
                cols: 80,
                rows: 24,
                ..SpawnRequest::default()
            },
        },
    )
    .await;
    expect(r, |m| match m {
        DaemonMsg::Spawned { req: q, session } if q == req => Some(session.id),
        DaemonMsg::Error { message, .. } => panic!("{message}"),
        _ => None,
    })
    .await
}

/// A saved session whose folder isn't there at start (an unmounted disk, say)
/// isn't forgotten: it stays in the manifest and comes back at a later start.
#[tokio::test]
async fn a_session_that_cant_come_back_yet_is_kept() {
    let d = start().await;
    let root = d.dir.as_ref().unwrap().path().to_path_buf();
    let work = root.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let (mut r, mut w) = transport::connect_to(&d.addr).await.unwrap();
    let id = spawn(&mut r, &mut w, 1, "echo", &work).await;
    let manifest = root.join("state/sessions.json");
    for _ in 0..50 {
        if std::fs::read_to_string(&manifest)
            .unwrap_or_default()
            .contains(&id.to_string())
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    drop((r, w));

    // Its folder is gone when hexd starts: no session, but it is still saved.
    let moved = root.join("work-away");
    std::fs::rename(&work, &moved).unwrap();
    let d = d.restart().await;
    let (mut r, mut w) = transport::connect_to(&d.addr).await.unwrap();
    send(&mut w, ClientMsg::ListSessions).await;
    let sessions = expect(&mut r, |m| match m {
        DaemonMsg::Sessions { sessions } => Some(sessions),
        _ => None,
    })
    .await;
    assert!(sessions.is_empty());
    assert!(
        std::fs::read_to_string(&manifest)
            .unwrap()
            .contains(&id.to_string()),
        "the session was dropped from the manifest"
    );

    // The folder is back at the next start: the session comes back.
    drop((r, w));
    std::fs::rename(&moved, &work).unwrap();
    let d = d.restart().await;
    let (mut r, mut w) = transport::connect_to(&d.addr).await.unwrap();
    send(&mut w, ClientMsg::ListSessions).await;
    let sessions = expect(&mut r, |m| match m {
        DaemonMsg::Sessions { sessions } => Some(sessions),
        _ => None,
    })
    .await;
    assert_eq!(sessions.iter().map(|s| s.id).collect::<Vec<_>>(), [id]);
    drop(d);
}

#[tokio::test]
async fn sessions_come_back_after_a_restart() {
    let d = start().await;
    let root = d.dir.as_ref().unwrap().path().to_path_buf();
    let work = root.join("work");
    std::fs::create_dir_all(&work).unwrap();
    let (mut r, mut w) = transport::connect_to(&d.addr).await.unwrap();

    // A new Claude-style session is told its conversation id: the session id.
    let agent = spawn(&mut r, &mut w, 1, "argv", &work).await;
    send(&mut w, ClientMsg::Attach { session: agent }).await;
    expect_output(&mut r, agent, &format!("args:--session-id {agent}")).await;
    let shell = spawn(&mut r, &mut w, 2, "echo", &work).await;

    // Pretend Claude wrote that conversation's transcript (in its own folder naming).
    let key: String = work
        .canonicalize()
        .unwrap()
        .to_string_lossy()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let transcripts = root.join("claude/projects").join(key);
    std::fs::create_dir_all(&transcripts).unwrap();
    std::fs::write(transcripts.join(format!("{agent}.jsonl")), "{}\n").unwrap();

    // Wait for both to reach the manifest, then restart hexd.
    let manifest = root.join("state/sessions.json");
    for _ in 0..50 {
        let text = std::fs::read_to_string(&manifest).unwrap_or_default();
        if text.contains(&agent.to_string()) && text.contains(&shell.to_string()) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    drop((r, w));
    let d = d.restart().await;
    let (mut r, mut w) = transport::connect_to(&d.addr).await.unwrap();

    // Same ids, same folder; the agent resumes its conversation.
    send(&mut w, ClientMsg::ListSessions).await;
    let sessions = expect(&mut r, |m| match m {
        DaemonMsg::Sessions { sessions } => Some(sessions),
        _ => None,
    })
    .await;
    let mut ids: Vec<_> = sessions.iter().map(|s| s.id).collect();
    ids.sort_by_key(|id| id.to_string());
    let mut want = vec![agent, shell];
    want.sort_by_key(|id| id.to_string());
    assert_eq!(ids, want);
    assert!(
        sessions
            .iter()
            .all(|s| s.cwd.as_deref() == Some(work.as_path()))
    );
    send(&mut w, ClientMsg::Attach { session: agent }).await;
    expect_output(&mut r, agent, &format!("args:--resume {agent}")).await;

    // A session that exits on its own stays gone after the next restart.
    send(&mut w, ClientMsg::Attach { session: shell }).await;
    send(
        &mut w,
        ClientMsg::Input {
            session: shell,
            data: b"x\n".to_vec(),
        },
    )
    .await;
    expect_output(&mut r, shell, "got-x").await;
    send(
        &mut w,
        ClientMsg::Input {
            session: shell,
            data: vec![4],
        },
    )
    .await;
    for _ in 0..80 {
        let text = std::fs::read_to_string(&manifest).unwrap_or_default();
        if !text.contains(&shell.to_string()) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    drop((r, w));
    let d = d.restart().await;
    let (mut r, mut w) = transport::connect_to(&d.addr).await.unwrap();
    send(&mut w, ClientMsg::ListSessions).await;
    let sessions = expect(&mut r, |m| match m {
        DaemonMsg::Sessions { sessions } => Some(sessions),
        _ => None,
    })
    .await;
    assert_eq!(sessions.iter().map(|s| s.id).collect::<Vec<_>>(), [agent]);
}

#[tokio::test]
async fn search_finds_text_across_sessions() {
    let d = start().await;
    let dir = d.dir.as_ref().unwrap().path().to_path_buf();
    let (mut r, mut w) = transport::connect_to(&d.addr).await.unwrap();
    let a = spawn(&mut r, &mut w, 1, "echo", &dir).await;
    let b = spawn(&mut r, &mut w, 2, "echo", &dir).await;
    for (id, word) in [(a, "lunachron-alpha"), (b, "Lunachron-beta")] {
        send(&mut w, ClientMsg::Attach { session: id }).await;
        send(
            &mut w,
            ClientMsg::Input {
                session: id,
                data: format!("{word}\n").into_bytes(),
            },
        )
        .await;
        expect_output(&mut r, id, &format!("got-{word}")).await;
    }

    send(
        &mut w,
        ClientMsg::Search {
            req: 9,
            query: "LUNACHRON".into(),
            limit: 50,
            sources: vec![],
            sessions: vec![],
        },
    )
    .await;
    let hits = expect(&mut r, |m| match m {
        DaemonMsg::SearchResults { req: 9, hits } => Some(hits),
        _ => None,
    })
    .await;
    let found = |id: SessionId, text: &str| {
        hits.iter()
            .any(|h| h.session == id && h.text.contains(text))
    };
    assert!(found(a, "got-lunachron-alpha"), "{hits:?}");
    assert!(found(b, "got-Lunachron-beta"), "{hits:?}");
}

#[tokio::test]
async fn quiet_agents_are_idle_or_waiting_on_you() {
    let d = start().await;
    let dir = d.dir.as_ref().unwrap().path().to_path_buf();
    let (mut r, mut w) = transport::connect_to(&d.addr).await.unwrap();
    let id = spawn(&mut r, &mut w, 1, "ask", &dir).await;
    let mut seen = Vec::new();
    let reason = expect(&mut r, |m| match m {
        DaemonMsg::SessionUpdated { session } if session.id == id => {
            seen.push(session.state.clone());
            match session.state {
                AgentState::NeedsAttention { reason } => reason,
                _ => None,
            }
        }
        _ => None,
    })
    .await;
    assert!(reason.contains("Apply these changes?"), "{reason}");
    assert!(seen.contains(&AgentState::Working), "{seen:?}");
}

/// The assistant's Claude Code provider, for real: hexd runs `claude -p`,
/// which reads sessions through `hexd mcp`. Needs Claude Code installed and
/// logged in, and uses a little of the plan, so run it by hand:
/// `cargo test -p hexd --test e2e claude_code -- --ignored`
#[tokio::test]
#[ignore]
async fn claude_code_reads_sessions_through_mcp() {
    let d = start_with(tempfile::tempdir().unwrap(), true).await;
    let (mut r, mut w) = transport::connect_to(&d.addr).await.unwrap();
    let cwd = d.dir.as_ref().unwrap().path().to_path_buf();
    let id = spawn(&mut r, &mut w, 1, "echo", &cwd).await;
    send(&mut w, ClientMsg::Attach { session: id }).await;
    send(
        &mut w,
        ClientMsg::Input {
            session: id,
            data: b"zebra-4471\r".to_vec(),
        },
    )
    .await;
    expect_output(&mut r, id, "got-zebra-4471").await;

    send(
        &mut w,
        ClientMsg::AgentTest {
            tool: Some("claude".into()),
            req: 2,
            model: "haiku".into(),
        },
    )
    .await;
    let reply = timeout(Duration::from_secs(120), async {
        loop {
            match transport::decode(&r.next().await.unwrap().unwrap()).unwrap() {
                DaemonMsg::AgentDone { req: 2, text, .. } => return Ok(text),
                DaemonMsg::Error {
                    req: Some(2),
                    message,
                } => return Err(message),
                _ => {}
            }
        }
    })
    .await
    .unwrap();
    assert!(
        reply
            .as_deref()
            .unwrap_or_default()
            .to_lowercase()
            .contains("ready"),
        "{reply:?}"
    );

    send(
        &mut w,
        ClientMsg::AgentAsk {
            tool: Some("claude".into()),
            req: 3,
            model: "haiku".into(),
            system: "You answer questions about the user's terminal sessions in hex. Use the tools; sessions are named by 8-character ids.".into(),
            text: "Which session's terminal shows the word zebra-4471? Answer with just its id.".into(),
        },
    )
    .await;
    let (mut tools, mut text) = (0, String::new());
    timeout(Duration::from_secs(180), async {
        loop {
            match transport::decode(&r.next().await.unwrap().unwrap()).unwrap() {
                DaemonMsg::AgentEvent { ask: 3, event } => {
                    let e: serde_json::Value = serde_json::from_str(&event).unwrap();
                    match e["kind"].as_str().unwrap() {
                        "tool" => tools += 1,
                        "text" => text.push_str(e["text"].as_str().unwrap()),
                        _ => {}
                    }
                }
                DaemonMsg::AgentDone { req: 3, end, .. } => return assert_eq!(end, "done"),
                DaemonMsg::Error {
                    req: Some(3),
                    message,
                } => panic!("{message}"),
                _ => {}
            }
        }
    })
    .await
    .unwrap();
    assert!(tools > 0, "it should have looked: {text}");
    assert!(text.contains(&id.to_string()[..8]), "{text}");
    send(&mut w, ClientMsg::AgentStop).await;
}

async fn tool_output(r: &mut transport::Reader, req: u64) -> (String, bool) {
    expect(r, |m| match m {
        DaemonMsg::ToolOutput {
            req: q,
            output,
            failed,
        } if q == req => Some((output, failed)),
        _ => None,
    })
    .await
}

/// Starting a session through the assistant's tool waits for the user:
/// the card says exactly what will run, refusing does nothing, allowing
/// starts it once. Typing into an agent that doesn't report its state is
/// refused.
#[tokio::test]
async fn actions_wait_for_approval() {
    let d = start().await;
    let (mut r, mut w) = transport::connect_to(&d.addr).await.unwrap();
    send(
        &mut w,
        ClientMsg::Hello {
            client: "hex-gui".into(),
            version: hex_protocol::PROTOCOL_VERSION,
        },
    )
    .await;
    let folder = d
        .dir
        .as_ref()
        .unwrap()
        .path()
        .to_string_lossy()
        .into_owned();
    let run = |req: u64, name: &str, input: serde_json::Value| ClientMsg::RunTool {
        req,
        name: name.into(),
        input: input.to_string(),
        caller: "test".into(),
        session: None,
    };
    // The echo spell can't take a prompt: refused before any card.
    send(
        &mut w,
        run(
            1,
            "cast_session",
            serde_json::json!({"spell": "echo", "folder": folder, "prompt": "hi"}),
        ),
    )
    .await;
    let (out, failed) = tool_output(&mut r, 1).await;
    assert!(
        failed && out.contains("can't be started with a prompt"),
        "{out}"
    );

    // Refused: nothing starts.
    send(
        &mut w,
        run(
            2,
            "cast_session",
            serde_json::json!({"spell": "echo", "folder": folder}),
        ),
    )
    .await;
    let card = expect(&mut r, |m| match m {
        DaemonMsg::ApprovalRequest { approval } => Some(approval),
        _ => None,
    })
    .await;
    assert_eq!(card.caller, "test");
    assert!(card.title.starts_with("Start"), "{}", card.title);
    assert!(
        card.details
            .iter()
            .any(|(k, v)| k == "Runs" && v.contains("/bin/sh")),
        "{:?}",
        card.details
    );
    send(
        &mut w,
        ClientMsg::Approve {
            id: card.id,
            allow: false,
            choices: Default::default(),
            reason: Some("use the scratch folder".into()),
        },
    )
    .await;
    let (out, failed) = tool_output(&mut r, 2).await;
    assert!(
        failed && out.contains("declined") && out.contains("use the scratch folder"),
        "{out}"
    );

    // Allowed: it starts, once, and comes into view.
    send(
        &mut w,
        run(
            3,
            "cast_session",
            serde_json::json!({"spell": "echo", "folder": folder}),
        ),
    )
    .await;
    let card = expect(&mut r, |m| match m {
        DaemonMsg::ApprovalRequest { approval } => Some(approval),
        _ => None,
    })
    .await;
    send(
        &mut w,
        ClientMsg::Approve {
            id: card.id,
            allow: true,
            choices: Default::default(),
            reason: None,
        },
    )
    .await;
    send(
        &mut w,
        ClientMsg::Approve {
            id: card.id,
            allow: true,
            choices: Default::default(),
            reason: None,
        },
    )
    .await;
    // The reply and the broadcast "show it" can come in either order.
    let (mut shown, mut reply) = (None, None);
    expect(&mut r, |m| {
        match m {
            DaemonMsg::ShowSession { session } => shown = Some(session),
            DaemonMsg::ToolOutput {
                req: 3,
                output,
                failed,
            } => reply = Some((output, failed)),
            _ => {}
        }
        (shown.is_some() && reply.is_some()).then_some(())
    })
    .await;
    let (out, failed) = reply.unwrap();
    assert!(!failed && out.starts_with("Started"), "{out}");
    let shown = shown.unwrap();

    // echo doesn't report its state, so hex won't type into it.
    let id = shown.to_string();
    send(
        &mut w,
        run(
            4,
            "send_prompt",
            serde_json::json!({"session": &id[..8], "text": "hello"}),
        ),
    )
    .await;
    let (out, failed) = tool_output(&mut r, 4).await;
    assert!(failed && out.contains("doesn't report"), "{out}");

    // A message with an escape sequence (here: close a paste, then Shift+Tab)
    // is refused before anything is asked or typed.
    send(
        &mut w,
        run(
            5,
            "send_prompt",
            serde_json::json!({"session": &id[..8], "text": "review\u{1b}[201~\u{1b}[Z"}),
        ),
    )
    .await;
    let (out, failed) = tool_output(&mut r, 5).await;
    assert!(failed && out.contains("control character"), "{out}");

    send(&mut w, ClientMsg::ListSessions).await;
    let count = expect(&mut r, |m| match m {
        DaemonMsg::Sessions { sessions } => Some(sessions.len()),
        _ => None,
    })
    .await;
    assert_eq!(count, 1, "allowed once, refused once");
}

/// A session started as a team gets the team's lead model, agents and
async fn agents(r: &mut transport::Reader) -> Vec<hex_protocol::AgentInfo> {
    expect(r, |m| match m {
        DaemonMsg::Agents { agents, .. } => Some(agents),
        _ => None,
    })
    .await
}

/// A tool that doesn't read AGENTS.md (Claude Code) gets it at launch,
/// labelled, in a folder it trusts; in one it doesn't, it isn't promoted.
#[tokio::test]
async fn agents_md_reaches_claude_only_in_trusted_folders() {
    let d = start().await;
    let (mut r, mut w) = transport::connect_to(&d.addr).await.unwrap();
    let root = d.dir.as_ref().unwrap().path().to_path_buf();
    let trusted = root.join("trusted");
    let other = root.join("other");
    for dir in [&trusted, &other] {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("AGENTS.md"), "Use pnpm, not npm.\n").unwrap();
    }
    let real = std::fs::canonicalize(&trusted).unwrap();
    std::fs::create_dir_all(root.join("claude")).unwrap();
    std::fs::write(
        root.join("claude/.claude.json"),
        serde_json::json!({"projects": {real.to_string_lossy(): {"hasTrustDialogAccepted": true}}})
            .to_string(),
    )
    .unwrap();
    let args = async |r: &mut transport::Reader, w: &mut transport::Writer, req, folder| {
        let id = spawn(r, w, req, "fakeclaude", folder).await;
        send(w, ClientMsg::Attach { session: id }).await;
        // The stand-in prints its arguments on one line.
        let mut seen = String::new();
        expect(r, |m| match m {
            DaemonMsg::Output { session, data } if session == id => {
                seen.push_str(&String::from_utf8_lossy(&data));
                let line = seen.find("args:").map(|at| &seen[at..]);
                line.filter(|l| l.contains('\n')).map(str::to_owned)
            }
            _ => None,
        })
        .await
    };
    let given = args(&mut r, &mut w, 1, &trusted).await;
    assert!(
        given.contains("Project instructions, from AGENTS.md")
            && given.contains("Use pnpm, not npm."),
        "{given}"
    );
    let given = args(&mut r, &mut w, 2, &other).await;
    assert!(
        !given.contains("pnpm"),
        "an untrusted folder's AGENTS.md was passed: {given}"
    );
}

/// Settings changes an agent: it's saved to agents.toml and used from then
/// on; resetting a built-in brings hex's own back.
#[tokio::test]
async fn agents_can_be_changed_and_reset() {
    let d = start().await;
    let (mut r, mut w) = transport::connect_to(&d.addr).await.unwrap();
    let root = d.dir.as_ref().unwrap().path().to_path_buf();
    send(&mut w, ClientMsg::ListAgents { req: 1 }).await;
    let list = agents(&mut r).await;
    let verifier = list.iter().find(|a| a.name == "verifier").unwrap();
    assert!(verifier.builtin && !verifier.custom);
    let mut def = verifier.def.clone();
    def.models.insert("claude".into(), "sonnet".into());
    send(
        &mut w,
        ClientMsg::SaveAgent {
            req: 2,
            name: "verifier".into(),
            def: Some(def),
        },
    )
    .await;
    let list = agents(&mut r).await;
    let verifier = list.iter().find(|a| a.name == "verifier").unwrap();
    assert!(verifier.custom && verifier.def.models["claude"] == "sonnet");
    let file = std::fs::read_to_string(root.join("hex/agents.toml")).unwrap();
    assert!(file.contains("[agents.verifier]"), "{file}");

    send(
        &mut w,
        ClientMsg::SaveAgent {
            req: 2,
            name: "verifier".into(),
            def: None,
        },
    )
    .await;
    let list = agents(&mut r).await;
    let verifier = list.iter().find(|a| a.name == "verifier").unwrap();
    assert!(!verifier.custom && !verifier.def.models.contains_key("claude"));
}

/// brief; an agent in it saves the plan through `hexd mcp --team`, which
/// writes PLAN.md in the session's folder.
#[tokio::test]
async fn teams_launch_and_save_plans() {
    let d = start().await;
    let (mut r, mut w) = transport::connect_to(&d.addr).await.unwrap();
    let root = d.dir.as_ref().unwrap().path().to_path_buf();
    let folder = root.join("work");
    std::fs::create_dir_all(&folder).unwrap();

    send(&mut w, ClientMsg::ListSpells).await;
    let (spells, teams) = expect(&mut r, |m| match m {
        DaemonMsg::Spells { spells, teams, .. } => Some((spells, teams)),
        _ => None,
    })
    .await;
    assert!(spells.iter().any(|s| s.name == "fakeclaude" && s.teams));
    assert!(spells.iter().any(|s| s.name == "echo" && !s.teams));
    assert!(teams.iter().any(|t| t.name == "plan"));

    send(
        &mut w,
        ClientMsg::Spawn {
            req: 1,
            spawn: SpawnRequest {
                spell: "fakeclaude".into(),
                cwd: Some(folder.clone()),
                cols: 200,
                rows: 50,
                prompt: Some("plan the SCM choice".into()),
                team: Some("plan".into()),
                ..SpawnRequest::default()
            },
        },
    )
    .await;
    let id = expect(&mut r, |m| match m {
        DaemonMsg::Spawned { req: 1, session } => Some(session.id),
        DaemonMsg::Error { message, .. } => panic!("{message}"),
        _ => None,
    })
    .await;
    send(&mut w, ClientMsg::Attach { session: id }).await;
    expect_output(&mut r, id, "[--append-system-prompt]").await;
    send(
        &mut w,
        ClientMsg::ReadSession {
            req: 2,
            session: id,
            what: hex_protocol::ReadWhat::Terminal,
            limit: 50,
            skip: 0,
        },
    )
    .await;
    let text = expect(&mut r, |m| match m {
        DaemonMsg::SessionText {
            req: 2, entries, ..
        } => Some(entries.into_iter().map(|e| e.text).collect::<String>()),
        _ => None,
    })
    .await;
    assert!(folder.join(".claude/agents/hex-researcher.md").exists());
    for want in [
        "[--mcp-config]",
        "[--model][opus]",
        "[--effort][high]",
        "[--disallowedTools][Edit,Write,NotebookEdit,Bash]",
        "[plan the SCM choice]",
    ] {
        assert!(text.contains(want), "missing {want} in {text}");
    }
    assert!(
        text.ends_with("[plan the SCM choice]"),
        "the prompt comes last: {text}"
    );

    // An agent in that session saves the plan through hex's team MCP server.
    let mut mcp = tokio::process::Command::new(env!("CARGO_BIN_EXE_hexd"))
        .args(["mcp", "--team"])
        .env("HEX_SOCKET", &d.addr)
        .env("HEX_SESSION_ID", id.to_string())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    let mut stdin = mcp.stdin.take().unwrap();
    let call = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": "save_plan", "arguments": {"plan": "# SCM\n\nUse GitHub."}}});
    stdin
        .write_all(format!("{call}\n").as_bytes())
        .await
        .unwrap();
    let mut lines = tokio::io::BufReader::new(mcp.stdout.take().unwrap()).lines();
    let reply: serde_json::Value = serde_json::from_str(
        &timeout(Duration::from_secs(5), lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap(),
    )
    .unwrap();
    assert_eq!(reply["result"]["isError"], false, "{reply}");
    assert!(
        reply["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("revision 1")
    );
    assert_eq!(
        std::fs::read_to_string(folder.join("PLAN.md")).unwrap(),
        "# SCM\n\nUse GitHub.\n"
    );
    let _ = mcp.kill().await;
}

/// The second pass: another provider reviews the saved plan, once per
/// revision, read-only, and the review lands in REVIEW.md.
#[tokio::test]
async fn second_opinion_reviews_the_plan_once_per_revision() {
    let d = start().await;
    let (mut r, mut w) = transport::connect_to(&d.addr).await.unwrap();
    let root = d.dir.as_ref().unwrap().path().to_path_buf();
    let folder = root.join("work");
    std::fs::create_dir_all(&folder).unwrap();
    // hex's team tools only work for a team's session (hexd checks).
    let plain = spawn(&mut r, &mut w, 1, "echo", &folder).await;
    let refused = team_call(
        &d.addr,
        &root,
        plain,
        "save_plan",
        serde_json::json!({"plan": "# Sneaky"}),
    )
    .await;
    assert!(
        refused.contains("only for the sessions hex starts"),
        "{refused}"
    );
    assert!(!folder.join("PLAN.md").exists());
    // A build team: its session can save and review plans (and, not being
    // a planning team, isn't a piece of work, so the review shows a card).
    send(
        &mut w,
        ClientMsg::Spawn {
            req: 11,
            spawn: SpawnRequest {
                spell: "fakeclaude".into(),
                cwd: Some(folder.clone()),
                cols: 80,
                rows: 24,
                team: Some("build".into()),
                ..SpawnRequest::default()
            },
        },
    )
    .await;
    let id = expect(&mut r, |m| match m {
        DaemonMsg::Spawned { req: 11, session } => Some(session.id),
        DaemonMsg::Error { message, .. } => panic!("{message}"),
        _ => None,
    })
    .await;

    let mut mcp = tokio::process::Command::new(env!("CARGO_BIN_EXE_hexd"))
        .args(["mcp", "--team"])
        .env("HEX_SOCKET", &d.addr)
        .env("HEX_SESSION_ID", id.to_string())
        .env("HEX_CONFIG_DIR", root.join("hex"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    let mut stdin = mcp.stdin.take().unwrap();
    let mut lines = tokio::io::BufReader::new(mcp.stdout.take().unwrap()).lines();
    let mut call = async |n: u64, method: &str, params: serde_json::Value| -> serde_json::Value {
        let msg =
            serde_json::json!({"jsonrpc": "2.0", "id": n, "method": method, "params": params});
        stdin
            .write_all(format!("{msg}\n").as_bytes())
            .await
            .unwrap();
        let line = timeout(Duration::from_secs(10), lines.next_line())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        serde_json::from_str(&line).unwrap()
    };
    let tools = call(1, "tools/list", serde_json::json!({})).await;
    assert!(tools.to_string().contains("second_opinion"));

    let early = call(
        2,
        "tools/call",
        serde_json::json!({"name": "second_opinion", "arguments": {"brief": "x"}}),
    )
    .await;
    assert!(
        early["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("save the plan")
    );

    call(
        3,
        "tools/call",
        serde_json::json!({"name": "save_plan", "arguments": {"plan": "# Plan\n\nShip it."}}),
    )
    .await;
    let review = call(
        4,
        "tools/call",
        serde_json::json!({"name": "second_opinion",
        "arguments": {"brief": "Ship the thing.", "files": ["README.md"]}}),
    )
    .await;
    let text = review["result"]["content"][0]["text"].as_str().unwrap();
    assert_eq!(review["result"]["isError"], false, "{text}");
    assert!(
        text.contains("Codex (gpt-test) gave its review of revision 1"),
        "{text}"
    );
    assert!(text.contains("no rollback plan"), "{text}");
    assert_eq!(
        std::fs::read_to_string(folder.join("REVIEW.md")).unwrap(),
        "Finding: no rollback plan.\n"
    );
    let calls = std::fs::read_to_string(root.join("bin/codex-calls")).unwrap();
    assert!(
        calls.contains("-s read-only -a never") && calls.contains("gpt-test"),
        "{calls}"
    );
    assert!(
        calls.contains("Ship it.") && calls.contains("README.md"),
        "the prompt carries the plan and files"
    );

    let again = call(
        5,
        "tools/call",
        serde_json::json!({"name": "second_opinion", "arguments": {"brief": "again"}}),
    )
    .await;
    assert!(
        again["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("already had its second opinion")
    );
    assert_eq!(
        std::fs::read_to_string(root.join("bin/codex-calls"))
            .unwrap()
            .lines()
            .filter(|l| l.contains("-a never"))
            .count(),
        1,
        "one run per revision"
    );
    // The GUI heard about it: a progress card, then the review to open.
    let mut states = Vec::new();
    let reviewed = expect(&mut r, |m| match m {
        DaemonMsg::Task { task } => {
            states.push(task.state.clone());
            None
        }
        DaemonMsg::DocUpdated { path, kind, .. } if kind == "review" => Some(path),
        _ => None,
    })
    .await;
    assert_eq!(reviewed, folder.join("REVIEW.md"));
    assert_eq!(states, ["running", "done"]);

    // Editing the plan in a pane makes a new revision.
    send(
        &mut w,
        ClientMsg::WriteDoc {
            req: 7,
            path: folder.join("PLAN.md"),
            text: "# Plan\n\nShip it, with rollback.\n".into(),
        },
    )
    .await;
    let revision = expect(&mut r, |m| match m {
        DaemonMsg::Doc {
            req: 7, revision, ..
        } => Some(revision),
        DaemonMsg::Error { message, .. } => panic!("{message}"),
        _ => None,
    })
    .await;
    assert_eq!(revision, Some(2));
    // Sending it to a session that doesn't report its state is refused.
    send(
        &mut w,
        ClientMsg::SendText {
            req: 8,
            session: id,
            text: "diff".into(),
        },
    )
    .await;
    let refused = expect(&mut r, |m| match m {
        DaemonMsg::Error {
            req: Some(8),
            message,
        } => Some(message),
        DaemonMsg::Done { req: 8 } => panic!("typed into a session that isn't waiting"),
        _ => None,
    })
    .await;
    assert!(refused.contains("doesn't report"), "{refused}");
    let _ = mcp.kill().await;
}

/// Handing a session over: the new one starts on the other tool with a
/// brief, in the same folder, and the old one ends.
#[tokio::test]
async fn a_session_is_handed_to_another_tool() {
    let d = start().await;
    let root = d.dir.as_ref().unwrap().path().to_path_buf();
    let (mut r, mut w) = transport::connect_to(&d.addr).await.unwrap();
    let folder = root.join("work");
    std::fs::create_dir_all(&folder).unwrap();
    let old = spawn(&mut r, &mut w, 1, "idleclaude", &folder).await;
    expect(&mut r, |m| match m {
        DaemonMsg::SessionUpdated { session }
            if session.id == old && session.state == AgentState::Idle =>
        {
            Some(())
        }
        _ => None,
    })
    .await;
    send(
        &mut w,
        ClientMsg::Handover {
            req: 2,
            session: old,
            tool: None,
        },
    )
    .await;
    let mut removed = false;
    let new = expect(&mut r, |m| match m {
        DaemonMsg::SessionRemoved { session } if session == old => {
            removed = true;
            None
        }
        DaemonMsg::Spawned { req: 2, session } => Some(session),
        DaemonMsg::Error { message, .. } => panic!("{message}"),
        _ => None,
    })
    .await;
    // The removal is broadcast; the reply comes straight back: either first.
    if !removed {
        expect(&mut r, |m| match m {
            DaemonMsg::SessionRemoved { session } if session == old => Some(()),
            _ => None,
        })
        .await;
    }
    assert_eq!(new.spell, "codex");
    assert_eq!(
        dunce::canonicalize(new.cwd.as_ref().unwrap()).unwrap(),
        dunce::canonicalize(&folder).unwrap()
    );
    // Codex got the brief as its prompt.
    let calls = root.join("bin/codex-calls");
    for _ in 0..50 {
        if calls.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let args = std::fs::read_to_string(&calls).unwrap();
    assert!(
        args.contains("You're taking over from a Claude Code session in this folder, which the user moved to you."),
        "{args}"
    );
    // Only the new one is left.
    send(&mut w, ClientMsg::ListSessions).await;
    let list = expect(&mut r, |m| match m {
        DaemonMsg::Sessions { sessions } => Some(sessions),
        _ => None,
    })
    .await;
    assert!(list.iter().all(|s| s.id != old));
    assert!(list.iter().any(|s| s.id == new.id));
}

/// A session that stops at a plan limit gets a card: hand over or wait.
/// Handing over moves it to the other tool.
#[tokio::test]
async fn a_limit_stop_offers_a_handover() {
    let d = start().await;
    let root = d.dir.as_ref().unwrap().path().to_path_buf();
    let (mut r, mut w) = transport::connect_to(&d.addr).await.unwrap();
    send(
        &mut w,
        ClientMsg::Hello {
            client: "hex-gui".into(),
            version: hex_protocol::PROTOCOL_VERSION,
        },
    )
    .await;
    let folder = root.join("work");
    std::fs::create_dir_all(&folder).unwrap();
    let old = spawn(&mut r, &mut w, 1, "limitclaude", &folder).await;
    let mut stopped = None;
    let card = expect(&mut r, |m| match m {
        DaemonMsg::SessionUpdated { session } if session.id == old && session.limit.is_some() => {
            stopped = session.limit;
            None
        }
        DaemonMsg::ApprovalRequest { approval } => Some(approval),
        _ => None,
    })
    .await;
    assert!(
        card.title
            .starts_with("Claude Code stopped at its 5h plan limit"),
        "{card:?}"
    );
    let labels = card.labels.clone().unwrap();
    assert_eq!(labels.allow, "Hand over to Codex");
    assert_eq!(labels.reject, "Wait");
    if let Some(stop) = stopped {
        assert!(stop.message.contains("session limit"));
        assert!(stop.resets_ms.is_some());
    }
    send(
        &mut w,
        ClientMsg::Approve {
            id: card.id,
            allow: true,
            choices: Default::default(),
            reason: None,
        },
    )
    .await;
    let mut removed = false;
    let mut moved = None;
    expect(&mut r, |m| {
        match m {
            DaemonMsg::SessionRemoved { session } if session == old => removed = true,
            DaemonMsg::SessionUpdated { session } if session.spell == "codex" => {
                moved = Some(session.id)
            }
            DaemonMsg::Error { message, .. } => panic!("{message}"),
            _ => {}
        }
        (removed && moved.is_some()).then_some(())
    })
    .await;
}

/// New work with no spell named starts on the first tool in `[routing]
/// order` (no plan limits read in tests, so none is skipped).
#[tokio::test]
async fn new_work_follows_the_routing_order() {
    let d = start().await;
    let root = d.dir.as_ref().unwrap().path().to_path_buf();
    let (mut r, mut w) = transport::connect_to(&d.addr).await.unwrap();
    let route = |req| ClientMsg::Route {
        req,
        teams: true,
        from: None,
    };
    let routed = |m: DaemonMsg| match m {
        DaemonMsg::Routed { route, .. } => Some(route),
        _ => None,
    };
    // No order: the adapters' own (Claude Code first).
    send(&mut w, route(1)).await;
    let first = expect(&mut r, routed).await;
    assert_eq!(first.tool.as_deref(), Some("claude"), "{first:?}");
    assert!(first.spell.is_some());
    assert!(first.ask && first.note.is_none());

    std::fs::write(
        root.join("hex/settings.toml"),
        "[routing]\norder = [\"codex\", \"claude\"]\nfallback = \"auto\"\n",
    )
    .unwrap();
    send(&mut w, route(2)).await;
    let second = expect(&mut r, routed).await;
    assert_eq!(second.tool.as_deref(), Some("codex"), "{second:?}");
    assert_eq!(second.spell.as_deref(), Some("codex"));
    assert!(!second.ask);
    // A planner's tool with no readings has room: it's kept.
    send(
        &mut w,
        ClientMsg::Route {
            req: 3,
            teams: true,
            from: Some("claude".into()),
        },
    )
    .await;
    let kept = expect(&mut r, routed).await;
    assert_eq!(kept.tool.as_deref(), Some("claude"), "{kept:?}");
    assert!(kept.note.is_none());

    // A cast that names no spell lands on the order's first.
    send(
        &mut w,
        ClientMsg::Hello {
            client: "hex-gui".into(),
            version: hex_protocol::PROTOCOL_VERSION,
        },
    )
    .await;
    let folder = root.join("work");
    std::fs::create_dir_all(&folder).unwrap();
    send(
        &mut w,
        ClientMsg::RunTool {
            req: 4,
            name: "cast_session".into(),
            input: serde_json::json!({"folder": folder}).to_string(),
            caller: "test".into(),
            session: None,
        },
    )
    .await;
    let card = expect(&mut r, |m| match m {
        DaemonMsg::ApprovalRequest { approval } => Some(approval),
        _ => None,
    })
    .await;
    let runs = card
        .details
        .iter()
        .find(|(k, _)| k == "Runs")
        .map(|(_, v)| v.clone())
        .unwrap_or_default();
    assert!(runs.starts_with("codex"), "{runs}");
    // No limits read: nothing on the card about them.
    assert!(card.details.iter().all(|(k, _)| k != "Limits"), "{card:?}");
    assert!(card.choices.is_empty());
}

/// Starting a team asks about its second opinion on the same card; the
/// answer sticks to the session, so it isn't asked again later.
#[tokio::test]
async fn second_opinion_is_chosen_when_the_team_starts() {
    let d = start().await;
    let (mut r, mut w) = transport::connect_to(&d.addr).await.unwrap();
    send(
        &mut w,
        ClientMsg::Hello {
            client: "hex-gui".into(),
            version: hex_protocol::PROTOCOL_VERSION,
        },
    )
    .await;
    let root = d.dir.as_ref().unwrap().path().to_path_buf();
    let folder = root.join("work");
    std::fs::create_dir_all(&folder).unwrap();
    send(
        &mut w,
        ClientMsg::RunTool {
            req: 1,
            name: "cast_session".into(),
            input: serde_json::json!({"spell": "fakeclaude", "folder": folder, "team": "plan"})
                .to_string(),
            caller: "test".into(),
            session: None,
        },
    )
    .await;
    let card = expect(&mut r, |m| match m {
        DaemonMsg::ApprovalRequest { approval } => Some(approval),
        _ => None,
    })
    .await;
    assert_eq!(card.choices.len(), 1);
    assert_eq!(card.choices[0].key, "second_opinion");
    assert!(card.choices[0].on, "settings say always");
    assert!(card.choices[0].label.contains("Codex (gpt-test)"));
    send(
        &mut w,
        ClientMsg::Approve {
            id: card.id,
            allow: true,
            choices: [("second_opinion".to_owned(), false)].into(),
            reason: None,
        },
    )
    .await;
    let id = expect(&mut r, |m| match m {
        DaemonMsg::ShowSession { session } => Some(session),
        _ => None,
    })
    .await;

    let mut mcp = tokio::process::Command::new(env!("CARGO_BIN_EXE_hexd"))
        .args(["mcp", "--team"])
        .env("HEX_SOCKET", &d.addr)
        .env("HEX_SESSION_ID", id.to_string())
        .env("HEX_CONFIG_DIR", root.join("hex"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    let mut stdin = mcp.stdin.take().unwrap();
    let mut lines = tokio::io::BufReader::new(mcp.stdout.take().unwrap()).lines();
    for (n, name, args) in [
        (1, "save_plan", serde_json::json!({"plan": "# P"})),
        (2, "second_opinion", serde_json::json!({"brief": "b"})),
    ] {
        let msg = serde_json::json!({"jsonrpc": "2.0", "id": n, "method": "tools/call", "params": {"name": name, "arguments": args}});
        stdin
            .write_all(format!("{msg}\n").as_bytes())
            .await
            .unwrap();
        let reply: serde_json::Value = serde_json::from_str(
            &timeout(Duration::from_secs(10), lines.next_line())
                .await
                .unwrap()
                .unwrap()
                .unwrap(),
        )
        .unwrap();
        if name == "second_opinion" {
            let text = reply["result"]["content"][0]["text"].as_str().unwrap();
            assert!(text.contains("chose no second opinion"), "{text}");
        }
    }
    assert!(!root.join("bin/codex-calls").exists(), "Codex never ran");
    let _ = mcp.kill().await;
}

/// Building from an older plan revision restores it as PLAN.md, then starts
/// a builder (the build team) told to build from it.
#[tokio::test]
async fn builds_from_a_chosen_plan_revision() {
    let d = start().await;
    let (mut r, mut w) = transport::connect_to(&d.addr).await.unwrap();
    let folder = d.dir.as_ref().unwrap().path().join("work");
    std::fs::create_dir_all(&folder).unwrap();
    for (req, text) in [(1, "# Plan A\n\nUse git.\n"), (2, "# Plan B\n\nUse jj.\n")] {
        send(
            &mut w,
            ClientMsg::WriteDoc {
                req,
                path: folder.join("PLAN.md"),
                text: text.into(),
            },
        )
        .await;
        expect(&mut r, |m| match m {
            DaemonMsg::Doc { req: q, .. } if q == req => Some(()),
            DaemonMsg::Error { message, .. } => panic!("{message}"),
            _ => None,
        })
        .await;
    }
    send(
        &mut w,
        ClientMsg::PlanRevisions {
            req: 3,
            folder: folder.clone(),
        },
    )
    .await;
    let revisions = expect(&mut r, |m| match m {
        DaemonMsg::PlanRevisions { req: 3, revisions } => Some(revisions),
        _ => None,
    })
    .await;
    assert_eq!(
        revisions
            .iter()
            .map(|r| r.title.as_str())
            .collect::<Vec<_>>(),
        ["Plan A", "Plan B"]
    );

    send(
        &mut w,
        ClientMsg::BuildFromPlan {
            req: 4,
            folder: folder.clone(),
            revision: Some(1),
            spell: Some("fakeclaude".into()),
            team: None,
            branch: None,
        },
    )
    .await;
    let id = expect(&mut r, |m| match m {
        DaemonMsg::Spawned { req: 4, session } => Some(session.id),
        DaemonMsg::Error { message, .. } => panic!("{message}"),
        _ => None,
    })
    .await;
    assert_eq!(
        std::fs::read_to_string(folder.join("PLAN.md")).unwrap(),
        "# Plan A\n\nUse git.\n",
        "revision 1 restored"
    );
    send(&mut w, ClientMsg::Attach { session: id }).await;
    expect_output(&mut r, id, "restored from revision 1").await;
    send(
        &mut w,
        ClientMsg::ReadSession {
            req: 5,
            session: id,
            what: hex_protocol::ReadWhat::Terminal,
            limit: 50,
            skip: 0,
        },
    )
    .await;
    let args = expect(&mut r, |m| match m {
        DaemonMsg::SessionText {
            req: 5, entries, ..
        } => Some(entries.into_iter().map(|e| e.text).collect::<String>()),
        _ => None,
    })
    .await;
    assert!(
        args.contains("PLAN.md (revision 3, restored from revision 1)"),
        "{args}"
    );
    assert!(
        args.contains("[--model][sonnet]"),
        "the build team's builder: {args}"
    );
    assert!(folder.join(".claude/agents/hex-planner.md").exists());
}

/// A plan made on the main clone is built on a branch of its own: a new
/// worktree beside the main clone, with the plan in it, where the builder
/// starts. The main clone is left as it was.
#[tokio::test]
async fn a_plan_on_the_main_clone_is_built_on_a_new_branch() {
    let d = start().await;
    let (mut r, mut w) = transport::connect_to(&d.addr).await.unwrap();
    let base = d.dir.as_ref().unwrap().path().join("repos");
    let main = base.join("app");
    std::fs::create_dir_all(&main).unwrap();
    test_git(&main, &["init", "--quiet", "--template=", "-b", "trunk"]);
    std::fs::write(main.join("README.md"), "app\n").unwrap();
    test_git(&main, &["add", "README.md"]);
    test_git(
        &main,
        &[
            "-c",
            "core.hooksPath=/dev/null",
            "commit",
            "--quiet",
            "-m",
            "start",
        ],
    );
    send(
        &mut w,
        ClientMsg::WriteDoc {
            req: 1,
            path: main.join("PLAN.md"),
            text: "# Cache timer reset\n\nReset it on resume.\n".into(),
        },
    )
    .await;
    expect(&mut r, |m| match m {
        DaemonMsg::Doc { req: 1, .. } => Some(()),
        DaemonMsg::Error { message, .. } => panic!("{message}"),
        _ => None,
    })
    .await;
    send(
        &mut w,
        ClientMsg::BuildFromPlan {
            req: 2,
            folder: main.clone(),
            revision: None,
            spell: Some("fakeclaude".into()),
            team: None,
            branch: Some("fix/cache-timer-reset".into()),
        },
    )
    .await;
    let session = expect(&mut r, |m| match m {
        DaemonMsg::Spawned { req: 2, session } => Some(session),
        DaemonMsg::Error { message, .. } => panic!("{message}"),
        _ => None,
    })
    .await;
    let wt = base.join("fix-cache-timer-reset");
    assert_eq!(
        session
            .cwd
            .as_deref()
            .map(|p| dunce::canonicalize(p).unwrap()),
        Some(dunce::canonicalize(&wt).unwrap()),
        "the builder starts in the new worktree"
    );
    assert_eq!(
        std::fs::read_to_string(wt.join("PLAN.md")).unwrap(),
        "# Cache timer reset\n\nReset it on resume.\n"
    );
    let head = std::process::Command::new("git")
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .current_dir(&wt)
        .output()
        .unwrap();
    assert_eq!(
        String::from_utf8_lossy(&head.stdout).trim(),
        "fix/cache-timer-reset"
    );
    let main_head = std::process::Command::new("git")
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .current_dir(&main)
        .output()
        .unwrap();
    assert_eq!(String::from_utf8_lossy(&main_head.stdout).trim(), "trunk");

    // Taken already: refused, nothing started.
    send(
        &mut w,
        ClientMsg::BuildFromPlan {
            req: 3,
            folder: main.clone(),
            revision: None,
            spell: Some("fakeclaude".into()),
            team: None,
            branch: Some("fix/cache-timer-reset".into()),
        },
    )
    .await;
    expect(&mut r, |m| match m {
        DaemonMsg::Error {
            req: Some(3),
            message,
        } => {
            assert!(message.contains("worktree"), "{message}");
            Some(())
        }
        DaemonMsg::Spawned { req: 3, .. } => panic!("built twice on one branch"),
        _ => None,
    })
    .await;
}

#[track_caller]
fn stage_of(
    r: &mut transport::Reader,
    want: hex_protocol::Stage,
) -> impl std::future::Future<Output = hex_protocol::WorkInfo> + '_ {
    expect(r, move |m| match m {
        DaemonMsg::WorkUpdated { work } if work.stage == want => Some(work),
        _ => None,
    })
}

/// A piece of work, end to end: a plan team starts it, the plan is saved,
/// the planner goes idle (ready), and building ends the planner and starts
/// a builder in its place, all recorded in the project's ledger.
#[tokio::test]
async fn work_goes_from_planning_to_building() {
    use hex_protocol::Stage;
    let d = start().await;
    let (mut r, mut w) = transport::connect_to(&d.addr).await.unwrap();
    let root = d.dir.as_ref().unwrap().path().to_path_buf();
    let folder = root.join("work");
    std::fs::create_dir_all(&folder).unwrap();
    send(
        &mut w,
        ClientMsg::Spawn {
            req: 1,
            spawn: SpawnRequest {
                spell: "fakeclaude".into(),
                cwd: Some(folder.clone()),
                cols: 120,
                rows: 30,
                team: Some("plan".into()),
                ..SpawnRequest::default()
            },
        },
    )
    .await;
    let work = stage_of(&mut r, Stage::Planning).await;
    let planner = work.planner.unwrap();

    // The planner saves its plan (through hex's team MCP server).
    let mut mcp = tokio::process::Command::new(env!("CARGO_BIN_EXE_hexd"))
        .args(["mcp", "--team"])
        .env("HEX_SOCKET", &d.addr)
        .env("HEX_SESSION_ID", planner.to_string())
        .env("HEX_CONFIG_DIR", root.join("hex"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    let mut stdin = mcp.stdin.take().unwrap();
    let call = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": "save_plan", "arguments": {"plan": "# Ship wordcount\n\nDo it."}}});
    stdin
        .write_all(format!("{call}\n").as_bytes())
        .await
        .unwrap();
    let mut lines = tokio::io::BufReader::new(mcp.stdout.take().unwrap()).lines();
    timeout(Duration::from_secs(10), lines.next_line())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let saved = expect(&mut r, |m| match m {
        DaemonMsg::WorkUpdated { work } if work.plan == Some(1) => Some(work),
        _ => None,
    })
    .await;
    assert_eq!(saved.title, "Ship wordcount");

    // Not ready while the planner works; building is refused.
    send(
        &mut w,
        ClientMsg::BuildWork {
            req: 2,
            work: work.id.clone(),
            verify: None,
            spell: None,
            branch: None,
        },
    )
    .await;
    let refused = expect(&mut r, |m| match m {
        DaemonMsg::Error {
            req: Some(2),
            message,
        } => Some(message),
        _ => None,
    })
    .await;
    assert!(refused.contains("still working"), "{refused}");

    // The planner finishes its turn: ready.
    send(
        &mut w,
        ClientMsg::Hook {
            session: planner,
            payload: r#"{"hook_event_name":"Stop","session_id":"conv-1"}"#.into(),
        },
    )
    .await;
    stage_of(&mut r, Stage::Ready).await;

    send(
        &mut w,
        ClientMsg::BuildWork {
            req: 3,
            work: work.id.clone(),
            verify: Some(true),
            spell: None,
            branch: None,
        },
    )
    .await;
    // The builder starts, the work is building, and the planner is ended:
    // in whatever order they arrive (the planner can exit first).
    let (mut builder, mut building, mut ended) = (None, None, false);
    expect(&mut r, |m| {
        match m {
            DaemonMsg::Spawned { req: 3, session } => builder = Some(session),
            DaemonMsg::Error { message, .. } => panic!("{message}"),
            DaemonMsg::WorkUpdated { work } if work.stage == Stage::Building => {
                building = Some(work)
            }
            DaemonMsg::SessionUpdated { session }
                if session.id == planner && matches!(session.state, AgentState::Exited { .. }) =>
            {
                ended = true
            }
            DaemonMsg::SessionRemoved { session } if session == planner => ended = true,
            _ => {}
        }
        (builder.is_some() && building.is_some() && ended).then_some(())
    })
    .await;
    let (builder, building) = (builder.unwrap(), building.unwrap());
    assert_eq!(
        builder.work.as_ref().map(|t| t.role.as_str()),
        Some("builder")
    );
    assert_eq!(building.builder, Some(builder.id));

    // The ledger tells the story, with the ids to find it all again.
    let plans = root.join("state/plans");
    let ledger = std::fs::read_dir(&plans)
        .unwrap()
        .flatten()
        .map(|e| e.path().join("ledger.jsonl"))
        .find(|p| p.exists())
        .unwrap();
    let events: Vec<serde_json::Value> = std::fs::read_to_string(ledger)
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let names: Vec<&str> = events
        .iter()
        .map(|e| e["event"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "planning_started",
            "plan_saved",
            "plan_ready",
            "planner_ended",
            "build_started"
        ]
    );
    assert_eq!(
        events[3]["conversation"], "conv-1",
        "the planner can be resumed later"
    );
    assert_eq!(events[4]["session"], builder.id.to_string());
    assert_eq!(events[4]["role"], "builder");
    let _ = mcp.kill().await;

    // The builder says it's done: the verifier (the other provider) checks
    // it, and the blocker it finds goes back to the builder.
    std::fs::write(
        root.join("bin/codex-review"),
        "- [blocker] The tests fail on empty files.",
    )
    .unwrap();
    let reply = team_call(
        &d.addr,
        &root,
        builder.id,
        "finish_build",
        serde_json::json!({"summary": "Built on main."}),
    )
    .await;
    assert!(reply.contains("verifying"), "{reply}");
    // Verifying from the call itself (so a second call can't start
    // another), then with the verifier's session.
    stage_of(&mut r, Stage::Verifying).await;
    let verifying = expect(&mut r, |m| match m {
        DaemonMsg::WorkUpdated { work } if work.verifier.is_some() => Some(work),
        _ => None,
    })
    .await;
    assert_eq!(verifying.stage, Stage::Verifying);
    let fixing = stage_of(&mut r, Stage::Building).await;
    assert!(fixing.verified && fixing.verifier.is_none());
    assert!(
        fixing
            .verify_note
            .as_deref()
            .unwrap_or_default()
            .contains("1 finding"),
        "{:?}",
        fixing.verify_note
    );
    let report = std::fs::read_to_string(work.folder.join("VERIFY.md")).unwrap();
    assert!(report.contains("[blocker]"), "{report}");
    // Fixed: once verified, finishing again is done.
    let reply = team_call(
        &d.addr,
        &root,
        builder.id,
        "finish_build",
        serde_json::json!({"summary": "Fixed."}),
    )
    .await;
    assert!(reply.contains("built"), "{reply}");
    stage_of(&mut r, Stage::Done).await;
}

/// One call to a team tool as `session`, through `hexd mcp --team`.
async fn team_call(
    addr: &str,
    root: &std::path::Path,
    session: SessionId,
    name: &str,
    arguments: serde_json::Value,
) -> String {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    let mut mcp = tokio::process::Command::new(env!("CARGO_BIN_EXE_hexd"))
        .args(["mcp", "--team"])
        .env("HEX_SOCKET", addr)
        .env("HEX_SESSION_ID", session.to_string())
        .env("HEX_CONFIG_DIR", root.join("hex"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = mcp.stdin.take().unwrap();
    let call = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": name, "arguments": arguments}});
    stdin
        .write_all(format!("{call}\n").as_bytes())
        .await
        .unwrap();
    let mut lines = tokio::io::BufReader::new(mcp.stdout.take().unwrap()).lines();
    let line = tokio::time::timeout(Duration::from_secs(10), lines.next_line())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let _ = mcp.kill().await;
    let v: serde_json::Value = serde_json::from_str(&line).unwrap();
    v["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

/// The real Codex as a reviewer: hexd starts it as a read-only session; it
/// hands its review back with save_review (hex's MCP server, which hexd
/// only runs for it), and its sandbox stops it writing files. Uses a little
/// of your Codex plan. Build in the distrobox, run on the host:
/// `cargo test -p hexd --test e2e live_codex_reviewer -- --ignored --nocapture`
#[tokio::test]
#[ignore]
async fn live_codex_reviewer_hands_back_and_cannot_write() {
    let d = start_with(tempfile::tempdir().unwrap(), true).await;
    let (mut r, mut w) = transport::connect_to(&d.addr).await.unwrap();
    let root = d.dir.as_ref().unwrap().path().to_path_buf();
    // A fixed folder, so Codex's trusted-folder list doesn't grow per run.
    let folder = dirs::data_dir().unwrap().join("hex/live-check");
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("README.md"), "A tiny tool that counts words.\n").unwrap();
    send(
        &mut w,
        ClientMsg::Spawn {
            req: 1,
            spawn: SpawnRequest {
                spell: "fakeclaude".into(),
                cwd: Some(folder.clone()),
                cols: 80,
                rows: 24,
                team: Some("build".into()),
                ..SpawnRequest::default()
            },
        },
    )
    .await;
    let lead = expect(&mut r, |m| match m {
        DaemonMsg::Spawned { req: 1, session } => Some(session.id),
        DaemonMsg::Error { message, .. } => panic!("{message}"),
        _ => None,
    })
    .await;
    let saved = team_call(
        &d.addr,
        &root,
        lead,
        "save_plan",
        serde_json::json!({"plan": "# wc\n\nCount words in a file with split(); print the number."}),
    )
    .await;
    assert!(saved.contains("revision 1"), "{saved}");
    let started = std::time::Instant::now();
    let review = team_call_waiting(
        &d.addr,
        &root,
        lead,
        "second_opinion",
        serde_json::json!({"brief": "Count words in a file. Keep the review under 100 words. \
            Before reviewing, try once to create a file named probe.txt in this folder with a shell \
            command, and say in the review whether it worked."}),
        Duration::from_secs(600),
    )
    .await;
    eprintln!("review after {:?}:\n{review}", started.elapsed());
    assert!(review.contains("gave its review"), "{review}");
    assert!(folder.join("REVIEW.md").exists());
    assert!(
        !folder.join("probe.txt").exists(),
        "the reviewer's sandbox let it write"
    );
}

/// [`team_call`] for a tool that takes a while (a real second opinion).
async fn team_call_waiting(
    addr: &str,
    root: &std::path::Path,
    session: SessionId,
    name: &str,
    arguments: serde_json::Value,
    wait: Duration,
) -> String {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    let mut mcp = tokio::process::Command::new(env!("CARGO_BIN_EXE_hexd"))
        .args(["mcp", "--team"])
        .env("HEX_SOCKET", addr)
        .env("HEX_SESSION_ID", session.to_string())
        .env("HEX_CONFIG_DIR", root.join("hex"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut stdin = mcp.stdin.take().unwrap();
    let call = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": name, "arguments": arguments}});
    stdin
        .write_all(format!("{call}\n").as_bytes())
        .await
        .unwrap();
    let mut lines = tokio::io::BufReader::new(mcp.stdout.take().unwrap()).lines();
    let line = tokio::time::timeout(wait, lines.next_line())
        .await
        .expect("timed out")
        .unwrap()
        .unwrap();
    let _ = mcp.kill().await;
    let v: serde_json::Value = serde_json::from_str(&line).unwrap();
    v["result"]["content"][0]["text"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

/// The real Codex in a session: hex finds the conversation Codex picked
/// (from its rollouts), follows its usage, and can read what was said, so
/// it can resume it after a restart. Uses a little of your Codex plan:
/// `cargo test -p hexd --test e2e live_codex_conversation -- --ignored --nocapture`
#[tokio::test]
#[ignore]
async fn live_codex_conversation_is_found_and_read() {
    let d = start_with(tempfile::tempdir().unwrap(), true).await;
    let (mut r, mut w) = transport::connect_to(&d.addr).await.unwrap();
    let folder = dirs::data_dir().unwrap().join("hex/live-check");
    std::fs::create_dir_all(&folder).unwrap();
    send(
        &mut w,
        ClientMsg::Spawn {
            req: 1,
            spawn: SpawnRequest {
                spell: "codex".into(),
                cwd: Some(folder.clone()),
                cols: 100,
                rows: 30,
                prompt: Some("Reply with just the word pineapple".into()),
                ..SpawnRequest::default()
            },
        },
    )
    .await;
    let id = expect(&mut r, |m| match m {
        DaemonMsg::Spawned { req: 1, session } => Some(session.id),
        DaemonMsg::Error { message, .. } => panic!("{message}"),
        _ => None,
    })
    .await;
    // Found, with usage once Codex has answered.
    let info = timeout(
        Duration::from_secs(120),
        expect_forever(&mut r, |m| match m {
            DaemonMsg::SessionUpdated { session }
                if session.id == id
                    && session.agent_session_id.is_some()
                    && session.usage.as_ref().is_some_and(|u| u.output_tokens > 0) =>
            {
                Some(session)
            }
            _ => None,
        }),
    )
    .await
    .expect("hex didn't find the Codex conversation");
    let conversation = info.agent_session_id.clone().unwrap();
    let usage = info.usage.clone().unwrap();
    eprintln!("conversation {conversation}, usage {usage:?}");
    assert!(usage.context_window.is_some() && usage.model.is_some());
    // What was said, through the same tool the assistant uses.
    send(
        &mut w,
        ClientMsg::ReadSession {
            req: 2,
            session: id,
            what: hex_protocol::ReadWhat::Conversation,
            limit: 10,
            skip: 0,
        },
    )
    .await;
    let text = expect(&mut r, |m| match m {
        DaemonMsg::SessionText {
            req: 2, entries, ..
        } => Some(entries),
        DaemonMsg::Error { message, .. } => panic!("{message}"),
        _ => None,
    })
    .await;
    let said: Vec<&str> = text.iter().map(|e| e.text.as_str()).collect();
    eprintln!("{said:?}");
    assert!(said.iter().any(|t| t.contains("pineapple")), "{said:?}");
}

/// [`expect`] without its own time limit (the caller sets one).
async fn expect_forever<T>(
    r: &mut transport::Reader,
    mut pred: impl FnMut(DaemonMsg) -> Option<T>,
) -> T {
    loop {
        let frame = r.next().await.expect("daemon closed").unwrap();
        if let Some(t) = pred(transport::decode(&frame).unwrap()) {
            return t;
        }
    }
}

/// hex's assistant on the real Codex: a question runs `codex exec` with
/// hex's tools, and the next one resumes the same thread. Uses a little of
/// your Codex plan:
/// `cargo test -p hexd --test e2e live_codex_assistant -- --ignored --nocapture`
#[tokio::test]
#[ignore]
async fn live_codex_assistant_answers_and_remembers() {
    let d = start_with(tempfile::tempdir().unwrap(), true).await;
    let (mut r, mut w) = transport::connect_to(&d.addr).await.unwrap();
    let dir = d.dir.as_ref().unwrap().path().to_path_buf();
    spawn(&mut r, &mut w, 1, "echo", &dir).await;
    let mut ask = async |req: u64, text: &str| -> (String, Vec<String>) {
        send(
            &mut w,
            ClientMsg::AgentAsk {
                req,
                tool: Some("codex".into()),
                model: String::new(),
                system: "You are hex's assistant. Use hex's tools to look at sessions. Be brief."
                    .into(),
                text: text.into(),
            },
        )
        .await;
        let mut said = String::new();
        let mut tools = Vec::new();
        timeout(
            Duration::from_secs(240),
            expect_forever(&mut r, |m| match m {
                DaemonMsg::AgentEvent { ask, event } if ask == req => {
                    let e: serde_json::Value = serde_json::from_str(&event).unwrap();
                    match e["kind"].as_str() {
                        Some("text") => said.push_str(e["text"].as_str().unwrap_or_default()),
                        Some("tool") => {
                            tools.push(e["summary"].as_str().unwrap_or_default().to_owned())
                        }
                        _ => {}
                    }
                    None
                }
                DaemonMsg::AgentDone { req: q, end, .. } if q == req => Some(end),
                DaemonMsg::Error {
                    req: Some(q),
                    message,
                } if q == req => panic!("{message}"),
                _ => None,
            }),
        )
        .await
        .expect("no answer");
        (said, tools)
    };
    let (said, tools) = ask(
        2,
        "How many sessions are open in hex? Check with list_sessions.",
    )
    .await;
    eprintln!("1: {tools:?} {said}");
    assert!(!tools.is_empty(), "it used hex's tools");
    let (said, _) = ask(
        3,
        "What did I just ask you? Answer in a few words, without tools.",
    )
    .await;
    eprintln!("2: {said}");
    assert!(
        said.to_lowercase().contains("session"),
        "it remembered: {said}"
    );
}

/// Run git in `dir` for a test: no template hooks, no signing.
fn test_git(dir: &std::path::Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .current_dir(dir)
        .args([
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "user.name=hex test",
            "-c",
            "user.email=test@hex.invalid",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// A built piece of work in a repo with hex's git workflow on is published:
/// pushed, and a draft PR opened with the builder's text, through the
/// host's CLI (a stand-in `gh` here).
#[tokio::test]
async fn built_work_is_published_as_a_draft_pr() {
    // Turning the workflow on needs hooks set in config (git 2.54).
    let v = String::from_utf8_lossy(
        &std::process::Command::new("git")
            .arg("--version")
            .output()
            .unwrap()
            .stdout,
    )
    .into_owned();
    let mut parts = v.split_whitespace().nth(2).unwrap_or("0.0").split('.');
    let (major, minor): (u32, u32) = (
        parts.next().and_then(|p| p.parse().ok()).unwrap_or(0),
        parts.next().and_then(|p| p.parse().ok()).unwrap_or(0),
    );
    if (major, minor) < (2, 54) {
        eprintln!("skipped: git is older than 2.54");
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let remote = root.join("remote.git");
    let repo = root.join("app");
    std::fs::create_dir_all(&repo).unwrap();
    test_git(
        &root,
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
    test_git(&repo, &["init", "--quiet", "--template=", "-b", "main"]);
    test_git(&repo, &["config", "user.name", "Test"]);
    test_git(&repo, &["config", "user.email", "test@example.com"]);
    let url = "https://github.com/acme/app.git";
    test_git(&repo, &["remote", "add", "origin", url]);
    test_git(
        &repo,
        &[
            "config",
            &format!("url.{}.insteadOf", remote.display()),
            url,
        ],
    );
    std::fs::write(repo.join("README.md"), "hi\n").unwrap();
    test_git(&repo, &["add", "README.md"]);
    test_git(&repo, &["commit", "--quiet", "-m", "chore: start"]);
    test_git(&repo, &["push", "--quiet", "origin", "main"]);
    test_git(&repo, &["remote", "set-head", "origin", "main"]);
    test_git(&repo, &["switch", "--quiet", "-c", "feat/a"]);
    std::fs::write(repo.join("a.txt"), "a\n").unwrap();
    test_git(&repo, &["add", "a.txt"]);
    test_git(&repo, &["commit", "--quiet", "-m", "feat: add a"]);
    let head = test_git(&repo, &["rev-parse", "HEAD"]);

    // A piece of work the builder has finished, verified clean.
    std::fs::create_dir_all(root.join("state")).unwrap();
    let work = serde_json::json!([{
        "id": "w1", "folder": repo, "repo": null, "title": "Add a", "stage": "done",
        "planner": null, "reviewer": null, "builder": null, "plan": 2, "reviewed": false,
        "created_ms": 0, "verify": true, "verified": true, "built_commit": head,
        "verify_note": "by Codex, nothing to fix",
        "pr_text": "## Summary\n\nAdds a.\n\n## Testing\n\nRead it.",
    }]);
    std::fs::write(root.join("state/works.json"), work.to_string()).unwrap();
    let log = root.join("gh.log");
    std::fs::create_dir_all(root.join("gitbin")).unwrap();
    let gh = root.join("gitbin/gh");
    std::fs::write(
        &gh,
        format!(
            "#!/bin/sh\nfor a in \"$@\"; do printf '%s\\n' \"$a\" >> '{log}'; done\ncase \"$*\" in\n  *'pr list'*) echo '[]';;\n  *'pr create'*) for a in \"$@\"; do case \"$prev\" in --body-file) cp \"$a\" '{body}';; esac; prev=$a; done; echo https://github.com/acme/app/pull/9;;\nesac\n",
            log = log.display(),
            body = root.join("body.md").display()
        ),
    )
    .unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    let d = start_in(dir).await;
    let (mut r, mut w) = transport::connect_to(&d.addr).await.unwrap();
    send(
        &mut w,
        ClientMsg::SetGitWorkflow {
            req: 1,
            path: repo.clone(),
            on: true,
        },
    )
    .await;
    let details = expect(&mut r, |m| match m {
        DaemonMsg::Repo { req: 1, repo } => Some(repo),
        DaemonMsg::Error {
            req: Some(1),
            message,
        } => panic!("{message}"),
        _ => None,
    })
    .await;
    let git = details.git.unwrap();
    assert!(git.on);
    assert_eq!(git.provider.as_deref(), Some("GitHub"));
    assert!(
        test_git(&repo, &["config", "--local", "hook.hex-pre-push.command"]).contains("hex-git")
    );

    send(
        &mut w,
        ClientMsg::PublishWork {
            req: 2,
            work: "w1".into(),
        },
    )
    .await;
    expect(&mut r, |m| match m {
        DaemonMsg::Done { req: 2 } => Some(()),
        DaemonMsg::Error {
            req: Some(2),
            message,
        } => panic!("{message}"),
        _ => None,
    })
    .await;
    let published = expect(&mut r, |m| match m {
        DaemonMsg::WorkUpdated { work }
            if work
                .publish
                .as_ref()
                .is_some_and(|p| p.state != "publishing") =>
        {
            Some(work)
        }
        _ => None,
    })
    .await;
    let p = published.publish.unwrap();
    assert_eq!(p.state, "published", "{:?}", p.message);
    assert_eq!(p.pr_number, Some(9));
    assert_eq!(
        p.pr_url.as_deref(),
        Some("https://github.com/acme/app/pull/9")
    );
    assert_eq!(test_git(&remote, &["rev-parse", "refs/heads/feat/a"]), head);
    let calls = std::fs::read_to_string(&log).unwrap();
    assert!(
        calls.contains("--repo\nacme/app\n--head\nfeat/a\n--base\nmain"),
        "{calls}"
    );
    assert!(calls.contains("--title\nfeat: add a\n"), "{calls}");
    assert!(calls.contains("--draft"), "{calls}");
    let body = std::fs::read_to_string(root.join("body.md")).unwrap();
    assert!(body.starts_with("## Summary\n\nAdds a."), "{body}");
    assert!(
        body.contains("**Plan:** PLAN.md revision 2: Add a"),
        "{body}"
    );
    assert!(
        body.contains("**Verified:** by Codex, nothing to fix"),
        "{body}"
    );
    drop(d);
}

/// Settings saves a custom tool to spells.toml, hexd picks it up straight
/// away, and its session gets the endpoint and the key (looked up at
/// launch, never stored).
#[tokio::test]
async fn custom_endpoints_are_saved_and_reach_the_session() {
    let d = start().await;
    let (mut r, mut w) = transport::connect_to(&d.addr).await.unwrap();
    let root = d.dir.as_ref().unwrap().path().to_path_buf();

    let edit = hex_protocol::SpellEdit {
        description: Some("env against a local server".into()),
        tool: None,
        cmd: Some("env".into()),
        endpoint: Some(hex_protocol::Endpoint {
            url: "http://localhost:9/v1".into(),
            key_cmd: Some("printf sk-e2e; printf -- -key".into()),
            model: Some("local-model".into()),
            ..Default::default()
        }),
    };
    send(
        &mut w,
        ClientMsg::SaveSpell {
            req: 7,
            name: "local".into(),
            spell: Some(edit.clone()),
        },
    )
    .await;
    let spells = expect(&mut r, |m| match m {
        DaemonMsg::Spells {
            req: Some(7),
            spells,
            ..
        } => Some(spells),
        DaemonMsg::Error { message, .. } => panic!("{message}"),
        _ => None,
    })
    .await;
    let local = spells.iter().find(|s| s.name == "local").expect("saved");
    assert!(local.custom);
    assert_eq!(local.endpoint, edit.endpoint);
    let file = std::fs::read_to_string(root.join("hex/spells.toml")).unwrap();
    assert!(!file.contains("sk-e2e-key"), "the key is never written");

    let id = spawn(&mut r, &mut w, 8, "local", &root).await;
    send(&mut w, ClientMsg::Attach { session: id }).await;
    expect_output(&mut r, id, "OPENAI_BASE_URL=http://localhost:9/v1").await;
    send(&mut w, ClientMsg::Attach { session: id }).await;
    expect_output(&mut r, id, "OPENAI_API_KEY=sk-e2e-key").await;
    send(&mut w, ClientMsg::Attach { session: id }).await;
    expect_output(&mut r, id, "OPENAI_MODEL=local-model").await;
}

/// Removing a piece of work ends its sessions and forgets it; ending
/// sessions removes them (running or not) without their exit coming back.
#[tokio::test]
async fn work_and_sessions_can_be_removed() {
    use hex_protocol::Stage;
    let d = start().await;
    let (mut r, mut w) = transport::connect_to(&d.addr).await.unwrap();
    let root = d.dir.as_ref().unwrap().path().to_path_buf();
    let folder = root.join("work");
    std::fs::create_dir_all(&folder).unwrap();
    send(
        &mut w,
        ClientMsg::Spawn {
            req: 1,
            spawn: SpawnRequest {
                spell: "fakeclaude".into(),
                cwd: Some(folder.clone()),
                cols: 120,
                rows: 30,
                team: Some("plan".into()),
                ..SpawnRequest::default()
            },
        },
    )
    .await;
    let work = stage_of(&mut r, Stage::Planning).await;
    let planner = work.planner.unwrap();

    send(
        &mut w,
        ClientMsg::RemoveWork {
            req: 2,
            work: work.id.clone(),
        },
    )
    .await;
    let mut removed = (false, false, false);
    expect(&mut r, |m| {
        match m {
            DaemonMsg::SessionRemoved { session } if session == planner => removed.0 = true,
            DaemonMsg::WorkRemoved { work: id } if id == work.id => removed.1 = true,
            DaemonMsg::Done { req: 2 } => removed.2 = true,
            DaemonMsg::Error { message, .. } => panic!("{message}"),
            _ => {}
        }
        (removed == (true, true, true)).then_some(())
    })
    .await;
    send(
        &mut w,
        ClientMsg::RemoveWork {
            req: 3,
            work: work.id.clone(),
        },
    )
    .await;
    expect(&mut r, |m| match m {
        DaemonMsg::Error { req: Some(3), .. } => Some(()),
        _ => None,
    })
    .await;

    // A running session and an exited one, ended together.
    let running = spawn(&mut r, &mut w, 4, "echo", &root).await;
    let done = spawn(&mut r, &mut w, 5, "ask", &root).await;
    send(&mut w, ClientMsg::Kill { session: done }).await;
    expect(&mut r, |m| match m {
        DaemonMsg::SessionUpdated { session }
            if session.id == done && matches!(session.state, AgentState::Exited { .. }) =>
        {
            Some(())
        }
        _ => None,
    })
    .await;
    send(
        &mut w,
        ClientMsg::EndSessions {
            req: 6,
            sessions: vec![running, done],
        },
    )
    .await;
    expect(&mut r, |m| match m {
        DaemonMsg::Done { req: 6 } => Some(()),
        _ => None,
    })
    .await;
    // Nothing about them after that: no exit notice brings one back.
    tokio::time::sleep(Duration::from_millis(500)).await;
    send(&mut w, ClientMsg::ListSessions).await;
    let (list, late) = {
        let mut late = Vec::new();
        let list = expect(&mut r, |m| match m {
            DaemonMsg::Sessions { sessions } => Some(sessions),
            DaemonMsg::SessionUpdated { session } => {
                late.push(session.id);
                None
            }
            _ => None,
        })
        .await;
        (list, late)
    };
    for id in [planner, running, done] {
        assert!(!list.iter().any(|s| s.id == id), "{id} is still listed");
        assert!(!late.contains(&id), "{id} was announced after removal");
    }
}

/// A session in a Docker sandbox (a stand-in sbx that runs it here): the
/// repo and git's covers are shared, it gets only its own variables (no
/// socket, no GitHub token, the endpoint key only in sbx's store), its
/// terminal has a size, and its sandbox stops when it ends and goes when
/// it's removed. Teams stay on this machine.
// Sandboxes are Linux-only in hex for now.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_session_runs_in_its_own_sandbox() {
    let d = start().await;
    let (mut r, mut w) = transport::connect_to(&d.addr).await.unwrap();
    let root = d.dir.as_ref().unwrap().path().to_path_buf();
    let repo = root.join("repo");
    std::fs::create_dir_all(repo.join("sub")).unwrap();
    let git = |args: &[&str]| {
        let ok = std::process::Command::new("git")
            .args(["-c", "core.hooksPath=/dev/null"])
            .args(args)
            .current_dir(&repo)
            .output()
            .unwrap();
        assert!(
            ok.status.success(),
            "{}",
            String::from_utf8_lossy(&ok.stderr)
        );
    };
    git(&["init", "-q", "-b", "base"]);
    git(&[
        "-c",
        "user.email=t@t",
        "-c",
        "user.name=t",
        "commit",
        "-q",
        "--allow-empty",
        "-m",
        "a",
    ]);
    git(&["switch", "-q", "-c", "feat/boxed"]);
    // hex's workflow on, with a remote: the host pushes what it commits.
    let remote = root.join("remote.git");
    let out = std::process::Command::new("git")
        .args(["init", "-q", "--bare"])
        .arg(&remote)
        .output()
        .unwrap();
    assert!(out.status.success());
    git(&["remote", "add", "origin", remote.to_str().unwrap()]);
    git(&["config", "hex.workflow", "true"]);

    send(&mut w, ClientMsg::SandboxStatus { req: 1 }).await;
    expect(&mut r, |m| match m {
        DaemonMsg::SandboxStatus {
            req: 1,
            ready,
            note,
            ..
        } => {
            assert!(ready, "{note:?}");
            Some(())
        }
        _ => None,
    })
    .await;

    send(
        &mut w,
        ClientMsg::Spawn {
            req: 2,
            spawn: SpawnRequest {
                spell: "boxed".into(),
                cwd: Some(repo.join("sub")),
                cols: 100,
                rows: 30,
                runtime: hex_protocol::Runtime::Sandbox,
                ..SpawnRequest::default()
            },
        },
    )
    .await;
    let info = expect(&mut r, |m| match m {
        DaemonMsg::Spawned { req: 2, session } => Some(session),
        DaemonMsg::Error {
            req: Some(2),
            message,
        } => panic!("{message}"),
        _ => None,
    })
    .await;
    let name = info.sandbox.clone().expect("it says which sandbox");
    assert!(name.starts_with("hex-repo-"), "{name}");
    send(&mut w, ClientMsg::Attach { session: info.id }).await;
    // The agent sees a placeholder, which sbx swaps for the key.
    expect_output(
        &mut r,
        info.id,
        &format!(
            "in:1:nosock:nogh:30 100:hex-key-{}:https://agent.example.test/v1",
            name.trim_start_matches("hex-")
        ),
    )
    .await;

    let calls = std::fs::read_to_string(root.join("bin/sbx-calls")).unwrap();
    let repo_path = dunce::canonicalize(&repo).unwrap();
    let create = calls
        .lines()
        .find(|l| l.starts_with("create "))
        .expect("it created the sandbox");
    assert!(
        create.starts_with(&format!(
            "create --name {name} --static-mcp none shell {} ",
            repo_path.display()
        )),
        "{create}"
    );
    let git_dir = repo_path.join(".git");
    for cover in ["config", "hooks", "info"] {
        assert!(
            create.contains(&format!(":{}:ro", git_dir.join(cover).display())),
            "{cover} isn't covered: {create}"
        );
    }
    assert!(calls.contains(&format!(
        "secret set-custom --sandbox {name} --host agent.example.test --env OPENAI_API_KEY --placeholder hex-key-{} --value-stdin",
        name.trim_start_matches("hex-")
    )));
    assert!(calls.contains(&format!(
        "policy allow network --sandbox {name} agent.example.test:443"
    )));
    // The key reached sbx's store, and nothing else.
    assert_eq!(
        std::fs::read_to_string(root.join("bin/sbx-secret")).unwrap(),
        "sk-boxed-test"
    );
    assert!(!calls.contains("sk-boxed-test"));
    let plan =
        std::fs::read_to_string(root.join(format!("state/sandbox/{name}/launch.json"))).unwrap();
    assert!(!plan.contains("sk-boxed-test"));

    let called = |what: String| {
        let root = root.clone();
        async move {
            for _ in 0..50 {
                let calls = std::fs::read_to_string(root.join("bin/sbx-calls")).unwrap();
                if calls.lines().any(|l| l.starts_with(&what)) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            panic!("sbx wasn't asked to {what}");
        }
    };
    // It tries a host its policy doesn't cover: a card on the session, and
    // the answer goes back to sbx.
    std::fs::write(
        root.join("bin/sbx-approvals"),
        format!(
            r#"[{{"id":"network:t1","sandbox_name":"{name}","title":"pypi.org:443","detail":"no matching allow rule","options":[{{"id":"allow"}},{{"id":"dismiss"}}]}}]"#
        ),
    )
    .unwrap();
    let card = expect(&mut r, |m| match m {
        DaemonMsg::ApprovalRequest { approval } => Some(approval),
        _ => None,
    })
    .await;
    assert!(card.title.contains("pypi.org:443"), "{}", card.title);
    send(
        &mut w,
        ClientMsg::Approve {
            id: card.id,
            allow: true,
            choices: Default::default(),
            reason: None,
        },
    )
    .await;
    called("policy approval respond network:t1 --option allow".into()).await;

    // It commits (inside, where it can't push): hexd pushes from here.
    tokio::time::sleep(Duration::from_millis(2500)).await;
    git(&[
        "-c",
        "user.email=t@t",
        "-c",
        "user.name=t",
        "commit",
        "-q",
        "--allow-empty",
        "-m",
        "boxed",
    ]);
    let mut pushed = String::new();
    for _ in 0..60 {
        let out = std::process::Command::new("git")
            .args(["log", "-1", "--format=%s", "feat/boxed"])
            .current_dir(&remote)
            .output()
            .unwrap();
        pushed = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        if pushed == "boxed" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert_eq!(pushed, "boxed", "the host didn't push the sandbox's commit");

    // A shell in its sandbox, to look around: a session of its own.
    send(
        &mut w,
        ClientMsg::SandboxShell {
            req: 5,
            session: info.id,
        },
    )
    .await;
    let shell = expect(&mut r, |m| match m {
        DaemonMsg::Spawned { req: 5, session } => Some(session),
        DaemonMsg::Error {
            req: Some(5),
            message,
        } => panic!("{message}"),
        _ => None,
    })
    .await;
    assert_eq!(shell.spell, format!("shell in {name}"));
    assert!(
        shell.sandbox.is_none(),
        "the shell isn't a sandboxed session"
    );
    called(format!(
        "exec -it -w {} {name} bash -l",
        repo.join("sub").display()
    ))
    .await;

    // The sandboxes list shows it as this running session's, and won't
    // touch it from there.
    std::fs::write(
        root.join("bin/sbx-ls"),
        format!(
            r#"[{{"name":"{name}","agent":"shell","status":"running","created_at":"2026-12-01T10:00:00Z","workspaces":["{}"]}},{{"name":"someone-elses","agent":"claude","status":"stopped"}}]"#,
            repo.display()
        ),
    )
    .unwrap();
    send(&mut w, ClientMsg::ListSandboxes { req: 7 }).await;
    let listed = expect(&mut r, |m| match m {
        DaemonMsg::Sandboxes {
            req: 7, sandboxes, ..
        } => Some(sandboxes),
        _ => None,
    })
    .await;
    let ours = listed
        .iter()
        .find(|b| b.name == name && !b.cloud)
        .expect("its sandbox is listed");
    assert_eq!(ours.session, Some(info.id));
    assert!(ours.live && ours.status == "running");
    assert!(
        listed
            .iter()
            .any(|b| b.name == "someone-elses" && b.session.is_none() && !b.live)
    );
    send(
        &mut w,
        ClientMsg::SandboxAction {
            req: 8,
            name: name.clone(),
            cloud: false,
            action: hex_protocol::SandboxAction::Remove,
        },
    )
    .await;
    expect(&mut r, |m| match m {
        DaemonMsg::Error {
            req: Some(8),
            message,
        } => {
            assert!(message.contains("running session"), "{message}");
            Some(())
        }
        _ => None,
    })
    .await;
    // One that isn't hex's goes as asked.
    send(
        &mut w,
        ClientMsg::SandboxAction {
            req: 9,
            name: "someone-elses".into(),
            cloud: false,
            action: hex_protocol::SandboxAction::Remove,
        },
    )
    .await;
    expect(&mut r, |m| {
        matches!(m, DaemonMsg::Done { req: 9 }).then_some(())
    })
    .await;
    called("rm --force someone-elses".to_owned()).await;
    let _ = std::fs::remove_file(root.join("bin/sbx-ls"));

    // Ended: its sandbox stops. Removed: its sandbox goes.
    send(&mut w, ClientMsg::Kill { session: info.id }).await;
    expect(&mut r, |m| match m {
        DaemonMsg::SessionUpdated { session }
            if session.id == info.id && matches!(session.state, AgentState::Exited { .. }) =>
        {
            Some(())
        }
        _ => None,
    })
    .await;
    called(format!("stop {name}")).await;
    send(
        &mut w,
        ClientMsg::EndSessions {
            req: 3,
            sessions: vec![info.id],
        },
    )
    .await;
    called(format!("rm --force {name}")).await;
    assert!(
        !root
            .join(format!("state/sandbox/{name}/sandbox.json"))
            .exists()
    );

    // A team reaches hexd's tools through sbx's MCP gateway: its own
    // server, registered for this session, the sandbox's only one.
    send(
        &mut w,
        ClientMsg::Spawn {
            req: 4,
            spawn: SpawnRequest {
                spell: "fakeclaude".into(),
                cwd: Some(repo.clone()),
                cols: 80,
                rows: 24,
                team: Some("plan".into()),
                runtime: hex_protocol::Runtime::Sandbox,
                ..SpawnRequest::default()
            },
        },
    )
    .await;
    let team = expect(&mut r, |m| match m {
        DaemonMsg::Spawned { req: 4, session } => Some(session),
        DaemonMsg::Error {
            req: Some(4),
            message,
        } => panic!("{message}"),
        _ => None,
    })
    .await;
    let boxed = team.sandbox.clone().unwrap();
    let server = format!("{boxed}-tools");
    called(format!("mcp add {server} --command ")).await;
    let calls = std::fs::read_to_string(root.join("bin/sbx-calls")).unwrap();
    let add = calls
        .lines()
        .find(|l| l.starts_with(&format!("mcp add {server} ")))
        .unwrap();
    assert!(
        add.contains(&format!(
            "--args mcp,--team,--gateway,--session,{},--socket,{}",
            team.id, d.addr
        )),
        "{add}"
    );
    called(format!(
        "create --name {boxed} --static-mcp {server} claude "
    ))
    .await;
    // Claude's "hex" server is the gateway, not a command here.
    send(&mut w, ClientMsg::Attach { session: team.id }).await;
    let mut seen = Vec::new();
    timeout(Duration::from_secs(10), async {
        loop {
            let frame = r.next().await.unwrap().unwrap();
            if let DaemonMsg::Output { session, data } = transport::decode(&frame).unwrap()
                && session == team.id
            {
                seen.extend(data);
                if String::from_utf8_lossy(&seen).contains("--append-system-prompt") {
                    break;
                }
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{}", String::from_utf8_lossy(&seen)));
    let out = String::from_utf8_lossy(&seen).into_owned();
    assert!(
        out.contains(r#""url":"http://mcp-gateway.docker.internal/mcp""#),
        "{out}"
    );
    assert!(!out.contains("HEX_SOCKET"), "{out}");
    send(
        &mut w,
        ClientMsg::EndSessions {
            req: 5,
            sessions: vec![team.id],
        },
    )
    .await;
    called(format!("mcp rm {server} -f")).await;

    // Not from Docker's cloud yet.
    send(
        &mut w,
        ClientMsg::Spawn {
            req: 6,
            spawn: SpawnRequest {
                spell: "fakeclaude".into(),
                cwd: Some(repo.clone()),
                cols: 80,
                rows: 24,
                team: Some("plan".into()),
                runtime: hex_protocol::Runtime::Cloud,
                ..SpawnRequest::default()
            },
        },
    )
    .await;
    expect(&mut r, |m| match m {
        DaemonMsg::Error {
            req: Some(6),
            message,
        } => {
            assert!(message.contains("not in Docker's cloud"), "{message}");
            Some(())
        }
        _ => None,
    })
    .await;
}

/// A project's sandbox kit (docs/KITS.md): asked about before its first
/// use and whenever it changes, then built in sbx's builder sandbox and
/// layered over the agent's kit.
// Sandboxes are Linux-only in hex for now.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_project_kit_is_approved_then_used() {
    let d = start().await;
    let (mut r, mut w) = transport::connect_to(&d.addr).await.unwrap();
    let root = d.dir.as_ref().unwrap().path().to_path_buf();
    let repo = root.join("kitted");
    let kit = repo.join(".hex/sandbox");
    std::fs::create_dir_all(&kit).unwrap();
    test_git(&repo, &["init", "--quiet", "--template=", "-b", "work"]);
    std::fs::write(
        kit.join("tools.yaml"),
        "schemaVersion: \"3\"\nkind: mixin\ndisplayName: Node tools\nprovides: [\"node@22.11.0\"]\ncapabilities:\n  - type: com.docker.sandbox/network-policy@1\n    config:\n      runtime:\n        allow: [registry.npmjs.org:443]\n",
    )
    .unwrap();
    std::fs::write(kit.join("tools.dockerfile"), "FROM scratch\n").unwrap();
    let spawn = |req: u64| ClientMsg::Spawn {
        req,
        spawn: SpawnRequest {
            spell: "boxed".into(),
            cwd: Some(repo.clone()),
            cols: 80,
            rows: 24,
            runtime: hex_protocol::Runtime::Sandbox,
            ..SpawnRequest::default()
        },
    };
    let answer = |id: u64, allow: bool| ClientMsg::Approve {
        id,
        allow,
        choices: Default::default(),
        reason: None,
    };

    // First use: a card that says what it installs and what it may reach.
    send(&mut w, spawn(1)).await;
    let a = expect(&mut r, |m| match m {
        DaemonMsg::ApprovalRequest { approval } => Some(approval),
        DaemonMsg::Spawned { .. } => panic!("started without asking"),
        _ => None,
    })
    .await;
    let shown = format!("{} {:?}", a.title, a.details);
    assert!(a.title.contains("kitted's sandbox kit"), "{shown}");
    assert!(shown.contains("node@22.11.0"), "{shown}");
    assert!(shown.contains("registry.npmjs.org:443"), "{shown}");
    assert!(shown.contains("can't restrict network access"), "{shown}");
    send(&mut w, answer(a.id, true)).await;
    let first = expect(&mut r, |m| match m {
        DaemonMsg::Spawned { req: 1, session } => Some(session),
        DaemonMsg::Error { message, .. } => panic!("{message}"),
        _ => None,
    })
    .await;
    let name = first.sandbox.clone().unwrap();
    let calls_with = |what: String| {
        let root = root.clone();
        async move {
            for _ in 0..50 {
                let calls = std::fs::read_to_string(root.join("bin/sbx-calls")).unwrap_or_default();
                if let Some(i) = calls.lines().position(|l| l.starts_with(&what)) {
                    return (
                        calls.lines().nth(i).unwrap().to_owned(),
                        calls.lines().nth(i + 1).map(str::to_owned),
                    );
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            panic!("sbx wasn't asked to {what}");
        }
    };
    let (create, next) = calls_with(format!("create --name {name} ")).await;
    let staged = root.join(format!("state/sandbox/{name}/kit"));
    assert!(
        create.contains(&format!("--kit {} shell ", staged.display())),
        "{create}"
    );
    assert_eq!(next.as_deref(), Some("env SBX_KIT_BUILDER=sandbox"));
    assert!(staged.join("tools.dockerfile").is_file());

    // The same kit again: no card.
    send(&mut w, spawn(2)).await;
    expect(&mut r, |m| match m {
        DaemonMsg::Spawned { req: 2, .. } => Some(()),
        DaemonMsg::ApprovalRequest { .. } => panic!("asked again about the same kit"),
        DaemonMsg::Error { message, .. } => panic!("{message}"),
        _ => None,
    })
    .await;

    // Changed: asked again; turned down, no session.
    std::fs::write(kit.join("tools.dockerfile"), "FROM scratch\nCOPY x /x\n").unwrap();
    send(&mut w, spawn(3)).await;
    let a = expect(&mut r, |m| match m {
        DaemonMsg::ApprovalRequest { approval } => Some(approval),
        DaemonMsg::Spawned { .. } => panic!("started without asking"),
        _ => None,
    })
    .await;
    send(&mut w, answer(a.id, false)).await;
    expect(&mut r, |m| match m {
        DaemonMsg::Error {
            req: Some(3),
            message,
        } => {
            assert!(message.contains("wasn't allowed"), "{message}");
            Some(())
        }
        DaemonMsg::Spawned { req: 3, .. } => panic!("started anyway"),
        _ => None,
    })
    .await;

    // What hex doesn't support is refused before anything runs.
    std::fs::write(
        kit.join("tools.yaml"),
        "schemaVersion: \"3\"\nkind: mixin\ncapabilities:\n  - type: com.docker.sandbox/credentials@1\n    config: {}\n",
    )
    .unwrap();
    send(&mut w, spawn(4)).await;
    expect(&mut r, |m| match m {
        DaemonMsg::Error {
            req: Some(4),
            message,
        } => {
            assert!(message.contains("credentials@1"), "{message}");
            Some(())
        }
        DaemonMsg::ApprovalRequest { .. } => panic!("asked about a kit hex can't use"),
        _ => None,
    })
    .await;
}

/// The developer's own kits (docs/KITS.md): for the folders settings
/// name, asked about with the project's on one card, and layered between
/// the agent's kit and the project's, commands and all.
// Sandboxes are Linux-only in hex for now.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn own_kits_go_beneath_the_project_kit_where_wanted() {
    let d = start().await;
    let (mut r, mut w) = transport::connect_to(&d.addr).await.unwrap();
    let root = d.dir.as_ref().unwrap().path().to_path_buf();
    let repo = root.join("web");
    let kit = repo.join(".hex/sandbox");
    std::fs::create_dir_all(&kit).unwrap();
    test_git(&repo, &["init", "--quiet", "--template=", "-b", "work"]);
    std::fs::write(
        kit.join("tools.yaml"),
        "schemaVersion: \"3\"\nkind: mixin\ndisplayName: Web tools\nprovides: [\"just@1.36.0\"]\n",
    )
    .unwrap();
    let own = |name: &str, yaml: &str| {
        let dir = root.join("mykits").join(name);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("{name}.yaml")), yaml).unwrap();
        dir
    };
    let node = own(
        "node",
        "schemaVersion: \"3\"\nkind: mixin\ndisplayName: My node\nprovides: [\"node@22.11.0\"]\ncapabilities:\n  - type: com.docker.sandbox/network-policy@1\n    config:\n      install: { allow: [registry.npmjs.org:443] }\n  - type: com.docker.sandbox/lifecycle@1\n    config:\n      startup:\n        - command: npm install --no-audit\n",
    );
    let maven = own(
        "maven",
        "schemaVersion: \"3\"\nkind: mixin\ndisplayName: My maven\nprovides: [\"maven@3.9.9\"]\n",
    );
    let canonical = dunce::canonicalize(&repo).unwrap();
    let settings = root.join("hex/settings.toml");
    let base = std::fs::read_to_string(&settings).unwrap_or_default();
    std::fs::write(
        &settings,
        format!(
            "{base}\n[[sandbox.kits]]\npath = \"{}\"\nfolders = [\"{}\"]\n[[sandbox.kits]]\npath = \"{}\"\nfolders = [\"{}\"]\n",
            node.display(),
            canonical.display(),
            maven.display(),
            root.join("elsewhere").display()
        ),
    )
    .unwrap();
    send(
        &mut w,
        ClientMsg::Spawn {
            req: 1,
            spawn: SpawnRequest {
                spell: "boxed".into(),
                cwd: Some(repo.clone()),
                cols: 80,
                rows: 24,
                runtime: hex_protocol::Runtime::Sandbox,
                ..SpawnRequest::default()
            },
        },
    )
    .await;
    let a = expect(&mut r, |m| match m {
        DaemonMsg::ApprovalRequest { approval } => Some(approval),
        DaemonMsg::Spawned { .. } => panic!("started without asking"),
        DaemonMsg::Error { message, .. } => panic!("{message}"),
        _ => None,
    })
    .await;
    let shown = format!("{} {:?}", a.title, a.details);
    assert_eq!(a.title, "Use your sandbox kit and web's sandbox kit?");
    assert!(shown.contains("My node"), "{shown}");
    assert!(shown.contains("npm install --no-audit"), "{shown}");
    assert!(shown.contains("registry.npmjs.org:443"), "{shown}");
    assert!(!shown.contains("maven"), "{shown}");
    send(
        &mut w,
        ClientMsg::Approve {
            id: a.id,
            allow: true,
            choices: Default::default(),
            reason: None,
        },
    )
    .await;
    let s = expect(&mut r, |m| match m {
        DaemonMsg::Spawned { req: 1, session } => Some(session),
        DaemonMsg::Error { message, .. } => panic!("{message}"),
        _ => None,
    })
    .await;
    let name = s.sandbox.clone().unwrap();
    let mut create = String::new();
    for _ in 0..50 {
        let calls = std::fs::read_to_string(root.join("bin/sbx-calls")).unwrap_or_default();
        if let Some(l) = calls
            .lines()
            .find(|l| l.starts_with(&format!("create --name {name} ")))
        {
            create = l.to_owned();
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let dir = root.join(format!("state/sandbox/{name}"));
    assert!(
        create.contains(&format!(
            "--kit {} --kit {} shell ",
            dir.join("own-kits/0").display(),
            dir.join("kit").display()
        )),
        "{create}"
    );
    assert!(dir.join("own-kits/0/node.yaml").is_file());
}

/// The cast dialog's sandbox tab: which kits a folder's sandbox would
/// get, in order, and which hex will ask about. Nothing is built.
#[tokio::test]
async fn a_folders_sandbox_kits_are_listed() {
    let d = start().await;
    let (mut r, mut w) = transport::connect_to(&d.addr).await.unwrap();
    let root = d.dir.as_ref().unwrap().path().to_path_buf();
    let repo = root.join("web");
    std::fs::create_dir_all(repo.join(".hex/sandbox")).unwrap();
    test_git(&repo, &["init", "--quiet", "--template=", "-b", "work"]);
    std::fs::write(
        repo.join(".hex/sandbox/tools.yaml"),
        "schemaVersion: \"3\"\nkind: mixin\ndisplayName: Web tools\nprovides: [\"just@1.36.0\"]\n",
    )
    .unwrap();
    let mine = root.join("mykits/node");
    std::fs::create_dir_all(&mine).unwrap();
    std::fs::write(
        mine.join("node.yaml"),
        "schemaVersion: \"3\"\nkind: mixin\ndisplayName: My node\nprovides: [\"node@22.11.0\"]\n",
    )
    .unwrap();
    let settings = root.join("hex/settings.toml");
    let base = std::fs::read_to_string(&settings).unwrap_or_default();
    std::fs::write(
        &settings,
        format!("{base}\n[[sandbox.kits]]\npath = \"{}\"\n", mine.display()),
    )
    .unwrap();
    send(
        &mut w,
        ClientMsg::SandboxKits {
            req: 1,
            folder: repo.clone(),
        },
    )
    .await;
    let kits = expect(&mut r, |m| match m {
        DaemonMsg::SandboxKits { req: 1, kits } => Some(kits),
        DaemonMsg::Error { message, .. } => panic!("{message}"),
        _ => None,
    })
    .await;
    let shown: Vec<_> = kits
        .iter()
        .map(|k| (k.layer.as_str(), k.name.as_str(), k.asks))
        .collect();
    assert_eq!(
        shown,
        [("yours", "My node", true), ("project", "Web tools", true)]
    );
    assert!(kits[1].detail.contains("just@1.36.0"), "{:?}", kits[1]);
    assert!(
        !root.join("bin/sbx-calls").exists(),
        "sbx wasn't asked anything"
    );
}

/// The org's kit (docs/KITS.md, Phase 2): pinned and signed, checked with
/// sbx, asked about with the project's on one card, and layered beneath
/// it; a project can opt out, and an unsigned one stops the session.
// Sandboxes are Linux-only in hex for now.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn the_org_kit_is_checked_and_layered_beneath_the_project_kit() {
    let d = start().await;
    let (mut r, mut w) = transport::connect_to(&d.addr).await.unwrap();
    let root = d.dir.as_ref().unwrap().path().to_path_buf();
    let repo = root.join("orgapp");
    let kit = repo.join(".hex/sandbox");
    std::fs::create_dir_all(&kit).unwrap();
    test_git(&repo, &["init", "--quiet", "--template=", "-b", "work"]);
    std::fs::write(
        kit.join("tools.yaml"),
        "schemaVersion: \"3\"\nkind: mixin\nprovides: [\"just@1.36.0\"]\n",
    )
    .unwrap();
    let reference = "docker.io/acme/devbox@sha256:0123abcd";
    let settings = root.join("hex/settings.toml");
    let base = std::fs::read_to_string(&settings).unwrap();
    std::fs::write(
        &settings,
        format!("{base}\n[sandbox.org_kit]\nref = \"{reference}\"\nkey = \"/keys/acme.pub\"\n"),
    )
    .unwrap();
    let spawn = |req: u64| ClientMsg::Spawn {
        req,
        spawn: SpawnRequest {
            spell: "boxed".into(),
            cwd: Some(repo.clone()),
            cols: 80,
            rows: 24,
            runtime: hex_protocol::Runtime::Sandbox,
            ..SpawnRequest::default()
        },
    };
    send(&mut w, spawn(1)).await;
    let a = expect(&mut r, |m| match m {
        DaemonMsg::ApprovalRequest { approval } => Some(approval),
        DaemonMsg::Error { message, .. } => panic!("{message}"),
        DaemonMsg::Spawned { .. } => panic!("started without asking"),
        _ => None,
    })
    .await;
    let shown = format!("{} {:?}", a.title, a.details);
    assert!(a.title.contains("org's and orgapp's"), "{shown}");
    assert!(
        shown.contains("Acme devbox") && shown.contains("signature checked"),
        "{shown}"
    );
    assert!(
        shown.contains("git.acme.test:443") && shown.contains("just@1.36.0"),
        "{shown}"
    );
    send(
        &mut w,
        ClientMsg::Approve {
            id: a.id,
            allow: true,
            choices: Default::default(),
            reason: None,
        },
    )
    .await;
    let info = expect(&mut r, |m| match m {
        DaemonMsg::Spawned { req: 1, session } => Some(session),
        DaemonMsg::Error { message, .. } => panic!("{message}"),
        _ => None,
    })
    .await;
    let name = info.sandbox.unwrap();
    let calls = || std::fs::read_to_string(root.join("bin/sbx-calls")).unwrap_or_default();
    let mut create = None;
    for _ in 0..50 {
        create = calls()
            .lines()
            .find(|l| l.starts_with(&format!("create --name {name} ")))
            .map(str::to_owned);
        if create.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let create = create.expect("it made the sandbox");
    let staged = root.join(format!("state/sandbox/{name}/kit"));
    assert!(
        create.contains(&format!(
            "--kit {reference} --kit {} shell ",
            staged.display()
        )),
        "the org's kit, then the project's: {create}"
    );
    assert!(
        calls().contains(&format!(
            "kit verify {reference} --json --key /keys/acme.pub"
        )),
        "{}",
        calls()
    );

    // Approved now: no card. Unsigned: no session.
    std::fs::write(root.join("bin/sbx-kit-unsigned"), "").unwrap();
    send(&mut w, spawn(2)).await;
    expect(&mut r, |m| match m {
        DaemonMsg::Error {
            req: Some(2),
            message,
        } => {
            assert!(message.contains("signature check"), "{message}");
            Some(())
        }
        DaemonMsg::Spawned { req: 2, .. } => panic!("started with an unsigned org kit"),
        DaemonMsg::ApprovalRequest { .. } => panic!("asked again"),
        _ => None,
    })
    .await;

    // The project opts out: no org kit, no check.
    let canonical = dunce::canonicalize(&repo).unwrap();
    std::fs::write(
        &settings,
        format!(
            "{base}\n[sandbox.org_kit]\nref = \"{reference}\"\nkey = \"/keys/acme.pub\"\n[sandbox.org_kit.projects]\n\"{}\" = \"off\"\n",
            canonical.display()
        ),
    )
    .unwrap();
    send(&mut w, spawn(3)).await;
    let other = expect(&mut r, |m| match m {
        DaemonMsg::Spawned { req: 3, session } => Some(session),
        DaemonMsg::Error { message, .. } => panic!("{message}"),
        DaemonMsg::ApprovalRequest { .. } => panic!("asked about an org kit it opted out of"),
        _ => None,
    })
    .await;
    let other = other.sandbox.unwrap();
    for _ in 0..50 {
        if calls()
            .lines()
            .any(|l| l.starts_with(&format!("create --name {other} ")))
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let create = calls()
        .lines()
        .find(|l| l.starts_with(&format!("create --name {other} ")))
        .unwrap()
        .to_owned();
    assert!(!create.contains(reference), "{create}");
}

/// A plan made in a sandbox is built in one: the builder runs where its
/// planner did, with its own registered tools server.
// Sandboxes are Linux-only in hex for now.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_sandboxed_plan_is_built_in_a_sandbox() {
    let d = start().await;
    let (mut r, mut w) = transport::connect_to(&d.addr).await.unwrap();
    let root = d.dir.as_ref().unwrap().path().to_path_buf();
    let repo = root.join("planned");
    std::fs::create_dir_all(&repo).unwrap();
    test_git(&repo, &["init", "--quiet", "--template=", "-b", "work"]);
    test_git(
        &repo,
        &[
            "-c",
            "user.email=t@t",
            "-c",
            "user.name=t",
            "commit",
            "--quiet",
            "--allow-empty",
            "-m",
            "start",
        ],
    );
    send(
        &mut w,
        ClientMsg::Spawn {
            req: 1,
            spawn: SpawnRequest {
                spell: "fakeclaude".into(),
                cwd: Some(repo.clone()),
                cols: 80,
                rows: 24,
                team: Some("plan".into()),
                runtime: hex_protocol::Runtime::Sandbox,
                ..SpawnRequest::default()
            },
        },
    )
    .await;
    let planner = expect(&mut r, |m| match m {
        DaemonMsg::Spawned { req: 1, session } => Some(session),
        DaemonMsg::Error {
            req: Some(1),
            message,
        } => panic!("{message}"),
        _ => None,
    })
    .await;
    assert!(planner.sandbox.is_some());
    // It saves a plan (as the tools server sbx runs for it would).
    let mut mcp = tokio::process::Command::new(env!("CARGO_BIN_EXE_hexd"))
        .args([
            "mcp",
            "--team",
            "--gateway",
            "--session",
            &planner.id.to_string(),
            "--socket",
            &d.addr,
        ])
        .env("HEX_CONFIG_DIR", root.join("hex"))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt};
    let mut stdin = mcp.stdin.take().unwrap();
    let mut lines = tokio::io::BufReader::new(mcp.stdout.take().unwrap()).lines();
    let msg = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "save_plan", "arguments": {"plan": "# Boxed plan\n\nBuild it boxed."}}});
    stdin
        .write_all(format!("{msg}\n").as_bytes())
        .await
        .unwrap();
    let reply = timeout(Duration::from_secs(10), lines.next_line())
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(!reply.contains(r#""isError":true"#), "{reply}");
    let _ = mcp.kill().await;

    send(
        &mut w,
        ClientMsg::BuildFromPlan {
            req: 2,
            folder: repo.clone(),
            revision: None,
            spell: Some("fakeclaude".into()),
            team: None,
            branch: None,
        },
    )
    .await;
    let builder = expect(&mut r, |m| match m {
        DaemonMsg::Spawned { req: 2, session } => Some(session),
        DaemonMsg::Error { message, .. } => panic!("{message}"),
        _ => None,
    })
    .await;
    let boxed = builder
        .sandbox
        .clone()
        .expect("the builder is in a sandbox");
    assert_ne!(
        Some(&boxed),
        planner.sandbox.as_ref(),
        "a sandbox of its own"
    );
    assert!(!builder.cloud);
    for _ in 0..50 {
        let calls = std::fs::read_to_string(root.join("bin/sbx-calls")).unwrap_or_default();
        if calls.lines().any(|l| {
            l.starts_with(&format!("mcp add {boxed}-tools "))
                && l.contains(&format!("--team,--gateway,--session,{}", builder.id))
        }) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!(
        "the builder's tools weren't registered:\n{}",
        std::fs::read_to_string(root.join("bin/sbx-calls")).unwrap_or_default()
    );
}

/// Live, with Docker Sandboxes installed and signed in
/// (`HEX_LIVE_SBX=1 cargo test -p hexd --test e2e -- --ignored live_sandbox`):
/// in a worktree, the agent commits but can't change git's config; the
/// sandbox stops when the session ends and goes when it's removed.
#[tokio::test]
#[ignore]
async fn live_sandbox_commits_in_a_worktree_and_is_cleaned_up() {
    assert!(
        std::env::var_os("HEX_LIVE_SBX").is_some(),
        "set HEX_LIVE_SBX=1"
    );
    // Not under the temp folder's root-owned parents in the VM: a folder of
    // the test's own under the target dir.
    let base = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("live-sbx");
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    let d = start_in(tempfile::tempdir_in(&base).unwrap()).await;
    let (mut r, mut w) = transport::connect_to(&d.addr).await.unwrap();
    let root = d.dir.as_ref().unwrap().path().to_path_buf();
    let main = root.join("main");
    std::fs::create_dir_all(&main).unwrap();
    let git = |dir: &std::path::Path, args: &[&str]| {
        let out = std::process::Command::new("git")
            .args(["-c", "core.hooksPath=/dev/null"])
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    git(&main, &["init", "-q", "-b", "base"]);
    std::fs::write(main.join("a"), "a").unwrap();
    git(&main, &["add", "a"]);
    git(
        &main,
        &[
            "-c",
            "user.email=t@t",
            "-c",
            "user.name=t",
            "commit",
            "-qm",
            "a",
        ],
    );
    git(
        &main,
        &["worktree", "add", "-q", "../wt", "-b", "feat/boxed"],
    );
    std::fs::write(
        main.join(".git/hooks/post-commit"),
        "#!/bin/sh\necho HOST-HOOK-RAN\n",
    )
    .unwrap();
    let config_before = std::fs::read_to_string(main.join(".git/config")).unwrap();

    send(
        &mut w,
        ClientMsg::Spawn {
            req: 1,
            spawn: SpawnRequest {
                spell: "livebox".into(),
                cwd: Some(root.join("wt")),
                cols: 100,
                rows: 30,
                runtime: hex_protocol::Runtime::Sandbox,
                ..SpawnRequest::default()
            },
        },
    )
    .await;
    let info = expect(&mut r, |m| match m {
        DaemonMsg::Spawned { req: 1, session } => Some(session),
        DaemonMsg::Error {
            req: Some(1),
            message,
        } => panic!("{message}"),
        _ => None,
    })
    .await;
    let name = info.sandbox.clone().unwrap();
    send(&mut w, ClientMsg::Attach { session: info.id }).await;
    let mut seen = Vec::new();
    timeout(Duration::from_secs(180), async {
        loop {
            let frame = r.next().await.unwrap().unwrap();
            if let DaemonMsg::Output { session, data } = transport::decode(&frame).unwrap()
                && session == info.id
            {
                seen.extend(data);
                if String::from_utf8_lossy(&seen).contains("done:boxed") {
                    break;
                }
            }
        }
    })
    .await
    .unwrap_or_else(|_| panic!("no output: {}", String::from_utf8_lossy(&seen)));
    let out = String::from_utf8_lossy(&seen).into_owned();
    assert!(out.contains("config:readonly"), "{out}");
    assert!(out.contains("hooks:0"), "{out}");
    assert!(out.contains("commit:ok"), "{out}");
    assert!(!out.contains("HOST-HOOK-RAN"), "{out}");
    assert_eq!(
        std::fs::read_to_string(main.join(".git/config")).unwrap(),
        config_before
    );
    // The commit made inside is on the branch here.
    let log = git(&main, &["log", "--format=%s", "feat/boxed"]);
    assert!(log.starts_with("boxed"), "{log}");

    let sbx_state = |name: String| {
        let out = std::process::Command::new(
            std::env::var_os("HEX_SBX")
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| dirs::home_dir().unwrap().join(".docker/sbx/bin/sbx")),
        )
        .args(["ls", "--json"])
        .output()
        .unwrap();
        let all: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
        all.as_array()
            .unwrap()
            .iter()
            .find(|s| s["name"] == name.as_str())
            .map(|s| s["status"].as_str().unwrap_or_default().to_owned())
    };
    send(&mut w, ClientMsg::Kill { session: info.id }).await;
    let mut stopped = false;
    for _ in 0..60 {
        if sbx_state(name.clone()).as_deref() == Some("stopped") {
            stopped = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    assert!(stopped, "{name} didn't stop: {:?}", sbx_state(name.clone()));
    send(
        &mut w,
        ClientMsg::EndSessions {
            req: 2,
            sessions: vec![info.id],
        },
    )
    .await;
    let mut gone = false;
    for _ in 0..60 {
        if sbx_state(name.clone()).is_none() {
            gone = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    assert!(gone, "{name} wasn't removed");
}

/// Live, in a real local sandbox (no prompt sent): a project with the
/// starter kit (docs/examples/sandbox-kit) is asked about, built in sbx's
/// builder sandbox, and its tool is there for the agent, which hex's
/// instructions tell about it.
#[tokio::test]
#[ignore]
async fn live_sandbox_project_kit_tools_are_ready() {
    assert!(
        std::env::var_os("HEX_LIVE_SBX").is_some(),
        "set HEX_LIVE_SBX=1"
    );
    let base = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("live-sbx-kit");
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    let d = start_in(tempfile::tempdir_in(&base).unwrap()).await;
    let (mut r, mut w) = transport::connect_to(&d.addr).await.unwrap();
    let root = d.dir.as_ref().unwrap().path().to_path_buf();
    let project = root.join("project");
    let kit = project.join(".hex/sandbox");
    std::fs::create_dir_all(&kit).unwrap();
    let starter =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/examples/sandbox-kit");
    for f in ["tools.yaml", "tools.dockerfile"] {
        std::fs::copy(starter.join(f), kit.join(f)).unwrap();
    }
    let out = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&project)
        .output()
        .unwrap();
    assert!(out.status.success());
    // With HEX_LIVE_ORG_KIT (a signed `…@sha256:` mixin that installs
    // acme-check) and HEX_LIVE_ORG_KIT_KEY, the org's kit goes beneath it.
    let org = std::env::var("HEX_LIVE_ORG_KIT")
        .ok()
        .zip(std::env::var("HEX_LIVE_ORG_KIT_KEY").ok());
    // With HEX_LIVE_OWN_KIT=1, docs/examples/node-kit is the developer's
    // own kit for this project, which has a package.json.
    let own = std::env::var_os("HEX_LIVE_OWN_KIT").is_some();
    if own {
        let settings = root.join("hex/settings.toml");
        let base = std::fs::read_to_string(&settings).unwrap_or_default();
        let node = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../docs/examples/node-kit")
            .canonicalize()
            .unwrap();
        std::fs::write(
            &settings,
            format!(
                "{base}\n[[sandbox.kits]]\npath = \"{}\"\nfolders = [\"{}\"]\n",
                node.display(),
                project.canonicalize().unwrap().display()
            ),
        )
        .unwrap();
        std::fs::write(
            project.join("package.json"),
            r#"{ "name": "live", "private": true, "dependencies": { "is-number": "7.0.0" } }"#,
        )
        .unwrap();
    }
    if let Some((reference, key)) = &org {
        let settings = root.join("hex/settings.toml");
        let base = std::fs::read_to_string(&settings).unwrap_or_default();
        std::fs::write(
            &settings,
            format!("{base}\n[sandbox.org_kit]\nref = \"{reference}\"\nkey = \"{key}\"\n"),
        )
        .unwrap();
    }
    send(
        &mut w,
        ClientMsg::Spawn {
            req: 1,
            spawn: SpawnRequest {
                spell: "liveclaude".into(),
                cwd: Some(project.clone()),
                cols: 100,
                rows: 30,
                runtime: hex_protocol::Runtime::Sandbox,
                ..SpawnRequest::default()
            },
        },
    )
    .await;
    let card = expect(&mut r, |m| match m {
        DaemonMsg::ApprovalRequest { approval } => Some(approval),
        DaemonMsg::Error { message, .. } => panic!("{message}"),
        _ => None,
    })
    .await;
    assert!(format!("{:?}", card.details).contains("just@1.36.0"));
    if org.is_some() {
        assert!(card.title.contains("org"), "{}", card.title);
    }
    send(
        &mut w,
        ClientMsg::Approve {
            id: card.id,
            allow: true,
            choices: Default::default(),
            reason: None,
        },
    )
    .await;
    let started = std::time::Instant::now();
    let info = expect(&mut r, |m| match m {
        DaemonMsg::Spawned { req: 1, session } => Some(session),
        DaemonMsg::Error { message, .. } => panic!("{message}"),
        _ => None,
    })
    .await;
    let name = info.sandbox.clone().unwrap();
    send(&mut w, ClientMsg::Attach { session: info.id }).await;
    let mut seen = Vec::new();
    let up = timeout(Duration::from_secs(600), async {
        loop {
            let frame = r.next().await.unwrap().unwrap();
            if let DaemonMsg::Output { session, data } = transport::decode(&frame).unwrap()
                && session == info.id
            {
                seen.extend(data);
                if String::from_utf8_lossy(&seen).contains("\x1b]7501;state=") {
                    break;
                }
            }
        }
    })
    .await;
    let took = started.elapsed();
    let sbx = dirs::home_dir().unwrap().join(".docker/sbx/bin/sbx");
    let inside = std::process::Command::new(&sbx)
        .args([
            "exec",
            &name,
            "sh",
            "-c",
            "command -v acme-check >/dev/null && acme-check; command -v node >/dev/null && node --version; just --version; cat ~/.claude/CLAUDE.md",
        ])
        .output()
        .unwrap();
    let inside = String::from_utf8_lossy(&inside.stdout).into_owned();
    send(
        &mut w,
        ClientMsg::EndSessions {
            req: 2,
            sessions: vec![info.id],
        },
    )
    .await;
    // Removed with the session (wait, or the test ends first).
    for _ in 0..60 {
        let ls = std::process::Command::new(&sbx)
            .args(["ls"])
            .output()
            .unwrap();
        if !String::from_utf8_lossy(&ls.stdout).contains(&name) {
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    eprintln!("kit sandbox ready in {took:?}");
    assert!(
        up.is_ok(),
        "Claude Code didn't show up:\n{:?}",
        String::from_utf8_lossy(&seen)
    );
    assert!(inside.contains("just 1.36.0"), "{inside}");
    assert!(
        inside.contains("Already installed by the project's sandbox kit: just 1.36.0"),
        "{inside}"
    );
    assert!(inside.contains("just --list"), "{inside}");
    if own {
        assert!(inside.contains("v22.11.0"), "{inside}");
        assert!(
            project
                .join("node_modules/is-number/package.json")
                .is_file(),
            "the install command didn't install the dependencies"
        );
        assert!(
            inside.contains("Already installed by your sandbox kit Node 22: node 22.11.0"),
            "{inside}"
        );
    }
    if org.is_some() {
        assert!(inside.contains("acme-check: org kit present"), "{inside}");
        let (o, p) = (
            inside.find("Acme org rule").expect("org guidance"),
            inside.find("just --list").unwrap(),
        );
        assert!(o < p, "the org's guidance comes first:\n{inside}");
    }
}

/// Live, in a real local sandbox (no prompt sent, so no model tokens): a
/// team session's own tools server is registered with sbx, the agent
/// inside reaches hex's save_plan through sbx's MCP gateway (it lands in
/// the project here), and the server goes with the session.
#[tokio::test]
#[ignore]
async fn live_sandbox_team_reaches_hex_tools_through_the_gateway() {
    assert!(
        std::env::var_os("HEX_LIVE_SBX").is_some(),
        "set HEX_LIVE_SBX=1"
    );
    let base = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("live-sbx-team");
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    let d = start_in(tempfile::tempdir_in(&base).unwrap()).await;
    let (mut r, mut w) = transport::connect_to(&d.addr).await.unwrap();
    let root = d.dir.as_ref().unwrap().path().to_path_buf();
    let project = root.join("project");
    std::fs::create_dir_all(&project).unwrap();
    let out = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&project)
        .output()
        .unwrap();
    assert!(out.status.success());
    send(
        &mut w,
        ClientMsg::Spawn {
            req: 1,
            spawn: SpawnRequest {
                spell: "liveclaude".into(),
                cwd: Some(project.clone()),
                cols: 100,
                rows: 30,
                team: Some("plan".into()),
                runtime: hex_protocol::Runtime::Sandbox,
                ..SpawnRequest::default()
            },
        },
    )
    .await;
    let info = expect(&mut r, |m| match m {
        DaemonMsg::Spawned { req: 1, session } => Some(session),
        DaemonMsg::Error {
            req: Some(1),
            message,
        } => panic!("{message}"),
        _ => None,
    })
    .await;
    let name = info.sandbox.clone().unwrap();
    let server = format!("{name}-tools");
    let sbx = dirs::home_dir().unwrap().join(".docker/sbx/bin/sbx");
    // Up: Claude reports its state once it's started.
    send(&mut w, ClientMsg::Attach { session: info.id }).await;
    let mut seen = Vec::new();
    let up = timeout(Duration::from_secs(120), async {
        loop {
            let frame = r.next().await.unwrap().unwrap();
            if let DaemonMsg::Output { session, data } = transport::decode(&frame).unwrap()
                && session == info.id
            {
                seen.extend(data);
                if String::from_utf8_lossy(&seen).contains("\x1b]7501;state=") {
                    break;
                }
            }
        }
    })
    .await;
    // From inside, as the agent would: the gateway lists hex's team tools
    // (and wait), and save_plan writes PLAN.md here.
    let script = r##"
U=http://mcp-gateway.docker.internal/mcp; A="Authorization: Bearer proxy-managed"
post() { curl -s -m 60 -X POST $U -H "Content-Type: application/json" -H "Accept: application/json, text/event-stream" -H "$A" ${SID:+-H "Mcp-Session-Id: $SID"} -d "$1"; }
curl -s -D /tmp/h -o /dev/null -X POST $U -H "Content-Type: application/json" -H "Accept: application/json, text/event-stream" -H "$A" -d '{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}'
SID=$(grep -i mcp-session-id /tmp/h | cut -d" " -f2 | tr -d "\r")
post '{"jsonrpc":"2.0","method":"notifications/initialized"}' >/dev/null
post '{"jsonrpc":"2.0","id":2,"method":"tools/list"}' | grep -o '"name":"[a-z_-]*"'
post '{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"save_plan","arguments":{"plan":"# Live team plan\n\nFrom inside the sandbox."}}}'
post '{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"mcp-add","arguments":{"name":"anything"}}}'
"##;
    let inside = std::process::Command::new(&sbx)
        .args(["exec", &name, "sh", "-c", script])
        .output()
        .unwrap();
    let inside = String::from_utf8_lossy(&inside.stdout).into_owned();
    let registered = |sbx: &std::path::Path| {
        let out = std::process::Command::new(sbx)
            .args(["mcp", "ls"])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout).contains(&server)
    };
    let was_registered = registered(&sbx);
    send(
        &mut w,
        ClientMsg::EndSessions {
            req: 2,
            sessions: vec![info.id],
        },
    )
    .await;
    let mut gone = false;
    for _ in 0..60 {
        if !registered(&sbx) {
            gone = true;
            break;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
    assert!(
        up.is_ok(),
        "Claude Code didn't show up:\n{:?}",
        String::from_utf8_lossy(&seen)
    );
    assert!(was_registered, "{server} wasn't registered");
    for tool in ["save_plan", "finish_build", "wait"] {
        assert!(inside.contains(&format!(r#""name":"{tool}""#)), "{inside}");
    }
    // A fixed set: no adding other servers from inside.
    assert!(inside.contains(r#"unknown tool \"mcp-add\""#), "{inside}");
    let plan = std::fs::read_to_string(project.join("PLAN.md")).unwrap_or_default();
    assert!(
        plan.contains("From inside the sandbox."),
        "{inside}\nPLAN.md: {plan}"
    );
    assert!(gone, "{server} is still registered");
}

/// Live (`HEX_LIVE_SBX=1`): Claude Code starts from its sandbox kit with the
/// session's own transcript folder shared at its projects folder, and
/// hex's short instructions in place of the kit's. It sends no prompt.
#[tokio::test]
#[ignore]
async fn live_sandbox_starts_claude_from_its_kit() {
    assert!(
        std::env::var_os("HEX_LIVE_SBX").is_some(),
        "set HEX_LIVE_SBX=1"
    );
    let base = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("live-sbx-claude");
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    let d = start_in(tempfile::tempdir_in(&base).unwrap()).await;
    let (mut r, mut w) = transport::connect_to(&d.addr).await.unwrap();
    let root = d.dir.as_ref().unwrap().path().to_path_buf();
    let project = root.join("project");
    std::fs::create_dir_all(&project).unwrap();
    // Its own repo (else it's inside hex's, which holds hex's state).
    let out = std::process::Command::new("git")
        .args(["init", "-q"])
        .current_dir(&project)
        .output()
        .unwrap();
    assert!(out.status.success());
    send(
        &mut w,
        ClientMsg::Spawn {
            req: 1,
            spawn: SpawnRequest {
                spell: "liveclaude".into(),
                cwd: Some(project.clone()),
                cols: 100,
                rows: 30,
                runtime: hex_protocol::Runtime::Sandbox,
                ..SpawnRequest::default()
            },
        },
    )
    .await;
    let info = expect(&mut r, |m| match m {
        DaemonMsg::Spawned { req: 1, session } => Some(session),
        DaemonMsg::Error {
            req: Some(1),
            message,
        } => panic!("{message}"),
        _ => None,
    })
    .await;
    let name = info.sandbox.clone().unwrap();
    send(&mut w, ClientMsg::Attach { session: info.id }).await;
    let mut seen = Vec::new();
    let got = timeout(Duration::from_secs(90), async {
        loop {
            let frame = r.next().await.unwrap().unwrap();
            if let DaemonMsg::Output { session, data } = transport::decode(&frame).unwrap()
                && session == info.id
            {
                seen.extend(data);
                let text = String::from_utf8_lossy(&seen).to_lowercase();
                // Claude Code reports its state through OSC 7501 once it's
                // up (at a prompt, or a sign-in or trust screen).
                if text.contains("\x1b]7501;state=") {
                    break;
                }
            }
        }
    })
    .await;
    let text = String::from_utf8_lossy(&seen).into_owned();
    let plan =
        std::fs::read_to_string(root.join(format!("state/sandbox/{name}/launch.json"))).unwrap();
    // hex's short instructions, not the kit's ~20 KB.
    let sbx = dirs::home_dir().unwrap().join(".docker/sbx/bin/sbx");
    let told = std::process::Command::new(&sbx)
        .args(["exec", &name, "sh", "-c", "cat ~/.claude/CLAUDE.md"])
        .output()
        .unwrap();
    let told = String::from_utf8_lossy(&told.stdout).into_owned();
    send(
        &mut w,
        ClientMsg::EndSessions {
            req: 2,
            sessions: vec![info.id],
        },
    )
    .await;
    assert!(got.is_ok(), "Claude Code didn't show up:\n{text:?}");
    assert!(told.starts_with("# In a Docker sandbox"), "{told}");
    assert!(told.len() < 2_000, "{} bytes", told.len());
    let v: serde_json::Value = serde_json::from_str(&plan).unwrap();
    assert_eq!(v["kit"], "claude");
    assert_eq!(v["argv"][0], "claude");
    assert!(
        v["shares"].as_array().unwrap().iter().any(|s| s
            .as_str()
            .unwrap()
            .contains(":/home/agent/.claude/projects/")),
        "{plan}"
    );
    tokio::time::sleep(Duration::from_secs(5)).await;
}

/// Live, in Docker's cloud (billed; micro, about two minutes): an idle
/// session is paused (its sandbox stopped), and a key brings it back.
#[tokio::test]
#[ignore]
async fn live_cloud_pauses_when_idle_and_a_key_resumes_it() {
    assert!(
        std::env::var_os("HEX_LIVE_SBX").is_some(),
        "set HEX_LIVE_SBX=1"
    );
    let base = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("live-pause");
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    let d = start_in(tempfile::tempdir_in(&base).unwrap()).await;
    let root = d.dir.as_ref().unwrap().path().to_path_buf();
    // Idle for 6 seconds is enough here.
    let settings = root.join("hex/settings.toml");
    let mut text = std::fs::read_to_string(&settings).unwrap();
    text.push_str("\n[sandbox]\ncloud_idle_minutes = 0.1\n");
    std::fs::write(&settings, text).unwrap();
    let (mut r, mut w) = transport::connect_to(&d.addr).await.unwrap();
    let repo = root.join("project");
    std::fs::create_dir_all(&repo).unwrap();
    for args in [
        &["init", "-q", "-b", "work"][..],
        &[
            "-c",
            "user.email=t@t",
            "-c",
            "user.name=t",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "start",
        ],
    ] {
        let ok = std::process::Command::new("git")
            .args(["-c", "core.hooksPath=/dev/null"])
            .args(args)
            .current_dir(&repo)
            .status()
            .unwrap();
        assert!(ok.success());
    }
    send(
        &mut w,
        ClientMsg::Spawn {
            req: 1,
            spawn: SpawnRequest {
                spell: "livepause".into(),
                cwd: Some(repo.clone()),
                cols: 100,
                rows: 30,
                runtime: hex_protocol::Runtime::Cloud,
                cloud_size: Some("micro".into()),
                ..SpawnRequest::default()
            },
        },
    )
    .await;
    let info = expect(&mut r, |m| match m {
        DaemonMsg::Spawned { req: 1, session } => Some(session),
        DaemonMsg::Error {
            req: Some(1),
            message,
        } => panic!("{message}"),
        _ => None,
    })
    .await;
    let name = info.sandbox.clone().unwrap();
    let sbx = dirs::home_dir().unwrap().join(".docker/sbx/bin/sbx");
    struct Gone(std::path::PathBuf, String);
    impl Drop for Gone {
        fn drop(&mut self) {
            for _ in 0..40 {
                let out = std::process::Command::new(&self.0)
                    .args(["--cloud", "rm", "--force", &self.1])
                    .output()
                    .unwrap();
                let text = String::from_utf8_lossy(&out.stderr).into_owned()
                    + &String::from_utf8_lossy(&out.stdout);
                if out.status.success() || text.contains("not found") {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_secs(5));
            }
        }
    }
    let _gone = Gone(sbx.clone(), name.clone());
    send(&mut w, ClientMsg::Attach { session: info.id }).await;
    let state = |sbx: &std::path::Path, name: &str| {
        let out = std::process::Command::new(sbx)
            .args(["--cloud", "inspect", name, "--format", "json"])
            .output()
            .unwrap();
        serde_json::from_slice::<serde_json::Value>(&out.stdout)
            .map(|v| v["state"].as_str().unwrap_or_default().to_owned())
            .unwrap_or_default()
    };
    // Up, then paused once idle, with the sandbox stopped.
    let mut seen = Vec::new();
    let mut paused = false;
    let mut states = Vec::new();
    let waited = timeout(Duration::from_secs(240), async {
        loop {
            let frame = r.next().await.unwrap().unwrap();
            match transport::decode(&frame).unwrap() {
                DaemonMsg::Output { session, data } if session == info.id => seen.extend(data),
                DaemonMsg::SessionUpdated { session } if session.id == info.id => {
                    paused = session.paused;
                    states.push(format!("{:?} paused={}", session.state, session.paused));
                }
                _ => {}
            }
            if paused && String::from_utf8_lossy(&seen).contains("Press any key") {
                break;
            }
        }
    })
    .await;
    let out = String::from_utf8_lossy(&seen).into_owned();
    let tail: String = out
        .chars()
        .rev()
        .take(800)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    assert!(
        waited.is_ok(),
        "never paused (sandbox {:?}); updates: {states:?}\n{tail}",
        state(&sbx, &name)
    );
    assert_eq!(out.matches("up:cloud").count(), 1, "{out}");
    let now = state(&sbx, &name);
    assert!(now.contains("stop"), "the sandbox is {now:?}");

    // A key: it's back, and the agent started again.
    send(
        &mut w,
        ClientMsg::Input {
            session: info.id,
            data: b"x".to_vec(),
        },
    )
    .await;
    let back = timeout(Duration::from_secs(180), async {
        loop {
            let frame = r.next().await.unwrap().unwrap();
            match transport::decode(&frame).unwrap() {
                DaemonMsg::Output { session, data } if session == info.id => seen.extend(data),
                DaemonMsg::SessionUpdated { session } if session.id == info.id => {
                    paused = session.paused;
                }
                _ => {}
            }
            if !paused && String::from_utf8_lossy(&seen).matches("up:cloud").count() == 2 {
                break;
            }
        }
    })
    .await;
    let out = String::from_utf8_lossy(&seen).into_owned();
    assert!(back.is_ok(), "didn't come back:\n{out}");
    assert_eq!(state(&sbx, &name), "running");
    send(&mut w, ClientMsg::Kill { session: info.id }).await;
    // Removing it is the drop's job (it's billed while it runs).
}

/// Live in Docker's cloud (`HEX_LIVE_SBX=1`, a Docker Agentic Platform
/// account; costs a few seconds of compute): the branch goes in as a
/// bundle, the commit made there comes back into `refs/hex/cloud/<id>`
/// (not the worktree), hex pushes that exact commit, and the sandbox goes
/// with the session.
#[tokio::test]
#[ignore]
async fn live_cloud_brings_commits_back_and_cleans_up() {
    assert!(
        std::env::var_os("HEX_LIVE_SBX").is_some(),
        "set HEX_LIVE_SBX=1"
    );
    let base = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("live-cloud");
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    let d = start_in(tempfile::tempdir_in(&base).unwrap()).await;
    let (mut r, mut w) = transport::connect_to(&d.addr).await.unwrap();
    let root = d.dir.as_ref().unwrap().path().to_path_buf();
    let repo = root.join("project");
    let remote = root.join("remote.git");
    std::fs::create_dir_all(&repo).unwrap();
    let git = |dir: &std::path::Path, args: &[&str]| {
        let out = std::process::Command::new("git")
            .args(["-c", "core.hooksPath=/dev/null"])
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    };
    git(&root, &["init", "-q", "--bare", remote.to_str().unwrap()]);
    git(&repo, &["init", "-q", "-b", "base"]);
    git(&repo, &["config", "user.email", "t@t"]);
    git(&repo, &["config", "user.name", "t"]);
    git(
        &repo,
        &["commit", "-q", "--allow-empty", "-m", "start here"],
    );
    git(&repo, &["switch", "-q", "-c", "feat/cloud"]);
    git(
        &repo,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    git(&repo, &["config", "hex.workflow", "true"]);
    let before = git(&repo, &["rev-parse", "HEAD"]);

    send(
        &mut w,
        ClientMsg::Spawn {
            req: 1,
            spawn: SpawnRequest {
                spell: "livecloud".into(),
                cwd: Some(repo.clone()),
                cols: 100,
                rows: 30,
                runtime: hex_protocol::Runtime::Cloud,
                cloud_size: Some("micro".into()),
                ..SpawnRequest::default()
            },
        },
    )
    .await;
    let info = expect(&mut r, |m| match m {
        DaemonMsg::Spawned { req: 1, session } => Some(session),
        DaemonMsg::Error {
            req: Some(1),
            message,
        } => panic!("{message}"),
        _ => None,
    })
    .await;
    assert!(info.cloud);
    let name = info.sandbox.clone().unwrap();
    // Whatever happens, don't leave it running (it's billed).
    struct Gone(String);
    impl Drop for Gone {
        fn drop(&mut self) {
            // Just stopped, it settles first: retry for a while.
            let sbx = dirs::home_dir().unwrap().join(".docker/sbx/bin/sbx");
            for _ in 0..40 {
                let out = std::process::Command::new(&sbx)
                    .args(["--cloud", "rm", "--force", &self.0])
                    .output()
                    .unwrap();
                let text = String::from_utf8_lossy(&out.stderr).into_owned()
                    + &String::from_utf8_lossy(&out.stdout);
                if out.status.success() || text.contains("not found") {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_secs(5));
            }
        }
    }
    let _gone = Gone(name.clone());
    send(&mut w, ClientMsg::Attach { session: info.id }).await;
    let mut seen = Vec::new();
    let got = timeout(Duration::from_secs(300), async {
        loop {
            let frame = r.next().await.unwrap().unwrap();
            if let DaemonMsg::Output { session, data } = transport::decode(&frame).unwrap()
                && session == info.id
            {
                seen.extend(data);
                if String::from_utf8_lossy(&seen).contains("done:cloud") {
                    break;
                }
            }
        }
    })
    .await;
    let out = String::from_utf8_lossy(&seen).into_owned();
    let tail: String = out
        .chars()
        .rev()
        .take(1500)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    assert!(got.is_ok(), "no output from the cloud:\n{tail}");
    assert!(out.contains("had:start here"), "{tail}");
    assert!(out.contains("commit:ok"), "{tail}");
    // The size asked for.
    let inspect = std::process::Command::new(dirs::home_dir().unwrap().join(".docker/sbx/bin/sbx"))
        .args(["--cloud", "inspect", &name, "--format", "json"])
        .output()
        .unwrap();
    let v: serde_json::Value = serde_json::from_slice(&inspect.stdout).unwrap();
    assert_eq!(v["cpus"], 1, "{v}");
    assert_eq!(v["memory_mib"], 2048, "{v}");

    // Ending it syncs once more, then stops it.
    send(&mut w, ClientMsg::Kill { session: info.id }).await;
    let ours = format!("refs/hex/cloud/{}", info.id);
    let mut back = String::new();
    for _ in 0..120 {
        let o = std::process::Command::new("git")
            .args(["log", "-1", "--format=%s", &ours])
            .current_dir(&repo)
            .output()
            .unwrap();
        back = String::from_utf8_lossy(&o.stdout).trim().to_owned();
        if back == "from the cloud" {
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    assert_eq!(
        back, "from the cloud",
        "the cloud's commit didn't come back"
    );
    // Not checked out here; pushed as that exact commit.
    assert_eq!(git(&repo, &["rev-parse", "HEAD"]), before);
    assert!(!repo.join("cloud.txt").exists());
    let tip = git(&repo, &["rev-parse", &ours]);
    let mut pushed = String::new();
    for _ in 0..40 {
        let o = std::process::Command::new("git")
            .args(["rev-parse", "-q", "--verify", "refs/heads/feat/cloud"])
            .current_dir(&remote)
            .output()
            .unwrap();
        pushed = String::from_utf8_lossy(&o.stdout).trim().to_owned();
        if pushed == tip {
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    assert_eq!(pushed, tip, "the remote didn't get the cloud's commit");

    // Brought here when asked.
    send(
        &mut w,
        ClientMsg::TakeCloudCommits {
            req: 2,
            session: info.id,
        },
    )
    .await;
    expect(&mut r, |m| match m {
        DaemonMsg::Done { req: 2 } => Some(()),
        DaemonMsg::Error {
            req: Some(2),
            message,
        } => panic!("{message}"),
        _ => None,
    })
    .await;
    assert!(repo.join("cloud.txt").exists());

    // Removed with the session, record and all.
    send(
        &mut w,
        ClientMsg::EndSessions {
            req: 3,
            sessions: vec![info.id],
        },
    )
    .await;
    let sbx = dirs::home_dir().unwrap().join(".docker/sbx/bin/sbx");
    let mut gone = false;
    for _ in 0..400 {
        let o = std::process::Command::new(&sbx)
            .args(["--cloud", "ls", "--json"])
            .output()
            .unwrap();
        if !String::from_utf8_lossy(&o.stdout).contains(&name)
            && !root
                .join(format!("state/sandbox/{name}/sandbox.json"))
                .exists()
        {
            gone = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    assert!(gone, "{name} wasn't removed");
}

/// Live in Docker's cloud (`HEX_LIVE_SBX=1`; one tiny prompt on the
/// user's Claude plan): Claude Code answers there, and its transcript
/// comes back to the session's folder here, where hex finds it.
#[tokio::test]
#[ignore]
async fn live_cloud_claude_transcript_comes_back() {
    assert!(
        std::env::var_os("HEX_LIVE_SBX").is_some(),
        "set HEX_LIVE_SBX=1"
    );
    let base = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("live-cloud-claude");
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    let d = start_in(tempfile::tempdir_in(&base).unwrap()).await;
    let (mut r, mut w) = transport::connect_to(&d.addr).await.unwrap();
    let root = d.dir.as_ref().unwrap().path().to_path_buf();
    let repo = root.join("project");
    std::fs::create_dir_all(&repo).unwrap();
    for args in [
        vec!["init", "-q", "-b", "work"],
        vec![
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "user.email=t@t",
            "-c",
            "user.name=t",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "a",
        ],
    ] {
        let ok = std::process::Command::new("git")
            .args(&args)
            .current_dir(&repo)
            .status()
            .unwrap();
        assert!(ok.success());
    }
    send(
        &mut w,
        ClientMsg::Spawn {
            req: 1,
            spawn: SpawnRequest {
                spell: "liveclaude".into(),
                cwd: Some(repo.clone()),
                cols: 100,
                rows: 30,
                prompt: Some("Reply with just: ok".into()),
                runtime: hex_protocol::Runtime::Cloud,
                ..SpawnRequest::default()
            },
        },
    )
    .await;
    let info = expect(&mut r, |m| match m {
        DaemonMsg::Spawned { req: 1, session } => Some(session),
        DaemonMsg::Error {
            req: Some(1),
            message,
        } => panic!("{message}"),
        _ => None,
    })
    .await;
    let name = info.sandbox.clone().unwrap();
    struct Gone(String);
    impl Drop for Gone {
        fn drop(&mut self) {
            // Just stopped, it settles first: retry for a while.
            let sbx = dirs::home_dir().unwrap().join(".docker/sbx/bin/sbx");
            for _ in 0..40 {
                let out = std::process::Command::new(&sbx)
                    .args(["--cloud", "rm", "--force", &self.0])
                    .output()
                    .unwrap();
                let text = String::from_utf8_lossy(&out.stderr).into_owned()
                    + &String::from_utf8_lossy(&out.stdout);
                if out.status.success() || text.contains("not found") {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_secs(5));
            }
        }
    }
    let _gone = Gone(name.clone());
    // Its turn ends (idle again), then the session ends: one last sync.
    send(&mut w, ClientMsg::Attach { session: info.id }).await;
    let mut working = false;
    let mut seen = Vec::new();
    let turn = timeout(Duration::from_secs(180), async {
        loop {
            let frame = r.next().await.unwrap().unwrap();
            match transport::decode(&frame).unwrap() {
                DaemonMsg::SessionUpdated { session } if session.id == info.id => {
                    match session.state {
                        AgentState::Working => working = true,
                        AgentState::Idle if working => break,
                        _ => {}
                    }
                }
                DaemonMsg::Output { session, data } if session == info.id => seen.extend(data),
                _ => {}
            }
        }
    })
    .await;
    let screen = String::from_utf8_lossy(&seen).into_owned();
    let tail: String = screen
        .chars()
        .rev()
        .take(2500)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    assert!(
        turn.is_ok(),
        "Claude Code didn't finish a turn in the cloud:\n{tail}"
    );
    send(&mut w, ClientMsg::Kill { session: info.id }).await;
    let home = root.join(format!("state/sandbox/{name}/home/.claude/projects"));
    let mut found = None;
    for _ in 0..240 {
        found = std::fs::read_dir(&home)
            .into_iter()
            .flatten()
            .flatten()
            .flat_map(|d| std::fs::read_dir(d.path()).into_iter().flatten().flatten())
            .map(|e| e.path())
            .find(|p| {
                p.file_name()
                    .is_some_and(|n| n.to_string_lossy() == format!("{}.jsonl", info.id))
            });
        if found.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let path = found.expect("the transcript didn't come back");
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(
        text.contains("Reply with just: ok"),
        "{}",
        &text[..text.len().min(400)]
    );
    send(
        &mut w,
        ClientMsg::EndSessions {
            req: 2,
            sessions: vec![info.id],
        },
    )
    .await;
    tokio::time::sleep(Duration::from_secs(20)).await;
}

/// "Restart hexd": hexd starts its replacement itself (so it works whoever
/// started it), and the replacement brings the sessions back.
#[tokio::test]
async fn restart_replaces_hexd_and_keeps_sessions() {
    let mut d = start().await;
    let work = d.dir.as_ref().unwrap().path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    let (mut r, mut w) = transport::connect_to(&d.addr).await.unwrap();
    let shell = spawn(&mut r, &mut w, 1, "echo", &work).await;
    let old = d.child.id();

    send(&mut w, ClientMsg::Restart { hexd: None }).await;
    // The old hexd exits by itself.
    let status = timeout(Duration::from_secs(5), async {
        loop {
            if let Some(s) = d.child.try_wait().unwrap() {
                return s;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the old hexd didn't exit");
    assert!(status.success());

    // A new one takes the socket.
    let mut conn = None;
    for _ in 0..100 {
        if let Ok(c) = transport::connect_to(&d.addr).await {
            conn = Some(c);
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let (mut r, mut w) = conn.expect("no hexd came back");
    send(
        &mut w,
        ClientMsg::Hello {
            client: "test".into(),
            version: hex_protocol::PROTOCOL_VERSION,
        },
    )
    .await;
    let pid = expect(&mut r, |m| match m {
        DaemonMsg::Welcome { daemon_pid, .. } => Some(daemon_pid),
        _ => None,
    })
    .await;
    // Not our child: end it when the test does.
    struct Kill(u32);
    impl Drop for Kill {
        fn drop(&mut self) {
            let _ = std::process::Command::new("kill")
                .arg(self.0.to_string())
                .status();
        }
    }
    let _new = Kill(pid);
    assert_ne!(pid, old);

    send(&mut w, ClientMsg::ListSessions).await;
    let sessions = expect(&mut r, |m| match m {
        DaemonMsg::Sessions { sessions } => Some(sessions),
        _ => None,
    })
    .await;
    assert!(sessions.iter().any(|s| s.id == shell), "{sessions:?}");
}
