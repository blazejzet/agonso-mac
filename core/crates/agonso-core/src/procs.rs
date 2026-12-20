//! Processes and listening sockets, read from `/proc` (Linux).
//!
//! macOS has no `/proc`; there the callers ask `ps` and `lsof`, whose output
//! formats differ on Linux (`ps -o comm=` is a 15-character name, `lsof` is
//! often not installed). Only this user's processes can be inspected fully,
//! which is all Agonso needs.

#![cfg(target_os = "linux")]

use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    path::Path,
};

/// One process: its parent and its command line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Process {
    pub ppid: u32,
    /// `argv` (empty for kernel threads and processes that can't be read).
    pub args: Vec<String>,
}

/// Every process, by pid.
pub fn processes() -> HashMap<u32, Process> {
    let Ok(dir) = std::fs::read_dir("/proc") else {
        return HashMap::new();
    };
    dir.flatten()
        .filter_map(|entry| {
            let pid: u32 = entry.file_name().to_str()?.parse().ok()?;
            let stat = std::fs::read_to_string(entry.path().join("stat")).ok()?;
            let ppid = parse_stat_ppid(&stat)?;
            let args = std::fs::read(entry.path().join("cmdline"))
                .map(|raw| parse_cmdline(&raw))
                .unwrap_or_default();
            Some((pid, Process { ppid, args }))
        })
        .collect()
}

/// `pid (comm) state ppid …`: the name may hold spaces and parentheses, so
/// the fields are read after the last `)`.
fn parse_stat_ppid(stat: &str) -> Option<u32> {
    let rest = &stat[stat.rfind(')')? + 1..];
    let mut fields = rest.split_whitespace();
    fields.next()?; // state
    fields.next()?.parse().ok()
}

fn parse_cmdline(raw: &[u8]) -> Vec<String> {
    raw.split(|b| *b == 0)
        .filter(|a| !a.is_empty())
        .map(|a| String::from_utf8_lossy(a).into_owned())
        .collect()
}

/// Listening TCP sockets of this user's processes: (pid, local address with
/// wildcards mapped to loopback).
pub fn listening() -> Vec<(u32, SocketAddr)> {
    let mut by_inode: HashMap<u64, SocketAddr> = HashMap::new();
    for (file, v6) in [("/proc/net/tcp", false), ("/proc/net/tcp6", true)] {
        if let Ok(text) = std::fs::read_to_string(file) {
            by_inode.extend(parse_net_tcp(&text, v6));
        }
    }
    if by_inode.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let Ok(dir) = std::fs::read_dir("/proc") else {
        return out;
    };
    for entry in dir.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|p| p.parse::<u32>().ok())
        else {
            continue;
        };
        let Ok(fds) = std::fs::read_dir(entry.path().join("fd")) else {
            continue; // another user's process
        };
        for fd in fds.flatten() {
            if let Some(addr) = socket_inode(&fd.path()).and_then(|inode| by_inode.get(&inode)) {
                out.push((pid, *addr));
            }
        }
    }
    out
}

/// `socket:[12345]` → 12345.
fn socket_inode(fd: &Path) -> Option<u64> {
    let target = std::fs::read_link(fd).ok()?;
    let target = target.to_str()?;
    target
        .strip_prefix("socket:[")?
        .strip_suffix(']')?
        .parse()
        .ok()
}

/// Listening sockets of `/proc/net/tcp` (or `tcp6`), by inode.
fn parse_net_tcp(text: &str, v6: bool) -> HashMap<u64, SocketAddr> {
    text.lines()
        .skip(1)
        .filter_map(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            // sl local rem st tx:rx tr:when retrnsmt uid timeout inode …
            if fields.len() < 10 || fields[3] != "0A" {
                return None; // not LISTEN
            }
            let addr = parse_hex_addr(fields[1], v6)?;
            let inode = fields[9].parse().ok().filter(|i| *i != 0)?;
            Some((inode, addr))
        })
        .collect()
}

/// `0100007F:1F90` (IPv4) or 32 hex digits `:port` (IPv6), in the kernel's
/// byte order: each 32-bit word is little-endian.
fn parse_hex_addr(text: &str, v6: bool) -> Option<SocketAddr> {
    let (ip, port) = text.split_once(':')?;
    let port = u16::from_str_radix(port, 16).ok()?;
    let ip = if v6 {
        if ip.len() != 32 {
            return None;
        }
        let mut bytes = [0u8; 16];
        for word in 0..4 {
            let w = u32::from_str_radix(&ip[word * 8..word * 8 + 8], 16).ok()?;
            bytes[word * 4..word * 4 + 4].copy_from_slice(&w.to_le_bytes());
        }
        let ip = Ipv6Addr::from(bytes);
        if ip.is_unspecified() {
            IpAddr::V6(Ipv6Addr::LOCALHOST)
        } else if let Some(v4) = ip.to_ipv4_mapped() {
            IpAddr::V4(if v4.is_unspecified() {
                Ipv4Addr::LOCALHOST
            } else {
                v4
            })
        } else {
            IpAddr::V6(ip)
        }
    } else {
        let w = u32::from_str_radix(ip, 16).ok()?;
        let ip = Ipv4Addr::from(w.to_le_bytes());
        IpAddr::V4(if ip.is_unspecified() {
            Ipv4Addr::LOCALHOST
        } else {
            ip
        })
    };
    Some(SocketAddr::new(ip, port))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_stat_with_odd_names() {
        assert_eq!(
            parse_stat_ppid("4242 (node) S 4100 4242 4100 0 -1"),
            Some(4100)
        );
        assert_eq!(parse_stat_ppid("77 (my (weird) prog) R 1 77 77 0"), Some(1));
    }

    #[test]
    fn reads_listening_sockets() {
        let tcp = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n\
           0: 0100007F:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 5551 1 0\n\
           1: 00000000:1435 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 5552 1 0\n\
           2: 0100007F:1F90 0100007F:D2F0 01 00000000:00000000 00:00000000 00000000  1000        0 5553 1 0\n";
        let found = parse_net_tcp(tcp, false);
        assert_eq!(found.get(&5551), Some(&"127.0.0.1:8080".parse().unwrap()));
        assert_eq!(
            found.get(&5552),
            Some(&"127.0.0.1:5173".parse().unwrap()),
            "wildcard → loopback"
        );
        assert!(
            !found.contains_key(&5553),
            "an established connection is not listening"
        );

        let tcp6 = "  sl  local_address                         remote_address                        st\n\
           0: 00000000000000000000000000000000:0BB8 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 6661 1 0\n\
           1: 00000000000000000000000001000000:22B8 00000000000000000000000000000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 6662 1 0\n";
        let found = parse_net_tcp(tcp6, true);
        assert_eq!(found.get(&6661), Some(&"[::1]:3000".parse().unwrap()));
        assert_eq!(found.get(&6662), Some(&"[::1]:8888".parse().unwrap()));
    }

    #[test]
    fn this_process_is_listed() {
        let me = std::process::id();
        let all = processes();
        assert!(all.get(&me).is_some_and(|p| !p.args.is_empty()));
    }
}
