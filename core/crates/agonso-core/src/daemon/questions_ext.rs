//! Questions of Claude Code sessions outside Agonso, answered from a phone
//! (see [`crate::agents::questions`]).
//!
//! `agonso ask --hook` posts what Claude Code asks (`POST /v1/questions`) and
//! the request stays open until a phone answers, the user answers on the Mac
//! (the conversation shows the result) or the session ends. Only the phones
//! confirmed on the controller's screen see and answer them, while
//! `phones_answer_external` is on. Never this machine's own control API or
//! another Mac: agents there can read the API's token, and an agent must not
//! allow itself (or a colleague) what the user was asked about.

use std::{collections::HashMap, path::PathBuf, sync::Arc, time::Duration};

use anyhow::{Context, Result, anyhow, ensure};
use serde_json::Value;
use tokio::sync::oneshot;
use tracing::info;

use super::Daemon;
use crate::{
    MachineId,
    agents::{
        external::ExternalSession,
        questions::{Answer, MAX_TEXT, Question, call_open},
    },
    net::Request,
    util::now_secs,
};

/// How often an open question is checked against the conversation.
const CHECK_EVERY: Duration = Duration::from_secs(2);
/// A question unanswered this long makes its session "waiting" (pushes go
/// out): someone at the Mac usually answers sooner.
const WAITING_AFTER_SECS: u64 = 10;
/// Longest wait; Claude Code gives the hook a little longer.
const MAX_WAIT: Duration = Duration::from_secs(6 * 3600);
/// Longest wait for a question whose call the conversation doesn't show.
const BLIND_WAIT_SECS: u64 = 600;
/// Questions open at once on one machine.
const MAX_OPEN: usize = 64;

struct Pending {
    question: Question,
    conversation: String,
    answer: Option<oneshot::Sender<Answer>>,
}

#[derive(Default)]
pub struct QuestionsRuntime {
    open: std::sync::Mutex<HashMap<String, Pending>>,
}

/// Takes the question off the list however the wait ends (the hook's
/// connection may just close).
struct Listed {
    daemon: Arc<Daemon>,
    id: String,
}

impl Drop for Listed {
    fn drop(&mut self) {
        self.daemon.questions.open.lock().unwrap().remove(&self.id);
    }
}

impl Daemon {
    /// Whether `peer` may read sessions outside Agonso and answer their
    /// questions as one of the user's phones. What a machine says it is
    /// counts for nothing: the person at the controller confirmed it.
    pub(super) fn answers_external(&self, peer: &MachineId) -> bool {
        let config = self.config();
        config.external_sessions && config.phones_answer_external && self.is_confirmed_phone(peer)
    }

    /// Wait for the answer to what a hook reports. `None`: Agonso has nothing
    /// to say, Claude Code's own dialog decides.
    pub async fn question_ask(self: &Arc<Self>, input: Value) -> Result<Option<Value>> {
        if !self
            .member_ids()
            .iter()
            .any(|id| *id != self.id() && self.answers_external(id))
        {
            return Ok(None);
        }
        let conversation = input["session_id"]
            .as_str()
            .context("no session_id")?
            .to_string();
        let scanner = self.external.clone();
        let wanted = conversation.clone();
        let attended = tokio::task::spawn_blocking(move || scanner.attended(&wanted)).await?;
        if !attended {
            return Ok(None);
        }
        let id = hex::encode(rand::random::<[u8; 12]>());
        let Some(question) = Question::from_hook(id.clone(), &input, now_secs()) else {
            return Ok(None);
        };
        let (send, mut answered) = oneshot::channel();
        {
            let mut open = self.questions.open.lock().unwrap();
            if open.len() >= MAX_OPEN {
                return Ok(None);
            }
            open.insert(
                id.clone(),
                Pending {
                    question: question.clone(),
                    conversation: conversation.clone(),
                    answer: Some(send),
                },
            );
        }
        let _listed = Listed {
            daemon: self.clone(),
            id,
        };
        let path = input["transcript_path"].as_str().map(PathBuf::from);
        let deadline = tokio::time::Instant::now() + MAX_WAIT;
        // A dialog dismissed on the Mac leaves its result in the conversation.
        let mut seen_open = false;
        // Checks in a row that didn't find the session's process; one can
        // miss it on a busy Mac.
        let mut missed = 0;
        loop {
            tokio::select! {
                answer = &mut answered => {
                    let Ok(answer) = answer else { return Ok(None) };
                    return question.decision(&answer, &input).map(Some);
                }
                _ = tokio::time::sleep(CHECK_EVERY) => {}
            }
            if tokio::time::Instant::now() > deadline {
                return Ok(None);
            }
            let scanner = self.external.clone();
            let (path, tool, args) = (
                path.clone(),
                question.tool.clone(),
                input["tool_input"].clone(),
            );
            let wanted = conversation.clone();
            let (alive, open) = tokio::task::spawn_blocking(move || {
                (
                    scanner.attended(&wanted),
                    path.and_then(|p| call_open(&p, &tool, &args)),
                )
            })
            .await?;
            seen_open |= open == Some(true);
            // An older identical call may be all the file has until the new
            // one is written: only a call seen open counts as answered, or
            // one long written.
            let settled = open == Some(false)
                && (seen_open || now_secs().saturating_sub(question.asked_at) > 10);
            // Nothing to tell by whether it still waits (a helper agent's
            // call): don't keep it for hours.
            let blind =
                open.is_none() && now_secs().saturating_sub(question.asked_at) > BLIND_WAIT_SECS;
            missed = if alive { 0 } else { missed + 1 };
            if missed >= 3 || settled || blind {
                return Ok(None);
            }
        }
    }

    /// Give an answer to a question of this machine.
    fn question_answer_local(&self, id: &str, answer: Answer) -> Result<()> {
        ensure!(
            answer
                .answers
                .iter()
                .chain(&answer.message)
                .all(|t| t.chars().count() <= MAX_TEXT),
            "the answer is too long"
        );
        let mut open = self.questions.open.lock().unwrap();
        let gone = || anyhow!("this question no longer waits: it was answered already");
        let pending = open.get_mut(id).ok_or_else(gone)?;
        // Checked here, so that the phone hears what is wrong.
        if answer.allow {
            pending
                .question
                .decision(&answer, &serde_json::json!({ "tool_input": {} }))?;
        }
        pending
            .answer
            .take()
            .ok_or_else(gone)?
            .send(answer)
            .map_err(|_| gone())
    }

    /// `peer` answers a question here.
    pub(super) fn serve_question_answer(
        &self,
        peer: &MachineId,
        id: &str,
        answer: Answer,
    ) -> Result<()> {
        ensure!(
            self.answers_external(peer),
            "{} does not take answers from this device",
            self.config().machine_name
        );
        let allow = answer.allow;
        self.question_answer_local(id, answer)?;
        info!(
            "{} answered a question of a session outside Agonso ({})",
            self.machine_name(peer),
            if allow { "yes" } else { "no" }
        );
        Ok(())
    }

    /// Answer a question on `machine` (the phone app).
    pub async fn question_answer(&self, machine: &str, id: &str, answer: Answer) -> Result<()> {
        let target = self.resolve_machine(machine)?;
        ensure!(
            target != self.id(),
            "answer on this machine in the app that asks"
        );
        self.check_reachable(&target)?;
        let request = Request::QuestionAnswer {
            id: id.into(),
            answer,
        };
        tokio::time::timeout(Duration::from_secs(20), self.node.request(target, &request))
            .await
            .map_err(|_| anyhow!("{} did not answer in time", self.machine_name(&target)))??
            .into_result()
            .map(|_| ())
    }

    /// Put open questions on their sessions.
    pub(super) fn attach_questions(&self, sessions: &mut [ExternalSession]) {
        let open = self.questions.open.lock().unwrap();
        for session in sessions {
            session.question = open
                .values()
                .filter(|p| p.conversation == session.id && p.answer.is_some())
                .map(|p| p.question.clone())
                .min_by_key(|q| q.asked_at);
            if let Some(q) = &session.question
                && now_secs().saturating_sub(q.asked_at) >= WAITING_AFTER_SECS
            {
                session.waiting = true;
            }
        }
    }
}
