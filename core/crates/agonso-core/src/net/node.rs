//! The iroh endpoint plus a cache of outgoing connections.
//!
//! Peers are dialed by public key. iroh does NAT traversal and falls back to a
//! relay; we additionally remember the last addresses each peer reported so
//! machines on the same LAN connect without any external lookup.

use std::{collections::HashMap, sync::Arc, time::Duration};

use anyhow::{Context, Result, anyhow};
use iroh::{
    Endpoint, EndpointAddr, SecretKey,
    endpoint::{Connection, RecvStream, SendStream, presets},
};
use tokio::{
    io::AsyncWriteExt,
    sync::{Mutex, RwLock},
};

use super::{
    protocol::{ALPN, Request, Response, read_frame, write_frame},
    throttle::{RelayThrottle, Throttled},
};
use crate::MachineId;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(12);

#[derive(Clone)]
pub struct Node {
    inner: Arc<Inner>,
}

struct Inner {
    endpoint: Endpoint,
    /// Never held while dialing: see `dialing`.
    connections: Mutex<HashMap<MachineId, Connection>>,
    /// One dial at a time per peer. Separate locks, so a machine that is off
    /// (its dial takes the whole timeout) doesn't hold up the others.
    dialing: Mutex<HashMap<MachineId, Arc<Mutex<()>>>>,
    known_addrs: RwLock<HashMap<MachineId, EndpointAddr>>,
    /// The relay this endpoint uses, under all its names (empty: n0's or none).
    relays: Vec<iroh::RelayUrl>,
    /// Limit for what we send over relayed connections (over the plan's limit).
    throttle: Arc<RelayThrottle>,
}

impl Node {
    /// Bind the endpoint with the machine key. `relay_url` replaces the public
    /// n0 relays with your own `iroh-relay`; `disable_relay` allows direct
    /// connections only.
    pub async fn bind(
        key: SecretKey,
        disable_relay: bool,
        relay_url: Option<&str>,
    ) -> Result<Self> {
        let mut relays = Vec::new();
        let mut builder = if disable_relay {
            Endpoint::builder(presets::N0DisableRelay)
        } else {
            Endpoint::builder(presets::N0)
        };
        if let (false, Some(url)) = (disable_relay, relay_url) {
            // The relay under each of its names: iroh homes on the one this
            // network reaches (a firewall may block the main domain).
            let urls = crate::mirrors::alternatives(url)
                .iter()
                .map(|u| {
                    u.parse::<iroh::RelayUrl>()
                        .map_err(|e| anyhow!("invalid relay_url {u}: {e}"))
                })
                .collect::<Result<Vec<_>>>()?;
            relays = urls.clone();
            builder = builder.relay_mode(iroh::RelayMode::custom(urls));
        }
        // Tests of relayed paths: no direct addresses at all (debug builds only).
        #[cfg(debug_assertions)]
        if std::env::var_os("AGONSO_TEST_RELAY_ONLY").is_some() {
            builder = builder.clear_ip_transports();
        }
        let endpoint = builder
            .secret_key(key)
            .alpns(vec![ALPN.to_vec()])
            .bind()
            .await
            .map_err(|e| anyhow!("binding iroh endpoint: {e}"))?;
        Ok(Self {
            inner: Arc::new(Inner {
                endpoint,
                connections: Mutex::new(HashMap::new()),
                dialing: Mutex::new(HashMap::new()),
                known_addrs: RwLock::new(HashMap::new()),
                relays,
                throttle: Arc::new(RelayThrottle::default()),
            }),
        })
    }

    pub fn endpoint(&self) -> &Endpoint {
        &self.inner.endpoint
    }

    /// The daemon-wide limit for relayed sends (see [`super::throttle`]).
    pub fn throttle(&self) -> &Arc<RelayThrottle> {
        &self.inner.throttle
    }

    /// Wrap a writer to a peer (on `conn`) so it respects the relay throttle.
    pub fn throttled<W>(&self, inner: W, conn: Option<Connection>) -> Throttled<W> {
        Throttled::new(inner, conn, self.inner.throttle.clone())
    }

    pub fn id(&self) -> MachineId {
        self.inner.endpoint.id()
    }

    /// Our current addresses (relay URL and direct IPs).
    pub fn addr(&self) -> EndpointAddr {
        self.inner.endpoint.addr()
    }

    /// Wait (bounded) until the endpoint has a relay or direct address.
    pub async fn wait_online(&self, timeout: Duration) {
        let _ = tokio::time::timeout(timeout, self.inner.endpoint.online()).await;
    }

    /// Record addresses a peer reported, used on the next dial.
    pub async fn remember_addr(&self, addr: EndpointAddr) {
        if !addr.is_empty() {
            self.inner.known_addrs.write().await.insert(addr.id, addr);
        }
    }

    pub async fn known_addrs(&self) -> HashMap<MachineId, EndpointAddr> {
        self.inner.known_addrs.read().await.clone()
    }

    /// Get a live connection to `peer`, dialing if needed.
    pub async fn connection(&self, peer: MachineId) -> Result<Connection> {
        if let Some(conn) = self.cached(&peer).await {
            return Ok(conn);
        }
        let dial_lock = self.dial_lock(peer).await;
        let _dialing = dial_lock.lock().await;
        // Someone else may have connected while we waited.
        if let Some(conn) = self.cached(&peer).await {
            return Ok(conn);
        }
        let addr = self
            .inner
            .known_addrs
            .read()
            .await
            .get(&peer)
            .cloned()
            .unwrap_or_else(|| EndpointAddr::new(peer));
        let addr = with_relay_twins(addr, &self.inner.relays);
        let conn = tokio::time::timeout(CONNECT_TIMEOUT, self.inner.endpoint.connect(addr, ALPN))
            .await
            .map_err(|_| anyhow!("timed out connecting to {}", peer.fmt_short()))?
            .map_err(|e| anyhow!("connecting to {}: {e}", peer.fmt_short()))?;
        self.inner
            .connections
            .lock()
            .await
            .insert(peer, conn.clone());
        Ok(conn)
    }

    /// The cached connection to `peer`, if it is still open.
    async fn cached(&self, peer: &MachineId) -> Option<Connection> {
        let mut connections = self.inner.connections.lock().await;
        let conn = connections.get(peer)?;
        if conn.close_reason().is_none() {
            return Some(conn.clone());
        }
        connections.remove(peer);
        None
    }

    async fn dial_lock(&self, peer: MachineId) -> Arc<Mutex<()>> {
        self.inner
            .dialing
            .lock()
            .await
            .entry(peer)
            .or_default()
            .clone()
    }

    /// Machines with a cached outgoing connection.
    pub async fn connected(&self) -> Vec<MachineId> {
        self.inner
            .connections
            .lock()
            .await
            .keys()
            .copied()
            .collect()
    }

    /// Drop a cached connection (e.g. after an error).
    pub async fn forget(&self, peer: &MachineId) {
        // Wait for a dial in progress, so its connection is dropped too.
        let dial_lock = self.dial_lock(*peer).await;
        let _dialing = dial_lock.lock().await;
        if let Some(conn) = self.inner.connections.lock().await.remove(peer) {
            conn.close(0u32.into(), b"bye");
        }
    }

    /// Open a stream, send `request`, and read the first response frame.
    /// The stream stays open for protocols that continue after the response.
    pub async fn open(
        &self,
        peer: MachineId,
        request: &Request,
    ) -> Result<(SendStream, RecvStream, Response)> {
        self.open_with(peer, request, &[]).await
    }

    /// Like [`Node::open`], with raw `payload` bytes sent after the request
    /// frame (file writes).
    pub async fn open_with(
        &self,
        peer: MachineId,
        request: &Request,
        payload: &[u8],
    ) -> Result<(SendStream, RecvStream, Response)> {
        let throttle = &self.inner.throttle;
        let attempt = |conn: Connection| async move {
            let (mut send, mut recv) = conn.open_bi().await.context("opening stream")?;
            let _ = send.set_priority(request.priority());
            write_frame(&mut send, request).await?;
            if !payload.is_empty() {
                // File writes to mounted projects: bulk data.
                Throttled::new(&mut send, Some(conn.clone()), throttle.clone())
                    .write_all(payload)
                    .await?;
            }
            let response: Response = read_frame::<_, Response>(&mut recv).await?.cleaned();
            Ok::<_, anyhow::Error>((send, recv, response))
        };
        match attempt(self.connection(peer).await?).await {
            Ok(ok) => Ok(ok),
            Err(err) => {
                // The cached connection may be stale; retry once on a fresh one.
                self.forget(&peer).await;
                let conn = self.connection(peer).await.context(format!("{err:#}"))?;
                attempt(conn).await
            }
        }
    }

    /// Open a stream and send `request` without waiting for a response (the
    /// caller streams more data first, e.g. a handoff archive).
    pub async fn open_stream(
        &self,
        peer: MachineId,
        request: &Request,
    ) -> Result<(SendStream, RecvStream)> {
        let conn = self.connection(peer).await?;
        let (mut send, recv) = match conn.open_bi().await {
            Ok(pair) => pair,
            Err(_) => {
                self.forget(&peer).await;
                self.connection(peer)
                    .await?
                    .open_bi()
                    .await
                    .context("opening stream")?
            }
        };
        let _ = send.set_priority(request.priority());
        write_frame(&mut send, request).await?;
        Ok((send, recv))
    }

    /// Simple request/response.
    pub async fn request(&self, peer: MachineId, request: &Request) -> Result<Response> {
        let (mut send, _recv, response) = self.open(peer, request).await?;
        let _ = send.finish();
        response.into_result()
    }

    pub async fn shutdown(&self) {
        self.inner.endpoint.close().await;
    }
}

/// `addr` with the other name of each relay it lists ([`crate::mirrors`]):
/// the peer is reached through either, since both names are one relay, and
/// this network may block one of them. A peer with no relay known yet gets
/// ours (`own`): machines of a circle usually share it, and iroh's address
/// lookup adds the peer's own.
fn with_relay_twins(addr: EndpointAddr, own: &[iroh::RelayUrl]) -> EndpointAddr {
    let mut add: Vec<iroh::RelayUrl> = addr
        .relay_urls()
        .filter_map(|url| {
            crate::mirrors::twin(url.as_str().trim_end_matches('/').trim_end_matches('.'))
        })
        .filter_map(|url| url.parse().ok())
        .collect();
    if addr.relay_urls().next().is_none() {
        add.extend(own.iter().cloned());
    }
    add.into_iter()
        .fold(addr, |addr, url| addr.with_relay_url(url))
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_peer_on_a_relay_with_a_mirror_is_reached_under_both_names() {
        use iroh::{EndpointAddr, RelayUrl, SecretKey};
        let Some((main, mirror)) = crate::edition::MIRRORS
            .iter()
            .find(|(m, _)| m.contains("relay"))
        else {
            return; // the public edition has no mirrors
        };
        let id = SecretKey::from_bytes(&[7; 32]).public();
        let main: RelayUrl = main.parse().unwrap();
        let mirror: RelayUrl = mirror.parse().unwrap();
        let other: RelayUrl = "https://relay.example.net".parse().unwrap();

        let addr = super::with_relay_twins(
            EndpointAddr::new(id).with_relay_url(main.clone()),
            std::slice::from_ref(&other),
        );
        let urls: Vec<_> = addr.relay_urls().cloned().collect();
        assert!(
            urls.contains(&main) && urls.contains(&mirror) && !urls.contains(&other),
            "{urls:?}"
        );

        let addr = super::with_relay_twins(
            EndpointAddr::new(id).with_relay_url(other.clone()),
            std::slice::from_ref(&main),
        );
        assert_eq!(addr.relay_urls().cloned().collect::<Vec<_>>(), vec![other]);

        let addr = super::with_relay_twins(EndpointAddr::new(id), &[main.clone(), mirror.clone()]);
        assert_eq!(addr.relay_urls().count(), 2);
    }

    use super::*;

    /// Machines that are off must not hold up a connection to one that is on.
    #[tokio::test]
    async fn unreachable_peers_do_not_block_others() {
        let node = Node::bind(SecretKey::generate(), true, None).await.unwrap();
        let online = Node::bind(SecretKey::generate(), true, None).await.unwrap();
        let port = online
            .endpoint()
            .bound_sockets()
            .iter()
            .find(|a| a.is_ipv4())
            .unwrap()
            .port();
        node.remember_addr(
            EndpointAddr::new(online.id()).with_ip_addr(([127, 0, 0, 1], port).into()),
        )
        .await;
        let accepting = online.clone();
        let server = tokio::spawn(async move {
            let incoming = accepting.endpoint().accept().await.unwrap();
            let conn = incoming.await.unwrap();
            conn.closed().await;
        });

        // Bound but never answered: dialing it runs into the timeout.
        let silent = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let mut dials = tokio::task::JoinSet::new();
        for _ in 0..3 {
            let off = SecretKey::generate().public();
            node.remember_addr(EndpointAddr::new(off).with_ip_addr(silent.local_addr().unwrap()))
                .await;
            let node = node.clone();
            dials.spawn(async move { node.connection(off).await.map(|_| ()) });
        }
        tokio::time::sleep(Duration::from_millis(300)).await;

        tokio::time::timeout(Duration::from_secs(5), node.connection(online.id()))
            .await
            .expect("waited for machines that are off")
            .unwrap();
        assert_eq!(node.connected().await, vec![online.id()]);
        dials.abort_all();
        server.abort();
    }
}
