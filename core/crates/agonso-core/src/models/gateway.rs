//! The local OpenAI-compatible gateway.
//!
//! * `GET /v1/models` lists models from every reachable backend. Each model is
//!   listed under its own id and under an explicit alias `<machine>/<id>`.
//! * Every other request is routed by the JSON body's `model` field. Bodies
//!   and responses are streamed through unchanged (SSE works), except that an
//!   alias is rewritten to the backend's real model id.
//!
//! Backends are local model servers (dialed directly) and model servers that
//! other machines share with this one (dialed through the circle tunnel).

use std::{
    collections::BTreeMap,
    future::Future,
    pin::Pin,
    sync::Arc,
    time::{Duration, Instant},
};

use anyhow::{Result, anyhow, bail};
use axum::{
    Json, Router,
    body::{Body, Bytes, to_bytes},
    extract::{Request, State},
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use http_body_util::{BodyExt, Full};
use hyper_util::rt::TokioIo;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::{net::TcpListener, sync::Mutex};
use tracing::{debug, info};

use crate::{MachineId, services::tunnel::BoxDuplex};

/// Where a model server can be reached.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Backend {
    /// A server on this machine.
    Local { port: u16, label: String },
    /// A server another machine shares as an `openai` service.
    Remote {
        machine: MachineId,
        machine_slug: String,
        service: String,
    },
}

impl Backend {
    fn machine_slug<'a>(&'a self, local_slug: &'a str) -> &'a str {
        match self {
            Backend::Local { .. } => local_slug,
            Backend::Remote { machine_slug, .. } => machine_slug,
        }
    }

    pub fn describe(&self) -> String {
        match self {
            Backend::Local { label, port } => format!("{label} on this machine (:{port})"),
            Backend::Remote {
                machine_slug,
                service,
                ..
            } => format!("{service} on {machine_slug}"),
        }
    }
}

/// A model and where it is served.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelRoute {
    pub id: String,
    pub alias: String,
    pub machine: String,
    pub backend: Backend,
}

type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// What the gateway needs from the rest of the system.
pub trait ModelDirectory: Send + Sync + 'static {
    /// Slug of this machine (for aliases).
    fn local_slug(&self) -> String;
    /// All backends currently reachable.
    fn backends(&self) -> BoxFuture<'_, Vec<Backend>>;
    /// Open a byte stream to a backend.
    fn dial<'a>(&'a self, backend: &'a Backend) -> BoxFuture<'a, Result<BoxDuplex>>;
}

const ROUTE_TTL: Duration = Duration::from_secs(10);
const MAX_BODY: usize = 64 * 1024 * 1024;

pub struct Gateway {
    directory: Arc<dyn ModelDirectory>,
    routes: Mutex<Option<(Instant, Vec<ModelRoute>)>>,
}

impl Gateway {
    pub fn new(directory: Arc<dyn ModelDirectory>) -> Arc<Self> {
        Arc::new(Self {
            directory,
            routes: Mutex::new(None),
        })
    }

    /// Current model routes (cached briefly).
    pub async fn routes(&self) -> Vec<ModelRoute> {
        let mut cache = self.routes.lock().await;
        if let Some((at, routes)) = cache.as_ref()
            && at.elapsed() < ROUTE_TTL
        {
            return routes.clone();
        }
        let local_slug = self.directory.local_slug();
        let backends = self.directory.backends().await;
        let lists =
            futures_util::future::join_all(backends.iter().map(|b| self.list_models(b))).await;
        let slugs: Vec<String> = backends
            .iter()
            .map(|b| format!("{}/", b.machine_slug(&local_slug)))
            .collect();
        let mut routes = Vec::new();
        for (backend, models) in backends.iter().zip(lists) {
            match models {
                Ok(models) => {
                    for id in models {
                        // Ids go into requests, lists and agent context. One that
                        // reads like another machine's `<machine>/<model>` would
                        // take that machine's requests when it is away.
                        if !plain_model_id(&id) || slugs.iter().any(|s| id.starts_with(s.as_str()))
                        {
                            debug!("ignoring model id {id:?} on {}", backend.describe());
                            continue;
                        }
                        let machine = backend.machine_slug(&local_slug).to_string();
                        routes.push(ModelRoute {
                            alias: format!("{machine}/{id}"),
                            id,
                            machine,
                            backend: backend.clone(),
                        });
                    }
                }
                Err(err) => debug!("listing models on {}: {err:#}", backend.describe()),
            }
        }
        *cache = Some((Instant::now(), routes.clone()));
        routes
    }

    async fn list_models(&self, backend: &Backend) -> Result<Vec<String>> {
        let request = hyper::Request::get("/v1/models")
            .header(header::HOST, "127.0.0.1")
            .body(Full::new(Bytes::new()))?;
        let response =
            tokio::time::timeout(Duration::from_secs(4), self.send(backend, request)).await??;
        if !response.status().is_success() {
            bail!("HTTP {}", response.status());
        }
        // A list of models is small; a server that sends more is not listed.
        let body = http_body_util::Limited::new(response.into_body(), 4 * 1024 * 1024)
            .collect()
            .await
            .map_err(|err| anyhow::anyhow!("reading the list of models: {err}"))?
            .to_bytes();
        let value: Value = serde_json::from_slice(&body)?;
        Ok(value
            .get("data")
            .and_then(|d| d.as_array())
            .map(|data| {
                data.iter()
                    .filter_map(|m| m.get("id")?.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default())
    }

    async fn send(
        &self,
        backend: &Backend,
        request: hyper::Request<Full<Bytes>>,
    ) -> Result<hyper::Response<hyper::body::Incoming>> {
        let stream = self.directory.dial(backend).await?;
        let (mut sender, connection) =
            hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
        tokio::spawn(async move {
            let _ = connection.await;
        });
        Ok(sender.send_request(request).await?)
    }

    /// Pick a backend for `model` (exact id, preferring this machine, or an alias).
    async fn route(&self, model: &str) -> Option<ModelRoute> {
        let routes = self.routes().await;
        routes
            .iter()
            .find(|r| r.alias == model)
            .or_else(|| {
                routes
                    .iter()
                    .find(|r| r.id == model && matches!(r.backend, Backend::Local { .. }))
            })
            .or_else(|| routes.iter().find(|r| r.id == model))
            .cloned()
    }
}

/// A model id as model servers write them: `org/name-4bit`, `llama3.2:3b`.
fn plain_model_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 160
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._:@/+-".contains(c))
}

pub async fn serve(port: u16, gateway: Arc<Gateway>) -> Result<()> {
    let listener = TcpListener::bind(("127.0.0.1", port)).await?;
    info!("model gateway on http://127.0.0.1:{port}/v1");
    let app = Router::new()
        .route("/v1/models", get(list))
        .fallback(forward)
        .layer(axum::middleware::from_fn(local_host_only))
        .with_state(gateway);
    axum::serve(listener, app).await?;
    Ok(())
}

/// Refuse requests whose `Host` is not a loopback name. Browsers send the
/// page's own host name, so a DNS-rebinding page can't use the gateway.
/// Refuse web pages of other sites too: they can't read the answer, but a
/// request alone would run a model on the user's machines.
async fn local_host_only(request: Request, next: axum::middleware::Next) -> Response {
    let host = request
        .headers()
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .unwrap_or("")
        .to_lowercase();
    let name = if host.starts_with('[') {
        host.split(']')
            .next()
            .map(|h| format!("{h}]"))
            .unwrap_or_default()
    } else {
        host.rsplit_once(':')
            .map(|(h, _)| h.to_string())
            .unwrap_or(host)
    };
    let local = name.is_empty()
        || name == "127.0.0.1"
        || name == "localhost"
        || name == "[::1]"
        || name.ends_with(".localhost");
    let foreign = {
        let text = |name: &str| request.headers().get(name).and_then(|h| h.to_str().ok());
        crate::util::from_foreign_page(
            text("origin"),
            text("sec-fetch-site"),
            text("sec-fetch-mode"),
            false,
        )
    };
    if foreign {
        return error_response(
            StatusCode::FORBIDDEN,
            "the Agonso gateway does not answer web pages from other sites",
        );
    }
    if local {
        next.run(request).await
    } else {
        error_response(
            StatusCode::FORBIDDEN,
            "the Agonso gateway only answers requests addressed to localhost",
        )
    }
}

#[derive(Serialize)]
struct ModelObject {
    id: String,
    object: &'static str,
    owned_by: String,
}

async fn list(State(gateway): State<Arc<Gateway>>) -> Json<Value> {
    let mut seen = BTreeMap::new();
    for route in gateway.routes().await {
        seen.entry(route.id.clone()).or_insert_with(|| ModelObject {
            id: route.id.clone(),
            object: "model",
            owned_by: route.machine.clone(),
        });
        seen.insert(
            route.alias.clone(),
            ModelObject {
                id: route.alias.clone(),
                object: "model",
                owned_by: route.machine.clone(),
            },
        );
    }
    Json(json!({ "object": "list", "data": seen.into_values().collect::<Vec<_>>() }))
}

async fn forward(State(gateway): State<Arc<Gateway>>, request: Request) -> Response {
    match forward_inner(gateway, request).await {
        Ok(response) => response,
        Err(err) => error_response(StatusCode::BAD_GATEWAY, &format!("{err:#}")),
    }
}

async fn forward_inner(gateway: Arc<Gateway>, request: Request) -> Result<Response> {
    let (parts, body) = request.into_parts();
    let bytes = to_bytes(body, MAX_BODY)
        .await
        .map_err(|e| anyhow!("reading request: {e}"))?;
    let mut json_body: Option<Value> = serde_json::from_slice(&bytes).ok();
    let Some(model) = json_body
        .as_ref()
        .and_then(|v| v.get("model"))
        .and_then(|m| m.as_str())
        .map(str::to_string)
    else {
        return Ok(error_response(
            StatusCode::BAD_REQUEST,
            "request body needs a \"model\" field; see GET /v1/models",
        ));
    };
    let Some(route) = gateway.route(&model).await else {
        return Ok(error_response(
            StatusCode::NOT_FOUND,
            &format!("no machine in the circle serves model '{model}'"),
        ));
    };
    let body = if route.alias == model {
        if let Some(value) = json_body.as_mut() {
            value["model"] = Value::String(route.id.clone());
        }
        Bytes::from(serde_json::to_vec(&json_body)?)
    } else {
        bytes
    };

    let path = parts
        .uri
        .path_and_query()
        .map(|p| p.as_str())
        .unwrap_or("/");
    let mut builder = hyper::Request::builder()
        .method(parts.method.clone())
        .uri(path);
    for (name, value) in parts.headers.iter() {
        if matches!(
            name.as_str(),
            "host" | "content-length" | "connection" | "transfer-encoding"
        ) {
            continue;
        }
        // Keys and cookies the client sent were meant for the server it
        // thought it was talking to, not for another machine's model server.
        if matches!(route.backend, Backend::Remote { .. })
            && matches!(
                name.as_str(),
                "authorization" | "x-api-key" | "api-key" | "proxy-authorization" | "cookie"
            )
        {
            continue;
        }
        builder = builder.header(name, value);
    }
    builder = builder
        .header(header::HOST, "127.0.0.1")
        .header(header::CONTENT_LENGTH, HeaderValue::from(body.len()));
    let upstream = gateway
        .send(&route.backend, builder.body(Full::new(body))?)
        .await?;
    let (mut parts, incoming) = upstream.into_parts();
    parts.headers.insert(
        "x-agonso-backend",
        HeaderValue::from_str(&route.backend.describe()).unwrap_or(HeaderValue::from_static("?")),
    );
    Ok(Response::from_parts(parts, Body::new(incoming)))
}

fn error_response(status: StatusCode, message: &str) -> Response {
    #[derive(Deserialize, Serialize)]
    struct ErrorDetail<'a> {
        message: &'a str,
        r#type: &'a str,
    }
    (
        status,
        Json(json!({ "error": ErrorDetail { message, r#type: "agonso_gateway_error" } })),
    )
        .into_response()
}
