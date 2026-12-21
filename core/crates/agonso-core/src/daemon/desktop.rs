//! Desktops: native macOS Screen Sharing through the circle tunnel.
//!
//! Sharing is manual per Mac: the user turns on Screen Sharing in System
//! Settings and then shares it with the circle; it becomes the `screen`
//! service (VNC, port 5900). Opening a remote desktop forwards that service
//! to a local port and opens `vnc://127.0.0.1:<port>` in Screen Sharing.app.

use std::time::Duration;

use anyhow::{Result, bail, ensure};
use tokio::net::TcpStream;
use tracing::info;

use super::Daemon;
use crate::{
    control::types::{DesktopOpened, DesktopShareView, ExposeRequest, ForwardRequest},
    services::{ServiceInfo, forward::ForwardSpec},
};

pub const SCREEN_SERVICE: &str = "screen";
pub(super) const VNC_PORT: u16 = 5900;
const SCREEN_PROTOCOL: &str = "vnc";
const SCREEN_DESCRIPTION: &str = "macOS Screen Sharing";

/// The `screen` service Agonso made (automatically or with `desktop share`),
/// not one the user exposed under that name by hand.
fn made_by_agonso(service: &ServiceInfo) -> bool {
    service.name == SCREEN_SERVICE
        && service.port == VNC_PORT
        && service.protocol == SCREEN_PROTOCOL
        && service.description.as_deref() == Some(SCREEN_DESCRIPTION)
}

fn screen_request(allow: Vec<String>) -> ExposeRequest {
    ExposeRequest {
        name: SCREEN_SERVICE.into(),
        port: VNC_PORT,
        host: None,
        protocol: Some(SCREEN_PROTOCOL.into()),
        description: Some(SCREEN_DESCRIPTION.into()),
        allow,
    }
}

impl Daemon {
    async fn screen_sharing_enabled(&self) -> bool {
        matches!(
            tokio::time::timeout(
                Duration::from_millis(500),
                TcpStream::connect(("127.0.0.1", VNC_PORT))
            )
            .await,
            Ok(Ok(_))
        )
    }

    pub async fn desktop_status(&self) -> DesktopShareView {
        DesktopShareView {
            screen_sharing_enabled: self.screen_sharing_enabled().await,
            shared: self.services.get(SCREEN_SERVICE).is_some(),
        }
    }

    pub async fn desktop_share(&self, allow: Vec<String>) -> Result<DesktopShareView> {
        if !self.screen_sharing_enabled().await {
            bail!(
                "Screen Sharing is off on this Mac. Turn it on in System Settings → General → Sharing → Screen Sharing."
            );
        }
        let request = screen_request(allow);
        if self.config().auto_share_screen {
            // On already: only letting more machines in is a question.
            self.confirm_exposing(&request).await?;
        } else {
            // Shared on purpose: keep it shared automatically from now on.
            // Asked about like the same change made in the settings.
            let patch = crate::control::types::ConfigPatch {
                auto_share_screen: Some(true),
                ..Default::default()
            };
            self.patch_config_asking(patch, "Share the screen of this Mac?")
                .await?;
        }
        self.expose(request)?;
        Ok(self.desktop_status().await)
    }

    /// The automation loop's part: with `auto_share_screen` off, the screen
    /// Agonso shared is withdrawn, however the setting was turned off.
    pub(super) fn withdraw_screen(&self) {
        if self
            .services
            .get(SCREEN_SERVICE)
            .is_some_and(|s| made_by_agonso(&s))
        {
            match self.unexpose(SCREEN_SERVICE) {
                Ok(_) => info!("stopped sharing this Mac's screen"),
                Err(err) => tracing::warn!("could not stop sharing the screen: {err:#}"),
            }
        }
    }

    /// Share the screen with the whole circle (`auto_share_screen`).
    pub(super) fn share_screen_service(&self) -> Result<()> {
        self.expose(screen_request(Vec::new()))?;
        Ok(())
    }

    pub async fn desktop_unshare(&self) -> Result<DesktopShareView> {
        // Turned off on purpose: don't share it again automatically.
        if self.config().auto_share_screen {
            self.patch_config(crate::control::types::ConfigPatch {
                auto_share_screen: Some(false),
                ..Default::default()
            })?;
        }
        self.unexpose(SCREEN_SERVICE)?;
        Ok(self.desktop_status().await)
    }

    /// Forward a machine's screen and open it in Screen Sharing.app.
    pub async fn desktop_open(&self, machine: &str) -> Result<DesktopOpened> {
        let id = self.resolve_machine(machine)?;
        ensure!(id != self.id(), "that is this machine");
        let offers_screen = self
            .peers
            .read()
            .unwrap()
            .get(&id)
            .and_then(|p| p.status.as_ref())
            .is_some_and(|s| s.services.iter().any(|svc| svc.name == SCREEN_SERVICE));
        if !offers_screen {
            bail!(
                "{} does not share its screen with this machine",
                self.machine_name(&id)
            );
        }
        let existing = self
            .forwards
            .list()
            .await
            .into_iter()
            .find(|f: &ForwardSpec| f.machine == id && f.service == SCREEN_SERVICE);
        let local_port = match existing {
            Some(spec) => spec.local_port,
            None => {
                self.forward(ForwardRequest {
                    machine: id.to_string(),
                    service: SCREEN_SERVICE.into(),
                    local_port: None,
                })
                .await?
                .local_port
            }
        };
        let url = format!("vnc://127.0.0.1:{local_port}");
        #[cfg(target_os = "macos")]
        std::process::Command::new("/usr/bin/open")
            .arg(&url)
            .spawn()
            .map_err(|e| anyhow::anyhow!("opening Screen Sharing: {e}"))?;
        Ok(DesktopOpened {
            machine: self.machine_view(&id).await,
            url,
            local_port,
        })
    }
}
