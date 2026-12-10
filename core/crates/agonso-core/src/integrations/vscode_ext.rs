//! The Agonso extension for VS Code (`vscode-extension/` in the repository),
//! shipped inside the app as `Contents/Resources/agonso.vsix` and installed
//! with VS Code's own command line tool. It shows the circle in VS Code:
//! Macs, sessions as terminals, projects, services, moving work.

use std::path::{Path, PathBuf};

use anyhow::{Result, bail};

use super::{Integration, IntegrationState, ServerCommand};

/// Marketplace-style id of the extension (`publisher.name`).
const EXTENSION_ID: &str = "simplito.agonso";
/// Agonso's integration id for it (see `Config::vscode_extension_auto`).
pub const INTEGRATION_ID: &str = "vscode-extension";

pub struct VsCodeExtension;

/// VS Code's command line tool on this Mac.
pub fn code_cli() -> Option<PathBuf> {
    let home = std::env::var("HOME").unwrap_or_default();
    [
        "/Applications/Visual Studio Code.app/Contents/Resources/app/bin/code".to_string(),
        format!("{home}/Applications/Visual Studio Code.app/Contents/Resources/app/bin/code"),
        "/usr/local/bin/code".to_string(),
        "/opt/homebrew/bin/code".to_string(),
    ]
    .into_iter()
    .map(PathBuf::from)
    .find(|p| p.exists())
}

/// The `.vsix` next to the daemon binary (`Agonso.app/Contents/Resources`).
fn bundled_vsix(server: &ServerCommand) -> Option<PathBuf> {
    let helpers = Path::new(&server.command).parent()?;
    let vsix = helpers.parent()?.join("Resources/agonso.vsix");
    vsix.exists().then_some(vsix)
}

/// Installed versions of the extension (from `~/.vscode/extensions`).
fn installed_versions(home: &Path) -> Vec<String> {
    let prefix = format!("{EXTENSION_ID}-");
    std::fs::read_dir(home.join(".vscode/extensions"))
        .map(|entries| {
            entries
                .filter_map(|e| e.ok())
                .filter_map(|e| {
                    let name = e.file_name().to_string_lossy().to_string();
                    name.strip_prefix(&prefix).map(String::from)
                })
                .collect()
        })
        .unwrap_or_default()
}

impl Integration for VsCodeExtension {
    fn id(&self) -> &'static str {
        INTEGRATION_ID
    }

    fn name(&self) -> &'static str {
        "Agonso extension for VS Code"
    }

    fn detected(&self, _home: &Path) -> bool {
        code_cli().is_some()
    }

    fn config_path(&self, home: &Path) -> PathBuf {
        home.join(".vscode/extensions")
    }

    fn state(&self, home: &Path, server: &ServerCommand) -> IntegrationState {
        if bundled_vsix(server).is_none() {
            return IntegrationState::Unsupported {
                reason: "this Agonso build doesn't include the extension".into(),
            };
        }
        if installed_versions(home)
            .iter()
            .any(|v| v.starts_with(crate::VERSION))
        {
            IntegrationState::Connected
        } else {
            IntegrationState::NotConnected
        }
    }

    fn connect(&self, home: &Path, server: &ServerCommand) -> Result<bool> {
        if self.state(home, server) == IntegrationState::Connected {
            return Ok(false);
        }
        let (Some(cli), Some(vsix)) = (code_cli(), bundled_vsix(server)) else {
            bail!("VS Code or the bundled extension is missing");
        };
        let out = std::process::Command::new(cli)
            .arg("--install-extension")
            .arg(&vsix)
            .arg("--force")
            .output()?;
        if !out.status.success() {
            bail!(
                "installing the VS Code extension failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        Ok(true)
    }

    fn disconnect(&self, home: &Path) -> Result<bool> {
        if installed_versions(home).is_empty() {
            return Ok(false);
        }
        let Some(cli) = code_cli() else {
            return Ok(false);
        };
        let out = std::process::Command::new(cli)
            .args(["--uninstall-extension", EXTENSION_ID])
            .output()?;
        Ok(out.status.success())
    }
}
