//! The hex assistant: a model you choose (Claude, a local server, any
//! OpenAI-compatible API) that answers questions about your sessions by
//! reading them through hexd. Model calls run here in the app, so API keys
//! never pass through hexd.
//!
//! The "agent" provider runs an agent tool (Claude Code, Codex) instead,
//! with the user's own login: hexd runs it through the tool's adapter and
//! serves it the same tools over MCP. Tools that act wait for the user's
//! approval in the panel.

mod llm;
mod secret;
mod tools;

use crate::{
    config::{self, AssistantSettings, Provider},
    daemon::DaemonClient,
};
use hex_protocol::SessionId;
use serde::Deserialize;
use serde_json::{Value, json};
use std::time::{SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter, State};
use tokio::sync::{Mutex, Notify};

/// Progress of an answer: `text` (a piece of the reply), `tool` (a call
/// starting) and `tool_done`.
pub const EVENT: &str = "hex://assistant";

/// The system prompt: the fixed part, then the user's routing rules.
fn system_prompt(settings: &AssistantSettings) -> String {
    let mut out = SYSTEM.to_owned();
    let rules: Vec<String> = settings
        .routes
        .iter()
        .filter(|r| !r.when.trim().is_empty())
        .map(|r| {
            let mut how = vec![if r.spell.trim().is_empty() {
                "the default agent tool (leave spell out)".to_owned()
            } else {
                format!("spell '{}'", r.spell.trim())
            }];
            if !r.agent.trim().is_empty() {
                how.push(format!(
                    "agent '{}' (it picks its own model and effort)",
                    r.agent.trim()
                ));
            }
            if !r.team.trim().is_empty() {
                how.push(format!(
                    "team '{}' (it picks its own model and effort)",
                    r.team.trim()
                ));
            }
            if !r.model.trim().is_empty() {
                how.push(format!("model '{}'", r.model.trim()));
            }
            format!("- {}: {}", r.when.trim(), how.join(", "))
        })
        .collect();
    if !rules.is_empty() {
        out.push_str(
            "\n\nAnswer questions and lookups yourself; start a session only for work the user wants done. When you start one (cast_session), use the first of the user's routing rules that fits, \
             and give it as the reason, e.g. 'planning a new project → plan team'. If none fits, choose the \
             simplest setup that will do the job well, and say so. Rules:\n",
        );
        out.push_str(&rules.join("\n"));
    }
    out
}

/// Model turns per question, tool calls included.
const MAX_STEPS: usize = 14;

const SYSTEM: &str = "\
You are the assistant built into hex, a terminal app where the user runs many AI coding agent sessions \
(mostly Claude Code, also other agents and plain shells) side by side, grouped by git project and branch.

You answer questions about those sessions: what each is working on, how far it got, what is waiting on \
the user, what was said or decided, where an error came from. Look before you answer: use the tools to \
read conversations, terminals and search results rather than guessing, and say so when you can't find \
something. For \"how far did we get\" questions, read the session's recent conversation, then summarise \
what was done, what is in progress and what is left.

Read as little as answers the question: what you read costs the user. Use the session list first, then \
search (or read_conversation with a query) to find where something was discussed, and read only the \
sessions and messages that matter. Start with the default number of messages; page back only if needed.

Each user message starts with the current time and the sessions open right now; sessions are named by \
the first 8 characters of their id. When you mention a session, link it as [project · branch](#session-<id>) \
so the user can click through to it.

You can also act, when the user asks: start a session (cast_session), send a message to an agent that \
is waiting for a prompt (send_prompt), and bring a session into view (show_session). The user sees each \
action and may refuse; if they do, don't retry, ask what they want instead. Don't act unprompted. When \
starting an agent on new work, give it a complete first message (the goal, constraints and what's \
decided) so it doesn't have to rediscover them. You can't stop or close sessions.

Be brief and concrete: answer first, then the details that support it. Use short markdown: lists, `code`, \
no headings for short answers.";

#[derive(Default)]
pub struct Assistant {
    chat: Mutex<Chat>,
    stop: Notify,
}

#[derive(Default)]
struct Chat {
    /// Provider, server and model the history was built with.
    with: String,
    history: Vec<Value>,
}

#[derive(Debug, Deserialize)]
pub struct Ask {
    pub text: String,
    /// The user's local time, as they'd say it.
    pub local_time: String,
    /// The session the user is looking at.
    pub focused: Option<SessionId>,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn settings() -> AssistantSettings {
    config::get_settings().settings.assistant
}

async fn key(s: &AssistantSettings) -> Option<String> {
    let s = s.clone();
    tokio::task::spawn_blocking(move || secret::get(&s))
        .await
        .ok()
        .flatten()
}

/// Answer `ask`, streaming progress as [`EVENT`]s. Returns how the answer
/// ended: `done`, `length` (cut short), `refused` or `steps` (gave up).
#[tauri::command]
pub async fn assistant_ask(
    app: AppHandle,
    assistant: State<'_, Assistant>,
    client: State<'_, DaemonClient>,
    ask: Ask,
) -> Result<String, String> {
    let settings = settings();
    let now = now_ms();
    let sessions = client.sessions();
    let focused = ask
        .focused
        .and_then(|id| sessions.iter().find(|s| s.id == id))
        .map(|s| {
            format!(
                "The user is looking at {} ({}).\n",
                tools::label(s),
                tools::short(s.id)
            )
        })
        .unwrap_or_default();
    let context = format!(
        "It is {}. {focused}Sessions open in hex:\n{}",
        ask.local_time,
        tools::session_list(&sessions, now)
    );
    if settings.provider == Provider::Agent {
        let _answering = assistant
            .chat
            .try_lock()
            .map_err(|_| "The assistant is still answering.".to_string())?;
        let text = format!("{context}\n\n{}", ask.text);
        return client
            .agent_ask(
                settings.tool.clone(),
                settings.model.clone(),
                system_prompt(&settings),
                text,
            )
            .await;
    }
    let llm = llm::Client::new(&settings, key(&settings).await)?;
    let mut chat = assistant
        .chat
        .try_lock()
        .map_err(|_| "The assistant is still answering.".to_string())?;
    let with = format!(
        "{:?} {} {}",
        settings.provider,
        llm::base_url(&settings),
        settings.model
    );
    if chat.with != with {
        chat.history.clear();
        chat.with = with;
    }

    let before = chat.history.len();
    chat.history.push(llm.user_message(&[context, ask.text]));

    let system = system_prompt(&settings);
    let answer = answer(&app, &llm, &client, &system, &mut chat.history);
    let result = tokio::select! {
        r = answer => r,
        () = assistant.stop.notified() => Err("Stopped.".to_string()),
    };
    if result.is_err() {
        // Forget the unfinished exchange, so the history stays valid.
        chat.history.truncate(before);
    }
    result.map(str::to_owned)
}

async fn answer(
    app: &AppHandle,
    llm: &llm::Client,
    client: &DaemonClient,
    system: &str,
    history: &mut Vec<Value>,
) -> Result<&'static str, String> {
    let specs = tools::specs();
    for step in 1..=MAX_STEPS {
        let reply = llm
            .turn(system, &specs, history, |text| {
                let _ = app.emit(EVENT, json!({"kind": "text", "text": text}));
            })
            .await?;
        history.push(reply.message);
        match reply.stop {
            llm::Stop::Done => return Ok("done"),
            llm::Stop::Length => return Ok("length"),
            llm::Stop::Refused => return Ok("refused"),
            llm::Stop::Tools if step == MAX_STEPS => return Ok("steps"),
            llm::Stop::Tools => {}
        }
        let sessions = client.sessions();
        let mut results = Vec::new();
        for call in reply.calls {
            let summary = tools::describe(&call.name, &call.input, &sessions);
            let _ = app.emit(
                EVENT,
                json!({"kind": "tool", "id": call.id, "summary": summary}),
            );
            let out = tools::run(client, &call.name, &call.input).await;
            let failed = out.is_err();
            let _ = app.emit(
                EVENT,
                json!({"kind": "tool_done", "id": call.id, "failed": failed, "error": out.as_ref().err()}),
            );
            results.push((call.id, out.unwrap_or_else(|e| e), failed));
        }
        let note = (step + 1 == MAX_STEPS).then_some(
            "That was your last look: answer now with what you have found, without calling tools.",
        );
        history.extend(llm.tool_results(results, note));
    }
    Ok("steps")
}

/// Stop the answer in progress.
#[tauri::command]
pub fn assistant_stop(assistant: State<'_, Assistant>, client: State<'_, DaemonClient>) {
    assistant.stop.notify_waiters();
    client.claude_stop();
}

/// Start a new conversation.
#[tauri::command]
pub async fn assistant_reset(
    assistant: State<'_, Assistant>,
    client: State<'_, DaemonClient>,
) -> Result<(), String> {
    assistant.stop.notify_waiters();
    client.claude_stop();
    assistant.chat.lock().await.history.clear();
    Ok(())
}

/// Send a tiny request with `settings` (as filled in, maybe not saved yet)
/// and return what the model said.
#[tauri::command]
pub async fn assistant_test(
    client: State<'_, DaemonClient>,
    settings: AssistantSettings,
) -> Result<String, String> {
    if settings.provider == Provider::Agent {
        return client
            .agent_test(settings.tool.clone(), settings.model.clone())
            .await;
    }
    let llm = llm::Client::new(&settings, key(&settings).await)?;
    let mut text = String::new();
    let history = [llm.user_message(&["Reply with the single word: ready".into()])];
    llm.turn(
        "You are a connection test. Follow the instruction exactly.",
        &[],
        &history,
        |t| text.push_str(t),
    )
    .await?;
    Ok(text.trim().to_owned())
}

#[tauri::command]
pub async fn assistant_key_status(
    settings: AssistantSettings,
) -> Result<secret::KeyStatus, String> {
    tokio::task::spawn_blocking(move || secret::status(&settings))
        .await
        .map_err(|e| e.to_string())
}

/// Save the API key for `settings`' provider and server; `None` removes it.
#[tauri::command]
pub async fn assistant_set_key(
    settings: AssistantSettings,
    key: Option<String>,
) -> Result<(), String> {
    tokio::task::spawn_blocking(move || secret::set(&settings, key.as_deref()))
        .await
        .map_err(|e| e.to_string())?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routing_rules_reach_the_prompt() {
        let prompt = system_prompt(&AssistantSettings::default());
        assert!(prompt.starts_with(SYSTEM));
        assert!(prompt.contains("- Planning: a new project, a large feature, or anything with open design questions: the default agent tool (leave spell out), team 'plan'"), "{prompt}");
        assert!(prompt.contains("A small, specific change or fix: the default agent tool (leave spell out), agent 'builder'"));
        assert!(prompt.contains("Answer questions and lookups yourself"));
        let none = AssistantSettings {
            routes: vec![],
            ..AssistantSettings::default()
        };
        assert_eq!(system_prompt(&none), SYSTEM);
    }
}
