//! The circle's controller sees and changes every member's settings,
//! without the member having to confirm (members accept it only from the
//! controller recorded in the circle log).

use anyhow::{Result, bail, ensure};
use tracing::info;

use super::Daemon;
use crate::{
    MachineId,
    config::Config,
    control::types::{ConfigPatch, MachineConfigResult},
    net::{Request, Response},
};

/// The question about this machine's own settings.
pub const THIS_MAC: &str = "Change what is allowed on this Mac?";

impl Daemon {
    /// Peer side: answer a settings request if `peer` is the controller.
    ///
    /// The controller manages the circle, but it is another computer: a change
    /// that lets machines or programs do more here (run agents, approve
    /// scripts, other agent programs, other servers) is asked about on this
    /// Mac's screen first, as it would be if a program here had asked.
    pub(super) async fn settings_for_controller(
        &self,
        peer: MachineId,
        patch: Option<ConfigPatch>,
    ) -> Response {
        let from_controller = self
            .circle_state()
            .is_some_and(|s| s.controller == peer && s.controller != self.id());
        if !from_controller {
            return Response::error(
                "only the circle's controller can see or change this machine's settings",
            );
        }
        let result = match patch {
            Some(patch) => {
                let what = format!(
                    "{} (the circle's controller) wants to change what is allowed on this Mac",
                    self.machine_name(&peer)
                );
                let result = self.patch_config_asking(patch, &what).await;
                if result.is_ok() {
                    info!("settings changed by the circle's controller");
                }
                result
            }
            None => Ok(self.config()),
        };
        match result {
            Ok(config) => Response::Config(Box::new(config)),
            Err(err) => Response::error(format!("{err:#}")),
        }
    }

    fn ensure_controller(&self) -> Result<()> {
        ensure!(
            self.circle_state()
                .is_some_and(|s| s.controller == self.id()),
            "only the circle's controller can change other machines' settings"
        );
        Ok(())
    }

    async fn remote_settings(&self, id: MachineId, request: Request) -> Result<Config> {
        match self.node.request(id, &request).await?.into_result()? {
            Response::Config(config) => Ok(*config),
            other => bail!("unexpected response {other:?}"),
        }
    }

    /// `GET /v1/machines/{machine}/config`.
    pub async fn machine_config(&self, machine: &str) -> Result<Config> {
        let id = self.resolve_machine(machine)?;
        if id == self.id() {
            return Ok(self.config());
        }
        self.ensure_controller()?;
        self.remote_settings(id, Request::GetConfig).await
    }

    /// `PATCH /v1/machines/{machine}/config`. What the patch loosens is asked
    /// about here first (and again on that machine's own screen).
    pub async fn patch_machine_config(&self, machine: &str, patch: ConfigPatch) -> Result<Config> {
        let id = self.resolve_machine(machine)?;
        if id == self.id() {
            return self.patch_config_asking(patch, THIS_MAC).await;
        }
        self.ensure_controller()?;
        let changes = super::loosened(&patch, None)?;
        if !changes.is_empty() {
            self.confirm_on_screen(
                &format!("Change what is allowed on \"{machine}\"?"),
                &changes.join("\n"),
            )
            .await?;
        }
        self.remote_settings(id, Request::PatchConfig(Box::new(patch)))
            .await
    }

    /// `PATCH /v1/circle/config`: the same change on every machine of the
    /// circle, this one included (a name change is refused: names differ).
    pub async fn patch_circle_config(
        &self,
        patch: ConfigPatch,
    ) -> Result<Vec<MachineConfigResult>> {
        self.ensure_controller()?;
        ensure!(
            patch.machine_name.is_none(),
            "machines can't all get the same name"
        );
        // Against the defaults (the other machines' settings are not known
        // here; they ask for themselves) and against this machine's own.
        let mut asked = super::loosened(&patch, None)?;
        let own = self.with_approver_ids(patch.clone());
        let own_changes = match &own {
            Ok(own) => super::loosened(own, Some(&self.config()))?,
            Err(_) => Vec::new(), // reported as this machine's result below
        };
        for change in own_changes.iter().map(|c| self.with_names(c)) {
            if !asked.contains(&change) {
                asked.push(change);
            }
        }
        if !asked.is_empty() {
            self.confirm_on_screen(
                "Change what is allowed on every machine of the circle?",
                &asked.join("\n"),
            )
            .await?;
        }
        // This machine last: a new relay restarts it, which must not cut off
        // the changes still on their way to the others. Results stay in the
        // usual order (this machine first).
        let mut ids = self.member_ids();
        ids.sort_by_key(|id| (*id == self.id(), self.machine_name(id)));
        let mut results = Vec::new();
        for id in ids {
            let outcome = if id == self.id() {
                match &own {
                    Ok(own) => match self.check_relay_patch(own).await {
                        Ok(()) => self.patch_config_confirmed(own.clone(), Some(&own_changes)),
                        Err(err) => Err(err),
                    },
                    Err(err) => Err(anyhow::anyhow!("{err:#}")),
                }
            } else {
                self.remote_settings(id, Request::PatchConfig(Box::new(patch.clone())))
                    .await
            };
            let (config, error) = match outcome {
                Ok(config) => (Some(config), None),
                Err(err) => (None, Some(format!("{err:#}"))),
            };
            results.push(MachineConfigResult {
                machine: self.machine_view(&id).await,
                config,
                error,
            });
        }
        results.sort_by_key(|r| !r.machine.is_self);
        Ok(results)
    }
}
