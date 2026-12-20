//! Isolated machines: members of the circle that are reached only through
//! their board (see [`crate::board`]).
//!
//! The circle's controller decides which machines are isolated and signs the
//! list. Every machine keeps the newest list it has seen and passes it on in
//! its status answer. It is not part of the circle log, so machines that
//! don't know about isolation keep reading the log as before (they just
//! don't enforce it).
//!
//! An isolated machine stays a member: it is listed, shows what its agents
//! are doing (without text, if it shares that) and keeps the circle log in
//! sync. Between it and any other machine only these requests pass, in both
//! directions: status, the circle log, "poll me now", a rename, and the
//! board (leave a note, read notes). No services, ports, folders, SSH keys,
//! workshop, settings or agent sessions. Both sides enforce it, so a machine
//! the controller isolated can't reach the others even if it ignores the list.

use std::collections::BTreeSet;

use anyhow::{Result, ensure};
use iroh::SecretKey;
use serde::{Deserialize, Serialize};

use crate::{
    MachineId,
    circle::CircleState,
    identity::{sign_hex, verify_hex},
    net::Request,
};

const SIGNING_CONTEXT: &str = "agonso/isolation/v1";

/// Which machines of a circle are isolated.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Isolation {
    pub circle_id: String,
    /// Grows with every change; the highest valid one wins.
    pub seq: u64,
    pub ts: u64,
    pub machines: BTreeSet<MachineId>,
}

/// [`Isolation`] signed by the circle's controller.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignedIsolation {
    pub isolation: Isolation,
    pub signer: MachineId,
    pub sig: String,
}

impl SignedIsolation {
    pub fn sign(key: &SecretKey, isolation: Isolation) -> Result<Self> {
        let bytes = serde_json::to_vec(&isolation)?;
        Ok(Self {
            sig: sign_hex(key, SIGNING_CONTEXT, &bytes),
            signer: key.public(),
            isolation,
        })
    }

    /// Signed by `circle`'s controller, for `circle`.
    pub fn verify(&self, circle: &CircleState) -> Result<()> {
        ensure!(
            self.signer == circle.controller,
            "the isolation list is not signed by the circle's controller"
        );
        ensure!(
            self.isolation.circle_id == circle.circle_id,
            "the isolation list is for another circle"
        );
        ensure!(
            self.isolation.machines.len() <= 512,
            "the isolation list is too long"
        );
        let bytes = serde_json::to_vec(&self.isolation)?;
        verify_hex(&self.signer, SIGNING_CONTEXT, &bytes, &self.sig)
    }

    pub fn isolates(&self, id: &MachineId) -> bool {
        self.isolation.machines.contains(id)
    }

    /// `other` is valid for `circle` and newer than `current`.
    pub fn newer(
        current: Option<&SignedIsolation>,
        other: &SignedIsolation,
        circle: &CircleState,
    ) -> bool {
        other.verify(circle).is_ok()
            && current.is_none_or(|c| {
                c.isolation.circle_id != circle.circle_id || other.isolation.seq > c.isolation.seq
            })
    }
}

/// The requests that pass between an isolated machine and the others.
pub fn passes(request: &Request) -> bool {
    matches!(
        request,
        Request::Status
            | Request::Log
            | Request::Changed
            | Request::RenameSelf { .. }
            | Request::LeaveCircle
            | Request::BoardPost { .. }
            | Request::BoardRead { .. }
            | Request::BoardApprove { .. }
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::circle::CircleLog;

    #[test]
    fn only_the_controller_isolates() {
        let controller = SecretKey::from_bytes(&[1; 32]);
        let other = SecretKey::from_bytes(&[2; 32]);
        let log = CircleLog::genesis(&controller, "home", "laptop").unwrap();
        let state = log.verify().unwrap();
        let isolation = Isolation {
            circle_id: state.circle_id.clone(),
            seq: 1,
            ts: 0,
            machines: [other.public()].into(),
        };
        let signed = SignedIsolation::sign(&controller, isolation.clone()).unwrap();
        assert!(signed.verify(&state).is_ok());
        assert!(signed.isolates(&other.public()));
        assert!(SignedIsolation::newer(None, &signed, &state));
        assert!(!SignedIsolation::newer(Some(&signed), &signed, &state));

        let forged = SignedIsolation::sign(&other, isolation.clone()).unwrap();
        assert!(forged.verify(&state).is_err());
        let mut tampered = signed.clone();
        tampered.isolation.machines.clear();
        assert!(tampered.verify(&state).is_err());

        let mut elsewhere = isolation;
        elsewhere.circle_id = "another".into();
        let elsewhere = SignedIsolation::sign(&controller, elsewhere).unwrap();
        assert!(elsewhere.verify(&state).is_err());
    }

    #[test]
    fn only_notes_pass() {
        assert!(passes(&Request::Status));
        assert!(passes(&Request::BoardRead {
            since: 0,
            thread: None
        }));
        assert!(!passes(&Request::Tcp {
            service: "ssh".into()
        }));
        assert!(!passes(&Request::WorkshopManifest));
        assert!(!passes(&Request::GetConfig));
        assert!(!passes(&Request::ExternalList));
    }
}
