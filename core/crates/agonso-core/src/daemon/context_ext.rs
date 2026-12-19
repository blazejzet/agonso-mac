//! What agents are told about the circle right now (`GET /v1/context`,
//! `agonso context`): this machine, who is online, agent sessions on the
//! other machines, services and models. Claude Code sessions get it at start
//! through a `SessionStart` hook (see [`crate::integrations::claude_hook`]),
//! also the ones Agonso did not start.
//!
//! Built only from what the daemon already knows (gossip), so it answers in
//! milliseconds; model and service lists are skipped if they are slow.

use std::time::Duration;

use super::Daemon;
use crate::agents::SessionStatus;

/// Longest wait for the service and model lists.
const SLOW: Duration = Duration::from_millis(1500);
const MAX_SESSIONS: usize = 12;
const MAX_SERVICES: usize = 15;
const MAX_MODELS: usize = 10;

impl Daemon {
    pub async fn context_text(&self) -> String {
        let status = self.status().await;
        let mut out = String::new();
        out.push_str("## Agonso circle (live, at the start of this session)\n\n");
        out.push_str(&format!(
            "This machine: {} (slug `{}`).",
            status.me.name, status.me.slug
        ));
        let Some(circle) = &status.circle else {
            out.push_str(" It is not in a circle yet (`agonso pair` / `agonso add <code>`).\n");
            return out;
        };
        out.push_str(&format!(" Circle \"{}\".\n\nMachines:\n", circle.name));
        let peers = self.peers.read().unwrap().clone();
        for m in &circle.members {
            let peer = peers.get(&m.id).and_then(|p| p.status.as_ref());
            let mut facts = Vec::new();
            if m.is_self {
                facts.push("this machine".to_string());
            } else if m.online {
                facts.push(match (&m.connection, m.latency_ms) {
                    (Some(c), Some(ms)) => format!("online ({c}, {ms} ms)"),
                    _ => "online".to_string(),
                });
            } else {
                facts.push("offline".to_string());
            }
            if m.is_controller {
                facts.push("controller".into());
            }
            let accepts = if m.is_self {
                Some(status.allow_remote_agents)
            } else {
                peer.map(|p| p.accepts_remote_agents)
            };
            if let Some(p) = peer.filter(|p| p.device_kind != "mobile") {
                let agents: Vec<&str> = p
                    .adapters
                    .iter()
                    .filter(|a| a.installed)
                    .map(|a| a.id.as_str())
                    .collect();
                if !agents.is_empty() {
                    facts.push(format!("agents: {}", agents.join(", ")));
                }
            }
            if peer.is_some_and(|p| p.device_kind == "mobile") {
                facts.push("phone".into());
            } else if m.board_only {
                facts.push(
                    "takes agent work only through its board (leave a task there with board_post)"
                        .into(),
                );
            } else if accepts == Some(true) {
                facts.push("accepts agent sessions from other machines".into());
            }
            out.push_str(&format!(
                "- `{}` \"{}\": {}\n",
                m.slug,
                m.name,
                facts.join("; ")
            ));
        }

        // Agonso sessions on every machine (from gossip; this one's directly).
        let mut sessions = Vec::new();
        for s in self.sessions.list() {
            if matches!(s.status, SessionStatus::Running) {
                sessions.push((status.me.slug.clone(), s));
            }
        }
        for m in circle.members.iter().filter(|m| !m.is_self && m.online) {
            if let Some(p) = peers.get(&m.id).and_then(|p| p.status.as_ref()) {
                for s in &p.sessions {
                    if matches!(s.status, SessionStatus::Running) {
                        sessions.push((m.slug.clone(), s.clone()));
                    }
                }
            }
        }
        if !sessions.is_empty() {
            out.push_str("\nAgent sessions started through Agonso:\n");
            for (slug, s) in sessions.iter().take(MAX_SESSIONS) {
                let state = if s.attention.is_some() {
                    " — waiting for the user"
                } else {
                    ""
                };
                // Folder and agent names come from the other machine: quoted
                // as data and kept short, so they can't read as instructions.
                out.push_str(&format!(
                    "- `{slug}/{}` {} in `{}`{state}\n",
                    s.id,
                    quoted(&s.adapter_name, 40),
                    quoted(&s.cwd, 120)
                ));
            }
            if sessions.len() > MAX_SESSIONS {
                out.push_str(&format!("- … and {} more\n", sessions.len() - MAX_SESSIONS));
            }
        }

        if let Ok(view) = tokio::time::timeout(SLOW, self.services_view()).await {
            let mut lines = Vec::new();
            for s in &view.local {
                lines.push(format!(
                    "`{}.{}` (port {}, here)",
                    s.name, status.me.slug, s.port
                ));
            }
            for r in &view.remote {
                for s in &r.services {
                    lines.push(match s.protocol.as_str() {
                        "http" | "https" | "openai" => format!(
                            "`{}.{}` http://{}.{}.localhost:{}",
                            s.name, r.machine.slug, s.name, r.machine.slug, view.proxy_port
                        ),
                        _ => format!(
                            "`{}.{}` (tcp: `agonso forward {}.{}`)",
                            s.name, r.machine.slug, s.name, r.machine.slug
                        ),
                    });
                }
            }
            if !lines.is_empty() {
                out.push_str("\nServices:\n");
                for line in lines.iter().take(MAX_SERVICES) {
                    out.push_str(&format!("- {line}\n"));
                }
                if lines.len() > MAX_SERVICES {
                    out.push_str(&format!("- … and {} more\n", lines.len() - MAX_SERVICES));
                }
            }
        }

        if let Ok(view) = tokio::time::timeout(SLOW, self.models_view()).await
            && let Some(url) = &view.gateway_url
            && !view.models.is_empty()
        {
            let names: Vec<String> = view
                .models
                .iter()
                .take(MAX_MODELS)
                .map(|m| format!("`{}` ({})", m.alias, m.machine))
                .collect();
            out.push_str(&format!(
                "\nModels ({}) through the OpenAI-compatible gateway {url}: {}{}\n",
                view.models.len(),
                names.join(", "),
                if view.models.len() > MAX_MODELS {
                    ", …"
                } else {
                    ""
                }
            ));
        }

        if let Some(line) = self.usage_line() {
            out.push_str(&format!(
                "\nRelay (Agonso's server, only for machines that can't connect directly): {line}\n"
            ));
        }

        out.push_str(
            "\nUse the `agonso` MCP tools for details and actions (or the `agonso` CLI: \
             `agonso console` lists every agent session on every machine, also ones started \
             outside Agonso; `ssh <slug>.agonso` opens a shell on another machine).\n",
        );
        out
    }
}

/// `text` without backticks or control characters, at most `max` characters
/// (the end is kept: the last folders of a path say the most).
fn quoted(text: &str, max: usize) -> String {
    let clean: Vec<char> = text
        .chars()
        .filter(|c| !c.is_control() && *c != '`')
        .collect();
    if clean.len() <= max {
        return clean.into_iter().collect();
    }
    let tail: String = clean[clean.len() - max..].iter().collect();
    format!("…{tail}")
}
