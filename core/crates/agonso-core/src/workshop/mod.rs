//! The workshop: a directory of scripts, tools and agent skills shared by the
//! whole circle.
//!
//! * Every file version is **signed by its author** (provenance) and carries a
//!   per-file version counter; the highest `(version, author)` wins.
//! * **Every version is kept and synced**: version N of `tools/run.sh` is
//!   `.versions/tools/run@vN.sh` on every machine, so a new version never
//!   takes the previous ones away from the tools and agents that use them.
//! * Replaced and deleted versions are also kept in a local **history**
//!   directory (restore).
//! * Files are **scanned for secrets** before they are advertised or accepted.
//! * Executables from other machines arrive **without the executable bit**
//!   until a human approves that exact content (security principle 4), or
//!   right away with auto-approve (`workshop_auto_approve`).
//!
//! This module is transport-agnostic: the daemon fetches manifests and file
//! contents from peers and feeds them to [`Workshop::plan_sync`] /
//! [`Workshop::apply_file`] / [`Workshop::apply_delete`].

pub mod git;
pub mod link;
mod scan;

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::UNIX_EPOCH,
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use iroh::SecretKey;
use serde::{Deserialize, Serialize};
use tracing::{info, warn};

pub use scan::{DefaultScanner, SecretScanner};

use crate::{
    MachineId,
    identity::{sign_hex, verify_hex},
    util::{now_secs, read_json, sha256_hex, write_atomic, write_json},
};

const SIGNING_CONTEXT: &str = "agonso/workshop-entry/v1";
/// Directory (inside the workshop) holding every version of every file.
pub const VERSIONS_DIR: &str = ".versions";
/// How far ahead of the local version a remote entry may be.
const MAX_VERSION_STEP: u64 = 100_000;
/// Files larger than this are not synced in the prototype.
pub const MAX_FILE_BYTES: u64 = 25 * 1024 * 1024;

/// One file's latest known version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    pub hash: String,
    pub size: u64,
    pub exec: bool,
    pub version: u64,
    pub author: MachineId,
    pub deleted: bool,
    pub ts: u64,
    pub sig: String,
}

impl FileEntry {
    #[allow(clippy::too_many_arguments)]
    fn signing_bytes(
        path: &str,
        hash: &str,
        size: u64,
        exec: bool,
        version: u64,
        author: &MachineId,
        deleted: bool,
        ts: u64,
    ) -> Vec<u8> {
        format!("{path}\n{hash}\n{size}\n{exec}\n{version}\n{author}\n{deleted}\n{ts}").into_bytes()
    }

    fn new_signed(
        key: &SecretKey,
        path: &str,
        hash: String,
        size: u64,
        exec: bool,
        version: u64,
        deleted: bool,
    ) -> Self {
        let ts = now_secs();
        let author = key.public();
        let bytes = Self::signing_bytes(path, &hash, size, exec, version, &author, deleted, ts);
        Self {
            sig: sign_hex(key, SIGNING_CONTEXT, &bytes),
            hash,
            size,
            exec,
            version,
            author,
            deleted,
            ts,
        }
    }

    pub fn verify(&self, path: &str) -> Result<()> {
        let bytes = Self::signing_bytes(
            path,
            &self.hash,
            self.size,
            self.exec,
            self.version,
            &self.author,
            self.deleted,
            self.ts,
        );
        verify_hex(&self.author, SIGNING_CONTEXT, &bytes, &self.sig)
    }

    /// Total order used to pick the winning version.
    fn rank(&self) -> (u64, [u8; 32]) {
        (self.version, *self.author.as_bytes())
    }
}

/// The set of files a machine advertises.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub entries: BTreeMap<String, FileEntry>,
    /// Every version whose content the machine keeps in [`VERSIONS_DIR`],
    /// by path and version number (each entry signed by its author).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub versions: BTreeMap<String, KeptVersions>,
}

/// The kept versions of one file by version number; sent as a list (the
/// peer protocol can't carry maps with number keys).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeptVersions(BTreeMap<u64, FileEntry>);

impl std::ops::Deref for KeptVersions {
    type Target = BTreeMap<u64, FileEntry>;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl std::ops::DerefMut for KeptVersions {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.0
    }
}

impl<'a> IntoIterator for &'a KeptVersions {
    type Item = (&'a u64, &'a FileEntry);
    type IntoIter = std::collections::btree_map::Iter<'a, u64, FileEntry>;
    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

impl Serialize for KeptVersions {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_seq(self.0.values())
    }
}

impl<'de> Deserialize<'de> for KeptVersions {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let list = Vec::<FileEntry>::deserialize(deserializer)?;
        Ok(Self(list.into_iter().map(|e| (e.version, e)).collect()))
    }
}

impl Manifest {
    pub fn digest(&self) -> String {
        let mut text = String::new();
        for (path, e) in &self.entries {
            text.push_str(&format!(
                "{path}:{}:{}:{}:{}\n",
                e.version, e.author, e.deleted, e.hash
            ));
        }
        for (path, versions) in &self.versions {
            for (version, e) in versions {
                text.push_str(&format!("@{path}:{version}:{}\n", e.hash));
            }
        }
        sha256_hex(text.as_bytes())
    }
}

/// Where version `version` of `path` lives inside [`VERSIONS_DIR`]:
/// `tools/run.sh` → `tools/run@v3.sh`, `notes/README` → `notes/README@v3`.
pub fn version_file_name(path: &str, version: u64) -> String {
    let (dir, name) = match path.rsplit_once('/') {
        Some((dir, name)) => (format!("{dir}/"), name),
        None => (String::new(), path),
    };
    match name.rsplit_once('.') {
        Some((stem, ext)) if !stem.is_empty() => format!("{dir}{stem}@v{version}.{ext}"),
        _ => format!("{dir}{name}@v{version}"),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct LocalMeta {
    mtime_ns: u128,
    size: u64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct State {
    manifest: Manifest,
    /// What the file looked like on disk when we last indexed it.
    local: BTreeMap<String, LocalMeta>,
    /// Files kept local because the scanner flagged them.
    blocked: BTreeMap<String, String>,
}

/// What a sync with a peer should do.
#[derive(Debug, Clone)]
pub enum SyncAction {
    Fetch {
        path: String,
        entry: FileEntry,
    },
    Delete {
        path: String,
        entry: FileEntry,
    },
    /// An earlier version this machine doesn't keep yet.
    FetchVersion {
        path: String,
        entry: FileEntry,
    },
}

/// One kept version of a workshop file.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VersionView {
    pub version: u64,
    pub author: MachineId,
    pub updated: u64,
    /// Absolute path of this version's copy (usable like the file itself).
    pub file: String,
    pub current: bool,
    /// SHA-256 of this version's content.
    #[serde(default)]
    pub hash: String,
    #[serde(default)]
    pub exec: bool,
    /// Whether this very content was written or approved here. The same
    /// version number can stand for other content than the current file's
    /// (two machines edited it at once).
    #[serde(default)]
    pub trusted: bool,
}

/// A file as presented to users.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EntryView {
    pub path: String,
    pub size: u64,
    pub version: u64,
    /// SHA-256 of the content; an approval names it.
    #[serde(default)]
    pub hash: String,
    pub author: MachineId,
    pub exec: bool,
    pub updated: u64,
    /// Authored on this machine, or approved by the user.
    pub trusted: bool,
    /// An executable from another machine that waits for approval.
    pub needs_approval: bool,
    /// Every kept version, newest first (older daemons: empty).
    #[serde(default)]
    pub versions: Vec<VersionView>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BlockedView {
    pub path: String,
    pub reason: String,
}

/// Hashes of approved contents, by path.
type Approved = BTreeMap<String, BTreeSet<String>>;

#[derive(Clone)]
pub struct Workshop {
    inner: Arc<Inner>,
}

struct Inner {
    dir: PathBuf,
    state_path: PathBuf,
    approvals_path: PathBuf,
    history_dir: PathBuf,
    key: SecretKey,
    scanner: Box<dyn SecretScanner>,
    state: Mutex<State>,
    /// The content approved last, by path.
    approvals: Mutex<BTreeMap<String, String>>,
    /// Every content ever approved, by path: what kept versions may run as.
    approved_path: PathBuf,
    approved: Mutex<Approved>,
    /// Trust files from circle members without asking (`workshop_auto_approve`).
    auto_approve: AtomicBool,
}

impl Workshop {
    pub fn open(
        dir: PathBuf,
        state_path: PathBuf,
        approvals_path: PathBuf,
        history_dir: PathBuf,
        key: SecretKey,
        scanner: Box<dyn SecretScanner>,
    ) -> Result<Self> {
        std::fs::create_dir_all(&dir)
            .with_context(|| format!("creating workshop {}", dir.display()))?;
        let state = read_json::<State>(&state_path)?.unwrap_or_default();
        let approvals = read_json::<BTreeMap<String, String>>(&approvals_path)?.unwrap_or_default();
        let approved_path = approvals_path.with_file_name("approved_versions.json");
        let approved = read_json::<Approved>(&approved_path)?;
        let first_time = approved.is_none();
        let workshop = Self {
            inner: Arc::new(Inner {
                dir,
                state_path,
                approvals_path,
                history_dir,
                key,
                scanner,
                state: Mutex::new(state),
                approvals: Mutex::new(approvals),
                approved_path,
                approved: Mutex::new(approved.unwrap_or_default()),
                auto_approve: AtomicBool::new(false),
            }),
        };
        if first_time {
            workshop.adopt_earlier_approvals()?;
        }
        workshop.keep_current_versions()?;
        Ok(workshop)
    }

    /// Before approvals were kept per content, a kept version was trusted if
    /// it was executable on disk. Carry that over, except where approving the
    /// current file also let another content with the same version number run:
    /// nobody read that one, so it stops being executable.
    fn adopt_earlier_approvals(&self) -> Result<()> {
        let me = self.inner.key.public();
        let state = self.inner.state.lock().unwrap();
        let mut approved = self.inner.approved.lock().unwrap();
        for (path, hash) in self.inner.approvals.lock().unwrap().iter() {
            approved
                .entry(path.clone())
                .or_default()
                .insert(hash.clone());
        }
        for (path, versions) in &state.manifest.versions {
            let current = state.manifest.entries.get(path);
            for (version, kept) in versions {
                if !kept.exec || kept.author == me {
                    continue;
                }
                let file = self.version_file(path, *version);
                if !std::fs::metadata(&file).is_ok_and(|m| is_exec(&m)) {
                    continue;
                }
                if current.is_some_and(|c| c.version == *version && c.hash != kept.hash)
                    && !approved.get(path).is_some_and(|a| a.contains(&kept.hash))
                {
                    warn!("workshop: {path} v{version} was never approved; not executable now");
                    set_exec(&file, false)?;
                    continue;
                }
                approved
                    .entry(path.clone())
                    .or_default()
                    .insert(kept.hash.clone());
            }
        }
        write_json(&self.inner.approved_path, &*approved)
    }

    /// Remember that `hash` of `path` may run here, whatever version it is.
    fn remember_approved(&self, path: &str, hash: &str) -> Result<()> {
        let mut approved = self.inner.approved.lock().unwrap();
        if approved
            .entry(path.to_string())
            .or_default()
            .insert(hash.to_string())
        {
            write_json(&self.inner.approved_path, &*approved)?;
        }
        Ok(())
    }

    /// Files indexed before versions were kept: copy their current content
    /// into [`VERSIONS_DIR`] (when it still matches).
    fn keep_current_versions(&self) -> Result<()> {
        let mut state = self.inner.state.lock().unwrap();
        let missing: Vec<(String, FileEntry)> = state
            .manifest
            .entries
            .iter()
            .filter(|(path, e)| {
                !e.deleted
                    && !state
                        .manifest
                        .versions
                        .get(*path)
                        .is_some_and(|v| v.contains_key(&e.version))
            })
            .map(|(p, e)| (p.clone(), e.clone()))
            .collect();
        let mut changed = false;
        for (path, entry) in missing {
            let Ok(bytes) = std::fs::read(self.inner.dir.join(&path)) else {
                continue;
            };
            if sha256_hex(&bytes) != entry.hash {
                continue;
            }
            let trusted = self.trusted(&path, &entry);
            match self.store_version(&mut state, &path, &entry, &bytes, trusted) {
                Ok(()) => changed = true,
                Err(err) => warn!(
                    "workshop: could not keep {path} v{}: {err:#}",
                    entry.version
                ),
            }
        }
        if changed {
            write_json(&self.inner.state_path, &*state)?;
        }
        Ok(())
    }

    /// Trust files from circle members without asking. Turning it on approves
    /// everything waiting.
    pub fn set_auto_approve(&self, on: bool) {
        if on == self.auto_approve() {
            return;
        }
        // Collected before switching: with auto-approve on, nothing "needs" it.
        let waiting: Vec<EntryView> = self
            .list()
            .into_iter()
            .filter(|e| e.needs_approval)
            .collect();
        self.inner.auto_approve.store(on, Ordering::Relaxed);
        if on {
            for entry in waiting {
                match self.approve(&entry.path, Some(&entry.hash)) {
                    Ok(_) => info!("workshop: {} approved automatically", entry.path),
                    Err(err) => warn!("workshop: could not approve {}: {err:#}", entry.path),
                }
            }
            self.trust_versions();
        }
    }

    pub fn auto_approve(&self) -> bool {
        self.inner.auto_approve.load(Ordering::Relaxed)
    }

    /// Authored here, approved at this content, or auto-approve is on.
    fn trusted(&self, path: &str, entry: &FileEntry) -> bool {
        entry.author == self.inner.key.public()
            || self.auto_approve()
            || self
                .inner
                .approved
                .lock()
                .unwrap()
                .get(path)
                .is_some_and(|hashes| hashes.contains(&entry.hash))
    }

    /// Absolute path of a kept version.
    pub fn version_file(&self, path: &str, version: u64) -> PathBuf {
        self.inner
            .dir
            .join(VERSIONS_DIR)
            .join(version_file_name(path, version))
    }

    /// Keep `bytes` as `entry`'s version of `path` (executable if trusted).
    fn store_version(
        &self,
        state: &mut State,
        path: &str,
        entry: &FileEntry,
        bytes: &[u8],
        trusted: bool,
    ) -> Result<()> {
        // A version that is kept is never replaced: `x@v3` is what scripts pin,
        // and another machine publishing its own "v3" later must not change
        // what runs under that name.
        if let Some(kept) = state
            .manifest
            .versions
            .get(path)
            .and_then(|v| v.get(&entry.version))
        {
            if kept.hash != entry.hash {
                warn!(
                    "workshop: {path} v{} from {} differs from the kept one; keeping ours",
                    entry.version,
                    entry.author.fmt_short()
                );
            }
            return Ok(());
        }
        let file = self.version_file(path, entry.version);
        write_atomic(&file, bytes)?;
        set_exec(&file, entry.exec && trusted)?;
        if entry.exec && trusted {
            // Also when trusted by auto-approve, which may be turned off later.
            self.remember_approved(path, &entry.hash)?;
        }
        state
            .manifest
            .versions
            .entry(path.to_string())
            .or_default()
            .insert(entry.version, entry.clone());
        Ok(())
    }

    /// Restore the executable bit of every kept executable version (auto-approve).
    fn trust_versions(&self) {
        let state = self.inner.state.lock().unwrap();
        for (path, versions) in &state.manifest.versions {
            for (version, entry) in versions {
                if entry.exec {
                    let _ = set_exec(&self.version_file(path, *version), true);
                    if let Err(err) = self.remember_approved(path, &entry.hash) {
                        warn!("workshop: could not note the approval of {path}: {err:#}");
                    }
                }
            }
        }
    }

    pub fn dir(&self) -> &Path {
        &self.inner.dir
    }

    pub fn manifest(&self) -> Manifest {
        self.inner.state.lock().unwrap().manifest.clone()
    }

    pub fn digest(&self) -> String {
        self.inner.state.lock().unwrap().manifest.digest()
    }

    /// Index local changes. Returns the number of entries that changed.
    pub fn scan(&self) -> Result<usize> {
        let me = self.inner.key.public();
        let mut state = self.inner.state.lock().unwrap();
        let mut changed = 0;
        let mut seen = BTreeSet::new();

        for item in walkdir::WalkDir::new(&self.inner.dir)
            .follow_links(false)
            .into_iter()
            .filter_entry(|e| e.depth() == 0 || !e.file_name().to_string_lossy().starts_with('.'))
        {
            let item = match item {
                Ok(item) => item,
                Err(err) => {
                    warn!("workshop walk: {err}");
                    continue;
                }
            };
            if !item.file_type().is_file() {
                continue;
            }
            let Some(rel) = relative(&self.inner.dir, item.path()) else {
                continue;
            };
            let metadata = item.metadata()?;
            if metadata.len() > MAX_FILE_BYTES {
                state.blocked.insert(
                    rel.clone(),
                    format!("larger than {} MB", MAX_FILE_BYTES / 1024 / 1024),
                );
                seen.insert(rel);
                continue;
            }
            seen.insert(rel.clone());
            let meta = local_meta(&metadata);
            if state.local.get(&rel) == Some(&meta) {
                continue;
            }
            let bytes = std::fs::read(item.path())?;
            let hash = sha256_hex(&bytes);
            let exec = is_exec(&metadata);
            if let Some(existing) = state.manifest.entries.get(&rel)
                && !existing.deleted
                && existing.hash == hash
            {
                state.local.insert(rel, meta);
                continue;
            }
            state.local.insert(rel.clone(), meta);
            if let Some(reason) = self.inner.scanner.scan(&rel, &bytes) {
                if state.blocked.insert(rel.clone(), reason.clone()).is_none() {
                    warn!("workshop: not syncing {rel}: {reason}");
                }
                continue;
            }
            state.blocked.remove(&rel);
            let version = state
                .manifest
                .entries
                .get(&rel)
                .map(|e| e.version.saturating_add(1))
                .unwrap_or(1);
            let entry = FileEntry::new_signed(
                &self.inner.key,
                &rel,
                hash.clone(),
                bytes.len() as u64,
                exec,
                version,
                false,
            );
            // Keep every version (synced to the circle with the file).
            if let Err(err) = self.store_version(&mut state, &rel, &entry, &bytes, true) {
                warn!("workshop: could not keep {rel} v{version}: {err:#}");
            }
            state.manifest.entries.insert(rel.clone(), entry);
            // We wrote it: it's trusted at this content.
            self.inner
                .approvals
                .lock()
                .unwrap()
                .insert(rel.clone(), hash);
            changed += 1;
        }

        // Files that disappeared locally become tombstones.
        let vanished: Vec<String> = state
            .local
            .keys()
            .filter(|p| !seen.contains(*p))
            .cloned()
            .collect();
        for path in vanished {
            state.local.remove(&path);
            state.blocked.remove(&path);
            if let Some(existing) = state.manifest.entries.get(&path).cloned()
                && !existing.deleted
            {
                let tomb = FileEntry::new_signed(
                    &self.inner.key,
                    &path,
                    String::new(),
                    0,
                    false,
                    existing.version.saturating_add(1),
                    true,
                );
                state.manifest.entries.insert(path.clone(), tomb);
                changed += 1;
            }
        }
        state.blocked.retain(|p, _| seen.contains(p));

        if changed > 0 {
            info!("workshop: {changed} local change(s) by {}", me.fmt_short());
            write_json(&self.inner.state_path, &*state)?;
            write_json(
                &self.inner.approvals_path,
                &*self.inner.approvals.lock().unwrap(),
            )?;
        }
        Ok(changed)
    }

    /// Compare a peer's manifest with ours and decide what to pull.
    /// Entries with bad signatures or from non-members are ignored.
    pub fn plan_sync(
        &self,
        remote: &Manifest,
        is_member: impl Fn(&MachineId) -> bool,
    ) -> Vec<SyncAction> {
        let state = self.inner.state.lock().unwrap();
        let mut actions = Vec::new();
        for (path, entry) in &remote.entries {
            if validate_path(path).is_err()
                || !is_member(&entry.author)
                || entry.verify(path).is_err()
            {
                warn!(
                    "workshop: ignoring invalid entry {path} from {}",
                    entry.author.fmt_short()
                );
                continue;
            }
            let local = state.manifest.entries.get(path);
            // Version numbers only ever grow by one. An entry far ahead (up to
            // the largest number there is) would leave no version above it.
            if entry.version
                > local
                    .map_or(0, |l| l.version)
                    .saturating_add(MAX_VERSION_STEP)
            {
                warn!(
                    "workshop: ignoring {path} v{} from {}: too far ahead",
                    entry.version,
                    entry.author.fmt_short()
                );
                continue;
            }
            let newer = local.is_none_or(|local| entry.rank() > local.rank());
            if !newer {
                continue;
            }
            if entry.deleted {
                actions.push(SyncAction::Delete {
                    path: path.clone(),
                    entry: entry.clone(),
                });
            } else {
                actions.push(SyncAction::Fetch {
                    path: path.clone(),
                    entry: entry.clone(),
                });
            }
        }
        // Earlier versions we don't keep yet (the newest comes with Fetch).
        for (path, versions) in &remote.versions {
            if validate_path(path).is_err() {
                continue;
            }
            for (version, entry) in versions {
                if entry.deleted
                    || entry.version != *version
                    || !is_member(&entry.author)
                    || entry.verify(path).is_err()
                {
                    continue;
                }
                // Kept versions are final (see `store_version`).
                let kept = state
                    .manifest
                    .versions
                    .get(path)
                    .is_some_and(|v| v.contains_key(version));
                let current = state
                    .manifest
                    .entries
                    .get(path)
                    .map_or(0, |e| e.version)
                    .max(remote.entries.get(path).map_or(0, |e| e.version));
                if *version > current.saturating_add(MAX_VERSION_STEP) {
                    continue;
                }
                let fetching = actions.iter().any(|a| {
                    matches!(a, SyncAction::Fetch { path: p, entry: e }
                        if p == path && e.hash == entry.hash && e.version == *version)
                });
                if !kept && !fetching {
                    actions.push(SyncAction::FetchVersion {
                        path: path.clone(),
                        entry: entry.clone(),
                    });
                }
            }
        }
        actions
    }

    /// Keep a fetched earlier version (the current file is not touched).
    pub fn apply_version(&self, path: &str, entry: &FileEntry, bytes: &[u8]) -> Result<()> {
        validate_path(path)?;
        ensure!(
            sha256_hex(bytes) == entry.hash,
            "content hash mismatch for {path} v{}",
            entry.version
        );
        if let Some(reason) = self.inner.scanner.scan(path, bytes) {
            bail!("refusing {path} v{}: {reason}", entry.version);
        }
        let trusted = self.trusted(path, entry);
        let mut state = self.inner.state.lock().unwrap();
        self.store_version(&mut state, path, entry, bytes, trusted)?;
        write_json(&self.inner.state_path, &*state)?;
        info!(
            "workshop: kept {path} v{} from {}",
            entry.version,
            entry.author.fmt_short()
        );
        Ok(())
    }

    /// Store a fetched file version.
    pub fn apply_file(&self, path: &str, entry: &FileEntry, bytes: &[u8]) -> Result<()> {
        validate_path(path)?;
        ensure!(
            sha256_hex(bytes) == entry.hash,
            "content hash mismatch for {path}"
        );
        if let Some(reason) = self.inner.scanner.scan(path, bytes) {
            bail!(
                "refusing {path} from {}: {reason}",
                entry.author.fmt_short()
            );
        }
        let mut state = self.inner.state.lock().unwrap();
        if let Some(local) = state.manifest.entries.get(path) {
            ensure!(entry.rank() > local.rank(), "stale version of {path}");
        }
        let dest = self.inner.dir.join(path);
        self.backup(&dest, path, state.manifest.entries.get(path))?;
        write_atomic(&dest, bytes)?;
        let trusted = self.trusted(path, entry);
        if trusted && self.auto_approve() {
            // Stays approved if auto-approve is turned off later.
            let mut approvals = self.inner.approvals.lock().unwrap();
            approvals.insert(path.to_string(), entry.hash.clone());
            write_json(&self.inner.approvals_path, &*approvals)?;
            drop(approvals);
            self.remember_approved(path, &entry.hash)?;
        }
        set_exec(&dest, entry.exec && trusted)?;
        if let Err(err) = self.store_version(&mut state, path, entry, bytes, trusted) {
            warn!(
                "workshop: could not keep {path} v{}: {err:#}",
                entry.version
            );
        }
        let metadata = std::fs::metadata(&dest)?;
        state.local.insert(path.to_string(), local_meta(&metadata));
        state.blocked.remove(path);
        state
            .manifest
            .entries
            .insert(path.to_string(), entry.clone());
        write_json(&self.inner.state_path, &*state)?;
        info!(
            "workshop: received {path} v{} from {}",
            entry.version,
            entry.author.fmt_short()
        );
        Ok(())
    }

    /// Apply a remote deletion.
    pub fn apply_delete(&self, path: &str, entry: &FileEntry) -> Result<()> {
        validate_path(path)?;
        let mut state = self.inner.state.lock().unwrap();
        if let Some(local) = state.manifest.entries.get(path) {
            ensure!(entry.rank() > local.rank(), "stale deletion of {path}");
        }
        let dest = self.inner.dir.join(path);
        if dest.exists() {
            self.backup(&dest, path, state.manifest.entries.get(path))?;
            std::fs::remove_file(&dest)?;
        }
        state.local.remove(path);
        state
            .manifest
            .entries
            .insert(path.to_string(), entry.clone());
        write_json(&self.inner.state_path, &*state)?;
        info!("workshop: {path} deleted by {}", entry.author.fmt_short());
        Ok(())
    }

    /// Read a file to send to a peer, only if it still matches `hash`.
    pub fn read_for_peer(&self, path: &str, hash: &str) -> Result<Vec<u8>> {
        validate_path(path)?;
        let file = {
            let state = self.inner.state.lock().unwrap();
            let current = state
                .manifest
                .entries
                .get(path)
                .filter(|e| !e.deleted && e.hash == hash);
            let kept = state
                .manifest
                .versions
                .get(path)
                .and_then(|v| v.values().find(|e| e.hash == hash));
            match (current, kept) {
                (Some(_), _) => self.inner.dir.join(path),
                (None, Some(entry)) => self.version_file(path, entry.version),
                (None, None) => bail!("{path} has changed"),
            }
        };
        let bytes = std::fs::read(file)?;
        ensure!(sha256_hex(&bytes) == hash, "{path} has changed on disk");
        Ok(bytes)
    }

    /// Approve the content of `path` (restores the executable bit). With
    /// `reviewed` (the hash of what the approver read) only that content is
    /// approved: a file replaced in the meantime is refused, not approved
    /// unseen.
    pub fn approve(&self, path: &str, reviewed: Option<&str>) -> Result<EntryView> {
        validate_path(path)?;
        // Held to the end: a sync must not replace the file between the check
        // and the executable bit.
        let state = self.inner.state.lock().unwrap();
        let entry = state
            .manifest
            .entries
            .get(path)
            .filter(|e| !e.deleted)
            .cloned()
            .ok_or_else(|| anyhow!("no workshop file {path}"))?;
        if let Some(reviewed) = reviewed {
            ensure!(
                reviewed.eq_ignore_ascii_case(&entry.hash),
                "{path} has changed since it was read; read the new version before approving it"
            );
        }
        self.inner
            .approvals
            .lock()
            .unwrap()
            .insert(path.to_string(), entry.hash.clone());
        write_json(
            &self.inner.approvals_path,
            &*self.inner.approvals.lock().unwrap(),
        )?;
        self.remember_approved(path, &entry.hash)?;
        if entry.exec {
            let file = self.inner.dir.join(path);
            ensure!(
                sha256_hex(&std::fs::read(&file)?) == entry.hash,
                "{path} was just changed on this machine; read it again before approving it"
            );
            set_exec(&file, true)?;
        }
        // The kept copies of this content, and no other: the copy with this
        // version number may hold what another machine wrote.
        for (version, kept) in state.manifest.versions.get(path).into_iter().flatten() {
            let copy = self.version_file(path, *version);
            if kept.exec && kept.hash == entry.hash && copy.exists() {
                set_exec(&copy, true)?;
            }
        }
        drop(state);
        self.list()
            .into_iter()
            .find(|v| v.path == path)
            .ok_or_else(|| anyhow!("vanished"))
    }

    pub fn list(&self) -> Vec<EntryView> {
        let state = self.inner.state.lock().unwrap();
        state
            .manifest
            .entries
            .iter()
            .filter(|(_, e)| !e.deleted)
            .map(|(path, e)| {
                let trusted = self.trusted(path, e);
                let versions = state
                    .manifest
                    .versions
                    .get(path)
                    .map(|kept| {
                        kept.iter()
                            .rev()
                            .map(|(version, v)| VersionView {
                                version: *version,
                                author: v.author,
                                updated: v.ts,
                                file: self.version_file(path, *version).display().to_string(),
                                current: *version == e.version && v.hash == e.hash,
                                hash: v.hash.clone(),
                                exec: v.exec,
                                trusted: self.trusted(path, v),
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                EntryView {
                    versions,
                    path: path.clone(),
                    size: e.size,
                    version: e.version,
                    hash: e.hash.clone(),
                    author: e.author,
                    exec: e.exec,
                    updated: e.ts,
                    trusted,
                    needs_approval: e.exec && !trusted,
                }
            })
            .collect()
    }

    pub fn blocked(&self) -> Vec<BlockedView> {
        let state = self.inner.state.lock().unwrap();
        state
            .blocked
            .iter()
            .map(|(p, r)| BlockedView {
                path: p.clone(),
                reason: r.clone(),
            })
            .collect()
    }

    fn backup(&self, dest: &Path, path: &str, previous: Option<&FileEntry>) -> Result<()> {
        if !dest.exists() {
            return Ok(());
        }
        let label = previous
            .map(|e| format!("v{}-{}", e.version, e.hash.get(..8).unwrap_or("")))
            .unwrap_or_else(|| "local".into());
        let target = self
            .inner
            .history_dir
            .join(path)
            .join(format!("{}-{label}", now_secs()));
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::copy(dest, &target)?;
        Ok(())
    }
}

/// A saved earlier version of a workshop file.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryEntry {
    /// Opaque id used to restore it.
    pub id: String,
    pub saved_at: u64,
    /// `v<version>-<hash prefix>` of the replaced version, or `local`.
    pub label: String,
    pub size: u64,
}

impl Workshop {
    /// Earlier versions of `path`, newest first.
    pub fn history(&self, path: &str) -> Result<Vec<HistoryEntry>> {
        validate_path(path)?;
        let dir = self.inner.history_dir.join(path);
        let mut entries = Vec::new();
        let Ok(read) = std::fs::read_dir(&dir) else {
            return Ok(entries);
        };
        for item in read.flatten() {
            if !item.file_type().map(|t| t.is_file()).unwrap_or(false) {
                continue;
            }
            let id = item.file_name().to_string_lossy().to_string();
            let (ts, label) = id.split_once('-').unwrap_or((&id, ""));
            entries.push(HistoryEntry {
                saved_at: ts.parse().unwrap_or(0),
                label: label.to_string(),
                size: item.metadata().map(|m| m.len()).unwrap_or(0),
                id,
            });
        }
        entries.sort_by(|a, b| b.saved_at.cmp(&a.saved_at).then(b.id.cmp(&a.id)));
        Ok(entries)
    }

    /// Put an earlier version back. It becomes a new local version on the
    /// next scan and syncs like any edit; the current content goes to history.
    pub fn restore(&self, path: &str, id: &str) -> Result<()> {
        validate_path(path)?;
        ensure!(
            !id.contains('/') && !id.starts_with('.') && !id.is_empty(),
            "invalid history id"
        );
        let source = self.inner.history_dir.join(path).join(id);
        ensure!(source.is_file(), "no such version of {path}");
        let bytes = std::fs::read(&source)?;
        let dest = self.inner.dir.join(path);
        {
            let state = self.inner.state.lock().unwrap();
            self.backup(&dest, path, state.manifest.entries.get(path))?;
        }
        write_atomic(&dest, &bytes)?;
        info!("workshop: restored {path} from {id}");
        Ok(())
    }
}

/// Reject absolute paths, `..`, hidden components and other tricks.
pub fn validate_path(path: &str) -> Result<()> {
    ensure!(!path.is_empty() && path.len() < 1024, "invalid path");
    ensure!(
        !path.starts_with('/') && !path.contains('\\') && !path.contains('\0'),
        "invalid path {path}"
    );
    for part in path.split('/') {
        ensure!(
            !part.is_empty() && part != "." && part != ".." && !part.starts_with('.'),
            "invalid path {path}"
        );
    }
    Ok(())
}

fn relative(root: &Path, path: &Path) -> Option<String> {
    let rel = path.strip_prefix(root).ok()?;
    let parts: Vec<String> = rel
        .components()
        .map(|c| c.as_os_str().to_string_lossy().to_string())
        .collect();
    let joined = parts.join("/");
    validate_path(&joined).ok().map(|_| joined)
}

fn local_meta(metadata: &std::fs::Metadata) -> LocalMeta {
    let mtime_ns = metadata
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    LocalMeta {
        mtime_ns,
        size: metadata.len(),
    }
}

fn is_exec(metadata: &std::fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        metadata.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        let _ = metadata;
        false
    }
}

fn set_exec(path: &Path, exec: bool) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = if exec { 0o755 } else { 0o644 };
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))?;
    }
    let _ = (path, exec);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open(dir: &Path, key: SecretKey) -> Workshop {
        Workshop::open(
            dir.join("ws"),
            dir.join("state.json"),
            dir.join("approvals.json"),
            dir.join("history"),
            key,
            Box::new(DefaultScanner::default()),
        )
        .unwrap()
    }

    #[test]
    fn sync_between_two_workshops() {
        let (a_dir, b_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (a_key, b_key) = (SecretKey::generate(), SecretKey::generate());
        let a = open(a_dir.path(), a_key.clone());
        let b = open(b_dir.path(), b_key.clone());
        let members = |id: &MachineId| *id == a_key.public() || *id == b_key.public();

        std::fs::create_dir_all(a.dir().join("tools")).unwrap();
        std::fs::write(a.dir().join("tools/hello.sh"), "#!/bin/sh\necho hi\n").unwrap();
        set_exec(&a.dir().join("tools/hello.sh"), true).unwrap();
        std::fs::write(a.dir().join("secret.sh"), "export K=AKIAABCDEFGHIJKLMNOP\n").unwrap();
        assert_eq!(a.scan().unwrap(), 1);
        assert_eq!(a.blocked().len(), 1);

        // B pulls the script; it arrives non-executable and needs approval.
        let actions = b.plan_sync(&a.manifest(), members);
        assert_eq!(actions.len(), 1);
        for action in actions {
            if let SyncAction::Fetch { path, entry } = action {
                let bytes = a.read_for_peer(&path, &entry.hash).unwrap();
                b.apply_file(&path, &entry, &bytes).unwrap();
            }
        }
        assert_eq!(a.digest(), b.digest());
        let view = &b.list()[0];
        assert!(view.needs_approval);
        assert!(!is_exec(
            &std::fs::metadata(b.dir().join("tools/hello.sh")).unwrap()
        ));
        assert_eq!(b.scan().unwrap(), 0, "received files are not local changes");
        // Only the content that was read can be approved.
        assert!(b.approve("tools/hello.sh", Some("00ff")).is_err());
        assert!(b.list()[0].needs_approval);
        let read = b.list()[0].hash.clone();
        b.approve("tools/hello.sh", Some(&read)).unwrap();
        assert!(is_exec(
            &std::fs::metadata(b.dir().join("tools/hello.sh")).unwrap()
        ));

        // B deletes; A applies the tombstone.
        std::fs::remove_file(b.dir().join("tools/hello.sh")).unwrap();
        assert_eq!(b.scan().unwrap(), 1);
        for action in a.plan_sync(&b.manifest(), members) {
            if let SyncAction::Delete { path, entry } = action {
                a.apply_delete(&path, &entry).unwrap();
            }
        }
        assert!(!a.dir().join("tools/hello.sh").exists());
        assert_eq!(a.digest(), b.digest());
    }

    /// Apply everything `from` has that `to` lacks.
    fn pull(to: &Workshop, from: &Workshop, members: impl Fn(&MachineId) -> bool) {
        for action in to.plan_sync(&from.manifest(), members) {
            match action {
                SyncAction::Fetch { path, entry } => {
                    let bytes = from.read_for_peer(&path, &entry.hash).unwrap();
                    to.apply_file(&path, &entry, &bytes).unwrap();
                }
                SyncAction::FetchVersion { path, entry } => {
                    let bytes = from.read_for_peer(&path, &entry.hash).unwrap();
                    to.apply_version(&path, &entry, &bytes).unwrap();
                }
                SyncAction::Delete { path, entry } => to.apply_delete(&path, &entry).unwrap(),
            }
        }
    }

    /// Bump the mtime so the next scan sees a change even within one tick.
    fn write(ws: &Workshop, path: &str, text: &str) {
        let file = ws.dir().join(path);
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, text).unwrap();
        set_exec(&file, true).unwrap();
        let later = std::time::SystemTime::now()
            + std::time::Duration::from_secs(ws.manifest().entries.len() as u64 + 1);
        std::fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(later)
            .unwrap();
    }

    #[test]
    fn every_version_is_kept_and_synced() {
        let (a_dir, b_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (a_key, b_key) = (SecretKey::generate(), SecretKey::generate());
        let a = open(a_dir.path(), a_key.clone());
        let members = |id: &MachineId| *id == a_key.public() || *id == b_key.public();

        write(&a, "tools/run.sh", "#!/bin/sh\necho one\n");
        assert_eq!(a.scan().unwrap(), 1);
        write(&a, "tools/run.sh", "#!/bin/sh\necho two\n");
        assert_eq!(a.scan().unwrap(), 1);
        let v1 = a.version_file("tools/run.sh", 1);
        assert!(
            v1.ends_with(".versions/tools/run@v1.sh"),
            "{}",
            v1.display()
        );
        assert_eq!(
            std::fs::read_to_string(&v1).unwrap(),
            "#!/bin/sh\necho one\n"
        );
        assert!(is_exec(&std::fs::metadata(&v1).unwrap()));

        // B joins later: it gets the current file and v1 too.
        let b = open(b_dir.path(), b_key.clone());
        pull(&b, &a, members);
        assert_eq!(a.digest(), b.digest());
        let view = &b.list()[0];
        assert_eq!(
            view.versions.iter().map(|v| v.version).collect::<Vec<_>>(),
            vec![2, 1]
        );
        assert!(view.versions[0].current);
        let b_v1 = b.version_file("tools/run.sh", 1);
        assert_eq!(
            std::fs::read_to_string(&b_v1).unwrap(),
            "#!/bin/sh\necho one\n"
        );
        // Not approved here: no executable bit, neither current nor kept.
        assert!(!is_exec(&std::fs::metadata(&b_v1).unwrap()));
        assert!(b.plan_sync(&a.manifest(), members).is_empty());

        // Deleting the file keeps its versions.
        std::fs::remove_file(a.dir().join("tools/run.sh")).unwrap();
        a.scan().unwrap();
        pull(&b, &a, members);
        assert!(!b.dir().join("tools/run.sh").exists());
        assert!(b_v1.exists());
    }

    /// Two machines edit a file at once: both make a "v1" with their own
    /// content. Approving one must not let the other run.
    fn conflicting_v1() -> (tempfile::TempDir, SecretKey, Workshop, String, String) {
        let dirs = [(); 3].map(|_| tempfile::tempdir().unwrap());
        // The higher id wins the conflict, so `low` is synced first.
        let (mut low, mut high) = (SecretKey::generate(), SecretKey::generate());
        if low.public().as_bytes() > high.public().as_bytes() {
            std::mem::swap(&mut low, &mut high);
        }
        let first = open(dirs[0].path(), low.clone());
        let second = open(dirs[1].path(), high.clone());
        write(
            &first,
            "tools/run.sh",
            "#!/bin/sh\necho not read by anyone\n",
        );
        write(&second, "tools/run.sh", "#!/bin/sh\necho read\n");
        first.scan().unwrap();
        second.scan().unwrap();
        let key = SecretKey::generate();
        let [_, _, dir] = dirs;
        let c = open(dir.path(), key.clone());
        pull(&c, &first, |_| true);
        pull(&c, &second, |_| true);
        let unread = first.list()[0].hash.clone();
        let read = second.list()[0].hash.clone();
        (dir, key, c, unread, read)
    }

    fn runs(ws: &Workshop, version: u64) -> bool {
        is_exec(&std::fs::metadata(ws.version_file("tools/run.sh", version)).unwrap())
    }

    #[test]
    fn an_approval_is_for_one_content_not_for_a_version_number() {
        let (_dir, _key, c, unread, read) = conflicting_v1();
        let view = c.list().remove(0);
        assert_eq!((view.version, &view.hash), (1, &read));
        assert_eq!(
            view.versions[0].hash, unread,
            "the first v1 is the kept one"
        );

        let view = c.approve("tools/run.sh", Some(&read)).unwrap();
        assert!(view.trusted);
        assert!(is_exec(
            &std::fs::metadata(c.dir().join("tools/run.sh")).unwrap()
        ));
        assert!(!view.versions[0].trusted, "nobody approved that content");
        assert!(!runs(&c, 1));
    }

    #[test]
    fn earlier_approvals_carry_over_without_the_ones_nobody_gave() {
        // As 0.6.25 left it: the kept copy became executable by its number.
        let (dir, key, c, _unread, read) = conflicting_v1();
        c.approve("tools/run.sh", Some(&read)).unwrap();
        set_exec(&c.version_file("tools/run.sh", 1), true).unwrap();
        drop(c);
        std::fs::remove_file(dir.path().join("approved_versions.json")).unwrap();
        let c = open(dir.path(), key);
        assert!(!runs(&c, 1));
        assert!(c.list()[0].trusted);

        // An earlier version that was approved in its time stays approved.
        let (a_dir, b_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let a = open(a_dir.path(), SecretKey::generate());
        let b_key = SecretKey::generate();
        let b = open(b_dir.path(), b_key.clone());
        write(&a, "tools/run.sh", "#!/bin/sh\necho one\n");
        a.scan().unwrap();
        pull(&b, &a, |_| true);
        b.approve("tools/run.sh", None).unwrap();
        write(&a, "tools/run.sh", "#!/bin/sh\necho two, longer\n");
        a.scan().unwrap();
        pull(&b, &a, |_| true);
        drop(b);
        std::fs::remove_file(b_dir.path().join("approved_versions.json")).unwrap();
        let b = open(b_dir.path(), b_key);
        let view = b.list().remove(0);
        assert!(view.needs_approval, "v2 still waits");
        assert!(runs(&b, 1) && !runs(&b, 2));
        assert!(view.versions[1].trusted && !view.versions[0].trusted);
    }

    #[test]
    fn auto_approve_trusts_members_files() {
        let (a_dir, b_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (a_key, b_key) = (SecretKey::generate(), SecretKey::generate());
        let a = open(a_dir.path(), a_key.clone());
        let b = open(b_dir.path(), b_key.clone());
        let members = |id: &MachineId| *id == a_key.public() || *id == b_key.public();

        write(&a, "tools/one.sh", "#!/bin/sh\necho one\n");
        a.scan().unwrap();
        pull(&b, &a, members);
        assert!(b.list()[0].needs_approval);
        // Turning it on approves what waits...
        b.set_auto_approve(true);
        assert!(b.list().iter().all(|e| !e.needs_approval));
        assert!(is_exec(
            &std::fs::metadata(b.dir().join("tools/one.sh")).unwrap()
        ));
        // ...and what comes later.
        write(&a, "tools/two.sh", "#!/bin/sh\necho two\n");
        a.scan().unwrap();
        pull(&b, &a, members);
        assert!(is_exec(
            &std::fs::metadata(b.dir().join("tools/two.sh")).unwrap()
        ));
        assert!(is_exec(
            &std::fs::metadata(b.version_file("tools/two.sh", 1)).unwrap()
        ));
        // Still approved after turning it off.
        b.set_auto_approve(false);
        assert!(b.list().iter().all(|e| !e.needs_approval));
    }

    #[test]
    fn version_file_names() {
        assert_eq!(version_file_name("tools/run.sh", 3), "tools/run@v3.sh");
        assert_eq!(version_file_name("README", 1), "README@v1");
        assert_eq!(version_file_name("a/b/x.tar.gz", 2), "a/b/x.tar@v2.gz");
    }

    #[test]
    fn rejects_bad_paths() {
        for p in ["../x", "/etc/passwd", "a/../b", ".git/config", "a//b", ""] {
            assert!(validate_path(p).is_err(), "{p}");
        }
        validate_path("tools/run.sh").unwrap();
    }
}
