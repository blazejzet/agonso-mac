//! Projects: folders on one machine that other circle machines can mount,
//! and that agent work can move between.
//!
//! Security principle 2 applies: *nothing is shared by default*. A folder is
//! reachable from another machine only after the user shares it, and only by
//! the machines chosen ([`Visibility`]).
//!
//! * [`ProjectRegistry`] — folders this machine shares (persisted).
//! * [`fs`] — the file-system protocol peers use on a shared folder, and
//!   its server side (every path is confined to the shared folder).
//! * [`mount`] (macOS) — mounting another machine's project as a local
//!   folder through a localhost NFS server.
//! * [`handoff`] — moving a project and its agent conversation to another
//!   machine and continuing the work there.

pub mod fs;
pub mod handoff;
#[cfg(target_os = "macos")]
pub mod mount;

use std::{
    path::{Path, PathBuf},
    sync::{Arc, RwLock},
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::{
    MachineId,
    services::{Visibility, validate_label},
    util::{read_json, slugify, write_json},
};

/// A folder this machine shares.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectInfo {
    /// DNS-label style name, unique per machine (`shop`, `agonso`).
    pub name: String,
    /// Absolute path of the folder.
    pub path: String,
    pub visibility: Visibility,
    /// Other machines may read but not change files.
    #[serde(default)]
    pub read_only: bool,
    #[serde(default)]
    pub description: Option<String>,
    /// Set on copies created by a handoff: where the project came from.
    #[serde(default)]
    pub origin: Option<ProjectOrigin>,
    /// Set on originals whose work moved to another machine.
    #[serde(default)]
    pub moved_to: Option<ProjectOrigin>,
    /// Shared automatically (the folder of a session started from another
    /// machine); removed when the session is gone.
    #[serde(default)]
    pub auto: bool,
}

/// One end of a handoff: a project folder on a machine.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectOrigin {
    pub machine: MachineId,
    pub path: String,
    /// Project name on that machine.
    pub project: String,
    /// Unix seconds.
    pub at: u64,
}

/// What other machines see of a shared project.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectSummary {
    pub name: String,
    pub path: String,
    pub read_only: bool,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub origin: Option<ProjectOrigin>,
    #[serde(default)]
    pub moved_to: Option<ProjectOrigin>,
}

impl From<&ProjectInfo> for ProjectSummary {
    fn from(p: &ProjectInfo) -> Self {
        Self {
            name: p.name.clone(),
            path: p.path.clone(),
            read_only: p.read_only,
            description: p.description.clone(),
            origin: p.origin.clone(),
            moved_to: p.moved_to.clone(),
        }
    }
}

/// A project name derived from a folder (`~/Code/My Shop` → `my-shop`).
pub fn default_name(path: &Path) -> String {
    let base = path
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let slug = slugify(&base);
    if slug == "machine" {
        "project".into()
    } else {
        slug
    }
}

/// Folders this machine shares.
#[derive(Clone)]
pub struct ProjectRegistry {
    path: PathBuf,
    projects: Arc<RwLock<Vec<ProjectInfo>>>,
}

impl ProjectRegistry {
    pub fn load(path: PathBuf) -> Result<Self> {
        let projects = read_json::<Vec<ProjectInfo>>(&path)?.unwrap_or_default();
        Ok(Self {
            path,
            projects: Arc::new(RwLock::new(projects)),
        })
    }

    pub fn list(&self) -> Vec<ProjectInfo> {
        self.projects.read().unwrap().clone()
    }

    /// Projects `machine` may see and mount.
    pub fn visible_to(&self, machine: &MachineId) -> Vec<ProjectSummary> {
        self.list()
            .iter()
            .filter(|p| p.visibility.allows(machine))
            .map(ProjectSummary::from)
            .collect()
    }

    pub fn get(&self, name: &str) -> Option<ProjectInfo> {
        self.list().into_iter().find(|p| p.name == name)
    }

    /// The project whose folder is `path` (exact match).
    pub fn by_path(&self, path: &Path) -> Option<ProjectInfo> {
        let path = canonical(path).ok()?;
        self.list()
            .into_iter()
            .find(|p| Path::new(&p.path) == path.as_path())
    }

    /// `name` for `machine`, if it may use it.
    pub fn for_peer(&self, name: &str, machine: &MachineId) -> Result<ProjectInfo> {
        self.get(name)
            .filter(|p| p.visibility.allows(machine))
            .with_context(|| format!("no project '{name}' shared with you"))
    }

    /// Share (or update) a folder.
    pub fn share(&self, mut project: ProjectInfo) -> Result<ProjectInfo> {
        validate_label(&project.name)?;
        let path = canonical(Path::new(&project.path))?;
        if !path.is_dir() {
            bail!("{} is not a folder", path.display());
        }
        let home = std::env::var_os("HOME").map(PathBuf::from);
        if Some(&path) == home.as_ref() || path == Path::new("/") {
            bail!("share a project folder, not {}", path.display());
        }
        project.path = path.to_string_lossy().to_string();
        {
            let mut projects = self.projects.write().unwrap();
            if let Some(other) = projects
                .iter()
                .find(|p| p.path == project.path && p.name != project.name)
            {
                bail!("{} is already shared as '{}'", project.path, other.name);
            }
            projects.retain(|p| p.name != project.name);
            projects.push(project.clone());
            projects.sort_by(|a, b| a.name.cmp(&b.name));
        }
        self.save()?;
        Ok(project)
    }

    /// Change a shared project in place.
    pub fn update(&self, name: &str, change: impl FnOnce(&mut ProjectInfo)) -> Result<()> {
        {
            let mut projects = self.projects.write().unwrap();
            let project = projects
                .iter_mut()
                .find(|p| p.name == name)
                .with_context(|| format!("no project '{name}'"))?;
            change(project);
        }
        self.save()
    }

    pub fn unshare(&self, name: &str) -> Result<bool> {
        let removed = {
            let mut projects = self.projects.write().unwrap();
            let before = projects.len();
            projects.retain(|p| p.name != name);
            before != projects.len()
        };
        self.save()?;
        Ok(removed)
    }

    /// A name not used yet, based on `base` (`shop`, `shop-2`, ...).
    pub fn free_name(&self, base: &str) -> String {
        let taken: Vec<String> = self.list().into_iter().map(|p| p.name).collect();
        if !taken.iter().any(|n| n == base) {
            return base.to_string();
        }
        (2..)
            .map(|i| format!("{base}-{i}"))
            .find(|n| !taken.contains(n))
            .unwrap()
    }

    fn save(&self) -> Result<()> {
        write_json(&self.path, &*self.projects.read().unwrap())
    }
}

/// Absolute, symlink-free form of `path` (`~` expanded).
pub fn canonical(path: &Path) -> Result<PathBuf> {
    let expanded = match path.strip_prefix("~") {
        Ok(rest) => PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?).join(rest),
        Err(_) => path.to_path_buf(),
    };
    std::fs::canonicalize(&expanded).with_context(|| format!("{} not found", expanded.display()))
}

/// System folders nobody shares as a project.
const SYSTEM_FOLDERS: &[&str] = &[
    "/etc",
    "/private/etc",
    "/System",
    "/Library",
    "/usr",
    "/bin",
    "/sbin",
    "/var/db",
    "/private/var/db",
    "/var/root",
    "/private/var/root",
];

/// Refuse folders that hold more than a project: the home folder and what is
/// above it, its hidden folders (`.ssh`, `.aws`, `.config`) and `Library`,
/// system folders, and Agonso's own (`own`: its data, workshop and mounts).
/// Anything that asks over the control API, agents included, can share a
/// folder with the circle, so the folders with keys in them are not on offer.
pub fn check_shareable(path: &Path, home: Option<&Path>, own: &[PathBuf]) -> Result<()> {
    let refuse = |why: &str| -> Result<()> {
        bail!(
            "{} can't be shared: {why}. Share a project folder.",
            path.display()
        )
    };
    if path.parent().is_none() || path == Path::new("/Users") || path == Path::new("/Volumes") {
        return refuse("it is not one project");
    }
    if SYSTEM_FOLDERS.iter().any(|s| path.starts_with(s)) {
        return refuse("it is a system folder");
    }
    if let Some(home) = home {
        if home.starts_with(path) {
            return refuse("it holds your whole home folder");
        }
        if let Ok(rel) = path.strip_prefix(home)
            && let Some(std::path::Component::Normal(first)) = rel.components().next()
        {
            let first = first.to_string_lossy();
            if first.starts_with('.') || first.eq_ignore_ascii_case("Library") {
                return refuse("settings and keys of your programs live there");
            }
        }
    }
    for folder in own {
        // (A home folder inside Agonso's folder only happens in test setups.)
        let home_inside =
            home.is_some_and(|h| h != folder && h.starts_with(folder) && path.starts_with(h));
        if folder.starts_with(path) || (path.starts_with(folder) && !home_inside) {
            return refuse("it is, or holds, one of Agonso's own folders");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn share_and_visibility() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("My Shop");
        std::fs::create_dir(&folder).unwrap();
        let registry = ProjectRegistry::load(dir.path().join("projects.json")).unwrap();
        let friend = iroh::SecretKey::generate().public();
        let stranger = iroh::SecretKey::generate().public();
        let name = default_name(&folder);
        assert_eq!(name, "my-shop");
        registry
            .share(ProjectInfo {
                name: name.clone(),
                path: folder.to_string_lossy().into(),
                visibility: Visibility::Machines { ids: vec![friend] },
                read_only: false,
                description: None,
                origin: None,
                moved_to: None,
                auto: false,
            })
            .unwrap();
        assert_eq!(registry.visible_to(&friend).len(), 1);
        assert!(registry.visible_to(&stranger).is_empty());
        assert!(registry.for_peer("my-shop", &stranger).is_err());
        assert!(registry.by_path(&folder).is_some());
        assert_eq!(registry.free_name("my-shop"), "my-shop-2");
        // Reload from disk.
        let again = ProjectRegistry::load(dir.path().join("projects.json")).unwrap();
        assert_eq!(again.list().len(), 1);
    }

    #[test]
    fn only_project_folders_are_shareable() {
        let home = Path::new("/Users/ada");
        let own = [
            PathBuf::from("/Users/ada/Library/Application Support/Agonso"),
            PathBuf::from("/Users/ada/Agonso/Workshop"),
            PathBuf::from("/Users/ada/Agonso/Mounts"),
        ];
        let ok = |p: &str| check_shareable(Path::new(p), Some(home), &own).is_ok();
        assert!(ok("/Users/ada/code/site"));
        assert!(ok("/Users/ada/Documents"));
        assert!(ok("/Volumes/Work/site"));
        assert!(ok("/private/tmp/demo"));
        for bad in [
            "/",
            "/Users",
            "/Users/ada",
            "/Users/ada/.ssh",
            "/Users/ada/.config/gh",
            "/Users/ada/Library/Keychains",
            "/Users/ada/Agonso",
            "/Users/ada/Agonso/Workshop/tools",
            "/Users/ada/Agonso/Mounts/studio/site",
            "/etc",
            "/private/etc/ssh",
            "/Volumes",
        ] {
            assert!(!ok(bad), "{bad}");
        }
        // Test setups keep the home folder inside Agonso's.
        let own = [PathBuf::from("/tmp/e2e/studio")];
        let home = Path::new("/tmp/e2e/studio/home");
        assert!(check_shareable(Path::new("/tmp/e2e/studio/home/code"), Some(home), &own).is_ok());
        assert!(check_shareable(Path::new("/tmp/e2e/studio/keys"), Some(home), &own).is_err());
        assert!(check_shareable(Path::new("/tmp/e2e/studio"), Some(home), &own).is_err());
    }
}
