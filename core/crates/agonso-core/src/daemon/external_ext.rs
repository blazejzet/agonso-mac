//! Agent sessions started outside Agonso (see [`crate::agents::external`]):
//! listing them across the circle, reading their conversations and
//! continuing them in Agonso sessions.
//!
//! A machine shows its sessions to the circle's controller
//! (`share_external_with_controller`, on by default) and, if allowed, to every
//! member (`share_external_with_circle`, off by default), and to the user's
//! phones (`phones_answer_external`, see `questions_ext`). Continuing a session
//! from another machine also needs `allow_remote_agents`.

use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail, ensure};
use tracing::{debug, info};

use super::Daemon;
use crate::{
    MachineId,
    agents::{
        SessionInfo, SessionStatus, StartAgent,
        external::{ExternalSession, ExternalState, ExternalTranscript},
    },
    control::types::{ExternalResumeRequest, ExternalView, MachineExternal, StartedAgent},
    net::{Request, Response},
};

/// How long a peer may take to list its sessions.
const PEER_TIMEOUT: Duration = Duration::from_secs(5);
/// Messages returned when the caller doesn't say.
pub const DEFAULT_MESSAGES: usize = 200;

impl Daemon {
    /// Whether `peer` may see this machine's external sessions.
    pub(super) fn external_shared_with(&self, peer: &MachineId) -> Result<()> {
        let config = self.config();
        let name = &config.machine_name;
        ensure!(
            config.external_sessions,
            "{name} does not look for agent sessions outside Agonso"
        );
        let is_controller = self
            .circle_state()
            .is_some_and(|state| state.controller == *peer);
        ensure!(
            self.is_member(peer)
                && ((is_controller && config.share_external_with_controller)
                    || config.share_external_with_circle
                    || self.answers_external(peer)),
            "{name} does not show its other agent sessions to you"
        );
        Ok(())
    }

    /// This machine's external sessions.
    pub(super) async fn external_local(&self) -> Vec<ExternalSession> {
        if !self.config().external_sessions {
            return Vec::new();
        }
        let scanner = self.external.clone();
        let mut sessions = tokio::task::spawn_blocking(move || scanner.scan())
            .await
            .unwrap_or_default();
        self.attach_questions(&mut sessions);
        self.attach_steer(&mut sessions);
        sessions
    }

    /// The sessions as `peer` may see them: what they ask goes only to the
    /// phones that may answer.
    pub(super) async fn external_for(&self, peer: &MachineId) -> Vec<ExternalSession> {
        let mut sessions = self.external_local().await;
        if !self.answers_external(peer) {
            sessions
                .iter_mut()
                .for_each(ExternalSession::hide_from_others);
        }
        sessions
    }

    pub(super) async fn external_transcript_local(
        &self,
        agent: Option<String>,
        id: String,
        limit: usize,
    ) -> Result<ExternalTranscript> {
        ensure!(
            self.config().external_sessions,
            "looking for agent sessions outside Agonso is turned off"
        );
        let scanner = self.external.clone();
        let wanted = id.clone();
        let mut transcript = tokio::task::spawn_blocking(move || {
            scanner.transcript(agent.as_deref(), &wanted, limit)
        })
        .await?
        .ok_or_else(|| anyhow!("no recent agent session '{id}' on this machine"))?;
        let session = std::slice::from_mut(&mut transcript.session);
        self.attach_questions(session);
        self.attach_steer(session);
        Ok(transcript)
    }

    /// Remember the conversations of Agonso's own sessions, so they never
    /// show up as external ones.
    pub(super) async fn external_track_own(&self) {
        if !self.config().external_sessions {
            return;
        }
        let codex: Vec<(std::path::PathBuf, u64)> = self
            .sessions
            .list()
            .into_iter()
            .filter(|s| s.adapter == crate::agents::external::CODEX)
            .filter(|s| s.status == SessionStatus::Running)
            .map(|s| (s.cwd.into(), s.started_at))
            .collect();
        let scanner = self.external.clone();
        let _ = tokio::task::spawn_blocking(move || scanner.track_own(&codex)).await;
    }

    /// External sessions of this machine and of every member showing theirs
    /// to us.
    pub async fn external_view(&self) -> ExternalView {
        let enabled = self.config().external_sessions;
        let mut machines = Vec::new();
        if enabled {
            machines.push(MachineExternal {
                machine: self.machine_view(&self.id()).await,
                sessions: self.external_local().await,
            });
        }
        let peers: Vec<MachineId> = self
            .peers
            .read()
            .unwrap()
            .iter()
            .filter(|(id, view)| {
                view.online
                    && self.is_member(id)
                    && view
                        .status
                        .as_ref()
                        .is_some_and(|s| s.device_kind != "mobile")
            })
            .map(|(id, _)| *id)
            .collect();
        let asks = peers.into_iter().map(|peer| async move {
            let reply = tokio::time::timeout(
                PEER_TIMEOUT,
                self.node.request(peer, &Request::ExternalList),
            )
            .await;
            match reply {
                Ok(Ok(Response::External {
                    shared: true,
                    mut sessions,
                })) => {
                    crate::net::sanitize::sanitize_external(&mut sessions);
                    Some((peer, sessions))
                }
                Ok(Ok(_)) => None,
                Ok(Err(err)) => {
                    debug!("external sessions of {}: {err:#}", peer.fmt_short());
                    None
                }
                Err(_) => None,
            }
        });
        for (peer, sessions) in futures_util::future::join_all(asks)
            .await
            .into_iter()
            .flatten()
        {
            machines.push(MachineExternal {
                machine: self.machine_view(&peer).await,
                sessions,
            });
        }
        ExternalView { enabled, machines }
    }

    /// A session's recent messages, on this machine or another one.
    pub async fn external_transcript(
        &self,
        machine: &str,
        agent: Option<String>,
        id: &str,
        limit: Option<usize>,
    ) -> Result<ExternalTranscript> {
        let machine = self.resolve_machine(machine)?;
        let limit = limit.unwrap_or(DEFAULT_MESSAGES).clamp(1, 2000);
        if machine == self.id() {
            return self
                .external_transcript_local(agent, id.to_string(), limit)
                .await;
        }
        match self
            .node
            .request(
                machine,
                &Request::ExternalTranscript {
                    agent,
                    id: id.into(),
                    limit: limit as u32,
                },
            )
            .await?
            .into_result()?
        {
            Response::Transcript(mut t) => {
                if let Some(q) = &mut t.session.question {
                    crate::net::sanitize::sanitize_question(q);
                }
                crate::net::sanitize::sanitize_steer(&mut t.session.messages);
                Ok(*t)
            }
            other => bail!("unexpected response {other:?}"),
        }
    }

    /// Continue an external session in an Agonso session on its machine.
    pub async fn external_resume(&self, request: ExternalResumeRequest) -> Result<StartedAgent> {
        let machine = self.resolve_machine(request.machine.as_deref().unwrap_or(""))?;
        let cols = request.cols.unwrap_or(120);
        let rows = request.rows.unwrap_or(36);
        let session = if machine == self.id() {
            self.external_resume_local(
                request.agent,
                request.id,
                request.fork,
                cols,
                rows,
                request.prompt,
                self.id(),
            )
            .await?
        } else {
            match self
                .node
                .request(
                    machine,
                    &Request::ExternalResume {
                        agent: request.agent,
                        id: request.id,
                        fork: request.fork,
                        cols,
                        rows,
                        prompt: request.prompt,
                    },
                )
                .await?
                .into_result()?
            {
                Response::AgentStarted(info) => crate::net::sanitize::checked_session(info)?,
                other => bail!("unexpected response {other:?}"),
            }
        };
        Ok(StartedAgent {
            machine: self.machine_view(&machine).await,
            session,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn external_resume_local(
        &self,
        agent: Option<String>,
        id: String,
        fork: Option<bool>,
        cols: u16,
        rows: u16,
        prompt: Option<String>,
        started_by: MachineId,
    ) -> Result<SessionInfo> {
        ensure!(
            self.config().external_sessions,
            "looking for agent sessions outside Agonso is turned off"
        );
        let scanner = self.external.clone();
        let wanted = id.clone();
        let (session, _) =
            tokio::task::spawn_blocking(move || scanner.find(agent.as_deref(), &wanted))
                .await?
                .ok_or_else(|| anyhow!("no recent agent session '{id}' on this machine"))?;
        ensure!(
            // One that waits for an answer is not in the middle of anything.
            session.state != ExternalState::Working || session.waiting,
            "{} is still working on this in {}; continue it when the turn has finished, or stop it there first",
            session.agent_name,
            session.source_name
        );
        ensure!(
            std::path::Path::new(&session.cwd).is_dir(),
            "the session's folder {} no longer exists",
            session.cwd
        );
        let adapter = self
            .sessions
            .adapter(&session.agent)
            .with_context(|| format!("{} is not available in Agonso", session.agent_name))?;
        let store = adapter
            .conversations()
            .with_context(|| format!("{} cannot resume conversations", session.agent_name))?;
        // While the original app still has the conversation open, two writers
        // would tangle it: continue as a copy instead.
        let fork = fork.unwrap_or(session.open);
        let args = if fork {
            store
                .fork_args(&session.id)
                .with_context(|| format!("{} cannot fork conversations", session.agent_name))?
        } else {
            store.resume_args(&session.id)
        };
        let info = self.sessions.start(
            &StartAgent {
                adapter: session.agent.clone(),
                runtime: None,
                cwd: Some(session.cwd.clone()),
                args,
                prompt,
                cols,
                rows,
            },
            started_by,
        )?;
        if !fork {
            self.external.remember_own(vec![session.id.clone()]);
        }
        info!(
            "continuing {} session {} from {} in Agonso ({})",
            session.agent_name,
            session.id,
            session.source_name,
            if fork { "as a copy" } else { "resumed" }
        );
        Ok(info)
    }
}
