//! Optional external storage of the workshop in a git repository.
//!
//! With `workshop_git_remote` set, the workshop directory is a git work tree
//! (`.git` is hidden, so it never syncs to the circle). Every round commits
//! what changed, merges the remote branch (local content wins conflicts) and
//! pushes. Changes made in the repository elsewhere (e.g. on GitHub) land in
//! the workshop and sync to the circle like local edits. [`super::VERSIONS_DIR`]
//! stays out of the repository: git has the history.
//!
//! Git runs non-interactively with the user's own credentials (SSH keys,
//! credential helper); a remote that needs a password fails with an error
//! instead of waiting for input.

use std::{
    path::Path,
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use serde::{Deserialize, Serialize};

/// Longest a single git command may take (network operations included).
const COMMAND_TIMEOUT: Duration = Duration::from_secs(120);

/// Result of the last round, for the workshop view.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GitState {
    pub remote: String,
    pub branch: String,
    /// Unix time of the last successful round.
    #[serde(default)]
    pub synced_at: Option<u64>,
    /// Short hash of the commit last pushed.
    #[serde(default)]
    pub commit: Option<String>,
    #[serde(default)]
    pub error: Option<String>,
}

/// Accept the usual remote forms only: `https://`, `http://`, `ssh://`,
/// `git://`, `file://`, scp-like `user@host:path`, or an absolute path.
pub fn validate_remote(remote: &str) -> Result<()> {
    let remote = remote.trim();
    ensure!(!remote.is_empty(), "the git remote is empty");
    ensure!(
        !remote.starts_with('-') && !remote.chars().any(|c| c.is_control() || c == ' '),
        "invalid git remote {remote}"
    );
    let scheme_ok = ["https://", "http://", "ssh://", "git://", "file://"]
        .iter()
        .any(|s| remote.starts_with(s));
    let scp_like = !remote.contains("://")
        && remote.split_once(':').is_some_and(|(host, path)| {
            !host.is_empty() && !host.contains('/') && !path.is_empty()
        });
    ensure!(
        scheme_ok || scp_like || remote.starts_with('/'),
        "unsupported git remote {remote} (use https://, ssh://, user@host:path or a path)"
    );
    Ok(())
}

/// Branch names: letters, digits, `-`, `_`, `.`, `/`.
pub fn validate_branch(branch: &str) -> Result<()> {
    ensure!(
        !branch.is_empty()
            && !branch.starts_with(['-', '/', '.'])
            && !branch.contains("..")
            && branch
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "-_./".contains(c)),
        "invalid git branch {branch}"
    );
    Ok(())
}

/// One round: commit local changes, merge the remote branch, push.
/// Returns the short hash of `HEAD` afterwards.
///
/// `withheld` are files the workshop does not sync because they look like
/// secrets: they stay on this disk only, so they are kept out of the
/// repository too (and taken out of it if an earlier round put them in).
pub fn sync(
    dir: &Path,
    remote: &str,
    branch: &str,
    machine: &str,
    withheld: &[String],
) -> Result<String> {
    validate_remote(remote)?;
    validate_branch(branch)?;
    let git = Git { dir };
    if !dir.join(".git").exists() {
        git.run(&["init", "-q"])?;
    }
    git.run(&["symbolic-ref", "HEAD", &format!("refs/heads/{branch}")])?;
    exclude(dir)?;
    match git.output(&["remote", "get-url", "origin"]) {
        Ok(url) if url.trim() == remote => {}
        Ok(_) => git.run(&["remote", "set-url", "origin", remote])?,
        Err(_) => git.run(&["remote", "add", "origin", remote])?,
    }

    git.run(&["add", "-A"])?;
    // Out of the repository: what the workshop holds back, hidden files (the
    // workshop does not sync them, so nothing has looked at them: `.env`,
    // `.netrc`) also when an earlier version of Agonso committed them, and
    // anything about to be committed that reads like a secret.
    let mut out: Vec<String> = withheld.to_vec();
    let tracked = git.output(&["ls-files", "-z"])?;
    out.extend(
        tracked
            .split('\0')
            // (git's own files, `.gitignore` and the like, are no secrets)
            .filter(|p| {
                p.split('/')
                    .any(|part| part.starts_with('.') && !part.starts_with(".git"))
            })
            .map(str::to_string),
    );
    let scanner = super::scan::DefaultScanner::default();
    let staged = git.output(&[
        "diff",
        "--cached",
        "--name-only",
        "--diff-filter=ACMR",
        "-z",
    ])?;
    for path in staged.split('\0').filter(|p| !p.is_empty()) {
        use super::scan::SecretScanner;
        match std::fs::read(dir.join(path)) {
            Ok(bytes) if scanner.scan(path, &bytes).is_none() => {}
            // Unreadable counts as not checked.
            _ => out.push(path.to_string()),
        }
    }
    for path in &out {
        let spec = format!(":(literal){path}");
        git.run(&["rm", "-q", "--cached", "--ignore-unmatch", "--", &spec])?;
    }
    if !git.succeeds(&["diff", "--cached", "--quiet"]) {
        let changed = git.output(&["diff", "--cached", "--name-only"])?;
        let files: Vec<&str> = changed.lines().collect();
        let message = format!(
            "Workshop from {machine}: {}{}",
            files.iter().take(5).copied().collect::<Vec<_>>().join(", "),
            if files.len() > 5 {
                format!(" and {} more", files.len() - 5)
            } else {
                String::new()
            }
        );
        git.commit(&message, machine)?;
    }

    git.run(&["fetch", "-q", "origin"])?;
    let remote_ref = format!("refs/remotes/origin/{branch}");
    if git.succeeds(&["rev-parse", "-q", "--verify", &remote_ref]) {
        let has_head = git.succeeds(&["rev-parse", "-q", "--verify", "HEAD"]);
        if !has_head {
            // An empty workshop adopts the repository as it is.
            git.run(&["reset", "-q", "--hard", &remote_ref])?;
        } else if let Err(err) = git.run(&[
            "-c",
            &format!("user.name=Agonso ({machine})"),
            "-c",
            "user.email=agonso@localhost",
            "merge",
            "-q",
            "--no-edit",
            "-X",
            "ours",
            "--allow-unrelated-histories",
            &remote_ref,
        ]) {
            let _ = git.run(&["merge", "--abort"]);
            return Err(err.context(format!("merging {branch} from the remote")));
        }
    }
    if git.succeeds(&["rev-parse", "-q", "--verify", "HEAD"]) {
        git.run(&["push", "-q", "origin", &format!("HEAD:refs/heads/{branch}")])?;
        git.output(&["rev-parse", "--short", "HEAD"])
            .map(|s| s.trim().to_string())
    } else {
        Ok(String::new())
    }
}

/// Keep Agonso's own folders and macOS litter out of the repository.
fn exclude(dir: &Path) -> Result<()> {
    let file = dir.join(".git/info/exclude");
    // Hidden files are not part of the workshop (it never syncs them).
    let wanted = [
        format!("/{}/", super::VERSIONS_DIR),
        ".DS_Store".into(),
        ".*".into(),
    ];
    let current = std::fs::read_to_string(&file).unwrap_or_default();
    let missing: Vec<&String> = wanted
        .iter()
        .filter(|w| !current.lines().any(|l| l.trim() == w.as_str()))
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let mut text = current;
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    for line in missing {
        text.push_str(line);
        text.push('\n');
    }
    std::fs::write(&file, text).with_context(|| format!("writing {}", file.display()))
}

struct Git<'a> {
    dir: &'a Path,
}

impl Git<'_> {
    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new("git");
        command
            .arg("-C")
            .arg(self.dir)
            .args(["-c", "protocol.ext.allow=never", "-c", "core.quotepath=off"])
            // The repository's own configuration must not run programs here.
            .args([
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "core.fsmonitor=false",
            ])
            .args(args)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes")
            .stdin(Stdio::null());
        command
    }

    fn output(&self, args: &[&str]) -> Result<String> {
        let mut child = self
            .command(args)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .context("running git (is it installed? xcode-select --install)")?;
        let started = Instant::now();
        loop {
            if child.try_wait()?.is_some() {
                break;
            }
            if started.elapsed() > COMMAND_TIMEOUT {
                let _ = child.kill();
                let _ = child.wait();
                bail!("git {} timed out", args.join(" "));
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        let out = child.wait_with_output()?;
        if out.status.success() {
            return Ok(String::from_utf8_lossy(&out.stdout).into_owned());
        }
        let stderr = String::from_utf8_lossy(&out.stderr);
        let message = stderr
            .lines()
            .map(str::trim)
            .rfind(|l| !l.is_empty() && !l.starts_with("hint:"))
            .unwrap_or("failed")
            .to_string();
        Err(anyhow!(
            "git {}: {message}",
            args.first().copied().unwrap_or("")
        ))
    }

    fn run(&self, args: &[&str]) -> Result<()> {
        self.output(args).map(|_| ())
    }

    fn succeeds(&self, args: &[&str]) -> bool {
        self.output(args).is_ok()
    }

    fn commit(&self, message: &str, machine: &str) -> Result<()> {
        self.run(&[
            "-c",
            &format!("user.name=Agonso ({machine})"),
            "-c",
            "user.email=agonso@localhost",
            "commit",
            "-q",
            "--no-verify",
            "-m",
            message,
        ])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remotes_are_validated() {
        for ok in [
            "https://github.com/me/workshop.git",
            "git@github.com:me/workshop.git",
            "ssh://git@host/x.git",
            "/Users/me/workshop.git",
            "file:///tmp/x.git",
        ] {
            validate_remote(ok).unwrap();
        }
        for bad in [
            "",
            "-uhttps://x",
            "ext::sh -c touch",
            "relative/path",
            "a b",
        ] {
            assert!(validate_remote(bad).is_err(), "{bad}");
        }
        validate_branch("main").unwrap();
        assert!(validate_branch("-x").is_err());
        assert!(validate_branch("a..b").is_err());
    }

    #[test]
    fn two_workshops_meet_in_one_repository() {
        let root = tempfile::tempdir().unwrap();
        let remote = root.path().join("remote.git");
        assert!(
            Command::new("git")
                .args(["init", "-q", "--bare"])
                .arg(&remote)
                .status()
                .unwrap()
                .success()
        );
        let remote = remote.display().to_string();
        let (a, b) = (root.path().join("a"), root.path().join("b"));
        std::fs::create_dir_all(a.join(".versions")).unwrap();
        std::fs::create_dir_all(&b).unwrap();
        std::fs::write(a.join("tool.sh"), "echo a\n").unwrap();
        std::fs::write(a.join(".versions/tool@v1.sh"), "echo a\n").unwrap();

        let first = sync(&a, &remote, "main", "A", &[]).unwrap();
        assert!(!first.is_empty());
        // An empty workshop adopts the repository.
        sync(&b, &remote, "main", "B", &[]).unwrap();
        assert_eq!(
            std::fs::read_to_string(b.join("tool.sh")).unwrap(),
            "echo a\n"
        );
        assert!(!b.join(".versions").exists(), "versions stay out of git");

        // Both edit; both changes end up everywhere.
        std::fs::write(b.join("other.md"), "from b\n").unwrap();
        sync(&b, &remote, "main", "B", &[]).unwrap();
        std::fs::write(a.join("tool.sh"), "echo a2\n").unwrap();
        sync(&a, &remote, "main", "A", &[]).unwrap();
        assert_eq!(
            std::fs::read_to_string(a.join("other.md")).unwrap(),
            "from b\n"
        );
        sync(&b, &remote, "main", "B", &[]).unwrap();
        assert_eq!(
            std::fs::read_to_string(b.join("tool.sh")).unwrap(),
            "echo a2\n"
        );

        // A file the workshop withholds never reaches the repository, and one
        // that got there earlier is taken out; it stays on the disk it is on.
        std::fs::write(a.join("keys.sh"), "TOKEN=1\n").unwrap();
        sync(&a, &remote, "main", "A", &["keys.sh".into()]).unwrap();
        sync(&b, &remote, "main", "B", &[]).unwrap();
        assert!(a.join("keys.sh").exists());
        assert!(!b.join("keys.sh").exists());
        sync(&a, &remote, "main", "A", &["tool.sh".into()]).unwrap();
        sync(&b, &remote, "main", "B", &[]).unwrap();
        assert!(a.join("tool.sh").exists());
        assert!(!b.join("tool.sh").exists());

        // Hidden files and files that read like a secret stay out as well,
        // also when nobody listed them.
        std::fs::write(a.join(".env"), "PASSWORD=hunter2\n").unwrap();
        std::fs::create_dir_all(a.join("conf")).unwrap();
        std::fs::write(a.join("conf/.netrc"), "machine x login y password z\n").unwrap();
        std::fs::write(
            a.join("deploy.sh"),
            "export SECRET_KEY=wJalrXUtnFEMIK7MDENGbPxRfiCYEXAMPLEKEY\n",
        )
        .unwrap();
        std::fs::write(a.join("fine.md"), "nothing to see\n").unwrap();
        sync(&a, &remote, "main", "A", &[]).unwrap();
        sync(&b, &remote, "main", "B", &[]).unwrap();
        assert!(b.join("fine.md").exists());
        assert!(!b.join(".env").exists());
        assert!(!b.join("conf/.netrc").exists());
        assert!(!b.join("deploy.sh").exists());
        assert!(a.join(".env").exists() && a.join("deploy.sh").exists());
    }
}
