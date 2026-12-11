//! By-name HTTP proxy: services instead of IP addresses.
//!
//! Browsers resolve every `*.localhost` name to 127.0.0.1, so a single local
//! port can serve all HTTP services in the circle:
//!
//! `http://web.studio.localhost:7780/` → service `web` on machine `studio`.
//!
//! The proxy only reads the request head to find the `Host` header, then
//! pipes raw bytes, so WebSockets and streaming responses work unchanged.

use std::sync::Arc;

use anyhow::Result;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};
use tracing::{info, warn};

use super::tunnel::{Tunnels, pipe};
use crate::MachineId;

/// Maps a machine label (slug) to its id.
pub type MachineResolver = Arc<dyn Fn(&str) -> Option<MachineId> + Send + Sync>;

const MAX_HEAD: usize = 32 * 1024;

pub async fn serve(port: u16, tunnels: Tunnels, resolve: MachineResolver) -> Result<()> {
    let listener = TcpListener::bind(("127.0.0.1", port)).await?;
    info!("service proxy on http://<service>.<machine>.localhost:{port}");
    loop {
        let (socket, _) = listener.accept().await?;
        let tunnels = tunnels.clone();
        let resolve = resolve.clone();
        tokio::spawn(async move {
            if let Err(err) = handle(socket, port, tunnels, resolve).await {
                warn!("proxy: {err:#}");
            }
        });
    }
}

async fn handle(
    mut socket: TcpStream,
    port: u16,
    tunnels: Tunnels,
    resolve: MachineResolver,
) -> Result<()> {
    let mut head = Vec::with_capacity(4096);
    let mut buf = [0u8; 4096];
    loop {
        let n = socket.read(&mut buf).await?;
        if n == 0 {
            return Ok(());
        }
        head.extend_from_slice(&buf[..n]);
        if head.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
        if head.len() > MAX_HEAD {
            return respond(&mut socket, 431, "request head too large").await;
        }
    }

    let Some(host) = header(&head, "host") else {
        return respond(&mut socket, 400, "missing Host header").await;
    };
    // A web page of another site may link to a service, not call it.
    if crate::util::from_foreign_page(
        header(&head, "origin").as_deref(),
        header(&head, "sec-fetch-site").as_deref(),
        header(&head, "sec-fetch-mode").as_deref(),
        true,
    ) {
        return respond(
            &mut socket,
            403,
            "Agonso services do not answer web pages from other sites\n",
        )
        .await;
    }
    let Some((service, machine_label)) = parse_host(&host) else {
        let help = format!(
            "Agonso service proxy.\nUse http://<service>.<machine>.localhost:{port}/ (got Host: {host})\n"
        );
        return respond(&mut socket, 404, &help).await;
    };
    let Some(machine) = resolve(&machine_label) else {
        return respond(
            &mut socket,
            404,
            &format!("no machine named '{machine_label}' in the circle\n"),
        )
        .await;
    };
    let mut remote = match tunnels.connect(machine, &service).await {
        Ok(remote) => remote,
        Err(err) => {
            return respond(
                &mut socket,
                502,
                &format!("{service}.{machine_label}: {err:#}\n"),
            )
            .await;
        }
    };
    remote.write_all(&head).await?;
    pipe(socket, remote).await?;
    Ok(())
}

fn header(head: &[u8], wanted: &str) -> Option<String> {
    let text = String::from_utf8_lossy(head);
    text.lines()
        .skip(1)
        .take_while(|l| !l.is_empty())
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.trim()
                .eq_ignore_ascii_case(wanted)
                .then(|| value.trim().to_string())
        })
}

/// `web.studio.localhost:7780` → (`web`, `studio`);
/// `web.shop.studio.localhost` → (`web.shop`, `studio`). The machine is always
/// the last label.
fn parse_host(host: &str) -> Option<(String, String)> {
    let host = host
        .rsplit_once(':')
        .map(|(h, _)| h)
        .unwrap_or(host)
        .to_lowercase();
    // Only names that can only mean "this computer" are accepted, so a web
    // page using DNS rebinding (Host: something.attacker.com) gets nothing.
    let host = host
        .strip_suffix(".localhost")
        .or_else(|| host.strip_suffix(".agonso"))?;
    let (service, machine) = host.rsplit_once('.')?;
    if service.is_empty() || machine.is_empty() {
        return None;
    }
    Some((service.to_string(), machine.to_string()))
}

async fn respond(socket: &mut TcpStream, status: u16, body: &str) -> Result<()> {
    let reason = match status {
        400 => "Bad Request",
        404 => "Not Found",
        403 => "Forbidden",
        431 => "Request Header Fields Too Large",
        _ => "Bad Gateway",
    };
    let response = format!(
        "HTTP/1.1 {status} {reason}\r\ncontent-type: text/plain; charset=utf-8\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    socket.write_all(response.as_bytes()).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hosts() {
        assert_eq!(
            parse_host("web.studio.localhost:7780"),
            Some(("web".into(), "studio".into()))
        );
        assert_eq!(
            parse_host("Web.Studio.localhost"),
            Some(("web".into(), "studio".into()))
        );
        assert_eq!(parse_host("localhost:7780"), None);
        assert_eq!(parse_host("web.studio.attacker.com"), None);
        assert_eq!(
            parse_host("web.studio.agonso"),
            Some(("web".into(), "studio".into()))
        );
        assert_eq!(
            parse_host("web.shop.studio.localhost"),
            Some(("web.shop".into(), "studio".into()))
        );
        let head = b"GET / HTTP/1.1\r\nHost: web.mini.localhost:7780\r\nAccept: */*\r\n\r\n";
        assert_eq!(
            header(head, "host").as_deref(),
            Some("web.mini.localhost:7780")
        );
    }
}
