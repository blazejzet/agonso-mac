//! What ends when a machine stops being a member of the circle.
//!
//! Removing a machine is recorded once, in the circle log, but every other
//! machine holds things that point at it: open connections with their
//! streams (terminals, tunnels, file operations), port forwards, mounts,
//! folders and services shared only with it, and records of work that moved
//! there. All of that is taken down here, on every machine, as soon as it
//! learns of the change: after the controller removes a member, after a
//! newer circle log arrives, after leaving, and on every automation round.

use std::collections::BTreeSet;

use tracing::{info, warn};

use super::Daemon;
use crate::{MachineId, services::Visibility};

impl Daemon {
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

        for id in gone {
            info!(
                "{} is not in the circle: closed its connections, forwards and mounts",
                id.fmt_short()
            );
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
