//! `agonso update`: check for, install and restart into new versions.

use std::{io::Write, time::Duration};

use agonso_core::control::{
    client::ControlClient,
    types::{RestartRequest, UpdateState, UpdateView},
};
use anyhow::{Result, bail};
use serde_json::{Value, json};

use crate::output::Output;

pub async fn update(
    client: &ControlClient,
    out: &Output,
    check_only: bool,
    restart: bool,
    force: bool,
) -> Result<()> {
    if restart {
        let _: Value = client
            .post("/v1/update/restart", &RestartRequest { force })
            .await?;
        println!("the daemon is restarting");
        return Ok(());
    }

    let view: UpdateView = client.post("/v1/update/check", &json!({})).await?;
    // Downloaded and waiting for the restart: the daemon still lists that
    // release as `latest`, but there is nothing left to install.
    if let Some(text) = describe_installed(&view) {
        return out.value(&view, || text);
    }
    let Some(latest) = view.latest.clone() else {
        return out.value(&view, || {
            let mut text = format!("Agonso {} is up to date ({} channel)", view.current_version, view.channel);
            if view.restart_pending {
                text.push_str("\na newer version is installed; it starts when no session is running (agonso update --restart)");
            }
            text
        });
    };
    if check_only || out.json {
        return out.value(&view, || describe_available(&view));
    }
    if !view.install.can_install {
        println!("{}", describe_available(&view));
        return Ok(());
    }

    println!(
        "installing Agonso {} (now {})",
        latest.version, view.current_version
    );
    let mut view: UpdateView = client.post("/v1/update/install", &json!({})).await?;
    loop {
        match &view.state {
            UpdateState::Downloading { received, total } => {
                let percent = total
                    .filter(|t| *t > 0)
                    .map(|t| format!("{:>3}%", received * 100 / t))
                    .unwrap_or_else(|| format!("{} KB", received / 1024));
                print!("\r  downloading {percent}");
                let _ = std::io::stdout().flush();
            }
            UpdateState::Installing => {
                print!("\r  installing…        ");
                let _ = std::io::stdout().flush();
            }
            UpdateState::Installed { version } => {
                println!("\r✓ installed Agonso {version}            ");
                if view.running_sessions > 0 {
                    println!(
                        "  the daemon restarts once the {} running session(s) end (or now: agonso update --restart --force)",
                        view.running_sessions
                    );
                } else {
                    println!("  the daemon restarts into the new version now");
                }
                return Ok(());
            }
            UpdateState::Failed { error } => {
                println!();
                bail!("update failed: {error}");
            }
            _ => {}
        }
        tokio::time::sleep(Duration::from_millis(400)).await;
        view = match client.get("/v1/update").await {
            Ok(view) => view,
            // The daemon may already be restarting into the new version.
            Err(_) => {
                println!(
                    "\r✓ installed Agonso {}; the daemon is restarting",
                    latest.version
                );
                return Ok(());
            }
        };
    }
}

/// An update that is installed on disk but not running yet, if any.
fn describe_installed(view: &UpdateView) -> Option<String> {
    let UpdateState::Installed { version } = &view.state else {
        return None;
    };
    let mut text = format!(
        "Agonso {version} is installed; this Mac still runs {}",
        view.current_version
    );
    match view.running_sessions {
        0 => text.push_str("\nit starts in a moment (or now: agonso update --restart)"),
        n => text.push_str(&format!(
            "\nit starts once the {n} running agent session(s) end (or now, stopping them: agonso update --restart --force)"
        )),
    }
    Some(text)
}

fn describe_available(view: &UpdateView) -> String {
    let Some(latest) = &view.latest else {
        return String::new();
    };
    let mut text = format!(
        "Agonso {} is available (you have {})",
        latest.version, view.current_version
    );
    if !latest.notes.trim().is_empty() {
        text.push_str("\n\n");
        text.push_str(latest.notes.trim());
        text.push('\n');
    }
    match (&view.install.reason, view.install.can_install) {
        (_, true) => text.push_str("\ninstall it with: agonso update"),
        (Some(reason), false) => text.push_str(&format!("\n{reason}\n{}", view.download_page)),
        (None, false) => text.push_str(&format!("\ndownload: {}", view.download_page)),
    }
    text
}

#[cfg(test)]
mod tests {
    use agonso_core::control::types::{InstallView, ReleaseInfo};

    use super::*;

    fn view(state: UpdateState, running_sessions: usize) -> UpdateView {
        UpdateView {
            current_version: "0.6.1".into(),
            channel: "stable".into(),
            enabled: true,
            auto_update: true,
            feed_url: "https://updates.example.com/stable.json".into(),
            download_page: "https://example.com/download".into(),
            install: InstallView {
                kind: "app".into(),
                path: None,
                can_install: true,
                reason: None,
            },
            state,
            // The daemon keeps reporting the installed release here.
            latest: Some(ReleaseInfo {
                version: "0.6.2".into(),
                released_at: 0,
                notes: String::new(),
                notes_url: None,
            }),
            last_checked: None,
            restart_pending: true,
            running_sessions,
        }
    }

    #[test]
    fn installed_update_is_not_offered_again() {
        let installed = UpdateState::Installed {
            version: "0.6.2".into(),
        };
        let text = describe_installed(&view(installed.clone(), 1)).unwrap();
        assert!(text.starts_with("Agonso 0.6.2 is installed; this Mac still runs 0.6.1"));
        assert!(text.contains("1 running agent session(s)"));
        assert!(text.contains("--restart --force"));
        let text = describe_installed(&view(installed, 0)).unwrap();
        assert!(text.contains("agonso update --restart)"));
        assert!(describe_installed(&view(UpdateState::Available, 0)).is_none());
    }
}
