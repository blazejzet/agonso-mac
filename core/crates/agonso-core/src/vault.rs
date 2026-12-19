//! The vault: secrets kept in the workshop, readable only with a key that
//! never leaves the user's phone.
//!
//! A phone of the circle makes a P-256 key in its Secure Enclave and tells
//! the circle the public half ([`crate::net::PeerStatus::vault_key`]). A Mac
//! seals a secret to every such key ([`seal`]) and keeps the sealed file in
//! the workshop (`vault/<name>.json`), which syncs it to every machine: no
//! machine can open it.
//!
//! An agent that needs a secret asks for it (`vault_get`). Its machine makes
//! a one-time key for that request and shows the request to the phones. The
//! user approves it on a phone (Face ID): the phone opens the sealed file
//! and seals the content again to the request's one-time key only. The
//! machine opens that, hands the secret to the one waiting caller, once, and
//! forgets it. The secret is never written to disk in the clear.
//!
//! Sealing (the same in the iPhone app, `VaultCrypto.swift`): the content is
//! encrypted with a random 256-bit key (AES-256-GCM, the secret's name as
//! associated data). For each recipient, that key is wrapped with
//! AES-256-GCM under `HKDF-SHA256(ECDH(ephemeral, recipient), salt =
//! ephemeral public ‖ recipient public, info = "agonso-vault-v1")`, public
//! keys in uncompressed X9.63 form.

use std::path::{Path, PathBuf};

use aes_gcm::{
    Aes256Gcm, Nonce,
    aead::{Aead, KeyInit, Payload},
};
use anyhow::{Context, Result, anyhow, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use p256::{PublicKey, SecretKey, elliptic_curve::sec1::ToEncodedPoint};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Folder of the workshop that holds sealed secrets.
pub const DIR: &str = "vault";
/// Largest secret the vault keeps.
pub const MAX_SECRET_BYTES: usize = 64 * 1024;
const INFO: &[u8] = b"agonso-vault-v1";
/// The name of an export request: every secret at once (not a valid secret name).
pub const EXPORT_NAME: &str = "*";
/// Most secrets one export carries.
pub const MAX_EXPORT: usize = 256;

/// What a phone answers to an export request, as JSON, sealed under the
/// request id: the secrets it could open, and the names of those it could not.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Export {
    pub secrets: Vec<ExportedSecret>,
    #[serde(default)]
    pub missing: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportedSecret {
    pub name: String,
    /// The secret's bytes, base64.
    pub value_b64: String,
}

impl Export {
    /// Parse a phone's answer, keeping only secrets that were asked for.
    pub fn parse(bytes: &[u8], asked: &[String]) -> Result<Self> {
        let mut export: Self =
            serde_json::from_slice(bytes).context("the phone's answer is not an export")?;
        export.secrets.retain(|s| asked.contains(&s.name));
        for s in &export.secrets {
            check_name(&s.name)?;
            B64.decode(&s.value_b64)
                .with_context(|| format!("\"{}\" is not base64", s.name))?;
        }
        let got: Vec<&String> = export.secrets.iter().map(|s| &s.name).collect();
        export.missing = asked.iter().filter(|n| !got.contains(n)).cloned().collect();
        Ok(export)
    }
}

/// A public key that may open sealed secrets (a phone's), base64 X9.63.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultKey {
    pub public_key: String,
}

impl VaultKey {
    pub fn parse(&self) -> Result<PublicKey> {
        let bytes = B64
            .decode(self.public_key.trim())
            .context("vault key is not base64")?;
        PublicKey::from_sec1_bytes(&bytes)
            .map_err(|_| anyhow!("vault key is not a P-256 public key"))
    }

    pub fn validate(&self) -> Result<()> {
        self.parse().map(|_| ())
    }

    /// Short id: hex of the first 8 bytes of SHA-256 of the X9.63 key.
    pub fn id(&self) -> Result<String> {
        Ok(key_id(&self.parse()?))
    }
}

pub fn key_id(key: &PublicKey) -> String {
    hex::encode(&Sha256::digest(x963(key))[..8])
}

fn x963(key: &PublicKey) -> Vec<u8> {
    key.to_encoded_point(false).as_bytes().to_vec()
}

/// One recipient of a sealed secret.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Recipient {
    pub key_id: String,
    /// The machine the key belongs to (a phone), for display.
    #[serde(default)]
    pub machine: Option<String>,
    /// Ephemeral public key, base64 X9.63.
    pub epk: String,
    /// The content key under the shared key: base64 nonce ‖ ciphertext ‖ tag.
    pub wrapped: String,
}

/// A sealed secret (`vault/<name>.json`, and answers to requests).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Sealed {
    pub v: u32,
    pub name: String,
    pub recipients: Vec<Recipient>,
    /// base64 nonce ‖ ciphertext ‖ tag of the content.
    pub content: String,
    #[serde(default)]
    pub created_at: u64,
    /// The machine that sealed it.
    #[serde(default)]
    pub created_by: Option<String>,
    /// What it is, in the sealer's words (not secret).
    #[serde(default)]
    pub note: Option<String>,
}

impl Sealed {
    pub fn key_ids(&self) -> Vec<String> {
        self.recipients.iter().map(|r| r.key_id.clone()).collect()
    }
}

fn random<const N: usize>() -> [u8; N] {
    rand::random::<[u8; N]>()
}

fn ephemeral() -> SecretKey {
    loop {
        if let Ok(key) = SecretKey::from_slice(&random::<32>()) {
            return key;
        }
    }
}

fn aead_seal(key: &[u8; 32], plain: &[u8], aad: &[u8]) -> Vec<u8> {
    let nonce = random::<12>();
    let cipher = Aes256Gcm::new_from_slice(key).expect("32-byte key");
    let mut out = nonce.to_vec();
    out.extend(
        cipher
            .encrypt(Nonce::from_slice(&nonce), Payload { msg: plain, aad })
            .expect("AES-GCM encryption"),
    );
    out
}

fn aead_open(key: &[u8; 32], sealed: &[u8], aad: &[u8]) -> Result<Vec<u8>> {
    ensure!(sealed.len() > 12 + 16, "sealed data is too short");
    let cipher = Aes256Gcm::new_from_slice(key).expect("32-byte key");
    cipher
        .decrypt(
            Nonce::from_slice(&sealed[..12]),
            Payload {
                msg: &sealed[12..],
                aad,
            },
        )
        .map_err(|_| anyhow!("the secret could not be opened with this key"))
}

fn shared_key(
    secret: &SecretKey,
    public: &PublicKey,
    epk: &PublicKey,
    recipient: &PublicKey,
) -> [u8; 32] {
    let shared = p256::ecdh::diffie_hellman(secret.to_nonzero_scalar(), public.as_affine());
    let mut salt = x963(epk);
    salt.extend(x963(recipient));
    let mut key = [0u8; 32];
    shared
        .extract::<Sha256>(Some(&salt))
        .expand(INFO, &mut key)
        .expect("HKDF output length");
    key
}

/// Seal `plain` as `name` to every key in `recipients` (`(key, machine)`).
pub fn seal(
    name: &str,
    plain: &[u8],
    recipients: &[(PublicKey, Option<String>)],
) -> Result<Sealed> {
    ensure!(
        !recipients.is_empty(),
        "no phone of the circle has a vault key yet: open Agonso on your iPhone first"
    );
    ensure!(
        plain.len() <= MAX_SECRET_BYTES,
        "a secret may have at most {} KB",
        MAX_SECRET_BYTES / 1024
    );
    let content_key = random::<32>();
    let content = aead_seal(&content_key, plain, name.as_bytes());
    let recipients = recipients
        .iter()
        .map(|(public, machine)| {
            let eph = ephemeral();
            let epk = eph.public_key();
            let kek = shared_key(&eph, public, &epk, public);
            Recipient {
                key_id: key_id(public),
                machine: machine.clone(),
                epk: B64.encode(x963(&epk)),
                wrapped: B64.encode(aead_seal(&kek, &content_key, INFO)),
            }
        })
        .collect();
    Ok(Sealed {
        v: 1,
        name: name.to_string(),
        recipients,
        content: B64.encode(content),
        created_at: crate::util::now_secs(),
        created_by: None,
        note: None,
    })
}

/// Open `sealed` with `secret` (the Mac side opens only answers sealed to a
/// request's one-time key; phones open stored secrets).
pub fn open(sealed: &Sealed, secret: &SecretKey) -> Result<Vec<u8>> {
    let public = secret.public_key();
    let id = key_id(&public);
    let recipient = sealed
        .recipients
        .iter()
        .find(|r| r.key_id == id)
        .ok_or_else(|| anyhow!("not sealed to this key"))?;
    let epk = PublicKey::from_sec1_bytes(&B64.decode(&recipient.epk)?)
        .map_err(|_| anyhow!("bad ephemeral key"))?;
    let kek = shared_key(secret, &epk, &epk, &public);
    let content_key: [u8; 32] = aead_open(&kek, &B64.decode(&recipient.wrapped)?, INFO)?
        .try_into()
        .map_err(|_| anyhow!("bad content key"))?;
    aead_open(
        &content_key,
        &B64.decode(&sealed.content)?,
        sealed.name.as_bytes(),
    )
}

/// A one-time key for one request.
pub struct OneTimeKey(SecretKey);

impl OneTimeKey {
    pub fn new() -> Self {
        Self(ephemeral())
    }

    pub fn public(&self) -> VaultKey {
        VaultKey {
            public_key: B64.encode(x963(&self.0.public_key())),
        }
    }

    pub fn open(&self, sealed: &Sealed) -> Result<Vec<u8>> {
        open(sealed, &self.0)
    }
}

impl Default for OneTimeKey {
    fn default() -> Self {
        Self::new()
    }
}

/// Secret names: letters, digits, `-`, `_`, `.` and `/` (folders), no `..`.
pub fn check_name(name: &str) -> Result<()> {
    let ok = !name.is_empty()
        && name.len() <= 120
        && !name.starts_with('/')
        && !name.ends_with('/')
        && !name
            .split('/')
            .any(|p| p.is_empty() || p == "." || p == ".." || p.starts_with('.'))
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/'));
    if !ok {
        bail!("secret names use letters, digits, - _ . and / (e.g. apple/apns-key)");
    }
    Ok(())
}

/// Where the sealed secret `name` lives in the workshop `dir`.
pub fn path(workshop: &Path, name: &str) -> Result<PathBuf> {
    check_name(name)?;
    Ok(workshop.join(DIR).join(format!("{name}.json")))
}

pub fn read(workshop: &Path, name: &str) -> Result<Sealed> {
    let path = path(workshop, name)?;
    let bytes =
        std::fs::read(&path).with_context(|| format!("no secret \"{name}\" in the vault"))?;
    let sealed: Sealed = serde_json::from_slice(&bytes)
        .with_context(|| format!("{} is not a sealed secret", path.display()))?;
    ensure!(
        sealed.v == 1,
        "secret \"{name}\" was sealed by a newer Agonso"
    );
    Ok(sealed)
}

/// Every secret in the workshop's vault (name → sealed), sorted by name.
pub fn list(workshop: &Path) -> Vec<Sealed> {
    let root = workshop.join(DIR);
    let mut out: Vec<Sealed> = walkdir::WalkDir::new(&root)
        .into_iter()
        .filter_map(Result::ok)
        .filter(|e| e.file_type().is_file() && e.path().extension().is_some_and(|x| x == "json"))
        .filter(|e| {
            !e.path()
                .components()
                .any(|c| c.as_os_str() == crate::workshop::VERSIONS_DIR)
        })
        .filter_map(|e| serde_json::from_slice::<Sealed>(&std::fs::read(e.path()).ok()?).ok())
        .collect();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_export_keeps_what_was_asked_and_names_the_rest() {
        let asked = vec!["a".to_string(), "b/c".to_string()];
        let answer = serde_json::json!({
            "secrets": [
                { "name": "a", "value_b64": B64.encode(b"one") },
                { "name": "not-asked", "value_b64": B64.encode(b"x") },
            ],
        });
        let export = Export::parse(&serde_json::to_vec(&answer).unwrap(), &asked).unwrap();
        assert_eq!(export.secrets.len(), 1);
        assert_eq!(export.secrets[0].name, "a");
        assert_eq!(export.missing, vec!["b/c".to_string()]);
        assert!(Export::parse(b"not json", &asked).is_err());
        assert!(check_name(EXPORT_NAME).is_err());
    }

    #[test]
    fn sealed_secrets_open_only_with_a_recipient_key() {
        let phone = ephemeral();
        let other = ephemeral();
        let sealed = seal(
            "apple/apns",
            b"a secret",
            &[(phone.public_key(), Some("iPhone".into()))],
        )
        .unwrap();
        assert_eq!(
            open(&sealed, &phone).unwrap(),
            b"a secret"
        );
        assert!(open(&sealed, &other).is_err());
        // The name is bound to the content.
        let mut renamed = sealed.clone();
        renamed.name = "other".into();
        assert!(open(&renamed, &phone).is_err());
    }

    #[test]
    fn two_phones_each_open_it() {
        let a = ephemeral();
        let b = ephemeral();
        let sealed = seal("x", b"v", &[(a.public_key(), None), (b.public_key(), None)]).unwrap();
        assert_eq!(open(&sealed, &a).unwrap(), b"v");
        assert_eq!(open(&sealed, &b).unwrap(), b"v");
    }

    #[test]
    fn answers_go_to_one_request() {
        let request = OneTimeKey::new();
        let key = request.public().parse().unwrap();
        let answer = seal("req1", b"secret", &[(key, None)]).unwrap();
        assert_eq!(request.open(&answer).unwrap(), b"secret");
        assert!(OneTimeKey::new().open(&answer).is_err());
    }

    #[test]
    fn names_are_checked() {
        assert!(check_name("apple/apns-key").is_ok());
        assert!(check_name("token.txt").is_ok());
        for bad in ["", "/x", "x/", "a/../b", ".hidden", "a b", "a//b"] {
            assert!(check_name(bad).is_err(), "{bad}");
        }
    }

    /// The format the iPhone app reads: fixed vectors from CryptoKit would go
    /// here; this checks the parts it depends on.
    #[test]
    fn key_ids_and_encodings() {
        let k = ephemeral();
        let vk = VaultKey {
            public_key: B64.encode(x963(&k.public_key())),
        };
        assert_eq!(vk.id().unwrap(), key_id(&k.public_key()));
        assert_eq!(B64.decode(&vk.public_key).unwrap().len(), 65);
    }
}
