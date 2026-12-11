//! Mounting another machine's project as a local folder (macOS).
//!
//! Each mount is a small NFSv3 server on `127.0.0.1:<random port>` whose
//! file system ([`RemoteFs`]) forwards every operation to the owning machine
//! ([`FsTransport`], see [`super::fs`]); macOS mounts it with `mount_nfs` as
//! the user: no kernel extension, no administrator rights. The mount is
//! `soft`, so when the other machine is unreachable programs get an error
//! instead of hanging.
//!
//! Finder metadata (`._*` AppleDouble files, `.DS_Store`) stays on this
//! machine, in memory, so mounting a repository never litters it.

use std::{
    collections::{BTreeMap, HashMap},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail};
use async_trait::async_trait;
use nfsserve::{
    nfs::{
        fattr3, fileid3, filename3, ftype3, nfs_fh3, nfspath3, nfsstat3, nfstime3, sattr3,
        set_atime, set_mode3, set_mtime, set_size3, specdata3,
    },
    tcp::{NFSTcp, NFSTcpListener},
    vfs::{DirEntry, NFSFileSystem, ReadDirResult, VFSCapabilities},
};
use serde::{Deserialize, Serialize};
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};

use super::fs::{FsAttr, FsKind, FsOp, FsReply, FsTime, MAX_IO};
use crate::{
    MachineId,
    util::{read_json, write_json},
};

/// How long attributes and directory listings are reused.
const ATTR_TTL: Duration = Duration::from_secs(1);
const DIR_TTL: Duration = Duration::from_secs(2);
/// Upper bound for one remote file operation.
const OP_TIMEOUT: Duration = Duration::from_secs(20);
/// `mount_nfs` options: soft so a missing peer returns errors, local locks
/// so programs using `flock`/`fcntl` (SQLite, editors) work.
const MOUNT_OPTIONS: &str = "vers=3,tcp,locallocks,soft,intr,timeo=100,retrans=3,\
rsize=1048576,wsize=1048576,readahead=16,actimeo=1,nobrowse";

/// Sends one file operation to the machine that owns the project.
#[async_trait]
pub trait FsTransport: Send + Sync + 'static {
    async fn call(&self, op: FsOp, data: Vec<u8>) -> Result<(FsReply, Vec<u8>)>;
}

// ───────────────────────────── the file system ─────────────────────────────

const ROOT: fileid3 = 1;

#[derive(Default)]
struct Table {
    by_id: HashMap<fileid3, String>,
    by_path: HashMap<String, fileid3>,
    next: fileid3,
}

impl Table {
    fn new() -> Self {
        let mut table = Table {
            next: ROOT + 1,
            ..Default::default()
        };
        table.by_id.insert(ROOT, String::new());
        table.by_path.insert(String::new(), ROOT);
        table
    }

    fn id(&mut self, path: &str) -> fileid3 {
        if let Some(id) = self.by_path.get(path) {
            return *id;
        }
        let id = self.next;
        self.next += 1;
        self.by_id.insert(id, path.to_string());
        self.by_path.insert(path.to_string(), id);
        id
    }

    fn path(&self, id: fileid3) -> Option<String> {
        self.by_id.get(&id).cloned()
    }

    /// Re-key `from` and everything below it to `to`.
    fn rename(&mut self, from: &str, to: &str) {
        self.forget(to);
        let moved: Vec<(String, fileid3)> = self
            .by_path
            .iter()
            .filter(|(p, _)| is_within(p, from))
            .map(|(p, id)| (p.clone(), *id))
            .collect();
        for (old, id) in moved {
            let new = format!("{to}{}", &old[from.len()..]);
            self.by_path.remove(&old);
            self.by_path.insert(new.clone(), id);
            self.by_id.insert(id, new);
        }
    }

    /// Drop `path` and everything below it.
    fn forget(&mut self, path: &str) {
        let gone: Vec<(String, fileid3)> = self
            .by_path
            .iter()
            .filter(|(p, _)| is_within(p, path))
            .map(|(p, id)| (p.clone(), *id))
            .collect();
        for (p, id) in gone {
            self.by_path.remove(&p);
            self.by_id.remove(&id);
        }
    }
}

fn is_within(path: &str, prefix: &str) -> bool {
    path == prefix
        || (path.len() > prefix.len()
            && path.starts_with(prefix)
            && path.as_bytes()[prefix.len()] == b'/')
}

fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_string()
    } else {
        format!("{dir}/{name}")
    }
}

fn parent_of(path: &str) -> &str {
    path.rsplit_once('/').map(|(p, _)| p).unwrap_or("")
}

/// Finder metadata kept on this machine only.
fn is_local_only(name: &str) -> bool {
    name.starts_with("._") || name == ".DS_Store"
}

struct LocalFile {
    data: Vec<u8>,
    mode: u32,
    mtime: FsTime,
}

/// A directory's entries with their attributes.
type Listing = Vec<(String, FsAttr)>;

/// The file system behind one mount.
pub struct RemoteFs {
    transport: Arc<dyn FsTransport>,
    read_only: bool,
    uid: u32,
    gid: u32,
    table: Mutex<Table>,
    attrs: Mutex<HashMap<fileid3, (Instant, FsAttr)>>,
    dirs: Mutex<HashMap<fileid3, (Instant, Listing)>>,
    local: Mutex<HashMap<String, LocalFile>>,
    /// Part of every file handle. The server listens on a loopback port any
    /// program of any user of this Mac can connect to, and NFS has no login:
    /// what protects the files is that handles can't be guessed, and that the
    /// first one is handed out only while Agonso itself is mounting.
    handle_secret: [u8; 16],
    /// Set once the mount is done: no more first handles after that.
    mounted: Arc<std::sync::atomic::AtomicBool>,
}

impl RemoteFs {
    /// The switch that stops the server from handing out its root handle.
    pub fn mount_gate(&self) -> Arc<std::sync::atomic::AtomicBool> {
        self.mounted.clone()
    }

    pub fn new(transport: Arc<dyn FsTransport>, read_only: bool) -> Self {
        // SAFETY: getuid/getgid have no preconditions.
        let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
        Self {
            transport,
            read_only,
            uid,
            gid,
            table: Mutex::new(Table::new()),
            attrs: Mutex::new(HashMap::new()),
            dirs: Mutex::new(HashMap::new()),
            local: Mutex::new(HashMap::new()),
            handle_secret: rand::random(),
            mounted: Arc::default(),
        }
    }

    async fn call(&self, op: FsOp, data: Vec<u8>) -> Result<(FsReply, Vec<u8>), nfsstat3> {
        let reply = tokio::time::timeout(OP_TIMEOUT, self.transport.call(op, data)).await;
        match reply {
            Ok(Ok((FsReply::Error { errno, message }, _))) => {
                debug!("remote file operation failed: {message}");
                Err(status_for_errno(errno))
            }
            Ok(Ok(ok)) => Ok(ok),
            Ok(Err(err)) => {
                debug!("remote file operation failed: {err:#}");
                Err(nfsstat3::NFS3ERR_IO)
            }
            Err(_) => Err(nfsstat3::NFS3ERR_IO),
        }
    }

    async fn attr_call(&self, op: FsOp, data: Vec<u8>) -> Result<FsAttr, nfsstat3> {
        match self.call(op, data).await? {
            (FsReply::Attr { attr }, _) => Ok(attr),
            _ => Err(nfsstat3::NFS3ERR_SERVERFAULT),
        }
    }

    fn path(&self, id: fileid3) -> Result<String, nfsstat3> {
        self.table
            .lock()
            .unwrap()
            .path(id)
            .ok_or(nfsstat3::NFS3ERR_STALE)
    }

    fn id(&self, path: &str) -> fileid3 {
        self.table.lock().unwrap().id(path)
    }

    fn remember(&self, id: fileid3, attr: FsAttr) {
        self.attrs
            .lock()
            .unwrap()
            .insert(id, (Instant::now(), attr));
    }

    fn invalidate_dir(&self, dir: &str) {
        let id = self.table.lock().unwrap().by_path.get(dir).copied();
        if let Some(id) = id {
            self.dirs.lock().unwrap().remove(&id);
            self.attrs.lock().unwrap().remove(&id);
        }
    }

    fn fattr(&self, id: fileid3, attr: &FsAttr) -> fattr3 {
        fattr3 {
            ftype: match attr.file_type {
                FsKind::Dir => ftype3::NF3DIR,
                FsKind::Symlink => ftype3::NF3LNK,
                FsKind::File | FsKind::Other => ftype3::NF3REG,
            },
            mode: if self.read_only {
                attr.mode & !0o222
            } else {
                attr.mode
            },
            nlink: attr.nlink.max(1),
            uid: self.uid,
            gid: self.gid,
            size: attr.size,
            used: attr.size,
            rdev: specdata3::default(),
            fsid: 1,
            fileid: id,
            atime: nfs_time(attr.atime),
            mtime: nfs_time(attr.mtime),
            ctime: nfs_time(attr.ctime),
        }
    }

    fn local_attr(&self, id: fileid3, file: &LocalFile) -> fattr3 {
        let attr = FsAttr {
            file_type: FsKind::File,
            size: file.data.len() as u64,
            mode: file.mode,
            nlink: 1,
            ino: id,
            atime: file.mtime,
            mtime: file.mtime,
            ctime: file.mtime,
        };
        self.fattr(id, &attr)
    }

    fn local_name(path: &str) -> bool {
        is_local_only(path.rsplit('/').next().unwrap_or(path))
    }

    async fn listing(&self, dirid: fileid3, fresh: bool) -> Result<Listing, nfsstat3> {
        if !fresh
            && let Some((at, entries)) = self.dirs.lock().unwrap().get(&dirid)
            && at.elapsed() < DIR_TTL
        {
            return Ok(entries.clone());
        }
        let path = self.path(dirid)?;
        let entries = match self
            .call(FsOp::List { path: path.clone() }, Vec::new())
            .await?
        {
            (FsReply::Entries { entries }, _) => entries,
            _ => return Err(nfsstat3::NFS3ERR_SERVERFAULT),
        };
        let entries: Vec<(String, FsAttr)> = entries
            .into_iter()
            .filter(|e| !is_local_only(&e.name))
            .map(|e| (e.name, e.attr))
            .collect();
        for (name, attr) in &entries {
            let id = self.id(&join(&path, name));
            self.remember(id, *attr);
        }
        self.dirs
            .lock()
            .unwrap()
            .insert(dirid, (Instant::now(), entries.clone()));
        Ok(entries)
    }

    fn new_local(&self, path: &str, mode: u32) -> (fileid3, fattr3) {
        let file = LocalFile {
            data: Vec::new(),
            mode: mode & 0o7777,
            mtime: now_time(),
        };
        let id = self.id(path);
        let attr = self.local_attr(id, &file);
        self.local.lock().unwrap().insert(path.to_string(), file);
        (id, attr)
    }
}

#[async_trait]
impl NFSFileSystem for RemoteFs {
    fn capabilities(&self) -> VFSCapabilities {
        if self.read_only {
            VFSCapabilities::ReadOnly
        } else {
            VFSCapabilities::ReadWrite
        }
    }

    fn root_dir(&self) -> fileid3 {
        ROOT
    }

    fn id_to_fh(&self, id: fileid3) -> nfs_fh3 {
        let mut data = self.handle_secret.to_vec();
        data.extend_from_slice(&id.to_le_bytes());
        nfs_fh3 { data }
    }

    fn fh_to_id(&self, handle: &nfs_fh3) -> Result<fileid3, nfsstat3> {
        match handle.data.split_at_checked(16) {
            Some((secret, id)) if secret == self.handle_secret && id.len() == 8 => {
                Ok(u64::from_le_bytes(id.try_into().expect("8 bytes")))
            }
            // Also what the kernel holds from before a restart: it asks again.
            _ => Err(nfsstat3::NFS3ERR_STALE),
        }
    }

    /// Asked by the mount protocol only, for the folder to mount.
    async fn path_to_id(&self, path: &[u8]) -> Result<fileid3, nfsstat3> {
        if self.mounted.load(std::sync::atomic::Ordering::SeqCst) {
            return Err(nfsstat3::NFS3ERR_ACCES);
        }
        if path.iter().all(|b| *b == b'/') {
            Ok(ROOT)
        } else {
            Err(nfsstat3::NFS3ERR_NOENT)
        }
    }

    async fn lookup(&self, dirid: fileid3, filename: &filename3) -> Result<fileid3, nfsstat3> {
        let dir = self.path(dirid)?;
        let name = String::from_utf8_lossy(filename).to_string();
        match name.as_str() {
            "." => return Ok(dirid),
            ".." => return Ok(self.id(parent_of(&dir))),
            _ => {}
        }
        let path = join(&dir, &name);
        if is_local_only(&name) {
            return if self.local.lock().unwrap().contains_key(&path) {
                Ok(self.id(&path))
            } else {
                Err(nfsstat3::NFS3ERR_NOENT)
            };
        }
        let cached = self
            .dirs
            .lock()
            .unwrap()
            .get(&dirid)
            .filter(|(at, _)| at.elapsed() < DIR_TTL)
            .map(|(_, entries)| entries.iter().any(|(n, _)| *n == name));
        match cached {
            Some(true) => return Ok(self.id(&path)),
            Some(false) => return Err(nfsstat3::NFS3ERR_NOENT),
            None => {}
        }
        let attr = self
            .attr_call(FsOp::Stat { path: path.clone() }, Vec::new())
            .await?;
        let id = self.id(&path);
        self.remember(id, attr);
        Ok(id)
    }

    async fn getattr(&self, id: fileid3) -> Result<fattr3, nfsstat3> {
        let path = self.path(id)?;
        if Self::local_name(&path) {
            let local = self.local.lock().unwrap();
            let file = local.get(&path).ok_or(nfsstat3::NFS3ERR_NOENT)?;
            return Ok(self.local_attr(id, file));
        }
        if let Some((at, attr)) = self.attrs.lock().unwrap().get(&id)
            && at.elapsed() < ATTR_TTL
        {
            return Ok(self.fattr(id, attr));
        }
        let attr = self.attr_call(FsOp::Stat { path }, Vec::new()).await?;
        self.remember(id, attr);
        Ok(self.fattr(id, &attr))
    }

    async fn setattr(&self, id: fileid3, setattr: sattr3) -> Result<fattr3, nfsstat3> {
        let path = self.path(id)?;
        let time = |t: Option<nfstime3>| {
            t.map(|t| FsTime {
                secs: t.seconds as i64,
                nanos: t.nseconds,
            })
        };
        let mode = match setattr.mode {
            set_mode3::mode(m) => Some(m),
            set_mode3::Void => None,
        };
        let size = match setattr.size {
            set_size3::size(s) => Some(s),
            set_size3::Void => None,
        };
        let atime = match setattr.atime {
            set_atime::SET_TO_CLIENT_TIME(t) => time(Some(t)),
            set_atime::SET_TO_SERVER_TIME => Some(now_time()),
            set_atime::DONT_CHANGE => None,
        };
        let mtime = match setattr.mtime {
            set_mtime::SET_TO_CLIENT_TIME(t) => time(Some(t)),
            set_mtime::SET_TO_SERVER_TIME => Some(now_time()),
            set_mtime::DONT_CHANGE => None,
        };
        if Self::local_name(&path) {
            let mut local = self.local.lock().unwrap();
            let file = local.get_mut(&path).ok_or(nfsstat3::NFS3ERR_NOENT)?;
            if let Some(mode) = mode {
                file.mode = mode & 0o7777;
            }
            if let Some(size) = size {
                file.data.resize(size as usize, 0);
            }
            if let Some(mtime) = mtime {
                file.mtime = mtime;
            }
            return Ok(self.local_attr(id, file));
        }
        let attr = self
            .attr_call(
                FsOp::SetAttr {
                    path,
                    mode,
                    size,
                    atime,
                    mtime,
                },
                Vec::new(),
            )
            .await?;
        self.remember(id, attr);
        Ok(self.fattr(id, &attr))
    }

    async fn read(
        &self,
        id: fileid3,
        offset: u64,
        count: u32,
    ) -> Result<(Vec<u8>, bool), nfsstat3> {
        let path = self.path(id)?;
        if Self::local_name(&path) {
            let local = self.local.lock().unwrap();
            let file = local.get(&path).ok_or(nfsstat3::NFS3ERR_NOENT)?;
            let start = (offset as usize).min(file.data.len());
            let end = (start + count as usize).min(file.data.len());
            return Ok((file.data[start..end].to_vec(), end == file.data.len()));
        }
        let (reply, data) = self
            .call(
                FsOp::Read {
                    path,
                    offset,
                    len: count.min(MAX_IO),
                },
                Vec::new(),
            )
            .await?;
        match reply {
            FsReply::Data { eof, .. } => Ok((data, eof)),
            _ => Err(nfsstat3::NFS3ERR_SERVERFAULT),
        }
    }

    async fn write(&self, id: fileid3, offset: u64, data: &[u8]) -> Result<fattr3, nfsstat3> {
        let path = self.path(id)?;
        if Self::local_name(&path) {
            let mut local = self.local.lock().unwrap();
            let file = local.get_mut(&path).ok_or(nfsstat3::NFS3ERR_NOENT)?;
            let end = offset as usize + data.len();
            if file.data.len() < end {
                file.data.resize(end, 0);
            }
            file.data[offset as usize..end].copy_from_slice(data);
            file.mtime = now_time();
            return Ok(self.local_attr(id, file));
        }
        let mut attr = None;
        for (index, chunk) in data.chunks(MAX_IO as usize).enumerate() {
            let at = offset + (index * MAX_IO as usize) as u64;
            attr = Some(
                self.attr_call(
                    FsOp::Write {
                        path: path.clone(),
                        offset: at,
                        len: chunk.len() as u32,
                    },
                    chunk.to_vec(),
                )
                .await?,
            );
        }
        let attr = match attr {
            Some(attr) => attr,
            None => self.attr_call(FsOp::Stat { path }, Vec::new()).await?,
        };
        self.remember(id, attr);
        Ok(self.fattr(id, &attr))
    }

    async fn create(
        &self,
        dirid: fileid3,
        filename: &filename3,
        attr: sattr3,
    ) -> Result<(fileid3, fattr3), nfsstat3> {
        let dir = self.path(dirid)?;
        let name = String::from_utf8_lossy(filename).to_string();
        let path = join(&dir, &name);
        let mode = match attr.mode {
            set_mode3::mode(m) => m,
            set_mode3::Void => 0o644,
        };
        if is_local_only(&name) {
            return Ok(self.new_local(&path, mode));
        }
        let mut created = self
            .attr_call(
                FsOp::Create {
                    path: path.clone(),
                    mode,
                    exclusive: false,
                },
                Vec::new(),
            )
            .await?;
        if let set_size3::size(size) = attr.size {
            created = self
                .attr_call(
                    FsOp::SetAttr {
                        path: path.clone(),
                        mode: None,
                        size: Some(size),
                        atime: None,
                        mtime: None,
                    },
                    Vec::new(),
                )
                .await?;
        }
        self.invalidate_dir(&dir);
        let id = self.id(&path);
        self.remember(id, created);
        Ok((id, self.fattr(id, &created)))
    }

    async fn create_exclusive(
        &self,
        dirid: fileid3,
        filename: &filename3,
    ) -> Result<fileid3, nfsstat3> {
        let dir = self.path(dirid)?;
        let name = String::from_utf8_lossy(filename).to_string();
        let path = join(&dir, &name);
        if is_local_only(&name) {
            if self.local.lock().unwrap().contains_key(&path) {
                return Err(nfsstat3::NFS3ERR_EXIST);
            }
            return Ok(self.new_local(&path, 0o644).0);
        }
        let attr = self
            .attr_call(
                FsOp::Create {
                    path: path.clone(),
                    mode: 0o644,
                    exclusive: true,
                },
                Vec::new(),
            )
            .await?;
        self.invalidate_dir(&dir);
        let id = self.id(&path);
        self.remember(id, attr);
        Ok(id)
    }

    async fn mkdir(
        &self,
        dirid: fileid3,
        dirname: &filename3,
    ) -> Result<(fileid3, fattr3), nfsstat3> {
        let dir = self.path(dirid)?;
        let path = join(&dir, &String::from_utf8_lossy(dirname));
        let attr = self
            .attr_call(
                FsOp::Mkdir {
                    path: path.clone(),
                    mode: 0o755,
                },
                Vec::new(),
            )
            .await?;
        self.invalidate_dir(&dir);
        let id = self.id(&path);
        self.remember(id, attr);
        Ok((id, self.fattr(id, &attr)))
    }

    async fn remove(&self, dirid: fileid3, filename: &filename3) -> Result<(), nfsstat3> {
        let dir = self.path(dirid)?;
        let name = String::from_utf8_lossy(filename).to_string();
        let path = join(&dir, &name);
        if is_local_only(&name) {
            self.local.lock().unwrap().remove(&path);
            self.table.lock().unwrap().forget(&path);
            return Ok(());
        }
        // NFS uses one call for files and directories.
        let removed = self
            .call(FsOp::Remove { path: path.clone() }, Vec::new())
            .await;
        match removed {
            Err(nfsstat3::NFS3ERR_ISDIR) | Err(nfsstat3::NFS3ERR_PERM) => {
                self.call(FsOp::Rmdir { path: path.clone() }, Vec::new())
                    .await?;
            }
            other => {
                other?;
            }
        }
        self.invalidate_dir(&dir);
        let id = self.table.lock().unwrap().by_path.get(&path).copied();
        if let Some(id) = id {
            self.attrs.lock().unwrap().remove(&id);
            self.dirs.lock().unwrap().remove(&id);
        }
        self.table.lock().unwrap().forget(&path);
        Ok(())
    }

    async fn rename(
        &self,
        from_dirid: fileid3,
        from_filename: &filename3,
        to_dirid: fileid3,
        to_filename: &filename3,
    ) -> Result<(), nfsstat3> {
        let from_dir = self.path(from_dirid)?;
        let to_dir = self.path(to_dirid)?;
        let from_name = String::from_utf8_lossy(from_filename).to_string();
        let to_name = String::from_utf8_lossy(to_filename).to_string();
        let from = join(&from_dir, &from_name);
        let to = join(&to_dir, &to_name);
        match (is_local_only(&from_name), is_local_only(&to_name)) {
            (true, true) => {
                let mut local = self.local.lock().unwrap();
                let file = local.remove(&from).ok_or(nfsstat3::NFS3ERR_NOENT)?;
                local.insert(to.clone(), file);
            }
            (false, false) => {
                self.call(
                    FsOp::Rename {
                        from: from.clone(),
                        to: to.clone(),
                    },
                    Vec::new(),
                )
                .await?;
                // Local metadata of a renamed directory moves along.
                let mut local = self.local.lock().unwrap();
                let moved: Vec<String> = local
                    .keys()
                    .filter(|p| is_within(p, &from))
                    .cloned()
                    .collect();
                for old in moved {
                    if let Some(file) = local.remove(&old) {
                        local.insert(format!("{to}{}", &old[from.len()..]), file);
                    }
                }
            }
            _ => return Err(nfsstat3::NFS3ERR_ACCES),
        }
        self.invalidate_dir(&from_dir);
        self.invalidate_dir(&to_dir);
        self.attrs.lock().unwrap().clear();
        self.table.lock().unwrap().rename(&from, &to);
        Ok(())
    }

    async fn readdir(
        &self,
        dirid: fileid3,
        start_after: fileid3,
        max_entries: usize,
    ) -> Result<ReadDirResult, nfsstat3> {
        let dir = self.path(dirid)?;
        let listing = self.listing(dirid, start_after == 0).await?;
        let mut entries = Vec::new();
        let mut started = start_after == 0;
        let mut end = true;
        for (name, attr) in &listing {
            let id = self.id(&join(&dir, name));
            if !started {
                started = id == start_after;
                continue;
            }
            if entries.len() >= max_entries {
                end = false;
                break;
            }
            entries.push(DirEntry {
                fileid: id,
                name: name.as_bytes().to_vec().into(),
                attr: self.fattr(id, attr),
            });
        }
        Ok(ReadDirResult { entries, end })
    }

    async fn symlink(
        &self,
        dirid: fileid3,
        linkname: &filename3,
        symlink: &nfspath3,
        _attr: &sattr3,
    ) -> Result<(fileid3, fattr3), nfsstat3> {
        let dir = self.path(dirid)?;
        let path = join(&dir, &String::from_utf8_lossy(linkname));
        let attr = self
            .attr_call(
                FsOp::Symlink {
                    path: path.clone(),
                    target: String::from_utf8_lossy(symlink).to_string(),
                },
                Vec::new(),
            )
            .await?;
        self.invalidate_dir(&dir);
        let id = self.id(&path);
        self.remember(id, attr);
        Ok((id, self.fattr(id, &attr)))
    }

    async fn readlink(&self, id: fileid3) -> Result<nfspath3, nfsstat3> {
        let path = self.path(id)?;
        match self.call(FsOp::ReadLink { path }, Vec::new()).await? {
            (FsReply::Link { target }, _) => Ok(target.into_bytes().into()),
            _ => Err(nfsstat3::NFS3ERR_SERVERFAULT),
        }
    }
}

fn nfs_time(t: FsTime) -> nfstime3 {
    nfstime3 {
        seconds: t.secs.clamp(0, u32::MAX as i64) as u32,
        nseconds: t.nanos,
    }
}

fn now_time() -> FsTime {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    FsTime {
        secs: now.as_secs() as i64,
        nanos: now.subsec_nanos(),
    }
}

fn status_for_errno(errno: i32) -> nfsstat3 {
    match errno {
        1 => nfsstat3::NFS3ERR_PERM,
        2 => nfsstat3::NFS3ERR_NOENT,
        13 => nfsstat3::NFS3ERR_ACCES,
        17 => nfsstat3::NFS3ERR_EXIST,
        18 => nfsstat3::NFS3ERR_XDEV,
        20 => nfsstat3::NFS3ERR_NOTDIR,
        21 => nfsstat3::NFS3ERR_ISDIR,
        22 => nfsstat3::NFS3ERR_INVAL,
        27 => nfsstat3::NFS3ERR_FBIG,
        28 => nfsstat3::NFS3ERR_NOSPC,
        30 => nfsstat3::NFS3ERR_ROFS,
        31 => nfsstat3::NFS3ERR_MLINK,
        36 | 63 => nfsstat3::NFS3ERR_NAMETOOLONG,
        39 | 66 => nfsstat3::NFS3ERR_NOTEMPTY,
        69 | 122 => nfsstat3::NFS3ERR_DQUOT,
        70 | 116 => nfsstat3::NFS3ERR_STALE,
        _ => nfsstat3::NFS3ERR_IO,
    }
}

// ───────────────────────────── mounts ─────────────────────────────

/// A mounted remote project (persisted, restored at start).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MountSpec {
    pub machine: MachineId,
    pub project: String,
    /// Local folder the project appears at.
    pub mount_point: String,
    #[serde(default)]
    pub read_only: bool,
    /// Mounted automatically (unmounted again when the project goes away).
    #[serde(default)]
    pub auto: bool,
}

impl MountSpec {
    pub fn key(&self) -> String {
        format!("{}/{}", self.machine, self.project)
    }
}

struct Active {
    spec: MountSpec,
    server: JoinHandle<()>,
}

/// Remote projects mounted on this machine.
#[derive(Clone)]
pub struct MountManager {
    /// `~/Agonso/Mounts`
    root: PathBuf,
    state: PathBuf,
    active: Arc<tokio::sync::Mutex<BTreeMap<String, Active>>>,
}

/// A mount point must be `<root>/<machine>/<project>`: below the root by
/// plain name components only. `Path::starts_with` alone is lexical, so
/// `<root>/x/../../.config/git` would pass it.
fn check_mount_point(root: &Path, point: &Path) -> Result<()> {
    use std::path::Component;
    let rel = point
        .strip_prefix(root)
        .map_err(|_| anyhow!("mount points live under {}", root.display()))?;
    let parts: Vec<Component> = rel.components().collect();
    let plain = parts.iter().all(|c| match c {
        Component::Normal(name) => !name.to_string_lossy().starts_with('.'),
        _ => false,
    });
    if parts.len() != 2 || !plain {
        bail!(
            "{} is not a mount point under {}",
            point.display(),
            root.display()
        );
    }
    Ok(())
}

impl MountManager {
    pub fn new(root: PathBuf, state: PathBuf) -> Self {
        Self {
            root,
            state,
            active: Arc::new(tokio::sync::Mutex::new(BTreeMap::new())),
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    fn excluded_path(&self) -> PathBuf {
        self.state.with_file_name("mounts-excluded.json")
    }

    fn excluded(&self) -> std::collections::BTreeSet<String> {
        read_json(&self.excluded_path())
            .ok()
            .flatten()
            .unwrap_or_default()
    }

    /// The user unmounted it: don't mount it automatically again.
    pub fn exclude(&self, key: &str) {
        let mut set = self.excluded();
        if set.insert(key.to_string())
            && let Err(err) = write_json(&self.excluded_path(), &set)
        {
            warn!("could not save mount exclusions: {err:#}");
        }
    }

    /// The user mounted it again: automatic mounting may resume.
    pub fn include(&self, key: &str) {
        let mut set = self.excluded();
        if set.remove(key)
            && let Err(err) = write_json(&self.excluded_path(), &set)
        {
            warn!("could not save mount exclusions: {err:#}");
        }
    }

    pub fn is_excluded(&self, key: &str) -> bool {
        self.excluded().contains(key)
    }

    /// Mounts saved by the previous run.
    pub fn saved(&self) -> Vec<MountSpec> {
        read_json(&self.state).ok().flatten().unwrap_or_default()
    }

    pub async fn list(&self) -> Vec<MountSpec> {
        self.active
            .lock()
            .await
            .values()
            .map(|a| a.spec.clone())
            .collect()
    }

    pub async fn get(&self, machine: &MachineId, project: &str) -> Option<MountSpec> {
        self.active
            .lock()
            .await
            .values()
            .find(|a| a.spec.machine == *machine && a.spec.project == project)
            .map(|a| a.spec.clone())
    }

    /// Mount `spec` using `transport` for file operations.
    pub async fn mount(
        &self,
        spec: MountSpec,
        transport: Arc<dyn FsTransport>,
    ) -> Result<MountSpec> {
        let mut active = self.active.lock().await;
        if let Some(existing) = active.get(&spec.key()) {
            return Ok(existing.spec.clone());
        }
        let point = PathBuf::from(&spec.mount_point);
        check_mount_point(&self.root, &point)?;
        unmount_path(&point).await; // a leftover from a crash
        std::fs::create_dir_all(&point).with_context(|| format!("creating {}", point.display()))?;
        // Again after creating it: a symlink on the way must not lead outside.
        let resolved = std::fs::canonicalize(&point)?;
        let root = std::fs::canonicalize(&self.root)?;
        if !resolved.starts_with(&root) {
            bail!("mount points live under {}", self.root.display());
        }
        if std::fs::read_dir(&point)?.next().is_some() {
            bail!("{} is not empty", point.display());
        }

        let fs = RemoteFs::new(transport, spec.read_only);
        let mount_gate = fs.mount_gate();
        let listener = NFSTcpListener::bind("127.0.0.1:0", fs)
            .await
            .context("starting the local file server")?;
        let port = listener.get_listen_port();
        let server = tokio::spawn(async move {
            if let Err(err) = listener.handle_forever().await {
                warn!("file server on port {port} stopped: {err}");
            }
        });

        let mut options = format!("{MOUNT_OPTIONS},port={port},mountport={port}");
        if spec.read_only {
            options.push_str(",rdonly");
        }
        let output = tokio::time::timeout(
            Duration::from_secs(30),
            tokio::process::Command::new("/sbin/mount_nfs")
                .args(["-o", &options, "localhost:/"])
                .arg(&point)
                .output(),
        )
        .await;
        let failure = match output {
            Ok(Ok(out)) if out.status.success() => None,
            Ok(Ok(out)) => Some(String::from_utf8_lossy(&out.stderr).trim().to_string()),
            Ok(Err(err)) => Some(err.to_string()),
            Err(_) => Some("mount_nfs timed out".into()),
        };
        // Mounted (or not): nobody else gets a first handle from this server.
        mount_gate.store(true, std::sync::atomic::Ordering::SeqCst);
        if let Some(reason) = failure {
            server.abort();
            let _ = std::fs::remove_dir(&point);
            bail!("could not mount {}: {reason}", point.display());
        }
        info!("mounted {} at {}", spec.key(), point.display());
        active.insert(
            spec.key(),
            Active {
                spec: spec.clone(),
                server,
            },
        );
        self.save(&active);
        Ok(spec)
    }

    /// Unmount and forget a mount.
    pub async fn unmount(&self, machine: &MachineId, project: &str) -> Result<bool> {
        let mut active = self.active.lock().await;
        let key = format!("{machine}/{project}");
        let Some(mount) = active.remove(&key) else {
            return Ok(false);
        };
        let point = PathBuf::from(&mount.spec.mount_point);
        let unmounted = unmount_path(&point).await;
        mount.server.abort();
        self.save(&active);
        if !unmounted {
            bail!(
                "{} is busy; close programs using it and try again",
                point.display()
            );
        }
        remove_empty_dirs(&point, &self.root);
        Ok(true)
    }

    /// Unmount everything but keep the list for the next start.
    pub async fn shutdown(&self) {
        let mut active = self.active.lock().await;
        for (_, mount) in std::mem::take(&mut *active) {
            let point = PathBuf::from(&mount.spec.mount_point);
            unmount_path(&point).await;
            mount.server.abort();
            remove_empty_dirs(&point, &self.root);
        }
    }

    /// Unmount leftovers under the mounts folder (after a crash).
    pub async fn clean_stale(&self) {
        let Ok(out) = tokio::process::Command::new("/sbin/mount").output().await else {
            return;
        };
        let root = self.root.to_string_lossy().to_string();
        // `mount` prints resolved paths (/var → /private/var).
        let resolved = std::fs::canonicalize(&self.root)
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|_| root.clone());
        for line in String::from_utf8_lossy(&out.stdout).lines() {
            // "localhost:/ on /Users/me/Agonso/Mounts/studio/shop (nfs, ...)"
            let Some((_, rest)) = line.split_once(" on ") else {
                continue;
            };
            let Some((path, _)) = rest.rsplit_once(" (") else {
                continue;
            };
            if line.starts_with("localhost:")
                && (path.starts_with(&root) || path.starts_with(&resolved))
            {
                warn!("removing stale mount {path}");
                unmount_path(Path::new(path)).await;
            }
        }
    }

    fn save(&self, active: &BTreeMap<String, Active>) {
        let specs: Vec<&MountSpec> = active.values().map(|a| &a.spec).collect();
        if let Err(err) = write_json(&self.state, &specs) {
            warn!("could not save mounts: {err:#}");
        }
    }
}

/// Whether `path` is currently a mount point.
fn is_mounted(path: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    match (
        std::fs::metadata(path),
        path.parent().map(std::fs::metadata),
    ) {
        (Ok(me), Some(Ok(parent))) => me.dev() != parent.dev(),
        _ => false,
    }
}

/// Unmount `path`, forcing if needed. Returns whether it is unmounted now.
async fn unmount_path(path: &Path) -> bool {
    for args in [vec![], vec!["-f"]] {
        let status = tokio::process::Command::new("/sbin/umount")
            .args(&args)
            .arg(path)
            .output()
            .await;
        if matches!(status, Ok(ref out) if out.status.success()) {
            return true;
        }
    }
    // `umount` fails for paths that aren't mounted; that counts as done.
    !is_mounted(path)
}

/// Remove `path` and empty parents up to (not including) `root`.
fn remove_empty_dirs(path: &Path, root: &Path) {
    let mut current = Some(path);
    while let Some(dir) = current {
        if dir == root || !dir.starts_with(root) || std::fs::remove_dir(dir).is_err() {
            break;
        }
        current = dir.parent();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Serves operations from a local folder, as the remote daemon would.
    struct LocalTransport(PathBuf);

    #[async_trait]
    impl FsTransport for LocalTransport {
        async fn call(&self, op: FsOp, data: Vec<u8>) -> Result<(FsReply, Vec<u8>)> {
            Ok(super::super::fs::serve(&self.0, false, &op, &data))
        }
    }

    #[test]
    fn mount_points_are_two_plain_names_below_the_root() {
        let root = Path::new("/Users/me/Agonso/Mounts");
        assert!(check_mount_point(root, &root.join("studio").join("web")).is_ok());
        for bad in [
            root.join("studio").join("../../../.config/git"),
            root.join("studio"),
            root.join("studio").join("a").join("b"),
            root.join("studio").join(".ssh"),
            PathBuf::from("/Users/me/.config/git"),
        ] {
            assert!(check_mount_point(root, &bad).is_err(), "{}", bad.display());
        }
    }

    #[test]
    fn table_renames_subtrees() {
        let mut table = Table::new();
        let a = table.id("src");
        let b = table.id("src/lib.rs");
        let c = table.id("srcx");
        table.rename("src", "code");
        assert_eq!(table.path(a).unwrap(), "code");
        assert_eq!(table.path(b).unwrap(), "code/lib.rs");
        assert_eq!(table.path(c).unwrap(), "srcx");
        table.forget("code");
        assert!(table.path(b).is_none());
    }

    #[tokio::test]
    async fn remote_fs_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(dir.path()).unwrap();
        std::fs::write(root.join("a.txt"), "hello").unwrap();
        let fs = RemoteFs::new(Arc::new(LocalTransport(root.clone())), false);

        let id = fs.lookup(ROOT, &b"a.txt".to_vec().into()).await.unwrap();
        let (data, eof) = fs.read(id, 0, 100).await.unwrap();
        assert_eq!((data.as_slice(), eof), (&b"hello"[..], true));

        let (new, _) = fs
            .create(ROOT, &b"b.txt".to_vec().into(), sattr3::default())
            .await
            .unwrap();
        fs.write(new, 0, b"world").await.unwrap();
        assert_eq!(
            std::fs::read_to_string(root.join("b.txt")).unwrap(),
            "world"
        );

        // Finder metadata stays local.
        let (meta, _) = fs
            .create(ROOT, &b"._b.txt".to_vec().into(), sattr3::default())
            .await
            .unwrap();
        fs.write(meta, 0, b"xattr").await.unwrap();
        assert!(!root.join("._b.txt").exists());
        assert!(fs.lookup(ROOT, &b"._b.txt".to_vec().into()).await.is_ok());

        let (dir_id, _) = fs.mkdir(ROOT, &b"src".to_vec().into()).await.unwrap();
        fs.rename(
            ROOT,
            &b"b.txt".to_vec().into(),
            dir_id,
            &b"c.txt".to_vec().into(),
        )
        .await
        .unwrap();
        assert!(root.join("src/c.txt").exists());
        let listing = fs.readdir(ROOT, 0, 100).await.unwrap();
        let names: Vec<String> = listing
            .entries
            .iter()
            .map(|e| String::from_utf8_lossy(&e.name).to_string())
            .collect();
        assert_eq!(names, ["a.txt", "src"]);
        fs.remove(ROOT, &b"src".to_vec().into()).await.unwrap_err(); // not empty
        let c = fs.lookup(dir_id, &b"c.txt".to_vec().into()).await.unwrap();
        assert!(fs.getattr(c).await.is_ok());
        fs.remove(dir_id, &b"c.txt".to_vec().into()).await.unwrap();
        fs.remove(ROOT, &b"src".to_vec().into()).await.unwrap();
        assert!(!root.join("src").exists());
    }
}
