//! Keeping the agents installed on this Mac connected to Agonso (see
//! [`crate::integrations`]).

use std::{path::PathBuf, sync::Arc, time::Duration};

use anyhow::{Result, bail};
use tracing::{info, warn};

use super::Daemon;
use crate::{
    control::types::{ConfigPatch, IntegrationRequest},
    integrations::{self, IntegrationState, IntegrationView, ServerCommand, VSCODE_EXTENSION},
};

/// Re-check agents' configurations this often (they may be reinstalled).
const SYNC_EVERY: Duration = Duration::from_secs(3600);

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

/// Whether this daemon may change files in the user's home outside Agonso's
/// own folder (agent configurations, `~/.ssh`): not development builds (in a
/// cargo `target/` folder) unless `AGONSO_INTEGRATIONS=1`.
pub(super) fn manages_user_files() -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let exe = std::fs::canonicalize(&exe).unwrap_or(exe);
    !exe.components().any(|c| c.as_os_str() == "target")
        || std::env::var("AGONSO_INTEGRATIONS").as_deref() == Ok("1")
}

/// The MCP server agents should start: this daemon's own binary. Development
/// builds (in a cargo `target/` folder) don't register themselves unless
/// `AGONSO_INTEGRATIONS=1`, so test daemons never touch the user's agents.
pub(super) fn integration_server() -> Option<ServerCommand> {
    let exe = std::env::current_exe().ok()?;
    let exe = std::fs::canonicalize(&exe).unwrap_or(exe);
    let dev_build = exe.components().any(|c| c.as_os_str() == "target");
    if dev_build && std::env::var("AGONSO_INTEGRATIONS").as_deref() != Ok("1") {
        return None;
    }
    let env = std::env::var("AGONSO_HOME")
        .map(|h| vec![("AGONSO_HOME".to_string(), h)])
        .unwrap_or_default();
    Some(ServerCommand {
        command: exe.to_string_lossy().into(),
        args: vec!["mcp".into()],
        env,
    })
}

/// Install (or update) the VS Code extension in the background, now that
/// the user chose to have it installed automatically.
pub(super) fn install_vscode_extension_soon() {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    runtime.spawn_blocking(|| {
        if let Err(err) = connect_vscode_extension() {
            warn!("could not install the VS Code extension: {err:#}");
        }
    });
}

/// Install or update the VS Code extension (needs VS Code and the bundled
/// `.vsix`). Returns whether anything changed.
fn connect_vscode_extension() -> Result<bool> {
    let (Some(home), Some(server)) = (home(), integration_server()) else {
        return Ok(false);
    };
    let Some(extension) = integrations::all()
        .into_iter()
        .find(|i| i.id() == VSCODE_EXTENSION)
    else {
        return Ok(false);
    };
    if !extension.detected(&home) || cfg!(any(target_os = "ios", target_os = "tvos")) {
        return Ok(false);
    }
    let changed = integrations::connect(extension.as_ref(), &home, &server, false)?;
    if changed {
        info!("installed the Agonso extension for VS Code");
    }
    Ok(changed)
}

impl Daemon {
    pub(super) async fn integrations_loop(self: Arc<Self>) {
        tokio::time::sleep(Duration::from_secs(10)).await;
        loop {
            let me = self.clone();
            let _ = tokio::task::spawn_blocking(move || me.sync_integrations()).await;
            tokio::time::sleep(SYNC_EVERY).await;
        }
    }

    /// Connect every detected agent that isn't switched off.
    pub(super) fn sync_integrations(&self) {
        let config = self.config();
        let (Some(home), Some(server)) = (home(), integration_server()) else {
            return;
        };
        if !config.integrate_agents || cfg!(any(target_os = "ios", target_os = "tvos")) {
            return;
        }
        for integration in integrations::all() {
            if !integration.detected(&home)
                || config
                    .integrations_disabled
                    .iter()
                    .any(|d| d == integration.id())
            {
                continue;
            }
            // The VS Code extension is installed (and kept updated) only once
            // the user said so (`vscode_extension_auto`).
            if integration.id() == VSCODE_EXTENSION && config.vscode_extension_auto != Some(true) {
                continue;
            }
            match integrations::connect(
                integration.as_ref(),
                &home,
                &server,
                config.session_start_context,
            ) {
                Ok(true) => info!("connected {} to Agonso", integration.name()),
                Ok(false) => {}
                Err(err) => warn!("could not connect {}: {err:#}", integration.name()),
            }
        }
    }

    pub fn integrations_view(&self) -> Vec<IntegrationView> {
        let config = self.config();
        let Some(home) = home() else {
            return Vec::new();
        };
        let server = integration_server();
        integrations::all()
            .iter()
            .map(|i| IntegrationView {
                id: i.id().into(),
                name: i.name().into(),
                detected: i.detected(&home),
                enabled: config.integrate_agents
                    && !config.integrations_disabled.iter().any(|d| d == i.id()),
                state: match &server {
                    Some(server) => i.state(&home, server),
                    None => IntegrationState::Unsupported {
                        reason: "development build (set AGONSO_INTEGRATIONS=1)".into(),
                    },
                },
                config_path: i.config_path(&home).display().to_string(),
                instructions_file: i.instructions_file(&home).map(|p| p.display().to_string()),
            })
            .collect()
    }

    /// Connect or disconnect one agent (`id`) or all of them.
    pub fn set_integration(&self, request: IntegrationRequest) -> Result<Vec<IntegrationView>> {
        let home = home().ok_or_else(|| anyhow::anyhow!("HOME is not set"))?;
        let all = request.id.as_deref().is_none_or(|id| id == "all");
        let known = integrations::all();
        if !all && !known.iter().any(|i| Some(i.id()) == request.id.as_deref()) {
            bail!("unknown agent '{}'", request.id.unwrap_or_default());
        }
        let mut disabled = self.config().integrations_disabled;
        if all {
            disabled.clear();
        } else if let Some(id) = &request.id {
            disabled.retain(|d| d != id);
            if !request.connect {
                disabled.push(id.clone());
            }
        }
        let vscode_only = request.id.as_deref() == Some(VSCODE_EXTENSION);
        self.patch_config(ConfigPatch {
            integrate_agents: all.then_some(request.connect),
            integrations_disabled: Some(disabled),
            // Removing the extension by hand also stops installing it automatically.
            vscode_extension_auto: (vscode_only && !request.connect).then_some(false),
            ..Default::default()
        })?;
        if request.connect && vscode_only {
            // By hand: install it whatever `vscode_extension_auto` says.
            connect_vscode_extension()?;
        } else if request.connect {
            self.sync_integrations();
        } else {
            for integration in known
                .iter()
                .filter(|i| all || Some(i.id()) == request.id.as_deref())
            {
                if let Err(err) = integrations::disconnect(integration.as_ref(), &home) {
                    warn!("could not disconnect {}: {err:#}", integration.name());
                }
            }
        }
        Ok(self.integrations_view())
    }
}
