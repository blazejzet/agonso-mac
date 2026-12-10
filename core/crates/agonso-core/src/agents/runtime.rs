//! Agent runtimes: where an agent process runs.

use std::{collections::BTreeMap, path::PathBuf, sync::Arc};

use anyhow::{Result, bail};
use portable_pty::CommandBuilder;

use super::AgentAdapter;

/// Everything a runtime needs to build the command.
pub struct Launch<'a> {
    pub adapter: &'a dyn AgentAdapter,
    /// Program to execute (adapter default or user override).
    pub program: String,
    pub args: Vec<String>,
    pub cwd: PathBuf,
    /// Extra environment for the agent.
    pub env: Vec<(String, String)>,
    /// Credentials for sandboxed runtimes (name, value), from the Keychain
    /// (see [`crate::credentials`]). Native sessions don't get them: they
    /// run with the user's own logins.
    pub secrets: Vec<(String, String)>,
}

/// A place agents can run.
pub trait AgentRuntime: Send + Sync {
    /// Stable id (`native`, `container`).
    fn id(&self) -> &'static str;
    fn description(&self) -> &'static str;
    /// Whether this runtime can be used on this machine right now.
    fn available(&self) -> bool;
    /// Build the command to spawn inside a PTY.
    fn command(&self, launch: &Launch<'_>) -> Result<CommandBuilder>;
}

/// Run the agent directly on the Mac, inside the user's login shell, so it
/// sees the same PATH, tools, credentials and files as in Terminal.
pub struct NativeRuntime;

impl AgentRuntime for NativeRuntime {
    fn id(&self) -> &'static str {
        "native"
    }
    fn description(&self) -> &'static str {
        "Directly on this Mac, in your login shell"
    }
    fn available(&self) -> bool {
        true
    }
    fn command(&self, launch: &Launch<'_>) -> Result<CommandBuilder> {
        let mut cmd = CommandBuilder::new(crate::util::user_shell());
        // `exec "$0" "$@"` replaces the shell with the agent, keeping argv intact.
        cmd.args(["-l", "-i", "-c", "exec \"$0\" \"$@\""]);
        cmd.arg(&launch.program);
        for arg in &launch.args {
            cmd.arg(arg);
        }
        cmd.cwd(&launch.cwd);
        apply_terminal_env(&mut cmd);
        for (key, value) in &launch.env {
            cmd.env(key, value);
        }
        Ok(cmd)
    }
}

/// Run the agent in a throwaway container (Docker-compatible engine) with only
/// the working directory mounted at `/workspace`.
pub struct ContainerRuntime {
    engine: String,
    image: String,
    /// Environment variable names passed from the user's login shell into
    /// the container (API keys the agent CLIs need).
    pass_env: Vec<String>,
    availability: std::sync::Mutex<Option<(std::time::Instant, bool)>>,
}

impl ContainerRuntime {
    pub fn new(engine: impl Into<String>, image: impl Into<String>, pass_env: Vec<String>) -> Self {
        Self {
            engine: crate::util::find_container_engine(&engine.into()),
            image: image.into(),
            pass_env,
            availability: std::sync::Mutex::new(None),
        }
    }
}

impl AgentRuntime for ContainerRuntime {
    fn id(&self) -> &'static str {
        "container"
    }
    fn description(&self) -> &'static str {
        "Isolated container with only the working directory mounted"
    }
    fn available(&self) -> bool {
        let mut cached = self.availability.lock().unwrap();
        if let Some((at, ok)) = *cached
            && at.elapsed() < std::time::Duration::from_secs(60)
        {
            return ok;
        }
        let ok = std::process::Command::new(&self.engine)
            .args(["version", "--format", "{{.Server.Version}}"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        *cached = Some((std::time::Instant::now(), ok));
        ok
    }
    fn command(&self, launch: &Launch<'_>) -> Result<CommandBuilder> {
        let Some(install) = launch.adapter.container_install() else {
            bail!("{} cannot run in a container yet", launch.adapter.name());
        };
        let program = launch.adapter.program();
        let quoted_args: Vec<String> = launch.args.iter().map(|a| shell_quote(a)).collect();
        let script = format!(
            "command -v {program} >/dev/null 2>&1 || {{ echo 'agonso: installing {program}...'; {install} >/dev/null; }}; exec {program} {}",
            quoted_args.join(" ")
        );
        // Run the engine through the login shell so `-e NAME` picks up the
        // user's exported API keys (the daemon's own environment is minimal).
        // Stored credentials reach the engine as `__AGONSO_CRED_<n>` in its
        // environment and are exported under their real names after the
        // login profile ran (so they win), never on a command line.
        let mut cmd = CommandBuilder::new(crate::util::user_shell());
        let mut prelude = String::new();
        for (i, (name, value)) in launch.secrets.iter().enumerate() {
            if crate::credentials::validate_name(name).is_err() {
                continue;
            }
            let carrier = format!("__AGONSO_CRED_{i}");
            prelude.push_str(&format!("export {name}=\"${carrier}\"; unset {carrier}; "));
            cmd.env(&carrier, value);
        }
        cmd.args(["-l", "-c", &format!("{prelude}exec \"$0\" \"$@\"")]);
        cmd.arg(&self.engine);
        cmd.args(["run", "--rm", "-it", "-e", "TERM=xterm-256color"]);
        let mut passed: Vec<&str> = Vec::new();
        for name in self
            .pass_env
            .iter()
            .map(String::as_str)
            .chain(launch.secrets.iter().map(|(n, _)| n.as_str()))
        {
            if !passed.contains(&name) && crate::credentials::validate_name(name).is_ok() {
                cmd.args(["-e", name]);
                passed.push(name);
            }
        }
        cmd.arg("-v");
        cmd.arg(format!("{}:/workspace", launch.cwd.display()));
        cmd.args(["-w", "/workspace", &self.image, "sh", "-c", &script]);
        cmd.cwd(&launch.cwd);
        apply_terminal_env(&mut cmd);
        Ok(cmd)
    }
}

fn apply_terminal_env(cmd: &mut CommandBuilder) {
    cmd.env("TERM", "xterm-256color");
    cmd.env("COLORTERM", "truecolor");
    cmd.env("AGONSO_SESSION", "1");
}

fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// The runtimes available on this machine.
pub struct RuntimeRegistry {
    runtimes: BTreeMap<&'static str, Arc<dyn AgentRuntime>>,
}

impl RuntimeRegistry {
    pub fn new(runtimes: Vec<Arc<dyn AgentRuntime>>) -> Self {
        Self {
            runtimes: runtimes.into_iter().map(|r| (r.id(), r)).collect(),
        }
    }

    pub fn get(&self, id: &str) -> Option<Arc<dyn AgentRuntime>> {
        self.runtimes.get(id).cloned()
    }

    pub fn ids(&self) -> Vec<&'static str> {
        self.runtimes.keys().copied().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn container_credentials_stay_off_the_command_line() {
        let adapters = super::super::adapter::builtin_adapters();
        let claude = adapters
            .iter()
            .find(|a| a.id() == "claude-code")
            .expect("claude-code adapter");
        let runtime = ContainerRuntime::new("docker", "node:22", vec!["ANTHROPIC_API_KEY".into()]);
        let launch = Launch {
            adapter: claude.as_ref(),
            program: "claude".into(),
            args: vec![],
            cwd: PathBuf::from("/tmp"),
            env: vec![],
            secrets: vec![
                ("ANTHROPIC_API_KEY".into(), "sk-secret-value".into()),
                ("CLAUDE_CODE_OAUTH_TOKEN".into(), "oauth-secret".into()),
            ],
        };
        let cmd = runtime.command(&launch).unwrap();
        let argv: Vec<String> = cmd
            .get_argv()
            .iter()
            .map(|a| a.to_string_lossy().to_string())
            .collect();
        let joined = argv.join(" ");
        assert!(!joined.contains("sk-secret-value") && !joined.contains("oauth-secret"));
        // Exported under the real names after the login profile ran...
        assert!(joined.contains("export ANTHROPIC_API_KEY=\"$__AGONSO_CRED_0\""));
        assert!(joined.contains("export CLAUDE_CODE_OAUTH_TOKEN=\"$__AGONSO_CRED_1\""));
        // ...passed into the container by name, once each.
        assert_eq!(joined.matches("-e ANTHROPIC_API_KEY").count(), 1);
        assert_eq!(joined.matches("-e CLAUDE_CODE_OAUTH_TOKEN").count(), 1);
        assert_eq!(
            cmd.get_env("__AGONSO_CRED_0")
                .map(|v| v.to_string_lossy().to_string()),
            Some("sk-secret-value".into())
        );
    }
}
