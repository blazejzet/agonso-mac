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
    util::slugify,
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
            })
            .collect()
    }

    pub(super) fn accepts_approvals_from(&self, peer: &MachineId) -> bool {
        if self.circle_state().is_some_and(|s| s.controller == *peer) {
            return true;
        }
        let name = self.machine_name(peer);
        let id = peer.to_string();
        self.config().remote_approvers.iter().any(|entry| {
            let entry = entry.trim().to_lowercase();
            entry == id
                || entry == name.to_lowercase()
                || entry == slugify(&name)
                || (entry.len() >= 6 && id.starts_with(&entry))
        })
    }

    pub(super) fn approve_for_peer(&self, peer: MachineId, path: &str) -> Result<()> {
        ensure!(
            self.accepts_approvals_from(&peer),
            "{} does not accept workshop approvals from {}",
            self.config().machine_name,
            self.machine_name(&peer)
        );
        self.workshop.approve(path)?;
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
                    can_approve: status.accepts_approvals_from_you,
                });
            }
        }
        ApprovalsView { items }
    }

    /// Approve a file here or on another machine.
    pub async fn approve_on(&self, machine: Option<&str>, path: &str) -> Result<()> {
        let id = self.resolve_machine(machine.unwrap_or(""))?;
        if id == self.id() {
            return self.workshop_approve(path);
        }
        self.node
            .request(
                id,
                &Request::WorkshopApprove {
                    path: path.to_string(),
                },
            )
            .await
            .map(|_| ())
    }

    /// The content of a workshop file on any machine (for reviewing before approving).
    pub async fn workshop_file_on(&self, machine: Option<&str>, path: &str) -> Result<FileContent> {
        crate::workshop::validate_path(path)?;
        let id = self.resolve_machine(machine.unwrap_or(""))?;
        let bytes = if id == self.id() {
            tokio::fs::read(self.workshop.dir().join(path)).await?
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
        })
    }
}
