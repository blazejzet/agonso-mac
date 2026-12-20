//! Daemon side of models and service discovery: detection, sharing, and the
//! [`ModelDirectory`] the gateway uses to find and dial backends.

use std::{future::Future, pin::Pin, sync::Arc};

use anyhow::{Result, anyhow};

use super::Daemon;
use crate::{
    control::types::{ExposeRequest, ModelsView, ShareModelRequest},
    models::{
        self, DetectedServer, Detection, KnownServer, ServerAccess, deepfellow,
        gateway::{Backend, ModelDirectory},
    },
    services::{ServiceInfo, ServiceProvider, docker::DockerProvider, tunnel::BoxDuplex},
    util::slugify,
};

/// Provider of automatically shared model servers.
pub const MODELS_AUTO_PROVIDER: &str = "models-auto";

type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// The gateway's view of the daemon.
pub(super) struct Directory(pub Arc<Daemon>);

impl ModelDirectory for Directory {
    fn local_slug(&self) -> String {
        slugify(&self.0.config().machine_name)
    }

    fn backends(&self) -> BoxFuture<'_, Vec<Backend>> {
        Box::pin(async move { self.0.model_backends().await })
    }

    fn dial<'a>(&'a self, backend: &'a Backend) -> BoxFuture<'a, Result<BoxDuplex>> {
        Box::pin(async move {
            match backend {
                Backend::Local { port, .. } => {
                    self.0
                        .upstream_keys
                        .connect(std::net::SocketAddr::from(([127, 0, 0, 1], *port)))
                        .await
                }
                Backend::Remote {
                    machine, service, ..
                } => self.0.tunnels.connect(*machine, service).await,
            }
        })
    }
}

impl Daemon {
    fn model_providers(&self, infra: Option<&deepfellow::Install>) -> Vec<KnownServer> {
        let config = self.config();
        let mut providers = if config.builtin_model_servers {
            models::builtin_providers()
        } else {
            Vec::new()
        };
        providers.extend(config.model_servers);
        // DeepFellow Infra where its installation put it.
        if let Some(install) = infra {
            for p in providers.iter_mut().filter(|p| p.id == deepfellow::ID) {
                p.port = install.port;
            }
        }
        providers
    }

    /// Model servers running on this machine, with sharing and Agonso's
    /// access (DeepFellow Local MLX's registration, DeepFellow Infra's key)
    /// filled in.
    async fn detect_model_servers(&self) -> Vec<Detection> {
        let access = &self.model_access;
        let infra = deepfellow::find_user_install();
        let infra_key = |port: u16| {
            infra
                .as_ref()
                .filter(|i| i.port == port)
                .and_then(|i| i.api_key.clone())
        };
        let mut detections = models::detect(&self.model_providers(infra.as_ref()), |port| {
            access.key_for_port(port).or_else(|| infra_key(port))
        })
        .await;
        for d in &mut detections {
            if d.server.id == deepfellow::ID && d.server.name == deepfellow::NAME {
                let key = infra_key(d.server.port);
                access.use_installation_key(&d.server.id, d.server.port, key.as_deref());
                d.server.access = Some(self.infra_access(d, infra.as_ref(), key.is_some()));
            }
        }
        for d in &mut detections {
            let server = &mut d.server;
            server.shared = self
                .services
                .get(&server.id)
                .is_some_and(|s| s.port == server.port);
            if server.local_mlx_version.is_some() {
                let mut view = access.view(&server.id);
                view.key_required |= d.unauthorized;
                server.access = Some(view);
            }
        }
        detections
    }

    /// Where Agonso's key for DeepFellow Infra stands.
    fn infra_access(
        &self,
        d: &Detection,
        install: Option<&deepfellow::Install>,
        installation_key: bool,
    ) -> ServerAccess {
        let own = self.model_access.has_own_key(&d.server.id);
        let set_it = format!("set it with `agonso models key {} <key>`", d.server.id);
        let (state, message) = match (d.unauthorized, own, installation_key) {
            (false, true, _) => ("approved", None),
            (false, false, true) => (
                "approved",
                install.map(|i| format!("key from {}", i.dir.display())),
            ),
            (false, false, false) => ("none", None),
            (true, true, _) => (
                "revoked",
                Some(format!("it refuses the key Agonso was given; {set_it}")),
            ),
            (true, false, true) => (
                "revoked",
                Some(format!("it refuses the key of its installation; {set_it}")),
            ),
            (true, false, false) => (
                "none",
                Some(format!("Agonso doesn't know its API key; {set_it}")),
            ),
        };
        ServerAccess {
            state: state.into(),
            key_required: d.unauthorized,
            message,
        }
    }

    /// Give Agonso the API key of a model server on this machine (DeepFellow
    /// Infra), or drop it (`None`). It stays on this machine.
    pub async fn set_model_server_key(
        &self,
        server: &str,
        key: Option<String>,
    ) -> Result<ServerAccess> {
        let key = key.map(|k| k.trim().to_string()).filter(|k| !k.is_empty());
        let port = match self
            .detected_model_servers()
            .await
            .into_iter()
            .find(|s| s.id == server)
        {
            Some(found) => found.port,
            None => self
                .model_providers(deepfellow::find_user_install().as_ref())
                .into_iter()
                .find(|p| p.id == server)
                .map(|p| p.port)
                .ok_or_else(|| anyhow!("no model server '{server}' is known on this machine"))?,
        };
        Ok(self.model_access.set_key(server, port, key))
    }

    /// Model servers running on this machine (marked `shared` when exposed).
    pub async fn detected_model_servers(&self) -> Vec<DetectedServer> {
        self.detect_model_servers()
            .await
            .into_iter()
            .map(|d| d.server)
            .collect()
    }

    /// Ask a local model server (DeepFellow Local MLX) for an API key now.
    pub async fn register_model_server(&self, server: &str) -> Result<ServerAccess> {
        let found = self
            .detected_model_servers()
            .await
            .into_iter()
            .find(|s| s.id == server)
            .ok_or_else(|| anyhow!("model server '{server}' is not running on this machine"))?;
        if found.local_mlx_version.is_none() {
            return Err(anyhow!(
                "{} does not hand out keys; only DeepFellow Local MLX does",
                found.name
            ));
        }
        self.model_access
            .register(&found.id, found.port, &self.config().machine_name)
            .await
    }

    /// Forget Agonso's key for a local model server.
    pub fn forget_model_server_key(&self, server: &str) -> Result<ServerAccess> {
        self.model_access.forget(server)
    }

    async fn model_backends(&self) -> Vec<Backend> {
        let mut backends: Vec<Backend> = self
            .detected_model_servers()
            .await
            .into_iter()
            .map(|s| Backend::Local {
                port: s.port,
                label: s.name,
            })
            .collect();
        let peers: Vec<_> = self
            .peers
            .read()
            .unwrap()
            .iter()
            .filter(|(id, p)| p.online && self.is_member(id))
            .filter_map(|(id, p)| p.status.clone().map(|s| (*id, s)))
            .collect();
        for (id, status) in peers {
            for service in status
                .services
                .into_iter()
                .filter(|s| s.protocol == "openai")
            {
                backends.push(Backend::Remote {
                    machine: id,
                    // The name from the circle log (unique, set by the controller's
                    // log), not the one the machine reports about itself.
                    machine_slug: slugify(&self.machine_name(&id)),
                    service: service.name,
                });
            }
        }
        backends
    }

    pub async fn models_view(&self) -> ModelsView {
        let port = self.config().models_port;
        let models = match self.gateway.get() {
            Some(gateway) => gateway.routes().await,
            None => Vec::new(),
        };
        ModelsView {
            gateway_url: (port != 0).then(|| format!("http://127.0.0.1:{port}/v1")),
            servers: self.detected_model_servers().await,
            models,
        }
    }

    /// The automation loop's model step: with `auto_share_models`, every
    /// running model server is shared with the circle (provider
    /// [`MODELS_AUTO_PROVIDER`]) except the ones the user stopped sharing;
    /// a server that stops running stops being shared.
    pub(super) async fn sync_models(&self) {
        let config = self.config();
        let detections = self.detect_model_servers().await;
        self.model_access
            .sync(&detections, &config.machine_name)
            .await;
        let mut desired = Vec::new();
        if config.auto_share_models {
            let taken: Vec<String> = self
                .services
                .list()
                .into_iter()
                .filter(|s| s.provider != MODELS_AUTO_PROVIDER)
                .map(|s| s.name)
                .collect();
            for server in detections.into_iter().map(|d| d.server) {
                if taken.contains(&server.id) || config.models_not_shared.contains(&server.id) {
                    continue;
                }
                desired.push(ServiceInfo {
                    name: server.id.clone(),
                    host: "127.0.0.1".into(),
                    port: server.port,
                    visibility: crate::services::Visibility::Circle,
                    provider: MODELS_AUTO_PROVIDER.into(),
                    protocol: "openai".into(),
                    description: Some(format!("{} ({} models)", server.name, server.models.len())),
                });
            }
        }
        match self.services.sync_provider(MODELS_AUTO_PROVIDER, desired) {
            Ok(true) => tracing::info!("updated automatically shared model servers"),
            Ok(false) => {}
            Err(err) => tracing::warn!("could not share model servers: {err:#}"),
        }
    }

    /// Remember (or forget) that the user doesn't want `server` shared.
    fn set_model_excluded(&self, server: &str, excluded: bool) -> Result<()> {
        let mut list = self.config().models_not_shared;
        let before = list.clone();
        list.retain(|s| s != server);
        if excluded {
            list.push(server.to_string());
        }
        if list != before {
            let mut other = serde_json::Map::new();
            other.insert("models_not_shared".into(), serde_json::json!(list));
            self.patch_config(crate::control::types::ConfigPatch {
                other: Some(other),
                ..Default::default()
            })?;
        }
        Ok(())
    }

    /// Stop sharing a model server; it isn't shared again automatically.
    pub async fn unshare_model(&self, server: &str) -> Result<bool> {
        let is_model = self
            .services
            .get(server)
            .is_some_and(|s| s.protocol == "openai")
            || self
                .detected_model_servers()
                .await
                .iter()
                .any(|s| s.id == server);
        if is_model {
            self.set_model_excluded(server, true)?;
        }
        self.unexpose(server)
    }

    /// Share a local model server with the circle (as an `openai` service).
    pub async fn share_model(&self, request: ShareModelRequest) -> Result<ServiceInfo> {
        let server = self
            .detected_model_servers()
            .await
            .into_iter()
            .find(|s| s.id == request.server)
            .ok_or_else(|| {
                anyhow!(
                    "model server '{}' is not running on this machine",
                    request.server
                )
            })?;
        self.set_model_excluded(&server.id, false)?;
        // Shared by hand now (maybe with chosen machines): replaces the automatic one.
        let _ = self.services.sync_provider(
            MODELS_AUTO_PROVIDER,
            self.services
                .list()
                .into_iter()
                .filter(|s| s.provider == MODELS_AUTO_PROVIDER && s.name != server.id)
                .collect(),
        );
        self.expose(ExposeRequest {
            name: server.id.clone(),
            port: server.port,
            host: None,
            protocol: Some("openai".into()),
            description: Some(format!("{} ({} models)", server.name, server.models.len())),
            allow: request.allow,
        })
    }

    /// Services worth exposing that are not exposed yet (Docker containers,
    /// running model servers). Suggestions only.
    pub async fn service_candidates(&self) -> Vec<ServiceInfo> {
        let docker = tokio::task::spawn_blocking(|| {
            DockerProvider::new(crate::util::find_container_engine("docker")).discover()
        })
        .await
        .ok()
        .and_then(|r| r.ok())
        .unwrap_or_default();
        let mut candidates = docker;
        for server in self.detected_model_servers().await {
            candidates.push(ServiceInfo {
                name: server.id.clone(),
                host: "127.0.0.1".into(),
                port: server.port,
                visibility: crate::services::Visibility::Circle,
                provider: server.id.clone(),
                protocol: "openai".into(),
                description: Some(format!("{} ({} models)", server.name, server.models.len())),
            });
        }
        let exposed = self.services.list();
        candidates.retain(|c| !exposed.iter().any(|e| e.name == c.name || e.port == c.port));
        candidates
    }
}
