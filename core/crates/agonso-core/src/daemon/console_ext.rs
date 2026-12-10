//! The agent console: every agent session on every machine of the circle in
//! one list, whether Agonso started it or not (`GET /v1/console`).
//!
//! Agonso's own sessions come from the machines' status (gossip); sessions
//! started elsewhere (VS Code, Xcode, a terminal, the Codex app) from
//! machines that show them (`share_external_with_controller` /
//! `share_external_with_circle`). `agonso console open` on the controller
//! turns both on for every machine.

use std::collections::BTreeMap;

use super::Daemon;
use crate::{
    agents::{
        SessionInfo, SessionStatus,
        external::{ExternalSession, ExternalState},
    },
    control::types::{ConsoleMachine, ConsoleSession, ConsoleView, MachineView},
    util::now_secs,
};

/// Output newer than this counts as "working".
const WORKING_SECS: u64 = 30;

impl Daemon {
    pub async fn console_view(&self) -> ConsoleView {
        let (agents, external) = tokio::join!(self.agents_view(), self.external_view());
        let mut machines: BTreeMap<String, ConsoleMachine> = BTreeMap::new();
        let mut sessions = Vec::new();
        for m in agents.machines {
            if m.adapters.is_empty() && m.sessions.is_empty() {
                continue; // phones and machines without agents
            }
            let controllable = m.machine.is_self || m.accepts_remote_agents;
            for s in &m.sessions {
                sessions.push(own_session(&m.machine, s, controllable));
            }
            machines.insert(
                m.machine.id.to_string(),
                ConsoleMachine {
                    machine: m.machine,
                    accepts_remote_agents: m.accepts_remote_agents,
                    shows_outside: false,
                    agents: m
                        .adapters
                        .iter()
                        .filter(|a| a.installed)
                        .map(|a| a.id.clone())
                        .collect(),
                },
            );
        }
        for m in external.machines {
            for s in &m.sessions {
                sessions.push(outside_session(&m.machine, s));
            }
            machines
                .entry(m.machine.id.to_string())
                .or_insert_with(|| ConsoleMachine {
                    machine: m.machine.clone(),
                    accepts_remote_agents: false,
                    shows_outside: true,
                    agents: Vec::new(),
                })
                .shows_outside = true;
        }
        sessions.sort_by(|a, b| {
            rank(&a.state)
                .cmp(&rank(&b.state))
                .then(b.updated_at.cmp(&a.updated_at))
        });
        let mut machines: Vec<ConsoleMachine> = machines.into_values().collect();
        machines.sort_by(|a, b| {
            b.machine
                .is_self
                .cmp(&a.machine.is_self)
                .then(a.machine.slug.cmp(&b.machine.slug))
        });
        ConsoleView { machines, sessions }
    }
}

fn rank(state: &str) -> u8 {
    match state {
        "waiting" => 0,
        "working" => 1,
        "idle" => 2,
        _ => 3,
    }
}

fn own_session(machine: &MachineView, s: &SessionInfo, controllable: bool) -> ConsoleSession {
    let state = match (&s.status, &s.attention, s.last_output_at) {
        (SessionStatus::Exited { .. }, _, _) => "exited",
        (_, Some(_), _) => "waiting",
        (_, None, Some(at)) if now_secs().saturating_sub(at) <= WORKING_SECS => "working",
        _ => "idle",
    };
    ConsoleSession {
        target: format!("{}/{}", machine.slug, s.id),
        machine: machine.clone(),
        id: s.id.clone(),
        origin: "agonso".into(),
        agent: s.adapter.clone(),
        agent_name: s.adapter_name.clone(),
        source: if s.runtime == "native" {
            "Agonso".into()
        } else {
            format!("Agonso ({})", s.runtime)
        },
        cwd: s.cwd.clone(),
        title: s.title.clone(),
        state: state.into(),
        question: s.attention.as_ref().map(|a| a.prompt.clone()),
        updated_at: s.last_output_at.or(Some(s.started_at)),
        controllable,
    }
}

fn outside_session(machine: &MachineView, s: &ExternalSession) -> ConsoleSession {
    let state = match s.state {
        ExternalState::Working => "working",
        ExternalState::Ready => "idle",
        ExternalState::Closed => "closed",
    };
    ConsoleSession {
        target: format!("{}/{}", machine.slug, s.id),
        machine: machine.clone(),
        id: s.id.clone(),
        origin: "outside".into(),
        agent: s.agent.clone(),
        agent_name: s.agent_name.clone(),
        source: s.source_name.clone(),
        cwd: s.cwd.clone(),
        title: s.title.clone(),
        state: state.into(),
        question: None,
        updated_at: Some(s.updated_at),
        controllable: false,
    }
}
