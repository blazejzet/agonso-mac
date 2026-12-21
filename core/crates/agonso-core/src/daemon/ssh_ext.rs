//! SSH sharing and automatic key exchange (see [`crate::ssh`]).
//!
//! Kept in sync by the automation loop:
//! * with `auto_share_ssh` and Remote Login on, the SSH server is the `ssh`
//!   service for the whole circle (turning Remote Login off withdraws it);
//! * the client keys of the machines allowed to use the service are in
//!   `~/.ssh/authorized_keys` (only while it is shared);
//! * with `ssh_client_config`, every machine sharing SSH with this one has a
//!   `<slug>.agonso` entry in `~/.ssh/agonso/config`.

use std::{path::PathBuf, time::Duration};

use anyhow::{Result, anyhow, ensure};
use tokio::net::TcpStream;
use tracing::{info, warn};

use super::{Daemon, integrations_ext::manages_user_files};
use crate::{
    MachineId,
    control::types::{ConfigPatch, SshHostView, SshShareRequest, SshView},
    services::{ServiceInfo, Visibility, tunnel::BoxDuplex},
    ssh::{
        self, AuthorizedKey, CachedPeer, PeerCache, SSH_PROVIDER, SSH_SERVICE, SshHost, SshPeerInfo,
    },
    util::{read_json, slugify, write_json},
};

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

impl Daemon {
    /// What this machine tells peers about SSH.
    pub(super) fn ssh_peer_info(&self) -> SshPeerInfo {
        let mut slot = self.ssh_info.lock().unwrap();
        if slot.is_none() {
            let client_key = match (manages_user_files(), home()) {
                (true, Some(home)) => {
                    let comment = format!("agonso@{}", slugify(&self.config().machine_name));
                    ssh::ensure_client_key(&home, &comment)
                        .map_err(|err| warn!("no Agonso SSH key: {err:#}"))
                        .ok()
                }
                _ => None,
            };
            *slot = Some(SshPeerInfo {
                user: ssh::current_user(),
                client_key,
                host_keys: Vec::new(),
            });
        }
        let mut info = slot.clone().unwrap_or_default();
        info.host_keys = ssh::host_keys();
        info
    }

    async fn remote_login_enabled(&self) -> bool {
        matches!(
            tokio::time::timeout(
                Duration::from_millis(500),
                TcpStream::connect(("127.0.0.1", self.config().ssh_port))
            )
            .await,
            Ok(Ok(_))
        )
    }

    /// The automation loop's SSH step.
    pub(super) async fn sync_ssh(&self) {
        let config = self.config();
        let remote_login = self.remote_login_enabled().await;
        let current = self.services.get(SSH_SERVICE);
        let ours = current.as_ref().is_some_and(|s| s.provider == SSH_PROVIDER);
        if config.auto_share_ssh && remote_login && current.is_none() {
            let shared = self.services.expose(ServiceInfo {
                name: SSH_SERVICE.into(),
                host: "127.0.0.1".into(),
                port: config.ssh_port,
                visibility: Visibility::Circle,
                provider: SSH_PROVIDER.into(),
                protocol: "ssh".into(),
                description: Some("SSH (Remote Login)".into()),
            });
            match shared {
                Ok(_) => info!("sharing SSH with the circle (Remote Login is on)"),
                Err(err) => warn!("could not share SSH: {err:#}"),
            }
        } else if ours && (!config.auto_share_ssh || !remote_login) {
            let _ = self.services.unexpose(SSH_SERVICE);
            info!("stopped sharing SSH");
        }

        let cache = self.update_ssh_cache();
        if !manages_user_files() {
            return;
        }
        let Some(home) = home() else { return };
        let me = self.id();
        // Keys allowed to log in: machines the `ssh` service is visible to.
        let service = self.services.get(SSH_SERVICE);
        let keys: Vec<AuthorizedKey> = cache
            .iter()
            .filter(|(id, _)| **id != me)
            .filter(|(id, _)| service.as_ref().is_some_and(|s| s.visibility.allows(id)))
            // Isolated machines get no way in but the board.
            .filter(|(id, _)| !self.isolation_between(id))
            .filter_map(|(id, peer)| {
                Some(AuthorizedKey {
                    machine: *id,
                    slug: slugify(&self.machine_name(id)),
                    key: peer.info.client_key.clone()?,
                })
            })
            .collect();
        match ssh::set_authorized(&home, &keys) {
            Ok(true) => info!("SSH: {} machine key(s) authorized", keys.len()),
            Ok(false) => {}
            Err(err) => warn!("could not update authorized_keys: {err:#}"),
        }
        let hosts = if config.ssh_client_config {
            self.ssh_hosts_from(&cache)
        } else {
            Vec::new()
        };
        let exe = std::env::current_exe()
            .map(|e| std::fs::canonicalize(&e).unwrap_or(e))
            .unwrap_or_else(|_| PathBuf::from("agonso"));
        let mut proxy = ssh::quote(&exe);
        // A daemon with its own home: `agonso pipe` must talk to it.
        if let Some(agonso_home) = std::env::var_os("AGONSO_HOME") {
            proxy = format!(
                "env AGONSO_HOME={} {proxy}",
                ssh::quote(std::path::Path::new(&agonso_home))
            );
        }
        match ssh::set_client_config(&home, &hosts, &proxy) {
            Ok(true) => info!(
                "SSH: {} machine(s) reachable as <machine>.agonso",
                hosts.len()
            ),
            Ok(false) => {}
            Err(err) => warn!("could not update the SSH configuration: {err:#}"),
        }
    }

    /// Refresh `ssh-peers.json` from the latest peer statuses; machines that
    /// left the circle are dropped, offline ones kept.
    fn update_ssh_cache(&self) -> PeerCache {
        let path = self.paths.home.join("ssh-peers.json");
        let old: PeerCache = read_json(&path).ok().flatten().unwrap_or_default();
        let members = self.member_ids();
        let mut cache: PeerCache = old
            .iter()
            .filter(|(id, _)| members.contains(id) && !self.isolation_between(id))
            .map(|(id, p)| (*id, p.clone()))
            .collect();
        for (id, view) in self.peers.read().unwrap().iter() {
            let Some(status) = &view.status else { continue };
            if !members.contains(id) || self.isolation_between(id) {
                continue;
            }
            let Some(info) = &status.ssh else { continue };
            cache.insert(
                *id,
                CachedPeer {
                    info: info.clone(),
                    offers_ssh: status.services.iter().any(|s| s.name == SSH_SERVICE),
                },
            );
        }
        if cache != old
            && let Err(err) = write_json(&path, &cache)
        {
            warn!("could not save {}: {err:#}", path.display());
        }
        cache
    }

    fn ssh_hosts_from(&self, cache: &PeerCache) -> Vec<SshHost> {
        cache
            .iter()
            .filter(|(id, peer)| **id != self.id() && peer.offers_ssh && !peer.info.user.is_empty())
            .map(|(id, peer)| {
                let name = self.machine_name(id);
                SshHost {
                    machine: *id,
                    slug: slugify(&name),
                    name,
                    user: peer.info.user.clone(),
                    host_keys: peer.info.host_keys.clone(),
                }
            })
            .collect()
    }

    /// `GET /v1/ssh`.
    pub async fn ssh_view(&self) -> SshView {
        let config = self.config();
        let cache: PeerCache = read_json(&self.paths.home.join("ssh-peers.json"))
            .ok()
            .flatten()
            .unwrap_or_default();
        let mut hosts = Vec::new();
        for host in self.ssh_hosts_from(&cache) {
            hosts.push(SshHostView {
                alias: host.alias(),
                user: host.user,
                machine: self.machine_view(&host.machine).await,
            });
        }
        let authorized = home()
            .map(|h| ssh::authorized(&h))
            .unwrap_or_default()
            .into_iter()
            .map(|k| self.machine_name(&k.machine))
            .collect();
        SshView {
            remote_login: self.remote_login_enabled().await,
            shared: self.services.get(SSH_SERVICE).is_some(),
            auto_share: config.auto_share_ssh,
            client_config: config.ssh_client_config,
            user: ssh::current_user(),
            key_path: home().map(|h| ssh::key_path(&h).display().to_string()),
            hosts,
            authorized,
        }
    }

    /// `POST /v1/ssh/share`: share SSH automatically (or stop).
    pub async fn ssh_share(&self, request: SshShareRequest) -> Result<SshView> {
        if request.on {
            ensure!(
                self.remote_login_enabled().await,
                "Remote Login is off on this Mac. Turn it on in System Settings → General → \
                 Sharing → Remote Login."
            );
        }
        if self.config().auto_share_ssh != request.on {
            // Asked about like the same change made in the settings.
            let patch = ConfigPatch {
                auto_share_ssh: Some(request.on),
                ..Default::default()
            };
            self.patch_config_asking(patch, "Share SSH of this Mac?")
                .await?;
        }
        if !request.on && self.services.get(SSH_SERVICE).is_some() {
            self.services.unexpose(SSH_SERVICE)?;
        }
        self.sync_ssh().await;
        Ok(self.ssh_view().await)
    }

    /// A byte stream to `service` on `machine` (`GET /v1/tunnel/...`, used by
    /// `agonso pipe` as ssh's `ProxyCommand`).
    pub async fn tunnel(&self, machine: &str, service: &str) -> Result<BoxDuplex> {
        let id: MachineId = self.resolve_machine(machine)?;
        self.tunnels
            .connect(id, service)
            .await
            .map_err(|err| anyhow!("{service} on {}: {err:#}", self.machine_name(&id)))
    }
}
