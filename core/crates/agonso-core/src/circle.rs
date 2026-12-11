//! The circle: a signed, hash-chained, append-only membership log.
//!
//! Security principle 1: *trust comes from the pairing code*. Membership is
//! decided solely by signatures of the circle's **controller** (the laptop that
//! created the circle). No server can add a device: every machine verifies the
//! whole chain from the genesis entry before accepting it.
//!
//! The log is replicated between machines: whenever a peer presents a longer,
//! valid log that extends ours, we adopt it ([`CircleLog::merge`]).

use std::collections::BTreeMap;

use anyhow::{Result, bail, ensure};
use iroh::SecretKey;
use serde::{Deserialize, Serialize};

use crate::{
    MachineId,
    identity::{sign_hex, verify_hex},
    util::{now_secs, sha256_hex},
};

const SIGNING_CONTEXT: &str = "agonso/circle-entry/v1";
const CIRCLE_ID_CONTEXT: &str = "agonso/circle-id/v1";
const CIRCLE_SALT_CONTEXT: &str = "agonso/circle-salt/v1";

/// The id of a circle created by `controller` with `salt`: the first 16 bytes
/// of SHA-256 over a fixed prefix, the controller's key and the salt. An id
/// made this way belongs to one controller: whoever shows the salt proves
/// which key created the circle, and nobody can find a salt that gives the
/// same id for another key. (The usage service checks exactly this, so it
/// need not take the first machine that calls itself the controller.)
pub fn circle_id_for(controller: &MachineId, salt: &[u8]) -> String {
    let mut bytes = CIRCLE_ID_CONTEXT.as_bytes().to_vec();
    bytes.extend_from_slice(controller.as_bytes());
    bytes.extend_from_slice(salt);
    sha256_hex(&bytes)[..32].to_string()
}

/// The salt of a circle created by `key` at `ts` (hex). It is a signature, so
/// the controller can make it again at any time and needs to store nothing.
fn circle_salt(key: &SecretKey, ts: u64) -> String {
    sign_hex(key, CIRCLE_SALT_CONTEXT, ts.to_string().as_bytes())
}

/// A membership operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Op {
    /// First entry: creates the circle and names its controller.
    Genesis {
        circle_id: String,
        name: String,
        controller: MachineId,
        controller_name: String,
    },
    /// Admit a machine (the result of a successful pairing).
    AddMember { id: MachineId, name: String },
    /// Remove a machine. It immediately loses access everywhere.
    RemoveMember { id: MachineId },
    /// Change a machine's display name.
    RenameMember { id: MachineId, name: String },
}

/// The signed payload of a log entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// Position in the log, starting at 0 for genesis.
    pub seq: u64,
    /// Hex SHA-256 of the previous [`SignedEntry`]; empty for genesis.
    pub prev: String,
    /// Unix timestamp (informational only, never used for ordering).
    pub ts: u64,
    pub op: Op,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedEntry {
    pub entry: Entry,
    pub signer: MachineId,
    pub sig: String,
}

impl SignedEntry {
    fn sign(key: &SecretKey, entry: Entry) -> Result<Self> {
        let bytes = serde_json::to_vec(&entry)?;
        Ok(Self {
            sig: sign_hex(key, SIGNING_CONTEXT, &bytes),
            signer: key.public(),
            entry,
        })
    }

    fn verify_signature(&self) -> Result<()> {
        let bytes = serde_json::to_vec(&self.entry)?;
        verify_hex(&self.signer, SIGNING_CONTEXT, &bytes, &self.sig)
    }

    /// Hash used to chain the next entry.
    pub fn hash(&self) -> String {
        sha256_hex(&serde_json::to_vec(self).expect("entry serializes"))
    }
}

/// A circle member as derived from the log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Member {
    pub id: MachineId,
    pub name: String,
    pub added_at: u64,
}

/// State obtained by replaying a verified log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CircleState {
    pub circle_id: String,
    pub name: String,
    pub controller: MachineId,
    pub members: BTreeMap<MachineId, Member>,
}

impl CircleState {
    pub fn is_member(&self, id: &MachineId) -> bool {
        self.members.contains_key(id)
    }
}

/// The replicated membership log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CircleLog {
    pub entries: Vec<SignedEntry>,
}

impl CircleLog {
    /// Create a new circle controlled by `key`.
    pub fn genesis(key: &SecretKey, name: &str, controller_name: &str) -> Result<Self> {
        let ts = now_secs();
        let salt = hex::decode(circle_salt(key, ts))?;
        let circle_id = circle_id_for(&key.public(), &salt);
        let entry = Entry {
            seq: 0,
            prev: String::new(),
            ts,
            op: Op::Genesis {
                circle_id,
                name: name.to_string(),
                controller: key.public(),
                controller_name: controller_name.to_string(),
            },
        };
        Ok(Self {
            entries: vec![SignedEntry::sign(key, entry)?],
        })
    }

    /// Append an operation. Only the controller may append.
    pub fn append(&mut self, key: &SecretKey, op: Op) -> Result<CircleState> {
        let state = self.verify()?;
        ensure!(
            key.public() == state.controller,
            "only the circle controller can change membership"
        );
        ensure!(
            !matches!(op, Op::Genesis { .. }),
            "genesis can only be the first entry"
        );
        if let Op::AddMember { name, .. } | Op::RenameMember { name, .. } = &op {
            ensure!(
                crate::net::sanitize::is_valid_name(name),
                "a machine name is one line of at most {} characters",
                crate::net::sanitize::MAX_NAME
            );
        }
        let last = self.entries.last().expect("verified log is non-empty");
        let entry = Entry {
            seq: last.entry.seq + 1,
            prev: last.hash(),
            ts: now_secs(),
            op,
        };
        let mut candidate = self.clone();
        candidate.entries.push(SignedEntry::sign(key, entry)?);
        let state = candidate.verify()?;
        *self = candidate;
        Ok(state)
    }

    /// Verify the whole chain and replay it into a [`CircleState`].
    pub fn verify(&self) -> Result<CircleState> {
        let Some(first) = self.entries.first() else {
            bail!("empty circle log")
        };
        let Op::Genesis {
            circle_id,
            name,
            controller,
            controller_name,
        } = &first.entry.op
        else {
            bail!("circle log must start with genesis");
        };
        ensure!(
            first.entry.seq == 0 && first.entry.prev.is_empty(),
            "malformed genesis"
        );
        ensure!(
            first.signer == *controller,
            "genesis must be signed by the controller"
        );
        first.verify_signature()?;

        // Names are shown, logged and put into file names and agent context:
        // whatever the log holds, the state only ever has clean one-liners.
        let clean = crate::net::sanitize::clean_name;
        let mut state = CircleState {
            circle_id: circle_id.clone(),
            name: clean(name),
            controller: *controller,
            members: BTreeMap::new(),
        };
        state.members.insert(
            *controller,
            Member {
                id: *controller,
                name: clean(controller_name),
                added_at: first.entry.ts,
            },
        );

        let mut prev_hash = first.hash();
        for (index, signed) in self.entries.iter().enumerate().skip(1) {
            ensure!(
                signed.entry.seq == index as u64,
                "entry {index} has wrong sequence number"
            );
            ensure!(
                signed.entry.prev == prev_hash,
                "entry {index} breaks the hash chain"
            );
            ensure!(
                signed.signer == state.controller,
                "entry {index} not signed by the controller"
            );
            signed.verify_signature()?;
            match &signed.entry.op {
                Op::Genesis { .. } => bail!("duplicate genesis at entry {index}"),
                Op::AddMember { id, name } => {
                    state.members.insert(
                        *id,
                        Member {
                            id: *id,
                            name: clean(name),
                            added_at: signed.entry.ts,
                        },
                    );
                }
                Op::RemoveMember { id } => {
                    ensure!(*id != state.controller, "the controller cannot be removed");
                    state.members.remove(id);
                }
                Op::RenameMember { id, name } => {
                    if let Some(member) = state.members.get_mut(id) {
                        member.name = clean(name);
                    }
                }
            }
            prev_hash = signed.hash();
        }
        Ok(state)
    }

    /// `(length, hash of last entry)`: a cheap summary peers compare.
    pub fn head(&self) -> (u64, String) {
        (
            self.entries.len() as u64,
            self.entries.last().map(|e| e.hash()).unwrap_or_default(),
        )
    }

    /// For the controller: the salt (hex) that shows the circle's id was made
    /// from its key. `None` for circles created before ids were made that way
    /// (their id is random) and on every other machine.
    pub fn controller_proof(&self, key: &SecretKey) -> Option<String> {
        let first = self.entries.first()?;
        let Op::Genesis { circle_id, .. } = &first.entry.op else {
            return None;
        };
        let salt = circle_salt(key, first.entry.ts);
        (circle_id_for(&key.public(), &hex::decode(&salt).ok()?) == *circle_id).then_some(salt)
    }

    pub fn genesis_hash(&self) -> Option<String> {
        self.entries.first().map(|e| e.hash())
    }

    /// For a machine that was removed and is not a member now: the log up to
    /// its removal. That much it may still be given, so it can verify that it
    /// is out; what happened in the circle afterwards is not its business.
    pub fn until_removal_of(&self, id: &MachineId) -> Option<CircleLog> {
        if self.verify().ok()?.is_member(id) {
            return None;
        }
        let last = self
            .entries
            .iter()
            .rposition(|e| matches!(&e.entry.op, Op::RemoveMember { id: gone } if gone == id))?;
        Some(CircleLog {
            entries: self.entries[..=last].to_vec(),
        })
    }

    /// Adopt `other` if it is a valid extension of this log.
    /// Returns `true` when the local log changed.
    pub fn merge(&mut self, other: &CircleLog) -> Result<bool> {
        other.verify()?;
        ensure!(
            self.genesis_hash() == other.genesis_hash(),
            "logs belong to different circles"
        );
        if other.entries.len() <= self.entries.len() {
            return Ok(false);
        }
        ensure!(
            other.entries[..self.entries.len()] == self.entries[..],
            "remote log diverges from local log"
        );
        *self = other.clone();
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn circle_id_belongs_to_its_controller() {
        let controller = SecretKey::generate();
        let log = CircleLog::genesis(&controller, "home", "laptop").unwrap();
        let state = log.verify().unwrap();
        assert_eq!(state.circle_id.len(), 32);
        let proof = log.controller_proof(&controller).unwrap();
        assert_eq!(log.controller_proof(&controller).unwrap(), proof);
        assert_eq!(
            circle_id_for(&controller.public(), &hex::decode(&proof).unwrap()),
            state.circle_id
        );
        // Another machine cannot prove it, with its own salt or the controller's.
        let other = SecretKey::generate();
        assert!(log.controller_proof(&other).is_none());
        assert_ne!(
            circle_id_for(&other.public(), &hex::decode(&proof).unwrap()),
            state.circle_id
        );
        // The same values as in the usage service's test.
        let key = SecretKey::from_bytes(&[7u8; 32]);
        assert_eq!(
            hex::encode(key.public().as_bytes()),
            "ea4a6c63e29c520abef5507b132ec5f9954776aebebe7b92421eea691446d22c"
        );
        assert_eq!(
            circle_id_for(&key.public(), &[1, 2, 3, 4]),
            "f8ece4a557fc8ace747e8f8f1081cd08"
        );
    }

    #[test]
    fn names_are_one_clean_line() {
        let key = iroh::SecretKey::from_bytes(&[7; 32]);
        let mut log = CircleLog::genesis(&key, "Home", "Laptop").unwrap();
        let other = iroh::SecretKey::from_bytes(&[8; 32]).public();
        let bad = Op::AddMember {
            id: other,
            name: "Mac\n[app] forged".into(),
        };
        assert!(log.append(&key, bad).is_err());
        let long = Op::AddMember {
            id: other,
            name: "x".repeat(65),
        };
        assert!(log.append(&key, long).is_err());
        let state = log
            .append(
                &key,
                Op::AddMember {
                    id: other,
                    name: "Mac Studio".into(),
                },
            )
            .unwrap();
        assert_eq!(state.members[&other].name, "Mac Studio");
    }

    #[test]
    fn genesis_add_remove_and_merge() {
        let controller = SecretKey::generate();
        let studio = SecretKey::generate();
        let mut log = CircleLog::genesis(&controller, "home", "laptop").unwrap();
        let copy = log.clone();

        let state = log
            .append(
                &controller,
                Op::AddMember {
                    id: studio.public(),
                    name: "studio".into(),
                },
            )
            .unwrap();
        assert!(state.is_member(&studio.public()));
        assert_eq!(state.members.len(), 2);

        // Non-controllers cannot append.
        assert!(
            log.clone()
                .append(
                    &studio,
                    Op::RemoveMember {
                        id: controller.public()
                    }
                )
                .is_err()
        );

        // A replica adopts the longer log.
        let mut replica = copy;
        assert!(replica.merge(&log).unwrap());
        assert!(log.until_removal_of(&studio.public()).is_none());
        assert_eq!(replica, log);
        assert!(!replica.merge(&log).unwrap());

        let state = log
            .append(
                &controller,
                Op::RemoveMember {
                    id: studio.public(),
                },
            )
            .unwrap();
        assert!(!state.is_member(&studio.public()));
    }

    #[test]
    fn rejects_forged_entries() {
        let controller = SecretKey::generate();
        let attacker = SecretKey::generate();
        let mut log = CircleLog::genesis(&controller, "home", "laptop").unwrap();
        log.append(
            &controller,
            Op::AddMember {
                id: attacker.public(),
                name: "x".into(),
            },
        )
        .unwrap();

        // Tamper with the member name: signature must fail.
        let mut tampered = log.clone();
        if let Op::AddMember { name, .. } = &mut tampered.entries[1].entry.op {
            *name = "evil".into();
        }
        assert!(tampered.verify().is_err());

        // A different circle cannot be merged.
        let mut other = CircleLog::genesis(&attacker, "evil", "attacker").unwrap();
        assert!(other.merge(&log).is_err());
    }
}
