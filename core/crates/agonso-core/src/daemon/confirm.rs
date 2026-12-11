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
pub fn loosened(
    patch: &crate::control::types::ConfigPatch,
    current: Option<&crate::config::Config>,
) -> Vec<String> {
    let other = patch.other.as_ref();
    let flag = |named: Option<bool>, key: &str| {
        named.or_else(|| {
            other?
                .get(key)
                .or_else(|| other?.get(&key.replace('_', "-")))?
                .as_bool()
        })
    };
    let value =
        |key: &str| other.and_then(|o| o.get(key).or_else(|| o.get(&key.replace('_', "-"))));
    let mut changes = Vec::new();
    if flag(patch.allow_remote_agents, "allow_remote_agents") == Some(true)
        && !current.is_some_and(|c| c.allow_remote_agents)
    {
        changes.push(
            "• Other machines of the circle may start agent sessions (programs with a shell)."
                .into(),
        );
    }
    if flag(patch.workshop_auto_approve, "workshop_auto_approve") == Some(true)
        && !current.is_some_and(|c| c.workshop_auto_approve)
    {
        changes.push("• Scripts written on other machines may run without being approved.".into());
    }
    let approvers = patch
        .remote_approvers
        .clone()
        .or_else(|| serde_json::from_value::<Vec<String>>(value("remote_approvers")?.clone()).ok());
    if let Some(approvers) = approvers
        && approvers
            .iter()
            .any(|a| !current.is_some_and(|c| c.remote_approvers.contains(a)))
    {
        changes.push(format!(
            "• These machines may approve scripts remotely: {}.",
            approvers.join(", ")
        ));
    }
    if let Some(programs) = value("agent_programs")
        && current
            .is_none_or(|c| serde_json::to_value(&c.agent_programs).ok().as_ref() != Some(programs))
    {
        changes.push(format!(
            "• The programs started as agents change to: {programs}."
        ));
    }
    if let Some(remote) = value("workshop_git_remote")
        && !remote.is_null()
        && current.is_none_or(|c| {
            serde_json::to_value(&c.workshop_git_remote).ok().as_ref() != Some(remote)
        })
    {
        changes.push(format!(
            "• The workshop is pushed to the git repository {remote}."
        ));
    }
    // Where this machine gets its updates and which servers it talks to.
    for (key, what) in [
        ("update_url", "Updates are downloaded from"),
        ("update_channel", "The update channel changes to"),
        ("rendezvous_url", "Pairing and usage reports go through"),
        ("relay_url", "Connections are relayed by"),
    ] {
        if let Some(new) = value(key)
            && current.is_none_or(|c| {
                serde_json::to_value(c)
                    .ok()
                    .and_then(|c| c.get(key).cloned())
                    .as_ref()
                    != Some(new)
            })
        {
            changes.push(format!("• {what} {new}."));
        }
    }
    changes
}
