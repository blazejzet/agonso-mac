//! A small typed client for the control API, used by the CLI (and usable by
//! any Rust tool that wants to drive a running daemon).

use anyhow::{Context, Result, anyhow, bail};
use serde::{Serialize, de::DeserializeOwned};

use super::types::ErrorBody;
use crate::config::{ControlInfo, Paths};

#[derive(Clone)]
pub struct ControlClient {
    info: ControlInfo,
    http: reqwest::Client,
}

impl ControlClient {
    /// Connect to the daemon described by `control.json`.
    pub async fn connect(paths: &Paths) -> Result<Self> {
        let info =
            ControlInfo::read(paths)?.ok_or_else(|| anyhow!("the Agonso daemon is not running"))?;
        let client = Self::new(info);
        client
            .get::<serde_json::Value>("/v1/status")
            .await
            .context("the Agonso daemon is not responding")?;
        Ok(client)
    }

    pub fn new(info: ControlInfo) -> Self {
        crate::util::install_crypto_provider();
        Self {
            info,
            http: reqwest::Client::new(),
        }
    }

    pub fn info(&self) -> &ControlInfo {
        &self.info
    }

    /// WebSocket URL for attaching to a session.
    pub fn attach_url(&self, machine: &str, id: &str, cols: u16, rows: u16) -> String {
        format!(
            "ws://127.0.0.1:{}/v1/agents/{}/{}/attach?cols={cols}&rows={rows}&token={}",
            self.info.port,
            urlencode(machine),
            urlencode(id),
            self.info.token
        )
    }

    /// WebSocket URL of a raw tunnel to `service` on `machine`.
    pub fn tunnel_url(&self, machine: &str, service: &str) -> String {
        format!(
            "ws://127.0.0.1:{}/v1/tunnel/{}/{}?token={}",
            self.info.port,
            urlencode(machine),
            urlencode(service),
            self.info.token
        )
    }

    pub async fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        self.send(self.http.get(self.url(path))).await
    }

    pub async fn post<B: Serialize, T: DeserializeOwned>(&self, path: &str, body: &B) -> Result<T> {
        self.send(self.http.post(self.url(path)).json(body)).await
    }

    pub async fn patch<B: Serialize, T: DeserializeOwned>(
        &self,
        path: &str,
        body: &B,
    ) -> Result<T> {
        self.send(self.http.patch(self.url(path)).json(body)).await
    }

    pub async fn delete<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        self.send(self.http.delete(self.url(path))).await
    }

    fn url(&self, path: &str) -> String {
        format!("{}{path}", self.info.base_url())
    }

    async fn send<T: DeserializeOwned>(&self, request: reqwest::RequestBuilder) -> Result<T> {
        let response = request.bearer_auth(&self.info.token).send().await?;
        let status = response.status();
        let bytes = response.bytes().await?;
        if !status.is_success() {
            let message = serde_json::from_slice::<ErrorBody>(&bytes)
                .map(|e| e.error)
                .unwrap_or_else(|_| String::from_utf8_lossy(&bytes).to_string());
            bail!("{message}");
        }
        serde_json::from_slice(&bytes).context("decoding daemon response")
    }
}

pub fn urlencode(s: &str) -> String {
    url::form_urlencoded::byte_serialize(s.as_bytes()).collect()
}
