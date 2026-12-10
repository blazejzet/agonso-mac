//! Small helpers shared across modules.

use std::path::Path;

use anyhow::{Context, Result};
use serde::{Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};

/// Seconds since the Unix epoch.
pub fn now_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

/// Lowercase hex SHA-256 of `data`.
pub fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

/// Turn a human name ("Błażej's Mac Studio") into a DNS-label-like slug
/// ("blazejs-mac-studio") used for `service.machine` style names.
pub fn slugify(name: &str) -> String {
    let mut out = String::new();
    let mut last_dash = true;
    for ch in name.chars().flat_map(fold_diacritic) {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            last_dash = false;
        } else if (ch == '\'' || ch == '\u{2019}') && !last_dash {
            // drop apostrophes: "Bob's" -> "bobs"
        } else if !last_dash {
            out.push('-');
            last_dash = true;
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "machine".to_string()
    } else {
        trimmed.chars().take(40).collect()
    }
}

/// How user input matched a machine (see [`match_machine`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MachineMatch {
    /// The name, slug, id or an id prefix (6+ characters).
    Exact(usize),
    /// A unique part of a name or slug ("studio" → "studio-dom").
    Partial(usize),
    None,
    Ambiguous,
}

/// Find `input` among `candidates` (`(id, name)`): first exactly (name, slug,
/// id, id prefix of 6+ characters), then as a unique part of a slug (3+
/// characters). Returns the index into `candidates`.
pub fn match_machine(input: &str, candidates: &[(String, String)]) -> MachineMatch {
    let lower = input.trim().to_lowercase();
    if lower.is_empty() {
        return MachineMatch::None;
    }
    let exact: Vec<usize> = candidates
        .iter()
        .enumerate()
        .filter(|(_, (id, name))| {
            name.to_lowercase() == lower
                || slugify(name) == lower
                || id.to_lowercase() == lower
                || (lower.len() >= 6 && id.to_lowercase().starts_with(&lower))
        })
        .map(|(i, _)| i)
        .collect();
    match exact.as_slice() {
        [one] => return MachineMatch::Exact(*one),
        [_, _, ..] => return MachineMatch::Ambiguous,
        [] => {}
    }
    if lower.len() < 3 {
        return MachineMatch::None;
    }
    let part = slugify(&lower);
    let partial: Vec<usize> = candidates
        .iter()
        .enumerate()
        .filter(|(_, (_, name))| slugify(name).contains(&part))
        .map(|(i, _)| i)
        .collect();
    match partial.as_slice() {
        [one] => MachineMatch::Partial(*one),
        [] => MachineMatch::None,
        _ => MachineMatch::Ambiguous,
    }
}

fn fold_diacritic(ch: char) -> Vec<char> {
    let mapped = match ch {
        'ą' | 'á' | 'à' | 'ä' | 'â' | 'å' => 'a',
        'ć' | 'č' | 'ç' => 'c',
        'ę' | 'é' | 'è' | 'ë' | 'ê' | 'ě' => 'e',
        'ł' => 'l',
        'ń' | 'ñ' | 'ň' => 'n',
        'ó' | 'ö' | 'ô' | 'ò' => 'o',
        'ś' | 'š' | 'ß' => 's',
        'ź' | 'ż' | 'ž' => 'z',
        'ü' | 'ú' | 'ù' | 'û' => 'u',
        'Ą' | 'Á' | 'Ä' => 'A',
        'Ć' | 'Č' => 'C',
        'Ę' | 'É' => 'E',
        'Ł' => 'L',
        'Ń' => 'N',
        'Ó' | 'Ö' => 'O',
        'Ś' | 'Š' => 'S',
        'Ź' | 'Ż' | 'Ž' => 'Z',
        other => other,
    };
    vec![mapped]
}

/// Read a JSON file, returning `None` when it does not exist.
pub fn read_json<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(
            serde_json::from_slice(&bytes)
                .with_context(|| format!("parsing {}", path.display()))?,
        )),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err).with_context(|| format!("reading {}", path.display())),
    }
}

/// Atomically write a JSON file (write to a temp file, then rename).
pub fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(value)?;
    write_atomic(path, &bytes)
}

/// Atomically replace `path` with `bytes`.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!(
        "{}.tmp-{}",
        path.extension().and_then(|e| e.to_str()).unwrap_or(""),
        std::process::id()
    ));
    std::fs::write(&tmp, bytes).with_context(|| format!("writing {}", tmp.display()))?;
    std::fs::rename(&tmp, path).with_context(|| format!("renaming into {}", path.display()))?;
    Ok(())
}

/// Restrict a file to the current user (0600).
pub fn make_private(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

/// The user's login shell. Daemons started by launchd or a GUI app often have
/// no `$SHELL`, so fall back to the directory service, then zsh.
pub fn user_shell() -> String {
    if let Ok(shell) = std::env::var("SHELL")
        && !shell.is_empty()
    {
        return shell;
    }
    #[cfg(target_os = "macos")]
    if let Ok(user) = std::env::var("USER")
        && let Ok(out) = std::process::Command::new("/usr/bin/dscl")
            .args([".", "-read", &format!("/Users/{user}"), "UserShell"])
            .output()
    {
        let text = String::from_utf8_lossy(&out.stdout);
        if let Some(shell) = text.split_whitespace().nth(1)
            && shell.starts_with('/')
        {
            return shell.to_string();
        }
    }
    "/bin/zsh".to_string()
}

/// Locate a container engine CLI (`docker`) even with a minimal `PATH`:
/// Docker Desktop, OrbStack, Colima and Homebrew install it in different places.
pub fn find_container_engine(name: &str) -> String {
    if name.contains('/') {
        return name.to_string();
    }
    let home = std::env::var("HOME").unwrap_or_default();
    let candidates = [
        format!("/usr/local/bin/{name}"),
        format!("/opt/homebrew/bin/{name}"),
        format!("{home}/.docker/bin/{name}"),
        format!("{home}/.orbstack/bin/{name}"),
        format!("/Applications/Docker.app/Contents/Resources/bin/{name}"),
        format!("/Applications/OrbStack.app/Contents/MacOS/xbin/{name}"),
    ];
    candidates
        .into_iter()
        .find(|p| std::path::Path::new(p).exists())
        .unwrap_or_else(|| name.to_string())
}

/// Remove terminal escape sequences and normalise line endings.
pub fn strip_ansi(text: &str) -> String {
    let re =
        regex::Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(\x07|\x1b\\)|\x1b[@-Z\\-_]")
            .expect("valid regex");
    let cleaned = re.replace_all(text, "");
    cleaned
        .replace("\r\n", "\n")
        .split('\n')
        .map(|l| l.rsplit('\r').next().unwrap_or(""))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Install the process-wide rustls crypto provider (ring). iroh uses ring as
/// well, so all TLS in the process shares one provider. Safe to call twice.
pub fn install_crypto_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs() {
        assert_eq!(slugify("Błażej's Mac Studio"), "blazejs-mac-studio");
        assert_eq!(slugify("  MacBook Pro (2)  "), "macbook-pro-2");
        assert_eq!(slugify("!!!"), "machine");
        assert_eq!(slugify("studio.dom"), "studio-dom");
    }

    #[test]
    fn machine_matching() {
        let machines = vec![
            ("aaaaaaaa11".to_string(), "studio.dom".to_string()),
            ("bbbbbbbb22".to_string(), "MacBook Air".to_string()),
            ("cccccccc33".to_string(), "Mac Studio (tesbot)".to_string()),
        ];
        assert_eq!(
            match_machine("studio-dom", &machines),
            MachineMatch::Exact(0)
        );
        assert_eq!(
            match_machine("Studio.dom", &machines),
            MachineMatch::Exact(0)
        );
        assert_eq!(
            match_machine("macbook-air", &machines),
            MachineMatch::Exact(1)
        );
        assert_eq!(match_machine("bbbbbbbb", &machines), MachineMatch::Exact(1));
        assert_eq!(match_machine("dom", &machines), MachineMatch::Partial(0));
        assert_eq!(match_machine("tesbot", &machines), MachineMatch::Partial(2));
        assert_eq!(match_machine("studio", &machines), MachineMatch::Ambiguous);
        assert_eq!(match_machine("imac", &machines), MachineMatch::None);
        assert_eq!(match_machine("ma", &machines), MachineMatch::None);
    }
}
