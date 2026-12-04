//! Approvals: before a model's action runs (start a session, type into
//! one), the user sees exactly what will happen and allows or refuses it.
//!
//! Each approval belongs to hexd, is used once, and covers one action,
//! already resolved to what will run, so what was shown is what happens.
//! It lapses after a while, and is withdrawn if the caller goes away.
//!
//! This is consent, not a sandbox: it keeps a model from acting without
//! you, but any program running as you can reach hexd's socket anyway.

use hex_protocol::{Approval, Choice, DaemonMsg};
use parking_lot::Mutex;
use std::collections::BTreeMap;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
    time::Duration,
};
use tokio::sync::{broadcast, oneshot, watch};

/// Allowed or not, and the card's choices as answered.
type Answer = (bool, BTreeMap<String, bool>, Option<String>);

/// How long a card waits for an answer.
const LAPSE: Duration = Duration::from_secs(10 * 60);

#[derive(Default)]
pub struct Approvals {
    next: AtomicU64,
    pending: Mutex<HashMap<u64, (Approval, oneshot::Sender<Answer>)>>,
}

impl Approvals {
    /// Approvals still waiting, for a client that just connected.
    pub fn pending(&self) -> Vec<Approval> {
        let mut list: Vec<Approval> = self
            .pending
            .lock()
            .values()
            .map(|(a, _)| a.clone())
            .collect();
        list.sort_by_key(|a| a.id);
        list
    }

    /// Answer approval `id`. Each can be answered once; later answers (from
    /// another window, say) do nothing.
    pub fn answer(
        &self,
        id: u64,
        allow: bool,
        choices: BTreeMap<String, bool>,
        reason: Option<String>,
    ) {
        if let Some((_, reply)) = self.pending.lock().remove(&id) {
            let _ = reply.send((allow, choices, reason));
        }
    }

    /// Ask the user to allow an action; `Ok` once they do. `gone` turns true
    /// (or closes) when the caller disconnects, which withdraws the card.
    pub async fn ask(
        &self,
        events: &broadcast::Sender<DaemonMsg>,
        caller: &str,
        title: String,
        details: Vec<(String, String)>,
        gone: watch::Receiver<bool>,
    ) -> Result<(), String> {
        self.ask_with(events, caller, title, details, Vec::new(), gone)
            .await
            .map(|_| ())
    }

    /// A card that's a choice of hex's own (its buttons say what each
    /// does); `Ok` for the first.
    pub async fn ask_labeled(
        &self,
        events: &broadcast::Sender<DaemonMsg>,
        caller: &str,
        title: String,
        details: Vec<(String, String)>,
        labels: hex_protocol::CardLabels,
        gone: watch::Receiver<bool>,
    ) -> Result<(), String> {
        self.card(
            events,
            caller,
            title,
            details,
            Vec::new(),
            Some(labels),
            gone,
        )
        .await
        .map(|_| ())
    }

    /// [`ask`](Self::ask) with options to tick; returns how they were
    /// answered (a choice left out keeps its starting value).
    pub async fn ask_with(
        &self,
        events: &broadcast::Sender<DaemonMsg>,
        caller: &str,
        title: String,
        details: Vec<(String, String)>,
        choices: Vec<Choice>,
        gone: watch::Receiver<bool>,
    ) -> Result<BTreeMap<String, bool>, String> {
        self.card(events, caller, title, details, choices, None, gone)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn card(
        &self,
        events: &broadcast::Sender<DaemonMsg>,
        caller: &str,
        title: String,
        details: Vec<(String, String)>,
        choices: Vec<Choice>,
        labels: Option<hex_protocol::CardLabels>,
        mut gone: watch::Receiver<bool>,
    ) -> Result<BTreeMap<String, bool>, String> {
        let defaults: BTreeMap<String, bool> =
            choices.iter().map(|c| (c.key.clone(), c.on)).collect();
        let id = self.next.fetch_add(1, Ordering::Relaxed) + 1;
        let approval = Approval {
            id,
            caller: if caller.is_empty() {
                "A model".into()
            } else {
                caller.to_owned()
            },
            title,
            details,
            expires_ms: crate::session::now_ms() + LAPSE.as_millis() as u64,
            choices,
            labels,
        };
        let (reply, answer) = oneshot::channel();
        self.pending.lock().insert(id, (approval.clone(), reply));
        let _ = events.send(DaemonMsg::ApprovalRequest { approval });

        let outcome = tokio::select! {
            answer = answer => match answer {
                Ok((true, mut picked, _)) => {
                    // Only the card's own choices, defaulting to how they started.
                    picked.retain(|k, _| defaults.contains_key(k));
                    let mut out = defaults.clone();
                    out.extend(picked);
                    Ok(out)
                }
                Ok((false, _, reason)) => Err(match reason.as_deref().map(str::trim).filter(|r| !r.is_empty()) {
                    Some(why) => format!("The user declined, saying: \"{why}\". Don't retry the same thing; adjust to what they said, or ask."),
                    None => "The user declined. Don't retry unless they ask; ask what they'd like instead.".to_string(),
                }),
                Err(_) => Err("The approval was withdrawn.".to_string()),
            },
            () = tokio::time::sleep(LAPSE) => Err("Nobody answered within 10 minutes, so nothing was done.".to_string()),
            _ = gone.wait_for(|g| *g) => Err("The caller went away, so nothing was done.".to_string()),
        };
        self.pending.lock().remove(&id);
        let _ = events.send(DaemonMsg::ApprovalResolved {
            id,
            allowed: outcome.is_ok(),
        });
        outcome
    }
}

/// A value from settings.toml's `[assistant]` table (the app writes it).
pub fn setting(key: &str) -> Option<String> {
    setting_at(&["assistant", key])
}

/// A string from settings.toml at `path` (e.g. `["planning", "second_pass", "when"]`).
pub fn setting_at(path: &[&str]) -> Option<String> {
    setting_value(path)?.as_str().map(str::to_owned)
}

/// A list of strings at `path` in settings.toml.
pub fn setting_list(path: &[&str]) -> Option<Vec<String>> {
    Some(
        setting_value(path)?
            .as_array()?
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect(),
    )
}

pub(crate) fn setting_value(path: &[&str]) -> Option<toml::Value> {
    let file: PathBuf = crate::spells::config_path()?.with_file_name("settings.toml");
    let text = std::fs::read_to_string(file).ok()?;
    let mut value: toml::Value = toml::from_str(&text).ok()?;
    for key in path {
        value = value.get(key)?.clone();
    }
    Some(value)
}

/// Whether actions need approval: `assistant.confirm`, "always" (the
/// default) or "never".
pub fn required() -> bool {
    setting("confirm").as_deref() != Some("never")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn approvals_are_single_use_and_withdrawn_when_the_caller_leaves() {
        let approvals = std::sync::Arc::new(Approvals::default());
        let (events, mut seen) = broadcast::channel(16);
        let (_keep, gone) = watch::channel(false);

        let ask = {
            let (a, e, g) = (approvals.clone(), events.clone(), gone.clone());
            tokio::spawn(async move { a.ask(&e, "Ask hex", "Start".into(), vec![], g).await })
        };
        let DaemonMsg::ApprovalRequest { approval } = seen.recv().await.unwrap() else {
            panic!("expected a request")
        };
        assert_eq!(approvals.pending().len(), 1);
        approvals.answer(approval.id, true, Default::default(), None);
        approvals.answer(approval.id, false, Default::default(), None); // too late; ignored
        assert_eq!(ask.await.unwrap(), Ok(()));
        assert!(matches!(
            seen.recv().await.unwrap(),
            DaemonMsg::ApprovalResolved { allowed: true, .. }
        ));
        assert!(approvals.pending().is_empty());

        let (leave, gone) = watch::channel(false);
        let ask = {
            let (a, e) = (approvals.clone(), events.clone());
            tokio::spawn(async move { a.ask(&e, "", "Send".into(), vec![], gone).await })
        };
        let _ = seen.recv().await.unwrap();
        leave.send(true).unwrap();
        assert!(ask.await.unwrap().unwrap_err().contains("went away"));
        assert!(approvals.pending().is_empty());
    }
}
