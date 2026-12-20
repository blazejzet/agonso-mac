//! The machine identity: one long-term ed25519 secret key per machine.
//!
//! The public half is the machine's iroh endpoint id, so "who is this peer"
//! (transport authentication) and "who signed this entry" (circle log,
//! workshop provenance) are the same question with the same answer.

use std::path::Path;

use anyhow::{Context, Result, bail, ensure};
use iroh::SecretKey;

use crate::util::write_private_atomic;

/// Load the machine key, generating and storing a new one on first run.
pub fn load_or_create(path: &Path) -> Result<SecretKey> {
    match std::fs::read_to_string(path) {
        Ok(text) => {
            let bytes = hex::decode(text.trim()).context("machine key is not hex")?;
            let bytes: [u8; 32] = match bytes.try_into() {
                Ok(b) => b,
                Err(_) => bail!("machine key must be 32 bytes"),
            };
            Ok(SecretKey::from_bytes(&bytes))
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            let key = SecretKey::generate();
            write_private_atomic(path, hex::encode(key.to_bytes()).as_bytes())?;
            Ok(key)
        }
        Err(err) => Err(err).with_context(|| format!("reading {}", path.display())),
    }
}

/// Sign `msg` under a domain-separation `context`, returning hex.
pub fn sign_hex(key: &SecretKey, context: &str, msg: &[u8]) -> String {
    hex::encode(key.sign(&domain(context, msg)).to_bytes())
}

/// Verify a hex signature produced by [`sign_hex`].
pub fn verify_hex(id: &crate::MachineId, context: &str, msg: &[u8], sig_hex: &str) -> Result<()> {
    let bytes = hex::decode(sig_hex).context("signature is not hex")?;
    let bytes: [u8; 64] = match bytes.try_into() {
        Ok(b) => b,
        Err(_) => bail!("signature must be 64 bytes"),
    };
    // Only the spelling `sign_hex` writes. Signed entries are compared and
    // hashed as text (the circle log's chain, workshop versions): the same
    // signature in upper case would verify but chain differently, and a
    // member could hand it out to freeze another machine's log.
    ensure!(
        hex::encode(bytes) == sig_hex,
        "signature must be lower-case hex"
    );
    let sig = iroh::Signature::from_bytes(&bytes);
    id.verify(&domain(context, msg), &sig)
        .map_err(|_| anyhow::anyhow!("invalid signature"))
}

fn domain(context: &str, msg: &[u8]) -> Vec<u8> {
    let mut data = Vec::with_capacity(context.len() + 1 + msg.len());
    data.extend_from_slice(context.as_bytes());
    data.push(0);
    data.extend_from_slice(msg);
    data
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_key_and_signature() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("k");
        let a = load_or_create(&path).unwrap();
        let b = load_or_create(&path).unwrap();
        assert_eq!(a.public(), b.public());
        let sig = sign_hex(&a, "ctx", b"hello");
        verify_hex(&a.public(), "ctx", b"hello", &sig).unwrap();
        assert!(verify_hex(&a.public(), "other", b"hello", &sig).is_err());
        // The same signature spelled differently is refused.
        assert!(verify_hex(&a.public(), "ctx", b"hello", &sig.to_uppercase()).is_err());
    }
}
