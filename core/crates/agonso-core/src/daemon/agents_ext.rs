//! Peeking at a session's recent output without attaching interactively.
//!
//! The session's machine renders its terminal (see [`crate::agents::screen`]);
//! machines older than 0.6.2 can only send raw output, which is stripped of
//! escape codes here instead.

use std::time::Duration;

use anyhow::Result;

use super::Daemon;
use crate::{
    agents::attach::{ClientMsg, ServerMsg},
    control::types::SessionPeek,
    util::strip_ansi,
};

/// How long to wait for more output after the scrollback arrives.
const SETTLE: Duration = Duration::from_millis(300);
const OVERALL: Duration = Duration::from_secs(3);

impl Daemon {
    /// The last `max_bytes` of what a session's terminal shows, as plain text.
    pub async fn agent_peek(
        &self,
        machine: &str,
        id: &str,
        max_bytes: usize,
    ) -> Result<SessionPeek> {
        let target = self.resolve_machine(machine)?;
        if target == self.id() {
            return self.agent_peek_local(id, max_bytes);
        }
        let request = crate::net::Request::AgentPeek {
            id: id.into(),
            bytes: max_bytes.min(u32::MAX as usize) as u32,
        };
        match self.node.request(target, &request).await {
            Ok(crate::net::Response::Peek(peek)) => return Ok(peek),
            Ok(crate::net::Response::Error { message }) if !message.contains("decoding") => {
                anyhow::bail!("{message}")
            }
            // An older machine that doesn't know the request: raw output.
            _ => {}
        }
        self.agent_peek_raw(machine, id, max_bytes).await
    }

    pub(super) fn agent_peek_local(&self, id: &str, max_bytes: usize) -> Result<SessionPeek> {
        let (text, exit) = self.sessions.peek(id, max_bytes)?;
        Ok(SessionPeek {
            text,
            exited: exit.is_some(),
            exit_code: exit.flatten(),
        })
    }

    /// Peek through an attachment, stripping escape codes from raw output.
    async fn agent_peek_raw(
        &self,
        machine: &str,
        id: &str,
        max_bytes: usize,
    ) -> Result<SessionPeek> {
        let mut handle = self
            .agent_attach_with(machine, id, 0, 0, Some(max_bytes))
            .await?;
        let mut raw = Vec::new();
        let mut exited: Option<Option<i32>> = None;
        let deadline = tokio::time::Instant::now() + OVERALL;
        loop {
            let wait = if raw.is_empty() {
                deadline.saturating_duration_since(tokio::time::Instant::now())
            } else {
                SETTLE
            };
            match tokio::time::timeout(wait, handle.output.recv()).await {
                Ok(Some(ServerMsg::Output(bytes))) => raw.extend_from_slice(&bytes),
                Ok(Some(ServerMsg::Exit(code))) => {
                    exited = Some(code);
                    break;
                }
                Ok(None) | Err(_) => break,
            }
            if tokio::time::Instant::now() >= deadline {
                break;
            }
        }
        let _ = handle.input.send(ClientMsg::Detach).await;
        let start = raw.len().saturating_sub(max_bytes);
        Ok(SessionPeek {
            text: strip_ansi(&String::from_utf8_lossy(&raw[start..])),
            exited: exited.is_some(),
            exit_code: exited.flatten(),
        })
    }
}

#[cfg(test)]
mod tests {
    use crate::util::strip_ansi;

    #[test]
    fn strips_escapes() {
        assert_eq!(strip_ansi("\x1b[1;32mok\x1b[0m\r\nnext"), "ok\nnext");
        assert_eq!(strip_ansi("progress 10%\rprogress 100%"), "progress 100%");
    }
}
