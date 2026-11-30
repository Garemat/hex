//! Stopping the agent, in a real terminal: Esc stops a reply (an arrow key
//! doesn't), Esc during an approved command kills the command and what it
//! started, and the turn ends with the agent told what was cancelled.
#![cfg(unix)]

use portable_pty::{CommandBuilder, PtySize, native_pty_system};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// A stand-in endpoint: "run something" gets a command (plus a second call
/// that should be cancelled); anything else gets a reply streamed slowly,
/// a word every 150ms. Counts requests.
fn serve() -> (String, Arc<AtomicUsize>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let count = Arc::new(AtomicUsize::new(0));
    let seen = count.clone();
    std::thread::spawn(move || {
        for sock in listener.incoming().flatten() {
            let seen = seen.clone();
            std::thread::spawn(move || {
                let mut r = BufReader::new(sock.try_clone().unwrap());
                let mut len = 0;
                loop {
                    let mut line = String::new();
                    if r.read_line(&mut line).unwrap_or(0) == 0 {
                        return;
                    }
                    if let Some(v) = line.to_lowercase().strip_prefix("content-length:") {
                        len = v.trim().parse().unwrap();
                    }
                    if line == "\r\n" {
                        break;
                    }
                }
                let mut body = vec![0; len];
                r.read_exact(&mut body).unwrap();
                seen.fetch_add(1, Ordering::SeqCst);
                let body: serde_json::Value = serde_json::from_slice(&body).unwrap();
                let last = body["messages"].as_array().unwrap().last().unwrap()["content"]
                    .as_str()
                    .unwrap_or_default()
                    .to_owned();
                let mut sock = sock;
                let _ = sock.write_all(
                    b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n",
                );
                let mut event = |v: serde_json::Value| {
                    sock.write_all(format!("data: {v}\n\n").as_bytes())
                        .and_then(|_| sock.flush())
                };
                if last.contains("run something") {
                    let calls = serde_json::json!([
                        {"index": 0, "id": "c1", "function": {"name": "run_command",
                            "arguments": serde_json::json!({"command": "sleep 30 & echo $! > child.pid; wait"}).to_string()}},
                        {"index": 1, "id": "c2", "function": {"name": "list_files", "arguments": "{}"}},
                    ]);
                    let _ = event(
                        serde_json::json!({"choices": [{"delta": {"tool_calls": calls}, "finish_reason": "tool_calls"}]}),
                    );
                } else {
                    for k in 0..200 {
                        if event(serde_json::json!({"choices": [{"delta": {"content": format!("word{k} ")}}]})).is_err() {
                            return; // hex-chat hung up: stopped
                        }
                        std::thread::sleep(Duration::from_millis(150));
                    }
                }
                let _ = sock.write_all(b"data: [DONE]\n\n");
            });
        }
    });
    (url, count)
}

struct Term {
    out: Arc<Mutex<Vec<u8>>>,
    writer: Box<dyn Write + Send>,
}

impl Term {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.out.lock().unwrap()).into_owned()
    }

    /// Wait until the screen so far satisfies `ok`.
    #[track_caller]
    fn wait(&self, what: &str, ok: impl Fn(&str) -> bool) {
        let end = Instant::now() + Duration::from_secs(15);
        while Instant::now() < end {
            if ok(&self.text()) {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("waited for {what}; the terminal shows:\n{}", self.text());
    }

    fn keys(&mut self, bytes: &[u8]) {
        self.writer.write_all(bytes).unwrap();
        self.writer.flush().unwrap();
    }
}

fn stops(t: &str) -> usize {
    t.matches("(stopped)").count()
}

#[test]
fn esc_stops_the_reply_and_the_command_and_ends_the_turn() {
    let project = tempfile::tempdir().unwrap();
    std::fs::create_dir(project.path().join(".git")).unwrap();
    let state = tempfile::tempdir().unwrap();
    let (url, requests) = serve();

    let pty = native_pty_system()
        .openpty(PtySize {
            rows: 40,
            cols: 200,
            pixel_width: 0,
            pixel_height: 0,
        })
        .unwrap();
    let mut cmd = CommandBuilder::new(env!("CARGO_BIN_EXE_hex-chat"));
    cmd.args(["--session", "stop-test"]);
    cmd.cwd(project.path());
    cmd.env("OPENAI_BASE_URL", &url);
    cmd.env("OPENAI_MODEL", "stand-in");
    cmd.env("HEX_STATE_DIR", state.path());
    cmd.env_remove("HEX_SESSION_ID");
    let mut child = pty.slave.spawn_command(cmd).unwrap();
    drop(pty.slave);
    let out = Arc::new(Mutex::new(Vec::new()));
    let mut reader = pty.master.try_clone_reader().unwrap();
    let sink = out.clone();
    std::thread::spawn(move || {
        let mut buf = [0u8; 4096];
        while let Ok(n) = reader.read(&mut buf) {
            if n == 0 {
                break;
            }
            sink.lock().unwrap().extend_from_slice(&buf[..n]);
        }
    });
    let mut t = Term {
        out,
        writer: pty.master.take_writer().unwrap(),
    };

    t.wait("the prompt", |s| s.contains("Esc stops the agent"));
    t.keys(b"hello\r");
    t.wait("the reply to start", |s| s.contains("word2 "));
    // An arrow key starts with Esc too, but doesn't stop anything.
    t.keys(b"\x1b[A");
    t.wait("the reply to go on after the arrow key", |s| {
        s.contains("word8 ")
    });
    assert_eq!(stops(&t.text()), 0, "{}", t.text());
    t.keys(b"\x1b");
    t.wait("the reply to stop", |s| stops(s) == 1);
    let words = t.text().matches("word").count();
    std::thread::sleep(Duration::from_millis(500));
    assert_eq!(
        t.text().matches("word").count(),
        words,
        "no more words after the stop"
    );

    t.keys(b"run something\r");
    t.wait("the approval", |s| s.contains("Allow?"));
    t.keys(b"y\r");
    let pid_file = project.path().join("child.pid");
    let end = Instant::now() + Duration::from_secs(10);
    let pid = loop {
        if let Some(p) = std::fs::read_to_string(&pid_file)
            .ok()
            .and_then(|s| s.trim().parse::<i32>().ok())
        {
            break p;
        }
        assert!(
            Instant::now() < end,
            "the command never started:\n{}",
            t.text()
        );
        std::thread::sleep(Duration::from_millis(20));
    };
    t.keys(b"\x1b");
    t.wait("the command to stop", |s| stops(s) == 2);
    // What the command started went with it.
    let alive = |pid: i32| {
        std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .status()
            .unwrap()
            .success()
    };
    let end = Instant::now() + Duration::from_secs(3);
    while alive(pid) {
        assert!(
            Instant::now() < end,
            "the command's child {pid} is still running"
        );
        std::thread::sleep(Duration::from_millis(50));
    }

    t.keys(b"/quit\r");
    let end = Instant::now() + Duration::from_secs(5);
    while child.try_wait().unwrap().is_none() {
        assert!(Instant::now() < end, "hex-chat didn't quit:\n{}", t.text());
        std::thread::sleep(Duration::from_millis(20));
    }

    // The agent was asked twice (one reply, one round of calls); after
    // each stop nothing more went out.
    assert_eq!(requests.load(Ordering::SeqCst), 2);
    let saved: Vec<serde_json::Value> =
        std::fs::read_to_string(state.path().join("chat/stop-test.jsonl"))
            .unwrap()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
    let tail: Vec<String> = saved[saved.len() - 3..]
        .iter()
        .map(|m| {
            format!(
                "{}: {}",
                m["role"].as_str().unwrap(),
                m["content"].as_str().unwrap()
            )
        })
        .collect();
    assert_eq!(
        tail,
        [
            "tool: Cancelled: the developer stopped you.",
            "tool: Cancelled: the developer stopped you.",
            "user: (I stopped you. Wait for what I say next.)",
        ]
    );
    assert_eq!(
        saved[1]["content"],
        "(I stopped you before you finished replying.)"
    );
}
