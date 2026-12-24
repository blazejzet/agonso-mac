//! What every agent session in the circle is doing (see
//! [`crate::agents::activity`]).
//!
//! Each machine sums up its own sessions, Agonso's and the ones outside
//! Agonso, and sends that summary with every status reply to every member
//! (`share_activity_with_circle`, on by default: it carries no text). So
//! every machine always knows what all agents of the circle are doing, and
//! `GET /v1/activity` hands the whole picture to an app (the TV) at once.
//! A machine running an older version reports no summary; its Agonso
//! sessions are then summed up here from its status.

use std::time::{Duration, Instant};

use super::Daemon;
use crate::{
    MachineId,
    agents::{
        SessionInfo, SessionStatus,
        activity::{
            ActivityState, Doing, MachineActivity, PeerLink, SessionActivity, project_name,
        },
        external::{ExternalSession, ExternalState, OwnClaude},
    },
    control::types::{ActivityView, MachineActivityView},
    util::now_secs,
};

/// A summary younger than this is reused (status replies come often).
const FRESH_FOR: Duration = Duration::from_secs(2);
/// An Agonso session quiet this long while running counts as between turns.
const QUIET_SECS: u64 = 20;
/// Closed outside sessions are reported this long after their last write.
const CLOSED_FOR_SECS: u64 = 3600;
/// Agonso sessions that exited are reported this long.
const EXITED_FOR_SECS: u64 = 15 * 60;

pub(super) type ActivityCache = tokio::sync::Mutex<Option<(Instant, MachineActivity)>>;

impl Daemon {
    /// This machine's summary (reused for [`FRESH_FOR`]).
    pub(super) async fn activity_local(&self) -> MachineActivity {
        let mut cache = self.activity.lock().await;
        if let Some((at, activity)) = cache.as_ref()
            && at.elapsed() < FRESH_FOR
        {
            return activity.clone();
        }
        let activity = self.collect_activity().await;
        *cache = Some((Instant::now(), activity.clone()));
        activity
    }

    /// The summary for a status reply to `peer`, if it may see it.
    pub(super) async fn activity_for(&self, peer: &MachineId) -> Option<MachineActivity> {
        let config = self.config();
        if !config.share_activity_with_circle || !config.agents_enabled || !self.is_member(peer) {
            return None;
        }
        Some(self.activity_local().await)
    }

    async fn collect_activity(&self) -> MachineActivity {
        let config = self.config();
        let me = self.id();
        let own = self.sessions.list();
        let (external, own_claude) = if config.external_sessions {
            let scanner = self.external.clone();
            tokio::task::spawn_blocking(move || (scanner.scan(), scanner.own_claude()))
                .await
                .unwrap_or_default()
        } else {
            let scanner = self.external.clone();
            let own_claude = tokio::task::spawn_blocking(move || scanner.own_claude())
                .await
                .unwrap_or_default();
            (Vec::new(), own_claude)
        };
        let mut external = external;
        self.attach_questions(&mut external);
        let now = now_secs();
        let mut sessions: Vec<SessionActivity> = own
            .iter()
            .filter_map(|s| own_activity(s, &own_claude, &me, now))
            .collect();
        sessions.extend(
            external
                .iter()
                .filter(|s| {
                    s.state != ExternalState::Closed
                        || now.saturating_sub(s.updated_at) < CLOSED_FOR_SECS
                })
                .map(external_activity),
        );
        sessions.truncate(crate::agents::activity::MAX_SESSIONS);
        MachineActivity {
            at: now,
            sessions,
            links: self.links().await,
        }
    }

    /// How this machine reaches the others, and whose things it uses.
    async fn links(&self) -> Vec<PeerLink> {
        let me = self.id();
        #[cfg_attr(not(target_os = "macos"), allow(unused_mut))]
        let mut used: Vec<MachineId> = self
            .forwards
            .list()
            .await
            .into_iter()
            .map(|f| f.machine)
            .collect();
        #[cfg(target_os = "macos")]
        used.extend(self.mounts.saved().into_iter().map(|m| m.machine));
        let online: Vec<(MachineId, Option<u64>)> = self
            .peers
            .read()
            .unwrap()
            .iter()
            .filter(|(id, view)| **id != me && view.online)
            .map(|(id, view)| (*id, view.rtt_ms))
            .collect();
        let mut links = Vec::new();
        for (peer, latency_ms) in online {
            if !self.is_member(&peer) {
                continue;
            }
            let Some(connection) = self.connection_kind(peer).await else {
                continue;
            };
            links.push(PeerLink {
                peer,
                connection,
                latency_ms,
                uses: used.contains(&peer),
            });
        }
        links
    }

    /// Every machine's summary: this one's, and what the others sent with
    /// their last status.
    pub async fn activity_view(&self) -> ActivityView {
        let me = self.id();
        let mut machines = vec![MachineActivityView {
            machine: self.machine_view(&me).await,
            activity: Some(self.activity_local().await),
            device_kind: device_kind_here().into(),
            reported: true,
            board: Some(self.board.summary()),
        }];
        for id in self.member_ids().into_iter().filter(|id| *id != me) {
            let (status, online) = {
                let peers = self.peers.read().unwrap();
                let view = peers.get(&id);
                (
                    view.and_then(|v| v.status.clone()),
                    view.is_some_and(|v| v.online),
                )
            };
            let device_kind = status
                .as_ref()
                .map(|s| s.device_kind.clone())
                .unwrap_or_else(|| "desktop".into());
            let board = status.as_ref().and_then(|s| s.board.clone());
            let (activity, reported) = match status {
                Some(status) if online => match status.activity {
                    Some(activity) => (Some(activity), true),
                    // An older version: its Agonso sessions are all we know.
                    None => (Some(from_status_sessions(&status.sessions, &id)), false),
                },
                _ => (None, false),
            };
            machines.push(MachineActivityView {
                machine: self.machine_view(&id).await,
                activity,
                device_kind,
                reported,
                board,
            });
        }
        ActivityView {
            at: now_secs(),
            machines,
        }
    }
}

fn device_kind_here() -> &'static str {
    if cfg!(any(target_os = "ios", target_os = "tvos")) {
        "mobile"
    } else {
        "desktop"
    }
}

/// An Agonso session, with what its conversation file says when it is a
/// Claude Code session.
fn own_activity(
    session: &SessionInfo,
    own_claude: &[OwnClaude],
    me: &MachineId,
    now: u64,
) -> Option<SessionActivity> {
    let exited = matches!(session.status, SessionStatus::Exited { .. });
    let last = session.last_output_at.unwrap_or(session.started_at);
    if exited && now.saturating_sub(last) > EXITED_FOR_SECS {
        return None;
    }
    let claude = (session.adapter == crate::agents::external::CLAUDE)
        .then(|| {
            own_claude
                .iter()
                .filter(|c| c.cwd == session.cwd)
                .min_by_key(|c| c.started_at.unwrap_or(0).abs_diff(session.started_at))
        })
        .flatten();
    let quiet = now.saturating_sub(last) > QUIET_SECS;
    let waiting = session.attention.is_some() || claude.is_some_and(|c| c.waiting);
    let failed = matches!(session.status, SessionStatus::Exited { code: Some(c) } if c != 0)
        || claude.is_some_and(|c| c.facts.failed && quiet);
    let state = if waiting {
        ActivityState::Waiting
    } else if failed {
        ActivityState::Failed
    } else if exited {
        ActivityState::Closed
    } else if quiet && claude.is_none_or(|c| c.facts.doing == Doing::Idle) {
        ActivityState::Ready
    } else {
        ActivityState::Working
    };
    let (doing, helpers, steps, edits, since) = match claude {
        Some(c) => (
            if state == ActivityState::Working || waiting {
                c.facts.doing
            } else {
                Doing::Idle
            },
            c.facts.helpers,
            c.facts.steps,
            c.facts.edits,
            c.facts.since,
        ),
        None if state == ActivityState::Working => (Doing::Thinking, 0, 0, 0, None),
        None if waiting => (Doing::Asking, 0, 0, 0, None),
        None => (Doing::Idle, 0, 0, 0, None),
    };
    Some(SessionActivity {
        id: format!("agonso:{}", session.id),
        agent: session.adapter.clone(),
        origin: "agonso".into(),
        project: project_name(&session.cwd),
        state,
        doing,
        helpers,
        steps,
        edits,
        started_at: Some(session.started_at),
        updated_at: last,
        since,
        started_by: (session.started_by != *me).then_some(session.started_by),
    })
}

fn external_activity(session: &ExternalSession) -> SessionActivity {
    let state = if session.waiting {
        ActivityState::Waiting
    } else {
        match session.state {
            ExternalState::Working => ActivityState::Working,
            ExternalState::Closed => ActivityState::Closed,
            ExternalState::Ready if session.failed => ActivityState::Failed,
            ExternalState::Ready => ActivityState::Ready,
        }
    };
    SessionActivity {
        id: format!("{}:{}", session.agent, session.id),
        agent: session.agent.clone(),
        origin: session.source.clone(),
        project: project_name(&session.cwd),
        state,
        doing: session.doing.unwrap_or(match state {
            ActivityState::Working => Doing::Thinking,
            _ => Doing::Idle,
        }),
        helpers: session.helpers,
        steps: session.steps,
        edits: session.edits,
        started_at: session.started_at,
        updated_at: session.updated_at,
        since: session.since,
        started_by: None,
    }
}

/// A peer that sends no summary (an older version): its Agonso sessions
/// from its status, without the kind of work.
fn from_status_sessions(sessions: &[SessionInfo], peer: &MachineId) -> MachineActivity {
    let now = now_secs();
    MachineActivity {
        at: now,
        sessions: sessions
            .iter()
            .filter_map(|s| own_activity(s, &[], peer, now))
            .collect(),
        links: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn session(adapter: &str, last_output_at: u64, status: SessionStatus) -> SessionInfo {
        SessionInfo {
            id: "s1".into(),
            adapter: adapter.into(),
            adapter_name: adapter.into(),
            runtime: "native".into(),
            cwd: "/Users/a/projects/shop".into(),
            title: "secret title".into(),
            started_at: 1_000,
            started_by: iroh::SecretKey::generate().public(),
            status,
            viewers: 0,
            attention: None,
            last_output_at: Some(last_output_at),
            ports: vec![],
        }
    }

    #[test]
    fn agonso_sessions_are_summed_up_without_text() {
        let me = iroh::SecretKey::generate().public();
        let now = 10_000;
        let s = own_activity(
            &session("codex", now - 2, SessionStatus::Running),
            &[],
            &me,
            now,
        )
        .unwrap();
        assert_eq!(s.state, ActivityState::Working);
        assert_eq!(s.doing, Doing::Thinking);
        assert_eq!(s.project, "shop");
        assert!(s.started_by.is_some(), "started from another machine");
        let json = serde_json::to_string(&s).unwrap();
        assert!(!json.contains("secret") && !json.contains("/Users"));

        let quiet = own_activity(
            &session("codex", now - 60, SessionStatus::Running),
            &[],
            &me,
            now,
        )
        .unwrap();
        assert_eq!(quiet.state, ActivityState::Ready);

        let mut asking = session("codex", now - 60, SessionStatus::Running);
        asking.attention = Some(crate::agents::attention::Attention {
            prompt: "Allow?".into(),
            choices: vec![],
        });
        let asking = own_activity(&asking, &[], &me, now).unwrap();
        assert_eq!(asking.state, ActivityState::Waiting);

        let failed = own_activity(
            &session("codex", now - 60, SessionStatus::Exited { code: Some(1) }),
            &[],
            &me,
            now,
        )
        .unwrap();
        assert_eq!(failed.state, ActivityState::Failed);
        assert!(
            own_activity(
                &session("codex", now - 3600, SessionStatus::Exited { code: Some(0) }),
                &[],
                &me,
                now
            )
            .is_none()
        );
    }
}
