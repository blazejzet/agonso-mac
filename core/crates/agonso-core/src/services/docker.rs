//! Docker provider: suggests containers' published ports as services.
//!
//! Containers from a Compose project are named `<service>.<project>`, so on
//! other machines they read as `web.shop.studio` (service.project.machine).
//! Discovery only *suggests*; exposing stays an explicit user action.

use anyhow::{Context, Result};
use serde::Deserialize;

use super::{ServiceInfo, ServiceProvider, Visibility};

pub struct DockerProvider {
    engine: String,
}

impl DockerProvider {
    pub fn new(engine: impl Into<String>) -> Self {
        Self {
            engine: engine.into(),
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct PsLine {
    names: String,
    ports: String,
    #[serde(default)]
    labels: String,
    #[serde(default)]
    image: String,
}

impl ServiceProvider for DockerProvider {
    fn id(&self) -> &'static str {
        "docker"
    }

    fn discover(&self) -> Result<Vec<ServiceInfo>> {
        let output = std::process::Command::new(&self.engine)
            .args(["ps", "--format", "{{json .}}"])
            .stderr(std::process::Stdio::null())
            .output()
            .context("running docker ps")?;
        if !output.status.success() {
            return Ok(Vec::new()); // engine not running: nothing to suggest
        }
        let mut services = Vec::new();
        for line in String::from_utf8_lossy(&output.stdout).lines() {
            let Ok(ps) = serde_json::from_str::<PsLine>(line) else {
                continue;
            };
            let base = service_name(&ps);
            let ports = published_ports(&ps.ports);
            for (index, (host, port, container_port)) in ports.iter().enumerate() {
                let name = if ports.len() == 1 || index == 0 {
                    base.clone()
                } else {
                    format!("{base}-{container_port}")
                };
                services.push(ServiceInfo {
                    name,
                    host: host.clone(),
                    port: *port,
                    visibility: Visibility::Circle,
                    provider: "docker".into(),
                    protocol: guess_protocol(*container_port),
                    description: Some(format!("{} ({})", ps.names, ps.image)),
                });
            }
        }
        Ok(services)
    }
}

/// `web` + compose project `shop` → `web.shop`; plain containers keep their name.
fn service_name(ps: &PsLine) -> String {
    let label = |key: &str| {
        ps.labels.split(',').find_map(|kv| {
            kv.split_once('=')
                .filter(|(k, _)| *k == key)
                .map(|(_, v)| v.to_string())
        })
    };
    let raw = match (
        label("com.docker.compose.service"),
        label("com.docker.compose.project"),
    ) {
        (Some(service), Some(project)) => format!("{}.{}", sanitize(&service), sanitize(&project)),
        _ => sanitize(ps.names.split(',').next().unwrap_or("container")),
    };
    if raw.is_empty() {
        "container".into()
    } else {
        raw
    }
}

fn sanitize(s: &str) -> String {
    let slug = crate::util::slugify(s);
    slug.trim_matches('-').to_string()
}

/// Parse `0.0.0.0:8080->80/tcp, [::]:8080->80/tcp, 127.0.0.1:5432->5432/tcp`.
fn published_ports(ports: &str) -> Vec<(String, u16, u16)> {
    let mut out: Vec<(String, u16, u16)> = Vec::new();
    for part in ports.split(',').map(str::trim) {
        let Some((host_side, container_side)) = part.split_once("->") else {
            continue;
        };
        if !container_side.ends_with("/tcp") {
            continue;
        }
        let Some((host_ip, host_port)) = host_side.rsplit_once(':') else {
            continue;
        };
        let (Ok(host_port), Ok(container_port)) = (
            host_port.parse::<u16>(),
            container_side.trim_end_matches("/tcp").parse::<u16>(),
        ) else {
            continue;
        };
        let host = if host_ip.contains("::") || host_ip == "0.0.0.0" {
            "127.0.0.1".to_string()
        } else {
            host_ip.to_string()
        };
        if !out.iter().any(|(_, p, _)| *p == host_port) {
            out.push((host, host_port, container_port));
        }
    }
    out
}

fn guess_protocol(container_port: u16) -> String {
    match container_port {
        80 | 443 | 3000 | 4000 | 5000 | 5173 | 8000 | 8080 | 8888 | 9000 => "http",
        11434 | 1234 => "openai",
        _ => "tcp",
    }
    .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ports_and_names() {
        let ports = published_ports(
            "0.0.0.0:8080->80/tcp, [::]:8080->80/tcp, 127.0.0.1:5432->5432/tcp, 53/udp",
        );
        assert_eq!(
            ports,
            vec![
                ("127.0.0.1".into(), 8080, 80),
                ("127.0.0.1".into(), 5432, 5432)
            ]
        );
        let ps = PsLine {
            names: "shop-web-1".into(),
            ports: String::new(),
            labels: "com.docker.compose.project=shop,com.docker.compose.service=web".into(),
            image: "nginx".into(),
        };
        assert_eq!(service_name(&ps), "web.shop");
    }
}
