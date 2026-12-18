//! Installing a downloaded release in place of the running one.
//!
//! What gets replaced depends on how Agonso was installed, which is read off
//! the daemon's own executable path ([`InstallTarget::detect`]):
//!
//! * `…/Agonso.app/Contents/Helpers/agonso` — the menu bar app: the whole
//!   bundle is swapped for the new one (atomic renames in the same folder);
//! * a standalone `agonso` binary — replaced by the new binary;
//! * Homebrew — left to `brew upgrade`;
//! * development builds and phones — not updated.
//!
//! Before anything is swapped, the new code must carry a valid signature
//! and, when the installed copy is signed by a developer team, the same team.
//! (The archive itself was already checked against the signed manifest.)

use std::{
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result, bail, ensure};

use super::manifest::{ReleaseManifest, artifacts};

/// How this copy of Agonso is installed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallTarget {
    /// The menu bar app bundle (`…/Agonso.app`).
    AppBundle { bundle: PathBuf },
    /// A standalone CLI binary.
    Binary { path: PathBuf },
    /// Installed and upgraded by Homebrew.
    Homebrew { path: PathBuf },
    /// Can't be updated in place (with a reason for the user).
    Unsupported { reason: String },
}

impl InstallTarget {
    /// Classify the installation from the daemon's executable path.
    pub fn detect(exe: &Path) -> Self {
        let exe = exe.canonicalize().unwrap_or_else(|_| exe.to_path_buf());
        let text = exe.to_string_lossy();
        if let Some(bundle) = enclosing_app_bundle(&exe) {
            return Self::AppBundle { bundle };
        }
        if text.contains("/Cellar/") || text.contains("/homebrew/") {
            return Self::Homebrew { path: exe };
        }
        let cargo_build = text.contains("/target/debug/")
            || text.contains("/target/release/")
            || (text.contains("/target/")
                && (text.contains("-apple-darwin/") || text.contains("-linux-gnu/")));
        if cargo_build {
            return Self::Unsupported {
                reason: "this is a development build — rebuild it from source".into(),
            };
        }
        Self::Binary { path: exe }
    }

    /// Short id for the control API: `app`, `binary`, `homebrew`, `unsupported`.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::AppBundle { .. } => "app",
            Self::Binary { .. } => "binary",
            Self::Homebrew { .. } => "homebrew",
            Self::Unsupported { .. } => "unsupported",
        }
    }

    pub fn path(&self) -> Option<&Path> {
        match self {
            Self::AppBundle { bundle } => Some(bundle),
            Self::Binary { path } | Self::Homebrew { path } => Some(path),
            Self::Unsupported { .. } => None,
        }
    }

    /// The manifest artifact this target installs from.
    pub fn artifact_key(&self) -> Option<&'static str> {
        match self {
            Self::AppBundle { .. } => Some(artifacts::MACOS_APP),
            Self::Binary { .. } => artifacts::this_cli(),
            _ => None,
        }
    }

    /// Why this target can't be updated automatically, if it can't.
    pub fn blocker(&self) -> Option<String> {
        match self {
            Self::AppBundle { bundle } => {
                let parent = bundle.parent()?;
                (!dir_is_writable(parent)).then(|| {
                    format!(
                        "no permission to replace {} — download the new version from the website",
                        bundle.display()
                    )
                })
            }
            Self::Binary { path } => {
                let parent = path.parent()?;
                (!dir_is_writable(parent)).then(|| {
                    format!(
                        "no permission to replace {} — reinstall it manually",
                        path.display()
                    )
                })
            }
            Self::Homebrew { .. } => {
                Some("installed with Homebrew — run `brew upgrade agonso`".into())
            }
            Self::Unsupported { reason } => Some(reason.clone()),
        }
    }

    /// Install `archive` (already verified against `manifest`). Blocking.
    pub fn install(&self, archive: &Path, manifest: &ReleaseManifest) -> Result<()> {
        if let Some(reason) = self.blocker() {
            bail!(reason);
        }
        match self {
            Self::AppBundle { bundle } => install_app(bundle, archive, &manifest.version),
            Self::Binary { path } => install_binary(path, archive, &manifest.version),
            _ => unreachable!("blocker() covers the other targets"),
        }
    }

    /// Remove leftovers of earlier updates (old bundles, staging folders).
    pub fn clean_leftovers(&self) {
        let Some(dir) = self.path().and_then(Path::parent) else {
            return;
        };
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with(STAGING_PREFIX) || name.contains(OLD_MARKER) {
                let _ = std::fs::remove_dir_all(entry.path());
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
}

const STAGING_PREFIX: &str = ".agonso-update-";
const OLD_MARKER: &str = ".agonso-old-";

/// `…/X.app` when `exe` is `X.app/Contents/{Helpers,Resources,MacOS}/agonso`.
pub(crate) fn enclosing_app_bundle(exe: &Path) -> Option<PathBuf> {
    let folder = exe.parent()?;
    let contents = folder.parent()?;
    let bundle = contents.parent()?;
    let is_bundle = matches!(
        folder.file_name()?.to_str()?,
        "Helpers" | "Resources" | "MacOS"
    ) && contents.file_name()? == "Contents"
        && bundle.extension()? == "app";
    is_bundle.then(|| bundle.to_path_buf())
}

fn dir_is_writable(dir: &Path) -> bool {
    let probe = dir.join(format!("{STAGING_PREFIX}probe-{}", std::process::id()));
    let ok = std::fs::write(&probe, b"").is_ok();
    let _ = std::fs::remove_file(&probe);
    ok
}

/// A fresh staging folder next to `target`, so the final move is a rename.
fn staging_dir(target: &Path, version: &str) -> Result<PathBuf> {
    let parent = target.parent().context("target has no parent folder")?;
    let dir = parent.join(format!("{STAGING_PREFIX}{version}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).with_context(|| format!("creating {}", dir.display()))?;
    Ok(dir)
}

fn run(program: &str, args: &[&std::ffi::OsStr]) -> Result<std::process::Output> {
    let output = Command::new(program)
        .args(args)
        .output()
        .with_context(|| format!("running {program}"))?;
    Ok(output)
}

fn run_ok(program: &str, args: &[&std::ffi::OsStr]) -> Result<String> {
    let output = run(program, args)?;
    ensure!(
        output.status.success(),
        "{program} failed: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

/// Value of a key in a bundle's Info.plist.
fn plist_value(bundle: &Path, key: &str) -> Result<String> {
    let plist = bundle.join("Contents/Info.plist");
    run_ok(
        "/usr/bin/plutil",
        &[
            "-extract".as_ref(),
            key.as_ref(),
            "raw".as_ref(),
            "-o".as_ref(),
            "-".as_ref(),
            plist.as_os_str(),
        ],
    )
}

/// The signing team of `path` (`None` for ad-hoc or unsigned code).
#[cfg(target_os = "macos")]
fn team_id(path: &Path) -> Option<String> {
    let output = run(
        "/usr/bin/codesign",
        &["-dv".as_ref(), "--verbose=2".as_ref(), path.as_os_str()],
    )
    .ok()?;
    // codesign prints the details on stderr.
    String::from_utf8_lossy(&output.stderr)
        .lines()
        .find_map(|line| line.strip_prefix("TeamIdentifier="))
        .map(str::trim)
        .filter(|team| !team.is_empty() && *team != "not set")
        .map(String::from)
}

/// Linux has no code signatures: the release manifest is signed (ed25519)
/// and names the archive's SHA-256, which the download was checked against.
#[cfg(not(target_os = "macos"))]
fn verify_signature(_new: &Path, _current: &Path) -> Result<()> {
    Ok(())
}

/// The new code is validly signed: by this edition's developer team when it
/// has one (whatever the installed copy is signed with: a copy that lost its
/// signature must not accept anybody's), else by the installed copy's team.
#[cfg(target_os = "macos")]
fn verify_signature(new: &Path, current: &Path) -> Result<()> {
    run_ok(
        "/usr/bin/codesign",
        &[
            "--verify".as_ref(),
            "--deep".as_ref(),
            "--strict".as_ref(),
            new.as_os_str(),
        ],
    )
    .context("the downloaded update is not validly signed")?;
    let expected = crate::edition::SIGNING_TEAM
        .map(String::from)
        .or_else(|| team_id(current));
    if let Some(team) = expected {
        let new_team = team_id(new);
        ensure!(
            new_team.as_deref() == Some(team.as_str()),
            "the update is signed by {} but team {team} is expected",
            new_team.as_deref().unwrap_or("no team")
        );
    }
    Ok(())
}

fn install_app(bundle: &Path, archive: &Path, version: &str) -> Result<()> {
    let staging = staging_dir(bundle, version)?;
    let result = (|| {
        run_ok(
            "/usr/bin/ditto",
            &[
                "-x".as_ref(),
                "-k".as_ref(),
                archive.as_os_str(),
                staging.as_os_str(),
            ],
        )
        .context("unpacking the update")?;
        let new_app = std::fs::read_dir(&staging)?
            .flatten()
            .map(|e| e.path())
            .find(|p| p.extension().is_some_and(|e| e == "app"))
            .context("the update archive contains no app")?;

        let new_version = plist_value(&new_app, "CFBundleShortVersionString")?;
        ensure!(
            new_version == version,
            "the downloaded app is version {new_version}, expected {version}"
        );
        let current_id = plist_value(bundle, "CFBundleIdentifier")?;
        let new_id = plist_value(&new_app, "CFBundleIdentifier")?;
        ensure!(
            new_id == current_id,
            "the downloaded app is {new_id}, not {current_id}"
        );
        verify_signature(&new_app, bundle)?;

        // Swap with two renames in the same folder; roll back if the second fails.
        // The old bundle stays until the next start (the running app still uses it).
        let name = bundle
            .file_name()
            .context("bundle has no name")?
            .to_string_lossy();
        let old = bundle.with_file_name(format!(".{name}{OLD_MARKER}{}", std::process::id()));
        std::fs::rename(bundle, &old)
            .with_context(|| format!("moving {} aside", bundle.display()))?;
        if let Err(err) = std::fs::rename(&new_app, bundle) {
            let _ = std::fs::rename(&old, bundle);
            return Err(err).context("moving the new app into place");
        }
        // Let Finder and Launch Services pick up the new version (best effort).
        let _ = run(
            "/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister",
            &["-f".as_ref(), bundle.as_os_str()],
        );
        Ok(())
    })();
    let _ = std::fs::remove_dir_all(&staging);
    result
}

fn install_binary(path: &Path, archive: &Path, version: &str) -> Result<()> {
    let staging = staging_dir(path, version)?;
    let result = (|| {
        run_ok(
            "/usr/bin/tar",
            &[
                "-xzf".as_ref(),
                archive.as_os_str(),
                "-C".as_ref(),
                staging.as_os_str(),
            ],
        )
        .context("unpacking the update")?;
        let new_binary = walkdir::WalkDir::new(&staging)
            .max_depth(3)
            .into_iter()
            .flatten()
            .map(|e| e.into_path())
            .find(|p| p.is_file() && p.file_name().is_some_and(|n| n == "agonso"))
            .context("the update archive contains no agonso binary")?;
        verify_signature(&new_binary, path)?;
        let reported = run_ok(
            "/bin/sh",
            &[
                "-c".as_ref(),
                "\"$0\" --version".as_ref(),
                new_binary.as_os_str(),
            ],
        )
        .context("running the downloaded binary")?;
        ensure!(
            reported.split_whitespace().any(|word| word == version),
            "the downloaded binary reports '{reported}', expected {version}"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&new_binary, std::fs::Permissions::from_mode(0o755))?;
        }
        // rename() replaces the file atomically; the running daemon keeps its copy.
        std::fs::rename(&new_binary, path)
            .with_context(|| format!("replacing {}", path.display()))?;
        Ok(())
    })();
    let _ = std::fs::remove_dir_all(&staging);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_install_kinds() {
        assert_eq!(
            InstallTarget::detect(Path::new(
                "/Applications/Agonso.app/Contents/Helpers/agonso"
            )),
            InstallTarget::AppBundle {
                bundle: "/Applications/Agonso.app".into()
            }
        );
        assert_eq!(
            InstallTarget::detect(Path::new("/opt/homebrew/Cellar/agonso/0.3.0/bin/agonso")).kind(),
            "homebrew"
        );
        assert_eq!(
            InstallTarget::detect(Path::new("/src/agonso/core/target/release/agonso")).kind(),
            "unsupported"
        );
        assert_eq!(
            InstallTarget::detect(Path::new("/usr/local/libexec/agonso")).kind(),
            "binary"
        );
    }

    /// Swaps a real app bundle. Run with
    /// `AGONSO_TEST_APP=build/Agonso.app cargo test -p agonso-core -- --ignored app_bundle_swap`.
    #[test]
    #[ignore = "needs a built Agonso.app (AGONSO_TEST_APP)"]
    fn app_bundle_swap() {
        let app = PathBuf::from(std::env::var("AGONSO_TEST_APP").expect("AGONSO_TEST_APP"));
        let version = plist_value(&app, "CFBundleShortVersionString").unwrap();
        let dir = tempfile::tempdir().unwrap();
        // The "installed" copy: same app, but claiming an older version.
        let installed = dir.path().join("Agonso.app");
        run_ok("/usr/bin/ditto", &[app.as_os_str(), installed.as_os_str()]).unwrap();
        let plist = installed.join("Contents/Info.plist");
        run_ok(
            "/usr/bin/plutil",
            &[
                "-replace".as_ref(),
                "CFBundleShortVersionString".as_ref(),
                "-string".as_ref(),
                "0.0.1".as_ref(),
                plist.as_os_str(),
            ],
        )
        .unwrap();
        let archive = dir.path().join("update.zip");
        run_ok(
            "/usr/bin/ditto",
            &[
                "-c".as_ref(),
                "-k".as_ref(),
                "--keepParent".as_ref(),
                app.as_os_str(),
                archive.as_os_str(),
            ],
        )
        .unwrap();

        let target = InstallTarget::detect(&installed.join("Contents/Helpers/agonso"));
        assert_eq!(target.kind(), "app");
        // A wrong expected version is refused and leaves the installed copy alone.
        assert!(install_app(&installed, &archive, "9.9.9").is_err());
        assert_eq!(
            plist_value(&installed, "CFBundleShortVersionString").unwrap(),
            "0.0.1"
        );

        install_app(&installed, &archive, &version).unwrap();
        assert_eq!(
            plist_value(&installed, "CFBundleShortVersionString").unwrap(),
            version
        );
        target.clean_leftovers();
        let names: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        assert_eq!(
            names.iter().filter(|n| n.starts_with('.')).count(),
            0,
            "{names:?}"
        );
    }
}
