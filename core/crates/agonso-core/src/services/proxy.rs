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
/// The protocol of `service` on a machine, as it announces it (`https` gets TLS).
pub type ProtocolResolver = Arc<dyn Fn(MachineId, &str) -> Option<String> + Send + Sync>;

const MAX_HEAD: usize = 32 * 1024;

pub async fn serve(
    port: u16,
    tunnels: Tunnels,
    resolve: MachineResolver,
    protocol: ProtocolResolver,
) -> Result<()> {
    let listener = TcpListener::bind(("127.0.0.1", port)).await?;
    info!("service proxy on http://<service>.<machine>.localhost:{port}");
    loop {
        let (socket, _) = listener.accept().await?;
        let tunnels = tunnels.clone();
        let resolve = resolve.clone();
        let protocol = protocol.clone();
        tokio::spawn(async move {
            if let Err(err) = handle(socket, port, tunnels, resolve, protocol).await {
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
    protocol: ProtocolResolver,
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
    // A web page of another site may link to a service, not call it. A link
    // is a GET: a form of another site posting here (its body could be
    // commands for a service that is not a web server) is not one.
    let method = String::from_utf8_lossy(&head)
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_ascii_uppercase();
    // Opened as a page of its own, not framed inside the other site's page
    // (where that site could trick clicks on it).
    let top_level = header(&head, "sec-fetch-dest")
        .is_none_or(|d| d.trim().eq_ignore_ascii_case("document"));
    if crate::util::from_foreign_page(
        header(&head, "origin").as_deref(),
        header(&head, "sec-fetch-site").as_deref(),
        header(&head, "sec-fetch-mode").as_deref(),
        matches!(method.as_str(), "GET" | "HEAD") && top_level,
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
    if protocol(machine, &service).as_deref() == Some("https") {
        let mut remote = match super::tls::connect(remote).await {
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
        remote.write_all(&one_request(&head)).await?;
        pipe(socket, remote).await?;
    } else {
        remote.write_all(&one_request(&head)).await?;
        pipe(socket, remote).await?;
    }
    Ok(())
}

/// The request head with `Connection: close`, unless it asks for an upgrade
/// (WebSocket). Only the first request of a connection is checked above; this
/// way there is no second one on the same connection that nobody looked at.
fn one_request(head: &[u8]) -> Vec<u8> {
    if header(head, "upgrade").is_some() {
        return head.to_vec();
    }
    let Some(end) = head.windows(4).position(|w| w == b"\r\n\r\n") else {
        return head.to_vec();
    };
    let (lines, rest) = (&head[..end], &head[end + 4..]);
    let mut out = Vec::with_capacity(head.len() + 24);
    for (index, line) in lines.split(|b| *b == b'\n').enumerate() {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        let name = line.split(|b| *b == b':').next().unwrap_or_default();
        if index > 0
            && (name.eq_ignore_ascii_case(b"connection")
                || name.eq_ignore_ascii_case(b"keep-alive")
                || name.eq_ignore_ascii_case(b"proxy-connection"))
        {
            continue;
        }
        out.extend_from_slice(line);
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b"Connection: close\r\n\r\n");
    out.extend_from_slice(rest);
    out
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
    // Not `.agonso`: nothing makes browsers resolve it locally, so a network's
    // DNS server could answer it and rebind it (the SSH names `x.agonso` are
    // aliases in ~/.ssh/config, never looked up).
    let host = host.strip_suffix(".localhost")?;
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
    fn one_request_per_connection_unless_upgrading() {
        let head = b"GET /x HTTP/1.1\r\nHost: web.studio.localhost\r\nConnection: keep-alive\r\nAccept: */*\r\n\r\nbody";
        let out = String::from_utf8(one_request(head)).unwrap();
        assert_eq!(
            out,
            "GET /x HTTP/1.1\r\nHost: web.studio.localhost\r\nAccept: */*\r\nConnection: close\r\n\r\nbody"
        );
        let ws = b"GET /hmr HTTP/1.1\r\nHost: web.studio.localhost\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\n";
        assert_eq!(one_request(ws), ws.to_vec());
    }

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
        assert_eq!(parse_host("web.studio.agonso"), None);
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
