//! Agent adapters: thin descriptions of agent CLIs.
//!
//! Adapters are deliberately thin (program + arguments + install hint) so a
//! vendor changing its interface only touches one small struct.

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use super::{
    AdapterInfo,
    attention::Attention,
    conversation::{ClaudeCodeStore, CodexStore, ConversationStore},
    runtime::RuntimeRegistry,
    stewart::StewartAdapter,
};

/// Describes one agent CLI.
pub trait AgentAdapter: Send + Sync {
    /// Stable id used in APIs (`claude-code`).
    fn id(&self) -> &str;
    /// Display name (`Claude Code`).
    fn name(&self) -> &str;
    /// Executable name looked up in the user's login-shell `PATH`.
    fn program(&self) -> &str;
    /// Arguments always passed before user arguments.
    fn default_args(&self) -> Vec<String> {
        Vec::new()
    }
    /// Shell command installing the CLI inside a fresh container, if possible.
    fn container_install(&self) -> Option<&str> {
        None
    }
    /// Arguments that start the agent on an initial task.
    fn prompt_args(&self, prompt: &str) -> Vec<String> {
        vec![prompt.to_string()]
    }
    /// Extra regexes (beyond the generic ones) recognising this agent's
    /// "waiting for you" prompts.
    fn attention_patterns(&self) -> Vec<String> {
        Vec::new()
    }
    /// "Waiting for you" states the generic detector can't see, such as a
    /// request that stays open while the agent keeps printing. Gets the
    /// visible terminal text and is tried before the generic detector.
    fn detect_attention(&self, _screen: &str) -> Option<Attention> {
        None
    }
    /// Where the agent keeps conversations, so a session can resume on
    /// another machine. `None`: moved sessions start fresh with a summary.
    fn conversations(&self) -> Option<&dyn ConversationStore> {
        None
    }
    /// Arguments and environment that give a session the Agonso MCP server
    /// (without touching the user's own agent configuration).
    fn mcp_launch(&self, _server: &McpServer) -> McpLaunch {
        McpLaunch::default()
    }
}

/// How agents start the Agonso MCP server (`agonso mcp`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McpServer {
    pub command: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

/// What a session needs to see the MCP server.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct McpLaunch {
    /// Before the user's arguments (global options).
    pub args: Vec<String>,
    /// After everything else (options that take several values).
    pub trailing_args: Vec<String>,
    pub env: Vec<(String, String)>,
}

/// How a CLI is told about an extra MCP server for one run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpStyle {
    /// Not supported (the agent can still use `agonso mcp` if the user registers it).
    None,
    /// `--mcp-config '<json>'` (Claude Code).
    ClaudeFlag,
    /// `-c mcp_servers.<name>.…=<toml>` (Codex).
    CodexConfig,
    /// `OPENCODE_CONFIG_CONTENT='<json>'` (OpenCode; merged with the user's config).
    OpenCodeEnv,
}

impl McpStyle {
    pub fn launch(self, server: &McpServer) -> McpLaunch {
        let env_map: serde_json::Map<String, serde_json::Value> = server
            .env
            .iter()
            .map(|(k, v)| (k.clone(), serde_json::Value::String(v.clone())))
            .collect();
        match self {
            McpStyle::None => McpLaunch::default(),
            McpStyle::ClaudeFlag => {
                let config = serde_json::json!({
                    "mcpServers": { "agonso": {
                        "command": server.command, "args": server.args, "env": env_map
                    }}
                });
                // `--mcp-config` takes several values: keep it last so it
                // can't swallow the prompt.
                McpLaunch {
                    trailing_args: vec!["--mcp-config".into(), config.to_string()],
                    ..Default::default()
                }
            }
            McpStyle::CodexConfig => {
                let toml_str = |v: &str| serde_json::Value::String(v.to_string()).to_string();
                let args: Vec<String> = server.args.iter().map(|a| toml_str(a)).collect();
                let mut out = vec![
                    "-c".into(),
                    format!("mcp_servers.agonso.command={}", toml_str(&server.command)),
                    "-c".into(),
                    format!("mcp_servers.agonso.args=[{}]", args.join(",")),
                ];
                if !server.env.is_empty() {
                    let pairs: Vec<String> = server
                        .env
                        .iter()
                        .map(|(k, v)| format!("{k}={}", toml_str(v)))
                        .collect();
                    out.push("-c".into());
                    out.push(format!("mcp_servers.agonso.env={{{}}}", pairs.join(",")));
                }
                McpLaunch {
                    args: out,
                    ..Default::default()
                }
            }
            McpStyle::OpenCodeEnv => {
                let mut command = vec![server.command.clone()];
                command.extend(server.args.iter().cloned());
                let config = serde_json::json!({
                    "mcp": { "agonso": {
                        "type": "local", "command": command, "enabled": true, "environment": env_map
                    }}
                });
                McpLaunch {
                    env: vec![("OPENCODE_CONFIG_CONTENT".into(), config.to_string())],
                    ..Default::default()
                }
            }
        }
    }
}

/// An adapter for a CLI that needs nothing beyond a program name.
#[derive(Clone)]
pub struct CliAdapter {
    pub id: String,
    pub name: String,
    pub program: String,
    pub install: Option<String>,
    pub attention: Vec<String>,
    pub conversations: Option<Arc<dyn ConversationStore>>,
    pub mcp: McpStyle,
}

impl AgentAdapter for CliAdapter {
    fn id(&self) -> &str {
        &self.id
    }
    fn name(&self) -> &str {
        &self.name
    }
    fn program(&self) -> &str {
        &self.program
    }
    fn container_install(&self) -> Option<&str> {
        self.install.as_deref()
    }
    fn attention_patterns(&self) -> Vec<String> {
        self.attention.clone()
    }
    fn conversations(&self) -> Option<&dyn ConversationStore> {
        self.conversations.as_deref()
    }
    fn mcp_launch(&self, server: &McpServer) -> McpLaunch {
        self.mcp.launch(server)
    }
}

/// The agent systems supported out of the box.
pub fn builtin_adapters() -> Vec<Arc<dyn AgentAdapter>> {
    let cli = |id: &str,
               name: &str,
               program: &str,
               install: Option<&str>,
               attention: &[&str],
               conversations: Option<Arc<dyn ConversationStore>>,
               mcp: McpStyle|
     -> Arc<dyn AgentAdapter> {
        Arc::new(CliAdapter {
            id: id.into(),
            name: name.into(),
            program: program.into(),
            install: install.map(Into::into),
            attention: attention.iter().map(|p| p.to_string()).collect(),
            conversations,
            mcp,
        })
    };
    vec![
        cli(
            "claude-code",
            "Claude Code",
            "claude",
            Some("npm install -g @anthropic-ai/claude-code"),
            &[r"(?i)^do you want to", r"(?i)would you like to"],
            Some(Arc::new(ClaudeCodeStore)),
            McpStyle::ClaudeFlag,
        ),
        cli(
            "codex",
            "Codex",
            "codex",
            Some("npm install -g @openai/codex"),
            &[r"(?i)allow (command|this)", r"(?i)^approve\b"],
            Some(Arc::new(CodexStore)),
            McpStyle::CodexConfig,
        ),
        cli(
            "opencode",
            "OpenCode",
            "opencode",
            Some("npm install -g opencode-ai"),
            &[r"(?i)permission"],
            None,
            McpStyle::OpenCodeEnv,
        ),
        cli(
            "antigravity",
            "Antigravity CLI",
            "agy",
            None,
            &[],
            None,
            McpStyle::None,
        ),
        Arc::new(StewartAdapter),
    ]
}

/// Resolved program paths and when they were resolved.
type PathCache = Option<(Instant, BTreeMap<String, Option<String>>)>;

const DETECT_TTL: Duration = Duration::from_secs(60);

/// The adapters known to this machine plus program-path overrides.
pub struct AdapterRegistry {
    adapters: Vec<Arc<dyn AgentAdapter>>,
    overrides: BTreeMap<String, String>,
    cache: Mutex<PathCache>,
}

impl AdapterRegistry {
    pub fn new(adapters: Vec<Arc<dyn AgentAdapter>>, overrides: BTreeMap<String, String>) -> Self {
        Self {
            adapters,
            overrides,
            cache: Mutex::new(None),
        }
    }

    pub fn get(&self, id: &str) -> Option<Arc<dyn AgentAdapter>> {
        self.adapters.iter().find(|a| a.id() == id).cloned()
    }

    /// Program to execute for `adapter` (override or the adapter's default).
    pub fn program_for(&self, adapter: &dyn AgentAdapter) -> String {
        self.overrides
            .get(adapter.id())
            .cloned()
            .unwrap_or_else(|| adapter.program().to_string())
    }

    /// Detect which CLIs are installed (cached for a minute).
    pub fn detect(&self, runtimes: &RuntimeRegistry) -> Vec<AdapterInfo> {
        let paths = self.resolve_paths();
        self.adapters
            .iter()
            .map(|adapter| {
                let program = self.program_for(adapter.as_ref());
                let path = paths.get(&program).cloned().flatten();
                let mut available = Vec::new();
                if path.is_some() {
                    available.push("native".to_string());
                }
                if adapter.container_install().is_some()
                    && runtimes.get("container").is_some_and(|r| r.available())
                {
                    available.push("container".to_string());
                }
                AdapterInfo {
                    id: adapter.id().to_string(),
                    name: adapter.name().to_string(),
                    program,
                    installed: path.is_some(),
                    path,
                    runtimes: available,
                }
            })
            .collect()
    }

    /// Resolve all programs with one login-shell invocation, so we see the
    /// same `PATH` the user sees in Terminal (GUI apps get a minimal PATH).
    fn resolve_paths(&self) -> BTreeMap<String, Option<String>> {
        let mut cache = self.cache.lock().unwrap();
        if let Some((at, paths)) = cache.as_ref()
            && at.elapsed() < DETECT_TTL
        {
            return paths.clone();
        }
        let programs: Vec<String> = self
            .adapters
            .iter()
            .map(|a| self.program_for(a.as_ref()))
            .collect();
        let mut paths: BTreeMap<String, Option<String>> =
            programs.iter().map(|p| (p.clone(), None)).collect();
        for program in &programs {
            if program.starts_with('/') && std::path::Path::new(program).exists() {
                paths.insert(program.clone(), Some(program.clone()));
            }
        }
        // The names go into a shell command: only plain program names are looked up.
        let names: Vec<&String> = programs
            .iter()
            .filter(|p| !p.starts_with('/'))
            .filter(|p| {
                !p.is_empty()
                    && !p.starts_with('-')
                    && p.chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '+' | '-'))
            })
            .collect();
        if !names.is_empty() {
            let script = names
                .iter()
                .map(|p| {
                    format!("printf '__agonso__%s=%s\\n' '{p}' \"$(command -v '{p}' 2>/dev/null)\"")
                })
                .collect::<Vec<_>>()
                .join("; ");
            let shell = crate::util::user_shell();
            if let Ok(out) = std::process::Command::new(shell)
                .args(["-l", "-i", "-c", &script])
                .stdin(std::process::Stdio::null())
                .output()
            {
                for line in String::from_utf8_lossy(&out.stdout).lines() {
                    if let Some(rest) = line.strip_prefix("__agonso__")
                        && let Some((name, path)) = rest.split_once('=')
                    {
                        let path = path.trim();
                        if path.starts_with('/') {
                            paths.insert(name.to_string(), Some(path.to_string()));
                        }
                    }
                }
            }
        }
        *cache = Some((Instant::now(), paths.clone()));
        paths
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server() -> McpServer {
        McpServer {
            command: "/Applications/Agonso.app/Contents/Helpers/agonso".into(),
            args: vec!["mcp".into()],
            env: vec![("AGONSO_HOME".into(), "/tmp/a \"b\"".into())],
        }
    }

    #[test]
    fn mcp_launch_styles() {
        let claude = McpStyle::ClaudeFlag.launch(&server());
        assert!(claude.args.is_empty());
        assert_eq!(claude.trailing_args[0], "--mcp-config");
        let json: serde_json::Value = serde_json::from_str(&claude.trailing_args[1]).unwrap();
        assert_eq!(json["mcpServers"]["agonso"]["args"][0], "mcp");

        let codex = McpStyle::CodexConfig.launch(&server());
        assert_eq!(
            codex.args[1],
            r#"mcp_servers.agonso.command="/Applications/Agonso.app/Contents/Helpers/agonso""#
        );
        assert_eq!(codex.args[3], r#"mcp_servers.agonso.args=["mcp"]"#);
        assert_eq!(
            codex.args[5],
            r#"mcp_servers.agonso.env={AGONSO_HOME="/tmp/a \"b\""}"#
        );

        let opencode = McpStyle::OpenCodeEnv.launch(&server());
        assert_eq!(opencode.env[0].0, "OPENCODE_CONFIG_CONTENT");
        assert!(McpStyle::None.launch(&server()).args.is_empty());
    }

    #[test]
    fn stewart_runs_chat_with_first_message() {
        let adapters = builtin_adapters();
        let stewart = adapters.iter().find(|a| a.id() == "stewart").unwrap();
        assert_eq!(stewart.program(), "stewart");
        assert_eq!(stewart.default_args(), ["chat"]);
        assert_eq!(stewart.prompt_args("-brief"), ["--", "-brief"]);
        assert_eq!(stewart.mcp_launch(&server()), McpLaunch::default());
    }
}
