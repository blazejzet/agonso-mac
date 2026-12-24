//! Messages sent from a phone into a working session outside Agonso (see
//! [`crate::daemon`]'s `steer_ext`).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SteerState {
    /// The agent reads it after its current step.
    Waiting,
    /// The agent has it.
    Read,
    /// The session finished without reading it.
    Missed,
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SteerMessage {
    pub id: String,
    pub text: String,
    pub at: u64,
    pub state: SteerState,
    #[serde(default)]
    pub read_at: Option<u64>,
}
