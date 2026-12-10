//! Opening a byte stream to a named service on any circle machine.

use std::pin::Pin;

use anyhow::{Context, Result, anyhow};
use tokio::io::{AsyncRead, AsyncWrite};

use super::{ServiceRegistry, keyed::UpstreamKeys};
use crate::{
    MachineId,
    net::{Node, Request, Response},
};

/// Anything we can pipe bytes through in both directions.
pub trait Duplex: AsyncRead + AsyncWrite + Send + Unpin {}
impl<T: AsyncRead + AsyncWrite + Send + Unpin> Duplex for T {}

pub type BoxDuplex = Pin<Box<dyn Duplex>>;

/// Dials services: remote ones through iroh, our own ones directly.
#[derive(Clone)]
pub struct Tunnels {
    node: Node,
    local: ServiceRegistry,
    keys: UpstreamKeys,
}

impl Tunnels {
    pub fn new(node: Node, local: ServiceRegistry, keys: UpstreamKeys) -> Self {
        Self { node, local, keys }
    }

    pub async fn connect(&self, machine: MachineId, service: &str) -> Result<BoxDuplex> {
        if machine == self.node.id() {
            let info = self
                .local
                .get(service)
                .ok_or_else(|| anyhow!("no local service '{service}'"))?;
            return self
                .keys
                .connect(info.target()?)
                .await
                .with_context(|| format!("connecting to {}", info.port));
        }
        let (send, recv, response) = self
            .node
            .open(
                machine,
                &Request::Tcp {
                    service: service.to_string(),
                },
            )
            .await?;
        match response {
            Response::Ok => {
                // What we send into the tunnel respects the relay throttle.
                let conn = self.node.connection(machine).await.ok();
                Ok(Box::pin(tokio::io::join(
                    recv,
                    self.node.throttled(send, conn),
                )))
            }
            Response::Error { message } => Err(anyhow!(message)),
            other => Err(anyhow!("unexpected response {other:?}")),
        }
    }
}

/// Copy bytes both ways until either side closes.
pub async fn pipe<A, B>(mut a: A, mut b: B) -> Result<(u64, u64)>
where
    A: AsyncRead + AsyncWrite + Unpin,
    B: AsyncRead + AsyncWrite + Unpin,
{
    match tokio::io::copy_bidirectional(&mut a, &mut b).await {
        Ok(counts) => Ok(counts),
        // Peers frequently reset instead of closing politely; that's not an error for us.
        Err(err) if is_disconnect(&err) => Ok((0, 0)),
        Err(err) => Err(err.into()),
    }
}

fn is_disconnect(err: &std::io::Error) -> bool {
    use std::io::ErrorKind::*;
    matches!(
        err.kind(),
        ConnectionReset | BrokenPipe | UnexpectedEof | ConnectionAborted | NotConnected
    )
}
