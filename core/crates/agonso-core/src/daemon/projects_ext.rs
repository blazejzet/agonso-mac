//! Shared projects and remote mounts.

use std::{path::PathBuf, sync::Arc};

#[cfg(target_os = "macos")]
use anyhow::Context;
use anyhow::{Result, bail, ensure};
#[cfg(target_os = "macos")]
use tracing::warn;

use super::Daemon;
use crate::{
    MachineId,
    control::types::{MountView, ProjectsView, RemoteProjects, ShareProjectRequest},
    projects::{
        ProjectInfo, canonical, default_name,
        fs::{FsOp, FsReply, MAX_IO},
    },
    services::Visibility,
};

impl Daemon {
    /// Refuse folders that are not projects (`projects::check_shareable`).
    pub(super) fn check_shareable(&self, path: &std::path::Path) -> Result<()> {
        let config = self.config();
        let whole = |p: &std::path::Path| canonical(p).unwrap_or_else(|_| p.to_path_buf());
        let home = std::env::var_os("HOME").map(|h| whole(std::path::Path::new(&h)));
        let own = [
            whole(&self.paths.home),
            whole(&config.workshop_dir),
            whole(&config.mounts_dir),
        ];
        crate::projects::check_shareable(path, home.as_deref(), &own)
    }

    pub async fn projects_view(&self) -> ProjectsView {
        let mut remote = Vec::new();
        let peers: Vec<(MachineId, Vec<crate::projects::ProjectSummary>)> = self
            .peers
            .read()
            .unwrap()
            .iter()
            .filter_map(|(id, p)| Some((*id, p.status.as_ref()?.projects.clone())))
            .collect();
        for (id, projects) in peers {
            if self.is_member(&id) && !projects.is_empty() {
                remote.push(RemoteProjects {
                    machine: self.machine_view(&id).await,
                    projects,
                });
            }
        }
        ProjectsView {
            local: self.projects.list(),
            remote,
            mounts: self.mount_views().await,
            mounts_supported: cfg!(target_os = "macos"),
            mounts_dir: self.config().mounts_dir.display().to_string(),
        }
    }

    pub fn share_project(&self, request: ShareProjectRequest) -> Result<ProjectInfo> {
        let path = canonical(&PathBuf::from(request.path.trim()))?;
        self.check_shareable(&path)?;
        let existing = self.projects.by_path(&path);
        let name = match request.name.as_deref().map(str::trim) {
            Some(name) if !name.is_empty() => name.to_string(),
            _ => existing
                .as_ref()
                .map(|p| p.name.clone())
                .unwrap_or_else(|| self.projects.free_name(&default_name(&path))),
        };
        let visibility = if request.allow.is_empty()
            || request.allow.iter().any(|a| a == "all" || a == "circle")
        {
            Visibility::Circle
        } else {
            Visibility::Machines {
                ids: request
                    .allow
                    .iter()
                    .map(|m| self.resolve_machine(m))
                    .collect::<Result<Vec<_>>>()?,
            }
        };
        self.projects.share(ProjectInfo {
            name,
            path: path.to_string_lossy().into(),
            visibility,
            read_only: request.read_only,
            description: request.description,
            origin: existing.as_ref().and_then(|p| p.origin.clone()),
            moved_to: existing.and_then(|p| p.moved_to),
            auto: false,
        })
    }

    pub fn unshare_project(&self, name: &str) -> Result<bool> {
        self.projects.unshare(name)
    }

    /// Serve a peer's file operation on one of our projects.
    pub(super) async fn serve_fs(
        &self,
        peer: MachineId,
        project: &str,
        op: FsOp,
        data: Vec<u8>,
    ) -> (FsReply, Vec<u8>) {
        let project = match self.projects.for_peer(project, &peer) {
            Ok(p) => p,
            Err(err) => {
                return (
                    FsReply::Error {
                        errno: 13,
                        message: err.to_string(),
                    },
                    Vec::new(),
                );
            }
        };
        let root = PathBuf::from(&project.path);
        tokio::task::spawn_blocking(move || {
            crate::projects::fs::serve(&root, project.read_only, &op, &data)
        })
        .await
        .unwrap_or_else(|err| {
            (
                FsReply::Error {
                    errno: 5,
                    message: err.to_string(),
                },
                Vec::new(),
            )
        })
    }

    /// Read the payload of a `Request::Fs` from the stream.
    pub(super) async fn read_fs_payload(
        op: &FsOp,
        recv: &mut iroh::endpoint::RecvStream,
    ) -> Result<Vec<u8>> {
        let len = op.payload_len();
        ensure!(len <= MAX_IO, "write too large");
        let mut data = vec![0u8; len as usize];
        tokio::io::AsyncReadExt::read_exact(recv, &mut data).await?;
        Ok(data)
    }

    #[cfg(target_os = "macos")]
    async fn mount_views(&self) -> Vec<MountView> {
        let mut views = Vec::new();
        for spec in self.mounts.list().await {
            views.push(MountView {
                machine: self.machine_view(&spec.machine).await,
                project: spec.project,
                path: spec.mount_point,
                read_only: spec.read_only,
            });
        }
        views
    }

    #[cfg(not(target_os = "macos"))]
    async fn mount_views(&self) -> Vec<MountView> {
        Vec::new()
    }

    pub async fn mount_project(&self, machine: &str, project: &str) -> Result<MountView> {
        let machine = self.resolve_machine(machine)?;
        #[cfg(target_os = "macos")]
        self.mounts.include(&format!("{machine}/{project}"));
        self.mount_project_id(machine, project, false).await
    }

    #[cfg(target_os = "macos")]
    pub(super) async fn mount_project_id(
        &self,
        machine: MachineId,
        project: &str,
        auto: bool,
    ) -> Result<MountView> {
        use crate::projects::mount::MountSpec;
        ensure!(
            machine != self.id(),
            "that project is on this machine already"
        );
        let read_only = self
            .peers
            .read()
            .unwrap()
            .get(&machine)
            .and_then(|p| p.status.as_ref())
            .and_then(|s| s.projects.iter().find(|p| p.name == project))
            .map(|p| p.read_only)
            .unwrap_or(false);
        // The name comes from the other machine; it becomes a folder name here.
        crate::services::validate_label(project)?;
        let view = self.machine_view(&machine).await;
        crate::services::validate_label(&view.slug)?;
        let point = self.config().mounts_dir.join(&view.slug).join(project);
        let spec = MountSpec {
            machine,
            project: project.to_string(),
            mount_point: point.to_string_lossy().into(),
            read_only,
            auto,
        };
        let spec = self
            .mounts
            .mount(spec, self.fs_transport(machine, project))
            .await?;
        Ok(MountView {
            machine: view,
            project: spec.project,
            path: spec.mount_point,
            read_only: spec.read_only,
        })
    }

    #[cfg(not(target_os = "macos"))]
    pub(super) async fn mount_project_id(
        &self,
        _machine: MachineId,
        _project: &str,
        _auto: bool,
    ) -> Result<MountView> {
        bail!("mounting projects is only available on macOS")
    }

    pub async fn unmount_project(&self, machine: &str, project: &str) -> Result<bool> {
        let machine = self.resolve_machine(machine)?;
        #[cfg(target_os = "macos")]
        {
            let removed = self.mounts.unmount(&machine, project).await?;
            // Unmounted on purpose: don't mount it automatically again.
            self.mounts.exclude(&format!("{machine}/{project}"));
            Ok(removed)
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (machine, project);
            bail!("mounting projects is only available on macOS")
        }
    }

    #[cfg(target_os = "macos")]
    fn fs_transport(
        &self,
        machine: MachineId,
        project: &str,
    ) -> Arc<dyn crate::projects::mount::FsTransport> {
        Arc::new(PeerFs {
            node: self.node.clone(),
            machine,
            project: project.to_string(),
        })
    }

    /// Re-mount what was mounted before (after removing crash leftovers).
    #[cfg(target_os = "macos")]
    pub(super) async fn restore_mounts(self: Arc<Self>) {
        self.mounts.clean_stale().await;
        for spec in self.mounts.saved() {
            if !self.is_member(&spec.machine) {
                continue;
            }
            let transport = self.fs_transport(spec.machine, &spec.project);
            if let Err(err) = self.mounts.mount(spec.clone(), transport).await {
                warn!("could not restore mount {}: {err:#}", spec.key());
            }
        }
    }

    #[cfg(not(target_os = "macos"))]
    pub(super) async fn restore_mounts(self: Arc<Self>) {}

    pub(super) async fn shutdown_mounts(&self) {
        #[cfg(target_os = "macos")]
        self.mounts.shutdown().await;
    }
}

/// File operations sent to the machine that owns a project.
#[cfg(target_os = "macos")]
struct PeerFs {
    node: crate::net::Node,
    machine: MachineId,
    project: String,
}

#[cfg(target_os = "macos")]
#[async_trait::async_trait]
impl crate::projects::mount::FsTransport for PeerFs {
    async fn call(&self, op: FsOp, data: Vec<u8>) -> Result<(FsReply, Vec<u8>)> {
        use crate::net::protocol::{Request, Response};
        let request = Request::Fs {
            project: self.project.clone(),
            op,
        };
        let (mut send, mut recv, response) =
            self.node.open_with(self.machine, &request, &data).await?;
        let _ = send.finish();
        let reply = match response {
            Response::Fs(reply) => reply,
            Response::Error { message } => bail!("{message}"),
            other => bail!("unexpected response {other:?}"),
        };
        let mut bytes = Vec::new();
        if let FsReply::Data { len, .. } = &reply {
            ensure!(*len <= MAX_IO, "read too large");
            bytes = vec![0u8; *len as usize];
            tokio::io::AsyncReadExt::read_exact(&mut recv, &mut bytes)
                .await
                .context("reading file data")?;
        }
        Ok((reply, bytes))
    }
}
