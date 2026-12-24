//! Messages from the user's phone into a Claude Code session that is working
//! outside Agonso (VS Code, Xcode, a terminal), without stopping it.
//!
//! Claude Code runs hooks after every tool call and before it ends its turn;
//! `agonso steer --hook` hands over what the phone sent meanwhile, and the
//! agent reads it at that point of its work. While nothing waits, the hook is
//! only a check whether the [`Paths::steer_waiting`] file exists, so sessions
//! are not slowed down.
//!
//! Only phones confirmed on the controller's screen may write
//! (`phones_answer_external`, as for the answers in `questions_ext`), never
//! this machine's own control API: agents can read its token, and an agent
//! must not speak to another one as the user. Messages are kept in memory.

use std::{collections::HashMap, time::Duration};

use anyhow::{Result, anyhow, bail, ensure};
use serde_json::{Value, json};
use tracing::{info, warn};

use super::Daemon;
use crate::{
    MachineId,
    agents::{
        external::{CLAUDE, ExternalSession, ExternalState},
        questions::MAX_TEXT,
        steer::{SteerMessage, SteerState},
    },
    config::Paths,
    net::Request,
    util::now_secs,
};

/// Messages remembered per session (the phone shows them in the conversation).
const KEEP: usize = 20;
/// Sessions remembered.
const KEEP_SESSIONS: usize = 100;
/// A message the session did not read this long after its turn ended is
/// missed: read later, in another context, it could do harm.
const MISSED_AFTER_SECS: u64 = 10;

/// By conversation id.
#[derive(Default)]
pub struct SteerRuntime {
    messages: std::sync::Mutex<HashMap<String, Vec<SteerMessage>>>,
}

impl SteerRuntime {
    fn push(&self, conversation: &str, message: SteerMessage) -> Result<()> {
        let mut all = self.messages.lock().unwrap();
        let list = all.entry(conversation.to_string()).or_default();
        ensure!(
            list.iter()
                .filter(|m| m.state == SteerState::Waiting)
                .count()
                < KEEP / 2,
            "too many messages wait for this session already"
        );
        list.push(message);
        if list.len() > KEEP {
            list.remove(0);
        }
        if all.len() > KEEP_SESSIONS {
            let oldest = all
                .iter()
                .min_by_key(|(_, l)| l.last().map_or(0, |m| m.at))
                .map(|(id, _)| id.clone());
            if let Some(id) = oldest {
                all.remove(&id);
            }
        }
        Ok(())
    }

    /// The texts waiting for `conversation`, now read.
    fn take(&self, conversation: &str) -> Vec<String> {
        let mut all = self.messages.lock().unwrap();
        let now = now_secs();
        all.get_mut(conversation)
            .into_iter()
            .flatten()
            .filter(|m| m.state == SteerState::Waiting)
            .map(|m| {
                m.state = SteerState::Read;
                m.read_at = Some(now);
                m.text.clone()
            })
            .collect()
    }

    fn any_waiting(&self) -> bool {
        self.messages
            .lock()
            .unwrap()
            .values()
            .flatten()
            .any(|m| m.state == SteerState::Waiting)
    }

    /// Put the messages on `session`; ones it finished without are missed.
    fn attach(&self, session: &mut ExternalSession) {
        let mut all = self.messages.lock().unwrap();
        let Some(list) = all.get_mut(&session.id) else {
            return;
        };
        if session.state != ExternalState::Working && !session.waiting {
            let now = now_secs();
            for m in list.iter_mut().filter(|m| {
                m.state == SteerState::Waiting
                    && now.saturating_sub(m.at.max(session.updated_at)) >= MISSED_AFTER_SECS
            }) {
                m.state = SteerState::Missed;
            }
        }
        session.messages = list.clone();
    }
}

/// What the hook prints so that the agent reads `texts` at this `event`.
fn hook_output(event: &str, texts: &[String]) -> Option<Value> {
    if texts.is_empty() {
        return None;
    }
    let text = format!(
        "The user sent this message from their phone while you were working (through Agonso). \
         Take it into account now, as you would any message of theirs:\n\n{}",
        texts.join("\n\n")
    );
    match event {
        "PostToolUse" => Some(json!({
            "hookSpecificOutput": { "hookEventName": event, "additionalContext": text }
        })),
        "Stop" => Some(json!({ "decision": "block", "reason": text })),
        _ => None,
    }
}

impl Daemon {
    /// Keep the file the hook looks for in step with what waits.
    pub(super) fn steer_mark(&self) {
        let path = self.paths.steer_waiting();
        let result = if self.steer.any_waiting() {
            std::fs::write(&path, b"")
        } else {
            match std::fs::remove_file(&path) {
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
                other => other,
            }
        };
        if let Err(err) = result {
            warn!("{}: {err}", path.display());
        }
    }

    /// `POST /v1/steer/take`: what a hook event of Claude Code brings back.
    pub fn steer_take(&self, input: &Value) -> Option<Value> {
        let event = input["hook_event_name"].as_str()?;
        // A helper agent would take it for its own task.
        if !matches!(event, "PostToolUse" | "Stop") || input["agent_id"].is_string() {
            return None;
        }
        let texts = self.steer.take(input["session_id"].as_str()?);
        self.steer_mark();
        hook_output(event, &texts)
    }

    pub(super) fn attach_steer(&self, sessions: &mut [ExternalSession]) {
        let on = self.config().phones_answer_external;
        for session in sessions {
            session.can_steer =
                on && session.agent == CLAUDE && session.state == ExternalState::Working;
            self.steer.attach(session);
        }
        self.steer_mark();
    }

    /// `peer` writes to a session here.
    pub(super) async fn serve_steer(
        &self,
        peer: &MachineId,
        conversation: String,
        text: String,
    ) -> Result<()> {
        let name = self.config().machine_name;
        ensure!(
            self.answers_external(peer),
            "{name} does not take messages for its sessions from this device"
        );
        let text = text.trim().to_string();
        ensure!(!text.is_empty(), "the message is empty");
        ensure!(
            text.chars().count() <= MAX_TEXT,
            "the message is too long (at most {MAX_TEXT} characters)"
        );
        let session = self
            .external_local()
            .await
            .into_iter()
            .find(|s| s.id == conversation)
            .ok_or_else(|| anyhow!("no recent agent session '{conversation}' on {name}"))?;
        ensure!(
            session.agent == CLAUDE,
            "{} can't be written to while it works in {}",
            session.agent_name,
            session.source_name
        );
        if !session.can_steer {
            bail!("it is not working any more: continue the conversation instead");
        }
        self.steer.push(
            &conversation,
            SteerMessage {
                id: hex::encode(rand::random::<[u8; 8]>()),
                text,
                at: now_secs(),
                state: SteerState::Waiting,
                read_at: None,
            },
        )?;
        self.steer_mark();
        info!(
            "{} sent a message to a working session outside Agonso",
            self.machine_name(peer)
        );
        Ok(())
    }

    /// Write to a working session on `machine` (the phone app).
    pub async fn steer(&self, machine: &str, id: &str, text: String) -> Result<()> {
        let target = self.resolve_machine(machine)?;
        ensure!(
            target != self.id(),
            "write to a session of this machine in the app it runs in"
        );
        self.check_reachable(&target)?;
        let request = Request::Steer {
            id: id.into(),
            text,
        };
        tokio::time::timeout(Duration::from_secs(20), self.node.request(target, &request))
            .await
            .map_err(|_| anyhow!("{} did not answer in time", self.machine_name(&target)))??
            .into_result()
            .map(|_| ())
    }
}

/// Used by the hook's command: the file to look for, given its environment.
pub fn waiting_file(env: &[(String, String)]) -> Option<std::path::PathBuf> {
    env.iter()
        .find(|(k, _)| k == "AGONSO_HOME")
        .map(|(_, home)| Paths::at(home))
        .or_else(|| Paths::resolve().ok())
        .map(|p| p.steer_waiting())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(text: &str) -> SteerMessage {
        SteerMessage {
            id: text.into(),
            text: text.into(),
            at: 1,
            state: SteerState::Waiting,
            read_at: None,
        }
    }

    #[test]
    fn a_message_is_read_once_by_its_own_session() {
        let steer = SteerRuntime::default();
        steer.push("a", message("use tabs")).unwrap();
        assert!(steer.any_waiting());
        assert!(steer.take("b").is_empty());
        assert_eq!(steer.take("a"), ["use tabs"]);
        assert!(steer.take("a").is_empty() && !steer.any_waiting());
    }

    #[test]
    fn the_hook_speaks_claude_codes_format() {
        let texts = ["one".to_string(), "two".to_string()];
        let after_tool = hook_output("PostToolUse", &texts).unwrap();
        let text = after_tool["hookSpecificOutput"]["additionalContext"]
            .as_str()
            .unwrap();
        assert!(text.ends_with("one\n\ntwo"));
        assert_eq!(hook_output("Stop", &texts).unwrap()["decision"], "block");
        assert!(hook_output("Stop", &[]).is_none());
    }
}
