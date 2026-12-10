//! Attaching to a session: a tiny binary protocol, carried either over an iroh
//! stream (remote) or a local WebSocket (CLI / app → daemon).
//!
//! Message = `kind: u8` + payload.
//! * server → client: `1` output bytes, `2` exit (payload: exit code as text, may be empty)
//! * client → server: `1` input bytes, `2` resize (`cols: u16`, `rows: u16`, big-endian), `3` detach
//!
//! On streams each message is prefixed with a `u32` big-endian length; on
//! WebSockets each binary frame is one message.
//!
//! Regardless of transport, an attachment is an [`AttachHandle`]: a pair of
//! channels. Bridges convert between handles and transports.

use anyhow::{Result, bail};
use bytes::Bytes;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    sync::mpsc,
};

const MAX_MESSAGE: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerMsg {
    Output(Bytes),
    Exit(Option<i32>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientMsg {
    Input(Bytes),
    Resize { cols: u16, rows: u16 },
    Detach,
}

impl ServerMsg {
    pub fn encode(&self) -> Vec<u8> {
        match self {
            ServerMsg::Output(data) => [&[1u8][..], data].concat(),
            ServerMsg::Exit(code) => {
                let text = code.map(|c| c.to_string()).unwrap_or_default();
                [&[2u8][..], text.as_bytes()].concat()
            }
        }
    }

    pub fn decode(msg: &[u8]) -> Result<Self> {
        match msg.split_first() {
            Some((1, rest)) => Ok(ServerMsg::Output(Bytes::copy_from_slice(rest))),
            Some((2, rest)) => Ok(ServerMsg::Exit(String::from_utf8_lossy(rest).parse().ok())),
            _ => bail!("bad server message"),
        }
    }
}

impl ClientMsg {
    pub fn encode(&self) -> Vec<u8> {
        match self {
            ClientMsg::Input(data) => [&[1u8][..], data].concat(),
            ClientMsg::Resize { cols, rows } => {
                let mut v = vec![2u8];
                v.extend_from_slice(&cols.to_be_bytes());
                v.extend_from_slice(&rows.to_be_bytes());
                v
            }
            ClientMsg::Detach => vec![3u8],
        }
    }

    pub fn decode(msg: &[u8]) -> Result<Self> {
        match msg.split_first() {
            Some((1, rest)) => Ok(ClientMsg::Input(Bytes::copy_from_slice(rest))),
            Some((2, rest)) if rest.len() == 4 => Ok(ClientMsg::Resize {
                cols: u16::from_be_bytes([rest[0], rest[1]]),
                rows: u16::from_be_bytes([rest[2], rest[3]]),
            }),
            Some((3, _)) => Ok(ClientMsg::Detach),
            _ => bail!("bad client message"),
        }
    }
}

/// One attachment to a session, independent of transport.
pub struct AttachHandle {
    /// Output from the session (scrollback first, then live output, then exit).
    pub output: mpsc::Receiver<ServerMsg>,
    /// Input to the session.
    pub input: mpsc::Sender<ClientMsg>,
}

async fn write_msg<W: AsyncWrite + Unpin>(w: &mut W, msg: &[u8]) -> Result<()> {
    w.write_u32(msg.len() as u32).await?;
    w.write_all(msg).await?;
    w.flush().await?;
    Ok(())
}

async fn read_msg<R: AsyncRead + Unpin>(r: &mut R) -> Result<Vec<u8>> {
    let len = r.read_u32().await? as usize;
    if len > MAX_MESSAGE {
        bail!("attach message too large");
    }
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf).await?;
    Ok(buf)
}

/// Client side over a stream: turn a remote session stream into a handle.
pub fn handle_from_stream<R, W>(mut recv: R, mut send: W) -> AttachHandle
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let (out_tx, out_rx) = mpsc::channel::<ServerMsg>(256);
    let (in_tx, mut in_rx) = mpsc::channel::<ClientMsg>(256);
    tokio::spawn(async move {
        while let Ok(raw) = read_msg(&mut recv).await {
            let Ok(msg) = ServerMsg::decode(&raw) else {
                break;
            };
            let exit = matches!(msg, ServerMsg::Exit(_));
            if out_tx.send(msg).await.is_err() || exit {
                break;
            }
        }
    });
    tokio::spawn(async move {
        while let Some(msg) = in_rx.recv().await {
            let detach = msg == ClientMsg::Detach;
            if write_msg(&mut send, &msg.encode()).await.is_err() || detach {
                break;
            }
        }
        let _ = send.shutdown().await;
    });
    AttachHandle {
        output: out_rx,
        input: in_tx,
    }
}

/// Server side over a stream: pump a local handle to a remote viewer.
pub async fn serve_handle_on_stream<R, W>(
    handle: AttachHandle,
    mut recv: R,
    mut send: W,
) -> Result<()>
where
    R: AsyncRead + Unpin + Send + 'static,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let AttachHandle { mut output, input } = handle;
    let reader = tokio::spawn(async move {
        while let Ok(raw) = read_msg(&mut recv).await {
            let Ok(msg) = ClientMsg::decode(&raw) else {
                break;
            };
            let detach = msg == ClientMsg::Detach;
            if input.send(msg).await.is_err() || detach {
                break;
            }
        }
        let _ = input.send(ClientMsg::Detach).await;
    });
    while let Some(msg) = output.recv().await {
        let exit = matches!(msg, ServerMsg::Exit(_));
        if write_msg(&mut send, &msg.encode()).await.is_err() || exit {
            break;
        }
        if reader.is_finished() {
            break;
        }
    }
    reader.abort();
    let _ = send.shutdown().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codec_roundtrip() {
        for m in [
            ServerMsg::Output(Bytes::from_static(b"hi")),
            ServerMsg::Exit(Some(3)),
            ServerMsg::Exit(None),
        ] {
            assert_eq!(ServerMsg::decode(&m.encode()).unwrap(), m);
        }
        for m in [
            ClientMsg::Input(Bytes::from_static(b"x")),
            ClientMsg::Resize { cols: 80, rows: 24 },
            ClientMsg::Detach,
        ] {
            assert_eq!(ClientMsg::decode(&m.encode()).unwrap(), m);
        }
    }
}
