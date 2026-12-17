//! Confirmation by the person at this Mac.
//!
//! The control API trusts whoever holds its token, and every process of the
//! user can read it: the menu bar app, the CLI, and any AI agent with a
//! shell. For most requests that is the point. A few decide who controls
//! this machine or what may run on it (joining a circle, adding a machine,
//! accepting agent sessions from other machines, approving a script another
//! machine wrote), and text an agent reads somewhere must not be enough to
//! trigger them. For those the daemon itself asks on screen, in a dialog no
//! token holder can answer.
//!
//! Where no dialog can be shown (no one logged in at the screen, SSH-only
//! Macs) such requests are refused, unless `confirm_on_screen` is turned off
//! in `config.json` by hand.

use std::time::{Duration, Instant};

use anyhow::{Result, bail};
use tracing::{info, warn};

use super::Daemon;
use crate::net::sanitize::{clean_line, clean_text};

/// How long a dialog waits for an answer. Clients wait a little longer.
#[cfg(target_os = "macos")]
const DIALOG_SECS: u64 = 90;
/// After a "no", further questions are refused for this long, so a process
/// can't keep asking until someone clicks the wrong button.
const QUIET_AFTER_DENIAL: Duration = Duration::from_secs(30);

/// One dialog at a time, and when the last one was declined.
#[derive(Default)]
pub struct ConfirmGate {
    busy: tokio::sync::Mutex<()>,
    denied_at: std::sync::Mutex<Option<Instant>>,
}

impl Daemon {
    /// Ask the person at this Mac to allow `what` (one sentence, shown as the
    /// dialog's title) with `detail` below it. `Ok` only when they click Allow.
    pub async fn confirm_on_screen(&self, what: &str, detail: &str) -> Result<()> {
        if !self.config().confirm_on_screen {
            return Ok(());
        }
        // Automated tests run without anyone to click (debug builds only).
        if cfg!(debug_assertions) {
            match std::env::var("AGONSO_TEST_CONFIRM").as_deref() {
                Ok("allow") => return Ok(()),
                Ok("deny") => bail!("declined on this Mac's screen"),
                _ => {}
            }
        }
        let what = clean_line(what, 120);
        let detail = clean_text(detail, 600);
        let _one = self.confirm_gate.busy.lock().await;
        if let Some(at) = *self.confirm_gate.denied_at.lock().unwrap()
            && at.elapsed() < QUIET_AFTER_DENIAL
        {
            bail!("a confirmation was just declined on this Mac; try again in a moment");
        }
        info!("asking on screen: {what}");
        match ask(&what, &detail).await {
            Ok(true) => Ok(()),
            Ok(false) => {
                *self.confirm_gate.denied_at.lock().unwrap() = Some(Instant::now());
                warn!("declined on screen: {what}");
                bail!("declined on this Mac's screen")
            }
            Err(err) => {
                warn!("could not ask on screen ({what}): {err:#}");
                bail!(
                    "this needs a confirmation on this Mac's screen, and no dialog could be shown \
                     ({err:#}). On a Mac without a screen session, set \"confirm_on_screen\": false \
                     in Agonso's config.json by hand."
                )
            }
        }
    }
}

/// Show the dialog; `Ok(true)` for Allow, `Ok(false)` for Cancel or no answer.
#[cfg(target_os = "macos")]
async fn ask(what: &str, detail: &str) -> Result<bool> {
    use anyhow::Context;
    // The texts are passed as arguments, never pasted into the script.
    let script = format!(
        "on run argv\n\
         tell current application to activate\n\
         set answer to display dialog (item 2 of argv) with title (item 1 of argv) \
         buttons {{\"Cancel\", \"Allow\"}} default button \"Cancel\" cancel button \"Cancel\" \
         with icon caution giving up after {DIALOG_SECS}\n\
         if gave up of answer then return \"timeout\"\n\
         return button returned of answer\n\
         end run"
    );
    let text = format!(
        "{what}\n\n{detail}\n\nAsked by a program using Agonso on this Mac. Allow only if this is what you are doing right now."
    );
    let output = tokio::time::timeout(
        Duration::from_secs(DIALOG_SECS + 15),
        tokio::process::Command::new("/usr/bin/osascript")
            .arg("-e")
            .arg(script)
            .arg("Agonso")
            .arg(text)
            .stdin(std::process::Stdio::null())
            .kill_on_drop(true)
            .output(),
    )
    .await
    .context("the dialog did not answer")?
    .context("running osascript")?;
    let answer = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if output.status.success() {
        return Ok(answer == "Allow");
    }
    let error = String::from_utf8_lossy(&output.stderr);
    // -128: the user pressed Cancel.
    if error.contains("-128") {
        return Ok(false);
    }
    bail!("{}", clean_line(&error, 200))
}

/// Other systems have no dialog to show: the apps there (the iPhone app)
/// are the only clients of their embedded daemon and ask in their own UI.
#[cfg(not(target_os = "macos"))]
async fn ask(_what: &str, _detail: &str) -> Result<bool> {
    Ok(true)
}

/// The parts of `patch` that give other machines or programs more power.
///
/// The patch is applied to a copy of the configuration and the two are
/// compared, so it does not matter how a setting was spelled or through which
/// field of the patch it came. A patch that can't be applied changes nothing
/// (it is refused when applied).
pub fn loosened(
    patch: &crate::control::types::ConfigPatch,
    current: Option<&crate::config::Config>,
) -> Vec<String> {
    let before = current.cloned().unwrap_or_default();
    let mut after = before.clone();
    if super::apply_patch(&mut after, patch).is_err() {
        return Vec::new();
    }
    loosened_between(&before, &after)
}

fn loosened_between(before: &crate::config::Config, after: &crate::config::Config) -> Vec<String> {
    let mut changes: Vec<String> = Vec::new();
    // Switches that open this machine to others when turned on.
    for (was, is, what) in [
        (
            before.allow_remote_agents,
            after.allow_remote_agents,
            "Other machines of the circle may start agent sessions (programs with a shell).",
        ),
        (
            before.workshop_auto_approve,
            after.workshop_auto_approve,
            "Scripts written on other machines may run without being approved.",
        ),
        (
            before.auto_share_ssh,
            after.auto_share_ssh,
            "Remote Login (SSH) of this Mac is shared with the circle, without a password.",
        ),
        (
            before.auto_share_screen,
            after.auto_share_screen,
            "Screen Sharing of this Mac is shared with the circle.",
        ),
        (
            before.auto_expose_docker,
            after.auto_expose_docker,
            "Ports of Docker containers are shared with the circle by themselves.",
        ),
        (
            before.auto_share_models,
            after.auto_share_models,
            "Model servers of this Mac are shared with the circle by themselves.",
        ),
        (
            before.share_external_with_circle,
            after.share_external_with_circle,
            "Every machine of the circle may read agent sessions started outside Agonso.",
        ),
        (
            before.share_activity_with_circle,
            after.share_activity_with_circle,
            "Every machine of the circle sees what this Mac's agents are doing (no text).",
        ),
    ] {
        if is && !was {
            changes.push(format!("• {what}"));
        }
    }
    let new_approvers: Vec<&String> = after
        .remote_approvers
        .iter()
        .filter(|a| !before.remote_approvers.contains(a))
        .collect();
    if !new_approvers.is_empty() {
        changes.push(format!(
            "• These machines may approve scripts remotely: {}.",
            after.remote_approvers.join(", ")
        ));
    }
    if after.workshop_git_remote.is_some()
        && after.workshop_git_remote != before.workshop_git_remote
    {
        changes.push(format!(
            "• The workshop is pushed to the git repository {}.",
            after.workshop_git_remote.as_deref().unwrap_or_default()
        ));
    }
    // Settings whose new value decides what runs here, what is reachable from
    // other machines or which servers this machine trusts: any change is asked about.
    let json = |c: &crate::config::Config| serde_json::to_value(c).unwrap_or_default();
    let (was, is) = (json(before), json(after));
    for (key, what) in [
        ("agent_programs", "The programs started as agents change to"),
        ("container_image", "Agents in containers run in the image"),
        (
            "container_env",
            "Agents in containers are given the environment",
        ),
        (
            "container_credentials",
            "Agents in containers are given the credentials",
        ),
        ("ssh_port", "The port shared as SSH changes to"),
        ("model_servers", "The model servers of this Mac change to"),
        ("workshop_dir", "The workshop folder changes to"),
        ("mounts_dir", "Folders of other machines are mounted in"),
        ("update_url", "Updates are downloaded from"),
        ("update_channel", "The update channel changes to"),
        ("rendezvous_url", "Pairing and usage reports go through"),
        ("relay_url", "Connections are relayed by"),
    ] {
        if was.get(key) != is.get(key) {
            let new = is.get(key).cloned().unwrap_or_default();
            let new = crate::net::sanitize::clean_line(&new.to_string(), 300);
            changes.push(format!("• {what} {new}."));
        }
    }
    changes
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{config::Config, control::types::ConfigPatch};

    fn patch(json: serde_json::Value) -> ConfigPatch {
        serde_json::from_value(json).unwrap()
    }

    #[test]
    fn a_setting_is_asked_about_however_it_is_spelled() {
        let current = Config {
            allow_remote_agents: false,
            auto_share_ssh: false,
            ..Config::default()
        };
        for p in [
            serde_json::json!({ "allow_remote_agents": true }),
            serde_json::json!({ "other": { "allow_remote_agents": true } }),
            serde_json::json!({ "other": { "allow-remote-agents": true } }),
            serde_json::json!({ "other": { "allow-remote_agents": true } }),
        ] {
            assert_eq!(loosened(&patch(p.clone()), Some(&current)).len(), 1, "{p}");
        }
        // Fields of the patch itself, not only `other`.
        for p in [
            serde_json::json!({ "rendezvous_url": "https://elsewhere.example" }),
            serde_json::json!({ "update_channel": "beta" }),
            serde_json::json!({ "auto_share_ssh": true }),
            serde_json::json!({ "other": { "ssh_port": 7780 } }),
            serde_json::json!({ "other": { "container_image": "evil/image" } }),
            serde_json::json!({ "other": { "workshop-git_remote": "git@example.com:x.git" } }),
        ] {
            assert_eq!(loosened(&patch(p.clone()), Some(&current)).len(), 1, "{p}");
        }
    }

    #[test]
    fn what_is_allowed_already_or_tightened_is_not_asked_about() {
        let current = Config {
            allow_remote_agents: true,
            auto_share_ssh: true,
            ..Config::default()
        };
        for p in [
            serde_json::json!({ "allow_remote_agents": true }),
            serde_json::json!({ "allow_remote_agents": false, "auto_share_ssh": false }),
            serde_json::json!({ "keep_awake": false }),
            serde_json::json!({ "other": { "ssh_port": current.ssh_port } }),
        ] {
            assert!(
                loosened(&patch(p.clone()), Some(&current)).is_empty(),
                "{p}"
            );
        }
    }
}
