//! `agonso doctor`: a quick health report, meant for field tests and support.

use std::time::Duration;

use super::Daemon;
use crate::control::types::{DoctorCheck, DoctorReport};

fn check(name: &str, status: &str, detail: impl Into<String>) -> DoctorCheck {
    DoctorCheck {
        name: name.into(),
        status: status.into(),
        detail: detail.into(),
    }
}

impl Daemon {
    pub async fn doctor(&self) -> DoctorReport {
        let config = self.config();
        let mut checks = Vec::new();
        // Right after start-up the endpoint may still be finding its relay.
        self.node.wait_online(Duration::from_secs(5)).await;

        // Rendezvous (only needed while pairing).
        let rendezvous_problem = if config.rendezvous_url.trim().is_empty() {
            Some(
                "no rendezvous set — pairing needs one (agonso config set rendezvous-url …)".into(),
            )
        } else {
            crate::edition::check_endpoint(&config.rendezvous_url)
                .err()
                .map(|e| format!("{e:#}"))
        };
        // The configured address, then its mirror; the one that answered is shown.
        let base = config
            .rendezvous_url
            .trim()
            .trim_end_matches('/')
            .to_string();
        let reached = if rendezvous_problem.is_some() {
            None
        } else {
            match reqwest::Client::builder()
                .timeout(Duration::from_secs(5))
                .build()
            {
                Ok(client) => crate::mirrors::first_ok(
                    &base,
                    |_| true,
                    |base| {
                        let client = client.clone();
                        async move {
                            match client.get(format!("{base}/healthz")).send().await {
                                Ok(r) if r.status().is_success() => Ok(base),
                                _ => Err(()),
                            }
                        }
                    },
                )
                .await
                .ok(),
                Err(_) => None,
            }
        };
        checks.push(if let Some(problem) = rendezvous_problem {
            check("Rendezvous", "warn", problem)
        } else if let Some(reached) = reached {
            let how = if reached == base {
                format!("{base} reachable")
            } else {
                format!("{reached} reachable ({base} is not from this network)")
            };
            check("Rendezvous", "ok", how)
        } else {
            check(
                "Rendezvous",
                "warn",
                format!(
                    "{} not reachable — pairing will fail, existing circles still work",
                    config.rendezvous_url
                ),
            )
        });

        // Network addresses.
        let addr = self.node.addr();
        let direct: Vec<String> = addr.ip_addrs().map(|a| a.to_string()).collect();
        match addr.relay_urls().next() {
            Some(relay) => {
                let relay = relay.to_string();
                let relay = relay.trim_end_matches('/').trim_end_matches('.');
                checks.push(check("Relay", "ok", format!("home relay {relay}")))
            }
            None if config.disable_relay => checks.push(check(
                "Relay",
                "warn",
                "relays disabled; only direct connections",
            )),
            None if config.relay_problem().is_some() => checks.push(check(
                "Relay",
                "warn",
                format!(
                    "{}; only direct connections",
                    config.relay_problem().unwrap_or_default()
                ),
            )),
            None => checks.push(check(
                "Relay",
                "fail",
                "no home relay — machines behind strict NATs won't reach this one",
            )),
        }
        checks.push(if direct.is_empty() {
            check("Direct addresses", "warn", "none known yet")
        } else {
            check("Direct addresses", "ok", direct.join(", "))
        });

        // Circle members.
        match self.circle_state() {
            None => checks.push(check(
                "Circle",
                "warn",
                "not in a circle yet (agonso pair / agonso add)",
            )),
            Some(state) => {
                checks.push(check(
                    "Circle",
                    "ok",
                    format!("'{}' with {} machine(s)", state.name, state.members.len()),
                ));
                for id in state.members.keys().filter(|id| **id != self.id()) {
                    let view = self.machine_view(id).await;
                    let label = format!("Peer {}", view.name);
                    if view.online {
                        let latency = view
                            .latency_ms
                            .map(|ms| format!(", {ms} ms"))
                            .unwrap_or_default();
                        let connection = view
                            .connection
                            .clone()
                            .unwrap_or_else(|| "connected".into());
                        let mut status = if connection == "relay" { "warn" } else { "ok" };
                        let mut detail = format!("{connection}{latency}");
                        if let Some(version) = view.version.as_deref()
                            && version != crate::VERSION
                        {
                            status = "warn";
                            detail.push_str(&format!(
                                ", runs Agonso {version} (this Mac: {})",
                                crate::VERSION
                            ));
                        }
                        checks.push(check(&label, status, detail));
                    } else {
                        checks.push(check(
                            &label,
                            "fail",
                            view.last_error.unwrap_or_else(|| "offline".into()),
                        ));
                    }
                }
            }
        }

        // Desktop-only subsystems (phones run the mobile profile).
        if config.workshop_enabled || config.agents_enabled {
            // Workshop.
            let blocked = self.workshop.blocked();
            let entries = self.workshop.list();
            let pending = entries.iter().filter(|e| e.needs_approval).count();
            checks.push(check(
                "Workshop",
                if blocked.is_empty() && pending == 0 {
                    "ok"
                } else {
                    "warn"
                },
                format!(
                    "{} — {} file(s), {} awaiting approval, {} kept local",
                    self.workshop.dir().display(),
                    entries.len(),
                    pending,
                    blocked.len()
                ),
            ));

            // Agents.
            let adapters = self.adapters().await;
            let installed: Vec<String> = adapters
                .iter()
                .filter(|a| !a.runtimes.is_empty())
                .map(|a| format!("{} [{}]", a.name, a.runtimes.join(",")))
                .collect();
            checks.push(if installed.is_empty() {
                check(
                    "Agent CLIs",
                    "warn",
                    "none found in the login-shell PATH (set agent_programs in config)",
                )
            } else {
                check("Agent CLIs", "ok", installed.join(", "))
            });
            checks.push(check(
                "Remote agents",
                "ok",
                if config.allow_remote_agents {
                    "other machines may start sessions here"
                } else {
                    "off (only this machine starts sessions here)"
                },
            ));

            // Models and desktop.
            let servers = self.detected_model_servers().await;
            checks.push(check(
                "Model servers",
                "ok",
                if servers.is_empty() {
                    "none running locally".to_string()
                } else {
                    servers
                        .iter()
                        .map(|s| {
                            format!(
                                "{} :{} ({} models{})",
                                s.name,
                                s.port,
                                s.models.len(),
                                if s.shared { ", shared" } else { "" }
                            )
                        })
                        .collect::<Vec<_>>()
                        .join(", ")
                },
            ));
            let desktop = self.desktop_status().await;
            checks.push(check(
                "Screen Sharing",
                "ok",
                match (desktop.screen_sharing_enabled, desktop.shared) {
                    (true, true) => "on and shared with the circle",
                    (true, false) => "on, not shared (agonso desktop share)",
                    (false, _) => "off in System Settings",
                },
            ));
            let kept_awake = self.sleep_blocker.lock().unwrap().is_some();
            checks.push(check(
                "Sleep",
                if kept_awake || !config.keep_awake {
                    "ok"
                } else {
                    "warn"
                },
                match (config.keep_awake, kept_awake) {
                    (true, true) => {
                        "kept awake while on AC power (the display still sleeps)".into()
                    }
                    (true, false) if !crate::power::on_ac_power() => {
                        "on battery: may sleep and drop out of the circle".to_string()
                    }
                    (true, false) => "may sleep: no other machines in the circle".into(),
                    (false, _) => "may sleep and drop out of the circle \
                                   (agonso config set keep-awake on)"
                        .into(),
                },
            ));
        }

        if self.updater.enabled() {
            checks.push(self.update_check_report().await);
        }

        let views = self.integrations_view();
        let connected: Vec<&str> = views
            .iter()
            .filter(|v| v.state == crate::integrations::IntegrationState::Connected)
            .map(|v| v.id.as_str())
            .collect();
        let missing: Vec<&str> = views
            .iter()
            .filter(|v| {
                v.detected
                    && v.enabled
                    && v.state != crate::integrations::IntegrationState::Connected
            })
            .map(|v| v.id.as_str())
            .collect();
        checks.push(match (connected.is_empty(), missing.is_empty()) {
            (_, false) => check(
                "Agents",
                "warn",
                format!(
                    "not connected to Agonso: {} (agonso integrations)",
                    missing.join(", ")
                ),
            ),
            (false, true) => check(
                "Agents",
                "ok",
                format!("connected: {}", connected.join(", ")),
            ),
            (true, true) => check("Agents", "ok", "no agents to connect (agonso integrations)"),
        });

        if let Some(check) = local_network_check().await {
            checks.push(check);
        }

        let daemons = tokio::task::spawn_blocking(super::daemon_process_count)
            .await
            .unwrap_or(1);
        checks.push(if daemons > 1 {
            check(
                "Daemon",
                "warn",
                format!(
                    "{daemons} agonso daemons are running; if they share this machine's identity, \
                     other machines see it flap (check `launchctl list | grep agonso` and quit old ones)"
                ),
            )
        } else {
            check("Daemon", "ok", format!("one daemon (pid {})", std::process::id()))
        });

        DoctorReport { checks }
    }

    async fn update_check_report(&self) -> DoctorCheck {
        let config = self.config();
        let result = self.updater.check(&config).await;
        let view = self.update_view();
        let how = match &view.install.reason {
            Some(reason) => format!(" — {reason}"),
            None if view.auto_update => " — installs automatically".into(),
            None => " — agonso update".into(),
        };
        match (result, &view.latest) {
            _ if view.restart_pending => check(
                "Updates",
                "warn",
                format!(
                    "a new version is installed; it starts when no session is running ({} now)",
                    view.running_sessions
                ),
            ),
            (Err(err), _) => check(
                "Updates",
                "warn",
                format!("could not check {}: {err:#}", view.feed_url),
            ),
            (Ok(_), Some(latest)) => check(
                "Updates",
                "warn",
                format!(
                    "Agonso {} is available (this is {}){how}",
                    latest.version, view.current_version
                ),
            ),
            (Ok(_), None) => check(
                "Updates",
                "ok",
                format!(
                    "{} is the latest on the {} channel",
                    view.current_version, view.channel
                ),
            ),
        }
    }
}

/// Whether macOS lets this process reach the local network. Without the
/// "Local Network" permission, connections to LAN addresses fail at once
/// with "No route to host", so Macs on the same network can only meet
/// through the relay.
///
/// The router is always allowed, so this probes other devices this Mac has
/// recently talked to (its ARP table): "No route to host" from all of them
/// means blocked; refused, timed out or answered means allowed.
async fn local_network_check() -> Option<DoctorCheck> {
    if !cfg!(target_os = "macos") {
        return None;
    }
    let neighbors = tokio::task::spawn_blocking(lan_neighbors).await.ok()?;
    if neighbors.is_empty() {
        return Some(check(
            "Local network",
            "ok",
            "no other device seen on this network to test with",
        ));
    }
    let mut blocked = 0;
    for &host in neighbors.iter().take(3) {
        let attempt = tokio::time::timeout(
            Duration::from_millis(800),
            tokio::net::TcpStream::connect((host, 7)),
        )
        .await;
        match attempt {
            Ok(Err(err)) if err.raw_os_error() == Some(libc::EHOSTUNREACH) => blocked += 1,
            _ => {
                return Some(check(
                    "Local network",
                    "ok",
                    format!("reachable (tested {host})"),
                ));
            }
        }
    }
    Some(if blocked > 0 {
        check(
            "Local network",
            "fail",
            "macOS blocks Agonso from this network (No route to host): Macs nearby connect only \
             through the relay. Allow \"agonso\" in System Settings → Privacy & Security → Local \
             Network, then restart Agonso",
        )
    } else {
        check("Local network", "ok", "reachable")
    })
}

/// IPv4 neighbors on the default route's interface (from `arp -an`),
/// without the router itself.
fn lan_neighbors() -> Vec<std::net::Ipv4Addr> {
    let run = |cmd: &str, args: &[&str]| {
        std::process::Command::new(cmd)
            .args(args)
            .output()
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
            .unwrap_or_default()
    };
    let route = run("/sbin/route", &["-n", "get", "default"]);
    let field = |name: &str| {
        route
            .lines()
            .find_map(|l| l.trim().strip_prefix(name).map(|v| v.trim().to_string()))
    };
    let (Some(gateway), Some(interface)) = (field("gateway:"), field("interface:")) else {
        return Vec::new();
    };
    parse_arp(&run("/usr/sbin/arp", &["-an"]), &interface)
        .into_iter()
        .filter(|ip| ip.to_string() != gateway)
        .collect()
}

/// Reachable neighbors in `arp -an` output on `interface`.
fn parse_arp(text: &str, interface: &str) -> Vec<std::net::Ipv4Addr> {
    text.lines()
        .filter(|l| !l.contains("incomplete") && !l.contains("permanent"))
        .filter(|l| l.split_whitespace().skip_while(|w| *w != "on").nth(1) == Some(interface))
        .filter_map(|l| {
            let ip = l.split('(').nth(1)?.split(')').next()?;
            ip.parse::<std::net::Ipv4Addr>().ok()
        })
        .filter(|ip| !ip.is_multicast() && !ip.is_broadcast() && ip.octets()[3] != 255)
        .collect()
}

#[cfg(test)]
mod lan_tests {
    use super::parse_arp;

    #[test]
    fn parses_neighbors_on_the_interface() {
        let text = "? (192.168.1.1) at a8:9c:6c:e:66:e4 on en0 ifscope [ethernet]
? (192.168.1.47) at 0:11:32:bb:c4:7a on en0 ifscope [ethernet]
? (192.168.1.50) at (incomplete) on en0 ifscope [ethernet]
? (192.168.1.60) at 1:2:3:4:5:6 on en0 ifscope permanent [ethernet]
? (10.0.0.2) at 1:2:3:4:5:7 on en5 ifscope [ethernet]
? (192.168.1.255) at ff:ff:ff:ff:ff:ff on en0 ifscope [ethernet]
? (224.0.0.251) at 1:0:5e:0:0:fb on en0 ifscope permanent [ethernet]";
        let ips: Vec<String> = parse_arp(text, "en0")
            .iter()
            .map(|i| i.to_string())
            .collect();
        assert_eq!(ips, ["192.168.1.1", "192.168.1.47"]);
    }
}
