//! Local forwards: `127.0.0.1:<port>` on this machine → `service` on `machine`.

use std::{collections::BTreeMap, path::PathBuf, sync::Arc};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use tokio::{net::TcpListener, sync::Mutex, task::JoinHandle};
use tracing::{debug, info, warn};

use super::tunnel::{Tunnels, pipe};
use crate::{
    MachineId,
    util::{read_json, write_json},
};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ForwardSpec {
    pub machine: MachineId,
    pub service: String,
    /// Local port; 0 when requesting means "pick one".
    pub local_port: u16,
    /// Created automatically (a remote session's dev server); not saved,
    /// removed when the remote port closes.
    #[serde(default)]
    pub auto: bool,
}

struct Active {
    spec: ForwardSpec,
    task: JoinHandle<()>,
}

#[derive(Clone)]
pub struct ForwardManager {
    tunnels: Tunnels,
    path: PathBuf,
    active: Arc<Mutex<BTreeMap<u16, Active>>>,
}

impl ForwardManager {
    pub fn new(tunnels: Tunnels, path: PathBuf) -> Self {
        Self {
            tunnels,
            path,
            active: Arc::new(Mutex::new(BTreeMap::new())),
        }
    }

    /// Re-create forwards saved by a previous run.
    pub async fn restore(&self) {
        let saved = read_json::<Vec<ForwardSpec>>(&self.path)
            .ok()
            .flatten()
            .unwrap_or_default();
        for spec in saved {
            if let Err(err) = self.start(spec.clone()).await {
                warn!(
                    "could not restore forward {}:{}: {err:#}",
                    spec.service, spec.local_port
                );
            }
        }
    }

    pub async fn list(&self) -> Vec<ForwardSpec> {
        self.active
            .lock()
            .await
            .values()
            .map(|a| a.spec.clone())
            .collect()
    }

    /// Start listening locally and tunnel every accepted connection.
    pub async fn start(&self, mut spec: ForwardSpec) -> Result<ForwardSpec> {
        let listener = TcpListener::bind(("127.0.0.1", spec.local_port))
            .await
            .with_context(|| format!("binding 127.0.0.1:{}", spec.local_port))?;
        spec.local_port = listener.local_addr()?.port();
        info!(
            "forwarding 127.0.0.1:{} -> {}.{}",
            spec.local_port,
            spec.service,
            spec.machine.fmt_short()
        );

        let tunnels = self.tunnels.clone();
        let task_spec = spec.clone();
        let task = tokio::spawn(async move {
            loop {
                let (socket, peer) = match listener.accept().await {
                    Ok(pair) => pair,
                    Err(err) => {
                        warn!("forward accept failed: {err}");
                        continue;
                    }
                };
                socket.set_nodelay(true).ok();
                let tunnels = tunnels.clone();
                let spec = task_spec.clone();
                tokio::spawn(async move {
                    match tunnels.connect(spec.machine, &spec.service).await {
                        Ok(remote) => {
                            if let Ok((up, down)) = pipe(socket, remote).await {
                                debug!(
                                    "{peer} -> {}: {up} bytes up, {down} bytes down",
                                    spec.service
                                );
                            }
                        }
                        Err(err) => warn!("tunnel to {} failed: {err:#}", spec.service),
                    }
                });
            }
        });

        let mut active = self.active.lock().await;
        if let Some(old) = active.insert(
            spec.local_port,
            Active {
                spec: spec.clone(),
                task,
            },
        ) {
            old.task.abort();
        }
        drop(active);
        self.save().await?;
        Ok(spec)
    }

    pub async fn stop(&self, local_port: u16) -> Result<bool> {
        let removed = self.active.lock().await.remove(&local_port);
        if let Some(active) = &removed {
            active.task.abort();
        }
        self.save().await?;
        Ok(removed.is_some())
    }

    /// Stop every forward pointing at `machine` (used when it leaves the circle).
    pub async fn stop_machine(&self, machine: &MachineId) -> Result<()> {
        let ports: Vec<u16> = self
            .active
            .lock()
            .await
            .values()
            .filter(|a| a.spec.machine == *machine)
            .map(|a| a.spec.local_port)
            .collect();
        for port in ports {
            self.stop(port).await?;
        }
        Ok(())
    }

    async fn save(&self) -> Result<()> {
        let manual: Vec<ForwardSpec> = self.list().await.into_iter().filter(|s| !s.auto).collect();
        write_json(&self.path, &manual)
    }
}
