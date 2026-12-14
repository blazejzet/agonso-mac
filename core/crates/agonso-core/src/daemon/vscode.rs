//! "Open in VS Code" for another machine's folder: VS Code runs *there*
//! (`code serve-web`, its official local web server — no account), so files,
//! terminals and builds work at full speed; only the editor UI travels.
//!
//! The machine with the folder runs one server per daemon on a free
//! loopback port, protected by a random connection token, and exposes it as
//! the `vscode` service only to the machines that asked. The asking machine
//! forwards it and opens `http://127.0.0.1:<port>/?tkn=…&folder=…`.

use std::{process::Stdio, time::Duration};

use anyhow::{Context, Result, anyhow, bail, ensure};
use tracing::{info, warn};

use super::Daemon;
use crate::{
    MachineId,
    control::types::{ForwardRequest, VsCodeOpenRequest, VsCodeOpened},
    net::{Request, Response, protocol::CodeServerInfo},
    services::{ServiceInfo, Visibility},
};

/// Service name of the VS Code web server.
pub const VSCODE_SERVICE: &str = "vscode";
/// The first start downloads the VS Code server; give it time.
const START_TIMEOUT: Duration = Duration::from_secs(240);

/// The running `code serve-web`.
pub(super) struct CodeServer {
    port: u16,
    token: String,
    child: tokio::process::Child,
}

use crate::integrations::code_cli;

fn free_port() -> Result<u16> {
    Ok(std::net::TcpListener::bind("127.0.0.1:0")?
        .local_addr()?
        .port())
}

async fn listening(port: u16) -> bool {
    tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .is_ok()
}

/// The editor is ready: `serve-web` answers 202 while it is still
/// downloading the VS Code server on first use, then a 302 that sets the
/// token cookie (or 200).
async fn ready(port: u16, token: &str) -> bool {
    let Ok(client) = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .build()
    else {
        return false;
    };
    client
        .get(format!("http://127.0.0.1:{port}/?tkn={token}"))
        .send()
        .await
        .is_ok_and(|r| r.status() == reqwest::StatusCode::OK || r.status().is_redirection())
}

impl Daemon {
    /// `POST /v1/vscode/open`: VS Code for `path` on `machine`.
    pub async fn vscode_open(&self, request: VsCodeOpenRequest) -> Result<VsCodeOpened> {
        let machine = self.resolve_machine(&request.machine)?;
        let path = request.path.trim().to_string();
        ensure!(!path.is_empty(), "say which folder to open");
        ensure!(
            path.starts_with('/') || path.starts_with('~'),
            "give the folder's full path"
        );
        if machine == self.id() {
            // This Mac: the desktop app.
            let status = tokio::process::Command::new("/usr/bin/open")
                .args(["-b", "com.microsoft.VSCode", &path])
                .status()
                .await?;
            ensure!(status.success(), "VS Code is not installed on this Mac");
            return Ok(VsCodeOpened {
                url: format!("vscode://file{}", path),
                local_port: None,
                machine: self.machine_view(&machine).await,
                path,
            });
        }
        let info = match self
            .node
            .request(machine, &Request::CodeServer { path: path.clone() })
            .await?
        {
            Response::CodeServer(info) => info,
            other => bail!("unexpected response {other:?}"),
        };
        // One forward per machine, reused.
        let existing = self
            .forwards
            .list()
            .await
            .into_iter()
            .find(|f| f.machine == machine && f.service == info.service);
        let local_port = match existing {
            Some(f) => f.local_port,
            None => {
                self.forward(ForwardRequest {
                    machine: machine.to_string(),
                    service: info.service.clone(),
                    local_port: None,
                })
                .await?
                .local_port
            }
        };
        Ok(VsCodeOpened {
            url: format!(
                "http://127.0.0.1:{local_port}/?tkn={}&folder={}",
                info.token,
                crate::control::client::urlencode(&info.path)
            ),
            local_port: Some(local_port),
            machine: self.machine_view(&machine).await,
            path: info.path,
        })
    }

    /// Folder machine: make sure the server runs and `peer` may use it.
    pub(super) async fn code_server_for(
        &self,
        peer: MachineId,
        path: &str,
    ) -> Result<CodeServerInfo> {
        let folder = crate::projects::canonical(std::path::Path::new(path))?;
        ensure!(folder.is_dir(), "{} is not a folder", folder.display());
        let (port, token) = self.ensure_code_server().await?;
        // Expose to the machines that asked (and only them).
        let mut ids = match self.services.get(VSCODE_SERVICE) {
            Some(ServiceInfo {
                visibility: Visibility::Machines { ids },
                port: p,
                ..
            }) if p == port => ids,
            _ => Vec::new(),
        };
        if !ids.contains(&peer) {
            ids.push(peer);
        }
        self.services.expose(ServiceInfo {
            name: VSCODE_SERVICE.into(),
            host: "127.0.0.1".into(),
            port,
            visibility: Visibility::Machines { ids },
            provider: "vscode".into(),
            protocol: "http".into(),
            description: Some("VS Code (web)".into()),
        })?;
        Ok(CodeServerInfo {
            service: VSCODE_SERVICE.into(),
            token,
            path: folder.to_string_lossy().into(),
        })
    }

    async fn ensure_code_server(&self) -> Result<(u16, String)> {
        let mut slot = self.code_server.lock().await;
        if let Some(server) = slot.as_mut() {
            if server.child.try_wait().ok().flatten().is_none()
                && ready(server.port, &server.token).await
            {
                return Ok((server.port, server.token.clone()));
            }
            *slot = None;
        }
        let cli = code_cli().ok_or_else(|| {
            anyhow!(
                "VS Code is not installed on {} (install it from code.visualstudio.com)",
                self.config().machine_name
            )
        })?;
        let port = free_port()?;
        let token = hex::encode(rand::random::<[u8; 16]>());
        // In a private file, not on the command line: every process of every
        // user on this Mac can read the arguments of a running program.
        let token_file = self.paths.home.join("vscode-server.token");
        crate::util::write_private_atomic(&token_file, token.as_bytes())?;
        info!("starting VS Code web server on 127.0.0.1:{port}");
        let child = tokio::process::Command::new(&cli)
            .args([
                "serve-web",
                "--host",
                "127.0.0.1",
                "--port",
                &port.to_string(),
                "--connection-token-file",
                &token_file.to_string_lossy(),
                "--accept-server-license-terms",
                "--disable-telemetry",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            // Its own process group: `code` starts a tree of processes, and
            // stopping must take all of them.
            .process_group(0)
            .kill_on_drop(true)
            .spawn()
            .with_context(|| format!("starting {}", cli.display()))?;
        if let Some(pid) = child.id() {
            let _ = std::fs::write(self.paths.home.join("vscode-server.pid"), pid.to_string());
        }
        let mut server = CodeServer { port, token, child };
        let deadline = tokio::time::Instant::now() + START_TIMEOUT;
        loop {
            if listening(port).await && ready(port, &server.token).await {
                break;
            }
            if let Ok(Some(status)) = server.child.try_wait() {
                bail!("VS Code's web server exited ({status})");
            }
            if tokio::time::Instant::now() >= deadline {
                kill_group(server.child.id());
                bail!("VS Code's web server did not start in time");
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        let result = (server.port, server.token.clone());
        *slot = Some(server);
        Ok(result)
    }

    pub(super) async fn stop_code_server(&self) {
        if let Some(mut server) = self.code_server.lock().await.take() {
            kill_group(server.child.id());
            if let Err(err) = server.child.kill().await {
                warn!("could not stop the VS Code web server: {err}");
            }
        }
        let _ = std::fs::remove_file(self.paths.home.join("vscode-server.pid"));
        let _ = self.services.unexpose(VSCODE_SERVICE);
    }

    /// A server left behind by a daemon that didn't stop cleanly.
    pub(super) fn stop_stale_code_server(&self) {
        let file = self.paths.home.join("vscode-server.pid");
        if let Some(pid) = std::fs::read_to_string(&file)
            .ok()
            .and_then(|p| p.trim().parse::<u32>().ok())
        {
            kill_group(Some(pid));
        }
        let _ = std::fs::remove_file(file);
        let _ = self.services.unexpose(VSCODE_SERVICE);
    }
}

/// SIGTERM to the process group led by `pid`.
fn kill_group(pid: Option<u32>) {
    if let Some(pid) = pid.filter(|p| *p > 1) {
        // SAFETY: signalling a process group we created.
        unsafe {
            libc::kill(-(pid as libc::pid_t), libc::SIGTERM);
        }
    }
}
