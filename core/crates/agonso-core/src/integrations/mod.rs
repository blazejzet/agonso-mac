//! Connecting the agents installed on this Mac to Agonso.
//!
//! Sessions Agonso starts get the MCP server per run (see
//! [`crate::agents::McpStyle`]). Agents started elsewhere — Claude Code in VS
//! Code, the Codex app, Cursor, … — only know about Agonso if their own
//! configuration says so. An [`Integration`] registers the `agonso` MCP
//! server in one agent's user-level configuration and, where the agent has
//! one, adds Agonso's instructions to its global instruction file.
//!
//! Every change is marked as Agonso's, a backup of the file is kept the
//! first time it is changed, and an entry the user wrote by hand is never
//! touched. [`all`] lists the supported agents; add new ones there.

pub mod claude_hook;
mod json;
mod toml_block;
mod vscode_ext;

use std::path::{Path, PathBuf};

use anyhow::Result;
use serde::{Deserialize, Serialize};

pub use json::{EntryStyle, JsonIntegration};
pub use toml_block::CodexIntegration;
pub use vscode_ext::{INTEGRATION_ID as VSCODE_EXTENSION, VsCodeExtension, code_cli};

/// The MCP server agents should start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerCommand {
    pub command: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

/// Name of the MCP server entry in agents' configurations.
pub const SERVER_NAME: &str = "agonso";

/// Where an agent stands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum IntegrationState {
    /// Agonso is registered (and up to date).
    Connected,
    /// Installed, Agonso not registered.
    NotConnected,
    /// The user has their own `agonso` entry; left alone.
    Manual,
    /// Can't be changed safely (e.g. a configuration with comments).
    Unsupported { reason: String },
}

/// One agent's configuration.
pub trait Integration: Send + Sync {
    /// Stable id (`claude-code`, `codex`, ...).
    fn id(&self) -> &'static str;
    /// Display name.
    fn name(&self) -> &'static str;
    /// Whether the agent seems installed for this user.
    fn detected(&self, home: &Path) -> bool;
    /// The configuration file Agonso edits.
    fn config_path(&self, home: &Path) -> PathBuf;
    fn state(&self, home: &Path, server: &ServerCommand) -> IntegrationState;
    /// Register Agonso. Returns whether anything changed.
    fn connect(&self, home: &Path, server: &ServerCommand) -> Result<bool>;
    /// Remove Agonso's entry (only if it is Agonso's).
    fn disconnect(&self, home: &Path) -> Result<bool>;
    /// The agent's global instruction file, if it has one.
    fn instructions_file(&self, _home: &Path) -> Option<PathBuf> {
        None
    }
}

/// What the API reports per agent.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IntegrationView {
    pub id: String,
    pub name: String,
    pub detected: bool,
    pub enabled: bool,
    #[serde(flatten)]
    pub state: IntegrationState,
    pub config_path: String,
    #[serde(default)]
    pub instructions_file: Option<String>,
}

const INSTRUCTIONS_BEGIN: &str = "<!-- agonso:agent -->";
const INSTRUCTIONS_END: &str = "<!-- /agonso:agent -->";

/// The block added to agents' global instruction files.
pub fn instructions_block() -> String {
    format!(
        "## Agonso\n\n\
         This Mac is part of an Agonso circle: the user's Macs linked peer to peer. \
         Use the `agonso` MCP server for it (if it isn't loaded, `agonso` on the command \
         line does the same).\n\n{}",
        crate::mcp::INSTRUCTIONS
    )
}

/// Bring one agent in line: register Agonso and add the instructions (and,
/// for Claude Code with `session_hook`, the live-context hook).
pub fn connect(
    integration: &dyn Integration,
    home: &Path,
    server: &ServerCommand,
    session_hook: bool,
) -> Result<bool> {
    let mut changed = integration.connect(home, server)?;
    if let Some(file) = integration.instructions_file(home) {
        changed |= ensure_front_matter(&file)?;
        changed |= crate::workshop::link::upsert_marked(
            &file,
            INSTRUCTIONS_BEGIN,
            INSTRUCTIONS_END,
            &instructions_block(),
        )?;
    }
    if integration.id() == "claude-code" {
        changed |= if session_hook {
            claude_hook::upsert(home, server)?
        } else {
            claude_hook::remove(home)?
        };
    }
    Ok(changed)
}

/// Undo [`connect`].
pub fn disconnect(integration: &dyn Integration, home: &Path) -> Result<bool> {
    let mut changed = integration.disconnect(home)?;
    if let Some(file) = integration.instructions_file(home) {
        changed |=
            crate::workshop::link::remove_marked(&file, INSTRUCTIONS_BEGIN, INSTRUCTIONS_END)?;
        changed |= remove_if_only_front_matter(&file)?;
    }
    if integration.id() == "claude-code" {
        changed |= claude_hook::remove(home)?;
    }
    Ok(changed)
}

/// VS Code reads `*.instructions.md` files from the user's prompts folder;
/// `applyTo: "**"` makes them apply to every request.
const FRONT_MATTER: &str =
    "---\napplyTo: \"**\"\ndescription: \"Agonso circle (added by Agonso)\"\n---\n\n";

fn needs_front_matter(file: &Path) -> bool {
    file.to_string_lossy().ends_with(".instructions.md")
}

fn ensure_front_matter(file: &Path) -> Result<bool> {
    if !needs_front_matter(file) || file.exists() {
        return Ok(false);
    }
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(file, FRONT_MATTER)?;
    Ok(true)
}

fn remove_if_only_front_matter(file: &Path) -> Result<bool> {
    if !needs_front_matter(file) {
        return Ok(false);
    }
    match std::fs::read_to_string(file) {
        Ok(text) if text.trim() == FRONT_MATTER.trim() || text.trim().is_empty() => {
            std::fs::remove_file(file)?;
            Ok(true)
        }
        _ => Ok(false),
    }
}

/// The agents Agonso knows how to connect (macOS locations).
pub fn all() -> Vec<Box<dyn Integration>> {
    vec![
        Box::new(JsonIntegration {
            id: "claude-code",
            name: "Claude Code (CLI and VS Code)",
            detect: &[".claude.json", ".claude"],
            files: &[".claude.json"],
            container: "mcpServers",
            style: EntryStyle::Stdio,
            instructions: Some(".claude/CLAUDE.md"),
        }),
        Box::new(CodexIntegration),
        Box::new(JsonIntegration {
            id: "opencode",
            name: "OpenCode",
            detect: &[".config/opencode"],
            files: &[
                ".config/opencode/opencode.jsonc",
                ".config/opencode/opencode.json",
            ],
            container: "mcp",
            style: EntryStyle::OpenCode,
            instructions: Some(".config/opencode/AGENTS.md"),
        }),
        Box::new(JsonIntegration {
            id: "gemini-cli",
            name: "Gemini CLI",
            detect: &[".gemini/settings.json"],
            files: &[".gemini/settings.json"],
            container: "mcpServers",
            style: EntryStyle::Plain,
            instructions: Some(".gemini/GEMINI.md"),
        }),
        Box::new(JsonIntegration {
            id: "antigravity",
            name: "Antigravity",
            detect: &[".gemini/antigravity"],
            files: &[".gemini/antigravity/mcp_config.json"],
            container: "mcpServers",
            style: EntryStyle::Plain,
            // Antigravity reads global rules from the same file as Gemini CLI.
            instructions: Some(".gemini/GEMINI.md"),
        }),
        Box::new(JsonIntegration {
            id: "cursor",
            name: "Cursor",
            detect: &[".cursor"],
            files: &[".cursor/mcp.json"],
            container: "mcpServers",
            style: EntryStyle::Plain,
            instructions: None,
        }),
        Box::new(JsonIntegration {
            id: "windsurf",
            name: "Windsurf",
            detect: &[".codeium/windsurf"],
            files: &[".codeium/windsurf/mcp_config.json"],
            container: "mcpServers",
            style: EntryStyle::Plain,
            instructions: Some(".codeium/windsurf/memories/global_rules.md"),
        }),
        Box::new(JsonIntegration {
            id: "vscode",
            name: "VS Code (Copilot agent mode)",
            detect: &["Library/Application Support/Code/User"],
            files: &["Library/Application Support/Code/User/mcp.json"],
            container: "servers",
            style: EntryStyle::Stdio,
            instructions: Some(
                "Library/Application Support/Code/User/prompts/agonso.instructions.md",
            ),
        }),
        Box::new(JsonIntegration {
            id: "claude-desktop",
            name: "Claude Desktop",
            detect: &["Library/Application Support/Claude"],
            files: &["Library/Application Support/Claude/claude_desktop_config.json"],
            container: "mcpServers",
            style: EntryStyle::Plain,
            instructions: None,
        }),
        Box::new(VsCodeExtension),
    ]
}

/// Keep a copy of `file` the first time Agonso changes it.
fn backup_once(file: &Path) {
    let backup = PathBuf::from(format!("{}.agonso-backup", file.display()));
    if file.exists() && !backup.exists() {
        let _ = std::fs::copy(file, &backup);
    }
}

/// Write via a temporary file and rename (never leaves a half-written config).
fn write_atomic(file: &Path, content: &str) -> Result<()> {
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = file.with_extension(format!("agonso-tmp-{}", std::process::id()));
    std::fs::write(&tmp, content)?;
    // Keep the original permissions (some configs hold tokens: 0600).
    if let Ok(meta) = std::fs::metadata(file) {
        let _ = std::fs::set_permissions(&tmp, meta.permissions());
    }
    std::fs::rename(&tmp, file)?;
    Ok(())
}

/// Whether an entry's command is an Agonso binary started as an MCP server.
fn is_agonso_command(command: &str, args: &[String]) -> bool {
    let program = Path::new(command)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    program == "agonso" && args.first().map(String::as_str) == Some("mcp")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server() -> ServerCommand {
        ServerCommand {
            command: "/Applications/Agonso.app/Contents/Helpers/agonso".into(),
            args: vec!["mcp".into()],
            env: vec![],
        }
    }

    #[test]
    fn connect_and_disconnect_every_agent() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        // Pretend everything is installed, some with existing settings.
        for dir in [
            ".claude",
            ".codex",
            ".config/opencode",
            ".gemini/antigravity",
            ".cursor",
            ".codeium/windsurf",
            "Library/Application Support/Code/User",
            "Library/Application Support/Claude",
        ] {
            std::fs::create_dir_all(home.join(dir)).unwrap();
        }
        std::fs::write(
            home.join(".claude.json"),
            r#"{"numStartups": 3, "mcpServers": {"aws": {"command": "uvx", "args": ["aws"]}}}"#,
        )
        .unwrap();
        std::fs::write(
            home.join(".codex/config.toml"),
            "model = \"gpt\"\n\n[mcp_servers.other]\ncommand = \"x\"\n",
        )
        .unwrap();
        std::fs::write(
            home.join(".config/opencode/opencode.jsonc"),
            r#"{ "$schema": "https://opencode.ai/config.json" }"#,
        )
        .unwrap();

        for integration in all() {
            // The VS Code extension runs the real `code` tool; not in tests.
            if !integration.detected(home) || integration.id() == "vscode-extension" {
                continue;
            }
            assert!(
                connect(integration.as_ref(), home, &server(), true).unwrap(),
                "{}",
                integration.id()
            );
            assert_eq!(
                integration.state(home, &server()),
                IntegrationState::Connected,
                "{}",
                integration.id()
            );
            // Idempotent.
            assert!(
                !connect(integration.as_ref(), home, &server(), true).unwrap(),
                "{}",
                integration.id()
            );
        }
        let claude: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(home.join(".claude.json")).unwrap())
                .unwrap();
        assert_eq!(claude["numStartups"], 3, "other settings kept");
        assert!(claude["mcpServers"]["aws"].is_object());
        assert_eq!(claude["mcpServers"]["agonso"]["args"][0], "mcp");
        let toml = std::fs::read_to_string(home.join(".codex/config.toml")).unwrap();
        assert!(toml.contains("[mcp_servers.other]") && toml.contains("[mcp_servers.agonso]"));
        assert!(
            std::fs::read_to_string(home.join(".claude/CLAUDE.md"))
                .unwrap()
                .contains("service_expose")
        );
        assert!(home.join(".claude.json.agonso-backup").exists());
        let settings = std::fs::read_to_string(home.join(".claude/settings.json")).unwrap();
        assert!(settings.contains("SessionStart") && settings.contains("context --hook"));
        let vscode =
            home.join("Library/Application Support/Code/User/prompts/agonso.instructions.md");
        let text = std::fs::read_to_string(&vscode).unwrap();
        assert!(text.starts_with("---\napplyTo: \"**\"") && text.contains("service_expose"));
        assert!(
            std::fs::read_to_string(home.join(".codeium/windsurf/memories/global_rules.md"))
                .unwrap()
                .contains("service_expose")
        );

        for integration in all() {
            if integration.detected(home) && integration.id() != "vscode-extension" {
                disconnect(integration.as_ref(), home).unwrap();
                assert_ne!(
                    integration.state(home, &server()),
                    IntegrationState::Connected
                );
            }
        }
        let toml = std::fs::read_to_string(home.join(".codex/config.toml")).unwrap();
        assert!(!toml.contains("agonso") && toml.contains("[mcp_servers.other]"));
        let claude: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(home.join(".claude.json")).unwrap())
                .unwrap();
        assert!(claude["mcpServers"].get("agonso").is_none());
        let settings = std::fs::read_to_string(home.join(".claude/settings.json")).unwrap();
        assert!(!settings.contains("context --hook"));
        assert!(!vscode.exists(), "VS Code instructions file removed");
    }

    #[test]
    fn hand_written_entries_are_left_alone() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        std::fs::create_dir_all(home.join(".cursor")).unwrap();
        let mine = r#"{"mcpServers": {"agonso": {"command": "/opt/my/wrapper.sh"}}}"#;
        std::fs::write(home.join(".cursor/mcp.json"), mine).unwrap();
        let cursor = all().into_iter().find(|i| i.id() == "cursor").unwrap();
        assert_eq!(cursor.state(home, &server()), IntegrationState::Manual);
        assert!(!connect(cursor.as_ref(), home, &server(), true).unwrap());
        assert!(!cursor.disconnect(home).unwrap());
        assert_eq!(
            std::fs::read_to_string(home.join(".cursor/mcp.json")).unwrap(),
            mine
        );
    }

    #[test]
    fn configs_with_comments_are_not_rewritten() {
        let home = tempfile::tempdir().unwrap();
        let home = home.path();
        std::fs::create_dir_all(home.join(".config/opencode")).unwrap();
        let text = "{\n  // my model\n  \"model\": \"x\"\n}\n";
        std::fs::write(home.join(".config/opencode/opencode.jsonc"), text).unwrap();
        let opencode = all().into_iter().find(|i| i.id() == "opencode").unwrap();
        assert!(matches!(
            opencode.state(home, &server()),
            IntegrationState::Unsupported { .. }
        ));
        assert!(opencode.connect(home, &server()).is_err());
        assert_eq!(
            std::fs::read_to_string(home.join(".config/opencode/opencode.jsonc")).unwrap(),
            text
        );
    }
}
