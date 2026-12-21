//! Services: local TCP ports made reachable by name on other circle machines.
//!
//! Security principle 2: *nothing is shared by default*. A port becomes a
//! service only when the user exposes it, and only to the machines chosen.
//!
//! * [`ServiceRegistry`] — services this machine exposes (persisted).
//! * [`ServiceProvider`] — sources of *candidate* services (manual entry today,
//!   Docker containers, LM Studio, DeepFellow ... later). Providers suggest;
//!   the user still exposes explicitly.
//! * [`tunnel`] — opening a byte stream to `service` on `machine`.
//! * [`forward`] — local listeners (`127.0.0.1:port`) that tunnel to a remote service.
//! * [`proxy`] — one HTTP port routing `service.machine.localhost` by Host header.
//! * [`tls`] — the proxy's TLS towards services that speak HTTPS.
//! * [`keyed`] — API keys Agonso adds to requests for local services.

pub mod docker;
pub mod forward;
pub mod keyed;
pub mod ports;
pub mod proxy;
pub mod tls;
pub mod tunnel;

use std::{
    net::SocketAddr,
    path::PathBuf,
    sync::{Arc, RwLock},
};

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};

use crate::{
    MachineId,
    util::{read_json, write_json},
};

/// Who may use a service.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Visibility {
    /// Every machine in the circle.
    Circle,
    /// Only the listed machines.
    Machines { ids: Vec<MachineId> },
}

impl Visibility {
    pub fn allows(&self, machine: &MachineId) -> bool {
        match self {
            Visibility::Circle => true,
            Visibility::Machines { ids } => ids.contains(machine),
        }
    }
}

/// A service exposed by a machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceInfo {
    /// DNS-label style name, unique per machine (`web`, `postgres`, `lmstudio`).
    pub name: String,
    /// Where the service listens locally (usually 127.0.0.1).
    pub host: String,
    pub port: u16,
    pub visibility: Visibility,
    /// Which provider created it (`manual`, `docker`, ...).
    pub provider: String,
    /// Protocol hint for user interfaces and the proxy (`http`, `https`, `tcp`, `openai`).
    /// `https`: the proxy serves it as HTTP and speaks TLS to it.
    #[serde(default = "default_protocol")]
    pub protocol: String,
    #[serde(default)]
    pub description: Option<String>,
}

fn default_protocol() -> String {
    "tcp".to_string()
}

impl ServiceInfo {
    pub fn target(&self) -> Result<SocketAddr> {
        let host = match self.host.trim_start_matches('[').trim_end_matches(']') {
            "localhost" => "127.0.0.1",
            other => other,
        };
        let ip: std::net::IpAddr = host
            .parse()
            .map_err(|_| anyhow::anyhow!("'{}' is not an IP address", self.host))?;
        Ok(SocketAddr::new(ip, self.port))
    }
}

/// A source of candidate services.
///
/// Implementations discover things worth exposing (a Docker container's
/// published port, an OpenAI-compatible model server) and return them as
/// suggestions with `visibility` left to the user.
pub trait ServiceProvider: Send + Sync {
    /// Stable identifier (`manual`, `docker`, `lmstudio`, ...).
    fn id(&self) -> &'static str;
    /// Candidate services currently available on this machine.
    fn discover(&self) -> Result<Vec<ServiceInfo>>;
}

/// The trivial provider: services typed in by the user. It never suggests.
pub struct ManualProvider;

impl ServiceProvider for ManualProvider {
    fn id(&self) -> &'static str {
        "manual"
    }
    fn discover(&self) -> Result<Vec<ServiceInfo>> {
        Ok(Vec::new())
    }
}

/// Validate a service name: one or more labels separated by dots
/// (`web`, or `web.shop` for service `web` of project `shop`).
pub fn validate_service_name(name: &str) -> Result<()> {
    if name.len() > 80 || name.split('.').any(|label| validate_label(label).is_err()) {
        bail!("service name '{name}' must be labels of a-z, 0-9 and '-' separated by dots");
    }
    Ok(())
}

/// Validate a single label.
pub fn validate_label(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name.len() <= 40
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !name.starts_with('-')
        && !name.ends_with('-');
    if !ok {
        bail!("'{name}' must be 1-40 characters of a-z, 0-9 and '-'");
    }
    Ok(())
}

/// Services exposed by this machine.
#[derive(Clone)]
pub struct ServiceRegistry {
    path: PathBuf,
    services: Arc<RwLock<Vec<ServiceInfo>>>,
    /// Agonso's own local ports: never a service, whoever asks (see [`check_exposable`]).
    reserved: Arc<RwLock<Vec<u16>>>,
}

fn bare_host(host: &str) -> &str {
    host.trim().trim_start_matches('[').trim_end_matches(']')
}

/// Whether `host` is this machine (loopback, or "any address").
pub fn is_local_host(host: &str) -> bool {
    let host = bare_host(host);
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|a| a.to_canonical().is_loopback() || a.to_canonical().is_unspecified())
}

/// Agonso's own ports are not services: the control API gives full control of
/// this machine, and the proxy and model gateway would let another machine
/// act from here. Link-local addresses (cloud metadata) are refused too.
/// An IPv4 address written as IPv6 (`::ffff:127.0.0.1`) is the IPv4 address.
pub fn check_exposable(own: &[u16], host: &str, port: u16) -> Result<()> {
    let local = is_local_host(host);
    let host = bare_host(host);
    let address = host
        .parse::<std::net::IpAddr>()
        .ok()
        .map(|a| a.to_canonical());
    anyhow::ensure!(
        !(local && port != 0 && own.contains(&port)),
        "port {port} is Agonso's own and can't be shared as a service"
    );
    let link_local = match address {
        Some(std::net::IpAddr::V4(a)) => a.is_link_local(),
        Some(std::net::IpAddr::V6(a)) => (a.segments()[0] & 0xffc0) == 0xfe80,
        None => false,
    };
    anyhow::ensure!(
        !link_local,
        "{host} is a link-local address and can't be shared as a service"
    );
    Ok(())
}

impl ServiceRegistry {
    pub fn load(path: PathBuf) -> Result<Self> {
        let services = read_json::<Vec<ServiceInfo>>(&path)?.unwrap_or_default();
        Ok(Self {
            path,
            services: Arc::new(RwLock::new(services)),
            reserved: Arc::default(),
        })
    }

    /// Set Agonso's own ports. Services already registered on them are dropped.
    pub fn reserve(&self, ports: &[u16]) {
        *self.reserved.write().unwrap() = ports.iter().copied().filter(|p| *p != 0).collect();
        let before = self.services.read().unwrap().len();
        self.services
            .write()
            .unwrap()
            .retain(|s| check_exposable(ports, &s.host, s.port).is_ok());
        if self.services.read().unwrap().len() != before {
            let _ = self.save();
        }
    }

    fn check(&self, service: &ServiceInfo) -> Result<()> {
        check_exposable(&self.reserved.read().unwrap(), &service.host, service.port)
    }

    pub fn list(&self) -> Vec<ServiceInfo> {
        self.services.read().unwrap().clone()
    }

    /// Services `machine` is allowed to see and use.
    pub fn visible_to(&self, machine: &MachineId) -> Vec<ServiceInfo> {
        self.list()
            .into_iter()
            .filter(|s| s.visibility.allows(machine))
            .collect()
    }

    pub fn get(&self, name: &str) -> Option<ServiceInfo> {
        self.services
            .read()
            .unwrap()
            .iter()
            .find(|s| s.name == name)
            .cloned()
    }

    /// Expose (or update) a service.
    pub fn expose(&self, service: ServiceInfo) -> Result<ServiceInfo> {
        validate_service_name(&service.name)?;
        service.target()?;
        self.check(&service)?;
        {
            let mut services = self.services.write().unwrap();
            services.retain(|s| s.name != service.name);
            services.push(service.clone());
            services.sort_by(|a, b| a.name.cmp(&b.name));
        }
        self.save()?;
        Ok(service)
    }

    /// Replace every service from `provider` with `services` (used for
    /// services Agonso manages automatically). Saves only on change.
    pub fn sync_provider(&self, provider: &str, services: Vec<ServiceInfo>) -> Result<bool> {
        let changed = {
            let mut current = self.services.write().unwrap();
            let mut next: Vec<ServiceInfo> = current
                .iter()
                .filter(|s| s.provider != provider)
                .cloned()
                .collect();
            for service in services {
                if validate_service_name(&service.name).is_ok()
                    && self.check(&service).is_ok()
                    && !next.iter().any(|s| s.name == service.name)
                {
                    next.push(service);
                }
            }
            next.sort_by(|a, b| a.name.cmp(&b.name));
            let changed = *current != next;
            *current = next;
            changed
        };
        if changed {
            self.save()?;
        }
        Ok(changed)
    }

    pub fn unexpose(&self, name: &str) -> Result<bool> {
        let removed = {
            let mut services = self.services.write().unwrap();
            let before = services.len();
            services.retain(|s| s.name != name);
            before != services.len()
        };
        self.save()?;
        Ok(removed)
    }

    fn save(&self) -> Result<()> {
        write_json(&self.path, &*self.services.read().unwrap())
    }
}
