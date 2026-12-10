//! File operations on a shared project, as sent between peers.
//!
//! The client (a mount on another machine) sends one [`FsOp`] per stream,
//! inside `Request::Fs`. `Write` is followed by `len` raw bytes; the reply is
//! one [`FsReply`] frame, and `Data` is followed by `len` raw bytes.
//!
//! Paths are relative to the project folder, `/`-separated, without `.` or
//! `..`. [`serve`] confines every operation to the folder: parents are
//! resolved and must stay inside it, and files are opened with `O_NOFOLLOW`
//! so a symlink can't lead outside. Symlinks themselves are served as
//! symlinks; the client's kernel resolves them on the client side.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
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
    let attr_of = |path: &Path| -> io::Result<FsReply> {
        Ok(FsReply::Attr {
            attr: attr(&fs::symlink_metadata(path)?),
        })
    };
    let reply = match op {
        FsOp::Stat { path } => attr_of(&resolve(root, path)?)?,
        FsOp::List { path } => {
            let dir = resolve(root, path)?;
            let mut entries = Vec::new();
            for entry in fs::read_dir(&dir)? {
                let entry = entry?;
                let Ok(meta) = fs::symlink_metadata(entry.path()) else {
                    continue; // vanished meanwhile
                };
                entries.push(FsEntry {
                    name: entry.file_name().to_string_lossy().to_string(),
                    attr: attr(&meta),
                });
            }
            entries.sort_by(|a, b| a.name.cmp(&b.name));
            FsReply::Entries { entries }
        }
        FsOp::Read { path, offset, len } => {
            let mut file = open(&resolve(root, path)?, OpenOptions::new().read(true))?;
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
            let path = resolve(root, path)?;
            let mut file = open(&path, OpenOptions::new().write(true))?;
            file.seek(SeekFrom::Start(*offset))?;
            file.write_all(data)?;
            FsReply::Attr {
                attr: attr(&file.metadata()?),
            }
        }
        FsOp::Create {
            path,
            mode,
            exclusive,
        } => {
            let path = resolve(root, path)?;
            let mut options = OpenOptions::new();
            options.write(true).mode(mode & 0o7777);
            if *exclusive {
                options.create_new(true);
            } else {
                options.create(true);
            }
            let file = open(&path, &mut options)?;
            FsReply::Attr {
                attr: attr(&file.metadata()?),
            }
        }
        FsOp::Mkdir { path, mode } => {
            let path = resolve(root, path)?;
            fs::create_dir(&path)?;
            fs::set_permissions(&path, fs::Permissions::from_mode(mode & 0o7777))?;
            attr_of(&path)?
        }
        FsOp::Remove { path } => {
            let path = resolve_child(root, path)?;
            if fs::symlink_metadata(&path)?.is_dir() {
                return Err(errno(21, "is a directory")); // EISDIR
            }
            fs::remove_file(path)?;
            FsReply::Done
        }
        FsOp::Rmdir { path } => {
            fs::remove_dir(resolve_child(root, path)?)?;
            FsReply::Done
        }
        FsOp::Rename { from, to } => {
            fs::rename(resolve_child(root, from)?, resolve_child(root, to)?)?;
            FsReply::Done
        }
        FsOp::SetAttr {
            path,
            mode,
            size,
            atime,
            mtime,
        } => {
            let path = resolve(root, path)?;
            let meta = fs::symlink_metadata(&path)?;
            if meta.file_type().is_symlink() {
                // Nothing to change on a symlink itself that clients rely on.
                return Ok((FsReply::Attr { attr: attr(&meta) }, Vec::new()));
            }
            if let Some(mode) = mode {
                fs::set_permissions(&path, fs::Permissions::from_mode(mode & 0o7777))?;
            }
            if size.is_some() || atime.is_some() || mtime.is_some() {
                let file = if meta.is_dir() {
                    File::open(&path)?
                } else {
                    open(&path, OpenOptions::new().write(size.is_some()).read(true))?
                };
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
            attr_of(&path)?
        }
        FsOp::Symlink { path, target } => {
            let path = resolve(root, path)?;
            std::os::unix::fs::symlink(target, &path)?;
            attr_of(&path)?
        }
        FsOp::ReadLink { path } => FsReply::Link {
            target: fs::read_link(resolve(root, path)?)?
                .to_string_lossy()
                .to_string(),
        },
    };
    Ok((reply, Vec::new()))
}

/// Open without following a final symlink.
fn open(path: &Path, options: &mut OpenOptions) -> io::Result<File> {
    options.custom_flags(libc::O_NOFOLLOW).open(path)
}

/// Resolve `rel` inside `root`: no `.`/`..`, and the parent directory
/// (symlinks resolved) must be inside `root`. The last component is not
/// followed.
pub fn resolve(root: &Path, rel: &str) -> io::Result<PathBuf> {
    let mut path = root.to_path_buf();
    let mut any = false;
    for part in rel.split('/') {
        if part.is_empty() {
            continue;
        }
        if part == "." || part == ".." || part.contains('\0') {
            return Err(errno(EINVAL, "invalid path"));
        }
        path.push(part);
        any = true;
    }
    if !any {
        return Ok(path);
    }
    let parent = path.parent().unwrap_or(root);
    let parent = fs::canonicalize(parent)?;
    if !parent.starts_with(root) {
        return Err(errno(EACCES, "path leaves the project"));
    }
    Ok(parent.join(path.file_name().unwrap_or_default()))
}

/// Like [`resolve`], but never the project root itself.
fn resolve_child(root: &Path, rel: &str) -> io::Result<PathBuf> {
    let path = resolve(root, rel)?;
    if path == root {
        return Err(errno(EACCES, "can't change the project folder itself"));
    }
    Ok(path)
}

fn attr(meta: &fs::Metadata) -> FsAttr {
    let file_type = meta.file_type();
    FsAttr {
        file_type: if file_type.is_symlink() {
            FsKind::Symlink
        } else if file_type.is_dir() {
            FsKind::Dir
        } else if file_type.is_file() {
            FsKind::File
        } else {
            FsKind::Other
        },
        size: meta.len(),
        mode: meta.mode() & 0o7777,
        nlink: meta.nlink() as u32,
        ino: meta.ino(),
        atime: FsTime {
            secs: meta.atime(),
            nanos: meta.atime_nsec() as u32,
        },
        mtime: FsTime {
            secs: meta.mtime(),
            nanos: meta.mtime_nsec() as u32,
        },
        ctime: FsTime {
            secs: meta.ctime(),
            nanos: meta.ctime_nsec() as u32,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root() -> (tempfile::TempDir, PathBuf) {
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
