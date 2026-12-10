//! DeepFellow Local MLX's app gateway: Agonso registers as an app and gets
//! its own API key (`docs/app-gateway.md` in local-mlx).
//!
//! 1. `POST /v1/access/request` → a request id and a poll token. The user sees
//!    the request in the local-mlx menu bar app.
//! 2. `GET /v1/access/requests/{id}?wait=60` (poll token) until the user
//!    decides; the first `approved` answer carries the key (`lmx_…`).
//! 3. The key goes with every request (`Authorization: Bearer`), see
//!    [`crate::services::keyed`].

use std::time::Duration;

use anyhow::{Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Name and id Agonso asks for access under (one entry per app in local-mlx).
pub const APP_NAME: &str = "Agonso";
pub const APP_ID: &str = "com.simplito.agonso";

/// Longest wait local-mlx allows per poll.
pub const POLL_WAIT_S: u64 = 60;

fn client(timeout: Duration) -> Result<reqwest::Client> {
    crate::util::install_crypto_provider();
    Ok(reqwest::Client::builder().timeout(timeout).build()?)
}

fn base(port: u16) -> String {
    format!("http://127.0.0.1:{port}")
}

/// local-mlx's own version when the server on `port` is DeepFellow Local MLX
/// (`GET /api/version` has `local_mlx_version`; Ollama and others don't).
pub async fn identify(port: u16) -> Option<String> {
    let body: Value = client(Duration::from_millis(1500))
        .ok()?
        .get(format!("{}/api/version", base(port)))
        .send()
        .await
        .ok()?
        .json()
        .await
        .ok()?;
    body.get("local_mlx_version")?.as_str().map(str::to_string)
}

/// A request waiting for the user's decision.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PendingRequest {
    pub id: String,
    pub poll_token: String,
    /// Unix seconds.
    pub created_at: u64,
}

/// Ask for access to every model (`models: []`: the user grants "all models"
/// unless they pick some). `key`: the current key, to extend it instead.
pub async fn request_access(
    port: u16,
    machine_name: &str,
    key: Option<&str>,
) -> Result<PendingRequest> {
    let body = json!({
        "app": {
            "name": APP_NAME,
            "id": APP_ID,
            "description": "Agonso links your Macs. It serves this Mac's models to your other \
                            Macs and to apps using the Agonso gateway (http://127.0.0.1:7781/v1).",
        },
        "models": [],
        "reason": format!("Share the models of {machine_name} with your Agonso circle"),
    });
    let mut request = client(Duration::from_secs(15))?
        .post(format!("{}/v1/access/request", base(port)))
        .json(&body);
    if let Some(key) = key {
        request = request.bearer_auth(key);
    }
    let response = request.send().await?;
    let status = response.status();
    let value: Value = response.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        bail!(
            "local-mlx refused the access request: {}",
            error_text(status, &value)
        );
    }
    let field = |name: &str| {
        value
            .get(name)
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .ok_or_else(|| anyhow!("local-mlx answered without '{name}'"))
    };
    Ok(PendingRequest {
        id: field("id")?,
        poll_token: field("poll_token")?,
        created_at: crate::util::now_secs(),
    })
}

/// The user's decision on a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Pending,
    /// `key` is only there for a new client (not when a key was extended).
    Approved {
        key: Option<String>,
        client_id: Option<String>,
    },
    Denied {
        message: Option<String>,
    },
    /// Expired, or the server no longer knows it.
    Expired,
}

/// Long-poll a request for up to `wait` seconds.
pub async fn poll(port: u16, request: &PendingRequest, wait: u64) -> Result<Decision> {
    let response = client(Duration::from_secs(wait + 15))?
        .get(format!(
            "{}/v1/access/requests/{}?wait={wait}",
            base(port),
            request.id
        ))
        .bearer_auth(&request.poll_token)
        .send()
        .await?;
    let status = response.status();
    let value: Value = response.json().await.unwrap_or(Value::Null);
    if status == reqwest::StatusCode::NOT_FOUND {
        return Ok(Decision::Expired);
    }
    if !status.is_success() {
        bail!("polling the access request: {}", error_text(status, &value));
    }
    let text = |v: Option<&Value>| v.and_then(|v| v.as_str()).map(str::to_string);
    Ok(match value.get("status").and_then(|s| s.as_str()) {
        Some("approved") => Decision::Approved {
            key: text(value.get("api_key")),
            client_id: text(value.get("client").and_then(|c| c.get("id"))),
        },
        Some("denied") => Decision::Denied {
            message: text(value.get("message")),
        },
        Some("expired") => Decision::Expired,
        _ => Decision::Pending,
    })
}

fn error_text(status: reqwest::StatusCode, body: &Value) -> String {
    let message = body
        .get("error")
        .and_then(|e| e.get("message").or(Some(e)))
        .and_then(|m| m.as_str())
        .unwrap_or("");
    if message.is_empty() {
        format!("HTTP {status}")
    } else {
        format!("HTTP {status}: {message}")
    }
}
