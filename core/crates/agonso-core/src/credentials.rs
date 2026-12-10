//! Credentials for agents in sandboxes (the `container` runtime).
//!
//! A container sees only the project folder, so the agent CLI inside has no
//! login. The user stores an API key or token once per Mac
//! (`agonso credentials set CLAUDE_CODE_OAUTH_TOKEN`); Agonso keeps the value
//! in that Mac's login Keychain and puts it into the environment of the
//! agent's container when a session starts there, for the agents it is meant
//! for. Values are never written to Agonso's configuration (only names are),
//! never put on a command line, and never sent to other machines: a session
//! started from another Mac gets the credentials of the Mac it runs on.

use std::collections::BTreeMap;

use anyhow::{Result, bail};

/// Keychain service of Agonso's credentials (account = variable name).
pub const KEYCHAIN_SERVICE: &str = "Agonso agent credentials";

/// Agents a well-known variable is for (empty: every agent).
pub fn default_agents(name: &str) -> Vec<String> {
    let agents: &[&str] = match name {
        "CLAUDE_CODE_OAUTH_TOKEN" => &["claude-code"],
        "ANTHROPIC_API_KEY" | "ANTHROPIC_AUTH_TOKEN" => &["claude-code", "opencode"],
        "OPENAI_API_KEY" | "CODEX_API_KEY" => &["codex", "opencode"],
        "GEMINI_API_KEY" | "GOOGLE_API_KEY" => &["gemini-cli", "antigravity", "opencode"],
        _ => &[],
    };
    agents.iter().map(|a| a.to_string()).collect()
}

/// Names are environment variable names: `A-Z`, `0-9`, `_`, not starting with a digit.
pub fn validate_name(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name.len() <= 100
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
    if !ok {
        bail!(
            "'{name}' is not an environment variable name (A-Z, 0-9 and _, e.g. ANTHROPIC_API_KEY)"
        );
    }
    Ok(())
}

/// The names in `configured` meant for `agent`.
pub fn names_for<'a>(configured: &'a BTreeMap<String, Vec<String>>, agent: &str) -> Vec<&'a str> {
    configured
        .iter()
        .filter(|(_, agents)| agents.is_empty() || agents.iter().any(|a| a == agent))
        .map(|(name, _)| name.as_str())
        .collect()
}

/// The stored values of the credentials meant for `agent` (missing ones are skipped).
pub fn values_for(
    configured: &BTreeMap<String, Vec<String>>,
    agent: &str,
) -> Vec<(String, String)> {
    names_for(configured, agent)
        .into_iter()
        .filter_map(|name| load(name).map(|value| (name.to_string(), value)))
        .collect()
}

#[cfg(target_os = "macos")]
pub fn store(name: &str, value: &str) -> Result<()> {
    validate_name(name)?;
    security_framework::passwords::set_generic_password(KEYCHAIN_SERVICE, name, value.as_bytes())
        .map_err(|err| anyhow::anyhow!("could not save {name} in the Keychain: {err}"))
}

#[cfg(target_os = "macos")]
pub fn load(name: &str) -> Option<String> {
    let bytes = security_framework::passwords::get_generic_password(KEYCHAIN_SERVICE, name).ok()?;
    String::from_utf8(bytes).ok()
}

#[cfg(target_os = "macos")]
pub fn delete(name: &str) -> Result<bool> {
    match security_framework::passwords::delete_generic_password(KEYCHAIN_SERVICE, name) {
        Ok(()) => Ok(true),
        // errSecItemNotFound
        Err(err) if err.code() == -25300 => Ok(false),
        Err(err) => bail!("could not remove {name} from the Keychain: {err}"),
    }
}

#[cfg(not(target_os = "macos"))]
pub fn store(_name: &str, _value: &str) -> Result<()> {
    bail!("agent credentials are kept in the macOS Keychain; not available here")
}

#[cfg(not(target_os = "macos"))]
pub fn load(_name: &str) -> Option<String> {
    None
}

#[cfg(not(target_os = "macos"))]
pub fn delete(_name: &str) -> Result<bool> {
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names() {
        assert!(validate_name("CLAUDE_CODE_OAUTH_TOKEN").is_ok());
        assert!(validate_name("MY_KEY_2").is_ok());
        for bad in ["", "lower", "2KEY", "A-B", "A B", "A=B"] {
            assert!(validate_name(bad).is_err(), "{bad}");
        }
    }

    /// Touches the real login Keychain: `cargo test -- --ignored keychain`.
    #[test]
    #[ignore]
    #[cfg(target_os = "macos")]
    fn keychain_roundtrip() {
        let name = "AGONSO_SELF_TEST_CREDENTIAL";
        store(name, "value-1").unwrap();
        store(name, "value-2").unwrap();
        assert_eq!(load(name).as_deref(), Some("value-2"));
        assert!(delete(name).unwrap());
        assert!(load(name).is_none());
        assert!(!delete(name).unwrap());
    }

    #[test]
    fn scoping() {
        let mut configured = BTreeMap::new();
        configured.insert(
            "CLAUDE_CODE_OAUTH_TOKEN".to_string(),
            default_agents("CLAUDE_CODE_OAUTH_TOKEN"),
        );
        configured.insert(
            "OPENAI_API_KEY".to_string(),
            default_agents("OPENAI_API_KEY"),
        );
        configured.insert("NPM_TOKEN".to_string(), default_agents("NPM_TOKEN"));
        assert_eq!(
            names_for(&configured, "claude-code"),
            vec!["CLAUDE_CODE_OAUTH_TOKEN", "NPM_TOKEN"]
        );
        assert_eq!(
            names_for(&configured, "codex"),
            vec!["NPM_TOKEN", "OPENAI_API_KEY"]
        );
    }
}
