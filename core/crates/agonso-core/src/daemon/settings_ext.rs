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
        if let Some(patch) = &patch {
            let changes = super::loosened(patch, Some(&self.config()));
            if !changes.is_empty()
                && let Err(err) = self
                    .confirm_on_screen(
                        &format!(
                            "{} (the circle's controller) wants to change what is allowed on this Mac",
                            self.machine_name(&peer)
                        ),
                        &changes.join("\n"),
                    )
                    .await
            {
                return Response::error(format!("{err:#}"));
            }
        }
        let result = match patch {
            Some(patch) => {
                info!("settings changed by the circle's controller");
                self.patch_config(patch)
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

    /// `PATCH /v1/machines/{machine}/config`.
    pub async fn patch_machine_config(&self, machine: &str, patch: ConfigPatch) -> Result<Config> {
        let id = self.resolve_machine(machine)?;
        if id == self.id() {
            return self.patch_config(patch);
        }
        self.ensure_controller()?;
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
        let mut results = Vec::new();
        let mut ids = self.member_ids();
        ids.sort_by_key(|id| (*id != self.id(), self.machine_name(id)));
        for id in ids {
            let outcome = if id == self.id() {
                self.patch_config(patch.clone())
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
        Ok(results)
    }
}
