//! SPAKE2 key agreement and the encrypted channel built on it.
//!
//! Both sides run symmetric SPAKE2 with the full pairing code as password.
//! The resulting key is expanded with HKDF into one key per direction plus a
//! transcript value that each side signs with its machine key, binding the
//! machine identity to this particular pairing session.

use anyhow::{Result, anyhow, ensure};
use chacha20poly1305::{
    ChaCha20Poly1305, Key, Nonce,
    aead::{Aead, KeyInit},
};
use hkdf::Hkdf;
use sha2::Sha256;
use spake2::{Ed25519Group, Identity, Password, Spake2};

const PAKE_IDENTITY: &[u8] = b"agonso-pair-v1";

/// Which end of the pairing we are. The *host* is the machine being added
/// (it displays the code); the *guest* is the controller typing the code in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Host,
    Guest,
}

/// The first half of a SPAKE2 exchange.
pub struct Pake {
    state: Spake2<Ed25519Group>,
    /// Message to send to the other side.
    pub outbound: Vec<u8>,
}

impl Pake {
    pub fn start(code: &str) -> Self {
        let (state, outbound) = Spake2::<Ed25519Group>::start_symmetric(
            &Password::new(code.as_bytes()),
            &Identity::new(PAKE_IDENTITY),
        );
        Self { state, outbound }
    }

    /// Finish with the other side's message. A wrong code does *not* fail
    /// here: it yields a different key, so the first [`SecureChannel::open`]
    /// fails instead.
    pub fn finish(self, inbound: &[u8], role: Role) -> Result<SecureChannel> {
        let key = self
            .state
            .finish(inbound)
            .map_err(|e| anyhow!("pake failed: {e:?}"))?;
        SecureChannel::from_shared_key(&key, role)
    }
}

/// Authenticated encryption in both directions with counter nonces.
pub struct SecureChannel {
    send: ChaCha20Poly1305,
    recv: ChaCha20Poly1305,
    send_counter: u64,
    recv_counter: u64,
    /// Session-unique value both sides sign to prove key possession.
    pub transcript: [u8; 32],
}

impl SecureChannel {
    fn from_shared_key(key: &[u8], role: Role) -> Result<Self> {
        let hk = Hkdf::<Sha256>::new(None, key);
        let mut host_to_guest = [0u8; 32];
        let mut guest_to_host = [0u8; 32];
        let mut transcript = [0u8; 32];
        hk.expand(b"agonso-pair-v1 host->guest", &mut host_to_guest)
            .map_err(|_| anyhow!("hkdf"))?;
        hk.expand(b"agonso-pair-v1 guest->host", &mut guest_to_host)
            .map_err(|_| anyhow!("hkdf"))?;
        hk.expand(b"agonso-pair-v1 transcript", &mut transcript)
            .map_err(|_| anyhow!("hkdf"))?;
        let (send_key, recv_key) = match role {
            Role::Host => (host_to_guest, guest_to_host),
            Role::Guest => (guest_to_host, host_to_guest),
        };
        Ok(Self {
            send: ChaCha20Poly1305::new(Key::from_slice(&send_key)),
            recv: ChaCha20Poly1305::new(Key::from_slice(&recv_key)),
            send_counter: 0,
            recv_counter: 0,
            transcript,
        })
    }

    pub fn seal(&mut self, plaintext: &[u8]) -> Result<Vec<u8>> {
        let nonce = nonce(self.send_counter);
        self.send_counter += 1;
        self.send
            .encrypt(Nonce::from_slice(&nonce), plaintext)
            .map_err(|_| anyhow!("encryption failed"))
    }

    pub fn open(&mut self, ciphertext: &[u8]) -> Result<Vec<u8>> {
        ensure!(self.recv_counter < u64::MAX, "nonce exhausted");
        let nonce = nonce(self.recv_counter);
        let plain = self
            .recv
            .decrypt(Nonce::from_slice(&nonce), ciphertext)
            .map_err(|_| anyhow!("could not decrypt: the pairing code does not match"))?;
        self.recv_counter += 1;
        Ok(plain)
    }
}

fn nonce(counter: u64) -> [u8; 12] {
    let mut n = [0u8; 12];
    n[4..].copy_from_slice(&counter.to_be_bytes());
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pair(code_a: &str, code_b: &str) -> (SecureChannel, SecureChannel) {
        let a = Pake::start(code_a);
        let b = Pake::start(code_b);
        let (a_out, b_out) = (a.outbound.clone(), b.outbound.clone());
        (
            a.finish(&b_out, Role::Host).unwrap(),
            b.finish(&a_out, Role::Guest).unwrap(),
        )
    }

    #[test]
    fn matching_codes_talk() {
        let (mut host, mut guest) = pair("12-a-b", "12-a-b");
        assert_eq!(host.transcript, guest.transcript);
        let ct = host.seal(b"hello").unwrap();
        assert_eq!(guest.open(&ct).unwrap(), b"hello");
        let ct = guest.seal(b"back").unwrap();
        assert_eq!(host.open(&ct).unwrap(), b"back");
    }

    #[test]
    fn wrong_code_fails_to_decrypt() {
        let (mut host, mut guest) = pair("12-a-b", "12-a-c");
        let ct = host.seal(b"hello").unwrap();
        assert!(guest.open(&ct).is_err());
    }
}
