//! Which phones may open the vault's secrets (see [`crate::vault`]).
//!
//! A phone sends its public vault key with its status, and every Mac seals
//! new secrets to the keys it knows. Taking any member's word for it would
//! let any member (or a modified build on one) call itself a phone and read
//! every secret stored afterwards. So the circle's controller decides: it
//! asks the person at its screen once per new key, signs the list of
//! machines and their keys, and every machine passes the newest list on in
//! its status, like [`crate::isolation`]. A Mac seals only to keys on the
//! list (and to the ones it already used before lists existed, until the
//! controller's first list replaces them).

use std::collections::BTreeMap;

use anyhow::{Result, ensure};
use iroh::SecretKey;
use serde::{Deserialize, Serialize};

use crate::{
    MachineId,
    circle::CircleState,
    identity::{sign_hex, verify_hex},
    vault::VaultKey,
};

const SIGNING_CONTEXT: &str = "agonso/vault-recipients/v1";
/// More phones than any circle has.
const MAX_RECIPIENTS: usize = 64;

/// The phones of a circle that may open its secrets, with their keys.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VaultRecipients {
    pub circle_id: String,
    /// Grows with every change; the highest valid one wins.
    pub seq: u64,
    pub ts: u64,
    pub keys: BTreeMap<MachineId, VaultKey>,
}

/// [`VaultRecipients`] signed by the circle's controller.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedVaultRecipients {
    pub recipients: VaultRecipients,
    pub signer: MachineId,
    pub sig: String,
}

impl SignedVaultRecipients {
    pub fn sign(key: &SecretKey, recipients: VaultRecipients) -> Result<Self> {
        let bytes = serde_json::to_vec(&recipients)?;
        Ok(Self {
            sig: sign_hex(key, SIGNING_CONTEXT, &bytes),
            signer: key.public(),
            recipients,
        })
    }

    /// Signed by `circle`'s controller, for `circle`.
    pub fn verify(&self, circle: &CircleState) -> Result<()> {
        ensure!(
            self.signer == circle.controller,
            "the vault's list of phones is not signed by the circle's controller"
        );
        ensure!(
            self.recipients.circle_id == circle.circle_id,
            "the vault's list of phones is for another circle"
        );
        ensure!(
            self.recipients.keys.len() <= MAX_RECIPIENTS,
            "the vault's list of phones is too long"
        );
        let bytes = serde_json::to_vec(&self.recipients)?;
        verify_hex(&self.signer, SIGNING_CONTEXT, &bytes, &self.sig)
    }

    /// Whether `machine` may open secrets with `key`.
    pub fn allows(&self, machine: &MachineId, key: &VaultKey) -> bool {
        same_key(self.recipients.keys.get(machine), key)
    }
}

/// `a` is the same public key as `b` (however its text was spelled).
pub fn same_key(a: Option<&VaultKey>, b: &VaultKey) -> bool {
    match (a.map(|a| a.parse()), b.parse()) {
        (Some(Ok(a)), Ok(b)) => a == b,
        _ => false,
    }
}

impl SignedVaultRecipients {
    /// `other` is valid for `circle` and newer than `current`.
    pub fn newer(
        current: Option<&SignedVaultRecipients>,
        other: &SignedVaultRecipients,
        circle: &CircleState,
    ) -> bool {
        other.verify(circle).is_ok()
            && current.is_none_or(|c| {
                c.recipients.circle_id != circle.circle_id
                    || other.recipients.seq > c.recipients.seq
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::circle::CircleLog;

    fn key(n: u8) -> VaultKey {
        use base64::Engine;
        use p256::elliptic_curve::sec1::ToEncodedPoint;
        let secret = p256::SecretKey::from_slice(&[n; 32]).unwrap();
        let point = secret.public_key().to_encoded_point(false);
        VaultKey {
            public_key: base64::engine::general_purpose::STANDARD.encode(point.as_bytes()),
        }
    }

    #[test]
    fn only_the_controller_names_phones() {
        let controller = SecretKey::from_bytes(&[1; 32]);
        let phone = SecretKey::from_bytes(&[2; 32]);
        let log = CircleLog::genesis(&controller, "home", "laptop").unwrap();
        let state = log.verify().unwrap();
        let recipients = VaultRecipients {
            circle_id: state.circle_id.clone(),
            seq: 1,
            ts: 0,
            keys: [(phone.public(), key(3))].into(),
        };
        let signed = SignedVaultRecipients::sign(&controller, recipients.clone()).unwrap();
        assert!(signed.verify(&state).is_ok());
        assert!(signed.allows(&phone.public(), &key(3)));
        assert!(!signed.allows(&phone.public(), &key(4)));
        assert!(!signed.allows(&controller.public(), &key(3)));
        assert!(SignedVaultRecipients::newer(None, &signed, &state));
        assert!(!SignedVaultRecipients::newer(
            Some(&signed),
            &signed,
            &state
        ));

        // A member can't sign a list naming itself.
        let forged = SignedVaultRecipients::sign(&phone, recipients.clone()).unwrap();
        assert!(forged.verify(&state).is_err());
        let mut tampered = signed.clone();
        tampered.recipients.keys.insert(controller.public(), key(5));
        assert!(tampered.verify(&state).is_err());

        let mut elsewhere = recipients;
        elsewhere.circle_id = "another".into();
        let elsewhere = SignedVaultRecipients::sign(&controller, elsewhere).unwrap();
        assert!(elsewhere.verify(&state).is_err());
    }
}
