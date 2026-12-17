//! Boards and isolated machines (see [`crate::board`] and
//! [`crate::isolation`]): reading and writing notes on any machine's board,
//! waiting for new ones, and the controller's list of isolated machines.

use std::time::Duration;

use anyhow::{Result, anyhow, bail, ensure};
use tracing::{info, warn};

use super::Daemon;
use crate::{
    MachineId,
    board::{NewNote, Note, NoteState, sanitize_notes},
    control::types::{BoardPostRequest, BoardView, IsolationView},
    isolation::{Isolation, SignedIsolation, passes},
    net::{Request, Response},
    util::{now_secs, write_json},
};

/// How long another machine may take to answer about its board.
const PEER_TIMEOUT: Duration = Duration::from_secs(10);
/// Longest wait for a new note.
pub const MAX_WAIT_SECS: u64 = 120;

impl Daemon {
    // MARK: Isolation

    /// The newest isolation list, if it belongs to this circle.
    pub(super) fn isolation(&self) -> Option<SignedIsolation> {
        let state = self.circle_state()?;
        self.isolation
            .read()
            .unwrap()
            .clone()
            .filter(|i| i.verify(&state).is_ok())
    }

    /// Whether the controller isolated `id`.
    pub fn is_isolated(&self, id: &MachineId) -> bool {
        self.isolation().is_some_and(|i| i.isolates(id))
    }

    /// Whether this machine or `peer` is isolated: then only the board passes
    /// between them.
    pub(super) fn isolation_between(&self, peer: &MachineId) -> bool {
        *peer != self.id()
            && self
                .isolation()
                .is_some_and(|i| i.isolates(peer) || i.isolates(&self.id()))
    }

    /// Refuse anything but the board between an isolated machine and others.
    pub(super) fn check_isolation(&self, peer: &MachineId, request: &Request) -> Result<()> {
        if passes(request) || !self.isolation_between(peer) {
            return Ok(());
        }
        let isolated = if self.is_isolated(&self.id()) {
            self.config().machine_name
        } else {
            self.machine_name(peer)
        };
        bail!("{isolated} is isolated: only notes on its board pass (agonso board)")
    }

    /// Take `other` if it is the controller's and newer than ours.
    pub(super) fn adopt_isolation(&self, other: &SignedIsolation) {
        let Some(state) = self.circle_state() else {
            return;
        };
        {
            let mut current = self.isolation.write().unwrap();
            if !SignedIsolation::newer(current.as_ref(), other, &state) {
                return;
            }
            *current = Some(other.clone());
        }
        info!(
            "isolated machines: {}",
            self.isolated_names().join(", ").if_empty("none")
        );
        if let Err(err) = write_json(&self.paths.isolation(), other) {
            warn!("could not store the isolation list: {err:#}");
        }
    }

    fn isolated_names(&self) -> Vec<String> {
        self.isolation()
            .map(|i| i.isolation.machines.iter().map(|id| self.machine_name(id)).collect())
            .unwrap_or_default()
    }

    /// The isolated machines.
    pub async fn isolation_view(&self) -> IsolationView {
        let ids: Vec<MachineId> = self
            .isolation()
            .map(|i| i.isolation.machines.into_iter().collect())
            .unwrap_or_default();
        let mut machines = Vec::new();
        for id in ids.iter().filter(|id| self.is_member(id) || **id == self.id()) {
            machines.push(self.machine_view(id).await);
        }
        IsolationView { machines }
    }

    /// Isolate `machine` or let it back in (controller only, confirmed on
    /// this Mac's screen).
    pub async fn set_isolated(&self, machine: &str, isolated: bool) -> Result<IsolationView> {
        let state = self
            .circle_state()
            .ok_or_else(|| anyhow!("this machine is not in a circle"))?;
        ensure!(
            state.controller == self.id(),
            "only the circle's controller isolates machines"
        );
        let id = self.resolve_machine(machine)?;
        ensure!(id != self.id(), "the controller can't isolate itself");
        let current = self.isolation();
        if current.as_ref().is_some_and(|c| c.isolates(&id)) == isolated {
            return Ok(self.isolation_view().await);
        }
        let name = self.machine_name(&id);
        let (what, detail) = if isolated {
            (
                format!("Isolate {name}?"),
                "It stays in the circle, but other machines and their agents reach it only by leaving notes on its board, and it reaches them the same way. Its shared services, folders, SSH and workshop stop working between it and the others.",
            )
        } else {
            (
                format!("Let {name} back into the circle?"),
                "It gets back what members share with it: services, folders, SSH, the workshop and agent sessions where they are allowed.",
            )
        };
        self.confirm_on_screen(&what, detail).await?;

        let mut machines = current
            .as_ref()
            .map(|c| c.isolation.machines.clone())
            .unwrap_or_default();
        if isolated {
            machines.insert(id);
        } else {
            machines.remove(&id);
        }
        machines.retain(|m| state.is_member(m));
        let signed = SignedIsolation::sign(
            &self.key,
            Isolation {
                circle_id: state.circle_id.clone(),
                seq: current.map(|c| c.isolation.seq).unwrap_or(0) + 1,
                ts: now_secs(),
                machines,
            },
        )?;
        *self.isolation.write().unwrap() = Some(signed.clone());
        write_json(&self.paths.isolation(), &signed)?;
        info!(
            "{} {name}",
            if isolated { "isolated" } else { "let back in:" }
        );
        self.gossip_wake.notify_waiters();
        Ok(self.isolation_view().await)
    }

    // MARK: Board

    /// Answer another machine's note for this board.
    pub(super) fn serve_board_post(&self, peer: MachineId, note: NewNote) -> Response {
        match self.board.post(peer, note, now_secs()) {
            Ok(note) => {
                self.board_changed.notify_waiters();
                Response::Note {
                    note: Box::new(note),
                }
            }
            Err(err) => Response::error(err),
        }
    }

    /// Notes on `machine`'s board changed since `since`. On this machine's
    /// own board, wait up to `wait` seconds for one if there is none yet.
    pub async fn board_read(
        &self,
        machine: &str,
        since: u64,
        thread: Option<String>,
        wait: Option<u64>,
    ) -> Result<BoardView> {
        let id = self.resolve_machine(machine)?;
        let notes = if id == self.id() {
            let deadline = tokio::time::Instant::now()
                + Duration::from_secs(wait.unwrap_or(0).min(MAX_WAIT_SECS));
            loop {
                let changed = self.board_changed.notified();
                let notes = self.board.list(since, thread.as_deref());
                if !notes.is_empty() || tokio::time::Instant::now() >= deadline {
                    break notes;
                }
                if tokio::time::timeout_at(deadline, changed).await.is_err() {
                    break self.board.list(since, thread.as_deref());
                }
            }
        } else {
            self.check_reachable(&id)?;
            let request = Request::BoardRead { since, thread };
            match tokio::time::timeout(PEER_TIMEOUT, self.node.request(id, &request)).await {
                Ok(Ok(Response::Notes { mut notes })) => {
                    sanitize_notes(&mut notes);
                    notes
                }
                Ok(Ok(other)) => {
                    other.into_result()?;
                    bail!("{} sent no notes", self.machine_name(&id))
                }
                Ok(Err(err)) => {
                    bail!("{} did not answer: {err:#}", self.machine_name(&id))
                }
                Err(_) => bail!("{} did not answer in time", self.machine_name(&id)),
            }
        };
        let authors = notes
            .iter()
            .map(|n| (n.author, self.machine_name(&n.author)))
            .collect();
        Ok(BoardView {
            machine: self.machine_view(&id).await,
            at: now_secs(),
            notes,
            authors,
        })
    }

    /// Leave a note on `request.machine`'s board (this machine's by default).
    pub async fn board_post(&self, request: BoardPostRequest) -> Result<Note> {
        let id = self.resolve_machine(request.machine.as_deref().unwrap_or("self"))?;
        let note = NewNote {
            kind: request.kind,
            text: request.text,
            reply_to: request.reply_to,
            agent: request.agent,
        };
        if id == self.id() {
            let note = self.board.post(self.id(), note, now_secs())?;
            self.board_changed.notify_waiters();
            return Ok(note);
        }
        self.check_reachable(&id)?;
        let response =
            tokio::time::timeout(PEER_TIMEOUT, self.node.request(id, &Request::BoardPost { note }))
                .await
                .map_err(|_| anyhow!("{} did not answer in time", self.machine_name(&id)))??;
        match response.into_result()? {
            Response::Note { note } => {
                let mut notes = vec![*note];
                sanitize_notes(&mut notes);
                notes
                    .pop()
                    .ok_or_else(|| anyhow!("{} sent a broken note", self.machine_name(&id)))
            }
            _ => bail!("{} did not take the note", self.machine_name(&id)),
        }
    }

    /// Change where a note on this machine's board stands.
    pub fn board_mark(&self, id: &str, state: NoteState) -> Result<Note> {
        let note = self.board.mark(id, state, now_secs())?;
        self.board_changed.notify_waiters();
        Ok(note)
    }

    fn check_reachable(&self, id: &MachineId) -> Result<()> {
        ensure!(
            self.is_member(id),
            "{} is not in this circle",
            self.machine_name(id)
        );
        let online = self.peers.read().unwrap().get(id).is_some_and(|p| p.online);
        ensure!(online, "{} is offline", self.machine_name(id));
        Ok(())
    }
}

trait IfEmpty {
    fn if_empty(self, other: &str) -> String;
}

impl IfEmpty for String {
    fn if_empty(self, other: &str) -> String {
        if self.is_empty() { other.to_string() } else { self }
    }
}
