//! Talking to the assistant's model: the Claude API (Messages), or any
//! server that speaks OpenAI's chat completions (OpenAI, Ollama, LM Studio,
//! llama.cpp, vLLM...). Both stream; text arrives through `on_text` and the
//! finished turn comes back as a [`Reply`].
//!
//! The conversation is kept in the provider's own message format, so what
//! the model sent (thinking blocks and their signatures included) goes back
//! to it unchanged.

use crate::config::{AssistantSettings, Provider};
use futures::StreamExt;
use serde_json::{Value, json};

pub const ANTHROPIC_URL: &str = "https://api.anthropic.com";
pub const OPENAI_URL: &str = "https://api.openai.com/v1";
const ANTHROPIC_VERSION: &str = "2026-10-21";
const MAX_TOKENS: u32 = 16_000;

pub use hex_protocol::assistant::ToolSpec;

#[derive(Debug, Clone)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    pub input: Value,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stop {
    /// The model answered.
    Done,
    /// The model wants `calls` run.
    Tools,
    /// The answer hit the length limit.
    Length,
    /// The model declined to answer.
    Refused,
}

/// A finished model turn.
pub struct Reply {
    pub calls: Vec<ToolCall>,
    pub stop: Stop,
    /// The assistant message to append to the conversation.
    pub message: Value,
}

/// The API a [`Client`] speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Api {
    Anthropic,
    Openai,
}

pub struct Client {
    http: reqwest::Client,
    provider: Api,
    base: String,
    model: String,
    key: Option<String>,
}

/// The server to use: the configured one, or the provider's own. A bare
/// host for an OpenAI-compatible server gets `/v1` (as Ollama, LM Studio
/// and llama.cpp serve it).
pub fn base_url(s: &AssistantSettings) -> String {
    let url = s.base_url.trim().trim_end_matches('/');
    match s.provider {
        Provider::Anthropic if url.is_empty() => ANTHROPIC_URL.into(),
        Provider::Openai if url.is_empty() => OPENAI_URL.into(),
        Provider::Openai => {
            let path = url.split_once("://").map_or(url, |(_, rest)| rest);
            if path.contains('/') {
                url.into()
            } else {
                format!("{url}/v1")
            }
        }
        Provider::Anthropic => url.into(),
        Provider::ClaudeCode => String::new(),
    }
}

impl Client {
    pub fn new(settings: &AssistantSettings, key: Option<String>) -> Result<Self, String> {
        if settings.model.trim().is_empty() {
            return Err("Choose a model for the assistant in Settings.".into());
        }
        let provider = match settings.provider {
            Provider::Anthropic => Api::Anthropic,
            Provider::Openai => Api::Openai,
            Provider::ClaudeCode => return Err("Claude Code runs through hexd, not an API.".into()),
        };
        if provider == Api::Anthropic && key.is_none() {
            return Err("Add a Claude API key for the assistant in Settings.".into());
        }
        // reqwest is built without a TLS backend of its own; use ring's.
        let _ = rustls::crypto::ring::default_provider().install_default();
        let http = reqwest::Client::builder()
            .connect_timeout(std::time::Duration::from_secs(10))
            .build()
            .map_err(|e| e.to_string())?;
        Ok(Self {
            http,
            provider,
            base: base_url(settings),
            model: settings.model.trim().to_owned(),
            key,
        })
    }

    /// A user message holding `parts` (context first, then the question).
    pub fn user_message(&self, parts: &[String]) -> Value {
        match self.provider {
            Api::Anthropic => json!({
                "role": "user",
                "content": parts.iter().map(|p| json!({"type": "text", "text": p})).collect::<Vec<_>>(),
            }),
            Api::Openai => json!({"role": "user", "content": parts.join("\n\n")}),
        }
    }

    /// Messages carrying tool results, `(call id, output, failed)`, and an
    /// optional note to the model after them.
    pub fn tool_results(
        &self,
        results: Vec<(String, String, bool)>,
        note: Option<&str>,
    ) -> Vec<Value> {
        match self.provider {
            Api::Anthropic => {
                let mut content: Vec<Value> = results
                    .into_iter()
                    .map(|(id, out, failed)| json!({
                        "type": "tool_result", "tool_use_id": id, "content": out, "is_error": failed,
                    }))
                    .collect();
                if let Some(note) = note {
                    content.push(json!({"type": "text", "text": note}));
                }
                vec![json!({"role": "user", "content": content})]
            }
            Api::Openai => {
                let mut messages: Vec<Value> = results
                    .into_iter()
                    .map(|(id, out, _)| json!({"role": "tool", "tool_call_id": id, "content": out}))
                    .collect();
                if let Some(note) = note {
                    messages.push(json!({"role": "user", "content": note}));
                }
                messages
            }
        }
    }

    /// Run one model turn over `history`.
    pub async fn turn(
        &self,
        system: &str,
        tools: &[ToolSpec],
        history: &[Value],
        mut on_text: impl FnMut(&str),
    ) -> Result<Reply, String> {
        let request = match self.provider {
            Api::Anthropic => {
                let mut body = json!({
                    "model": self.model,
                    "max_tokens": MAX_TOKENS,
                    "stream": true,
                    // The system prompt and tools never change: cache them,
                    // and let the API cache the growing conversation too.
                    "system": [{"type": "text", "text": system, "cache_control": {"type": "ephemeral"}}],
                    "messages": history,
                    "cache_control": {"type": "ephemeral"},
                });
                if !tools.is_empty() {
                    body["tools"] = tools
                        .iter()
                        .map(|t| json!({"name": t.name, "description": t.description, "input_schema": t.schema}))
                        .collect();
                }
                self.http
                    .post(format!("{}/v1/messages", self.base))
                    .header("x-api-key", self.key.as_deref().unwrap_or_default())
                    .header("anthropic-version", ANTHROPIC_VERSION)
                    .json(&body)
            }
            Api::Openai => {
                let mut messages = vec![json!({"role": "system", "content": system})];
                messages.extend(history.iter().cloned());
                let mut body = json!({"model": self.model, "stream": true, "messages": messages});
                if !tools.is_empty() {
                    body["tools"] = tools
                        .iter()
                        .map(|t| json!({"type": "function", "function": {
                            "name": t.name, "description": t.description, "parameters": t.schema,
                        }}))
                        .collect();
                }
                let req = self
                    .http
                    .post(format!("{}/chat/completions", self.base))
                    .json(&body);
                match &self.key {
                    Some(key) => req.bearer_auth(key),
                    None => req,
                }
            }
        };

        let response = request
            .send()
            .await
            .map_err(|e| connect_error(&self.base, &e))?;
        let status = response.status();
        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            return Err(http_error(status.as_u16(), &body));
        }

        let mut events = SseReader::default();
        let mut turn = match self.provider {
            Api::Anthropic => Turn::Anthropic(AnthropicTurn::default()),
            Api::Openai => Turn::Openai(OpenaiTurn::default()),
        };
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.map_err(|e| format!("The connection to the model dropped: {e}"))?;
            for data in events.push(&chunk) {
                if data == "[DONE]" {
                    continue;
                }
                let Ok(event) = serde_json::from_str::<Value>(&data) else {
                    continue;
                };
                match &mut turn {
                    Turn::Anthropic(t) => t.apply(&event, &mut on_text)?,
                    Turn::Openai(t) => t.apply(&event, &mut on_text)?,
                }
            }
        }
        match turn {
            Turn::Anthropic(t) => t.finish(),
            Turn::Openai(t) => Ok(t.finish()),
        }
    }
}

enum Turn {
    Anthropic(AnthropicTurn),
    Openai(OpenaiTurn),
}

/// A streamed Messages response, assembled block by block.
#[derive(Default)]
struct AnthropicTurn {
    blocks: Vec<Value>,
    /// Tool input JSON as it streams, per block.
    partial: Vec<String>,
    stop: Option<String>,
}

impl AnthropicTurn {
    fn apply(&mut self, event: &Value, on_text: &mut impl FnMut(&str)) -> Result<(), String> {
        let index = event["index"].as_u64().unwrap_or(0) as usize;
        match event["type"].as_str().unwrap_or_default() {
            "content_block_start" => {
                if self.blocks.len() <= index {
                    self.blocks.resize(index + 1, Value::Null);
                    self.partial.resize(index + 1, String::new());
                }
                self.blocks[index] = event["content_block"].clone();
            }
            "content_block_delta" => {
                let Some(block) = self.blocks.get_mut(index) else {
                    return Ok(());
                };
                let delta = &event["delta"];
                match delta["type"].as_str().unwrap_or_default() {
                    "text_delta" => {
                        let text = delta["text"].as_str().unwrap_or_default();
                        append(block, "text", text);
                        on_text(text);
                    }
                    "thinking_delta" => append(
                        block,
                        "thinking",
                        delta["thinking"].as_str().unwrap_or_default(),
                    ),
                    "signature_delta" => block["signature"] = delta["signature"].clone(),
                    "input_json_delta" => self.partial[index]
                        .push_str(delta["partial_json"].as_str().unwrap_or_default()),
                    _ => {}
                }
            }
            "content_block_stop" => {
                if let (Some(block), Some(json)) =
                    (self.blocks.get_mut(index), self.partial.get(index))
                    && block["type"] == "tool_use"
                {
                    block["input"] = if json.trim().is_empty() {
                        json!({})
                    } else {
                        serde_json::from_str(json).unwrap_or_else(|_| json!({}))
                    };
                }
            }
            "message_delta" => {
                if let Some(stop) = event["delta"]["stop_reason"].as_str() {
                    self.stop = Some(stop.to_owned());
                }
            }
            "error" => {
                return Err(format!(
                    "The model reported an error: {}",
                    event["error"]["message"].as_str().unwrap_or("unknown")
                ));
            }
            _ => {}
        }
        Ok(())
    }

    fn finish(self) -> Result<Reply, String> {
        let blocks: Vec<Value> = self.blocks.into_iter().filter(|b| !b.is_null()).collect();
        let calls = blocks
            .iter()
            .filter(|b| b["type"] == "tool_use")
            .map(|b| ToolCall {
                id: b["id"].as_str().unwrap_or_default().to_owned(),
                name: b["name"].as_str().unwrap_or_default().to_owned(),
                input: b["input"].clone(),
            })
            .collect();
        let stop = match self.stop.as_deref() {
            Some("tool_use") => Stop::Tools,
            Some("max_tokens") => Stop::Length,
            Some("refusal") => Stop::Refused,
            Some(_) => Stop::Done,
            None => return Err("The model's reply ended early.".into()),
        };
        Ok(Reply {
            calls,
            stop,
            message: json!({"role": "assistant", "content": blocks}),
        })
    }
}

/// A streamed chat completion: text plus tool calls built up by index.
#[derive(Default)]
struct OpenaiTurn {
    text: String,
    /// (id, name, arguments JSON) per tool call index.
    calls: Vec<(String, String, String)>,
    finish: Option<String>,
}

impl OpenaiTurn {
    fn apply(&mut self, event: &Value, on_text: &mut impl FnMut(&str)) -> Result<(), String> {
        if let Some(message) = event["error"]["message"].as_str() {
            return Err(format!("The model reported an error: {message}"));
        }
        let choice = &event["choices"][0];
        let delta = &choice["delta"];
        if let Some(text) = delta["content"].as_str() {
            self.text.push_str(text);
            on_text(text);
        }
        if let Some(calls) = delta["tool_calls"].as_array() {
            for (n, call) in calls.iter().enumerate() {
                let index = call["index"]
                    .as_u64()
                    .map_or(self.calls.len().max(n), |i| i as usize);
                if self.calls.len() <= index {
                    self.calls.resize(index + 1, Default::default());
                }
                let entry = &mut self.calls[index];
                if let Some(id) = call["id"].as_str() {
                    entry.0 = id.to_owned();
                }
                if let Some(name) = call["function"]["name"].as_str() {
                    entry.1.push_str(name);
                }
                match &call["function"]["arguments"] {
                    Value::String(args) => entry.2.push_str(args),
                    // Some servers send the arguments as an object.
                    Value::Object(_) => entry.2 = call["function"]["arguments"].to_string(),
                    _ => {}
                }
            }
        }
        if let Some(reason) = choice["finish_reason"].as_str() {
            self.finish = Some(reason.to_owned());
        }
        Ok(())
    }

    fn finish(self) -> Reply {
        let calls: Vec<ToolCall> = self
            .calls
            .into_iter()
            .enumerate()
            .filter(|(_, (_, name, _))| !name.is_empty())
            .map(|(n, (id, name, args))| ToolCall {
                id: if id.is_empty() {
                    format!("call_{n}")
                } else {
                    id
                },
                name,
                input: serde_json::from_str(&args).unwrap_or_else(|_| json!({})),
            })
            .collect();
        let stop = match self.finish.as_deref() {
            _ if !calls.is_empty() => Stop::Tools,
            Some("length") => Stop::Length,
            Some("content_filter") => Stop::Refused,
            _ => Stop::Done,
        };
        let mut message = json!({"role": "assistant", "content": self.text});
        if !calls.is_empty() {
            message["tool_calls"] = calls
                .iter()
                .map(|c| {
                    json!({"id": c.id, "type": "function", "function": {
                        "name": c.name, "arguments": c.input.to_string(),
                    }})
                })
                .collect();
        }
        Reply {
            calls,
            stop,
            message,
        }
    }
}

fn append(block: &mut Value, field: &str, text: &str) {
    let mut s = block[field].as_str().unwrap_or_default().to_owned();
    s.push_str(text);
    block[field] = Value::String(s);
}

/// Splits a server-sent event stream into each event's `data`.
#[derive(Default)]
struct SseReader {
    buf: Vec<u8>,
}

impl SseReader {
    fn push(&mut self, chunk: &[u8]) -> Vec<String> {
        self.buf.extend_from_slice(chunk);
        let mut out = Vec::new();
        while let Some(end) = self.buf.iter().position(|&b| b == b'\n') {
            let line: Vec<u8> = self.buf.drain(..=end).collect();
            let line = String::from_utf8_lossy(&line);
            let line = line.trim_end_matches(['\r', '\n']);
            if let Some(data) = line.strip_prefix("data:") {
                out.push(data.trim_start().to_owned());
            }
        }
        out
    }
}

fn connect_error(base: &str, e: &reqwest::Error) -> String {
    if e.is_connect() || e.is_timeout() {
        format!(
            "Couldn't reach the model at {base}. Check the server address in Settings and that the server is running."
        )
    } else {
        format!("Couldn't send the request to {base}: {e}")
    }
}

fn http_error(status: u16, body: &str) -> String {
    let detail = serde_json::from_str::<Value>(body)
        .ok()
        .and_then(|v| {
            v["error"]["message"]
                .as_str()
                .or(v["error"].as_str())
                .or(v["message"].as_str())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| body.chars().take(300).collect());
    let hint = match status {
        401 | 403 => " Check the API key in Settings.",
        404 => " Check the model name and server address in Settings.",
        429 => " The provider is rate limiting; try again shortly.",
        _ => "",
    };
    format!("The model's server said {status}: {detail}.{hint}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sse_lines_split_across_chunks() {
        let mut r = SseReader::default();
        assert!(r.push(b"event: ping\ndata: {\"a\"").is_empty());
        assert_eq!(
            r.push(b":1}\r\n\r\ndata: [DONE]\n"),
            vec!["{\"a\":1}", "[DONE]"]
        );
    }

    #[test]
    fn anthropic_stream_keeps_thinking_and_tool_input() {
        let events = [
            json!({"type": "content_block_start", "index": 0, "content_block": {"type": "thinking", "thinking": ""}}),
            json!({"type": "content_block_delta", "index": 0, "delta": {"type": "signature_delta", "signature": "sig"}}),
            json!({"type": "content_block_start", "index": 1, "content_block": {"type": "text", "text": ""}}),
            json!({"type": "content_block_delta", "index": 1, "delta": {"type": "text_delta", "text": "Let me "}}),
            json!({"type": "content_block_delta", "index": 1, "delta": {"type": "text_delta", "text": "look."}}),
            json!({"type": "content_block_start", "index": 2, "content_block": {"type": "tool_use", "id": "t1", "name": "search", "input": {}}}),
            json!({"type": "content_block_delta", "index": 2, "delta": {"type": "input_json_delta", "partial_json": "{\"query\": \"luna"}}),
            json!({"type": "content_block_delta", "index": 2, "delta": {"type": "input_json_delta", "partial_json": "chron\"}"}}),
            json!({"type": "content_block_stop", "index": 2}),
            json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"}}),
        ];
        let mut t = AnthropicTurn::default();
        let mut text = String::new();
        for e in &events {
            t.apply(e, &mut |s: &str| text.push_str(s)).unwrap();
        }
        let reply = t.finish().unwrap();
        assert_eq!(text, "Let me look.");
        assert_eq!(reply.stop, Stop::Tools);
        assert_eq!(reply.calls[0].input["query"], "lunachron");
        let content = &reply.message["content"];
        assert_eq!(content[0]["signature"], "sig");
        assert_eq!(content[1]["text"], "Let me look.");
    }

    #[test]
    fn openai_stream_builds_tool_calls() {
        let events = [
            json!({"choices": [{"delta": {"content": "Hi"}}]}),
            json!({"choices": [{"delta": {"tool_calls": [{"index": 0, "id": "c1", "function": {"name": "search", "arguments": "{\"query\":"}}]}}]}),
            json!({"choices": [{"delta": {"tool_calls": [{"index": 0, "function": {"arguments": "\"x\"}"}}]}}]}),
            json!({"choices": [{"delta": {}, "finish_reason": "tool_calls"}]}),
        ];
        let mut t = OpenaiTurn::default();
        for e in &events {
            t.apply(e, &mut |_: &str| {}).unwrap();
        }
        let reply = t.finish();
        assert_eq!(reply.stop, Stop::Tools);
        assert_eq!(reply.calls[0].id, "c1");
        assert_eq!(reply.calls[0].input["query"], "x");
        assert_eq!(reply.message["tool_calls"][0]["function"]["name"], "search");
    }

    #[test]
    fn server_addresses() {
        let mut s = AssistantSettings {
            provider: Provider::Anthropic,
            ..AssistantSettings::default()
        };
        assert_eq!(base_url(&s), ANTHROPIC_URL);
        s.provider = Provider::Openai;
        assert_eq!(base_url(&s), OPENAI_URL);
        s.base_url = "http://10.0.0.5:11434/".into();
        assert_eq!(base_url(&s), "http://10.0.0.5:11434/v1");
        s.base_url = "https://llm.example.com/api/v1".into();
        assert_eq!(base_url(&s), "https://llm.example.com/api/v1");
    }

    #[test]
    fn errors_say_what_to_fix() {
        let e = http_error(
            401,
            r#"{"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key"}}"#,
        );
        assert!(
            e.contains("invalid x-api-key") && e.contains("API key"),
            "{e}"
        );
    }
}

#[cfg(test)]
mod wire {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// A one-shot HTTP server that answers with `body` as an event stream
    /// and hands back the request it got.
    async fn serve(body: &'static str) -> (String, tokio::task::JoinHandle<String>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut req = Vec::new();
            let mut buf = [0u8; 8192];
            // Headers, then the JSON body (its length from Content-Length).
            loop {
                let n = sock.read(&mut buf).await.unwrap();
                req.extend_from_slice(&buf[..n]);
                let text = String::from_utf8_lossy(&req);
                if let Some(end) = text.find("\r\n\r\n") {
                    let len = text[..end]
                        .lines()
                        .find_map(|l| {
                            l.to_lowercase()
                                .strip_prefix("content-length:")
                                .map(|v| v.trim().parse::<usize>().unwrap())
                        })
                        .unwrap_or(0);
                    if req.len() >= end + 4 + len {
                        break;
                    }
                }
            }
            let head = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                body.len()
            );
            sock.write_all(head.as_bytes()).await.unwrap();
            // In two pieces, to cross an event boundary.
            let (a, b) = body.split_at(body.len() / 2);
            sock.write_all(a.as_bytes()).await.unwrap();
            sock.flush().await.unwrap();
            sock.write_all(b.as_bytes()).await.unwrap();
            String::from_utf8_lossy(&req).into_owned()
        });
        (format!("http://{addr}"), task)
    }

    #[tokio::test]
    async fn openai_compatible_server_over_http() {
        let (url, server) = serve(concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"Two sessions \"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{\"content\":\"are idle.\"},\"finish_reason\":\"stop\"}]}\n\n",
            "data: [DONE]\n\n",
        ))
        .await;
        let settings = AssistantSettings {
            provider: Provider::Openai,
            model: "llama3.1".into(),
            base_url: url,
            acknowledged: true,
            ..AssistantSettings::default()
        };
        let client = Client::new(&settings, None).unwrap();
        let history = [client.user_message(&["context".into(), "what's idle?".into()])];
        let tools = [ToolSpec {
            name: "list_sessions",
            description: "List sessions",
            schema: json!({"type": "object", "properties": {}}),
        }];
        let mut text = String::new();
        let reply = client
            .turn("system prompt", &tools, &history, |t| text.push_str(t))
            .await
            .unwrap();
        assert_eq!(text, "Two sessions are idle.");
        assert_eq!(reply.stop, Stop::Done);
        let request = server.await.unwrap();
        assert!(
            request.starts_with("POST /v1/chat/completions"),
            "{request}"
        );
        let body: Value =
            serde_json::from_str(&request[request.find("\r\n\r\n").unwrap() + 4..]).unwrap();
        assert_eq!(body["messages"][0]["role"], "system");
        assert_eq!(body["messages"][1]["content"], "context\n\nwhat's idle?");
        assert_eq!(body["tools"][0]["function"]["name"], "list_sessions");
    }

    #[tokio::test]
    async fn anthropic_api_over_http() {
        let (url, server) = serve(concat!(
            "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{}}\n\n",
            "event: content_block_start\ndata: {\"type\":\"content_block_start\",\"index\":0,\"content_block\":{\"type\":\"text\",\"text\":\"\"}}\n\n",
            "event: content_block_delta\ndata: {\"type\":\"content_block_delta\",\"index\":0,\"delta\":{\"type\":\"text_delta\",\"text\":\"ready\"}}\n\n",
            "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
            "event: message_delta\ndata: {\"type\":\"message_delta\",\"delta\":{\"stop_reason\":\"end_turn\"}}\n\n",
            "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
        ))
        .await;
        let settings = AssistantSettings {
            provider: Provider::Anthropic,
            model: "claude-haiku-5-5".into(),
            base_url: url,
            acknowledged: true,
            ..AssistantSettings::default()
        };
        let client = Client::new(&settings, Some("sk-test".into())).unwrap();
        let history = [client.user_message(&["hi".into()])];
        let mut text = String::new();
        let reply = client
            .turn("sys", &[], &history, |t| text.push_str(t))
            .await
            .unwrap();
        assert_eq!((text.as_str(), reply.stop), ("ready", Stop::Done));
        let request = server.await.unwrap();
        assert!(request.starts_with("POST /v1/messages"), "{request}");
        let lower = request.to_lowercase();
        assert!(
            lower.contains("x-api-key: sk-test") && lower.contains("anthropic-version: 2026-10-21")
        );
        let body: Value =
            serde_json::from_str(&request[request.find("\r\n\r\n").unwrap() + 4..]).unwrap();
        assert_eq!(body["model"], "claude-haiku-5-5");
        assert_eq!(body["system"][0]["cache_control"]["type"], "ephemeral");
        assert!(body.get("tools").is_none());
        assert!(body.get("temperature").is_none());
    }
}
