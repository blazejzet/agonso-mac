//! Daemon side of automatic updates: scheduling checks, installing, and
//! restarting into the new version when nothing would be interrupted.

use std::{sync::Arc, time::Duration};

use anyhow::{Result, bail};
use tracing::{info, warn};

use super::Daemon;
use crate::updates::{CHECK_INTERVAL, UpdateView};

/// First check shortly after start-up (not immediately: let the network settle).
const FIRST_CHECK_DELAY: Duration = Duration::from_secs(60);
/// How often the loop wakes up (idle restarts, peers on newer versions).
const IDLE_POLL: Duration = Duration::from_secs(30);
/// A peer on a newer version triggers a check, at most this often.
const PEER_TRIGGER_GAP: Duration = Duration::from_secs(600);

impl Daemon {
    /// Some circle member reports a newer version than this one.
    fn peer_runs_newer_version(&self) -> bool {
        let peers = self.peers.read().unwrap();
        peers
            .values()
            .filter_map(|p| p.status.as_ref())
            .any(|s| crate::updates::version::is_newer(&s.version, crate::VERSION).unwrap_or(false))
    }

    pub fn update_view(&self) -> UpdateView {
        self.updater
            .view(&self.config(), self.sessions.running_count())
    }

    /// Check the feed now.
    pub async fn update_check(&self) -> Result<UpdateView> {
        self.updater.check(&self.config()).await?;
        Ok(self.update_view())
    }

    /// Start downloading and installing the available update in the background.
    pub async fn update_install(self: &Arc<Self>) -> Result<UpdateView> {
        if !self.updater.enabled() {
            bail!("updates are disabled on this device");
        }
        if let Some(reason) = self.updater.target().blocker() {
            bail!(reason);
        }
        if self.updater.available().is_none() {
            self.updater.check(&self.config()).await?;
        }
        if self.updater.available().is_none() {
            bail!("Agonso is up to date");
        }
        let me = self.clone();
        tokio::spawn(async move {
            if me.updater.install().await.is_ok() {
                me.restart_if_idle();
            }
        });
        // Let the state move to "downloading" before answering.
        tokio::time::sleep(Duration::from_millis(100)).await;
        Ok(self.update_view())
    }

    /// Restart into the installed version now. Refuses while sessions run
    /// unless `force` (restarting stops them).
    pub fn update_restart(self: &Arc<Self>, force: bool) -> Result<()> {
        let running = self.sessions.running_count();
        if running > 0 && !force {
            bail!(
                "{running} agent session(s) are running on this Mac; restarting would stop them (use force)"
            );
        }
        info!("restarting on request");
        self.restart_after_reply();
        Ok(())
    }

    /// Restart when a newer version is on disk and nothing would be interrupted.
    fn restart_if_idle(self: &Arc<Self>) -> bool {
        if !self.updater.restart_pending() || !self.idle_for_restart() {
            return false;
        }
        info!("restarting into the updated version");
        self.restart_after_reply();
        true
    }

    /// Nothing a restart would interrupt: no agent session runs and no
    /// pairing is in progress.
    pub(super) fn idle_for_restart(&self) -> bool {
        if self.sessions.running_count() > 0 {
            return false;
        }
        // Only a pairing in progress holds the restart back; finished jobs
        // stay in the map (so their result can still be read) and must not.
        let pairing = self
            .pairings
            .lock()
            .unwrap()
            .values()
            .any(|job| match &job.state {
                crate::control::types::PairingState::ShowingCode { expires_at, .. } => {
                    *expires_at > crate::util::now_secs()
                }
                crate::control::types::PairingState::Connecting
                | crate::control::types::PairingState::AwaitingConfirmation { .. }
                | crate::control::types::PairingState::ConfirmingJoin { .. } => true,
                _ => false,
            });
        !pairing
    }

    /// Request a restart a moment from now, so a pending HTTP reply still goes out.
    pub(super) fn restart_after_reply(self: &Arc<Self>) {
        if !self.updater.enabled() {
            // Embedded daemons (phones) are restarted by their app.
            return;
        }
        let me = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(300)).await;
            me.request_restart();
        });
    }

    /// Periodic checks, automatic installs and restarts once idle.
    pub(super) async fn update_loop(self: Arc<Self>) {
        if !self.updater.enabled() {
            return;
        }
        tokio::time::sleep(FIRST_CHECK_DELAY).await;
        // Wall clock: the monotonic clock stops while the Mac sleeps.
        let now = crate::util::now_secs;
        let mut next_check = now();
        let mut last_check = 0u64;
        loop {
            let peer_newer = self.peer_runs_newer_version()
                && now().saturating_sub(last_check) >= PEER_TRIGGER_GAP.as_secs();
            if now() >= next_check || peer_newer {
                if peer_newer {
                    info!("another machine runs a newer Agonso; checking for an update");
                }
                last_check = now();
                next_check = now() + CHECK_INTERVAL.as_secs();
                let config = self.config();
                match self.updater.check(&config).await {
                    Ok(Some(release))
                        if config.auto_update && self.updater.target().blocker().is_none() =>
                    {
                        info!("installing Agonso {} automatically", release.version);
                        let _ = self.updater.install().await;
                    }
                    Ok(_) => {}
                    Err(err) => warn!("update check failed: {err:#}"),
                }
            }
            if self.restart_if_idle() {
                return;
            }
            tokio::time::sleep(IDLE_POLL).await;
        }
    }
}
