//! Agonso's API keys for local model servers, and the access requests that
//! get them (DeepFellow Local MLX). A key can also be given by hand (`agonso
//! models key <server> <key>`, DeepFellow Infra), or come from the server's
//! own installation (DeepFellow Infra, never stored here).
//!
//! * On first sight of a DeepFellow Local MLX server Agonso asks it for access
//!   once. The user approves in the local-mlx menu bar app; the key is stored
//!   in `model-access.json` (0600, never shared with other machines).
//! * A denied request is not repeated, nor is one nobody answered (unless the
//!   server refuses requests without a key). `agonso models register <server>`
//!   asks again.
//! * Requests to the server then carry the key, from this Mac and from the
//!   circle ([`UpstreamKeys`]); without one, callers' own credentials are
//!   stripped so a placeholder key isn't refused as invalid.

use std::{
    collections::{BTreeMap, HashSet},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::Duration,
};

use anyhow::{Result, anyhow};
use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};

use super::{
    Detection, ServerAccess,
    local_mlx::{self, Decision, PendingRequest},
};
use crate::{
    services::keyed::{Credential, UpstreamKeys},
    util::{now_secs, read_json},
};

/// Write `value` as JSON readable only by this user, atomically: the file
/// holds API keys, so it is never world-readable, not even briefly.
fn write_private_json<T: Serialize>(path: &std::path::Path, value: &T) -> Result<()> {
    use std::io::Write;
    #[cfg(unix)]
    use std::os::unix::fs::OpenOptionsExt;
    let bytes = serde_json::to_vec_pretty(value)?;
    let tmp = path.with_extension(format!("json.tmp-{}", std::process::id()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = options.open(&tmp)?;
    file.write_all(&bytes)?;
    file.sync_all()?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// Give up on a request nobody answered after this long (local-mlx keeps
/// them for 24 hours).
const PENDING_MAX_AGE_S: u64 = 25 * 3600;
/// Wait between polls while the server can't be reached.
const RETRY: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Entry {
    port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    client_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending: Option<PendingRequest>,
    /// How the last request ended without a key: `denied`, `expired`,
    /// `revoked` or `forgotten`. Decides whether Agonso asks on its own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    outcome: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    message: Option<String>,
    /// The server refused requests without a key last time it was seen.
    #[serde(default)]
    key_required: bool,
}

impl Entry {
    fn view(&self) -> ServerAccess {
        let state = if self.key.is_some() {
            "approved"
        } else if self.pending.is_some() {
            "pending"
        } else {
            match self.outcome.as_deref() {
                None | Some("forgotten") => "none",
                Some(other) => other,
            }
        };
        ServerAccess {
            state: state.into(),
            key_required: self.key_required,
            message: self.message.clone(),
        }
    }

    /// Whether Agonso may send an access request without being told to.
    fn may_ask_unprompted(&self) -> bool {
        self.key.is_none()
            && self.pending.is_none()
            && match self.outcome.as_deref() {
                None => true,
                Some("expired") => self.key_required,
                Some(_) => false,
            }
    }
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct Stored {
    #[serde(default)]
    servers: BTreeMap<String, Entry>,
}

pub struct ModelAccess {
    path: PathBuf,
    state: Mutex<Stored>,
    keys: UpstreamKeys,
    /// Request ids being polled.
    polling: Mutex<HashSet<String>>,
}

impl ModelAccess {
    pub fn load(path: PathBuf, keys: UpstreamKeys) -> Result<Arc<Self>> {
        let state: Stored = read_json(&path)?.unwrap_or_default();
        for entry in state.servers.values() {
            if let Some(key) = &entry.key {
                keys.set(entry.port, Some(Credential::Bearer(key.clone())));
            }
        }
        Ok(Arc::new(Self {
            path,
            state: Mutex::new(state),
            keys,
            polling: Mutex::new(HashSet::new()),
        }))
    }

    /// Agonso's key for a local port.
    pub fn key_for_port(&self, port: u16) -> Option<String> {
        let state = self.state.lock().unwrap();
        state
            .servers
            .values()
            .find(|e| e.port == port)
            .and_then(|e| e.key.clone())
    }

    /// Registration state of `server` (DeepFellow Local MLX only).
    pub fn view(&self, server: &str) -> ServerAccess {
        let state = self.state.lock().unwrap();
        state
            .servers
            .get(server)
            .map(Entry::view)
            .unwrap_or_else(|| ServerAccess {
                state: "none".into(),
                ..Default::default()
            })
    }

    fn update<T>(&self, server: &str, f: impl FnOnce(&mut Entry) -> T) -> T {
        let mut state = self.state.lock().unwrap();
        let before = state.servers.get(server).cloned();
        let entry = state.servers.entry(server.to_string()).or_default();
        let result = f(entry);
        let credential = match &entry.key {
            Some(key) => Credential::Bearer(key.clone()),
            None => Credential::Strip,
        };
        self.keys.set(entry.port, Some(credential));
        if before.as_ref() != Some(&*entry)
            && let Err(err) = write_private_json(&self.path, &*state)
        {
            warn!("could not save model server keys: {err:#}");
        }
        result
    }

    /// The automation step: keep up with the DeepFellow Local MLX servers
    /// found running. Asks for access when allowed to, and polls requests.
    pub async fn sync(self: &Arc<Self>, detections: &[Detection], machine_name: &str) {
        for d in detections {
            let server = &d.server;
            if server.local_mlx_version.is_none() {
                // Something else on that port now: no credentials for it.
                if self.keys.get(server.port) == Some(Credential::Strip) {
                    self.keys.set(server.port, None);
                }
                continue;
            }
            let port = server.port;
            let (ask, pending) = self.update(&server.id, |e| {
                e.port = port;
                e.key_required = d.unauthorized && e.key.is_none();
                if d.unauthorized && e.key.is_some() {
                    info!("{} stopped accepting Agonso's key", server.name);
                    e.key = None;
                    e.client_id = None;
                    e.outcome = Some("revoked".into());
                    e.message = None;
                    e.key_required = true;
                }
                if let Some(p) = &e.pending
                    && now_secs().saturating_sub(p.created_at) > PENDING_MAX_AGE_S
                {
                    e.pending = None;
                    e.outcome = Some("expired".into());
                }
                (e.may_ask_unprompted(), e.pending.clone())
            });
            if ask {
                if let Err(err) = self.request(&server.id, port, machine_name).await {
                    debug!("asking {} for access: {err:#}", server.name);
                }
            } else if let Some(pending) = pending {
                self.ensure_polling(&server.id, port, pending);
            }
        }
    }

    /// Ask `server` for access now (the user asked for it). Returns the new state.
    pub async fn register(
        self: &Arc<Self>,
        server: &str,
        port: u16,
        machine_name: &str,
    ) -> Result<ServerAccess> {
        let (has_key, pending) = self.update(server, |e| {
            e.port = port;
            (e.key.is_some(), e.pending.clone())
        });
        if has_key {
            return Ok(self.view(server));
        }
        match pending {
            Some(pending) => self.ensure_polling(server, port, pending),
            None => self.request(server, port, machine_name).await?,
        }
        Ok(self.view(server))
    }

    /// Use `key` for `server` on `port` from now on (the user gave it); `None`
    /// drops it. Stored like the keys Local MLX hands out.
    pub fn set_key(&self, server: &str, port: u16, key: Option<String>) -> ServerAccess {
        let clear = key.is_none();
        self.update(server, |e| {
            e.port = port;
            e.key = key;
            e.pending = None;
            e.client_id = None;
            e.outcome = clear.then(|| "forgotten".into());
            e.message = None;
            e.key_required = false;
        });
        if clear {
            // Callers' own credentials pass again.
            self.keys.set(port, None);
        }
        self.view(server)
    }

    /// The key `server`'s installation on this machine holds (DeepFellow
    /// Infra), used unless the user gave one. Kept in memory only.
    pub fn use_installation_key(&self, server: &str, port: u16, key: Option<&str>) {
        let own = self
            .state
            .lock()
            .unwrap()
            .servers
            .get(server)
            .is_some_and(|e| e.key.is_some());
        if own {
            return;
        }
        match key {
            Some(key) => self
                .keys
                .set(port, Some(Credential::Bearer(key.to_string()))),
            None => {
                if matches!(self.keys.get(port), Some(Credential::Bearer(_))) {
                    self.keys.set(port, None);
                }
            }
        }
    }

    /// Whether the user gave (or Local MLX handed out) a key for `server`.
    pub fn has_own_key(&self, server: &str) -> bool {
        self.state
            .lock()
            .unwrap()
            .servers
            .get(server)
            .is_some_and(|e| e.key.is_some())
    }

    /// Drop the stored key (and any pending request). The server keeps its
    /// entry for Agonso until the user removes it there.
    pub fn forget(&self, server: &str) -> Result<ServerAccess> {
        let known = self.state.lock().unwrap().servers.contains_key(server);
        if !known {
            return Err(anyhow!("Agonso has no key or request for '{server}'"));
        }
        self.update(server, |e| {
            e.key = None;
            e.client_id = None;
            e.pending = None;
            e.outcome = Some("forgotten".into());
            e.message = None;
        });
        Ok(self.view(server))
    }

    async fn request(self: &Arc<Self>, server: &str, port: u16, machine_name: &str) -> Result<()> {
        match local_mlx::request_access(port, machine_name, None).await {
            Ok(pending) => {
                info!("asked {server} on :{port} for access; waiting for the user");
                self.update(server, |e| {
                    e.pending = Some(pending.clone());
                    e.outcome = None;
                    e.message = None;
                });
                self.ensure_polling(server, port, pending);
                Ok(())
            }
            Err(err) => {
                let message = format!("{err:#}");
                self.update(server, |e| e.message = Some(message));
                Err(err)
            }
        }
    }

    fn ensure_polling(self: &Arc<Self>, server: &str, port: u16, pending: PendingRequest) {
        if !self.polling.lock().unwrap().insert(pending.id.clone()) {
            return;
        }
        let me = self.clone();
        let server = server.to_string();
        tokio::spawn(async move {
            me.poll_until_decided(&server, port, &pending).await;
            me.polling.lock().unwrap().remove(&pending.id);
        });
    }

    async fn poll_until_decided(&self, server: &str, port: u16, pending: &PendingRequest) {
        loop {
            let current = self
                .state
                .lock()
                .unwrap()
                .servers
                .get(server)
                .and_then(|e| {
                    e.pending
                        .as_ref()
                        .filter(|p| p.id == pending.id)
                        .map(|_| ())
                });
            if current.is_none() {
                return;
            }
            match local_mlx::poll(port, pending, local_mlx::POLL_WAIT_S).await {
                Ok(Decision::Pending) => {}
                Ok(Decision::Approved { key, client_id }) => {
                    let got_key = self.update(server, |e| {
                        e.pending = None;
                        if key.is_some() {
                            e.key = key;
                            e.client_id = client_id;
                        }
                        e.outcome = if e.key.is_some() {
                            None
                        } else {
                            Some("expired".into())
                        };
                        e.message = e
                            .key
                            .is_none()
                            .then(|| "approved, but the server sent no key; ask again".into());
                        e.key_required = false;
                        e.key.is_some()
                    });
                    if got_key {
                        info!("{server} on :{port} approved Agonso; key stored");
                    }
                    return;
                }
                Ok(Decision::Denied { message }) => {
                    info!("{server} on :{port} denied Agonso access");
                    self.update(server, |e| {
                        e.pending = None;
                        e.outcome = Some("denied".into());
                        e.message = message;
                    });
                    return;
                }
                Ok(Decision::Expired) => {
                    self.update(server, |e| {
                        e.pending = None;
                        e.outcome = Some("expired".into());
                    });
                    return;
                }
                Err(err) => {
                    debug!("polling {server} for access: {err:#}");
                    tokio::time::sleep(RETRY).await;
                    let too_old = now_secs().saturating_sub(pending.created_at) > PENDING_MAX_AGE_S;
                    if too_old {
                        self.update(server, |e| {
                            e.pending = None;
                            e.outcome = Some("expired".into());
                        });
                        return;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::{
        Json, Router,
        http::{HeaderMap, StatusCode},
        routing::{get, post},
    };
    use serde_json::json;

    use super::*;
    use crate::models::{KnownServer, detect};

    /// A local-mlx in `all` mode: a key is needed for `/v1/models`; the
    /// second poll of an access request is approved.
    async fn stub_local_mlx() -> u16 {
        let polls = Arc::new(AtomicUsize::new(0));
        let app = Router::new()
            .route(
                "/api/version",
                get(|| async { Json(json!({"version": "0.13.0", "local_mlx_version": "0.3.1"})) }),
            )
            .route(
                "/v1/models",
                get(|headers: HeaderMap| async move {
                    let auth = headers.get("authorization").and_then(|v| v.to_str().ok());
                    if auth == Some("Bearer lmx_test") {
                        (StatusCode::OK, Json(json!({"data": [{"id": "qwen3:8b"}]})))
                    } else {
                        (
                            StatusCode::UNAUTHORIZED,
                            Json(json!({"error": {"message": "key"}})),
                        )
                    }
                }),
            )
            .route(
                "/v1/access/request",
                post(|Json(body): Json<serde_json::Value>| async move {
                    assert_eq!(body["app"]["id"], local_mlx::APP_ID);
                    assert_eq!(body["models"], json!([]));
                    (
                        StatusCode::ACCEPTED,
                        Json(json!({"id": "req_1", "poll_token": "pt", "status": "pending"})),
                    )
                }),
            )
            .route(
                "/v1/access/requests/req_1",
                get(move |headers: HeaderMap| {
                    let polls = polls.clone();
                    async move {
                        assert_eq!(headers["authorization"], "Bearer pt");
                        if polls.fetch_add(1, Ordering::SeqCst) == 0 {
                            Json(json!({"id": "req_1", "status": "pending"}))
                        } else {
                            Json(
                                json!({"id": "req_1", "status": "approved", "api_key": "lmx_test",
                                        "client": {"id": "cl_1"}}),
                            )
                        }
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
        port
    }

    #[tokio::test]
    async fn registers_and_uses_the_key() {
        let port = stub_local_mlx().await;
        let dir = tempfile::tempdir().unwrap();
        let keys = UpstreamKeys::default();
        let access = ModelAccess::load(dir.path().join("model-access.json"), keys.clone()).unwrap();
        let providers = vec![KnownServer {
            id: "mlx".into(),
            name: "MLX".into(),
            port,
        }];

        let found = detect(&providers, |p| access.key_for_port(p)).await;
        assert_eq!(
            found.len(),
            1,
            "a local-mlx that wants a key is still listed"
        );
        assert!(found[0].unauthorized);
        assert_eq!(found[0].server.name, crate::models::LOCAL_MLX_NAME);

        access.sync(&found, "Test Mac").await;
        assert_eq!(access.view("mlx").state, "pending");
        assert_eq!(keys.get(port), Some(Credential::Strip));
        for _ in 0..50 {
            if access.key_for_port(port).is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        assert_eq!(access.key_for_port(port).as_deref(), Some("lmx_test"));
        assert_eq!(access.view("mlx").state, "approved");
        assert_eq!(keys.get(port), Some(Credential::Bearer("lmx_test".into())));

        let found = detect(&providers, |p| access.key_for_port(p)).await;
        assert_eq!(found[0].server.models, vec!["qwen3:8b".to_string()]);
        assert!(!found[0].unauthorized);

        // The key survives a restart and is applied to the port again.
        let keys2 = UpstreamKeys::default();
        let again = ModelAccess::load(dir.path().join("model-access.json"), keys2.clone()).unwrap();
        assert_eq!(again.key_for_port(port).as_deref(), Some("lmx_test"));
        assert_eq!(keys2.get(port), Some(Credential::Bearer("lmx_test".into())));

        // Forgetting doesn't ask again on its own.
        again.forget("mlx").unwrap();
        let found = detect(&providers, |p| again.key_for_port(p)).await;
        again.sync(&found, "Test Mac").await;
        assert_eq!(again.view("mlx").state, "none");
        assert_eq!(keys2.get(port), Some(Credential::Strip));
    }

    fn entry(outcome: Option<&str>, key_required: bool) -> Entry {
        Entry {
            port: 8080,
            outcome: outcome.map(str::to_string),
            key_required,
            ..Default::default()
        }
    }

    #[test]
    fn asks_on_its_own_only_when_it_should() {
        assert!(entry(None, false).may_ask_unprompted());
        assert!(!entry(Some("denied"), true).may_ask_unprompted());
        assert!(!entry(Some("revoked"), true).may_ask_unprompted());
        assert!(!entry(Some("forgotten"), true).may_ask_unprompted());
        assert!(!entry(Some("expired"), false).may_ask_unprompted());
        assert!(entry(Some("expired"), true).may_ask_unprompted());
        let mut with_key = entry(None, false);
        with_key.key = Some("lmx_x".into());
        assert!(!with_key.may_ask_unprompted());
        assert_eq!(with_key.view().state, "approved");
        assert_eq!(entry(Some("forgotten"), false).view().state, "none");
    }
}
