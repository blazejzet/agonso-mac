//! Which TCP ports a process tree listens on.
//!
//! Used to make dev servers that an agent session starts (`npm run dev` on
//! 5173, ...) reachable on the machine that started the session, without
//! anyone exposing or forwarding them by hand.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    time::Duration,
};

/// A listening socket.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Listener {
    pub pid: u32,
    /// Address to connect to locally (wildcards mapped to loopback).
    pub addr: SocketAddr,
}

/// All listening TCP sockets of this user's processes (`/proc` on Linux).
#[cfg(target_os = "linux")]
pub fn listening() -> Vec<Listener> {
    let mut seen = HashSet::new();
    crate::procs::listening()
        .into_iter()
        .filter(|l| seen.insert(*l))
        .map(|(pid, addr)| Listener { pid, addr })
        .collect()
}

/// All listening TCP sockets of this user's processes (`lsof`).
#[cfg(not(target_os = "linux"))]
pub fn listening() -> Vec<Listener> {
    let Ok(out) = std::process::Command::new("/usr/sbin/lsof")
        .args(["-nP", "-iTCP", "-sTCP:LISTEN", "-FpPn"])
        .output()
    else {
        return Vec::new();
    };
    parse_lsof(&String::from_utf8_lossy(&out.stdout))
}

/// Parse `lsof -F pPn` output (`p<pid>`, `P<proto>`, `n<addr>` lines).
#[cfg_attr(target_os = "linux", allow(dead_code))]
fn parse_lsof(text: &str) -> Vec<Listener> {
    let mut pid = None;
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for line in text.lines() {
        let (tag, value) = line.split_at(line.len().min(1));
        match tag {
            "p" => pid = value.parse::<u32>().ok(),
            "n" => {
                let (Some(pid), Some(addr)) = (pid, parse_addr(value)) else {
                    continue;
                };
                if seen.insert((pid, addr)) {
                    out.push(Listener { pid, addr });
                }
            }
            _ => {}
        }
    }
    out
}

/// `127.0.0.1:5173`, `[::1]:5173`, `*:3000` → a connectable address.
#[cfg_attr(target_os = "linux", allow(dead_code))]
fn parse_addr(value: &str) -> Option<SocketAddr> {
    let (host, port) = value.rsplit_once(':')?;
    let port: u16 = port.parse().ok()?;
    let ip = match host.trim_start_matches('[').trim_end_matches(']') {
        "*" | "0.0.0.0" => IpAddr::V4(Ipv4Addr::LOCALHOST),
        "::" => IpAddr::V6(Ipv6Addr::LOCALHOST),
        other => other.parse().ok()?,
    };
    Some(SocketAddr::new(ip, port))
}

/// Parent of every process (`/proc` on Linux).
#[cfg(target_os = "linux")]
pub fn process_parents() -> HashMap<u32, u32> {
    crate::procs::processes()
        .into_iter()
        .map(|(pid, p)| (pid, p.ppid))
        .collect()
}

/// Parent of every process (`ps`).
#[cfg(not(target_os = "linux"))]
pub fn process_parents() -> HashMap<u32, u32> {
    let Ok(out) = std::process::Command::new("/bin/ps")
        .args(["-axo", "pid=,ppid="])
        .output()
    else {
        return HashMap::new();
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            Some((parts.next()?.parse().ok()?, parts.next()?.parse().ok()?))
        })
        .collect()
}

/// For each root pid, the listeners owned by it or its descendants, by port
/// (a port listened on both IPv4 and IPv6 appears once, IPv4 preferred).
pub fn ports_of_trees(
    roots: &[u32],
    parents: &HashMap<u32, u32>,
    listeners: &[Listener],
) -> HashMap<u32, BTreeMap<u16, SocketAddr>> {
    let mut result: HashMap<u32, BTreeMap<u16, SocketAddr>> = HashMap::new();
    for listener in listeners {
        // Walk up from the listener to see which root (if any) owns it.
        let mut current = listener.pid;
        for _ in 0..64 {
            if roots.contains(&current) {
                let ports = result.entry(current).or_default();
                let keep = ports
                    .get(&listener.addr.port())
                    .is_none_or(|existing| existing.is_ipv6() && listener.addr.is_ipv4());
                if keep {
                    ports.insert(listener.addr.port(), listener.addr);
                }
                break;
            }
            match parents.get(&current) {
                Some(&parent) if parent > 1 && parent != current => current = parent,
                _ => break,
            }
        }
    }
    result
}

/// Whether something on `addr` answers HTTP (cheap local probe).
pub async fn speaks_http(addr: SocketAddr) -> bool {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let probe = async {
        let mut stream = tokio::net::TcpStream::connect(addr).await.ok()?;
        stream
            .write_all(b"HEAD / HTTP/1.0\r\nHost: localhost\r\n\r\n")
            .await
            .ok()?;
        let mut buf = [0u8; 5];
        stream.read_exact(&mut buf).await.ok()?;
        Some(&buf == b"HTTP/")
    };
    tokio::time::timeout(Duration::from_millis(800), probe)
        .await
        .ok()
        .flatten()
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_lsof_and_maps_trees() {
        let text = "p100\nPTCP\nn127.0.0.1:5173\nn[::1]:5173\np200\nPTCP\nn*:3000\np300\nPTCP\nn[::1]:9000\np999\nn*:22\n";
        let listeners = parse_lsof(text);
        assert_eq!(listeners.len(), 5);
        assert_eq!(listeners[2].addr, "127.0.0.1:3000".parse().unwrap());
        assert_eq!(listeners[3].addr, "[::1]:9000".parse().unwrap());

        // 10 = session shell → 100 (vite), 200 (node) → 300 (child)
        let parents: HashMap<u32, u32> =
            [(10, 1), (100, 10), (200, 10), (300, 200), (999, 1)].into();
        let trees = ports_of_trees(&[10], &parents, &listeners);
        let ports = &trees[&10];
        assert_eq!(
            ports.keys().copied().collect::<Vec<_>>(),
            [3000, 5173, 9000]
        );
        assert!(ports[&5173].is_ipv4());
        assert!(!trees.values().any(|p| p.contains_key(&22)));
    }
}
