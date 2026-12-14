//! Moving a project — and the agent working on it — to another machine.
//!
//! The source packs the project into one archive: for a git repository the
//! working tree as git sees it (tracked and untracked files, minus ignored
//! ones such as `node_modules`) plus the whole `.git` folder, so branches,
//! history and uncommitted changes all arrive; otherwise every file except
//! well-known build and dependency folders. The agent's conversation files
//! ride along under `agent/`.
//!
//! The target unpacks into a staging folder and then *mirrors* it into the
//! destination: incoming files replace existing ones, files the source no
//! longer has are deleted, and ignored files (installed dependencies, build
//! output) are left alone — so moving work back and forth doesn't reinstall
//! everything each time.
//!
//! The protocol: `Request::HandoffReceive(offer)` + the archive bytes →
//! `Response::HandoffDone`. The source's daemon orchestrates
//! (`Request::HandoffStart` asks it to).

use std::{
    collections::HashSet,
    fs,
    io::{self, BufWriter},
    path::{Component, Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use crate::{
    MachineId,
    agents::{SessionInfo, conversation::Conversation},
};

/// Folders never copied from non-git projects (dependencies, build output).
pub const DEFAULT_EXCLUDES: &[&str] = &[
    "node_modules",
    "target",
    ".venv",
    "venv",
    "__pycache__",
    ".build",
    "build",
    "dist",
    ".next",
    ".nuxt",
    ".cache",
    ".gradle",
    "Pods",
    "DerivedData",
];

/// Ask a machine to move one of its projects elsewhere.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HandoffRequest {
    /// Move this agent session (its folder is the project).
    #[serde(default)]
    pub session: Option<String>,
    /// ... or this folder (absolute, or a shared project's name).
    #[serde(default)]
    pub path: Option<String>,
    /// Target machine.
    pub to: MachineId,
    /// Agent to start on the target when moving a folder without a session.
    #[serde(default)]
    pub adapter: Option<String>,
    /// Extra instruction for the agent on the target.
    #[serde(default)]
    pub prompt: Option<String>,
    /// Whose machine the agent works for (gets its dev-server ports and a
    /// mount of the moved project). Filled in by the daemon.
    #[serde(default)]
    pub requested_by: Option<MachineId>,
}

/// What the source sends before the archive.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HandoffOffer {
    /// Project name on the source.
    pub project: String,
    pub source_path: String,
    pub source_home: String,
    /// Moving back to where it came from: the target's original folder.
    #[serde(default)]
    pub target_path: Option<String>,
    /// Files of the project (relative), for mirroring deletions.
    pub files: Vec<String>,
    pub git: bool,
    #[serde(default)]
    pub agent: Option<AgentHandoff>,
    /// The machine the agent works for.
    pub requested_by: MachineId,
    pub archive_size: u64,
}

impl HandoffOffer {
    /// Check an offer received from another machine before anything is
    /// written: its strings become folder names, paths and command-line
    /// arguments here.
    pub fn validate(&self) -> Result<()> {
        use crate::net::sanitize::{checked_path, is_token};
        crate::services::validate_label(&self.project)?;
        for path in [&self.source_path, &self.source_home] {
            ensure!(
                checked_path(path).is_some() && Path::new(path).is_absolute(),
                "invalid path in the offer"
            );
        }
        if let Some(path) = &self.target_path {
            ensure!(
                checked_path(path).is_some(),
                "invalid target path in the offer"
            );
        }
        ensure!(self.files.len() <= 2_000_000, "too many files");
        for file in &self.files {
            ensure!(
                is_plain_relative(Path::new(file)),
                "invalid file name {file:?} in the offer"
            );
        }
        if let Some(agent) = &self.agent {
            ensure!(is_token(&agent.adapter), "invalid agent in the offer");
            if let Some(runtime) = &agent.runtime {
                ensure!(is_token(runtime), "invalid runtime in the offer");
            }
            ensure!(agent.note.len() <= 256 * 1024, "the note is too long");
            if let Some(conversation) = &agent.conversation {
                // The id becomes an argument (`--resume <id>`): never an option.
                ensure!(
                    is_token(&conversation.id),
                    "invalid conversation id in the offer"
                );
                ensure!(
                    conversation.paths.len() <= 64,
                    "too many conversation paths"
                );
                for rel in &conversation.paths {
                    ensure!(
                        is_plain_relative(rel),
                        "invalid conversation path in the offer"
                    );
                }
            }
        }
        Ok(())
    }
}

/// A relative path of plain names only (no `..`, no root, not empty).
pub fn is_plain_relative(path: &Path) -> bool {
    let mut any = false;
    for part in path.components() {
        if !matches!(part, Component::Normal(_)) {
            return false;
        }
        any = true;
    }
    any
}

/// The agent part of a handoff.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentHandoff {
    pub adapter: String,
    #[serde(default)]
    pub runtime: Option<String>,
    /// Conversation to resume (files are under `agent/` in the archive).
    #[serde(default)]
    pub conversation: Option<Conversation>,
    /// Message for the agent on the target (where it is now, what to do).
    pub note: String,
    pub cols: u16,
    pub rows: u16,
}

/// The outcome, reported back to whoever asked.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HandoffResult {
    pub machine: MachineId,
    /// Project name on the target.
    pub project: String,
    pub path: String,
    pub files: usize,
    pub bytes: u64,
    #[serde(default)]
    pub session: Option<SessionInfo>,
    /// Whether the agent resumed its conversation (vs. starting fresh).
    #[serde(default)]
    pub resumed: bool,
}

/// The project's files (relative paths) and whether it is a git repository
/// root (then `.git` is included in full).
pub fn project_files(root: &Path) -> Result<(Vec<String>, bool)> {
    if is_git_root(root) {
        let mut files = git_files(root)?;
        for entry in walkdir::WalkDir::new(root.join(".git"))
            .into_iter()
            .filter_map(|e| e.ok())
        {
            if !entry.file_type().is_dir() {
                files.push(relative(root, entry.path())?);
            }
        }
        files.sort();
        files.dedup();
        return Ok((files, true));
    }
    let mut files = Vec::new();
    let walker = walkdir::WalkDir::new(root)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| {
            e.depth() == 0
                || !(e.file_type().is_dir()
                    && DEFAULT_EXCLUDES.contains(&e.file_name().to_string_lossy().as_ref()))
        });
    for entry in walker.filter_map(|e| e.ok()) {
        let name = entry.file_name().to_string_lossy();
        if entry.file_type().is_dir() || name == ".DS_Store" || name.starts_with("._") {
            continue;
        }
        files.push(relative(root, entry.path())?);
    }
    files.sort();
    Ok((files, false))
}

fn is_git_root(root: &Path) -> bool {
    root.join(".git").is_dir()
}

/// Options that keep git from running programs named in a repository's config.
pub const SAFE_GIT: &[&str] = &[
    "-c",
    "core.fsmonitor=false",
    "-c",
    "core.hooksPath=/dev/null",
    "-c",
    "core.pager=cat",
    "-c",
    "core.untrackedCache=false",
];

/// Largest total size an archive may unpack to.
const MAX_UNPACKED: u64 = 200 * 1024 * 1024 * 1024;

/// Tracked and untracked, not ignored, files that exist (git's view).
fn git_files(root: &Path) -> Result<Vec<String>> {
    // The repository may have just arrived from another machine: its config
    // must not make this command run anything (fsmonitor, hooks, pagers).
    let out = Command::new("git")
        .args(SAFE_GIT)
        .arg("-C")
        .arg(root)
        .args(["ls-files", "-z", "-co", "--exclude-standard"])
        .output()
        .context("running git ls-files")?;
    ensure!(
        out.status.success(),
        "git ls-files failed: {}",
        String::from_utf8_lossy(&out.stderr).trim()
    );
    Ok(out
        .stdout
        .split(|b| *b == 0)
        .filter(|p| !p.is_empty())
        .map(|p| String::from_utf8_lossy(p).to_string())
        // Deleted-but-tracked files are listed too; skip what isn't there.
        .filter(|p| fs::symlink_metadata(root.join(p)).is_ok_and(|m| !m.is_dir()))
        .collect())
}

fn relative(root: &Path, path: &Path) -> Result<String> {
    Ok(path
        .strip_prefix(root)
        .context("path outside the project")?
        .to_string_lossy()
        .to_string())
}

/// Write the archive: `project/<file>` for every file, `agent/<path>` for
/// conversation files (relative to `home`). Returns the archive size.
pub fn write_archive(
    root: &Path,
    files: &[String],
    home: &Path,
    conversation: Option<&Conversation>,
    out: &Path,
) -> Result<u64> {
    let file = fs::File::create(out).with_context(|| format!("creating {}", out.display()))?;
    let gz = flate2::write::GzEncoder::new(BufWriter::new(file), flate2::Compression::fast());
    let mut tar = tar::Builder::new(gz);
    tar.follow_symlinks(false);
    for rel in files {
        let path = root.join(rel);
        match tar.append_path_with_name(&path, Path::new("project").join(rel)) {
            Ok(()) => {}
            // Files can vanish while we pack (editor swap files, build output).
            Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
            Err(err) => return Err(err).with_context(|| format!("adding {rel}")),
        }
    }
    if let Some(conversation) = conversation {
        for rel in &conversation.paths {
            let path = home.join(rel);
            let name = Path::new("agent").join(rel);
            if path.is_dir() {
                tar.append_dir_all(&name, &path)
                    .with_context(|| format!("adding {}", path.display()))?;
            } else if path.exists() {
                tar.append_path_with_name(&path, &name)
                    .with_context(|| format!("adding {}", path.display()))?;
            }
        }
    }
    tar.into_inner()?
        .finish()?
        .into_inner()
        .map_err(|e| e.into_error())?;
    Ok(fs::metadata(out)?.len())
}

/// Unpack `archive` into `staging` (which must not exist); returns
/// `(staging/project, staging/agent)`.
pub fn unpack(archive: &Path, staging: &Path) -> Result<(PathBuf, PathBuf)> {
    fs::create_dir_all(staging)?;
    let file = fs::File::open(archive)?;
    let mut tar = tar::Archive::new(flate2::read::GzDecoder::new(io::BufReader::new(file)));
    // Keeps rwx (and the exec bit); setuid, setgid and sticky bits are dropped.
    tar.set_preserve_permissions(false);
    tar.set_preserve_mtime(true);
    tar.set_overwrite(true);
    let mut total: u64 = 0;
    for entry in tar.entries()? {
        let mut entry = entry?;
        total = total.saturating_add(entry.size());
        ensure!(
            total <= MAX_UNPACKED,
            "the archive unpacks to too much data"
        );
        let kind = entry.header().entry_type();
        ensure!(
            kind.is_file()
                || kind.is_dir()
                || kind.is_symlink()
                || kind.is_hard_link()
                || kind.is_pax_global_extensions()
                || kind.is_pax_local_extensions()
                || kind.is_gnu_longname()
                || kind.is_gnu_longlink(),
            "unexpected entry type in the archive"
        );
        let path = entry.path()?.to_path_buf();
        let top = path.components().next();
        let allowed = matches!(top, Some(Component::Normal(c)) if c == "project" || c == "agent");
        ensure!(
            allowed && path.components().all(|c| matches!(c, Component::Normal(_))),
            "unexpected path {} in the archive",
            path.display()
        );
        // `unpack_in` refuses paths that would land outside `staging`,
        // including through symlinks unpacked earlier.
        entry.unpack_in(staging)?;
    }
    Ok((staging.join("project"), staging.join("agent")))
}

/// Mirror the unpacked project `incoming` into `target`; `files` is the
/// source's file list. Returns the number of files written.
pub fn mirror(incoming: &Path, target: &Path, files: &[String], git: bool) -> Result<usize> {
    if !target.exists() {
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::rename(incoming, target)
            .with_context(|| format!("moving the project into {}", target.display()))?;
        return Ok(files.len());
    }
    ensure!(target.is_dir(), "{} is not a folder", target.display());

    // 1. Delete what the source no longer has (but never ignored files).
    let wanted: HashSet<&str> = files.iter().map(String::as_str).collect();
    let existing = if is_git_root(target) {
        git_files(target)?
    } else {
        project_files(target)?.0
    };
    let mut touched_dirs = HashSet::new();
    for rel in existing {
        if rel.starts_with(".git/") || wanted.contains(rel.as_str()) {
            continue;
        }
        let path = target.join(&rel);
        if !is_plain_relative(Path::new(&rel)) || goes_through_link(target, Path::new(&rel)) {
            continue;
        }
        if fs::remove_file(&path).is_ok()
            && let Some(parent) = path.parent()
        {
            touched_dirs.insert(parent.to_path_buf());
        }
    }

    // 2. Replace `.git` as a whole.
    if git && incoming.join(".git").is_dir() {
        let old = target.join(".git");
        if old.exists() {
            let trash = target.join(format!(".git.agonso-old-{}", std::process::id()));
            fs::rename(&old, &trash)?;
            fs::remove_dir_all(&trash).ok();
        }
        fs::rename(incoming.join(".git"), &old)?;
    }

    // 3. Move incoming files into place.
    let mut written = 0;
    for entry in walkdir::WalkDir::new(incoming)
        .follow_links(false)
        .into_iter()
        .filter_entry(|e| e.depth() == 0 || e.file_name() != ".git" || e.depth() > 1)
        .filter_map(|e| e.ok())
    {
        if entry.file_type().is_dir() {
            continue;
        }
        let rel = entry.path().strip_prefix(incoming)?;
        let dest = target.join(rel);
        if let Some(parent) = dest.parent() {
            ensure_dir(parent, target)?;
        }
        if let Ok(meta) = fs::symlink_metadata(&dest)
            && meta.is_dir()
        {
            fs::remove_dir_all(&dest)?;
        }
        fs::rename(entry.path(), &dest).with_context(|| format!("writing {}", dest.display()))?;
        written += 1;
    }

    // 4. Drop folders emptied by deletions.
    let mut dirs: Vec<PathBuf> = touched_dirs.into_iter().collect();
    dirs.sort_by_key(|d| std::cmp::Reverse(d.components().count()));
    for dir in dirs {
        let mut current = Some(dir.as_path());
        while let Some(d) = current {
            if d == target || fs::remove_dir(d).is_err() {
                break;
            }
            current = d.parent();
        }
    }
    Ok(written)
}

/// Create `dir` (inside `root`), replacing a file or symlink in the way.
///
/// Every component is checked, not only the last: a link higher up (from an
/// earlier delivery, or made through the shared folder) would otherwise send
/// the files that follow to wherever it points.
fn ensure_dir(dir: &Path, root: &Path) -> Result<()> {
    let mut current = root.to_path_buf();
    for part in dir.strip_prefix(root)?.components() {
        current.push(part);
        match fs::symlink_metadata(&current) {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => {
                fs::remove_file(&current)?;
                fs::create_dir(&current)?;
            }
            Err(_) => fs::create_dir(&current)?,
        }
    }
    Ok(())
}

/// Whether a folder on the way to `rel` (below `root`) is a symbolic link.
fn goes_through_link(root: &Path, rel: &Path) -> bool {
    let mut current = root.to_path_buf();
    let Some(parent) = rel.parent() else {
        return false;
    };
    for part in parent.components() {
        current.push(part);
        if fs::symlink_metadata(&current).is_ok_and(|m| m.file_type().is_symlink()) {
            return true;
        }
    }
    false
}

/// Where a project from `source_path` (under `source_home`) lands on this
/// machine: the same place relative to the home folder, or
/// `~/Agonso/Projects/<name>` when that is taken or outside home.
pub fn default_target(
    home: &Path,
    source_home: &str,
    source_path: &str,
    name: &str,
    usable: impl Fn(&Path) -> bool,
) -> PathBuf {
    // The same place relative to home only for ordinary folders: both paths
    // are the other machine's word, and `~/.config/…` or `~/Library/…` are
    // not places for a project to appear in.
    if let Ok(rel) = Path::new(source_path).strip_prefix(source_home)
        && is_plain_relative(rel)
        && !rel
            .components()
            .any(|c| c.as_os_str().to_string_lossy().starts_with('.'))
        // (the file system does not tell `library` from `Library`)
        && !rel.components().next().is_some_and(|c| {
            c.as_os_str()
                .to_string_lossy()
                .eq_ignore_ascii_case("Library")
        })
    {
        let same = home.join(rel);
        if usable(&same) {
            return same;
        }
    }
    let base = home.join("Agonso/Projects");
    let first = base.join(name);
    if usable(&first) {
        return first;
    }
    (2..)
        .map(|i| base.join(format!("{name}-{i}")))
        .find(|p| usable(p))
        .unwrap()
}

/// A folder that doesn't exist or is empty.
pub fn is_free(path: &Path) -> bool {
    match fs::read_dir(path) {
        Ok(mut entries) => entries.next().is_none(),
        Err(_) => !path.exists(),
    }
}

/// The note the agent sees when it resumes on the target.
pub fn note(from: &str, from_path: &str, to: &str, to_path: &str, extra: Option<&str>) -> String {
    let mut note = format!(
        "[Agonso] This work was moved from {from} ({from_path}) to {to} ({to_path}). \
         The project files, git state and uncommitted changes came along; dependencies \
         and build output did not, so reinstall or rebuild if needed. Paths that pointed \
         to {from_path} now live in {to_path}. Continue where you left off."
    );
    if let Some(extra) = extra.filter(|e| !e.trim().is_empty()) {
        note.push_str("\n\n");
        note.push_str(extra.trim());
    }
    note
}

/// A starting prompt for agents that can't resume a conversation.
pub fn fresh_note(base: &str, transcript: &str) -> String {
    let transcript = transcript.trim();
    if transcript.is_empty() {
        return base.to_string();
    }
    let tail: String = {
        let chars: Vec<char> = transcript.chars().collect();
        chars[chars.len().saturating_sub(4000)..].iter().collect()
    };
    format!(
        "{base}\n\nThe previous agent session could not be resumed here. Its last output was:\n\n{tail}"
    )
}

/// Paths a conversation file may be written to on the target (relative to
/// home, inside known agent folders).
pub fn safe_conversation_path(rel: &Path) -> Result<()> {
    let ok = rel.components().all(|c| matches!(c, Component::Normal(_)))
        && [".claude/projects/", ".codex/sessions/"]
            .iter()
            .any(|prefix| rel.to_string_lossy().starts_with(prefix));
    if !ok {
        bail!("refusing to write agent file {}", rel.display());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        let ok = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .output()
            .unwrap()
            .status
            .success();
        assert!(ok, "git {args:?}");
    }

    #[test]
    fn git_project_round_trip_and_mirror() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("src");
        fs::create_dir_all(src.join("lib")).unwrap();
        fs::write(src.join(".gitignore"), "node_modules/\n").unwrap();
        fs::write(src.join("lib/a.rs"), "a").unwrap();
        fs::create_dir_all(src.join("node_modules/x")).unwrap();
        fs::write(src.join("node_modules/x/big.js"), "big").unwrap();
        git(&src, &["init", "-q"]);
        git(&src, &["add", "."]);
        git(&src, &["commit", "-qm", "init"]);
        fs::write(src.join("new.txt"), "uncommitted").unwrap();

        let (files, is_git) = project_files(&src).unwrap();
        assert!(is_git);
        assert!(files.contains(&"lib/a.rs".to_string()));
        assert!(files.contains(&"new.txt".to_string()));
        assert!(files.iter().any(|f| f.starts_with(".git/")));
        assert!(!files.iter().any(|f| f.starts_with("node_modules")));

        // First move: target doesn't exist.
        let archive = tmp.path().join("a.tar.gz");
        write_archive(&src, &files, tmp.path(), None, &archive).unwrap();
        let dst = tmp.path().join("dst");
        let (incoming, _) = unpack(&archive, &tmp.path().join("stage1")).unwrap();
        mirror(&incoming, &dst, &files, true).unwrap();
        assert_eq!(
            fs::read_to_string(dst.join("new.txt")).unwrap(),
            "uncommitted"
        );
        assert!(dst.join(".git/HEAD").exists());

        // Work happens on the target: a dependency install and edits.
        fs::create_dir_all(dst.join("node_modules/y")).unwrap();
        fs::write(dst.join("node_modules/y/dep.js"), "dep").unwrap();
        fs::write(src.join("lib/a.rs"), "a2").unwrap();
        fs::remove_file(src.join("new.txt")).unwrap();
        fs::write(dst.join("stray.txt"), "only on target").unwrap();

        // Second move into the existing folder mirrors changes.
        let (files, _) = project_files(&src).unwrap();
        write_archive(&src, &files, tmp.path(), None, &archive).unwrap();
        let (incoming, _) = unpack(&archive, &tmp.path().join("stage2")).unwrap();
        mirror(&incoming, &dst, &files, true).unwrap();
        assert_eq!(fs::read_to_string(dst.join("lib/a.rs")).unwrap(), "a2");
        assert!(!dst.join("new.txt").exists(), "deleted on the source");
        assert!(!dst.join("stray.txt").exists(), "not in the source");
        assert!(
            dst.join("node_modules/y/dep.js").exists(),
            "ignored files stay"
        );
    }

    #[test]
    fn plain_folder_skips_build_output() {
        let tmp = tempfile::tempdir().unwrap();
        let src = tmp.path().join("p");
        fs::create_dir_all(src.join("target/debug")).unwrap();
        fs::write(src.join("target/debug/bin"), "x").unwrap();
        fs::write(src.join("main.py"), "print()").unwrap();
        fs::write(src.join(".DS_Store"), "x").unwrap();
        let (files, git) = project_files(&src).unwrap();
        assert!(!git);
        assert_eq!(files, ["main.py"]);
    }

    #[test]
    fn targets_and_paths() {
        let home = Path::new("/Users/studio");
        let all_free = |_: &Path| true;
        assert_eq!(
            default_target(home, "/Users/me", "/Users/me/Code/shop", "shop", all_free),
            Path::new("/Users/studio/Code/shop")
        );
        assert_eq!(
            default_target(home, "/Users/me", "/opt/shop", "shop", all_free),
            Path::new("/Users/studio/Agonso/Projects/shop")
        );
        let taken = |p: &Path| !p.ends_with("Code/shop") && !p.ends_with("Projects/shop");
        assert_eq!(
            default_target(home, "/Users/me", "/Users/me/Code/shop", "shop", taken),
            Path::new("/Users/studio/Agonso/Projects/shop-2")
        );
        // Hidden folders, `Library` and `..` never become the target.
        for source in [
            "/Users/me/.config/git",
            "/Users/me/Library/LaunchAgents",
            "/Users/me/x/../../y",
        ] {
            assert_eq!(
                default_target(home, "/Users/me", source, "shop", all_free),
                Path::new("/Users/studio/Agonso/Projects/shop"),
                "{source}"
            );
        }
        assert!(safe_conversation_path(Path::new(".claude/projects/-x/a.jsonl")).is_ok());
        assert!(safe_conversation_path(Path::new(".ssh/authorized_keys")).is_err());
        assert!(safe_conversation_path(Path::new(".claude/projects/../../.ssh/x")).is_err());
    }

    fn offer() -> HandoffOffer {
        HandoffOffer {
            project: "shop".into(),
            source_path: "/Users/me/Code/shop".into(),
            source_home: "/Users/me".into(),
            target_path: None,
            files: vec!["lib/a.rs".into(), ".git/HEAD".into()],
            git: true,
            agent: Some(AgentHandoff {
                adapter: "claude-code".into(),
                runtime: Some("native".into()),
                conversation: Some(Conversation {
                    id: "0b7e4c1a-1111-2222-3333-444455556666".into(),
                    paths: vec![PathBuf::from(".claude/projects/-x/a.jsonl")],
                }),
                note: "continue".into(),
                cols: 120,
                rows: 36,
            }),
            requested_by: iroh::SecretKey::from_bytes(&[1; 32]).public(),
            archive_size: 1,
        }
    }

    #[test]
    fn offers_are_checked() {
        assert!(offer().validate().is_ok());
        let mut o = offer();
        o.project = "../../.config/git".into();
        assert!(o.validate().is_err());
        let mut o = offer();
        o.files.push("../outside".into());
        assert!(o.validate().is_err());
        let mut o = offer();
        o.agent.as_mut().unwrap().conversation.as_mut().unwrap().id =
            "--dangerously-skip-permissions".into();
        assert!(o.validate().is_err());
        let mut o = offer();
        o.agent
            .as_mut()
            .unwrap()
            .conversation
            .as_mut()
            .unwrap()
            .paths = vec![PathBuf::from(".codex/sessions/../../Documents")];
        assert!(o.validate().is_err());
        let mut o = offer();
        o.source_path = "relative/path".into();
        assert!(o.validate().is_err());
    }

    #[cfg(unix)]
    #[test]
    fn mirror_does_not_write_or_delete_through_links() {
        let tmp = tempfile::tempdir().unwrap();
        let outside = tmp.path().join("outside");
        fs::create_dir_all(outside.join("keep")).unwrap();
        fs::write(outside.join("keep/mine.txt"), "mine").unwrap();
        fs::write(outside.join("old.txt"), "old").unwrap();

        // The target has a link to a folder outside it.
        let target = tmp.path().join("target");
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join("readme.md"), "r").unwrap();
        std::os::unix::fs::symlink(&outside, target.join("a")).unwrap();

        // The delivery has files "inside" that link.
        let incoming = tmp.path().join("incoming");
        fs::create_dir_all(incoming.join("a/keep")).unwrap();
        fs::write(incoming.join("a/new.txt"), "new").unwrap();
        fs::write(incoming.join("a/keep/mine.txt"), "theirs").unwrap();
        fs::write(incoming.join("readme.md"), "r2").unwrap();
        let files = vec![
            "a/new.txt".to_string(),
            "a/keep/mine.txt".into(),
            "readme.md".into(),
        ];
        mirror(&incoming, &target, &files, false).unwrap();

        // Outside is untouched; the link was replaced by a real folder.
        assert_eq!(
            fs::read_to_string(outside.join("keep/mine.txt")).unwrap(),
            "mine"
        );
        assert!(outside.join("old.txt").exists());
        assert!(!outside.join("new.txt").exists());
        assert!(
            !fs::symlink_metadata(target.join("a"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read_to_string(target.join("a/new.txt")).unwrap(), "new");
        assert_eq!(fs::read_to_string(target.join("readme.md")).unwrap(), "r2");
    }
}
