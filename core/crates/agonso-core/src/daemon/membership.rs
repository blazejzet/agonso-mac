//! What ends when a machine stops being a member of the circle.
//!
//! Removing a machine is recorded once, in the circle log, but every other
//! machine holds things that point at it: open connections with their
//! streams (terminals, tunnels, file operations), port forwards, mounts,
//! folders and services shared only with it, and records of work that moved
//! there. All of that is taken down here, on every machine, as soon as it
//! learns of the change: after the controller removes a member, after a
//! newer circle log arrives, after leaving, and on every automation round.

use std::{collections::BTreeSet, time::Duration};

use tracing::{debug, info, warn};

use super::Daemon;
use crate::{
    MachineId,
    net::{Request, Response, write_frame},
    services::Visibility,
};

/// A removed machine asks again after this many failed polls of one member.
const ASK_EVERY_FAILURES: u32 = 20;

impl Daemon {
    /// A machine that is not a member connected. If it was removed from this
    /// circle, answer its one question (the circle log) with the log up to its
    /// removal, signed by the controller like every log, so it can see for
    /// itself that it is out and stop showing a circle it is no longer in.
    /// Returns whether it was told. The caller closes the connection.
    pub(super) async fn serve_farewell(
        &self,
        peer: MachineId,
        conn: &iroh::endpoint::Connection,
    ) -> bool {
        let log = self.circle.read().unwrap().clone();
        let Some(farewell) = log.and_then(|log| log.until_removal_of(&peer)) else {
            return false;
        };
        // Machines that are not members get little: a few of these at a time
        // for all of them together, and small requests only.
        let Ok(_slot) = self.farewell_slots.try_acquire() else {
            return false;
        };
        let told = async {
            // Its first request may be anything (usually a status poll); only
            // the log request is answered. A few streams, then the door shuts.
            for _ in 0..4 {
                let (mut send, mut recv) = conn.accept_bi().await.ok()?;
                let request: Request = crate::net::protocol::read_frame_max(&mut recv, 4096)
                    .await
                    .ok()?;
                if !matches!(request, Request::Log) {
                    let _ = send.reset(403u32.into());
                    continue;
                }
                write_frame(&mut send, &Response::Log(farewell.clone()))
                    .await
                    .ok()?;
                send.finish().ok()?;
                // Let the answer arrive before the connection is closed.
                let _ = tokio::time::timeout(Duration::from_secs(5), send.stopped()).await;
                return Some(());
            }
            None
        };
        matches!(
            tokio::time::timeout(Duration::from_secs(20), told).await,
            Ok(Some(()))
        )
    }

    /// A member did not answer. It may be offline, or this machine may have
    /// been removed from the circle: members close the door on a removed
    /// machine, but still give it the circle log up to its removal. Ask for it
    /// on the second failed poll and then now and again.
    pub(super) async fn ask_if_removed(&self, peer: MachineId) {
        let failures = self
            .peers
            .read()
            .unwrap()
            .get(&peer)
            .map_or(0, |p| p.failures);
        if failures != 2 && (failures == 0 || !failures.is_multiple_of(ASK_EVERY_FAILURES)) {
            return;
        }
        match tokio::time::timeout(Duration::from_secs(15), self.pull_circle(peer)).await {
            Ok(Ok(())) => {}
            Ok(Err(err)) => debug!("circle log from {}: {err:#}", peer.fmt_short()),
            Err(_) => debug!("circle log from {}: timed out", peer.fmt_short()),
        }
    }

    /// Note an accepted connection so it can be closed if its peer is removed.
    pub(super) fn track_inbound(&self, peer: MachineId, conn: &iroh::endpoint::Connection) {
        let mut inbound = self.inbound.lock().unwrap();
        inbound.retain(|(_, c)| c.close_reason().is_none());
        inbound.push((peer, conn.clone()));
    }

    /// Take down everything that points at machines outside the circle.
    pub(super) async fn drop_non_members(&self) {
        let members: BTreeSet<MachineId> = self.member_ids().into_iter().collect();
        let outside = |id: &MachineId| !members.contains(id);
        let mut gone: BTreeSet<MachineId> = BTreeSet::new();

        // Connections, with every stream on them (both directions).
        {
            let mut inbound = self.inbound.lock().unwrap();
            inbound.retain(|(peer, conn)| {
                if conn.close_reason().is_some() {
                    return false;
                }
                if outside(peer) {
                    conn.close(403u32.into(), b"removed from circle");
                    gone.insert(*peer);
                    return false;
                }
                true
            });
        }
        for peer in self.node.connected().await {
            if outside(&peer) {
                self.node.forget(&peer).await;
                gone.insert(peer);
            }
        }

        // What we know about them.
        {
            let mut peers = self.peers.write().unwrap();
            let ids: Vec<MachineId> = peers.keys().filter(|id| outside(id)).copied().collect();
            for id in ids {
                peers.remove(&id);
                gone.insert(id);
            }
        }

        // Port forwards, the manual ones too.
        for spec in self.forwards.list().await {
            if outside(&spec.machine) {
                let _ = self.forwards.stop(spec.local_port).await;
                gone.insert(spec.machine);
            }
        }

        // Mounts of their projects.
        #[cfg(target_os = "macos")]
        for spec in self.mounts.list().await {
            if outside(&spec.machine) {
                if let Err(err) = self.mounts.unmount(&spec.machine, &spec.project).await {
                    warn!("could not unmount {}: {err:#}", spec.mount_point);
                }
                gone.insert(spec.machine);
            }
        }

        // Folders shared with them, and records of work moved to or from them.
        for project in self.projects.list() {
            let named = match &project.visibility {
                Visibility::Machines { ids } => ids.iter().any(&outside),
                Visibility::Circle => false,
            };
            let origin_gone = project.origin.as_ref().is_some_and(|o| outside(&o.machine));
            let moved_gone = project
                .moved_to
                .as_ref()
                .is_some_and(|m| outside(&m.machine));
            if !(named || origin_gone || moved_gone) {
                continue;
            }
            let mut after = project.clone();
            if let Visibility::Machines { ids } = &mut after.visibility {
                ids.retain(|id| !outside(id));
            }
            if origin_gone {
                after.origin = None;
            }
            if moved_gone {
                after.moved_to = None;
            }
            // Nothing left but an entry nobody can see: drop it (the folder stays).
            let result = if is_bare_record(&after) {
                self.projects.unshare(&project.name).map(|_| ())
            } else {
                self.projects.update(&project.name, |p| *p = after)
            };
            if let Err(err) = result {
                warn!("could not update shared folder {}: {err:#}", project.name);
            }
        }

        // Services shared only with named machines.
        for service in self.services.list() {
            let Visibility::Machines { ids } = &service.visibility else {
                continue;
            };
            if !ids.iter().any(&outside) {
                continue;
            }
            let left: Vec<MachineId> = ids.iter().filter(|id| !outside(id)).copied().collect();
            let result = if left.is_empty() {
                self.services.unexpose(&service.name).map(|_| ())
            } else {
                self.services
                    .expose(crate::services::ServiceInfo {
                        visibility: Visibility::Machines { ids: left },
                        ..service.clone()
                    })
                    .map(|_| ())
            };
            if let Err(err) = result {
                warn!("could not update service {}: {err:#}", service.name);
            }
        }

        let any_gone = !gone.is_empty();
        for id in gone {
            info!(
                "{} is not in the circle: closed its connections, forwards and mounts",
                id.fmt_short()
            );
        }
        // Its SSH key leaves `authorized_keys` now, not at the next round.
        if any_gone {
            self.sync_ssh().await;
        }
    }
}

/// A folder entry that shares nothing and records nothing: what is left of
/// a record of moved work once the work is back, or of a share whose only
/// audience left the circle.
pub(super) fn is_bare_record(project: &crate::projects::ProjectInfo) -> bool {
    matches!(&project.visibility, Visibility::Machines { ids } if ids.is_empty())
        && project.origin.is_none()
        && project.moved_to.is_none()
}
