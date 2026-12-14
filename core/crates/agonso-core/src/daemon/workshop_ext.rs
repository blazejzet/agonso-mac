//! Workshop history, restore, agent-instruction linking and the external
//! git repository.

use std::{path::PathBuf, sync::Arc, time::Duration};

use anyhow::{Result, anyhow, ensure};
use tracing::{info, warn};

use super::Daemon;
use crate::{
    control::types::{ConfigPatch, WorkshopGitRequest, WorkshopLinkRequest, WorkshopLinkResult},
    util::now_secs,
    workshop::{
        HistoryEntry,
        git::{self, GitState},
        link,
    },
};

impl Daemon {
    pub fn workshop_history(&self, path: &str) -> Result<Vec<HistoryEntry>> {
        self.workshop.history(path)
    }

    pub fn workshop_restore(&self, path: &str, id: &str) -> Result<()> {
        self.workshop.restore(path, id)
    }

    /// Add the workshop block to agents' instruction files.
    pub fn workshop_link(&self, request: WorkshopLinkRequest) -> Result<WorkshopLinkResult> {
        let dir = self.workshop.dir().display().to_string();
        let mut targets = Vec::new();
        if let Some(project) = request.project_dir.as_deref().filter(|p| !p.is_empty()) {
            let project = expand_home(project)?;
            ensure!(project.is_dir(), "{} is not a directory", project.display());
            targets.extend(link::project_instruction_files(&project));
        }
        if request.global {
            targets.extend(link::global_instruction_files());
        }
        ensure!(!targets.is_empty(), "choose a project directory or global");
        let mut files = Vec::new();
        for file in targets {
            if link::upsert_block(&file, &dir)? {
                files.push(file.display().to_string());
            }
        }
        Ok(WorkshopLinkResult {
            files,
            mcp_hint: "claude mcp add --scope user agonso -- agonso mcp".into(),
        })
    }
}

impl Daemon {
    pub(super) async fn workshop_git_loop(self: Arc<Self>) {
        loop {
            self.workshop_git_round().await;
            let secs = self.config().workshop_git_secs.max(30);
            tokio::time::sleep(Duration::from_secs(secs)).await;
        }
    }

    /// Commit, merge and push the workshop when a repository is connected.
    async fn workshop_git_round(&self) {
        let _guard = self.workshop_git_lock.lock().await;
        let config = self.config();
        let remote = config
            .workshop_git_remote
            .clone()
            .map(|r| r.trim().to_string())
            .filter(|r| !r.is_empty());
        let Some(remote) = remote.filter(|_| config.workshop_enabled) else {
            *self.workshop_git.lock().unwrap() = None;
            return;
        };
        let branch = config.workshop_git_branch.clone();
        let dir = self.workshop.dir().to_path_buf();
        let machine = config.machine_name.clone();
        let (r, b) = (remote.clone(), branch.clone());
        // Look at the files first: one written a moment ago may be a secret.
        if let Err(err) = self.workshop.scan() {
            tracing::warn!("workshop scan before the git round: {err:#}");
        }
        let withheld: Vec<String> = self
            .workshop
            .blocked()
            .into_iter()
            .map(|b| b.path)
            .collect();
        let result =
            tokio::task::spawn_blocking(move || git::sync(&dir, &r, &b, &machine, &withheld))
                .await
                .map_err(|err| anyhow!("git round panicked: {err}"))
                .and_then(|r| r);
        let mut slot = self.workshop_git.lock().unwrap();
        let previous = slot
            .take()
            .filter(|s| s.remote == remote && s.branch == branch);
        let mut state = previous.clone().unwrap_or(GitState {
            remote,
            branch,
            ..Default::default()
        });
        match result {
            Ok(commit) => {
                if previous.as_ref().and_then(|p| p.commit.as_deref()) != Some(commit.as_str())
                    && !commit.is_empty()
                {
                    info!("workshop: in sync with {} at {commit}", state.remote);
                }
                state.synced_at = Some(now_secs());
                state.commit = Some(commit).filter(|c| !c.is_empty());
                state.error = None;
            }
            Err(err) => {
                let message = format!("{err:#}");
                if state.error.as_deref() != Some(message.as_str()) {
                    warn!("workshop: git {}: {message}", state.remote);
                }
                state.error = Some(message);
            }
        }
        *slot = Some(state);
    }

    /// `POST /v1/workshop/git`: connect or disconnect a repository; a
    /// connected one is synced right away.
    pub async fn workshop_git_set(&self, request: WorkshopGitRequest) -> Result<()> {
        let remote = request
            .remote
            .map(|r| r.trim().to_string())
            .filter(|r| !r.is_empty());
        if let Some(remote) = &remote {
            git::validate_remote(remote)?;
        }
        let mut other = serde_json::Map::new();
        other.insert("workshop_git_remote".into(), serde_json::json!(remote));
        if let Some(branch) = request
            .branch
            .map(|b| b.trim().to_string())
            .filter(|b| !b.is_empty())
        {
            git::validate_branch(&branch)?;
            other.insert("workshop_git_branch".into(), serde_json::json!(branch));
        }
        self.patch_config(ConfigPatch {
            other: Some(other),
            ..Default::default()
        })?;
        self.workshop_git_round().await;
        Ok(())
    }
}

fn expand_home(path: &str) -> Result<PathBuf> {
    if let Some(rest) = path.strip_prefix("~/") {
        let home = std::env::var_os("HOME").ok_or_else(|| anyhow!("HOME is not set"))?;
        return Ok(PathBuf::from(home).join(rest));
    }
    Ok(PathBuf::from(path))
}
