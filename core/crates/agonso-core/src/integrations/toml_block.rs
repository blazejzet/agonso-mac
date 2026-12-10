//! Codex: `~/.codex/config.toml` gets a marked `[mcp_servers.agonso]` table
//! (shared by the Codex CLI, its VS Code extension and the Codex app).
//!
//! The table is a marked block at the end of the file, so the rest of the
//! file (and its comments) is never rewritten.

use std::path::{Path, PathBuf};

use anyhow::Result;

use super::{Integration, IntegrationState, ServerCommand, backup_once};
use crate::workshop::link::{remove_marked, upsert_marked};

const BEGIN: &str =
    "# >>> agonso (managed by Agonso; `agonso integrations disconnect codex` removes it)";
const END: &str = "# <<< agonso";

pub struct CodexIntegration;

impl CodexIntegration {
    fn block(server: &ServerCommand) -> String {
        let quote = |s: &str| serde_json::Value::String(s.to_string()).to_string();
        let args: Vec<String> = server.args.iter().map(|a| quote(a)).collect();
        let mut block = format!(
            "[mcp_servers.agonso]\ncommand = {}\nargs = [{}]",
            quote(&server.command),
            args.join(", ")
        );
        if !server.env.is_empty() {
            let pairs: Vec<String> = server
                .env
                .iter()
                .map(|(k, v)| format!("{k} = {}", quote(v)))
                .collect();
            block.push_str(&format!("\nenv = {{ {} }}", pairs.join(", ")));
        }
        block
    }

    fn read(&self, home: &Path) -> String {
        std::fs::read_to_string(self.config_path(home)).unwrap_or_default()
    }
}

impl Integration for CodexIntegration {
    fn id(&self) -> &'static str {
        "codex"
    }

    fn name(&self) -> &'static str {
        "Codex (CLI, VS Code and app)"
    }

    fn detected(&self, home: &Path) -> bool {
        home.join(".codex").is_dir()
    }

    fn config_path(&self, home: &Path) -> PathBuf {
        home.join(".codex/config.toml")
    }

    fn state(&self, home: &Path, server: &ServerCommand) -> IntegrationState {
        let text = self.read(home);
        match (text.find(BEGIN), text.find(END)) {
            (Some(start), Some(end)) if end > start => {
                if text[start..end].contains(&Self::block(server)) {
                    IntegrationState::Connected
                } else {
                    IntegrationState::NotConnected
                }
            }
            _ if text.contains("[mcp_servers.agonso]") => IntegrationState::Manual,
            _ => IntegrationState::NotConnected,
        }
    }

    fn connect(&self, home: &Path, server: &ServerCommand) -> Result<bool> {
        if self.state(home, server) == IntegrationState::Manual {
            return Ok(false);
        }
        let path = self.config_path(home);
        backup_once(&path);
        upsert_marked(&path, BEGIN, END, &Self::block(server))
    }

    fn disconnect(&self, home: &Path) -> Result<bool> {
        remove_marked(&self.config_path(home), BEGIN, END)
    }

    fn instructions_file(&self, home: &Path) -> Option<PathBuf> {
        Some(home.join(".codex/AGENTS.md"))
    }
}
