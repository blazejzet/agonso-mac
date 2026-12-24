//! JSON types of the local control API (see `docs/CONTROL_API.md`).

use iroh::EndpointAddr;
use serde::{Deserialize, Serialize};

use crate::{
    MachineId,
    agents::{AdapterInfo, SessionInfo},
    pairing::JoinRequest,
    projects::{ProjectInfo, ProjectSummary, handoff::HandoffResult},
    services::ServiceInfo,
    workshop::{BlockedView, EntryView},
};

pub use crate::updates::{InstallView, ReleaseInfo, UpdateState, UpdateView};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MachineView {
    pub id: MachineId,
    pub name: String,
    /// Label used in `service.machine` names.
    pub slug: String,
    pub is_self: bool,
    pub is_controller: bool,
    pub online: bool,
    pub last_seen: Option<u64>,
    pub platform: Option<String>,
    pub version: Option<String>,
    /// `direct`, `relay` or `mixed`, when connected.
    pub connection: Option<String>,
    /// Round trip of the last status request (ms).
    #[serde(default)]
    pub latency_ms: Option<u64>,
    pub last_error: Option<String>,
    /// Reached only through its board (see [`crate::isolation`]).
    #[serde(default)]
    pub isolated: bool,
    /// Agent work goes to it only as notes on its board.
    #[serde(default)]
    pub board_only: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CircleView {
    pub id: String,
    pub name: String,
    pub controller: MachineId,
    pub is_controller: bool,
    pub members: Vec<MachineView>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatusView {
    pub version: String,
    /// Build edition: `official` or `public` (see `agonso_core::edition`).
    #[serde(default)]
    pub edition: String,
    pub me: MachineView,
    pub addr: EndpointAddr,
    pub circle: Option<CircleView>,
    pub rendezvous_url: String,
    pub workshop_dir: String,
    pub proxy_port: u16,
    pub allow_remote_agents: bool,
    /// Home relay of this machine, if connected to one.
    #[serde(default)]
    pub relay_url: Option<String>,
    /// The relay setting changed: Agonso restarts to use it once no agent
    /// session runs (see `ConfigPatch::relay`).
    #[serde(default)]
    pub relay_restart_pending: bool,
    /// Port of the model gateway (0 = disabled).
    #[serde(default)]
    pub models_port: u16,
    /// Update status of this machine (absent from older daemons).
    #[serde(default)]
    pub update: Option<UpdateView>,
    /// Dev servers of sessions started here on other machines appear on
    /// this machine's localhost.
    #[serde(default)]
    pub auto_forward_session_ports: bool,
    /// Docker containers are exposed to the circle automatically.
    #[serde(default)]
    pub auto_expose_docker: bool,
    #[serde(default)]
    pub auto_mount_projects: bool,
    #[serde(default)]
    pub auto_share_screen: bool,
    #[serde(default)]
    pub auto_share_ssh: bool,
    #[serde(default)]
    pub ssh_client_config: bool,
    #[serde(default)]
    pub auto_share_models: bool,
    #[serde(default)]
    pub keep_awake: bool,
    #[serde(default)]
    pub workshop_auto_approve: bool,
    #[serde(default)]
    pub external_sessions: bool,
    #[serde(default)]
    pub share_external_with_controller: bool,
    #[serde(default)]
    pub share_external_with_circle: bool,
    /// Phones read those sessions and answer their questions.
    #[serde(default)]
    pub phones_answer_external: bool,
    /// Whether Agonso is keeping the Mac awake right now (`keep_awake`, on
    /// AC power, other machines in the circle).
    #[serde(default)]
    pub kept_awake: bool,
    #[serde(default)]
    pub auto_share_session_folders: bool,
    #[serde(default)]
    pub session_mcp: bool,
    #[serde(default)]
    pub integrate_agents: bool,
    /// `config.vscode_extension_auto`: null = not decided yet (ask the user).
    #[serde(default)]
    pub vscode_extension_auto: Option<bool>,
}

/// State of a pairing in progress.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum PairingState {
    /// Host: showing `code`, waiting for the controller to type it in.
    ShowingCode {
        code: String,
        expires_at: u64,
    },
    /// Guest: connecting with the typed code.
    Connecting,
    /// Guest: the code matched; the user must confirm adding this machine.
    AwaitingConfirmation {
        request: JoinRequest,
    },
    /// Host, on the iPhone (its app asks; Macs ask in a dialog): the circle
    /// to join, its controller and the check words the controller showed.
    /// Answered with `POST /v1/circle/pair/{job}/confirm`.
    ConfirmingJoin {
        circle_name: String,
        controller_name: String,
        check: String,
    },
    /// Host: joined a circle. Guest: machine added.
    Done {
        circle_name: String,
        machine_name: String,
    },
    Failed {
        error: String,
    },
    Cancelled,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairingView {
    pub id: String,
    /// `host` (this machine joins) or `guest` (this machine adds another).
    pub role: String,
    #[serde(flatten)]
    pub state: PairingState,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GuestPairRequest {
    pub code: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConfirmRequest {
    pub accept: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExposeRequest {
    pub name: String,
    pub port: u16,
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub protocol: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    /// Machine names/ids allowed to use the service; empty = whole circle.
    #[serde(default)]
    pub allow: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteServices {
    pub machine: MachineView,
    pub services: Vec<ServiceInfo>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForwardView {
    pub machine: MachineView,
    pub service: String,
    pub local_port: u16,
    pub url: String,
    /// Created automatically for a remote session's dev server.
    #[serde(default)]
    pub auto: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServicesView {
    pub local: Vec<ServiceInfo>,
    pub remote: Vec<RemoteServices>,
    pub forwards: Vec<ForwardView>,
    pub proxy_port: u16,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ForwardRequest {
    pub machine: String,
    pub service: String,
    #[serde(default)]
    pub local_port: Option<u16>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkshopView {
    pub dir: String,
    pub digest: String,
    pub entries: Vec<WorkshopEntryView>,
    pub blocked: Vec<BlockedView>,
    /// Files from circle members are trusted without asking.
    #[serde(default)]
    pub auto_approve: bool,
    /// The external git repository, when one is connected.
    #[serde(default)]
    pub git: Option<crate::workshop::git::GitState>,
}

/// `POST /v1/workshop/git`: connect a repository (`remote`), or disconnect
/// (`remote` empty or absent). The workshop's files stay either way.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct WorkshopGitRequest {
    #[serde(default)]
    pub remote: Option<String>,
    #[serde(default)]
    pub branch: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkshopEntryView {
    #[serde(flatten)]
    pub entry: EntryView,
    pub author_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApproveRequest {
    pub path: String,
    /// The content being approved (`EntryView::hash`); default: the content
    /// there when the request arrives.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MachineAgents {
    pub machine: MachineView,
    pub accepts_remote_agents: bool,
    pub adapters: Vec<AdapterInfo>,
    pub sessions: Vec<SessionInfo>,
}

/// Credentials for sandboxed agent sessions on this Mac (`/v1/credentials`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CredentialsView {
    /// Keychain service holding the values.
    pub keychain_service: String,
    pub credentials: Vec<CredentialView>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CredentialView {
    /// Environment variable name, e.g. `CLAUDE_CODE_OAUTH_TOKEN`.
    pub name: String,
    /// Agent ids it is given to (empty: every agent).
    pub agents: Vec<String>,
    /// A value is in the Keychain.
    pub stored: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SetCredentialRequest {
    pub name: String,
    pub value: String,
    /// Agent ids (default: the usual ones for well-known names, else all).
    #[serde(default)]
    pub agents: Option<Vec<String>>,
}

/// Every agent session on every machine in one list: the ones Agonso
/// started and the ones started elsewhere (`GET /v1/console`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConsoleView {
    pub machines: Vec<ConsoleMachine>,
    /// All sessions, the ones waiting for the user first.
    pub sessions: Vec<ConsoleSession>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConsoleMachine {
    pub machine: MachineView,
    /// Agonso sessions there can be started and controlled from here.
    pub accepts_remote_agents: bool,
    /// Its sessions started outside Agonso are visible from here.
    pub shows_outside: bool,
    /// Agent CLIs installed there (adapter ids).
    #[serde(default)]
    pub agents: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConsoleSession {
    /// `<machine slug>/<id>`, as `agonso agent attach|peek|send|stop` take it.
    pub target: String,
    pub machine: MachineView,
    pub id: String,
    /// `agonso` (started by Agonso) or `outside` (VS Code, Xcode, a terminal, ...).
    pub origin: String,
    pub agent: String,
    pub agent_name: String,
    /// Where it runs: "Agonso", "Agonso (container)", "VS Code", ...
    pub source: String,
    pub cwd: String,
    pub title: String,
    /// `waiting` (needs an answer), `working`, `idle`, `exited` or `closed`.
    pub state: String,
    /// The question, when waiting.
    #[serde(default)]
    pub question: Option<String>,
    /// Last activity (unix seconds).
    #[serde(default)]
    pub updated_at: Option<u64>,
    /// Can be attached to, typed into and stopped from here.
    pub controllable: bool,
}

/// Agent sessions started outside Agonso, per machine that shows them to us.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExternalView {
    /// Whether this Mac looks for them (`external_sessions`).
    pub enabled: bool,
    pub machines: Vec<MachineExternal>,
}

/// What every agent session of the circle is doing (`GET /v1/activity`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActivityView {
    pub at: u64,
    /// This machine first, then every other member.
    pub machines: Vec<MachineActivityView>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MachineActivityView {
    pub machine: MachineView,
    /// `desktop` or `mobile` (phones, Apple TV).
    pub device_kind: String,
    /// None while the machine is offline.
    pub activity: Option<crate::agents::activity::MachineActivity>,
    /// The machine sent its own summary (false: an older version, only its
    /// Agonso sessions are known).
    pub reported: bool,
    /// Its board, without text (none from older versions).
    #[serde(default)]
    pub board: Option<crate::board::BoardSummary>,
}

/// Notes on one machine's board (`GET /v1/board`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BoardView {
    pub machine: MachineView,
    /// When they were read: pass it as `since` to get only what changes next.
    pub at: u64,
    /// Oldest first.
    pub notes: Vec<crate::board::Note>,
    /// Names of the machines that wrote them.
    #[serde(default)]
    pub authors: std::collections::BTreeMap<MachineId, String>,
}

/// Leave a note on a board (`POST /v1/board`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BoardPostRequest {
    /// Whose board (default: this machine's).
    #[serde(default)]
    pub machine: Option<String>,
    pub kind: crate::board::NoteKind,
    pub text: String,
    /// Answer this note (its kind is then `reply`).
    #[serde(default)]
    pub reply_to: Option<String>,
    /// The agent writing it (`claude-code`, `codex`, …).
    #[serde(default)]
    pub agent: Option<String>,
}

/// Change where a note on this machine's board stands (`POST /v1/board/mark`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BoardMarkRequest {
    pub id: String,
    pub state: crate::board::NoteState,
}

/// Isolate a machine or let it back in (`POST /v1/isolation`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct IsolationRequest {
    pub machine: String,
    pub isolated: bool,
}

/// The machines reached only through their board (`GET /v1/isolation`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct IsolationView {
    pub machines: Vec<MachineView>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MachineExternal {
    pub machine: MachineView,
    pub sessions: Vec<crate::agents::external::ExternalSession>,
}

/// Continue an external session in an Agonso session on its machine.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ExternalResumeRequest {
    /// Machine the session is on (default: this one).
    #[serde(default)]
    pub machine: Option<String>,
    pub id: String,
    /// `claude-code` or `codex` (default: whichever has the id).
    #[serde(default)]
    pub agent: Option<String>,
    /// Continue as a new conversation, leaving the original untouched.
    /// Default: when the original is still open in its app.
    #[serde(default)]
    pub fork: Option<bool>,
    #[serde(default)]
    pub cols: Option<u16>,
    #[serde(default)]
    pub rows: Option<u16>,
    /// The next message to the agent, typed for the user.
    #[serde(default)]
    pub prompt: Option<String>,
}

/// `POST /v1/steer`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SteerRequest {
    pub machine: String,
    /// Conversation id.
    pub id: String,
    pub text: String,
}

/// `POST /v1/questions/answer`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuestionAnswerRequest {
    pub machine: String,
    pub id: String,
    #[serde(flatten)]
    pub answer: crate::agents::questions::Answer,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentsView {
    pub machines: Vec<MachineAgents>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StartAgentRequest {
    /// Machine name/id; default this machine.
    #[serde(default)]
    pub machine: Option<String>,
    pub adapter: String,
    #[serde(default)]
    pub runtime: Option<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    #[serde(default)]
    pub args: Vec<String>,
    /// Initial task for the agent.
    #[serde(default)]
    pub prompt: Option<String>,
    #[serde(default)]
    pub cols: Option<u16>,
    #[serde(default)]
    pub rows: Option<u16>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StartedAgent {
    pub machine: MachineView,
    pub session: SessionInfo,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InputRequest {
    pub text: String,
    /// Press Enter after the text.
    #[serde(default)]
    pub enter: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ConfigPatch {
    pub machine_name: Option<String>,
    pub allow_remote_agents: Option<bool>,
    pub rendezvous_url: Option<String>,
    /// Machines (names or ids) allowed to approve workshop files here remotely.
    #[serde(default)]
    pub remote_approvers: Option<Vec<String>>,
    /// Install updates automatically.
    #[serde(default)]
    pub auto_update: Option<bool>,
    /// Release channel (`stable`, `beta`).
    #[serde(default)]
    pub update_channel: Option<String>,
    #[serde(default)]
    pub auto_forward_session_ports: Option<bool>,
    #[serde(default)]
    pub auto_expose_docker: Option<bool>,
    #[serde(default)]
    pub auto_mount_projects: Option<bool>,
    #[serde(default)]
    pub auto_share_screen: Option<bool>,
    #[serde(default)]
    pub auto_share_ssh: Option<bool>,
    #[serde(default)]
    pub auto_share_models: Option<bool>,
    #[serde(default)]
    pub keep_awake: Option<bool>,
    #[serde(default)]
    pub workshop_auto_approve: Option<bool>,
    #[serde(default)]
    pub external_sessions: Option<bool>,
    #[serde(default)]
    pub share_external_with_controller: Option<bool>,
    #[serde(default)]
    pub share_external_with_circle: Option<bool>,
    pub phones_answer_external: Option<bool>,
    /// The relay: `default`, `n0`, `off` or the address of your own
    /// `iroh-relay` ([`crate::config::RelayChoice`]). Before a new address is
    /// used, this machine checks that it answers from here; Agonso then
    /// restarts by itself to switch, once no agent session runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub relay: Option<String>,
    /// Any other setting of `config.json` by its key (e.g. `ssh_port`,
    /// `agent_programs`); validated against the configuration's types. Some
    /// (ports, relay) take effect after a restart.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub other: Option<serde_json::Map<String, serde_json::Value>>,
    #[serde(default)]
    pub ssh_client_config: Option<bool>,
    #[serde(default)]
    pub auto_share_session_folders: Option<bool>,
    #[serde(default)]
    pub session_mcp: Option<bool>,
    #[serde(default)]
    pub integrate_agents: Option<bool>,
    #[serde(default)]
    pub integrations_disabled: Option<Vec<String>>,
    /// Install the VS Code extension automatically (`true`) or never
    /// (`false`). Back to "not decided" (`null`): `other:
    /// {"vscode_extension_auto": null}`.
    #[serde(default)]
    pub vscode_extension_auto: Option<bool>,
}

/// `POST /v1/vscode/open`: VS Code for a folder on a machine.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VsCodeOpenRequest {
    pub machine: String,
    pub path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VsCodeOpened {
    /// Open this (a browser URL for another machine, `vscode://` for this one).
    pub url: String,
    /// The local port the remote VS Code is forwarded to.
    #[serde(default)]
    pub local_port: Option<u16>,
    pub machine: MachineView,
    /// The folder, resolved on that machine.
    pub path: String,
}

/// `POST /v1/integrations`: connect or disconnect agents.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct IntegrationRequest {
    /// Integration id (`claude-code`, `codex`, ...); absent or `all` = every agent.
    #[serde(default)]
    pub id: Option<String>,
    pub connect: bool,
}

/// `POST /v1/update/restart`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RestartRequest {
    /// Restart even if agent sessions are running (they will be stopped).
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ErrorBody {
    pub error: String,
}

/// Models available through this machine's gateway.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ModelsView {
    /// `http://127.0.0.1:<port>/v1`, or `None` when the gateway is disabled.
    pub gateway_url: Option<String>,
    /// Model servers running on this machine.
    pub servers: Vec<crate::models::DetectedServer>,
    /// Every model reachable from here, local and shared by other machines.
    pub models: Vec<crate::models::gateway::ModelRoute>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShareModelRequest {
    /// Model server id (`lmstudio`, `ollama`, ...).
    pub server: String,
    /// Machines allowed to use it; empty = whole circle.
    #[serde(default)]
    pub allow: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DesktopShareView {
    /// Whether macOS Screen Sharing answers on this machine.
    pub screen_sharing_enabled: bool,
    pub shared: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DesktopOpenRequest {
    pub machine: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DesktopOpened {
    pub machine: MachineView,
    pub url: String,
    pub local_port: u16,
}

/// Result of `agonso doctor`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DoctorReport {
    pub checks: Vec<DoctorCheck>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DoctorCheck {
    pub name: String,
    /// `ok`, `warn` or `fail`.
    pub status: String,
    pub detail: String,
}

/// Recent output of a session, without attaching.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionPeek {
    /// What the terminal shows: lines that scrolled away, then the screen,
    /// as plain text (rendered by a terminal emulator, so redraws and
    /// spinners don't pile up).
    pub text: String,
    /// The session has ended.
    pub exited: bool,
    /// Its exit code, when it ended with one.
    pub exit_code: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkshopRestoreRequest {
    pub path: String,
    /// History entry id from `GET /v1/workshop/history`.
    pub id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkshopLinkRequest {
    /// Project directory to add CLAUDE.md / AGENTS.md instructions to.
    #[serde(default)]
    pub project_dir: Option<String>,
    /// Also update the agents' global instruction files.
    #[serde(default)]
    pub global: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WorkshopLinkResult {
    /// Files that were created or updated.
    pub files: Vec<String>,
    /// Command to also register the MCP server with Claude Code.
    pub mcp_hint: String,
}

/// A workshop file somewhere in the circle that waits for a human.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApprovalItem {
    /// The machine where the file waits (approval is per machine).
    pub machine: MachineView,
    pub path: String,
    pub author: MachineId,
    pub author_name: String,
    pub version: u64,
    pub size: u64,
    /// SHA-256 of the waiting content; send it back when approving.
    #[serde(default)]
    pub hash: String,
    /// Whether this machine may approve it (always for itself; for other
    /// machines when they accept approvals from us).
    pub can_approve: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApprovalsView {
    pub items: Vec<ApprovalItem>,
    /// Notes waiting for approval before a machine's agent starts on them.
    #[serde(default)]
    pub notes: Vec<NoteApprovalItem>,
    /// Requests of the circle's machines for secrets this phone may open.
    #[serde(default)]
    pub secrets: Vec<SecretApprovalItem>,
}

/// A machine asks for a secret from the vault (`ApprovalsView.secrets`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SecretApprovalItem {
    /// The machine whose agent asks.
    pub machine: MachineView,
    #[serde(flatten)]
    pub info: crate::net::VaultRequestInfo,
    /// This phone holds a key that opens it.
    pub can_approve: bool,
}

/// A note on a machine's board that waits for approval (`board_ask_first`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NoteApprovalItem {
    /// Whose board it is on (whose agent would do it).
    pub machine: MachineView,
    pub id: String,
    pub kind: crate::board::NoteKind,
    pub author: MachineId,
    pub author_name: String,
    /// The agent that wrote it, if one did.
    #[serde(default)]
    pub agent: Option<String>,
    /// What it asks for (empty if the machine couldn't be asked).
    pub text: String,
    pub created_at: u64,
    pub can_approve: bool,
}

/// Approve (or decline) a note for a machine's agent (`POST /v1/board/approve`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BoardApproveRequest {
    /// Whose board (default: this machine's).
    #[serde(default)]
    pub machine: Option<String>,
    pub id: String,
    #[serde(default = "yes")]
    pub approve: bool,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ApproveOnRequest {
    /// Machine name/id; default this machine.
    #[serde(default)]
    pub machine: Option<String>,
    pub path: String,
    /// The content being approved (`ApprovalItem::hash` or
    /// `FileContent::hash`); default: the content listed when the request
    /// arrives.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hash: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileContent {
    pub path: String,
    pub text: String,
    pub truncated: bool,
    /// SHA-256 of the whole file the text was read from.
    #[serde(default)]
    pub hash: String,
}

// ───────────────────────────── projects ─────────────────────────────

/// `GET /v1/projects`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectsView {
    /// Folders this machine shares (and records of moved work).
    pub local: Vec<ProjectInfo>,
    /// Projects other machines share with this one.
    pub remote: Vec<RemoteProjects>,
    /// Remote projects mounted here.
    pub mounts: Vec<MountView>,
    /// Whether this machine can mount projects (macOS).
    pub mounts_supported: bool,
    pub mounts_dir: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemoteProjects {
    pub machine: MachineView,
    pub projects: Vec<ProjectSummary>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MountView {
    pub machine: MachineView,
    pub project: String,
    /// Local folder.
    pub path: String,
    pub read_only: bool,
}

/// `POST /v1/projects/share`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ShareProjectRequest {
    pub path: String,
    /// Defaults to the folder name.
    #[serde(default)]
    pub name: Option<String>,
    /// Machines allowed to mount it; empty or `all` = the whole circle.
    #[serde(default)]
    pub allow: Vec<String>,
    #[serde(default)]
    pub read_only: bool,
    #[serde(default)]
    pub description: Option<String>,
}

/// `POST /v1/projects/unshare`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnshareProjectRequest {
    pub name: String,
}

/// `POST /v1/projects/mount` and `/unmount`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MountRequest {
    pub machine: String,
    pub project: String,
}

/// `POST /v1/projects/move`: continue a session's (or a folder's) work on
/// another machine.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MoveRequest {
    /// Machine the work is on now (default: this one).
    #[serde(default)]
    pub machine: Option<String>,
    /// Agent session to move (its folder moves with it).
    #[serde(default)]
    pub session: Option<String>,
    /// ... or a folder (path, or a shared project's name).
    #[serde(default)]
    pub path: Option<String>,
    /// Target machine.
    pub to: String,
    /// Agent to start on the target when moving a folder.
    #[serde(default)]
    pub adapter: Option<String>,
    /// Extra instruction for the agent.
    #[serde(default)]
    pub prompt: Option<String>,
    /// Mount the moved project here afterwards (default true).
    #[serde(default)]
    pub mount: Option<bool>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MoveView {
    pub from: MachineView,
    pub to: MachineView,
    pub result: HandoffResult,
    #[serde(default)]
    pub mount: Option<MountView>,
}

/// `GET /v1/ssh`: SSH sharing on this machine and the machines it can SSH to.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SshView {
    /// macOS Remote Login (the SSH server) is on.
    pub remote_login: bool,
    /// The `ssh` service is shared.
    pub shared: bool,
    /// Share SSH whenever Remote Login is on.
    pub auto_share: bool,
    /// `~/.ssh` gets `<machine>.agonso` entries.
    pub client_config: bool,
    /// The user others log in as.
    pub user: String,
    /// This machine's Agonso client key.
    pub key_path: Option<String>,
    /// Machines this one can SSH to.
    pub hosts: Vec<SshHostView>,
    /// Machines whose keys may log in here.
    pub authorized: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SshHostView {
    pub machine: MachineView,
    /// `ssh <alias>`
    pub alias: String,
    pub user: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SshShareRequest {
    pub on: bool,
}

/// One machine's answer to a settings change sent to the whole circle.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MachineConfigResult {
    pub machine: MachineView,
    /// The machine's settings after the change.
    #[serde(default)]
    pub config: Option<crate::config::Config>,
    #[serde(default)]
    pub error: Option<String>,
}

// ───────────────────── relay usage and plans ─────────────────────
// See `docs/USAGE_AND_LICENSES.md`. The circle status comes from the Worker
// (`POST /v1/usage/report`, `POST /v1/license/appstore`); unknown fields are
// kept (`extra`) so apps see whatever a newer Worker adds.

/// The circle's plan (`status.plan`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UsagePlan {
    /// `free`, `tier1`, `tier3`.
    pub id: String,
    pub name: String,
    pub limit_bytes: u64,
    /// Unix seconds; null for free plans and open-ended grants.
    pub expires_at: Option<u64>,
    /// `appstore`, `admin` or `none`.
    pub source: String,
    pub product_id: Option<String>,
    pub will_renew: Option<bool>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

/// One machine's relayed bytes this month (`status.machines[]`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MachineUsage {
    pub machine: String,
    pub name: String,
    pub platform: String,
    pub relay_tx: u64,
    pub last_seen: Option<u64>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

/// The circle status (the same object in every Worker answer).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CircleUsageStatus {
    pub circle: String,
    /// `"2026-12"` (UTC calendar month).
    pub month: String,
    pub plan: UsagePlan,
    /// Sum of `relay_tx` of all machines this month.
    pub used_bytes: u64,
    /// Effective limit (an admin override wins over the plan's).
    pub limit_bytes: u64,
    pub ratio: f64,
    /// `ok`, `warning` or `over`.
    pub state: String,
    /// `warn`, `throttle` or `block`.
    pub policy: String,
    /// Bytes/s; set only when `state == "over"` and `policy != "warn"`.
    pub throttle_bps: Option<u64>,
    pub warning_ratio: f64,
    /// Start of next month (unix seconds).
    pub reset_at: u64,
    pub machines: Vec<MachineUsage>,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

/// Bytes this machine counted this month (`this_machine`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MachineTraffic {
    pub relay_tx: u64,
    pub relay_rx: u64,
    pub direct_tx: u64,
    pub direct_rx: u64,
    pub month: String,
}

/// A usage threshold crossed this month that the apps should tell the user
/// about once (notification, banner). `key` changes with every new one.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageNotice {
    /// `"<month>:<threshold>"`, e.g. `"2026-12:warning"`.
    pub key: String,
    /// `warning` or `over`.
    pub threshold: String,
    pub month: String,
    pub used_bytes: u64,
    pub limit_bytes: u64,
    pub ratio: f64,
    /// When the daemon first saw it (unix seconds).
    pub at: u64,
}

/// `GET /v1/usage`, `POST /v1/usage/refresh`, `POST /v1/license/appstore`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UsageView {
    /// The circle id (32 hex chars; the App Store `appAccountToken` as a
    /// UUID), null when not in a circle. Known before any report succeeded.
    pub circle: Option<String>,
    /// The last circle status from the Worker (null before the first
    /// successful report, and after the month changed until the next one).
    pub status: Option<CircleUsageStatus>,
    pub this_machine: MachineTraffic,
    /// This daemon is currently limiting what it sends over relayed connections.
    pub throttled: bool,
    /// Last successful report (unix seconds), null if never.
    pub updated_at: Option<u64>,
    /// Last report error, null after a success.
    pub error: Option<String>,
    /// The latest threshold announced this month, null if none.
    #[serde(default)]
    pub notice: Option<UsageNotice>,
}

/// `POST /v1/license/appstore`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppStoreLicenseRequest {
    /// StoreKit 2 `Transaction.jwsRepresentation`.
    pub signed_transaction: String,
}

/// Push notifications (`GET /v1/push`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PushView {
    /// This machine pushes what waits here to the circle's phones.
    pub sends: bool,
    /// The push service.
    pub url: Option<String>,
    /// Where this machine (a phone) receives pushes, if it said.
    pub device: Option<crate::push::PushTarget>,
    /// Phones this machine pushes to.
    pub phones: Vec<PushPhoneView>,
    pub last_error: Option<String>,
    pub last_error_at: Option<u64>,
    pub last_sent_at: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PushPhoneView {
    pub machine: String,
    pub name: String,
    /// Push app: `agonso` (App Store, TestFlight) or `agonso-dev` (debug builds).
    pub app: String,
    /// `subscribed`, `pending` (not added to the push service yet) or
    /// `invalid` (the service dropped its address; it needs a new one).
    pub state: String,
    /// It hears about approvals here too.
    pub approvals: bool,
}

/// `POST /v1/push/device`: where this device receives pushes; no `token` clears it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PushDeviceRequest {
    #[serde(default)]
    pub app: Option<String>,
    #[serde(default)]
    pub token: Option<String>,
}

/// `POST /v1/push/test`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PushTestResult {
    pub sent: usize,
}

/// The vault (`GET /v1/vault`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultView {
    /// Why the vault cannot be used on this machine (no paid plan), if so.
    #[serde(default)]
    pub unavailable: Option<String>,
    /// This machine's (a phone's) key id, if it has one.
    pub own_key_id: Option<String>,
    /// Phones whose keys new secrets are sealed to.
    pub phones: Vec<VaultPhoneView>,
    pub secrets: Vec<VaultSecretView>,
    /// This machine's requests.
    pub requests: Vec<VaultRequestView>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultPhoneView {
    pub machine: String,
    pub name: String,
    pub key_id: String,
    /// It answers export requests (Agonso 0.6.23 or later on the phone).
    #[serde(default)]
    pub exports: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultSecretView {
    pub name: String,
    pub note: Option<String>,
    pub created_at: u64,
    pub created_by: Option<String>,
    /// Phones that can open it.
    pub readable_by: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultRequestView {
    pub id: String,
    /// An export of every secret (`name` is `*`).
    #[serde(default)]
    pub export: bool,
    pub name: String,
    pub reason: String,
    pub agent: Option<String>,
    pub created_at: u64,
    pub expires_at: u64,
    pub state: String,
}

/// `POST /v1/vault/put`: `value` (text) or `value_b64` (bytes).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultPutRequest {
    pub name: String,
    #[serde(default)]
    pub value: Option<String>,
    #[serde(default)]
    pub value_b64: Option<String>,
    #[serde(default)]
    pub note: Option<String>,
}

/// `POST /v1/vault/request`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultAskRequest {
    pub name: String,
    pub reason: String,
    #[serde(default)]
    pub agent: Option<String>,
}

/// A request for a secret, as its caller sees it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultRequestState {
    pub id: String,
    pub name: String,
    /// `waiting`, `answered` or `declined`.
    pub state: String,
    pub expires_at: u64,
    /// The secret as text, when answered and it is UTF-8.
    #[serde(default)]
    pub value: Option<String>,
    /// The secret as base64, when answered and it is not UTF-8.
    #[serde(default)]
    pub value_b64: Option<String>,
    /// The phone that answered.
    #[serde(default)]
    pub by: Option<String>,
}

impl VaultRequestState {
    pub fn waiting(info: &crate::net::VaultRequestInfo) -> Self {
        Self {
            id: info.id.clone(),
            name: info.name.clone(),
            state: "waiting".into(),
            expires_at: info.expires_at,
            value: None,
            value_b64: None,
            by: None,
        }
    }

    pub fn declined(info: &crate::net::VaultRequestInfo, by: String) -> Self {
        Self {
            state: "declined".into(),
            by: Some(by),
            ..Self::waiting(info)
        }
    }

    pub fn answered(info: &crate::net::VaultRequestInfo, value: Vec<u8>, by: String) -> Self {
        use base64::Engine;
        let (text, b64) = match String::from_utf8(value) {
            Ok(text) => (Some(text), None),
            Err(err) => (
                None,
                Some(base64::engine::general_purpose::STANDARD.encode(err.into_bytes())),
            ),
        };
        Self {
            state: "answered".into(),
            by: Some(by),
            value: text,
            value_b64: b64,
            ..Self::waiting(info)
        }
    }
}

/// `POST /v1/vault/answer` (phone app).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultAnswerRequest {
    pub machine: String,
    pub id: String,
    pub approve: bool,
    #[serde(default)]
    pub sealed: Option<crate::vault::Sealed>,
}

/// `POST /v1/vault/key` (phone app): its public key; none clears it.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VaultKeyRequest {
    #[serde(default)]
    pub public_key: Option<String>,
}
