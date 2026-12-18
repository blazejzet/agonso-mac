//! Signed release manifests: what the update feed
//! (`<feed base>/<channel>.json`, see [`crate::edition::DEFAULT_FEED_BASE`]) serves.
//!
//! The feed is a [`SignedManifest`] envelope: the manifest as an exact JSON
//! string (`payload`), the id of the release key and an ed25519 signature
//! over the payload. Only keys compiled into this build ([`TRUSTED_KEYS`])
//! are accepted, so neither the website nor the download host has to be
//! trusted: the manifest pins every artifact by size and SHA-256.

use std::collections::BTreeMap;

use anyhow::{Context, Result, bail, ensure};
use iroh::{PublicKey, SecretKey};
use serde::{Deserialize, Serialize};

use crate::identity::{sign_hex, verify_hex};

/// Domain separation for release signatures.
pub const SIGNING_CONTEXT: &str = "agonso/update-manifest/1";

/// Product name inside manifests (prevents replaying another product's feed).
pub const PRODUCT: &str = "agonso";

/// Release signing keys this build trusts (hex ed25519 public keys).
///
/// To rotate: add the new key here, ship a release signed with the old key,
/// then sign later releases with the new one.
pub const TRUSTED_KEYS: &[&str] =
    &["1907a6bf52c2cd72d1c901950aed02198dfb4ec59406ad7c13261e64344bd563"];

/// Artifact keys used in manifests.
pub mod artifacts {
    /// `Agonso.app` zipped with `ditto -c -k --keepParent`.
    pub const MACOS_APP: &str = "macos-app";
    /// `agonso-<version>-macos/agonso` as a `.tar.gz`.
    pub const MACOS_CLI: &str = "macos-cli";
    /// `agonso-<version>-linux-arm64/agonso` as a `.tar.gz` (DGX Spark, …).
    pub const LINUX_ARM64_CLI: &str = "linux-arm64-cli";
    /// `agonso-<version>-linux-x64/agonso` as a `.tar.gz`.
    pub const LINUX_X64_CLI: &str = "linux-x64-cli";

    /// The standalone binary for the system this copy runs on.
    pub const fn this_cli() -> Option<&'static str> {
        if cfg!(target_os = "macos") {
            Some(MACOS_CLI)
        } else if cfg!(all(target_os = "linux", target_arch = "aarch64")) {
            Some(LINUX_ARM64_CLI)
        } else if cfg!(all(target_os = "linux", target_arch = "x86_64")) {
            Some(LINUX_X64_CLI)
        } else {
            None
        }
    }
}

/// One release on one channel.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReleaseManifest {
    /// Always [`PRODUCT`].
    pub product: String,
    /// `stable`, `beta`, ...
    pub channel: String,
    /// The release version (`0.3.1`).
    pub version: String,
    /// Unix seconds.
    pub released_at: u64,
    /// Short release notes (plain text / light markdown).
    #[serde(default)]
    pub notes: String,
    #[serde(default)]
    pub notes_url: Option<String>,
    /// Oldest macOS the release runs on (`14.0`).
    #[serde(default)]
    pub minimum_macos: Option<String>,
    /// Downloadable files by artifact key (see [`artifacts`]).
    pub artifacts: BTreeMap<String, Artifact>,
}

/// A downloadable file pinned by size and hash.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Artifact {
    pub url: String,
    /// Lowercase hex SHA-256.
    pub sha256: String,
    pub size: u64,
}

/// What the feed serves.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SignedManifest {
    /// The [`ReleaseManifest`] as JSON, exactly the bytes that were signed.
    pub payload: String,
    /// Hex public key of the signer.
    pub key: String,
    /// Hex ed25519 signature over `payload` (domain-separated).
    pub signature: String,
}

impl SignedManifest {
    /// Sign a manifest with a release key.
    pub fn sign(manifest: &ReleaseManifest, key: &SecretKey) -> Result<Self> {
        manifest.validate()?;
        let payload = serde_json::to_string_pretty(manifest)?;
        Ok(Self {
            signature: sign_hex(key, SIGNING_CONTEXT, payload.as_bytes()),
            key: hex::encode(key.public().as_bytes()),
            payload,
        })
    }

    /// Check the signature against `trusted` keys and return the manifest.
    pub fn verify(&self, trusted: &[PublicKey]) -> Result<ReleaseManifest> {
        let signer = parse_public_key(&self.key)?;
        ensure!(
            trusted.contains(&signer),
            "the update feed is signed by an unknown key ({})",
            self.key
        );
        verify_hex(
            &signer,
            SIGNING_CONTEXT,
            self.payload.as_bytes(),
            &self.signature,
        )
        .context("the update feed signature is invalid")?;
        let manifest: ReleaseManifest =
            serde_json::from_str(&self.payload).context("the update manifest is malformed")?;
        manifest.validate()?;
        Ok(manifest)
    }
}

impl ReleaseManifest {
    fn validate(&self) -> Result<()> {
        ensure!(
            self.product == PRODUCT,
            "manifest is for '{}', not {PRODUCT}",
            self.product
        );
        self.version
            .parse::<super::Version>()
            .context("manifest version")?;
        for (name, artifact) in &self.artifacts {
            ensure!(
                artifact.sha256.len() == 64
                    && artifact.sha256.chars().all(|c| c.is_ascii_hexdigit()),
                "artifact {name}: sha256 must be 64 hex characters"
            );
            ensure!(artifact.size > 0, "artifact {name}: size must be set");
            check_download_url(&artifact.url).with_context(|| format!("artifact {name}"))?;
        }
        Ok(())
    }
}

/// Downloads must use HTTPS (plain HTTP only to this machine, for tests).
pub fn check_download_url(raw: &str) -> Result<()> {
    let url = url::Url::parse(raw).with_context(|| format!("invalid URL '{raw}'"))?;
    match url.scheme() {
        "https" => Ok(()),
        "http" if matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]")) => Ok(()),
        other => bail!("{raw}: '{other}' URLs are not allowed for updates"),
    }
}

pub fn parse_public_key(hex_key: &str) -> Result<PublicKey> {
    let bytes = hex::decode(hex_key.trim()).context("public key is not hex")?;
    let bytes: [u8; 32] = bytes
        .try_into()
        .map_err(|_| anyhow::anyhow!("public key must be 32 bytes"))?;
    PublicKey::from_bytes(&bytes).context("invalid public key")
}

/// Keys accepted for manifests: [`TRUSTED_KEYS`], plus — in debug builds
/// only, for tests — comma-separated hex keys from `AGONSO_UPDATE_KEYS`.
pub fn trusted_keys() -> Vec<PublicKey> {
    let mut keys: Vec<PublicKey> = TRUSTED_KEYS
        .iter()
        .filter_map(|k| parse_public_key(k).ok())
        .collect();
    if cfg!(debug_assertions)
        && let Ok(extra) = std::env::var("AGONSO_UPDATE_KEYS")
    {
        keys.extend(extra.split(',').filter_map(|k| parse_public_key(k).ok()));
    }
    keys
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest() -> ReleaseManifest {
        ReleaseManifest {
            product: PRODUCT.into(),
            channel: "stable".into(),
            version: "0.3.1".into(),
            released_at: 1,
            notes: "Fixes".into(),
            notes_url: None,
            minimum_macos: Some("14.0".into()),
            artifacts: [(
                artifacts::MACOS_APP.to_string(),
                Artifact {
                    url: "https://agonso.com/releases/0.3.1/Agonso-0.3.1.zip".into(),
                    sha256: "ab".repeat(32),
                    size: 10,
                },
            )]
            .into(),
        }
    }

    #[test]
    fn sign_and_verify() {
        let key = SecretKey::generate();
        let signed = SignedManifest::sign(&manifest(), &key).unwrap();
        assert_eq!(signed.verify(&[key.public()]).unwrap(), manifest());

        // Unknown key.
        assert!(signed.verify(&[SecretKey::generate().public()]).is_err());
        // Tampered payload.
        let mut tampered = signed.clone();
        tampered.payload = tampered.payload.replace("0.3.1", "9.9.9");
        assert!(tampered.verify(&[key.public()]).is_err());
    }

    #[test]
    fn rejects_insecure_urls() {
        let mut m = manifest();
        m.artifacts.get_mut(artifacts::MACOS_APP).unwrap().url = "http://agonso.com/a.zip".into();
        assert!(SignedManifest::sign(&m, &SecretKey::generate()).is_err());
        assert!(check_download_url("http://127.0.0.1:8000/a.zip").is_ok());
    }
}
