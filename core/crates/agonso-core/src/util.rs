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

/// Atomically replace `path` with `bytes` in a file only this user can read.
/// The file is private from the moment it exists (not written first and
/// restricted afterwards): keys and tokens go through here.
pub fn write_private_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!(
        "{}.tmp-{}",
        path.extension().and_then(|e| e.to_str()).unwrap_or(""),
        std::process::id()
    ));
    let _ = std::fs::remove_file(&tmp);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&tmp)
        .with_context(|| format!("creating {}", tmp.display()))?;
    file.write_all(bytes)
        .with_context(|| format!("writing {}", tmp.display()))?;
    drop(file);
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
    #[cfg(target_os = "linux")]
    if let Some(shell) = passwd_shell() {
        return shell;
    }
    if cfg!(target_os = "macos") || std::path::Path::new("/bin/zsh").exists() {
        "/bin/zsh".to_string()
    } else {
        "/bin/bash".to_string()
    }
}

/// The login shell `/etc/passwd` names for this user (Linux).
#[cfg(target_os = "linux")]
fn passwd_shell() -> Option<String> {
    let user = std::env::var("USER").ok().or_else(|| std::env::var("LOGNAME").ok())?;
    let passwd = std::fs::read_to_string("/etc/passwd").ok()?;
    passwd
        .lines()
        .map(|l| l.split(':').collect::<Vec<_>>())
        .find(|f| f.len() >= 7 && f[0] == user)
        .map(|f| f[6].to_string())
        .filter(|s| s.starts_with('/') && std::path::Path::new(s).exists())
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

/// Whether a browser request comes from a web page that is not on this computer.
///
/// The service proxy and the model gateway listen on loopback, where any web
/// page the user has open can send requests (it cannot read the answers, but
/// a request alone can start work or change data). Browsers say where a
/// request comes from: `Origin` on every cross-origin POST and CORS request,
/// and `Sec-Fetch-Site` on all requests. Programs that are not browsers send
/// neither and are not affected. `navigation` allows following a link from
/// another site (a page being opened, not a script calling in).
pub fn from_foreign_page(
    origin: Option<&str>,
    fetch_site: Option<&str>,
    fetch_mode: Option<&str>,
    navigation: bool,
) -> bool {
    if origin.is_some_and(|o| !is_local_origin(o)) {
        return true;
    }
    let cross_site = fetch_site.is_some_and(|s| s.trim().eq_ignore_ascii_case("cross-site"));
    let navigating = fetch_mode.is_some_and(|m| m.trim().eq_ignore_ascii_case("navigate"));
    cross_site && !(navigation && navigating)
}

/// `http://localhost:3000`, `http://web.studio.localhost:7780`, `http://127.0.0.1`.
fn is_local_origin(origin: &str) -> bool {
    let origin = origin.trim().to_ascii_lowercase();
    let Some(rest) = origin
        .strip_prefix("http://")
        .or_else(|| origin.strip_prefix("https://"))
    else {
        return false; // "null", file:, extensions
    };
    let host = if let Some(v6) = rest.strip_prefix('[') {
        return v6.split(']').next() == Some("::1");
    } else {
        rest.split([':', '/']).next().unwrap_or("")
    };
    host == "localhost"
        || host == "127.0.0.1"
        || host.ends_with(".localhost")
        || host.ends_with(".agonso")
}

#[cfg(test)]
mod origin_tests {
    use super::from_foreign_page as foreign;

    #[test]
    fn only_pages_on_this_computer_may_call_in() {
        // Not a browser.
        assert!(!foreign(None, None, None, false));
        // Pages served from this computer or through the proxy.
        assert!(!foreign(
            Some("http://localhost:3000"),
            Some("same-site"),
            Some("cors"),
            false
        ));
        assert!(!foreign(
            Some("http://web.studio.localhost:7780"),
            None,
            None,
            false
        ));
        assert!(!foreign(Some("http://[::1]:8080"), None, None, false));
        // Any other page.
        assert!(foreign(Some("https://example.com"), None, None, true));
        assert!(foreign(Some("null"), None, None, true));
        assert!(foreign(
            Some("http://localhost.example.com"),
            None,
            None,
            true
        ));
        assert!(foreign(
            Some("http://evil.com/.localhost"),
            None,
            None,
            true
        ));
        // An image or form without Origin is still marked by the browser.
        assert!(foreign(None, Some("cross-site"), Some("no-cors"), true));
        // Following a link to a service is fine for the proxy, not for the gateway.
        assert!(!foreign(None, Some("cross-site"), Some("navigate"), true));
        assert!(foreign(None, Some("cross-site"), Some("navigate"), false));
    }
}
