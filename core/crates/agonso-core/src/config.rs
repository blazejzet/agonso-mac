//! On-disk layout and user configuration.
//!
//! Everything Agonso stores lives under one home directory:
//! `$AGONSO_HOME`, or `~/Library/Application Support/Agonso` on macOS,
//! `$XDG_DATA_HOME/agonso` (`~/.local/share/agonso`) elsewhere.
//! Running several daemons on one machine (for testing) is just a matter of
//! giving each its own `AGONSO_HOME`.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::{
    edition,
    util::{read_json, write_json},
};

/// `relay_url` value selecting the public n0 relays (official edition only,
/// see [`crate::edition::PUBLIC_N0_RELAYS`]).
pub const PUBLIC_RELAYS: &str = "n0";

/// Which relays the endpoint uses (see [`Config::relays`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Relays<'a> {
    /// No relays: direct connections only.
    Off,
    /// The public n0 relays.
    PublicN0,
    /// One `iroh-relay`: the edition's default or the user's own.
    Custom(&'a str),
}

/// A relay setting as people give it (`agonso config set relay-url`, the
/// app's Relay setting): see [`RelayChoice::parse`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelayChoice {
    /// The edition's relay (`relay_url` unset).
    Default,
    /// The public n0 relays.
    PublicN0,
    /// Direct connections only (`disable_relay`; `relay_url` is kept).
    Off,
    /// Your own `iroh-relay`, as a normalized `https://host[:port]` URL.
    Own(String),
}

impl RelayChoice {
    /// `default`, `n0`, `off` or the address of your own relay
    /// (`relay.example.com` means `https://relay.example.com`).
    pub fn parse(value: &str) -> Result<Self> {
        let value = value.trim();
        match value.to_ascii_lowercase().as_str() {
            "" | "default" | "agonso" => return Ok(Self::Default),
            "off" | "none" | "direct" => return Ok(Self::Off),
            PUBLIC_RELAYS => {
                anyhow::ensure!(
                    edition::PUBLIC_N0_RELAYS,
                    "the public n0 relays are not available in this edition"
                );
                return Ok(Self::PublicN0);
            }
            _ => {}
        }
        let text = if value.contains("://") {
            value.to_string()
        } else {
            format!("https://{value}")
        };
        let url =
            url::Url::parse(&text).with_context(|| format!("invalid relay address {value:?}"))?;
        let host = url
            .host_str()
            .filter(|h| !h.is_empty())
            .with_context(|| format!("the relay address {value:?} has no host name"))?;
        let local = matches!(host, "localhost" | "127.0.0.1" | "[::1]");
        match url.scheme() {
            "https" => {}
            // Tests run a relay on this machine without a certificate.
            "http" if local => {}
            other => anyhow::bail!("a relay address starts with https:// (not {other}://)"),
        }
        anyhow::ensure!(
            matches!(url.path(), "" | "/") && url.query().is_none() && url.fragment().is_none(),
            "give the relay as https://host (without a path): {value:?}"
        );
        let normalized = url.as_str().trim_end_matches('/').to_string();
        edition::check_endpoint(&normalized)?;
        Ok(Self::Own(normalized))
    }

    /// Put this choice into `config`.
    pub fn apply(&self, config: &mut Config) {
        match self {
            Self::Default => {
                config.relay_url = None;
                config.disable_relay = false;
            }
            Self::PublicN0 => {
                config.relay_url = Some(PUBLIC_RELAYS.into());
                config.disable_relay = false;
            }
            Self::Off => config.disable_relay = true,
            Self::Own(url) => {
                config.relay_url = Some(url.clone());
                config.disable_relay = false;
            }
        }
    }
}

/// File-system layout of an Agonso home directory.
#[derive(Debug, Clone)]
pub struct Paths {
    pub home: PathBuf,
}

impl Paths {
    /// Resolve the home directory from `AGONSO_HOME` or the platform default.
    pub fn resolve() -> Result<Self> {
        if let Some(home) = std::env::var_os("AGONSO_HOME") {
            return Ok(Self {
                home: PathBuf::from(home),
            });
        }
        let user_home = std::env::var_os("HOME").context("HOME is not set")?;
        let home = if cfg!(target_os = "macos") {
            PathBuf::from(user_home).join("Library/Application Support/Agonso")
        } else {
            match std::env::var_os("XDG_DATA_HOME").filter(|d| !d.is_empty()) {
                Some(data) => PathBuf::from(data).join("agonso"),
                None => PathBuf::from(user_home).join(".local/share/agonso"),
            }
        };
        Ok(Self { home })
    }

    pub fn at(home: impl Into<PathBuf>) -> Self {
        Self { home: home.into() }
    }

    pub fn ensure(&self) -> Result<()> {
        std::fs::create_dir_all(&self.home)
            .with_context(|| format!("creating {}", self.home.display()))?;
        // Keys, tokens and settings live here: nobody else on this Mac looks in.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&self.home, std::fs::Permissions::from_mode(0o700));
        }
        Ok(())
    }

    pub fn config(&self) -> PathBuf {
        self.home.join("config.json")
    }
    pub fn secret_key(&self) -> PathBuf {
        self.home.join("machine.key")
    }
    /// Exists while a message waits for a session outside Agonso.
    pub fn steer_waiting(&self) -> PathBuf {
        self.home.join("steer-waiting")
    }
    pub fn circle(&self) -> PathBuf {
        self.home.join("circle.json")
    }
    pub fn peers(&self) -> PathBuf {
        self.home.join("peers.json")
    }
    pub fn services(&self) -> PathBuf {
        self.home.join("services.json")
    }
    /// Agonso's API keys for local model servers (0600).
    pub fn model_access(&self) -> PathBuf {
        self.home.join("model-access.json")
    }
    pub fn forwards(&self) -> PathBuf {
        self.home.join("forwards.json")
    }
    pub fn workshop_state(&self) -> PathBuf {
        self.home.join("workshop-state.json")
    }
    pub fn workshop_approvals(&self) -> PathBuf {
        self.home.join("workshop-approvals.json")
    }
    pub fn workshop_history(&self) -> PathBuf {
        self.home.join("workshop-history")
    }
    pub fn control(&self) -> PathBuf {
        self.home.join("control.json")
    }
    pub fn daemon_log(&self) -> PathBuf {
        self.home.join("daemon.log")
    }
    pub fn projects(&self) -> PathBuf {
        self.home.join("projects.json")
    }
    pub fn mounts(&self) -> PathBuf {
        self.home.join("mounts.json")
    }
    /// Temporary archives of projects being handed off.
    pub fn handoff_dir(&self) -> PathBuf {
        self.home.join("handoff")
    }
    /// Present while the daemon restarts into a new version.
    pub fn restart_marker(&self) -> PathBuf {
        self.home.join("restart.marker")
    }
    /// Conversation ids of Agonso's own sessions (never listed as external).
    pub fn external_own(&self) -> PathBuf {
        self.home.join("external-own.json")
    }
    /// Marks Claude Code's `Notification` hook leaves (`agonso activity --hook`).
    pub fn activity_marks(&self) -> PathBuf {
        self.home.join("activity/claude")
    }
    /// Notes other machines left on this one's board.
    pub fn board(&self) -> PathBuf {
        self.home.join("board.json")
    }
    /// The controller's newest list of isolated machines.
    pub fn isolation(&self) -> PathBuf {
        self.home.join("isolation.json")
    }
}

/// User-editable configuration (`config.json`).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// Human-readable machine name shown to the rest of the circle.
    pub machine_name: String,
    /// Base URL of the pairing rendezvous.
    pub rendezvous_url: String,
    /// Port of the local control API (127.0.0.1). 0 picks a free port.
    pub control_port: u16,
    /// Port of the by-name HTTP proxy (`http://<service>.<machine>.localhost:<port>`).
    /// 0 disables the proxy.
    pub proxy_port: u16,
    /// The shared workshop directory.
    pub workshop_dir: PathBuf,
    /// Ask on this Mac's screen before joining a circle, adding a machine,
    /// approving a script or loosening who may run things here. Turn it off
    /// (by hand, in this file) only on a Mac nobody sits at.
    pub confirm_on_screen: bool,
    /// Where other machines' projects are mounted (`<machine>/<project>`).
    pub mounts_dir: PathBuf,
    /// Make dev servers that agent sessions start on other machines
    /// reachable here on the same port (only sessions this machine started).
    pub auto_forward_session_ports: bool,
    /// Expose running Docker containers' published ports to the whole
    /// circle automatically (off: suggest them only).
    pub auto_expose_docker: bool,
    /// Mount projects other machines share with this one automatically.
    pub auto_mount_projects: bool,
    /// Share this Mac's screen with the circle whenever macOS Screen
    /// Sharing is on (turning sharing off in Agonso clears this).
    pub auto_share_screen: bool,
    /// Share this Mac's SSH server with the circle whenever macOS Remote
    /// Login is on, and let the circle's machines log in with their Agonso
    /// keys (see [`crate::ssh`]).
    pub auto_share_ssh: bool,
    /// Share model servers running on this Mac (Ollama, LM Studio, ...) with
    /// the circle automatically, except the ones in `models_not_shared`.
    pub auto_share_models: bool,
    /// Keep this Mac from sleeping when idle while it is on AC power and in a
    /// circle with other machines, so it stays reachable (see
    /// [`crate::power`]). The display still sleeps.
    pub keep_awake: bool,
    /// Find agent sessions Agonso did not start (Claude Code and Codex in
    /// VS Code, Xcode, a terminal...; see [`crate::agents::external`]).
    pub external_sessions: bool,
    /// Let the circle's controller see those sessions, read their
    /// conversations and continue them in Agonso.
    pub share_external_with_controller: bool,
    /// The same for every machine of the circle.
    pub share_external_with_circle: bool,
    /// The user's phones (confirmed on the controller's screen) read those sessions and answer what they ask (see
    /// [`crate::agents::questions`]).
    pub phones_answer_external: bool,
    /// Tell every machine of the circle what this Mac's agent sessions are
    /// doing: agent, project folder name, state and kind of work, never any
    /// text (see [`crate::agents::activity`]). Apps such as the TV show it.
    pub share_activity_with_circle: bool,
    /// Model servers (ids) the user stopped sharing; not shared again
    /// automatically until shared by hand.
    pub models_not_shared: Vec<String>,
    /// Add `<machine>.agonso` entries to `~/.ssh` for machines sharing SSH.
    pub ssh_client_config: bool,
    /// Port of the local SSH server.
    pub ssh_port: u16,
    /// A session started from another machine shares its folder with that
    /// machine (which then mounts it).
    pub auto_share_session_folders: bool,
    /// Give agent sessions the Agonso MCP server (services, projects,
    /// workshop, models) and its instructions.
    pub session_mcp: bool,
    /// Register the Agonso MCP server and instructions with the agents
    /// installed on this Mac (Claude Code, Codex, Cursor, VS Code, ...).
    pub integrate_agents: bool,
    /// Give every Claude Code session on this Mac (also ones Agonso did not
    /// start) live circle context at start: a `SessionStart` hook running
    /// `agonso context --hook`. Part of the Claude Code integration.
    pub session_start_context: bool,
    /// Agents (integration ids) the user disconnected.
    pub integrations_disabled: Vec<String>,
    /// The Agonso extension for VS Code (integration `vscode-extension`):
    /// `null` = not decided yet (the app asks), `true` = install it and keep
    /// it updated (hourly sync, after updates), `false` = never install it
    /// automatically (installing it by hand still works).
    pub vscode_extension_auto: Option<bool>,
    /// Allow other circle machines to start agent sessions on this machine.
    /// Off by default: nothing is shared until the user opts in.
    pub allow_remote_agents: bool,
    /// Agent work comes to this machine only as notes on its board: other
    /// machines can't start or drive agent sessions here, whatever
    /// `allow_remote_agents` says (see [`crate::board`]).
    pub agent_work_via_board: bool,
    /// The agent (adapter id, e.g. `claude-code`) that takes the tasks and
    /// questions left on this machine's board, one at a time, in an Agonso
    /// session. None: nobody takes them.
    pub board_agent: Option<String>,
    /// Before that agent starts on a note, someone who may approve here (the
    /// controller, `remote_approvers` such as your iPhone) approves it.
    pub board_ask_first: bool,
    /// Where that agent works (default: `~/Agonso Board`).
    pub board_agent_folder: Option<String>,
    /// How often online peers are polled for status (seconds).
    pub gossip_interval_secs: u64,
    /// How often the workshop directory is scanned for changes (seconds).
    pub workshop_scan_secs: u64,
    /// Overrides for agent program paths, keyed by adapter id
    /// (e.g. `{"claude-code": "/opt/homebrew/bin/claude"}`).
    pub agent_programs: std::collections::BTreeMap<String, String>,
    /// Default container image for the `container` agent runtime.
    pub container_image: String,
    /// Environment variables passed from your login shell into agent
    /// containers (only names; values never touch Agonso's config).
    pub container_env: Vec<String>,
    /// Credentials given to agents in containers: variable name → agent ids
    /// it is for (empty: all). Only names; the values are in the Keychain
    /// (see [`crate::credentials`]).
    pub container_credentials: std::collections::BTreeMap<String, Vec<String>>,
    /// Machines (names or ids) allowed to approve workshop files on this
    /// machine remotely, e.g. your iPhone. The circle's controller always may.
    pub remote_approvers: Vec<String>,
    /// Run the workshop (scan and sync). Off on phones.
    pub workshop_enabled: bool,
    /// Trust workshop files from circle members right away (executables run
    /// without asking). Approvals stay when it is turned off.
    pub workshop_auto_approve: bool,
    /// Also store the workshop in this git repository (commit, merge, push;
    /// see [`crate::workshop::git`]). Best set on one machine.
    pub workshop_git_remote: Option<String>,
    /// Branch of `workshop_git_remote`.
    pub workshop_git_branch: String,
    /// Seconds between rounds with `workshop_git_remote`.
    pub workshop_git_secs: u64,
    /// Offer agent sessions on this machine. Off on phones.
    pub agents_enabled: bool,
    /// Disable iroh relays (direct connections only). Useful for LAN tests.
    pub disable_relay: bool,
    /// The iroh relay used when two machines can't connect directly.
    /// Unset: the edition's relay ([`crate::edition::DEFAULT_RELAY_URL`];
    /// none in the public edition); [`PUBLIC_RELAYS`] (`"n0"`): the public n0
    /// relays; any other URL: your own `iroh-relay`.
    pub relay_url: Option<String>,
    /// Port of the OpenAI-compatible model gateway. 0 disables it.
    pub models_port: u16,
    /// Extra OpenAI-compatible model servers to detect, by id, name and port.
    pub model_servers: Vec<crate::models::KnownServer>,
    /// Also look for the well-known ones (DeepFellow Infra, LM Studio, Ollama,
    /// MLX) on their usual ports. Off: only `model_servers`.
    pub builtin_model_servers: bool,
    /// Check for updates at all. Off on phones (the App Store updates them).
    pub updates_enabled: bool,
    /// Download and install new versions without asking.
    pub auto_update: bool,
    /// Release channel: `stable` (default) or `beta`.
    pub update_channel: String,
    /// Override the update feed URL (default
    /// `<edition feed base>/<channel>.json`, see [`crate::edition::DEFAULT_FEED_BASE`]).
    pub update_url: Option<String>,
    /// Tell the circle's phones by push notification when something here
    /// waits for the user (see [`crate::push`]).
    pub push_notifications: bool,
    /// Push service (default: the edition's, [`crate::edition::DEFAULT_PUSH_URL`]).
    pub push_url: Option<String>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            machine_name: default_machine_name(),
            rendezvous_url: edition::DEFAULT_RENDEZVOUS.unwrap_or_default().to_string(),
            control_port: 7770,
            proxy_port: 7780,
            workshop_dir: default_workshop_dir(),
            confirm_on_screen: true,
            mounts_dir: default_agonso_dir().join("Mounts"),
            auto_forward_session_ports: true,
            auto_expose_docker: false,
            auto_mount_projects: true,
            auto_share_screen: true,
            auto_share_ssh: true,
            auto_share_models: true,
            keep_awake: true,
            external_sessions: true,
            share_external_with_controller: true,
            share_external_with_circle: false,
            phones_answer_external: true,
            share_activity_with_circle: true,
            models_not_shared: Vec::new(),
            ssh_client_config: true,
            ssh_port: 22,
            auto_share_session_folders: true,
            session_mcp: true,
            integrate_agents: true,
            session_start_context: true,
            integrations_disabled: Vec::new(),
            vscode_extension_auto: None,
            allow_remote_agents: false,
            agent_work_via_board: false,
            board_agent: None,
            board_ask_first: true,
            push_notifications: true,
            push_url: None,
            board_agent_folder: None,
            gossip_interval_secs: 5,
            workshop_scan_secs: 3,
            agent_programs: Default::default(),
            container_image: "node:22-alpine".to_string(),
            container_credentials: Default::default(),
            container_env: [
                "ANTHROPIC_API_KEY",
                "OPENAI_API_KEY",
                "GEMINI_API_KEY",
                "OPENROUTER_API_KEY",
            ]
            .map(String::from)
            .to_vec(),
            disable_relay: false,
            relay_url: None,
            remote_approvers: Vec::new(),
            workshop_enabled: true,
            workshop_auto_approve: false,
            workshop_git_remote: None,
            workshop_git_branch: "main".to_string(),
            workshop_git_secs: 120,
            agents_enabled: true,
            models_port: 7781,
            model_servers: Vec::new(),
            builtin_model_servers: true,
            updates_enabled: edition::DEFAULT_FEED_BASE.is_some(),
            auto_update: true,
            update_channel: "stable".to_string(),
            update_url: None,
        }
    }
}

impl Config {
    /// Load `config.json`, creating it with defaults on first run.
    /// Environment overrides (`AGONSO_RENDEZVOUS`, `AGONSO_NAME`,
    /// `AGONSO_CONTROL_PORT`, `AGONSO_PROXY_PORT`, `AGONSO_WORKSHOP`,
    /// `AGONSO_MODELS_PORT`, `AGONSO_UPDATE_URL`) are
    /// applied on top but never written back.
    pub fn load_or_init(paths: &Paths) -> Result<Self> {
        let mut config = match read_json::<Config>(&paths.config())? {
            Some(config) => config,
            None => {
                let mut config = Config::default();
                // Separate homes (tests) get separate workshops by default.
                if std::env::var_os("AGONSO_HOME").is_some() {
                    config.workshop_dir = paths.home.join("Workshop");
                    config.mounts_dir = paths.home.join("Mounts");
                }
                write_json(&paths.config(), &config)?;
                config
            }
        };
        if let Ok(v) = std::env::var("AGONSO_RENDEZVOUS") {
            config.rendezvous_url = v;
        }
        if let Ok(v) = std::env::var("AGONSO_NAME") {
            config.machine_name = v;
        }
        if let Ok(v) = std::env::var("AGONSO_CONTROL_PORT") {
            config.control_port = v.parse()?;
        }
        if let Ok(v) = std::env::var("AGONSO_PROXY_PORT") {
            config.proxy_port = v.parse()?;
        }
        if let Ok(v) = std::env::var("AGONSO_WORKSHOP") {
            config.workshop_dir = v.into();
        }
        if let Ok(v) = std::env::var("AGONSO_MODELS_PORT") {
            config.models_port = v.parse()?;
        }
        if let Ok(v) = std::env::var("AGONSO_UPDATE_URL") {
            config.update_url = Some(v);
        }
        if let Ok(v) = std::env::var("AGONSO_RELAY_URL") {
            config.relay_url = Some(v);
        }
        Ok(config)
    }

    /// The relays this machine registers with (see [`Config::relay_url`]).
    /// A relay the edition refuses means no relay ([`Config::relay_problem`]
    /// says why).
    pub fn relays(&self) -> Relays<'_> {
        if self.disable_relay {
            return Relays::Off;
        }
        match self.relay_url.as_deref().map(str::trim) {
            None | Some("") => edition::DEFAULT_RELAY_URL.map_or(Relays::Off, Relays::Custom),
            Some(v) if v.eq_ignore_ascii_case(PUBLIC_RELAYS) => {
                if edition::PUBLIC_N0_RELAYS {
                    Relays::PublicN0
                } else {
                    Relays::Off
                }
            }
            Some(v) if edition::check_endpoint(v).is_ok() => Relays::Custom(v),
            Some(_) => Relays::Off,
        }
    }

    /// Why a configured relay is not used, if it isn't.
    pub fn relay_problem(&self) -> Option<String> {
        if self.disable_relay {
            return None;
        }
        match self.relay_url.as_deref().map(str::trim) {
            None | Some("") if edition::DEFAULT_RELAY_URL.is_none() => {
                Some("no relay configured (set relay_url to your own iroh-relay)".into())
            }
            None | Some("") => None,
            Some(v) if v.eq_ignore_ascii_case(PUBLIC_RELAYS) => (!edition::PUBLIC_N0_RELAYS)
                .then(|| "the public n0 relays are not available in this edition".into()),
            Some(v) => edition::check_endpoint(v).err().map(|e| format!("{e:#}")),
        }
    }

    /// Persist the configuration (used by `agonso config set`).
    pub fn save(&self, paths: &Paths) -> Result<()> {
        write_json(&paths.config(), self)
    }
}

/// How local clients find and authenticate to a running daemon
/// (`control.json`, readable only by the user).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ControlInfo {
    pub port: u16,
    pub token: String,
    pub pid: u32,
    pub version: String,
}

impl ControlInfo {
    pub fn read(paths: &Paths) -> Result<Option<Self>> {
        read_json(&paths.control())
    }

    pub fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }
}

fn default_machine_name() -> String {
    #[cfg(target_os = "macos")]
    if let Ok(out) = std::process::Command::new("/usr/sbin/scutil")
        .args(["--get", "ComputerName"])
        .output()
    {
        let name = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if out.status.success() && !name.is_empty() {
            return name;
        }
    }
    std::process::Command::new("/bin/hostname")
        .output()
        .ok()
        .map(|o| {
            String::from_utf8_lossy(&o.stdout)
                .trim()
                .trim_end_matches(".local")
                .to_string()
        })
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "machine".to_string())
}

fn default_agonso_dir() -> PathBuf {
    std::env::var_os("HOME")
        .map(|h| Path::new(&h).join("Agonso"))
        .unwrap_or_else(|| PathBuf::from("Agonso"))
}

fn default_workshop_dir() -> PathBuf {
    default_agonso_dir().join("Workshop")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relay_selection() {
        let default = edition::DEFAULT_RELAY_URL.map_or(Relays::Off, Relays::Custom);
        let mut config = Config::default();
        assert_eq!(config.relays(), default);
        assert_eq!(
            config.relay_problem().is_some(),
            edition::DEFAULT_RELAY_URL.is_none()
        );
        config.relay_url = Some("N0".into());
        let n0 = if edition::PUBLIC_N0_RELAYS {
            Relays::PublicN0
        } else {
            Relays::Off
        };
        assert_eq!(config.relays(), n0);
        config.relay_url = Some("https://relay.example.com".into());
        assert_eq!(config.relays(), Relays::Custom("https://relay.example.com"));
        assert_eq!(config.relay_problem(), None);
        config.disable_relay = true;
        assert_eq!(config.relays(), Relays::Off);
        // Configs written before 0.3.3 store `"relay_url": null`.
        let old: Config = serde_json::from_value(serde_json::json!({"relay_url": null})).unwrap();
        assert_eq!(old.relays(), default);
    }

    #[test]
    fn relay_choices() {
        let own = |v: &str| RelayChoice::parse(v).unwrap();
        assert_eq!(own("default"), RelayChoice::Default);
        assert_eq!(own(" OFF "), RelayChoice::Off);
        assert_eq!(
            own("relay.example.com"),
            RelayChoice::Own("https://relay.example.com".into())
        );
        assert_eq!(
            own("https://relay.example.com:8443/"),
            RelayChoice::Own("https://relay.example.com:8443".into())
        );
        assert_eq!(
            own("http://127.0.0.1:3340"),
            RelayChoice::Own("http://127.0.0.1:3340".into())
        );
        for bad in [
            "http://relay.example.com",
            "ftp://relay.example.com",
            "https://relay.example.com/some/path",
            "https://",
        ] {
            assert!(RelayChoice::parse(bad).is_err(), "{bad} accepted");
        }
        assert_eq!(RelayChoice::parse("n0").is_ok(), edition::PUBLIC_N0_RELAYS);

        // Off keeps the address, so turning the relay on again finds it.
        let mut config = Config::default();
        own("relay.example.com").apply(&mut config);
        own("off").apply(&mut config);
        assert_eq!(config.relays(), Relays::Off);
        assert_eq!(
            config.relay_url.as_deref(),
            Some("https://relay.example.com")
        );
        own("default").apply(&mut config);
        assert_eq!(config.relay_url, None);
        assert!(!config.disable_relay);
    }
}
