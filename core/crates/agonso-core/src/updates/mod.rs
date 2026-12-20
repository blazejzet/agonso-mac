//! Automatic updates.
//!
//! The daemon (not the app) owns updating, so the menu bar app, a standalone
//! CLI on a headless Mac and the rest of the circle all update the same way:
//!
//! 1. **check** — fetch the channel's signed feed
//!    (`<feed base>/<channel>.json`, see [`manifest`]) and
//!    compare its version with [`crate::VERSION`];
//! 2. **download** — the artifact for this kind of install, verified by size
//!    and SHA-256 from the signed manifest;
//! 3. **install** — swap the app bundle or binary ([`install`]), after checking
//!    the new code's signature and team;
//! 4. **restart** — the daemon restarts into the new version once no agent
//!    session is running on this Mac ([`restart`]); the app relaunches itself
//!    when it sees a newer bundle on disk.
//!
//! [`Updater`] holds the state and does steps 1–3; the daemon schedules them
//! and decides when to restart.

pub mod app_watchdog;
pub mod install;
pub mod manifest;
pub mod restart;
pub mod version;

use std::{
    path::{Path, PathBuf},
    sync::Mutex,
    time::{Duration, SystemTime},
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use tracing::{info, warn};

pub use install::InstallTarget;
pub use manifest::{Artifact, ReleaseManifest, SignedManifest};
pub use version::{Version, is_newer};

use crate::{VERSION, config::Config, util::now_secs};

/// The human download page.
pub const DOWNLOAD_PAGE: &str = crate::edition::DOWNLOAD_PAGE;
/// How often the daemon checks for updates (wall-clock time, so a Mac that
/// sleeps a lot still checks after waking).
pub const CHECK_INTERVAL: Duration = Duration::from_secs(3600);
/// Largest artifact we are willing to download.
const MAX_DOWNLOAD: u64 = 512 * 1024 * 1024;

/// Where an update stands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum UpdateState {
    Idle,
    Checking,
    UpToDate,
    Available,
    Downloading {
        received: u64,
        total: Option<u64>,
    },
    Installing,
    /// Installed on disk; running code switches over on restart.
    Installed {
        version: String,
    },
    Failed {
        error: String,
    },
}

/// The release on offer, as shown to the user.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseInfo {
    pub version: String,
    pub released_at: u64,
    pub notes: String,
    pub notes_url: Option<String>,
}

/// How this copy is installed and whether it can update itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallView {
    /// `app`, `binary`, `homebrew` or `unsupported`.
    pub kind: String,
    pub path: Option<String>,
    pub can_install: bool,
    /// Why not, when `can_install` is false.
    pub reason: Option<String>,
}

/// `GET /v1/update`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateView {
    pub current_version: String,
    pub channel: String,
    /// Updates are checked at all (off on phones, which update via the App Store).
    pub enabled: bool,
    /// Install new versions without asking.
    pub auto_update: bool,
    pub feed_url: String,
    pub download_page: String,
    pub install: InstallView,
    pub state: UpdateState,
    /// The newest release on the channel, when newer than this one.
    pub latest: Option<ReleaseInfo>,
    pub last_checked: Option<u64>,
    /// A new version is on disk but this daemon still runs the old one.
    pub restart_pending: bool,
    /// Agent sessions on this Mac a restart would stop (it waits for them).
    pub running_sessions: usize,
}

struct Inner {
    state: UpdateState,
    latest: Option<ReleaseManifest>,
    last_checked: Option<u64>,
    installed: Option<String>,
}

/// Checks, downloads and installs updates for this installation.
pub struct Updater {
    exe: PathBuf,
    exe_fingerprint: Option<(u64, SystemTime)>,
    target: InstallTarget,
    downloads: PathBuf,
    enabled: bool,
    inner: Mutex<Inner>,
    /// One check or install at a time.
    busy: tokio::sync::Mutex<()>,
}

impl Updater {
    /// `exe` is the daemon's executable; `home` the Agonso home directory.
    pub fn new(home: &Path, exe: PathBuf, enabled: bool) -> Self {
        let target = if enabled {
            InstallTarget::detect(&exe)
        } else {
            InstallTarget::Unsupported {
                reason: "updates for this device come from the App Store".into(),
            }
        };
        if enabled {
            target.clean_leftovers();
        }
        let downloads = home.join("updates");
        let _ = std::fs::remove_dir_all(&downloads);
        Self {
            exe_fingerprint: fingerprint(&exe),
            exe,
            target,
            downloads,
            enabled,
            inner: Mutex::new(Inner {
                state: UpdateState::Idle,
                latest: None,
                last_checked: None,
                installed: None,
            }),
            busy: tokio::sync::Mutex::new(()),
        }
    }

    pub fn enabled(&self) -> bool {
        self.enabled
    }

    pub fn target(&self) -> &InstallTarget {
        &self.target
    }

    /// The executable this daemon was started from.
    pub fn executable(&self) -> &Path {
        &self.exe
    }

    /// The feed URL for the configured channel (empty: this edition has no
    /// default feed and `update_url` is not set).
    pub fn feed_url(config: &Config) -> String {
        config
            .update_url
            .clone()
            .or_else(|| {
                crate::edition::DEFAULT_FEED_BASE
                    .map(|base| format!("{base}/{}.json", config.update_channel))
            })
            .unwrap_or_default()
    }

    /// The running code is older than what's installed on disk: either we
    /// installed an update, or someone replaced the app/binary (drag and drop,
    /// `brew upgrade`).
    pub fn restart_pending(&self) -> bool {
        if self.inner.lock().unwrap().installed.is_some() {
            return true;
        }
        self.enabled
            && self.exe_fingerprint.is_some()
            && fingerprint(&self.exe) != self.exe_fingerprint
    }

    /// The release on offer, if newer than the running version.
    pub fn available(&self) -> Option<ReleaseManifest> {
        let inner = self.inner.lock().unwrap();
        match &inner.installed {
            Some(v) if inner.latest.as_ref().is_some_and(|m| &m.version == v) => None,
            _ => inner.latest.clone(),
        }
    }

    pub fn view(&self, config: &Config, running_sessions: usize) -> UpdateView {
        let blocker = self.target.blocker();
        let restart_pending = self.restart_pending();
        let inner = self.inner.lock().unwrap();
        UpdateView {
            current_version: VERSION.into(),
            channel: config.update_channel.clone(),
            enabled: self.enabled,
            auto_update: config.auto_update,
            feed_url: Self::feed_url(config),
            download_page: DOWNLOAD_PAGE.into(),
            install: InstallView {
                kind: self.target.kind().into(),
                path: self.target.path().map(|p| p.display().to_string()),
                can_install: blocker.is_none(),
                reason: blocker,
            },
            state: inner.state.clone(),
            latest: inner.latest.as_ref().map(|m| ReleaseInfo {
                version: m.version.clone(),
                released_at: m.released_at,
                notes: m.notes.clone(),
                notes_url: m.notes_url.clone(),
            }),
            last_checked: inner.last_checked,
            restart_pending,
            running_sessions,
        }
    }

    fn set_state(&self, state: UpdateState) {
        self.inner.lock().unwrap().state = state;
    }

    /// Fetch the feed. Returns the release if it is newer than this version.
    pub async fn check(&self, config: &Config) -> Result<Option<ReleaseManifest>> {
        ensure!(self.enabled, "updates are disabled on this device");
        let _busy = self.busy.lock().await;
        if matches!(
            self.inner.lock().unwrap().state,
            UpdateState::Installed { .. }
        ) {
            return Ok(None);
        }
        self.set_state(UpdateState::Checking);
        match fetch_manifest(config).await {
            Ok(manifest) => {
                let newer = is_newer(&manifest.version, VERSION)?;
                let mut inner = self.inner.lock().unwrap();
                inner.last_checked = Some(now_secs());
                if newer {
                    info!("update available: {} -> {}", VERSION, manifest.version);
                    inner.state = UpdateState::Available;
                    inner.latest = Some(manifest.clone());
                    Ok(Some(manifest))
                } else {
                    // A feed should never offer less than what is installed:
                    // an old copy of it would hide every later update.
                    if is_newer(VERSION, &manifest.version).unwrap_or(false) {
                        warn!(
                            "the update feed offers {} but this is {VERSION}: the feed is out of date",
                            manifest.version
                        );
                    }
                    inner.state = UpdateState::UpToDate;
                    inner.latest = None;
                    Ok(None)
                }
            }
            Err(err) => {
                let mut inner = self.inner.lock().unwrap();
                inner.last_checked = Some(now_secs());
                inner.state = UpdateState::Failed {
                    error: format!("{err:#}"),
                };
                Err(err)
            }
        }
    }

    /// Download and install the release found by the last [`check`](Self::check).
    pub async fn install(&self) -> Result<String> {
        ensure!(self.enabled, "updates are disabled on this device");
        let _busy = self.busy.lock().await;
        let manifest = self
            .available()
            .context("no update is available (check first)")?;
        let result = self.download_and_install(&manifest).await;
        let mut inner = self.inner.lock().unwrap();
        match &result {
            Ok(()) => {
                info!("installed Agonso {}", manifest.version);
                inner.installed = Some(manifest.version.clone());
                inner.state = UpdateState::Installed {
                    version: manifest.version.clone(),
                };
            }
            Err(err) => {
                warn!("update to {} failed: {err:#}", manifest.version);
                inner.state = UpdateState::Failed {
                    error: format!("{err:#}"),
                };
            }
        }
        result.map(|()| manifest.version)
    }

    async fn download_and_install(&self, manifest: &ReleaseManifest) -> Result<()> {
        if let Some(reason) = self.target.blocker() {
            bail!(reason);
        }
        let key = self.target.artifact_key().context("nothing to install")?;
        let artifact = manifest
            .artifacts
            .get(key)
            .with_context(|| format!("release {} has no {key} download", manifest.version))?;
        let dir = self.downloads.join(&manifest.version);
        tokio::fs::create_dir_all(&dir).await?;
        let file = dir.join(file_name(&artifact.url));
        self.download(artifact, &file).await?;

        self.set_state(UpdateState::Installing);
        let target = self.target.clone();
        let manifest = manifest.clone();
        let archive = file.clone();
        tokio::task::spawn_blocking(move || target.install(&archive, &manifest))
            .await
            .context("installer task failed")??;
        let _ = tokio::fs::remove_dir_all(&dir).await;
        Ok(())
    }

    async fn download(&self, artifact: &Artifact, file: &Path) -> Result<()> {
        manifest::check_download_url(&artifact.url)?;
        ensure!(
            artifact.size <= MAX_DOWNLOAD,
            "the update is too large ({} bytes)",
            artifact.size
        );
        self.set_state(UpdateState::Downloading {
            received: 0,
            total: Some(artifact.size),
        });
        // From the main address or its mirror; either way the file must match
        // the signed release (SHA-256 below).
        let http = http_client()?;
        let mut response = crate::mirrors::first_ok(
            &artifact.url,
            |_| true,
            |url| {
                let http = http.clone();
                async move {
                    manifest::check_download_url(&url)?;
                    http.get(&url)
                        .send()
                        .await
                        .with_context(|| format!("downloading {url}"))?
                        .error_for_status()
                        .with_context(|| format!("downloading {url}"))
                }
            },
        )
        .await?;
        let mut out = tokio::fs::File::create(file).await?;
        let mut hasher = Sha256::new();
        let mut received = 0u64;
        let mut last_report = 0u64;
        while let Some(chunk) = response.chunk().await? {
            received += chunk.len() as u64;
            ensure!(
                received <= artifact.size,
                "the download is larger than the release says"
            );
            hasher.update(&chunk);
            out.write_all(&chunk).await?;
            if received - last_report >= 256 * 1024 {
                last_report = received;
                self.set_state(UpdateState::Downloading {
                    received,
                    total: Some(artifact.size),
                });
            }
        }
        out.flush().await?;
        ensure!(
            received == artifact.size,
            "the download is incomplete ({received} of {} bytes)",
            artifact.size
        );
        let digest = hex::encode(hasher.finalize());
        ensure!(
            digest.eq_ignore_ascii_case(&artifact.sha256),
            "the download does not match the signed release (sha256 {digest})"
        );
        Ok(())
    }
}

fn http_client() -> Result<reqwest::Client> {
    crate::util::install_crypto_provider();
    reqwest::Client::builder()
        .user_agent(format!("agonso/{VERSION}"))
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(30 * 60))
        .build()
        .context("creating the HTTP client")
}

async fn fetch_manifest(config: &Config) -> Result<ReleaseManifest> {
    let url = Updater::feed_url(config);
    if url.is_empty() {
        bail!("no update feed configured (set update_url)");
    }
    crate::edition::check_endpoint(&url)?;
    manifest::check_download_url(&url)?;
    let http = http_client()?;
    // The main address, then its mirror (a network may block agonso.com). Any
    // failure counts, also a page that isn't the signed feed: a filter's
    // block page answers too.
    let signed: SignedManifest = crate::mirrors::first_ok(
        &url,
        |_| true,
        |url| {
            let http = http.clone();
            async move {
                http.get(&url)
                    .timeout(Duration::from_secs(5)) // two of them stay below the app's 15 s request timeout
                    .send()
                    .await
                    .with_context(|| format!("fetching {url}"))?
                    .error_for_status()
                    .with_context(|| format!("fetching {url}"))?
                    .json::<SignedManifest>()
                    .await
                    .with_context(|| format!("reading {url}"))
            }
        },
    )
    .await?;
    let manifest = signed.verify(&manifest::trusted_keys())?;
    ensure!(
        manifest.channel == config.update_channel,
        "the feed is for channel '{}', expected '{}'",
        manifest.channel,
        config.update_channel
    );
    Ok(manifest)
}

/// The last path segment of a URL, reduced to safe characters.
fn file_name(url: &str) -> String {
    let name: String = url
        .rsplit('/')
        .next()
        .unwrap_or("")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .collect();
    if name.is_empty() || name.starts_with('.') {
        "update.bin".into()
    } else {
        name
    }
}

/// Identity of the file at `path` (inode + mtime), to notice replacements.
fn fingerprint(path: &Path) -> Option<(u64, SystemTime)> {
    let meta = std::fs::metadata(path).ok()?;
    #[cfg(unix)]
    let inode = std::os::unix::fs::MetadataExt::ino(&meta);
    #[cfg(not(unix))]
    let inode = 0;
    Some((inode, meta.modified().ok()?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_file_names() {
        assert_eq!(
            file_name("https://agonso.com/releases/0.3.1/Agonso-0.3.1.zip"),
            "Agonso-0.3.1.zip"
        );
        assert_eq!(file_name("https://x/../..%2f"), "update.bin");
    }

    #[test]
    fn state_serialization() {
        let json = serde_json::to_value(UpdateState::Downloading {
            received: 1,
            total: Some(2),
        })
        .unwrap();
        assert_eq!(
            json,
            serde_json::json!({"state": "downloading", "received": 1, "total": 2})
        );
    }
}
