//! Credentials for sandboxed agent sessions (see [`crate::credentials`]):
//! names and scopes in the configuration, values in the Keychain.

use std::collections::BTreeMap;

use anyhow::{Context, Result, ensure};
use tracing::info;

use super::Daemon;
use crate::{
    control::types::{ConfigPatch, CredentialView, CredentialsView, SetCredentialRequest},
    credentials,
};

impl Daemon {
    pub async fn credentials_view(&self) -> CredentialsView {
        let configured = self.config().container_credentials;
        let credentials = tokio::task::spawn_blocking(move || {
            configured
                .into_iter()
                .map(|(name, agents)| CredentialView {
                    stored: credentials::load(&name).is_some(),
                    name,
                    agents,
                })
                .collect()
        })
        .await
        .unwrap_or_default();
        CredentialsView {
            keychain_service: credentials::KEYCHAIN_SERVICE.into(),
            credentials,
        }
    }

    pub async fn set_credential(&self, request: SetCredentialRequest) -> Result<CredentialsView> {
        let name = request.name.trim().to_string();
        credentials::validate_name(&name)?;
        let value = request.value.trim().to_string();
        ensure!(!value.is_empty(), "the value of {name} is empty");
        let agents = request
            .agents
            .unwrap_or_else(|| credentials::default_agents(&name));
        let stored_name = name.clone();
        tokio::task::spawn_blocking(move || credentials::store(&stored_name, &value))
            .await
            .context("Keychain")??;
        let mut configured = self.config().container_credentials;
        configured.insert(name.clone(), agents);
        self.save_credentials(configured)?;
        info!("stored credential {name} for sandboxed agent sessions");
        Ok(self.credentials_view().await)
    }

    pub async fn remove_credential(&self, name: &str) -> Result<CredentialsView> {
        let name = name.trim().to_string();
        credentials::validate_name(&name)?;
        let mut configured = self.config().container_credentials;
        let known = configured.remove(&name).is_some();
        let removed_name = name.clone();
        let deleted = tokio::task::spawn_blocking(move || credentials::delete(&removed_name))
            .await
            .context("Keychain")??;
        ensure!(known || deleted, "no credential {name}");
        self.save_credentials(configured)?;
        Ok(self.credentials_view().await)
    }

    fn save_credentials(&self, configured: BTreeMap<String, Vec<String>>) -> Result<()> {
        let mut other = serde_json::Map::new();
        other.insert(
            "container_credentials".into(),
            serde_json::to_value(&configured)?,
        );
        self.patch_config(ConfigPatch {
            other: Some(other),
            ..Default::default()
        })?;
        self.sessions.set_credentials(configured);
        Ok(())
    }
}
