//! Credentials Agonso adds to requests for local HTTP services.
//!
//! A model server that gave Agonso an API key (DeepFellow Local MLX's app
//! gateway) is reached through a small HTTP relay that replaces each request's
//! `Authorization` with that key, whoever sent it: the local gateway, another
//! Mac through the circle tunnel, or the by-name proxy. Ports without an entry
//! are dialed as plain TCP, unchanged.

use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{Arc, RwLock},
};

use anyhow::{Context, Result};
use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use hyper::{
    Request, Response, StatusCode,
    body::Incoming,
    client::conn::http1::SendRequest,
    header::{AUTHORIZATION, HeaderValue},
};
use hyper_util::rt::TokioIo;
use tokio::{net::TcpStream, sync::Mutex};
use tracing::debug;

use super::tunnel::BoxDuplex;

/// What to send a local port in place of the caller's credentials.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Credential {
    /// `Authorization: Bearer <key>`.
    Bearer(String),
    /// No credentials: a caller's own (often a placeholder like `sk-none`)
    /// would be refused as an invalid key.
    Strip,
}

/// Loopback ports whose requests get a [`Credential`]. Cheap to clone.
#[derive(Clone, Default)]
pub struct UpstreamKeys(Arc<RwLock<HashMap<u16, Credential>>>);

impl UpstreamKeys {
    pub fn set(&self, port: u16, credential: Option<Credential>) {
        let mut map = self.0.write().unwrap();
        match credential {
            Some(c) => map.insert(port, c),
            None => map.remove(&port),
        };
    }

    pub fn get(&self, port: u16) -> Option<Credential> {
        self.0.read().unwrap().get(&port).cloned()
    }

    /// Open a byte stream to `target`: plain TCP, or the relay when the port
    /// has a credential.
    pub async fn connect(&self, target: SocketAddr) -> Result<BoxDuplex> {
        let credential = target
            .ip()
            .is_loopback()
            .then(|| self.get(target.port()))
            .flatten();
        let first = dial(target).await?;
        let Some(credential) = credential else {
            return Ok(Box::pin(first));
        };
        let (ours, theirs) = tokio::io::duplex(256 * 1024);
        tokio::spawn(async move {
            if let Err(err) = relay(theirs, target, first, credential).await {
                debug!("relay to :{}: {err:#}", target.port());
            }
        });
        Ok(Box::pin(ours))
    }
}

async fn dial(target: SocketAddr) -> Result<TcpStream> {
    let stream = TcpStream::connect(target)
        .await
        .with_context(|| format!("connecting to {target}"))?;
    stream.set_nodelay(true).ok();
    Ok(stream)
}

async fn handshake(stream: TcpStream) -> Result<SendRequest<Incoming>> {
    let (sender, connection) = hyper::client::conn::http1::handshake(TokioIo::new(stream)).await?;
    tokio::spawn(async move {
        let _ = connection.with_upgrades().await;
    });
    Ok(sender)
}

/// Serve HTTP/1 on `client`, forwarding each request to `target` with
/// `credential`. Upgrades (WebSockets) are relayed too. The upstream
/// connection is reopened when the server closes it between requests.
async fn relay(
    client: tokio::io::DuplexStream,
    target: SocketAddr,
    first: TcpStream,
    credential: Credential,
) -> Result<()> {
    let upstream = Arc::new(Mutex::new(Some(first)));
    let sender: Arc<Mutex<Option<SendRequest<Incoming>>>> = Arc::new(Mutex::new(None));
    let service = hyper::service::service_fn(move |request: Request<Incoming>| {
        let upstream = upstream.clone();
        let sender = sender.clone();
        let credential = credential.clone();
        async move {
            match forward(request, target, &upstream, &sender, &credential).await {
                Ok(response) => Ok::<_, hyper::Error>(response.map(BodyExt::boxed)),
                Err(err) => {
                    debug!("relay to :{}: {err:#}", target.port());
                    let body = Full::new(Bytes::from(format!("Agonso relay: {err:#}\n")))
                        .map_err(|never| match never {})
                        .boxed();
                    let mut response = Response::new(body);
                    *response.status_mut() = StatusCode::BAD_GATEWAY;
                    Ok(response)
                }
            }
        }
    });
    hyper::server::conn::http1::Builder::new()
        .serve_connection(TokioIo::new(client), service)
        .with_upgrades()
        .await?;
    Ok(())
}

async fn forward(
    mut request: Request<Incoming>,
    target: SocketAddr,
    upstream: &Mutex<Option<TcpStream>>,
    sender: &Mutex<Option<SendRequest<Incoming>>>,
    credential: &Credential,
) -> Result<Response<Incoming>> {
    let headers = request.headers_mut();
    headers.remove(AUTHORIZATION);
    headers.remove("x-api-key");
    if let Credential::Bearer(key) = credential {
        headers.insert(
            AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {key}"))?,
        );
    }
    let client_upgrade = request
        .headers()
        .contains_key(hyper::header::UPGRADE)
        .then(|| hyper::upgrade::on(&mut request));

    let mut slot = sender.lock().await;
    let reusable = match slot.as_mut() {
        Some(s) => s.ready().await.is_ok(),
        None => false,
    };
    if !reusable {
        let stream = match upstream.lock().await.take() {
            Some(stream) => stream,
            None => dial(target).await?,
        };
        *slot = Some(handshake(stream).await?);
    }
    let mut response = slot
        .as_mut()
        .expect("sender set")
        .send_request(request)
        .await?;

    if response.status() != StatusCode::SWITCHING_PROTOCOLS {
        // The upstream may speak HTTP/1.0 and close after each answer (it is
        // reopened above); the caller's connection stays usable.
        *response.version_mut() = hyper::Version::HTTP_11;
        response.headers_mut().remove(hyper::header::CONNECTION);
        response.headers_mut().remove("keep-alive");
    } else if let Some(client_upgrade) = client_upgrade {
        slot.take();
        let server_upgrade = hyper::upgrade::on(&mut response);
        tokio::spawn(async move {
            if let (Ok(c), Ok(s)) = (client_upgrade.await, server_upgrade.await) {
                let _ =
                    tokio::io::copy_bidirectional(&mut TokioIo::new(c), &mut TokioIo::new(s)).await;
            }
        });
    }
    Ok(response)
}

#[cfg(test)]
mod tests {
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
    };

    use super::*;

    /// An HTTP/1.0-style server: answers with the request's credentials and
    /// closes the connection after every response.
    async fn echo_server() -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            loop {
                let (mut socket, _) = listener.accept().await.unwrap();
                tokio::spawn(async move {
                    let mut buf = vec![0u8; 8192];
                    let mut head = Vec::new();
                    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
                        let n = socket.read(&mut buf).await.unwrap();
                        if n == 0 {
                            return;
                        }
                        head.extend_from_slice(&buf[..n]);
                    }
                    let text = String::from_utf8_lossy(&head).to_lowercase();
                    let auth = text
                        .lines()
                        .filter(|l| l.starts_with("authorization:") || l.starts_with("x-api-key:"))
                        .collect::<Vec<_>>()
                        .join("|");
                    let body = format!("[{auth}]");
                    let response = format!(
                        "HTTP/1.0 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                        body.len()
                    );
                    socket.write_all(response.as_bytes()).await.unwrap();
                });
            }
        });
        addr
    }

    async fn two_requests(stream: BoxDuplex) -> Vec<String> {
        let (mut sender, conn) = hyper::client::conn::http1::handshake(TokioIo::new(stream))
            .await
            .unwrap();
        tokio::spawn(conn);
        let mut bodies = Vec::new();
        for _ in 0..2 {
            sender.ready().await.unwrap();
            let request = Request::get("/v1/models")
                .header("host", "127.0.0.1")
                .header(AUTHORIZATION, "Bearer sk-placeholder")
                .header("x-api-key", "sk-placeholder")
                .body(Full::new(Bytes::new()))
                .unwrap();
            let response = sender.send_request(request).await.unwrap();
            let body = response.into_body().collect().await.unwrap().to_bytes();
            bodies.push(String::from_utf8_lossy(&body).to_string());
            if sender.is_closed() {
                break;
            }
        }
        bodies
    }

    #[tokio::test]
    async fn replaces_credentials_across_reconnects() {
        let addr = echo_server().await;
        let keys = UpstreamKeys::default();
        keys.set(addr.port(), Some(Credential::Bearer("lmx_secret".into())));
        let bodies = two_requests(keys.connect(addr).await.unwrap()).await;
        assert_eq!(bodies, vec!["[authorization: bearer lmx_secret]"; 2]);

        keys.set(addr.port(), Some(Credential::Strip));
        let bodies = two_requests(keys.connect(addr).await.unwrap()).await;
        assert_eq!(bodies, vec!["[]"; 2]);

        // No entry: plain TCP, the caller's headers go through (and the
        // server's close ends the connection after one answer).
        keys.set(addr.port(), None);
        let bodies = two_requests(keys.connect(addr).await.unwrap()).await;
        assert_eq!(
            bodies,
            vec!["[authorization: bearer sk-placeholder|x-api-key: sk-placeholder]"]
        );
    }
}
