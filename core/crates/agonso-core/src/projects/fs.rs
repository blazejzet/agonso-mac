//! File operations on a shared project, as sent between peers.
//!
//! The client (a mount on another machine) sends one [`FsOp`] per stream,
//! inside `Request::Fs`. `Write` is followed by `len` raw bytes; the reply is
//! one [`FsReply`] frame, and `Data` is followed by `len` raw bytes.
//!
//! Paths are relative to the project folder, `/`-separated, without `.` or
//! `..`. [`serve`] confines every operation to the folder: it walks down from
//! the project folder one directory at a time without following symlinks,
//! and then works relative to the directory it has open (`openat` and
//! friends), never by path again. A symlink can't lead outside, also not one
//! put in place between a check and the operation. Symlinks themselves are
//! served as symlinks; the client's kernel resolves them on the client side.

use std::{
    ffi::CString,
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom, Write},
    os::fd::OwnedFd,
    path::Path,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use rustix::fs::{
    AtFlags, Dir, FileType, Mode, OFlags, fchmod, fstat, mkdirat, openat, readlinkat, renameat,
    statat, symlinkat, unlinkat,
};

use serde::{Deserialize, Serialize};

/// Largest read or write in one operation.
pub const MAX_IO: u32 = 1024 * 1024;

const EACCES: i32 = 13;
const EINVAL: i32 = 22;
const EROFS: i32 = 30;
const EIO: i32 = 5;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum FsOp {
    /// Attributes (of a symlink itself, not its target). → `Attr`
    Stat { path: String },
    /// Directory entries with attributes, sorted by name. → `Entries`
    List { path: String },
    /// → `Data`, then `len` bytes.
    Read { path: String, offset: u64, len: u32 },
    /// Followed by `len` bytes. → `Attr` (after the write)
    Write { path: String, offset: u64, len: u32 },
    /// Create a regular file; an existing one is kept unless `exclusive`. → `Attr`
    Create {
        path: String,
        mode: u32,
        exclusive: bool,
    },
    /// → `Attr`
    Mkdir { path: String, mode: u32 },
    /// Remove a file or symlink. → `Done`
    Remove { path: String },
    /// Remove an empty directory. → `Done`
    Rmdir { path: String },
    /// → `Done`
    Rename { from: String, to: String },
    /// → `Attr`
    SetAttr {
        path: String,
        #[serde(default)]
        mode: Option<u32>,
        #[serde(default)]
        size: Option<u64>,
        #[serde(default)]
        atime: Option<FsTime>,
        #[serde(default)]
        mtime: Option<FsTime>,
    },
    /// → `Attr`
    Symlink { path: String, target: String },
    /// → `Link`
    ReadLink { path: String },
}

impl FsOp {
    /// Whether the operation changes the project.
    pub fn writes(&self) -> bool {
        !matches!(
            self,
            FsOp::Stat { .. } | FsOp::List { .. } | FsOp::Read { .. } | FsOp::ReadLink { .. }
        )
    }

    /// Raw bytes that follow the request frame.
    pub fn payload_len(&self) -> u32 {
        match self {
            FsOp::Write { len, .. } => *len,
            _ => 0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FsKind {
    File,
    Dir,
    Symlink,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct FsTime {
    pub secs: i64,
    pub nanos: u32,
}

impl FsTime {
    fn to_system(self) -> SystemTime {
        if self.secs >= 0 {
            UNIX_EPOCH + Duration::new(self.secs as u64, self.nanos)
        } else {
            UNIX_EPOCH - Duration::from_secs(self.secs.unsigned_abs())
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FsAttr {
    #[serde(rename = "type")]
    pub file_type: FsKind,
    pub size: u64,
    /// Permission bits (`0o755`).
    pub mode: u32,
    pub nlink: u32,
    pub ino: u64,
    pub atime: FsTime,
    pub mtime: FsTime,
    pub ctime: FsTime,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FsEntry {
    pub name: String,
    pub attr: FsAttr,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "reply", rename_all = "snake_case")]
pub enum FsReply {
    Attr {
        attr: FsAttr,
    },
    Entries {
        entries: Vec<FsEntry>,
    },
    Data {
        len: u32,
        eof: bool,
    },
    Link {
        target: String,
    },
    Done,
    /// `errno` is a POSIX error number (`ENOENT` = 2, ...).
    Error {
        errno: i32,
        message: String,
    },
}

fn errno(code: i32, message: &str) -> io::Error {
    io::Error::new(
        io::Error::from_raw_os_error(code).kind(),
        ErrnoError(code, message.to_string()),
    )
}

/// Keeps the errno of synthesized errors.
#[derive(Debug)]
struct ErrnoError(i32, String);
impl std::fmt::Display for ErrnoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.1)
    }
}
impl std::error::Error for ErrnoError {}

fn errno_of(err: &io::Error) -> i32 {
    if let Some(code) = err.raw_os_error() {
        return code;
    }
    err.get_ref()
        .and_then(|e| e.downcast_ref::<ErrnoError>())
        .map(|e| e.0)
        .unwrap_or(EIO)
}

/// Run `op` on the project at `root` (canonical). Returns the reply and, for
/// reads, the data to send after it. Blocking: call from a blocking task.
pub fn serve(root: &Path, read_only: bool, op: &FsOp, data: &[u8]) -> (FsReply, Vec<u8>) {
    if read_only && op.writes() {
        return (
            FsReply::Error {
                errno: EROFS,
                message: "this project is shared read-only".into(),
            },
            Vec::new(),
        );
    }
    match run(root, op, data) {
        Ok(ok) => ok,
        Err(err) => (
            FsReply::Error {
                errno: errno_of(&err),
                message: err.to_string(),
            },
            Vec::new(),
        ),
    }
}

fn run(root: &Path, op: &FsOp, data: &[u8]) -> io::Result<(FsReply, Vec<u8>)> {
    let reply = match op {
        FsOp::Stat { path } => FsReply::Attr {
            attr: place(root, path)?.attr()?,
        },
        FsOp::List { path } => {
            let dir = place(root, path)?.open(OFlags::RDONLY | OFlags::DIRECTORY, Mode::empty())?;
            let mut entries = Vec::new();
            for entry in Dir::read_from(&dir)? {
                let entry = entry?;
                let name = entry.file_name();
                if name.to_bytes() == b"." || name.to_bytes() == b".." {
                    continue;
                }
                let Ok(stat) = statat(&dir, name, AtFlags::SYMLINK_NOFOLLOW) else {
                    continue; // vanished meanwhile
                };
                entries.push(FsEntry {
                    name: name.to_string_lossy().to_string(),
                    attr: attr(&stat),
                });
            }
            entries.sort_by(|a, b| a.name.cmp(&b.name));
            FsReply::Entries { entries }
        }
        FsOp::Read { path, offset, len } => {
            let mut file = File::from(place(root, path)?.open(OFlags::RDONLY, Mode::empty())?);
            let size = file.metadata()?.len();
            file.seek(SeekFrom::Start(*offset))?;
            let mut buf = Vec::with_capacity((*len).min(MAX_IO) as usize);
            file.take((*len).min(MAX_IO) as u64).read_to_end(&mut buf)?;
            let eof = offset + buf.len() as u64 >= size;
            return Ok((
                FsReply::Data {
                    len: buf.len() as u32,
                    eof,
                },
                buf,
            ));
        }
        FsOp::Write { path, offset, .. } => {
            let mut file = File::from(place(root, path)?.open(OFlags::WRONLY, Mode::empty())?);
            file.seek(SeekFrom::Start(*offset))?;
            file.write_all(data)?;
            FsReply::Attr {
                attr: attr(&fstat(&file)?),
            }
        }
        FsOp::Create {
            path,
            mode,
            exclusive,
        } => {
            let mut flags = OFlags::WRONLY | OFlags::CREATE;
            if *exclusive {
                flags |= OFlags::EXCL;
            }
            let file = place(root, path)?
                .child()?
                .open(flags, permissions(*mode))?;
            FsReply::Attr {
                attr: attr(&fstat(&file)?),
            }
        }
        FsOp::Mkdir { path, mode } => {
            let place = place(root, path)?.child()?;
            mkdirat(&place.dir, &place.name, permissions(*mode))?;
            // Exactly the asked mode, whatever this process's umask is.
            let dir = place.open(OFlags::RDONLY | OFlags::DIRECTORY, Mode::empty())?;
            fchmod(&dir, permissions(*mode))?;
            FsReply::Attr {
                attr: attr(&fstat(&dir)?),
            }
        }
        FsOp::Remove { path } => {
            let place = place(root, path)?.child()?;
            if place.attr()?.file_type == FsKind::Dir {
                return Err(errno(21, "is a directory")); // EISDIR
            }
            unlinkat(&place.dir, &place.name, AtFlags::empty())?;
            FsReply::Done
        }
        FsOp::Rmdir { path } => {
            let place = place(root, path)?.child()?;
            unlinkat(&place.dir, &place.name, AtFlags::REMOVEDIR)?;
            FsReply::Done
        }
        FsOp::Rename { from, to } => {
            let from = place(root, from)?.child()?;
            let to = place(root, to)?.child()?;
            renameat(&from.dir, &from.name, &to.dir, &to.name)?;
            FsReply::Done
        }
        FsOp::SetAttr {
            path,
            mode,
            size,
            atime,
            mtime,
        } => {
            let place = place(root, path)?;
            let before = place.attr()?;
            if before.file_type == FsKind::Symlink {
                // Nothing to change on a symlink itself that clients rely on.
                return Ok((FsReply::Attr { attr: before }, Vec::new()));
            }
            if let Some(mode) = mode {
                place.chmod(permissions(*mode))?;
            }
            if size.is_some() || atime.is_some() || mtime.is_some() {
                let flags = if before.file_type == FsKind::Dir {
                    OFlags::RDONLY | OFlags::DIRECTORY
                } else if size.is_some() {
                    OFlags::RDWR
                } else {
                    OFlags::RDONLY
                };
                let file = File::from(place.open(flags, Mode::empty())?);
                if let Some(size) = size {
                    file.set_len(*size)?;
                }
                let mut times = fs::FileTimes::new();
                if let Some(t) = atime {
                    times = times.set_accessed(t.to_system());
                }
                if let Some(t) = mtime {
                    times = times.set_modified(t.to_system());
                }
                if atime.is_some() || mtime.is_some() {
                    file.set_times(times)?;
                }
            }
            FsReply::Attr {
                attr: place.attr()?,
            }
        }
        FsOp::Symlink { path, target } => {
            let place = place(root, path)?.child()?;
            symlinkat(target.as_str(), &place.dir, &place.name)?;
            FsReply::Attr {
                attr: place.attr()?,
            }
        }
        FsOp::ReadLink { path } => {
            let place = place(root, path)?.child()?;
            FsReply::Link {
                target: readlinkat(&place.dir, &place.name, Vec::new())?
                    .to_string_lossy()
                    .to_string(),
            }
        }
    };
    Ok((reply, Vec::new()))
}

/// A place inside the project: the directory that holds it, opened without
/// following a symlink anywhere on the way down from the project folder, and
/// its name there. Everything is then done relative to that open directory,
/// so nothing the other side does to the path meanwhile (swapping a folder
/// for a symlink) can move an operation outside the project. `name` is empty
/// for the project folder itself.
struct Place {
    dir: OwnedFd,
    name: CString,
}

/// Walk `rel` down from `root` (canonical): no `.`/`..`, no symlinked folders.
fn place(root: &Path, rel: &str) -> io::Result<Place> {
    let mut parts = Vec::new();
    for part in rel.split('/') {
        if part.is_empty() {
            continue;
        }
        if part == "." || part == ".." || part.contains('\0') {
            return Err(errno(EINVAL, "invalid path"));
        }
        parts.push(part);
    }
    let walk = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    let mut dir = rustix::fs::open(root, walk, Mode::empty())?;
    let name = parts.pop().unwrap_or_default();
    for part in parts {
        dir = match openat(&dir, part, walk | OFlags::NOFOLLOW, Mode::empty()) {
            Ok(next) => next,
            Err(err) => {
                // A symlink where a folder should be: the client resolves
                // links itself, so this is only ever a way out.
                let link = statat(&dir, part, AtFlags::SYMLINK_NOFOLLOW)
                    .is_ok_and(|s| FileType::from_raw_mode(s.st_mode as _) == FileType::Symlink);
                return Err(if link {
                    errno(EACCES, "path leaves the project")
                } else {
                    err.into()
                });
            }
        };
    }
    Ok(Place {
        dir,
        name: CString::new(name).map_err(|_| errno(EINVAL, "invalid path"))?,
    })
}

impl Place {
    fn is_root(&self) -> bool {
        self.name.as_bytes().is_empty()
    }

    /// For operations that create, remove or rename: never the project folder itself.
    fn child(self) -> io::Result<Self> {
        if self.is_root() {
            return Err(errno(EACCES, "can't change the project folder itself"));
        }
        Ok(self)
    }

    /// Attributes, of a symlink itself.
    fn attr(&self) -> io::Result<FsAttr> {
        Ok(attr(&if self.is_root() {
            fstat(&self.dir)?
        } else {
            statat(&self.dir, &self.name, AtFlags::SYMLINK_NOFOLLOW)?
        }))
    }

    /// Open it; a symlink is never followed.
    fn open(&self, flags: OFlags, mode: Mode) -> io::Result<OwnedFd> {
        // NONBLOCK: a pipe or device in the project must not hang the server.
        let flags = flags | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK;
        Ok(if self.is_root() {
            openat(&self.dir, c".", flags, mode)?
        } else {
            openat(&self.dir, &self.name, flags, mode)?
        })
    }

    fn chmod(&self, mode: Mode) -> io::Result<()> {
        if self.is_root() {
            return Ok(fchmod(&self.dir, mode)?);
        }
        // By name where the system can do that without following a link
        // (a file without read permission can't be opened to change it).
        #[cfg(any(target_os = "macos", target_os = "ios", target_os = "tvos"))]
        {
            Ok(rustix::fs::chmodat(
                &self.dir,
                &self.name,
                mode,
                AtFlags::SYMLINK_NOFOLLOW,
            )?)
        }
        #[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "tvos")))]
        {
            Ok(fchmod(self.open(OFlags::RDONLY, Mode::empty())?, mode)?)
        }
    }
}

fn permissions(mode: u32) -> Mode {
    // Read, write and execute bits only: another machine does not set
    // set-user-id, set-group-id or sticky bits on this one.
    Mode::from_bits_truncate((mode & 0o777) as _)
}

// The field types differ between systems.
#[allow(clippy::unnecessary_cast)]
fn attr(stat: &rustix::fs::Stat) -> FsAttr {
    FsAttr {
        file_type: match FileType::from_raw_mode(stat.st_mode as _) {
            FileType::Symlink => FsKind::Symlink,
            FileType::Directory => FsKind::Dir,
            FileType::RegularFile => FsKind::File,
            _ => FsKind::Other,
        },
        size: stat.st_size as u64,
        mode: stat.st_mode as u32 & 0o7777,
        nlink: stat.st_nlink as u32,
        ino: stat.st_ino as u64,
        atime: FsTime {
            secs: stat.st_atime as i64,
            nanos: stat.st_atime_nsec as u32,
        },
        mtime: FsTime {
            secs: stat.st_mtime as i64,
            nanos: stat.st_mtime_nsec as u32,
        },
        ctime: FsTime {
            secs: stat.st_ctime as i64,
            nanos: stat.st_ctime_nsec as u32,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(dir.path()).unwrap().join("proj");
        fs::create_dir(&root).unwrap();
        (dir, root)
    }

    fn ok(root: &Path, op: FsOp, data: &[u8]) -> (FsReply, Vec<u8>) {
        let (reply, bytes) = serve(root, false, &op, data);
        assert!(!matches!(reply, FsReply::Error { .. }), "{op:?}: {reply:?}");
        (reply, bytes)
    }

    #[test]
    fn file_lifecycle() {
        let (_dir, root) = root();
        ok(
            &root,
            FsOp::Mkdir {
                path: "src".into(),
                mode: 0o755,
            },
            b"",
        );
        ok(
            &root,
            FsOp::Create {
                path: "src/a.txt".into(),
                mode: 0o644,
                exclusive: true,
            },
            b"",
        );
        ok(
            &root,
            FsOp::Write {
                path: "src/a.txt".into(),
                offset: 0,
                len: 5,
            },
            b"hello",
        );
        let (reply, data) = ok(
            &root,
            FsOp::Read {
                path: "src/a.txt".into(),
                offset: 1,
                len: 100,
            },
            b"",
        );
        assert!(matches!(reply, FsReply::Data { len: 4, eof: true }));
        assert_eq!(data, b"ello");
        ok(
            &root,
            FsOp::Rename {
                from: "src/a.txt".into(),
                to: "b.txt".into(),
            },
            b"",
        );
        let (reply, _) = ok(&root, FsOp::List { path: "".into() }, b"");
        let FsReply::Entries { entries } = reply else {
            panic!()
        };
        let names: Vec<_> = entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["b.txt", "src"]);
        ok(
            &root,
            FsOp::SetAttr {
                path: "b.txt".into(),
                mode: Some(0o600),
                size: Some(2),
                atime: None,
                mtime: None,
            },
            b"",
        );
        let (reply, _) = ok(
            &root,
            FsOp::Stat {
                path: "b.txt".into(),
            },
            b"",
        );
        assert!(matches!(reply, FsReply::Attr { attr } if attr.size == 2 && attr.mode == 0o600));
        ok(
            &root,
            FsOp::Remove {
                path: "b.txt".into(),
            },
            b"",
        );
        ok(&root, FsOp::Rmdir { path: "src".into() }, b"");
    }

    #[test]
    fn stays_inside_the_project() {
        let (dir, root) = root();
        let outside = dir.path().join("secret.txt");
        fs::write(&outside, "secret").unwrap();
        std::os::unix::fs::symlink(&outside, root.join("link")).unwrap();
        std::os::unix::fs::symlink(dir.path(), root.join("up")).unwrap();

        // `..` is rejected outright.
        let (reply, _) = serve(
            &root,
            false,
            &FsOp::Stat {
                path: "../secret.txt".into(),
            },
            b"",
        );
        assert!(matches!(reply, FsReply::Error { errno: EINVAL, .. }));
        // A symlinked file is not followed when read...
        let (reply, _) = serve(
            &root,
            false,
            &FsOp::Read {
                path: "link".into(),
                offset: 0,
                len: 10,
            },
            b"",
        );
        assert!(matches!(reply, FsReply::Error { .. }));
        // ... but can be read as a link.
        let (reply, _) = ok(
            &root,
            FsOp::ReadLink {
                path: "link".into(),
            },
            b"",
        );
        assert!(matches!(reply, FsReply::Link { .. }));
        // A symlinked directory can't be used to reach outside.
        let (reply, _) = serve(
            &root,
            false,
            &FsOp::Read {
                path: "up/secret.txt".into(),
                offset: 0,
                len: 10,
            },
            b"",
        );
        assert!(matches!(reply, FsReply::Error { errno: EACCES, .. }));
        // Nor a symlink to a folder inside the project (the client follows
        // links itself; the server never walks through one), for any operation.
        fs::create_dir(root.join("real")).unwrap();
        fs::write(root.join("real/a.txt"), "a").unwrap();
        std::os::unix::fs::symlink(root.join("real"), root.join("alias")).unwrap();
        for op in [
            FsOp::Stat {
                path: "alias/a.txt".into(),
            },
            FsOp::Remove {
                path: "alias/a.txt".into(),
            },
            FsOp::Create {
                path: "up/planted".into(),
                mode: 0o644,
                exclusive: false,
            },
            FsOp::Rename {
                from: "real/a.txt".into(),
                to: "up/a.txt".into(),
            },
            FsOp::List { path: "up".into() },
        ] {
            let (reply, _) = serve(&root, false, &op, b"");
            assert!(
                matches!(reply, FsReply::Error { .. }),
                "{op:?} went through a symlink: {reply:?}"
            );
        }
        assert!(root.join("real/a.txt").exists());
        assert!(!dir.path().join("planted").exists());
        // Read-only shares refuse writes.
        let (reply, _) = serve(
            &root,
            true,
            &FsOp::Mkdir {
                path: "x".into(),
                mode: 0o755,
            },
            b"",
        );
        assert!(matches!(reply, FsReply::Error { errno: EROFS, .. }));
        // The root itself can't be removed or renamed.
        let (reply, _) = serve(&root, false, &FsOp::Rmdir { path: "".into() }, b"");
        assert!(matches!(reply, FsReply::Error { errno: EACCES, .. }));
    }
}
