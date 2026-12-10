//! Agents configured with a JSON file holding a map of MCP servers
//! (Claude Code, Cursor, VS Code, OpenCode, ...).

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde_json::{Map, Value, json};

use super::{
    Integration, IntegrationState, SERVER_NAME, ServerCommand, backup_once, is_agonso_command,
    write_atomic,
};

/// Shape of one server entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EntryStyle {
    /// `{"command", "args", "env"}`
    Plain,
    /// `{"type": "stdio", "command", "args", "env"}`
    Stdio,
    /// OpenCode: `{"type": "local", "command": [cmd, ...args], "enabled", "environment"}`
    OpenCode,
}

impl EntryStyle {
    fn entry(self, server: &ServerCommand) -> Value {
        let env: Map<String, Value> = server
            .env
            .iter()
            .map(|(k, v)| (k.clone(), Value::String(v.clone())))
            .collect();
        let mut entry = match self {
            EntryStyle::Plain => json!({ "command": server.command, "args": server.args }),
            EntryStyle::Stdio => {
                json!({ "type": "stdio", "command": server.command, "args": server.args })
            }
            EntryStyle::OpenCode => {
                let mut command = vec![server.command.clone()];
                command.extend(server.args.iter().cloned());
                json!({ "type": "local", "command": command, "enabled": true })
            }
        };
        if !env.is_empty() {
            let key = if self == EntryStyle::OpenCode {
                "environment"
            } else {
                "env"
            };
            entry[key] = Value::Object(env);
        }
        entry
    }

    /// Whether `entry` starts an Agonso binary as an MCP server.
    fn is_agonso(self, entry: &Value) -> bool {
        let strings = |v: Option<&Value>| -> Vec<String> {
            v.and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|x| x.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default()
        };
        match self {
            EntryStyle::OpenCode => {
                let command = strings(entry.get("command"));
                command
                    .split_first()
                    .is_some_and(|(cmd, args)| is_agonso_command(cmd, args))
            }
            _ => entry
                .get("command")
                .and_then(Value::as_str)
                .is_some_and(|cmd| is_agonso_command(cmd, &strings(entry.get("args")))),
        }
    }
}

/// An agent whose MCP servers live in a JSON file.
pub struct JsonIntegration {
    pub id: &'static str,
    pub name: &'static str,
    /// Any of these (relative to home) existing means the agent is installed.
    pub detect: &'static [&'static str],
    /// Candidate config files, preferred first; the first existing one is
    /// used, else the last.
    pub files: &'static [&'static str],
    /// Key of the server map (`mcpServers`, `servers`, `mcp`).
    pub container: &'static str,
    pub style: EntryStyle,
    pub instructions: Option<&'static str>,
}

/// A parsed configuration file.
struct Config {
    root: Map<String, Value>,
    /// The file has comments or other JSONC: read it, but don't rewrite it.
    read_only_reason: Option<String>,
}

impl JsonIntegration {
    fn load(&self, home: &Path) -> Result<Config> {
        let path = self.config_path(home);
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(err) => return Err(err).with_context(|| format!("reading {}", path.display())),
        };
        if text.trim().is_empty() {
            return Ok(Config {
                root: Map::new(),
                read_only_reason: None,
            });
        }
        let stripped = strip_comments(&text);
        let read_only_reason = (stripped != text).then(|| {
            format!(
                "{} has comments; add the agonso server by hand",
                path.display()
            )
        });
        let value: Value = serde_json::from_str(&stripped).with_context(|| {
            format!(
                "{} is not plain JSON; add the agonso server by hand",
                path.display()
            )
        })?;
        let Value::Object(root) = value else {
            bail!("{} is not a JSON object", path.display());
        };
        Ok(Config {
            root,
            read_only_reason,
        })
    }

    fn save(&self, home: &Path, config: &Config) -> Result<()> {
        if let Some(reason) = &config.read_only_reason {
            bail!("{reason}");
        }
        let path = self.config_path(home);
        backup_once(&path);
        let mut text = serde_json::to_string_pretty(&Value::Object(config.root.clone()))?;
        text.push('\n');
        write_atomic(&path, &text)
    }

    fn current(&self, config: &Config) -> Option<Value> {
        config
            .root
            .get(self.container)
            .and_then(|c| c.get(SERVER_NAME))
            .cloned()
    }
}

impl Integration for JsonIntegration {
    fn id(&self) -> &'static str {
        self.id
    }

    fn name(&self) -> &'static str {
        self.name
    }

    fn detected(&self, home: &Path) -> bool {
        self.detect.iter().any(|p| home.join(p).exists())
    }

    fn config_path(&self, home: &Path) -> PathBuf {
        self.files
            .iter()
            .map(|f| home.join(f))
            .find(|p| p.exists())
            .unwrap_or_else(|| home.join(self.files.last().copied().unwrap_or_default()))
    }

    fn state(&self, home: &Path, server: &ServerCommand) -> IntegrationState {
        let config = match self.load(home) {
            Ok(config) => config,
            Err(err) => {
                return IntegrationState::Unsupported {
                    reason: format!("{err:#}"),
                };
            }
        };
        match self.current(&config) {
            None if config.read_only_reason.is_some() => IntegrationState::Unsupported {
                reason: config.read_only_reason.unwrap_or_default(),
            },
            None => IntegrationState::NotConnected,
            Some(entry) if !self.style.is_agonso(&entry) => IntegrationState::Manual,
            Some(entry) if entry == self.style.entry(server) => IntegrationState::Connected,
            Some(_) if config.read_only_reason.is_some() => IntegrationState::Connected,
            Some(_) => IntegrationState::NotConnected, // ours, but outdated
        }
    }

    fn connect(&self, home: &Path, server: &ServerCommand) -> Result<bool> {
        let mut config = self.load(home)?;
        let desired = self.style.entry(server);
        match self.current(&config) {
            Some(entry) if !self.style.is_agonso(&entry) => return Ok(false), // the user's own
            Some(entry) if entry == desired => return Ok(false),
            _ => {}
        }
        let container = config
            .root
            .entry(self.container.to_string())
            .or_insert_with(|| Value::Object(Map::new()));
        let Value::Object(servers) = container else {
            bail!(
                "'{}' in {} is not an object",
                self.container,
                self.config_path(home).display()
            );
        };
        servers.insert(SERVER_NAME.to_string(), desired);
        self.save(home, &config)?;
        Ok(true)
    }

    fn disconnect(&self, home: &Path) -> Result<bool> {
        let Ok(mut config) = self.load(home) else {
            return Ok(false);
        };
        let ours = self
            .current(&config)
            .is_some_and(|entry| self.style.is_agonso(&entry));
        if !ours {
            return Ok(false);
        }
        if let Some(Value::Object(servers)) = config.root.get_mut(self.container) {
            servers.remove(SERVER_NAME);
        }
        self.save(home, &config)?;
        Ok(true)
    }

    fn instructions_file(&self, home: &Path) -> Option<PathBuf> {
        self.instructions.map(|f| home.join(f))
    }
}

/// Remove `//` and `/* */` comments outside strings (JSONC → JSON).
fn strip_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut in_string = false;
    while let Some(c) = chars.next() {
        if in_string {
            out.push(c);
            match c {
                '\\' => {
                    if let Some(next) = chars.next() {
                        out.push(next);
                    }
                }
                '"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match (c, chars.peek()) {
            ('"', _) => {
                in_string = true;
                out.push(c);
            }
            ('/', Some('/')) => {
                for c in chars.by_ref() {
                    if c == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            ('/', Some('*')) => {
                chars.next();
                let mut last = ' ';
                for c in chars.by_ref() {
                    if last == '*' && c == '/' {
                        break;
                    }
                    last = c;
                }
            }
            _ => out.push(c),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_comments_but_not_urls() {
        let text = r#"{ "$schema": "https://x.io/a//b", // note
  /* block */ "a": 1 }"#;
        let stripped = strip_comments(text);
        assert!(stripped.contains("https://x.io/a//b"));
        assert!(!stripped.contains("note") && !stripped.contains("block"));
        let plain = r#"{ "$schema": "https://opencode.ai/config.json" }"#;
        assert_eq!(strip_comments(plain), plain);
    }
}
