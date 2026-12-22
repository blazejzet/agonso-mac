//! Changing the relay while running: a new relay address is checked from
//! this machine before it is accepted, and the endpoint (bound once, at
//! start) switches when the daemon restarts, which [`Daemon::relay_restart_loop`]
//! does by itself once nothing would be interrupted.

use std::{sync::Arc, time::Duration};

use anyhow::{Context, Result, bail};

use super::Daemon;
use crate::{
    config::{Config, RelayChoice},
    control::types::ConfigPatch,
};

/// How long a new relay gets to answer `/ping`.
const PING_TIMEOUT: Duration = Duration::from_secs(6);
/// While sessions run, how often to look again whether the restart can go.
const BUSY_POLL: Duration = Duration::from_secs(20);

impl Daemon {
    /// Restart to switch relays once the setting changed and nothing would be
    /// interrupted. Daemons that don't restart themselves (phones: their app
    /// restarts them) use the new relay from their next start.
    pub(super) async fn relay_restart_loop(self: Arc<Self>) {
        if !self.updater.enabled() {
            return;
        }
        loop {
            if self.relay_restart_pending() {
                if self.idle_for_restart() {
                    tracing::info!("restarting to switch relays");
                    self.restart_after_reply();
                    return;
                }
                // Look again in a while (sessions end), or when the setting changes.
                tokio::select! {
                    _ = tokio::time::sleep(BUSY_POLL) => {}
                    _ = self.relay_changed.notified() => {}
                }
            } else {
                self.relay_changed.notified().await;
            }
        }
    }

    /// The relay setting differs from the relays the endpoint runs with: a
    /// restart is due.
    pub fn relay_restart_pending(&self) -> bool {
        relays_key(&self.config()) != self.relays_bound
    }

    /// Called after every settings change: wake the restart loop when the
    /// relay is now different (or the same again, so it drops the restart).
    pub(super) fn relay_setting_changed(&self, before: &Config, after: &Config) {
        if relays_key(before) != relays_key(after) {
            if self.relay_restart_pending() {
                tracing::info!(
                    "relay setting changed; Agonso restarts to use it once no agent session runs"
                );
            }
            self.relay_changed.notify_one();
        }
    }

    /// Refuse a patch that points this machine at a relay it can't reach:
    /// with only a relay path to the circle, it would drop out of it and
    /// couldn't be set back from another machine.
    pub(super) async fn check_relay_patch(&self, patch: &ConfigPatch) -> Result<()> {
        let Some(value) = &patch.relay else {
            return Ok(());
        };
        let RelayChoice::Own(url) = RelayChoice::parse(value)? else {
            return Ok(());
        };
        let current = self.config();
        if current.relay_url.as_deref() == Some(url.as_str()) && !current.disable_relay {
            return Ok(()); // already set: nothing new to check
        }
        ping(&url).await
    }
}

/// The relays a configuration selects, comparable across changes.
fn relays_key(config: &Config) -> String {
    format!("{:?}", config.relays())
}

/// `GET <relay>/ping`, which every `iroh-relay` answers with 200.
async fn ping(url: &str) -> Result<()> {
    crate::util::install_crypto_provider();
    let client = reqwest::Client::builder()
        .user_agent(format!("agonso/{}", crate::VERSION))
        .timeout(PING_TIMEOUT)
        .build()?;
    let response = client
        .get(format!("{url}/ping"))
        .send()
        .await
        .with_context(|| format!("the relay {url} does not answer from this machine"))?;
    if !response.status().is_success() {
        bail!(
            "{url} answered /ping with {}: is it an iroh-relay?",
            response.status()
        );
    }
    Ok(())
}
