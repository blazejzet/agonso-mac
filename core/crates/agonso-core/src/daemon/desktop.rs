//! Desktops: native macOS Screen Sharing through the circle tunnel.
//!
//! Sharing is manual per Mac: the user turns on Screen Sharing in System
//! Settings and then shares it with the circle; it becomes the `screen`
//! service (VNC, port 5900). Opening a remote desktop forwards that service
//! to a local port and opens `vnc://127.0.0.1:<port>` in Screen Sharing.app.

use std::time::Duration;

use anyhow::{Result, bail, ensure};
use tokio::net::TcpStream;

use super::Daemon;
use crate::{
    control::types::{DesktopOpened, DesktopShareView, ExposeRequest, ForwardRequest},
    services::forward::ForwardSpec,
};

pub const SCREEN_SERVICE: &str = "screen";
const VNC_PORT: u16 = 5900;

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
        self.share_screen_service(allow)?;
        // Shared on purpose: keep it shared automatically from now on.
        self.set_auto_share_screen(true)?;
        Ok(self.desktop_status().await)
    }

    pub(super) fn share_screen_service(&self, allow: Vec<String>) -> Result<()> {
        self.expose(ExposeRequest {
            name: SCREEN_SERVICE.into(),
            port: VNC_PORT,
            host: None,
            protocol: Some("vnc".into()),
            description: Some("macOS Screen Sharing".into()),
            allow,
        })?;
        Ok(())
    }

    pub async fn desktop_unshare(&self) -> Result<DesktopShareView> {
        self.unexpose(SCREEN_SERVICE)?;
        // Turned off on purpose: don't share it again automatically.
        self.set_auto_share_screen(false)?;
        Ok(self.desktop_status().await)
    }

    fn set_auto_share_screen(&self, on: bool) -> Result<()> {
        if self.config().auto_share_screen != on {
            self.patch_config(crate::control::types::ConfigPatch {
                auto_share_screen: Some(on),
                ..Default::default()
            })?;
        }
        Ok(())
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
