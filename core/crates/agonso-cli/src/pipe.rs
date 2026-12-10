//! `agonso pipe <machine> <service>`: stdin/stdout ⇄ a circle service, for
//! programs that take a proxy command (ssh's `ProxyCommand`). Nothing but the
//! service's bytes goes to stdout.

use agonso_core::control::client::ControlClient;
use anyhow::{Context, Result};
use futures_util::{SinkExt, StreamExt};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_tungstenite::tungstenite::Message;

pub async fn run(client: &ControlClient, machine: &str, service: &str) -> Result<()> {
    let url = client.tunnel_url(machine, service);
    let (ws, _) = tokio_tungstenite::connect_async(url.as_str())
        .await
        .with_context(|| format!("opening {service} on {machine}"))?;
    let (mut ws_tx, mut ws_rx) = ws.split();
    let upload = async move {
        let mut stdin = tokio::io::stdin();
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let n = stdin.read(&mut buf).await.unwrap_or(0);
            if n == 0 {
                break;
            }
            if ws_tx
                .send(Message::Binary(buf[..n].to_vec().into()))
                .await
                .is_err()
            {
                break;
            }
        }
        let _ = ws_tx.send(Message::Close(None)).await;
    };
    let download = async move {
        let mut stdout = tokio::io::stdout();
        while let Some(Ok(msg)) = ws_rx.next().await {
            match msg {
                Message::Binary(bytes) => {
                    if stdout.write_all(&bytes).await.is_err() || stdout.flush().await.is_err() {
                        break;
                    }
                }
                Message::Close(_) => break,
                _ => {}
            }
        }
    };
    // The service closing ends the pipe; stdin closing only half-closes it.
    let upload = tokio::spawn(upload);
    download.await;
    upload.abort();
    Ok(())
}
