//! Agent sessions: start, watch and talk to coding agents on any machine.
//!
//! Two independent axes, each a trait so new ones plug in without touching
//! the rest:
//!
//! * [`AgentAdapter`] — *which* agent CLI (Claude Code, Codex, OpenCode,
//!   Antigravity CLI, ...): program name, default arguments, how to install it.
//! * [`AgentRuntime`] — *where* it runs. [`NativeRuntime`] (the default) runs it
//!   directly on the Mac in the user's login shell, with the user's real tools
//!   and files; [`ContainerRuntime`] runs it inside a container (e.g. Alpine)
//!   with only the working directory mounted.
//!
//! Sessions are PTYs owned by the daemon ([`SessionManager`]); any number of
//! viewers, local or remote, can attach ([`attach`]) and see the scrollback.

pub mod activity;
mod adapter;
pub mod attach;
pub mod attention;
pub mod conversation;
pub mod external;
pub mod questions;
mod runtime;
pub mod screen;
mod session;
pub mod steer;
mod stewart;

use serde::{Deserialize, Serialize};

pub use adapter::{
    AdapterRegistry, AgentAdapter, CliAdapter, McpLaunch, McpServer, McpStyle, builtin_adapters,
};
pub use runtime::{AgentRuntime, ContainerRuntime, Launch, NativeRuntime, RuntimeRegistry};
pub use session::{RunningSession, SessionManager};

use crate::MachineId;

/// An agent CLI as detected on a machine.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdapterInfo {
    pub id: String,
    pub name: String,
    pub program: String,
    /// Resolved path on this machine, if installed natively.
    pub path: Option<String>,
    pub installed: bool,
    /// Runtimes this adapter can be started in on this machine.
    pub runtimes: Vec<String>,
}

/// Request to start a session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StartAgent {
    /// Adapter id, e.g. `claude-code`.
    pub adapter: String,
    /// Runtime id: `native` (default) or `container`.
    #[serde(default)]
    pub runtime: Option<String>,
    /// Working directory on the target machine (default: home directory).
    #[serde(default)]
    pub cwd: Option<String>,
    /// Extra arguments passed to the agent CLI.
    #[serde(default)]
    pub args: Vec<String>,
    /// Initial task for the agent (passed as its prompt argument).
    #[serde(default)]
    pub prompt: Option<String>,
    #[serde(default = "default_cols")]
    pub cols: u16,
    #[serde(default = "default_rows")]
    pub rows: u16,
}

fn default_cols() -> u16 {
    120
}
fn default_rows() -> u16 {
    36
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum SessionStatus {
    Running,
    Exited { code: Option<i32> },
}

/// A running (or finished) agent session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionInfo {
    pub id: String,
    pub adapter: String,
    pub adapter_name: String,
    pub runtime: String,
    pub cwd: String,
    pub title: String,
    pub started_at: u64,
    pub started_by: MachineId,
    pub status: SessionStatus,
    pub viewers: usize,
    /// Set when the agent seems to be waiting for the human (permission
    /// prompt, y/n question); answer by sending a choice's key as input.
    #[serde(default)]
    pub attention: Option<attention::Attention>,
    /// When the session last produced output (unix seconds).
    #[serde(default)]
    pub last_output_at: Option<u64>,
    /// TCP ports the session's processes listen on (dev servers, ...).
    #[serde(default)]
    pub ports: Vec<u16>,
}
