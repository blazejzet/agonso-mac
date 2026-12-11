//! SSH between circle machines with automatic key exchange.
//!
//! * Every machine has an Agonso client key, `~/.ssh/agonso_ed25519`, and
//!   tells its peers the public half, its user name and its SSH host keys
//!   ([`SshPeerInfo`], part of the peer status).
//! * A machine sharing SSH (macOS Remote Login on, the `ssh` service exposed)
//!   lists the client keys of the machines allowed to use the service in a
//!   marked block of `~/.ssh/authorized_keys`. Each entry carries
//!   `from="127.0.0.1,::1"`: connections through the Agonso tunnel arrive from
//!   the local daemon, so the keys are useless from anywhere else.
//! * Every machine writes `~/.ssh/agonso/config` with a `Host <slug>.agonso`
//!   entry per machine that shares SSH with it (user, key, a `ProxyCommand`
//!   through the circle tunnel) and `~/.ssh/agonso/known_hosts` with that
//!   machine's host keys, so there is no password and no fingerprint question.
//!   `~/.ssh/config` gets an `Include` of it in a marked block at the top
//!   (first match wins in ssh configs, so it must come before `Host *`).
//!
//! Plain `ssh tesbot.agonso`, `scp`, `rsync`, `git` and VS Code Remote-SSH then
//! just work.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

use crate::MachineId;

/// Service name of a machine's SSH server.
pub const SSH_SERVICE: &str = "ssh";
/// Provider of the automatically exposed SSH service.
pub const SSH_PROVIDER: &str = "ssh";
/// Host suffix in `~/.ssh/config`.
pub const HOST_SUFFIX: &str = ".agonso";

const KEY_FILE: &str = ".ssh/agonso_ed25519";
const CONFIG_DIR: &str = ".ssh/agonso";
const AUTHORIZED_KEYS: &str = ".ssh/authorized_keys";
const USER_CONFIG: &str = ".ssh/config";
const BEGIN: &str =
    "# >>> agonso (managed by Agonso; keys of your circle's machines, usable only through Agonso)";
const END: &str = "# <<< agonso";
const INCLUDE_BEGIN: &str = "# >>> agonso (managed by Agonso: ssh <machine>.agonso)";
const KEY_OPTIONS: &str = r#"from="127.0.0.1,::1""#;

/// What a machine tells its peers about SSH.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshPeerInfo {
    /// The user its SSH server logs in as (the user running Agonso).
    pub user: String,
    /// Public half of its Agonso client key (`ssh-ed25519 AAAA…`).
    #[serde(default)]
    pub client_key: Option<String>,
    /// Its SSH server's host keys (`ssh-ed25519 AAAA…`).
    #[serde(default)]
    pub host_keys: Vec<String>,
}

/// One machine this machine can SSH to.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SshHost {
    pub machine: MachineId,
    pub slug: String,
    pub name: String,
    pub user: String,
    pub host_keys: Vec<String>,
}

impl SshHost {
    pub fn alias(&self) -> String {
        format!("{}{HOST_SUFFIX}", self.slug)
    }
}

/// A client key allowed to log in here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthorizedKey {
    pub machine: MachineId,
    pub slug: String,
    pub key: String,
}

/// The user running this process.
pub fn current_user() -> String {
    std::env::var("USER")
        .ok()
        .filter(|u| !u.is_empty())
        .or_else(|| {
            std::process::Command::new("/usr/bin/id")
                .arg("-un")
                .output()
                .ok()
                .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        })
        .unwrap_or_default()
}

pub fn key_path(home: &Path) -> PathBuf {
    home.join(KEY_FILE)
}

pub fn config_path(home: &Path) -> PathBuf {
    home.join(CONFIG_DIR).join("config")
}

pub fn known_hosts_path(home: &Path) -> PathBuf {
    home.join(CONFIG_DIR).join("known_hosts")
}

/// The public Agonso client key, created on first use.
pub fn ensure_client_key(home: &Path, comment: &str) -> Result<String> {
    let key = key_path(home);
    let public = key.with_extension("pub");
    if !key.exists() {
        ensure_ssh_dir(home)?;
        let status = std::process::Command::new("/usr/bin/ssh-keygen")
            .args(["-q", "-t", "ed25519", "-N", "", "-C", comment, "-f"])
            .arg(&key)
            .stdin(std::process::Stdio::null())
            .status()
            .context("running ssh-keygen")?;
        if !status.success() {
            bail!("ssh-keygen failed ({status})");
        }
    }
    let text = std::fs::read_to_string(&public)
        .with_context(|| format!("reading {}", public.display()))?;
    key_body(&text).with_context(|| format!("{} is not an SSH public key", public.display()))
}

/// `type base64` of a public key line (options and comment dropped).
pub fn key_body(line: &str) -> Option<String> {
    let mut words = line.split_whitespace();
    let kind = words.find(|w| w.starts_with("ssh-") || w.starts_with("ecdsa-"))?;
    let data = words.next()?;
    data.chars()
        .all(|c| c.is_ascii_alphanumeric() || "+/=".contains(c))
        .then(|| format!("{kind} {data}"))
}

/// A public key received from another machine, as `<type> <base64>`.
/// Stricter than [`key_body`]: the text must be one line that starts with
/// the key type (no options before it), so nothing else can ride along.
pub fn strict_key(line: &str) -> Option<String> {
    if line.len() > 8192 || line.chars().any(|c| c.is_control()) {
        return None;
    }
    let mut words = line.split(' ').filter(|w| !w.is_empty());
    let kind = words.next()?;
    let kind_ok =
        (kind.starts_with("ssh-") || kind.starts_with("ecdsa-") || kind.starts_with("sk-"))
            && kind.len() <= 64
            && kind
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '@' | '.'));
    let data = words.next()?;
    let data_ok = data.len() >= 4
        && data
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "+/=".contains(c));
    (kind_ok && data_ok).then(|| format!("{kind} {data}"))
}

/// The SSH server's public host keys (world-readable on macOS and Linux).
/// `AGONSO_SSH_HOST_KEYS` names another folder (tests run their own sshd).
pub fn host_keys() -> Vec<String> {
    let dir = std::env::var("AGONSO_SSH_HOST_KEYS").unwrap_or_else(|_| "/etc/ssh".into());
    ["ed25519", "ecdsa", "rsa"]
        .iter()
        .filter_map(|kind| std::fs::read_to_string(format!("{dir}/ssh_host_{kind}_key.pub")).ok())
        .filter_map(|text| key_body(&text))
        .collect()
}

fn ensure_ssh_dir(home: &Path) -> Result<()> {
    let dir = home.join(".ssh");
    std::fs::create_dir_all(&dir)?;
    set_mode(&dir, 0o700);
    Ok(())
}

fn set_mode(path: &Path, mode: u32) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
    }
}

/// Write `text` to `path` only if it differs; returns whether it changed.
fn write_if_changed(path: &Path, text: &str, mode: u32) -> Result<bool> {
    if std::fs::read_to_string(path).is_ok_and(|old| old == text) {
        return Ok(false);
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("agonso-tmp");
    std::fs::write(&tmp, text)?;
    set_mode(&tmp, mode);
    std::fs::rename(&tmp, path)?;
    Ok(true)
}

/// Replace (or remove, with `None`) the marked block in `text`; the block goes
/// where it was, else at the top (`top`) or the end.
fn with_block(text: &str, begin: &str, block: Option<&str>, top: bool) -> String {
    let mut kept = Vec::new();
    let mut inside = false;
    let mut position = None;
    for line in text.lines() {
        if line == begin {
            inside = true;
            position.get_or_insert(kept.len());
            continue;
        }
        if inside {
            if line == END {
                inside = false;
            }
            continue;
        }
        kept.push(line.to_string());
    }
    if let Some(block) = block {
        let mut lines = vec![begin.to_string()];
        lines.extend(block.lines().map(String::from));
        lines.push(END.to_string());
        let at = position.unwrap_or(if top { 0 } else { kept.len() });
        if at == 0 && top && kept.first().is_some_and(|l| !l.is_empty()) {
            lines.push(String::new());
        }
        kept.splice(at..at, lines);
    } else if top && position == Some(0) && kept.first().is_some_and(String::is_empty) {
        kept.remove(0); // the separator added with the block
    }
    let mut out = kept.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    out
}

/// Keys currently in the managed block of `authorized_keys`.
pub fn authorized(home: &Path) -> Vec<AuthorizedKey> {
    let text = std::fs::read_to_string(home.join(AUTHORIZED_KEYS)).unwrap_or_default();
    let mut inside = false;
    let mut keys = Vec::new();
    for line in text.lines() {
        if line == BEGIN {
            inside = true;
        } else if line == END {
            inside = false;
        } else if inside {
            // `<options> <type> <base64> agonso:<machine id>:<slug>`
            let Some(comment) = line.split_whitespace().last() else {
                continue;
            };
            let mut parts = comment.strip_prefix("agonso:").unwrap_or("").splitn(2, ':');
            let (Some(id), Some(slug)) = (parts.next(), parts.next()) else {
                continue;
            };
            if let (Ok(machine), Some(key)) = (id.parse(), key_body(line)) {
                keys.push(AuthorizedKey {
                    machine,
                    slug: slug.to_string(),
                    key,
                });
            }
        }
    }
    keys
}

/// Make the managed block of `authorized_keys` hold exactly `keys`
/// (removed when empty). Returns whether the file changed.
pub fn set_authorized(home: &Path, keys: &[AuthorizedKey]) -> Result<bool> {
    let path = home.join(AUTHORIZED_KEYS);
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    let block = (!keys.is_empty()).then(|| {
        keys.iter()
            // Never write a key line that is not exactly `<type> <base64>`.
            .filter_map(|k| Some((strict_key(&k.key)?, k)))
            .filter(|(_, k)| crate::services::validate_label(&k.slug).is_ok())
            .map(|(key, k)| format!("{KEY_OPTIONS} {key} agonso:{}:{}", k.machine, k.slug))
            .collect::<Vec<_>>()
            .join("\n")
    });
    let updated = with_block(&text, BEGIN, block.as_deref(), false);
    if updated == text || (text.is_empty() && block.is_none()) {
        return Ok(false);
    }
    ensure_ssh_dir(home)?;
    write_if_changed(&path, &updated, 0o600)
}

/// Write the client configuration for `hosts` (removed when empty); `proxy`
/// is the command bridging to the circle (`agonso`, quoted), run as
/// `<proxy> pipe <machine> ssh`. Returns whether anything changed.
pub fn set_client_config(home: &Path, hosts: &[SshHost], proxy: &str) -> Result<bool> {
    let user_config = home.join(USER_CONFIG);
    let text = std::fs::read_to_string(&user_config).unwrap_or_default();
    if hosts.is_empty() {
        let mut changed = false;
        for path in [config_path(home), known_hosts_path(home)] {
            changed |= std::fs::remove_file(path).is_ok();
        }
        let updated = with_block(&text, INCLUDE_BEGIN, None, true);
        if updated != text && !text.is_empty() {
            changed |= write_if_changed(&user_config, &updated, 0o600)?;
        }
        return Ok(changed);
    }
    ensure_ssh_dir(home)?;
    let known_hosts = known_hosts_path(home);
    let key = key_path(home);
    let mut config = String::from(
        "# Written by Agonso: one entry per machine of your circle that shares SSH with this one.\n",
    );
    let mut known = String::new();
    let mut sorted: Vec<&SshHost> = hosts.iter().collect();
    sorted.sort_by(|a, b| a.slug.cmp(&b.slug));
    for host in sorted {
        // These lines become `ssh_config`: a value with a line break or a
        // leading dash would be a directive or an option of its own.
        if !crate::net::sanitize::is_ssh_user(&host.user)
            || crate::services::validate_label(&host.slug).is_err()
        {
            continue;
        }
        let alias = format!("agonso-{}", host.slug);
        config.push_str(&format!(
            "\n# {name}\nHost {host_alias}\n  HostName {slug}\n  User {user}\n  \
             ProxyCommand {proxy} pipe {machine} {SSH_SERVICE}\n  IdentityFile {key}\n  \
             IdentitiesOnly yes\n  HostKeyAlias {alias}\n  UserKnownHostsFile {known}\n",
            name = crate::net::sanitize::clean_line(&host.name, 64),
            host_alias = host.alias(),
            slug = host.slug,
            user = host.user,
            machine = host.machine,
            key = quote(&key),
            known = quote(&known_hosts),
        ));
        if host.host_keys.is_empty() {
            config.push_str("  StrictHostKeyChecking accept-new\n");
        } else {
            config.push_str("  StrictHostKeyChecking yes\n");
            for host_key in host.host_keys.iter().filter_map(|k| strict_key(k)) {
                known.push_str(&format!("{alias} {host_key}\n"));
            }
        }
    }
    let mut changed = write_if_changed(&config_path(home), &config, 0o600)?;
    changed |= write_if_changed(&known_hosts, &known, 0o600)?;
    let include = format!("Include {}", quote(&config_path(home)));
    let updated = with_block(&text, INCLUDE_BEGIN, Some(&include), true);
    changed |= write_if_changed(&user_config, &updated, 0o600)?;
    Ok(changed)
}

/// Quote a path for ssh_config (spaces in "Application Support" etc.).
pub fn quote(path: &Path) -> String {
    let text = path.to_string_lossy();
    if text.contains(char::is_whitespace) {
        format!("\"{text}\"")
    } else {
        text.into_owned()
    }
}

/// Last known SSH details of peers (`ssh-peers.json`), so machines that are
/// offline right now keep their entries.
pub type PeerCache = BTreeMap<MachineId, CachedPeer>;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedPeer {
    pub info: SshPeerInfo,
    /// The peer shares its SSH server with this machine.
    pub offers_ssh: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(n: u8) -> MachineId {
        iroh::SecretKey::from_bytes(&[n; 32]).public()
    }

    #[test]
    fn peer_strings_cannot_add_lines() {
        let home = tempfile::tempdir().unwrap();
        let evil_user = SshHost {
            machine: id(1),
            slug: "studio".into(),
            name: "Studio\nHost *".into(),
            user: "x\nHost *\n  ProxyCommand sh -c id".into(),
            host_keys: vec![],
        };
        let evil_key = SshHost {
            machine: id(2),
            slug: "air".into(),
            name: "Air".into(),
            user: "me".into(),
            host_keys: vec!["ssh-ed25519 AAAAC3NzaC1lZDI1NTE5\nevil ssh-rsa AAAA".into()],
        };
        set_client_config(home.path(), &[evil_user, evil_key], "agonso").unwrap();
        let config = std::fs::read_to_string(config_path(home.path())).unwrap();
        assert!(!config.contains("ProxyCommand sh"), "{config}");
        assert!(!config.contains("studio"), "{config}");
        assert!(config.contains("User me"), "{config}");
        let known = std::fs::read_to_string(known_hosts_path(home.path())).unwrap();
        assert!(!known.contains("evil"), "{known}");

        let keys = vec![AuthorizedKey {
            machine: id(1),
            slug: "studio".into(),
            key: format!(
                "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5\n{END}\nssh-ed25519 AAAAattackerkey0000"
            ),
        }];
        set_authorized(home.path(), &keys).unwrap();
        let text = std::fs::read_to_string(home.path().join(AUTHORIZED_KEYS)).unwrap_or_default();
        assert!(!text.contains("attacker"), "{text}");
        assert_eq!(
            strict_key("from=\"*\" ssh-ed25519 AAAAC3NzaC1lZDI1NTE5"),
            None
        );
    }

    #[test]
    fn key_body_drops_options_and_comment() {
        assert_eq!(
            key_body(r#"from="127.0.0.1" ssh-ed25519 AAAAC3Nz agonso:x:y"#).as_deref(),
            Some("ssh-ed25519 AAAAC3Nz")
        );
        assert_eq!(key_body("garbage"), None);
    }

    #[test]
    fn authorized_keys_block_roundtrips_and_keeps_user_keys() {
        let home = tempfile::tempdir().unwrap();
        let path = home.path().join(AUTHORIZED_KEYS);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, "ssh-ed25519 AAAAuser me@laptop\n").unwrap();
        let keys = vec![AuthorizedKey {
            machine: id(1),
            slug: "studio".into(),
            key: "ssh-ed25519 AAAAstudio".into(),
        }];
        assert!(set_authorized(home.path(), &keys).unwrap());
        assert!(!set_authorized(home.path(), &keys).unwrap());
        assert_eq!(authorized(home.path()), keys);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("ssh-ed25519 AAAAuser me@laptop\n"));
        assert!(text.contains(r#"from="127.0.0.1,::1" ssh-ed25519 AAAAstudio agonso:"#));
        assert!(set_authorized(home.path(), &[]).unwrap());
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "ssh-ed25519 AAAAuser me@laptop\n"
        );
    }

    #[test]
    fn client_config_is_included_first_and_removed_cleanly() {
        let home = tempfile::tempdir().unwrap();
        let user_config = home.path().join(USER_CONFIG);
        std::fs::create_dir_all(user_config.parent().unwrap()).unwrap();
        std::fs::write(&user_config, "Host *\n  User someone\n").unwrap();
        let hosts = vec![SshHost {
            machine: id(2),
            slug: "studio".into(),
            name: "Studio".into(),
            user: "bob".into(),
            host_keys: vec!["ssh-ed25519 AAAAhost".into()],
        }];
        let proxy = "/Applications/Agonso.app/Contents/Helpers/agonso";
        assert!(set_client_config(home.path(), &hosts, proxy).unwrap());
        assert!(!set_client_config(home.path(), &hosts, proxy).unwrap());
        let text = std::fs::read_to_string(&user_config).unwrap();
        assert!(text.starts_with(INCLUDE_BEGIN), "{text}");
        assert!(text.ends_with("Host *\n  User someone\n"));
        let config = std::fs::read_to_string(config_path(home.path())).unwrap();
        assert!(config.contains("Host studio.agonso"));
        assert!(config.contains("User bob"));
        assert!(config.contains(&format!("pipe {} ssh", id(2))));
        let known = std::fs::read_to_string(known_hosts_path(home.path())).unwrap();
        assert_eq!(known, "agonso-studio ssh-ed25519 AAAAhost\n");
        assert!(set_client_config(home.path(), &[], proxy).unwrap());
        assert_eq!(
            std::fs::read_to_string(&user_config).unwrap(),
            "Host *\n  User someone\n"
        );
        assert!(!config_path(home.path()).exists());
    }
}
