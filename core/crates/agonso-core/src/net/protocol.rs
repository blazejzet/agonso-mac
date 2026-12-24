//! Peer-to-peer wire protocol.
//!
//! One QUIC connection per peer pair (ALPN [`ALPN`]); every operation opens a
//! new bidirectional stream whose first frame is a JSON [`Request`]. The
//! responder answers with a JSON [`Response`] frame. Some requests then switch
//! the stream to raw bytes (TCP tunnels, file transfer) or to binary
//! [`crate::agents::attach`] frames (agent sessions).
//!
//! Frames are `u32` big-endian length + payload.

use anyhow::{Context, Result, bail};
use iroh::EndpointAddr;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::{
    agents::{AdapterInfo, SessionInfo, StartAgent},
    circle::CircleLog,
    projects::{
        ProjectSummary,
        fs::{FsOp, FsReply},
        handoff::{HandoffOffer, HandoffRequest, HandoffResult},
    },
    services::ServiceInfo,
    workshop::Manifest,
};

/// ALPN of the Agonso peer protocol. Bump the suffix on breaking changes.
pub const ALPN: &[u8] = b"agonso/peer/1";

/// Largest JSON frame we accept (manifests and logs are small).
const MAX_FRAME: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Request {
    /// Who are you, what do you offer me? → [`Response::Status`]
    Status,
    /// Send me your full circle log. → [`Response::Log`]
    Log,
    /// Open a TCP tunnel to one of your exposed services. → `Ok`, then raw bytes.
    Tcp { service: String },
    /// Send me your workshop manifest. → [`Response::Manifest`]
    WorkshopManifest,
    /// Send me a workshop file's content. → `Ok`, then raw bytes until finish.
    WorkshopFile { path: String, hash: String },
    /// Start an agent session on your machine. → [`Response::AgentStarted`]
    AgentStart(StartAgent),
    /// Stop one of your agent sessions. → `Ok`
    AgentStop { id: String },
    /// Type text into one of your agent sessions. → `Ok`
    AgentInput { id: String, data: String },
    /// Attach to one of your agent sessions. → `Ok`, then attach frames.
    AgentAttach {
        id: String,
        cols: u16,
        rows: u16,
        /// Peek mode: send only the last `tail` bytes of scrollback and don't
        /// count as a viewer.
        #[serde(default)]
        tail: Option<u32>,
    },
    /// Ask the controller to record a new name for the requesting machine. → `Ok`
    RenameSelf { name: String },
    /// Ask the controller to remove the requesting machine from the circle
    /// (it is leaving). → `Ok`, then the connection closes.
    LeaveCircle,
    /// Approve a workshop file on the responder (controller or allowed approvers only). → `Ok`
    /// `hash`: the content the approver read (required; older senders omit it).
    WorkshopApprove {
        path: String,
        #[serde(default)]
        hash: Option<String>,
    },
    /// A file operation on one of your shared projects (see
    /// [`crate::projects::fs`]). Raw payload bytes may follow. → [`Response::Fs`]
    Fs { project: String, op: FsOp },
    /// Receive a project handed off to you; an archive follows. →
    /// [`Response::HandoffDone`] (see [`crate::projects::handoff`])
    HandoffReceive(Box<HandoffOffer>),
    /// Move your project (and agent session) to another machine. →
    /// [`Response::HandoffDone`]
    HandoffStart(HandoffRequest),
    /// Something you see of me changed (services, sessions): poll me now. → `Ok`
    Changed,
    /// Start (or reuse) VS Code's web server for a folder of yours and let
    /// me use it. → [`Response::CodeServer`]
    CodeServer { path: String },
    /// Send me your settings (controller only). → [`Response::Config`]
    GetConfig,
    /// Change your settings (controller only). → [`Response::Config`]
    PatchConfig(Box<crate::control::types::ConfigPatch>),
    /// What one of your agent sessions' terminal shows, rendered.
    /// → [`Response::Peek`]
    AgentPeek { id: String, bytes: u32 },
    /// List agent sessions running outside Agonso, if you show them to me.
    /// → [`Response::External`]
    ExternalList,
    /// One of those sessions' recent messages. → [`Response::Transcript`]
    ExternalTranscript {
        #[serde(default)]
        agent: Option<String>,
        id: String,
        limit: u32,
    },
    /// Continue one of those sessions in an Agonso session on your machine.
    /// → [`Response::AgentStarted`]
    ExternalResume {
        #[serde(default)]
        agent: Option<String>,
        id: String,
        #[serde(default)]
        fork: Option<bool>,
        cols: u16,
        rows: u16,
        #[serde(default)]
        prompt: Option<String>,
    },
    /// Answer what one of those sessions asks (see
    /// [`crate::agents::questions`]). → `Ok`
    QuestionAnswer {
        id: String,
        answer: crate::agents::questions::Answer,
    },
    /// Write to one of those sessions while it works (see
    /// [`crate::agents::steer`]). → `Ok`
    Steer { id: String, text: String },
    /// Leave a note on your board, or answer one (`reply_to`). →
    /// [`Response::Note`] (see [`crate::board`])
    BoardPost { note: crate::board::NewNote },
    /// Notes on your board changed at or after `since` (unix seconds); with
    /// `thread`, only that note and its answers. → [`Response::Notes`]
    BoardRead {
        since: u64,
        #[serde(default)]
        thread: Option<String>,
    },
    /// Approve (or decline) a note on your board for your agent (only from
    /// machines you accept approvals from). → [`Response::Note`]
    BoardApprove { id: String, approve: bool },
    /// Answer your request for a secret: approved with the secret sealed to
    /// its one-time key, or declined (only from a phone that can open it). → `Ok`
    VaultAnswer {
        id: String,
        approve: bool,
        #[serde(default)]
        sealed: Option<crate::vault::Sealed>,
    },
}

impl Request {
    /// QUIC send priority for this request's stream (both directions).
    ///
    /// Bulk transfers yield to control traffic: over a slow or rate-limited
    /// relay, a screen-sharing tunnel must not starve status checks.
    pub fn priority(&self) -> i32 {
        match self {
            Request::Tcp { .. } => -10,
            Request::HandoffReceive(_) => -8,
            Request::WorkshopFile { .. } => -5,
            Request::Fs { .. } => -2,
            _ => 0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)] // Status is boxed; Log/Manifest are rare and short-lived
pub enum Response {
    Ok,
    Error {
        message: String,
    },
    Status(Box<PeerStatus>),
    Log(CircleLog),
    Manifest(Manifest),
    AgentStarted(SessionInfo),
    Fs(FsReply),
    HandoffDone(HandoffResult),
    CodeServer(CodeServerInfo),
    Config(Box<crate::config::Config>),
    /// `shared` is false when the responder doesn't show them to you.
    External {
        shared: bool,
        sessions: Vec<crate::agents::external::ExternalSession>,
    },
    Transcript(Box<crate::agents::external::ExternalTranscript>),
    Peek(crate::control::types::SessionPeek),
    // Named fields: a note has a `kind` of its own, which would clash with
    // this enum's tag.
    Note {
        note: Box<crate::board::Note>,
    },
    Notes {
        notes: Vec<crate::board::Note>,
    },
}

/// Where a machine's VS Code web server is (see `daemon::vscode`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CodeServerInfo {
    /// Service to forward (`vscode`).
    pub service: String,
    /// Connection token (`?tkn=`).
    pub token: String,
    /// The folder, resolved on that machine.
    pub path: String,
}

impl Response {
    pub fn error(err: impl std::fmt::Display) -> Self {
        Response::Error {
            message: err.to_string(),
        }
    }

    /// Turn `Error` into `Err`, pass everything else through.
    pub fn into_result(self) -> Result<Response> {
        match self.cleaned() {
            Response::Error { message } => bail!("{message}"),
            other => Ok(other),
        }
    }

    /// An error message is the other machine's text and ends up in this
    /// machine's log and on its screen: one line, no control characters.
    pub fn cleaned(self) -> Response {
        match self {
            Response::Error { message } => Response::Error {
                message: crate::net::sanitize::clean_line(&message, 500),
            },
            other => other,
        }
    }
}

/// What a peer reports about itself (filtered for the requester).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PeerStatus {
    pub name: String,
    pub version: String,
    pub platform: String,
    pub addr: EndpointAddr,
    /// `(length, head hash)` of the peer's circle log.
    pub circle_head: (u64, String),
    /// Services this peer exposes *to the requester*.
    pub services: Vec<ServiceInfo>,
    /// Agent CLIs available on the peer.
    pub adapters: Vec<AdapterInfo>,
    /// Agent sessions running on the peer.
    pub sessions: Vec<SessionInfo>,
    /// Whether the peer accepts agent sessions started from other machines.
    pub accepts_remote_agents: bool,
    /// Digest of the peer's workshop manifest; differs from ours → sync.
    pub workshop_digest: String,
    /// Workshop files waiting for approval on the peer.
    #[serde(default)]
    pub pending_approvals: Vec<PendingApproval>,
    /// Whether the peer accepts workshop approvals from the requester.
    #[serde(default)]
    pub accepts_approvals_from_you: bool,
    /// `desktop` or `mobile`.
    /// Named `device_kind` because `kind` is the `Response` enum's tag.
    #[serde(default = "default_kind")]
    pub device_kind: String,
    /// Project folders this peer shares *with the requester*.
    #[serde(default)]
    pub projects: Vec<ProjectSummary>,
    /// SSH user, client key and host keys (see [`crate::ssh`]).
    #[serde(default)]
    pub ssh: Option<crate::ssh::SshPeerInfo>,
    /// What the peer's agent sessions are doing, without text (see
    /// [`crate::agents::activity`]); none from older versions or when the
    /// peer doesn't share it.
    #[serde(default)]
    pub activity: Option<crate::agents::activity::MachineActivity>,
    /// The controller's newest list of isolated machines (see
    /// [`crate::isolation`]); every machine passes it on.
    #[serde(default)]
    pub isolation: Option<crate::isolation::SignedIsolation>,
    /// The peer's board, without text (see [`crate::board`]).
    #[serde(default)]
    pub board: Option<crate::board::BoardSummary>,
    /// Agent work goes to the peer only as notes on its board.
    #[serde(default)]
    pub board_only: bool,
    /// Where the peer (a phone) receives push notifications; members only.
    /// See [`crate::push`].
    #[serde(default)]
    pub push: Option<crate::push::PushTarget>,
    /// The peer's (a phone's) public vault key; see [`crate::vault`].
    #[serde(default)]
    pub vault_key: Option<crate::vault::VaultKey>,
    /// The peer's requests for secrets that the requester can open.
    #[serde(default)]
    pub vault_requests: Vec<VaultRequestInfo>,
    /// The controller's newest list of phones that may open secrets (see
    /// [`crate::vault_recipients`]); every machine passes it on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vault_recipients: Option<crate::vault_recipients::SignedVaultRecipients>,
}

/// A machine asks for a secret from the vault (see [`crate::vault`]).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultRequestInfo {
    pub id: String,
    /// The secret's name.
    pub name: String,
    /// Why it is needed, in the asking agent's words.
    pub reason: String,
    /// The agent asking (`claude-code`, …), if known.
    #[serde(default)]
    pub agent: Option<String>,
    pub created_at: u64,
    pub expires_at: u64,
    /// Seal the answer to this one-time key, with the request id as its name.
    pub reply_key: crate::vault::VaultKey,
    /// The stored secret, for the phone to open. For an export, a marker
    /// sealed to the phones (they open `bundle` instead).
    pub sealed: crate::vault::Sealed,
    /// An export (`name` is [`crate::vault::EXPORT_NAME`]): every stored
    /// secret. The phone opens the ones it can and answers with one
    /// [`crate::vault::Export`] as JSON. Phones before 0.6.23 drop such requests.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bundle: Vec<crate::vault::Sealed>,
}

impl VaultRequestInfo {
    pub fn is_export(&self) -> bool {
        self.name == crate::vault::EXPORT_NAME
    }
}

fn default_kind() -> String {
    "desktop".to_string()
}

/// A workshop file waiting for approval.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PendingApproval {
    pub path: String,
    pub author: crate::MachineId,
    pub version: u64,
    pub size: u64,
    /// SHA-256 of the waiting content (older senders: empty).
    #[serde(default)]
    pub hash: String,
}

pub async fn write_frame<W: AsyncWrite + Unpin, T: Serialize>(
    writer: &mut W,
    value: &T,
) -> Result<()> {
    let bytes = serde_json::to_vec(value)?;
    writer.write_u32(bytes.len() as u32).await?;
    writer.write_all(&bytes).await?;
    writer.flush().await?;
    Ok(())
}

pub async fn read_frame<R: AsyncRead + Unpin, T: DeserializeOwned>(reader: &mut R) -> Result<T> {
    read_frame_max(reader, MAX_FRAME).await
}

/// [`read_frame`] with a smaller limit, for places where only small frames
/// are expected. Memory is taken as the bytes arrive, not for the length the
/// sender announces: a peer that announces a large frame and sends nothing
/// costs nothing.
pub async fn read_frame_max<R: AsyncRead + Unpin, T: DeserializeOwned>(
    reader: &mut R,
    max: usize,
) -> Result<T> {
    let len = reader.read_u32().await.context("reading frame length")? as usize;
    if len > max {
        bail!("frame too large: {len} bytes");
    }
    let mut buf = Vec::with_capacity(len.min(64 * 1024));
    reader
        .take(len as u64)
        .read_to_end(&mut buf)
        .await
        .context("reading frame")?;
    if buf.len() != len {
        bail!("frame cut short: {} of {len} bytes", buf.len());
    }
    serde_json::from_slice(&buf).context("decoding frame")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Field names inside `Response` variants must not collide with its tag.
    #[test]
    fn status_response_roundtrips() {
        let key = iroh::SecretKey::generate();
        let status = PeerStatus {
            name: "studio".into(),
            version: "0".into(),
            platform: "macos".into(),
            addr: iroh::EndpointAddr::new(key.public()),
            circle_head: (1, "x".into()),
            services: vec![],
            adapters: vec![],
            sessions: vec![],
            accepts_remote_agents: false,
            workshop_digest: String::new(),
            pending_approvals: vec![],
            accepts_approvals_from_you: false,
            device_kind: "desktop".into(),
            projects: vec![],
            ssh: None,
            activity: None,
            isolation: None,
            board: None,
            board_only: false,
            push: None,
            vault_key: None,
            vault_recipients: None,
            vault_requests: vec![],
        };
        let json = serde_json::to_vec(&Response::Status(Box::new(status))).unwrap();
        let back: Response = serde_json::from_slice(&json).unwrap();
        assert!(matches!(back, Response::Status(s) if s.device_kind == "desktop"));
    }

    /// A note has a `kind` of its own: it must survive both enums' tags.
    #[test]
    fn board_messages_roundtrip() {
        use crate::board::{NewNote, Note, NoteKind, NoteState};
        let request = Request::BoardPost {
            note: NewNote {
                kind: NoteKind::Question,
                text: "why?".into(),
                reply_to: None,
                agent: None,
            },
        };
        let back: Request = serde_json::from_slice(&serde_json::to_vec(&request).unwrap()).unwrap();
        assert!(matches!(back, Request::BoardPost { note } if note.kind == NoteKind::Question));

        let note = Note {
            id: "abc".into(),
            kind: NoteKind::Task,
            author: iroh::SecretKey::generate().public(),
            agent: None,
            reply_to: None,
            text: "do it".into(),
            state: NoteState::Taken,
            replies: 0,
            created_at: 1,
            updated_at: 2,
            approved_by: None,
        };
        let response = Response::Notes {
            notes: vec![note.clone()],
        };
        let back: Response =
            serde_json::from_slice(&serde_json::to_vec(&response).unwrap()).unwrap();
        assert!(matches!(back, Response::Notes { notes } if notes == vec![note.clone()]));
        let response = Response::Note {
            note: Box::new(note),
        };
        let back: Response =
            serde_json::from_slice(&serde_json::to_vec(&response).unwrap()).unwrap();
        assert!(matches!(back, Response::Note { note } if note.kind == NoteKind::Task));
    }
}
