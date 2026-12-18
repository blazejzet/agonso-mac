//! Models: every model server in the circle under one OpenAI-compatible
//! address on every machine (`http://127.0.0.1:7781/v1`).
//!
//! * [`ModelProvider`] — a kind of local model server (DeepFellow Infra, LM
//!   Studio, Ollama, MLX, or any configured OpenAI-compatible endpoint).
//!   Agonso forwards servers that are already running; it never launches models.
//! * [`deepfellow`] — DeepFellow Infra, the base inference server: looked
//!   for first, preferred when a model runs in several places on a machine,
//!   and reached with the API key of its installation.
//! * Sharing a local server with the circle is explicit: it becomes a service
//!   with protocol `openai` (security principle 2).
//! * [`gateway`] — the local OpenAI-compatible endpoint that aggregates
//!   `/v1/models` across the circle and routes each request by its `model`.
//! * [`local_mlx`] — registering with DeepFellow Local MLX for an API key;
//!   [`access`] keeps the keys and requests.

pub mod access;
pub mod deepfellow;
pub mod gateway;
pub mod local_mlx;

use std::time::Duration;

use serde::{Deserialize, Serialize};

/// A kind of OpenAI-compatible model server that may run on a machine.
pub trait ModelProvider: Send + Sync {
    /// Stable id, also used as the service name when shared (`lmstudio`).
    fn id(&self) -> &str;
    fn name(&self) -> &str;
    /// Port the server listens on by default.
    fn port(&self) -> u16;
}

/// A provider described by data (built-ins and user configuration).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct KnownServer {
    pub id: String,
    pub name: String,
    pub port: u16,
}

impl ModelProvider for KnownServer {
    fn id(&self) -> &str {
        &self.id
    }
    fn name(&self) -> &str {
        &self.name
    }
    fn port(&self) -> u16 {
        self.port
    }
}

/// Model servers probed by default, DeepFellow Infra first (its port from its
/// installation, see [`deepfellow::find_install`]). Others are added through
/// `model_servers` in the configuration.
pub fn builtin_providers() -> Vec<KnownServer> {
    let known = |id: &str, name: &str, port| KnownServer {
        id: id.into(),
        name: name.into(),
        port,
    };
    vec![
        known(deepfellow::ID, deepfellow::NAME, deepfellow::DEFAULT_PORT),
        known("lmstudio", "LM Studio", 1234),
        known("ollama", "Ollama", 11434),
        known("mlx", "MLX (mlx_lm.server)", 8080),
    ]
}

/// Shown name of a server identified as DeepFellow Local MLX.
pub const LOCAL_MLX_NAME: &str = "DeepFellow Local MLX";

/// A model server found running on this machine.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DetectedServer {
    pub id: String,
    pub name: String,
    pub port: u16,
    pub models: Vec<String>,
    /// Whether it is currently shared with the circle as a service.
    pub shared: bool,
    /// local-mlx's version when the server is DeepFellow Local MLX.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_mlx_version: Option<String>,
    /// Agonso's registration with the server (DeepFellow Local MLX only).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub access: Option<ServerAccess>,
}

/// Where Agonso's own API key for a model server stands.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerAccess {
    /// `none` (never asked), `pending` (waiting for the user), `approved`
    /// (Agonso has a key), `denied`, `expired` (nobody answered in time) or
    /// `revoked` (the server stopped accepting the key).
    pub state: String,
    /// The server refuses requests without a key (its access mode).
    #[serde(default)]
    pub key_required: bool,
    /// The user's note on a denial, or the last error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// What `GET /v1/models` answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Probe {
    Models(Vec<String>),
    /// 401: the server wants a (valid) API key.
    Unauthorized,
}

/// Probe `http://127.0.0.1:<port>/v1/models` (with `key` if given); `None`
/// if nothing OpenAI-compatible answers.
pub async fn probe(port: u16, key: Option<&str>) -> Option<Probe> {
    crate::util::install_crypto_provider();
    let client = reqwest::Client::builder()
        .timeout(Duration::from_millis(1500))
        .build()
        .ok()?;
    let mut request = client.get(format!("http://127.0.0.1:{port}/v1/models"));
    if let Some(key) = key {
        request = request.bearer_auth(key);
    }
    let response = request.send().await.ok()?;
    if response.status() == reqwest::StatusCode::UNAUTHORIZED {
        return Some(Probe::Unauthorized);
    }
    if !response.status().is_success() {
        return None;
    }
    let body: serde_json::Value = response.json().await.ok()?;
    let data = body.get("data")?.as_array()?;
    Some(Probe::Models(
        data.iter()
            .filter_map(|m| m.get("id")?.as_str().map(str::to_string))
            .collect(),
    ))
}

/// A server found by [`detect`], before the daemon adds sharing and access.
#[derive(Debug, Clone)]
pub struct Detection {
    pub server: DetectedServer,
    /// `/v1/models` answered 401 (with Agonso's key, if it has one).
    pub unauthorized: bool,
}

/// Detect which providers are running locally. `key_for(port)` is Agonso's
/// key for that port, if any. A server that wants a key is only listed when
/// it is DeepFellow Local MLX (Agonso can ask it for one) or DeepFellow Infra
/// (its key can be set).
pub async fn detect(
    providers: &[KnownServer],
    key_for: impl Fn(u16) -> Option<String>,
) -> Vec<Detection> {
    let probes = providers.iter().map(|p| {
        let key = key_for(p.port);
        async move {
            let infra = async {
                p.id == deepfellow::ID && deepfellow::identify(p.port).await
            };
            let (probe, version, infra) = tokio::join!(
                probe(p.port, key.as_deref()),
                local_mlx::identify(p.port),
                infra
            );
            let (models, unauthorized) = match probe? {
                Probe::Models(models) => (models, false),
                Probe::Unauthorized if version.is_some() || infra => (Vec::new(), true),
                Probe::Unauthorized => return None,
            };
            Some(Detection {
                server: DetectedServer {
                    id: p.id.clone(),
                    name: if version.is_some() {
                        LOCAL_MLX_NAME.into()
                    } else {
                        p.name.clone()
                    },
                    port: p.port,
                    models,
                    shared: false,
                    local_mlx_version: version,
                    access: None,
                },
                unauthorized,
            })
        }
    });
    futures_util::future::join_all(probes)
        .await
        .into_iter()
        .flatten()
        .collect()
}
