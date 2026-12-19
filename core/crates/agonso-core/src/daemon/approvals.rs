//! Workshop approvals across the circle (security principle 4).
//!
//! A file from another machine waits on *each* machine until a human approves
//! it there. Approving on another machine (e.g. from the phone) is accepted
//! only from the circle's controller or machines listed in that machine's
//! `remote_approvers`.

use anyhow::{Result, anyhow, bail, ensure};
use tokio::io::AsyncReadExt;

use super::Daemon;
use crate::{
    MachineId,
    control::types::{ApprovalItem, ApprovalsView, FileContent},
    net::{Request, Response, protocol::PendingApproval},
    workshop::MAX_FILE_BYTES,
};

/// Preview size for approval screens.
const PREVIEW_BYTES: usize = 64 * 1024;

impl Daemon {
    pub(super) fn pending_approvals(&self) -> Vec<PendingApproval> {
        self.workshop
            .list()
            .into_iter()
            .filter(|e| e.needs_approval)
            .map(|e| PendingApproval {
                path: e.path,
                author: e.author,
                version: e.version,
                size: e.size,
                hash: e.hash,
            })
            .collect()
    }

    pub(super) fn accepts_approvals_from(&self, peer: &MachineId) -> bool {
        if self.circle_state().is_some_and(|s| s.controller == *peer) {
            return true;
        }
        // By machine id only: names can be given to another machine later.
        let id = peer.to_string();
        self.is_member(peer)
            && self
                .config()
                .remote_approvers
                .iter()
                .any(|entry| entry.trim().eq_ignore_ascii_case(&id))
    }

    /// `remote_approvers` as machine ids. Names and slugs are accepted when
    /// the list is set and resolved once, against the circle as it is then.
    pub(super) fn approver_ids(&self, entries: &[String]) -> Result<Vec<String>> {
        let mut ids = Vec::new();
        for entry in entries.iter().map(|e| e.trim()).filter(|e| !e.is_empty()) {
            let id = self.resolve_machine(entry)?;
            ensure!(
                id != self.id(),
                "this machine approves its own files anyway"
            );
            let id = id.to_string();
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        Ok(ids)
    }

    /// Lists written by earlier versions (or by hand) hold names: store the
    /// ids of the machines they name now. Entries that name no member of the
    /// circle matched nothing and are dropped.
    pub(super) fn migrate_approvers(&self) {
        let current = self.config().remote_approvers;
        if current.is_empty() || self.circle_state().is_none() {
            return;
        }
        let mut next: Vec<String> = Vec::new();
        for entry in &current {
            match self.resolve_machine(entry) {
                Ok(id) if id != self.id() && !next.contains(&id.to_string()) => {
                    next.push(id.to_string())
                }
                Ok(_) => {}
                Err(_) => tracing::warn!("remote approver '{entry}' is not in the circle; removed"),
            }
        }
        if next == current {
            return;
        }
        match self.patch_config(crate::control::types::ConfigPatch {
            remote_approvers: Some(next),
            ..Default::default()
        }) {
            Ok(_) => tracing::info!("remote approvers are now stored by machine id"),
            Err(err) => tracing::warn!("could not store remote approvers by id: {err:#}"),
        }
    }

    pub(super) fn approve_for_peer(
        &self,
        peer: MachineId,
        path: &str,
        hash: Option<&str>,
    ) -> Result<()> {
        ensure!(
            self.accepts_approvals_from(&peer),
            "{} does not accept workshop approvals from {}",
            self.config().machine_name,
            self.machine_name(&peer)
        );
        let hash = hash.filter(|h| !h.is_empty()).ok_or_else(|| {
            anyhow!(
                "the approval does not say which content it is for; update Agonso on {}",
                self.machine_name(&peer)
            )
        })?;
        self.workshop.approve(path, Some(hash))?;
        tracing::info!(
            "workshop: {path} approved remotely by {}",
            self.machine_name(&peer)
        );
        Ok(())
    }

    /// Everything waiting for approval, on this machine and on peers.
    pub async fn approvals_view(&self) -> ApprovalsView {
        let mut items = Vec::new();
        let me = self.machine_view(&self.id()).await;
        for p in self.pending_approvals() {
            items.push(ApprovalItem {
                machine: me.clone(),
                author_name: self.machine_name(&p.author),
                path: p.path,
                author: p.author,
                version: p.version,
                size: p.size,
                hash: p.hash,
                can_approve: true,
            });
        }
        let peers: Vec<_> = self
            .peers
            .read()
            .unwrap()
            .iter()
            .filter(|(id, p)| p.online && self.is_member(id))
            .filter_map(|(id, p)| p.status.clone().map(|s| (*id, s)))
            .collect();
        for (id, status) in peers {
            let machine = self.machine_view(&id).await;
            for p in status.pending_approvals {
                items.push(ApprovalItem {
                    machine: machine.clone(),
                    author_name: self.machine_name(&p.author),
                    path: p.path,
                    author: p.author,
                    version: p.version,
                    size: p.size,
                    hash: p.hash,
                    can_approve: status.accepts_approvals_from_you,
                });
            }
        }
        ApprovalsView {
            items,
            notes: self.note_approvals().await,
            secrets: self.secret_approvals().await,
        }
    }

    /// The content of `path` waiting on `machine` as this machine sees it
    /// now: what an approval without a hash of its own refers to.
    pub fn waiting_hash(&self, machine: Option<&str>, path: &str) -> Result<Option<String>> {
        let id = self.resolve_machine(machine.unwrap_or(""))?;
        let hash = if id == self.id() {
            self.workshop
                .list()
                .into_iter()
                .find(|e| e.path == path)
                .map(|e| e.hash)
        } else {
            self.peers
                .read()
                .unwrap()
                .get(&id)
                .and_then(|p| p.status.as_ref())
                .and_then(|s| s.pending_approvals.iter().find(|p| p.path == path))
                .map(|p| p.hash.clone())
        };
        Ok(hash.filter(|h| !h.is_empty()))
    }

    /// Approve a file here or on another machine; `hash` is the content
    /// that was read.
    pub async fn approve_on(
        &self,
        machine: Option<&str>,
        path: &str,
        hash: Option<&str>,
    ) -> Result<()> {
        let id = self.resolve_machine(machine.unwrap_or(""))?;
        if id == self.id() {
            return self.workshop_approve(path, hash);
        }
        self.node
            .request(
                id,
                &Request::WorkshopApprove {
                    path: path.to_string(),
                    hash: hash.map(str::to_string),
                },
            )
            .await
            .map(|_| ())
    }

    /// The content of a workshop file on any machine (for reviewing before approving).
    pub async fn workshop_file_on(&self, machine: Option<&str>, path: &str) -> Result<FileContent> {
        crate::workshop::validate_path(path)?;
        let id = self.resolve_machine(machine.unwrap_or(""))?;
        let hash;
        let bytes = if id == self.id() {
            let bytes = tokio::fs::read(self.workshop.dir().join(path)).await?;
            hash = crate::util::sha256_hex(&bytes);
            bytes
        } else {
            let Response::Manifest(manifest) =
                self.node.request(id, &Request::WorkshopManifest).await?
            else {
                bail!("unexpected response to manifest request");
            };
            let entry = manifest
                .entries
                .get(path)
                .filter(|e| !e.deleted)
                .ok_or_else(|| anyhow!("no file {path} there"))?;
            hash = entry.hash.clone();
            let request = Request::WorkshopFile {
                path: path.to_string(),
                hash: entry.hash.clone(),
            };
            let (_send, recv, response) = self.node.open(id, &request).await?;
            response.into_result()?;
            let mut bytes = Vec::new();
            recv.take(MAX_FILE_BYTES).read_to_end(&mut bytes).await?;
            bytes
        };
        let truncated = bytes.len() > PREVIEW_BYTES;
        let shown = &bytes[..bytes.len().min(PREVIEW_BYTES)];
        Ok(FileContent {
            path: path.to_string(),
            text: String::from_utf8_lossy(shown).to_string(),
            truncated,
            hash,
        })
    }
}
