//! Secret scanning (security principle 5: *the workshop does not carry secrets*).
//!
//! Every file is scanned before it is advertised to other machines and again
//! when it arrives. A hit blocks the file from syncing; it stays local.

use regex::Regex;

/// Pluggable secret detector. Implement this to add organisation-specific rules.
pub trait SecretScanner: Send + Sync {
    /// Return a human-readable reason if `content` must not leave this machine.
    fn scan(&self, path: &str, content: &[u8]) -> Option<String>;
}

/// Default scanner: sensitive file names plus well-known token formats.
pub struct DefaultScanner {
    patterns: Vec<(&'static str, Regex)>,
}

impl Default for DefaultScanner {
    fn default() -> Self {
        let rules: &[(&str, &str)] = &[
            (
                "private key",
                r"-----BEGIN ((RSA|EC|DSA|OPENSSH|PGP|ENCRYPTED|ED25519) )?PRIVATE KEY( BLOCK)?-----",
            ),
            ("AWS access key", r"\b(AKIA|ASIA)[0-9A-Z]{16}\b"),
            (
                "GitHub token",
                r"\b(ghp|gho|ghu|ghs|ghr)_[A-Za-z0-9]{36,}\b|\bgithub_pat_[A-Za-z0-9_]{60,}",
            ),
            ("Anthropic API key", r"\bsk-ant-[A-Za-z0-9_\-]{20,}"),
            ("OpenAI API key", r"\bsk-(proj-)?[A-Za-z0-9_\-]{32,}"),
            ("Slack token", r"\bxox[abposr]-[A-Za-z0-9-]{10,}"),
            ("Google API key", r"\bAIza[0-9A-Za-z_\-]{35}\b"),
            ("Stripe secret key", r"\b(sk|rk)_live_[0-9A-Za-z]{20,}"),
            (
                "JSON web token",
                r"\beyJ[A-Za-z0-9_-]{10,}\.eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}",
            ),
            (
                "hard-coded credential",
                r#"(?i)\b(api[_-]?key|secret[_-]?key|access[_-]?token|auth[_-]?token|password|passwd)\b\s*[:=]\s*["'][^"'\s$]{12,}["']"#,
            ),
            // The same without quotes, as in shell scripts and env files
            // (a value taken from a variable or a command is not one).
            (
                "hard-coded credential",
                r#"(?im)\b(api[_-]?key|secret[_-]?key|access[_-]?token|auth[_-]?token|password|passwd)\b=[A-Za-z0-9_\-+/=.]{16,}\s*$"#,
            ),
        ];
        Self {
            patterns: rules
                .iter()
                .map(|(name, re)| (*name, Regex::new(re).expect("valid secret regex")))
                .collect(),
        }
    }
}

impl SecretScanner for DefaultScanner {
    fn scan(&self, path: &str, content: &[u8]) -> Option<String> {
        let file = path.rsplit('/').next().unwrap_or(path).to_lowercase();
        let sensitive_name = file.starts_with(".env")
            || matches!(
                file.as_str(),
                "id_rsa"
                    | "id_ed25519"
                    | "id_ecdsa"
                    | "credentials"
                    | ".netrc"
                    | ".npmrc"
                    | ".pypirc"
            )
            || [".pem", ".key", ".p12", ".pfx", ".keychain", ".keystore"]
                .iter()
                .any(|ext| file.ends_with(ext));
        if sensitive_name {
            return Some(format!("'{file}' looks like a credentials file"));
        }
        let text = String::from_utf8_lossy(content);
        self.patterns
            .iter()
            .find(|(_, re)| re.is_match(&text))
            .map(|(name, _)| format!("contains what looks like a {name}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_secrets() {
        let s = DefaultScanner::default();
        assert!(
            s.scan("deploy.sh", b"export KEY=AKIAABCDEFGHIJKLMNOP")
                .is_some()
        );
        assert!(
            s.scan("a.py", b"api_key = \"abcdef1234567890xyz\"")
                .is_some()
        );
        assert!(s.scan("x/server.pem", b"whatever").is_some());
        assert!(s.scan("tool.sh", b"#!/bin/sh\necho $API_KEY\n").is_none());
        assert!(s.scan("notes.md", b"password: see 1password").is_none());
        assert!(
            s.scan("run.sh", b"export API_KEY=abcdef1234567890xyzQ\n./go\n")
                .is_some()
        );
        assert!(s.scan("run.sh", b"PASSWORD=$(pass show x)\n").is_none());
        assert!(s.scan("run.sh", b"PASSWORD=${PASSWORD}\n").is_none());
        assert!(
            s.scan(
                "k",
                concat!("-----BEGIN ENCRYPTED ", "PRIVATE KEY-----").as_bytes()
            )
            .is_some()
        );
    }
}
