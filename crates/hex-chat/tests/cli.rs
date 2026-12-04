//! hex-chat against a stand-in endpoint: the agent asks for local tools,
//! hex-chat runs what needs no approval, refuses what it can't ask about,
//! and sends the results back.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpListener;
use std::process::{Command, Stdio};

/// Answer each request with the next scripted event stream; hand back the
/// request bodies.
fn serve(replies: Vec<String>) -> (String, std::thread::JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let task = std::thread::spawn(move || {
        let mut bodies = Vec::new();
        for reply in replies {
            let (sock, _) = listener.accept().unwrap();
            let mut r = BufReader::new(sock.try_clone().unwrap());
            let mut len = 0;
            loop {
                let mut line = String::new();
                r.read_line(&mut line).unwrap();
                if let Some(v) = line.to_lowercase().strip_prefix("content-length:") {
                    len = v.trim().parse().unwrap();
                }
                if line == "\r\n" {
                    break;
                }
            }
            let mut body = vec![0; len];
            r.read_exact(&mut body).unwrap();
            bodies.push(String::from_utf8(body).unwrap());
            let mut sock = sock;
            write!(
                sock,
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
                reply.len()
            )
            .unwrap();
        }
        bodies
    });
    (url, task)
}

fn call(id: &str, name: &str, args: serde_json::Value) -> String {
    let delta = serde_json::json!({"choices": [{"delta": {"tool_calls": [{"index": 0, "id": id,
        "function": {"name": name, "arguments": args.to_string()}}]}, "finish_reason": "tool_calls"}]});
    format!("data: {delta}\n\ndata: [DONE]\n\n")
}

fn text(t: &str) -> String {
    let delta =
        serde_json::json!({"choices": [{"delta": {"content": t}, "finish_reason": "stop"}]});
    format!("data: {delta}\n\ndata: [DONE]\n\n")
}

#[test]
fn the_agent_reads_freely_and_is_refused_what_it_cant_ask_for() {
    let project = tempfile::tempdir().unwrap();
    std::fs::create_dir(project.path().join(".git")).unwrap();
    std::fs::write(project.path().join("notes.txt"), "the answer is 42\n").unwrap();
    let state = tempfile::tempdir().unwrap();
    let (url, server) = serve(vec![
        call("c1", "read_file", serde_json::json!({"path": "notes.txt"})),
        call(
            "c2",
            "run_command",
            serde_json::json!({"command": "touch made-by-agent"}),
        ),
        text("It's 42."),
    ]);
    let mut child = Command::new(env!("CARGO_BIN_EXE_hex-chat"))
        .args(["--session", "test-1"])
        .current_dir(project.path())
        .env("OPENAI_BASE_URL", &url)
        .env("OPENAI_MODEL", "stand-in")
        .env("OPENAI_API_KEY", "sk-test-key")
        .env("HEX_STATE_DIR", state.path())
        .env_remove("HEX_SESSION_ID")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(b"what's the answer?")
        .unwrap();
    let out = child.wait_with_output().unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(stdout.contains("It's 42."), "{stdout}");

    let bodies: Vec<serde_json::Value> = server
        .join()
        .unwrap()
        .iter()
        .map(|b| serde_json::from_str(b).unwrap())
        .collect();
    let first = &bodies[0];
    assert_eq!(first["model"], "stand-in");
    assert!(
        first["messages"][0]["content"]
            .as_str()
            .unwrap()
            .contains("terminal")
    );
    assert_eq!(first["messages"][1]["content"], "what's the answer?");
    let names: Vec<&str> = first["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["function"]["name"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        [
            "read_file",
            "list_files",
            "search",
            "write_file",
            "edit_file",
            "run_command"
        ]
    );

    // The read went ahead; its result went back to the agent.
    let read = bodies[1]["messages"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()
        .clone();
    assert_eq!(read["role"], "tool");
    assert!(
        read["content"]
            .as_str()
            .unwrap()
            .contains("the answer is 42"),
        "{read}"
    );
    // The command needed an approval nobody could give: refused, not run.
    let ran = bodies[2]["messages"]
        .as_array()
        .unwrap()
        .last()
        .unwrap()
        .clone();
    assert!(
        ran["content"].as_str().unwrap().contains("declined"),
        "{ran}"
    );
    assert!(!project.path().join("made-by-agent").exists());

    // The conversation was kept for --session to pick up.
    let saved = std::fs::read_to_string(state.path().join("chat/test-1.jsonl")).unwrap();
    assert_eq!(saved.lines().count(), 6, "{saved}");
    assert!(!saved.contains("sk-test-key"));
}
