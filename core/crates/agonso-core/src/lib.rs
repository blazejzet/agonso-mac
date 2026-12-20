//! # agonso-core
//!
//! The Agonso core library. It is deliberately independent of any user
//! interface: the `agonso` CLI/daemon and the macOS app are thin layers on top,
//! and third-party tools can embed pairing and tunnels without either.
//!
//! Module map (each module owns one responsibility):
//!
//! | Module      | Responsibility                                                        |
//! |-------------|-----------------------------------------------------------------------|
//! | [`config`]  | On-disk layout, user configuration, local control-file discovery      |
//! | [`identity`]| The machine's long-term ed25519 key (= its iroh endpoint id)          |
//! | [`circle`]  | Signed, hash-chained membership log and the state derived from it     |
//! | [`pairing`] | Short-code pairing: SPAKE2 over the rendezvous mailbox                |
//! | [`net`]     | Peer-to-peer transport (iroh), wire protocol and framing              |
//! | [`services`]| Exposed TCP services, local forwards and the by-name HTTP proxy       |
//! | [`models`]  | Model servers and the circle-wide OpenAI-compatible gateway            |
//! | [`projects`]| Shared project folders, remote mounts and agent handoff               |
//! | [`workshop`]| Shared, signed, versioned directory of scripts/tools/skills           |
//! | [`agents`]  | Agent adapters (Claude Code, Codex, ...), runtimes and PTY sessions   |
//! | [`control`] | Local HTTP/WebSocket control API used by the CLI and the app          |
//! | [`integrations`] | Registering Agonso (MCP + instructions) with installed agents   |
//! | [`mcp`]     | MCP server exposing the circle and workshop to agents                 |
//! | [`updates`] | Signed update feed, download, in-place install and restart            |
//! | [`usage`]   | Relay usage metering, the circle's plan, reports to the Worker      |
//! | [`edition`] | Default servers of this build (official or public edition)            |
//! | [`daemon`]  | Wires everything together into one long-running process               |
//!
//! Extension points are expressed as traits so new providers can be added
//! without touching the rest of the system:
//! [`services::ServiceProvider`], [`agents::AgentAdapter`],
//! [`agents::AgentRuntime`], [`workshop::SecretScanner`],
//! [`models::ModelProvider`], [`models::gateway::ModelDirectory`].

pub mod agents;
pub mod board;
pub mod circle;
pub mod config;
pub mod control;
pub mod credentials;
pub mod daemon;
pub mod edition;
pub mod identity;
pub mod integrations;
pub mod isolation;
pub mod launcher;
pub mod mcp;
pub mod mirrors;
pub mod models;
pub mod net;
pub mod pairing;
pub mod power;
pub mod procs;
pub mod projects;
pub mod push;
pub mod services;
pub mod ssh;
pub mod updates;
pub mod usage;
pub mod util;
pub mod vault;
pub mod vault_recipients;
pub mod workshop;

/// Version of this library, reported to peers and to the control API.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// A machine is identified by its iroh endpoint id (an ed25519 public key).
pub type MachineId = iroh::EndpointId;
