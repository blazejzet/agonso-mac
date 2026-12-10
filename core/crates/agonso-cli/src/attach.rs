//! Attach the local terminal to an agent session (raw mode, detach with Ctrl-]).

use std::io::{Read, Write};

use agonso_core::{
    agents::attach::{ClientMsg, ServerMsg},
    control::client::ControlClient,
};
use anyhow::{Context, Result};
use futures_util::{SinkExt, StreamExt};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;

/// Ctrl-] — the traditional telnet escape.
const DETACH_KEY: u8 = 0x1d;

/// Restores the terminal even if we exit through `?`.
struct RawGuard;

impl RawGuard {
    fn enable() -> Result<Self> {
        crossterm::terminal::enable_raw_mode().context("enabling raw terminal mode")?;
        Ok(Self)
    }
}

impl Drop for RawGuard {
    fn drop(&mut self) {
        let _ = crossterm::terminal::disable_raw_mode();
    }
}

pub async fn run(client: &ControlClient, machine: &str, id: &str) -> Result<()> {
    let (cols, rows) = crossterm::terminal::size().unwrap_or((120, 36));
    let url = client.attach_url(machine, id, cols, rows);
    let (ws, _) = tokio_tungstenite::connect_async(url.as_str())
        .await
        .context("attaching to the session")?;
    let (mut ws_tx, mut ws_rx) = ws.split();

    let guard = RawGuard::enable()?;

    // Keyboard → channel (stdin reads block, so they get their own thread).
    let (key_tx, mut key_rx) = mpsc::channel::<Vec<u8>>(64);
    std::thread::spawn(move || {
        let mut stdin = std::io::stdin();
        let mut buf = [0u8; 1024];
        loop {
            match stdin.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    if key_tx.blocking_send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
            }
        }
    });

    let mut winch = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::window_change())?;
    let mut stdout = std::io::stdout();
    let mut exit_code: Option<Option<i32>> = None;

    loop {
        tokio::select! {
            message = ws_rx.next() => {
                let Some(Ok(message)) = message else { break };
                let Message::Binary(bytes) = message else { continue };
                match ServerMsg::decode(&bytes)? {
                    ServerMsg::Output(data) => {
                        stdout.write_all(&data)?;
                        stdout.flush()?;
                    }
                    ServerMsg::Exit(code) => {
                        exit_code = Some(code);
                        break;
                    }
                }
            }
            keys = key_rx.recv() => {
                let Some(keys) = keys else { break };
                if let Some(pos) = keys.iter().position(|b| *b == DETACH_KEY) {
                    if pos > 0 {
                        let msg = ClientMsg::Input(keys[..pos].to_vec().into());
                        ws_tx.send(Message::Binary(msg.encode().into())).await?;
                    }
                    let _ = ws_tx.send(Message::Binary(ClientMsg::Detach.encode().into())).await;
                    break;
                }
                let msg = ClientMsg::Input(keys.into());
                ws_tx.send(Message::Binary(msg.encode().into())).await?;
            }
            _ = winch.recv() => {
                if let Ok((cols, rows)) = crossterm::terminal::size() {
                    let msg = ClientMsg::Resize { cols, rows };
                    ws_tx.send(Message::Binary(msg.encode().into())).await?;
                }
            }
        }
    }
    let _ = ws_tx.close().await;
    drop(guard);
    match exit_code {
        Some(Some(code)) => eprintln!("\r\n[session ended with exit code {code}]"),
        Some(None) => eprintln!("\r\n[session ended]"),
        None => eprintln!(
            "\r\n[detached — the session keeps running; reattach with `agonso agent attach {id}`]"
        ),
    }
    // The stdin thread may still be blocked on read; exit promptly.
    std::process::exit(0);
}
