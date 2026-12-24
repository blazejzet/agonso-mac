//! The daemon: one long-running process per machine that owns the iroh
//! endpoint and every subsystem, and exposes them over the control API.
//!
//! Background tasks:
//! * **peer server** — accepts connections from circle members only and
//!   dispatches each stream by its [`Request`];
//! * **gossip** — polls every member for [`PeerStatus`], adopts longer circle
//!   logs, and triggers workshop syncs when manifests differ;
//! * **workshop scanner** — indexes local workshop changes;
//! * **service proxy** — the by-name HTTP proxy;
//! * **model gateway** — the OpenAI-compatible endpoint ([`crate::models`]);
//! * **updates** — checks the signed feed, installs new versions and
//!   restarts into them when no session is running ([`crate::updates`]);
//! * **usage** — meters relayed traffic, reports it to the Worker and
//!   throttles relayed sends over the plan's limit ([`crate::usage`]);
//! * **push** — tells the circle's phones when something here waits for
//!   the user ([`crate::push`], `push_ext`);
//! * **control API** — see [`crate::control`].

mod activity_ext;
mod agents_ext;
mod approvals;
mod automation;
mod board_agent;
mod board_ext;
mod confirm;
pub use confirm::loosened;
pub use settings_ext::THIS_MAC;
mod console_ext;
mod context_ext;
mod credentials_ext;
mod desktop;
mod diagnostics;
mod external_ext;
mod handoff_ext;
mod integrations_ext;
mod membership;
mod models;
mod projects_ext;
mod push_ext;
mod questions_ext;
mod relay_ext;
mod settings_ext;
mod ssh_ext;
pub(crate) mod steer_ext;
mod updates_ext;
mod usage_ext;
mod vault_ext;
mod vscode;
mod workshop_ext;

use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use iroh::{
    SecretKey,
    endpoint::{Connection, RecvStream, SendStream, TransportAddrUsage},
};
use tokio::{io::AsyncReadExt, task::JoinSet};
use tracing::{debug, info, warn};

use crate::{
    MachineId, VERSION,
    agents::{
        AdapterRegistry, ContainerRuntime, NativeRuntime, RuntimeRegistry, SessionManager,
        StartAgent,
        attach::{self, AttachHandle},
        builtin_adapters,
    },
    circle::{CircleLog, CircleState, Op},
    config::{Config, ControlInfo, Paths, Relays},
    control::types::*,
    identity,
    net::{Node, PeerStatus, Request, Response, read_frame, write_frame},
    pairing::{GuestPairing, HostPairing, Joined, LocalIdentity},
    projects::ProjectRegistry,
    services::{
        ServiceInfo, ServiceRegistry, Visibility,
        forward::{ForwardManager, ForwardSpec},
        proxy,
        tunnel::{Tunnels, pipe},
    },
    util::{now_secs, read_json, slugify, write_json},
    workshop::{DefaultScanner, MAX_FILE_BYTES, SyncAction, Workshop},
};

/// Runtime knowledge about another member.
#[derive(Debug, Clone, Default)]
struct PeerView {
    status: Option<PeerStatus>,
    online: bool,
    last_seen: Option<u64>,
    last_error: Option<String>,
    /// Round trip of the last status request, in milliseconds.
    rtt_ms: Option<u64>,
    /// Status polls that failed in a row.
    failures: u32,
}

/// A member may rename itself this often.
const RENAME_EVERY: Duration = Duration::from_secs(60);

/// A peer counts as offline only after this many failed polls in a row
/// (a single slow reply over a busy relay is not "offline").
const OFFLINE_AFTER_FAILURES: u32 = 3;
/// ... and only if it hasn't contacted us itself within this many seconds.
const RECENTLY_SEEN_SECS: u64 = 30;

#[allow(clippy::large_enum_variant)] // one per pairing job; boxing adds nothing
enum PairingSlot {
    /// Joining; on the iPhone, where its app asks, the answer is sent here.
    Host(Option<tokio::sync::oneshot::Sender<bool>>),
    Guest(Option<GuestPairing>),
}

struct PairingJob {
    role: &'static str,
    state: PairingState,
    slot: PairingSlot,
    task: Option<tokio::task::JoinHandle<()>>,
}

pub struct Daemon {
    paths: Paths,
    config: RwLock<Config>,
    key: SecretKey,
    node: Node,
    circle: RwLock<Option<CircleLog>>,
    peers: RwLock<HashMap<MachineId, PeerView>>,
    services: ServiceRegistry,
    projects: ProjectRegistry,
    #[cfg(target_os = "macos")]
    mounts: crate::projects::mount::MountManager,
    tunnels: Tunnels,
    /// Credentials added to requests for local services (model server keys).
    upstream_keys: crate::services::keyed::UpstreamKeys,
    /// Agonso's registrations with local model servers.
    model_access: Arc<crate::models::access::ModelAccess>,
    forwards: ForwardManager,
    workshop: Workshop,
    sessions: Arc<SessionManager>,
    pairings: Mutex<HashMap<String, PairingJob>>,
    /// Machines this one asked to send work here (`move_work`), and until
    /// when: only those may deliver without "accept agent sessions".
    /// Work this machine asked another one to send here: until when, and
    /// whether an agent was asked to come with it.
    handoff_expected: Mutex<HashMap<MachineId, (std::time::Instant, bool)>>,
    /// Questions asked on this Mac's screen (`confirm.rs`).
    confirm_gate: confirm::ConfirmGate,
    /// Connections other machines opened to this one (`membership.rs`).
    inbound: Mutex<Vec<(MachineId, Connection)>>,
    /// When each member last renamed itself (every rename is a log entry).
    renamed_at: Mutex<HashMap<MachineId, std::time::Instant>>,
    /// Sessions this machine started on other machines (see `automation`).
    started_remote: automation::StartedRemote,
    /// How many removed machines are told so at once (see `serve_farewell`).
    farewell_slots: tokio::sync::Semaphore,
    workshop_sync: tokio::sync::Mutex<()>,
    /// One git round at a time; the last round's result.
    workshop_git_lock: tokio::sync::Mutex<()>,
    workshop_git: Mutex<Option<crate::workshop::git::GitState>>,
    token: String,
    shutdown: tokio::sync::Notify,
    gateway: std::sync::OnceLock<Arc<crate::models::gateway::Gateway>>,
    /// Wakes the gossip loop early (network change, app foregrounded).
    gossip_wake: tokio::sync::Notify,
    updater: crate::updates::Updater,
    /// Set when the daemon stops in order to restart into a new version.
    restart_requested: AtomicBool,
    /// The relays the endpoint was bound with (`Relays` as text): a setting
    /// that differs from it takes a restart (see `updates_ext`).
    relays_bound: String,
    /// Wakes the update loop when the relay setting changed.
    relay_changed: tokio::sync::Notify,
    /// Held for the daemon's lifetime (see [`lock_instance`]).
    _instance_lock: std::fs::File,
    /// VS Code's web server, when another machine asked for it.
    code_server: tokio::sync::Mutex<Option<vscode::CodeServer>>,
    /// SSH details told to peers (client key created on first use).
    ssh_info: Mutex<Option<crate::ssh::SshPeerInfo>>,
    /// Held while Agonso keeps the Mac awake (`keep_awake`).
    sleep_blocker: Mutex<Option<crate::power::SleepBlocker>>,
    /// Finds agent sessions started outside Agonso.
    external: Arc<crate::agents::external::ExternalScanner>,
    /// This machine's last activity summary (see `activity_ext`).
    activity: activity_ext::ActivityCache,
    /// Relay usage, the circle's plan and the over-limit throttle.
    usage: usage_ext::UsageRuntime,
    /// Notes other machines leave here (see `board_ext`).
    board: crate::board::Board,
    /// Wakes readers waiting for a new note.
    board_changed: tokio::sync::Notify,
    board_runs: board_agent::BoardAgentRuns,
    /// The controller's newest list of isolated machines.
    isolation: RwLock<Option<crate::isolation::SignedIsolation>>,
    /// Push notifications to the circle's phones (see `push_ext`).
    push: push_ext::PushRuntime,
    /// Sealed secrets and requests for them (see `vault_ext`).
    vault: vault_ext::VaultRuntime,
    /// Open questions of sessions outside Agonso (see `questions_ext`).
    questions: questions_ext::QuestionsRuntime,
    /// Messages for working sessions outside Agonso (see `steer_ext`).
    steer: steer_ext::SteerRuntime,
}

/// What leaving the circle did (see [`Daemon::leave_circle`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LeaveOutcome {
    /// The controller removed this machine (or this machine was it).
    pub controller_told: bool,
    /// The machine key was thrown away; the daemon restarts with a new one.
    pub new_identity: bool,
}

/// Why [`Daemon::run`] returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunOutcome {
    /// Shut down on request or signal.
    Stopped,
    /// Stopped to restart into an updated version; the caller should
    /// relaunch (see [`crate::updates::restart::relaunch`]).
    Restart,
}

impl Daemon {
    /// Load state from `paths` and bind the network endpoint.
    pub async fn start(paths: Paths) -> Result<Arc<Self>> {
        crate::util::install_crypto_provider();
        paths.ensure()?;
        // One daemon per home: two would share the machine key and fight
        // over connections. A second one waits until the first stops.
        let instance_lock = lock_instance(&paths).await?;
        // Daemons older than the lock don't take it: ask one that is still
        // running for this home to stop, so only one identity is online.
        stop_unlocked_daemon(&paths).await;
        let config = Config::load_or_init(&paths)?;
        let key = identity::load_or_create(&paths.secret_key())?;
        if let Some(problem) = config.relay_problem() {
            warn!("relay: {problem}; direct connections only");
        }
        let node = match config.relays() {
            Relays::Off => Node::bind(key.clone(), true, None).await?,
            Relays::PublicN0 => Node::bind(key.clone(), false, None).await?,
            Relays::Custom(url) => Node::bind(key.clone(), false, Some(url)).await?,
        };
        let relays_bound = format!("{:?}", config.relays());
        info!("machine {} ({})", config.machine_name, node.id());

        let circle = read_json::<CircleLog>(&paths.circle())?;
        if let Some(log) = &circle {
            log.verify().context("stored circle log is invalid")?;
        }
        let known: HashMap<MachineId, iroh::EndpointAddr> =
            read_json(&paths.peers())?.unwrap_or_default();
        for addr in known.into_values() {
            node.remember_addr(addr).await;
        }

        let services = ServiceRegistry::load(paths.services())?;
        let projects = ProjectRegistry::load(paths.projects())?;
        #[cfg(target_os = "macos")]
        let mounts =
            crate::projects::mount::MountManager::new(config.mounts_dir.clone(), paths.mounts());
        let upstream_keys = crate::services::keyed::UpstreamKeys::default();
        let model_access =
            crate::models::access::ModelAccess::load(paths.model_access(), upstream_keys.clone())?;
        let tunnels = Tunnels::new(node.clone(), services.clone(), upstream_keys.clone());
        let forwards = ForwardManager::new(tunnels.clone(), paths.forwards());
        let workshop = Workshop::open(
            config.workshop_dir.clone(),
            paths.workshop_state(),
            paths.workshop_approvals(),
            paths.workshop_history(),
            key.clone(),
            Box::new(DefaultScanner::default()),
        )?;
        let sessions = Arc::new(SessionManager::new(
            AdapterRegistry::new(builtin_adapters(), config.agent_programs.clone()),
            RuntimeRegistry::new(vec![
                Arc::new(NativeRuntime),
                Arc::new(ContainerRuntime::new(
                    "docker",
                    config.container_image.clone(),
                    config.container_env.clone(),
                )),
            ]),
        ));
        let exe = std::env::current_exe().unwrap_or_default();
        sessions.set_mcp(mcp_server_for(&config, &exe));
        sessions.set_credentials(config.container_credentials.clone());
        let updater = crate::updates::Updater::new(&paths.home, exe, config.updates_enabled);
        let usage = usage_ext::UsageRuntime::load(&paths.home, &config);
        let external = Arc::new(
            crate::agents::external::ExternalScanner::new(
                std::env::var_os("HOME").map(Into::into).unwrap_or_default(),
                paths.external_own(),
            )
            .with_marks(paths.activity_marks()),
        );
        let board = crate::board::Board::load(paths.board())?;
        let isolation = read_json::<crate::isolation::SignedIsolation>(&paths.isolation())?;
        let push = push_ext::PushRuntime::load(&paths.home);
        let vault = vault_ext::VaultRuntime::load(&paths.home);

        Ok(Arc::new(Self {
            started_remote: automation::StartedRemote::load(&paths.home),
            paths,
            config: RwLock::new(config),
            key,
            node,
            circle: RwLock::new(circle),
            peers: RwLock::new(HashMap::new()),
            services,
            projects,
            #[cfg(target_os = "macos")]
            mounts,
            tunnels,
            upstream_keys,
            model_access,
            forwards,
            workshop,
            sessions,
            pairings: Mutex::new(HashMap::new()),
            handoff_expected: Mutex::new(HashMap::new()),
            confirm_gate: Default::default(),
            inbound: Mutex::new(Vec::new()),
            renamed_at: Mutex::new(HashMap::new()),
            farewell_slots: tokio::sync::Semaphore::new(8),
            workshop_sync: tokio::sync::Mutex::new(()),
            workshop_git_lock: tokio::sync::Mutex::new(()),
            workshop_git: Mutex::new(None),
            token: hex::encode(rand::random::<[u8; 24]>()),
            shutdown: tokio::sync::Notify::new(),
            gateway: std::sync::OnceLock::new(),
            gossip_wake: tokio::sync::Notify::new(),
            updater,
            restart_requested: AtomicBool::new(false),
            relays_bound,
            relay_changed: tokio::sync::Notify::new(),
            _instance_lock: instance_lock,
            code_server: tokio::sync::Mutex::new(None),
            ssh_info: Mutex::new(None),
            sleep_blocker: Mutex::new(None),
            external,
            activity: Default::default(),
            usage,
            board,
            board_changed: tokio::sync::Notify::new(),
            board_runs: Default::default(),
            isolation: RwLock::new(isolation),
            push,
            vault,
            questions: Default::default(),
            steer: Default::default(),
        }))
    }

    /// Run all background tasks and the control API until shutdown.
    pub async fn run(self: Arc<Self>) -> Result<RunOutcome> {
        let mut tasks = JoinSet::new();
        tasks.spawn(self.clone().serve_peers());
        tasks.spawn(self.clone().update_loop());
        tasks.spawn(self.clone().relay_restart_loop());
        tasks.spawn(crate::updates::app_watchdog::run(self.paths.daemon_log()));
        // Left behind by an earlier run: messages are kept in memory.
        self.steer_mark();
        tasks.spawn(self.clone().gossip_loop());
        tasks.spawn(self.clone().workshop_loop());
        tasks.spawn(self.clone().workshop_git_loop());
        tasks.spawn(self.clone().automation_loop());
        tasks.spawn(self.clone().integrations_loop());
        tasks.spawn(self.clone().board_agent_loop());
        tasks.spawn(self.clone().push_loop());
        if crate::edition::RELAY_PLANS {
            tasks.spawn(self.clone().usage_loop());
        }
        // A VS Code server from a previous run: stop it if it is still there.
        self.stop_stale_code_server();
        tasks.spawn(self.clone().restore_mounts());
        let proxy_port = self.config().proxy_port;
        if proxy_port != 0 {
            let me = self.clone();
            let resolver: proxy::MachineResolver =
                Arc::new(move |label| me.resolve_machine(label).ok());
            let me = self.clone();
            let protocol: proxy::ProtocolResolver =
                Arc::new(move |machine, service| me.service_protocol(machine, service));
            let tunnels = self.tunnels.clone();
            tasks.spawn(async move {
                if let Err(err) = proxy::serve(proxy_port, tunnels, resolver, protocol).await {
                    warn!("service proxy stopped: {err:#}");
                }
            });
        }
        let models_port = self.config().models_port;
        if models_port != 0 {
            let gateway =
                crate::models::gateway::Gateway::new(Arc::new(models::Directory(self.clone())));
            let _ = self.gateway.set(gateway.clone());
            tasks.spawn(async move {
                if let Err(err) = crate::models::gateway::serve(models_port, gateway).await {
                    warn!("model gateway stopped: {err:#}");
                }
            });
        }
        self.forwards.restore().await;

        let listener = crate::control::server::bind(self.config().control_port).await?;
        let port = listener.local_addr()?.port();
        // The port actually bound counts (it may be a free one, not the configured).
        {
            let config = self.config();
            self.services.reserve(&[
                port,
                config.control_port,
                config.proxy_port,
                config.models_port,
            ]);
        }
        let control = ControlInfo {
            port,
            token: self.token.clone(),
            pid: std::process::id(),
            version: VERSION.into(),
        };
        crate::util::write_private_atomic(
            &self.paths.control(),
            &serde_json::to_vec_pretty(&control)?,
        )?;
        // A restart into a new version is complete once we are reachable.
        crate::updates::restart::clear_marker(&self.paths);
        info!("control API on http://127.0.0.1:{port}");

        let server = crate::control::server::serve(listener, self.clone());
        tokio::select! {
            result = server => result?,
            _ = self.shutdown.notified() => info!("shutdown requested"),
            _ = tokio::signal::ctrl_c() => info!("interrupted"),
            _ = terminated() => info!("terminated"),
        }
        tasks.abort_all();
        self.usage_at_shutdown().await;
        self.shutdown_mounts().await;
        self.stop_code_server().await;
        // Only remove control.json if it is still ours (a new instance may
        // already have replaced it, e.g. a quick restart on iOS).
        if ControlInfo::read(&self.paths)
            .ok()
            .flatten()
            .is_some_and(|c| c.token == self.token)
        {
            let _ = std::fs::remove_file(self.paths.control());
        }
        // Graceful QUIC close can take seconds; don't make the user wait for it.
        let _ = tokio::time::timeout(Duration::from_secs(1), self.node.shutdown()).await;
        Ok(if self.restart_requested.load(Ordering::SeqCst) {
            RunOutcome::Restart
        } else {
            RunOutcome::Stopped
        })
    }

    pub fn request_shutdown(&self) {
        self.shutdown.notify_waiters();
    }

    /// Stop so the caller can start the updated version (see [`RunOutcome::Restart`]).
    pub fn request_restart(&self) {
        self.restart_requested.store(true, Ordering::SeqCst);
        self.shutdown.notify_waiters();
    }

    pub fn token(&self) -> &str {
        &self.token
    }

    pub fn id(&self) -> MachineId {
        self.node.id()
    }

    pub fn config(&self) -> Config {
        self.config.read().unwrap().clone()
    }

    // ───────────────────────────── circle ─────────────────────────────

    fn circle_state(&self) -> Option<CircleState> {
        self.circle
            .read()
            .unwrap()
            .as_ref()
            .and_then(|log| log.verify().ok())
    }

    fn is_member(&self, id: &MachineId) -> bool {
        self.circle_state().is_some_and(|s| s.is_member(id))
    }

    fn save_circle(&self) -> Result<()> {
        match &*self.circle.read().unwrap() {
            Some(log) => write_json(&self.paths.circle(), log),
            None => {
                let _ = std::fs::remove_file(self.paths.circle());
                Ok(())
            }
        }
    }

    async fn save_peers(&self) {
        let addrs = self.node.known_addrs().await;
        if let Err(err) = write_json(&self.paths.peers(), &addrs) {
            warn!("saving peer addresses: {err:#}");
        }
    }

    fn member_ids(&self) -> Vec<MachineId> {
        self.circle_state()
            .map(|s| s.members.keys().copied().collect())
            .unwrap_or_default()
    }

    fn machine_name(&self, id: &MachineId) -> String {
        if *id == self.id() {
            return self.config().machine_name;
        }
        self.circle_state()
            .and_then(|s| s.members.get(id).map(|m| m.name.clone()))
            .unwrap_or_else(|| id.fmt_short().to_string())
    }

    async fn machine_view(&self, id: &MachineId) -> MachineView {
        let name = self.machine_name(id);
        let state = self.circle_state();
        let is_self = *id == self.id();
        let peer = self
            .peers
            .read()
            .unwrap()
            .get(id)
            .cloned()
            .unwrap_or_default();
        let connection = if is_self || !peer.online {
            None
        } else {
            self.connection_kind(*id).await
        };
        MachineView {
            id: *id,
            slug: slugify(&name),
            name,
            is_self,
            is_controller: state.as_ref().is_some_and(|s| s.controller == *id),
            online: is_self || peer.online,
            last_seen: if is_self {
                Some(now_secs())
            } else {
                peer.last_seen
            },
            platform: if is_self {
                Some(std::env::consts::OS.into())
            } else {
                peer.status.as_ref().map(|s| s.platform.clone())
            },
            version: if is_self {
                Some(VERSION.into())
            } else {
                peer.status.as_ref().map(|s| s.version.clone())
            },
            connection,
            latency_ms: if is_self { None } else { peer.rtt_ms },
            last_error: peer.last_error,
            isolated: self.is_isolated(id),
            board_only: if is_self {
                self.config().agent_work_via_board
            } else {
                peer.status.as_ref().is_some_and(|s| s.board_only)
            },
        }
    }

    async fn connection_kind(&self, id: MachineId) -> Option<String> {
        let info = self.node.endpoint().remote_info(id).await?;
        let (mut direct, mut relay) = (false, false);
        for addr in info.addrs() {
            if matches!(addr.usage(), TransportAddrUsage::Active) {
                if addr.addr().is_ip() {
                    direct = true;
                } else if addr.addr().is_relay() {
                    relay = true;
                }
            }
        }
        match (direct, relay) {
            (true, true) => Some("mixed".into()),
            (true, false) => Some("direct".into()),
            (false, true) => Some("relay".into()),
            _ => None,
        }
    }

    /// Resolve user input ("studio", "Mac Studio", an id or id prefix, "self").
    /// The protocol `service` on `machine` announces (this machine's own, or a peer's status).
    pub fn service_protocol(&self, machine: MachineId, service: &str) -> Option<String> {
        if machine == self.id() {
            return self.services.get(service).map(|s| s.protocol);
        }
        self.peers
            .read()
            .unwrap()
            .get(&machine)?
            .status
            .as_ref()?
            .services
            .iter()
            .find(|s| s.name == service)
            .map(|s| s.protocol.clone())
    }

    pub fn resolve_machine(&self, input: &str) -> Result<MachineId> {
        let input = input.trim();
        if input.is_empty() || matches!(input, "self" | "local" | "me" | "this") {
            return Ok(self.id());
        }
        let mut candidates: Vec<(MachineId, String)> =
            vec![(self.id(), self.config().machine_name)];
        if let Some(state) = self.circle_state() {
            candidates.extend(
                state
                    .members
                    .values()
                    .filter(|m| m.id != self.id())
                    .map(|m| (m.id, m.name.clone())),
            );
        }
        let keyed: Vec<(String, String)> = candidates
            .iter()
            .map(|(id, name)| (id.to_string(), name.clone()))
            .collect();
        match crate::util::match_machine(input, &keyed) {
            crate::util::MachineMatch::Exact(i) | crate::util::MachineMatch::Partial(i) => {
                Ok(candidates[i].0)
            }
            crate::util::MachineMatch::None => bail!("no machine '{input}' in the circle"),
            crate::util::MachineMatch::Ambiguous => {
                bail!("'{input}' matches several machines; be more specific or use its slug")
            }
        }
    }

    fn local_identity(&self) -> LocalIdentity {
        LocalIdentity {
            key: self.key.clone(),
            name: self.config().machine_name,
            addr: self.node.addr(),
        }
    }

    /// The circle, created on first use with this machine as controller.
    fn ensure_circle(&self) -> Result<()> {
        let mut circle = self.circle.write().unwrap();
        if circle.is_none() {
            let name = self.config().machine_name;
            *circle = Some(CircleLog::genesis(
                &self.key,
                &format!("{name}'s circle"),
                &name,
            )?);
            drop(circle);
            self.save_circle()?;
            info!("created a new circle with this machine as controller");
        }
        Ok(())
    }

    pub async fn status(&self) -> StatusView {
        let me = self.machine_view(&self.id()).await;
        let circle = match self.circle_state() {
            Some(state) => {
                let mut members = Vec::new();
                for id in state.members.keys() {
                    members.push(self.machine_view(id).await);
                }
                Some(CircleView {
                    id: state.circle_id.clone(),
                    name: state.name.clone(),
                    controller: state.controller,
                    is_controller: state.controller == self.id(),
                    members,
                })
            }
            None => None,
        };
        let config = self.config();
        StatusView {
            version: VERSION.into(),
            me,
            addr: self.node.addr(),
            circle,
            edition: crate::edition::NAME.into(),
            rendezvous_url: config.rendezvous_url,
            workshop_dir: config.workshop_dir.display().to_string(),
            proxy_port: config.proxy_port,
            allow_remote_agents: config.allow_remote_agents,
            relay_url: self.node.addr().relay_urls().next().map(|u| {
                // iroh relay URLs are fully qualified ("…iroh.link./"); show them plainly.
                u.to_string()
                    .trim_end_matches('/')
                    .trim_end_matches('.')
                    .to_string()
            }),
            relay_restart_pending: self.relay_restart_pending(),
            models_port: config.models_port,
            update: Some(self.update_view()),
            auto_forward_session_ports: config.auto_forward_session_ports,
            auto_expose_docker: config.auto_expose_docker,
            auto_mount_projects: config.auto_mount_projects,
            auto_share_screen: config.auto_share_screen,
            auto_share_ssh: config.auto_share_ssh,
            ssh_client_config: config.ssh_client_config,
            auto_share_models: config.auto_share_models,
            keep_awake: config.keep_awake,
            workshop_auto_approve: config.workshop_auto_approve,
            external_sessions: config.external_sessions,
            share_external_with_controller: config.share_external_with_controller,
            share_external_with_circle: config.share_external_with_circle,
            phones_answer_external: config.phones_answer_external,
            kept_awake: self.sleep_blocker.lock().unwrap().is_some(),
            auto_share_session_folders: config.auto_share_session_folders,
            session_mcp: config.session_mcp,
            integrate_agents: config.integrate_agents,
            vscode_extension_auto: config.vscode_extension_auto,
        }
    }

    pub async fn remove_member(&self, machine: &str) -> Result<()> {
        let id = self.resolve_machine(machine)?;
        ensure!(id != self.id(), "use `leave` to leave the circle");
        {
            let mut circle = self.circle.write().unwrap();
            let log = circle.as_mut().ok_or_else(|| anyhow!("no circle"))?;
            log.append(&self.key, Op::RemoveMember { id })?;
        }
        self.save_circle()?;
        self.drop_non_members().await;
        info!("removed {} from the circle", id.fmt_short());
        Ok(())
    }

    /// Forget the circle on this machine (a non-controller leaving).
    ///
    /// The others would otherwise keep this machine's key as a member's: the
    /// controller is asked to remove it, and the key itself is thrown away
    /// (a new one is made when the daemon starts again, at once where it can
    /// restart itself), so whoever has this Mac next can't use it to reach
    /// the circle, nor bring it into another one.
    pub async fn leave_circle(self: &Arc<Self>) -> Result<LeaveOutcome> {
        let state = self
            .circle_state()
            .ok_or_else(|| anyhow!("not in a circle"))?;
        ensure!(
            state.controller != self.id() || state.members.len() == 1,
            "the controller cannot leave while other machines are members; remove them first"
        );
        let controller_told = if state.controller == self.id() {
            true
        } else {
            let asked = tokio::time::timeout(
                Duration::from_secs(10),
                self.node.request(state.controller, &Request::LeaveCircle),
            )
            .await;
            match asked {
                Ok(Ok(Response::Ok)) => true,
                Ok(Ok(other)) => {
                    warn!("leaving: the controller did not remove this machine: {other:?}");
                    false
                }
                Ok(Err(err)) => {
                    warn!("leaving: could not reach the controller: {err:#}");
                    false
                }
                Err(_) => {
                    warn!("leaving: the controller did not answer");
                    false
                }
            }
        };
        *self.circle.write().unwrap() = None;
        self.save_circle()?;
        self.drop_non_members().await;
        // Phones' and development daemons can't restart themselves: they keep
        // their key until the next start would make one, which a removed file
        // would do at a moment nobody expects.
        let new_identity = self.updater.enabled();
        if new_identity {
            std::fs::remove_file(self.paths.secret_key()).context("removing this machine's key")?;
            info!("left the circle; restarting with a new machine key");
            self.restart_after_reply();
        } else {
            info!("left the circle");
        }
        Ok(LeaveOutcome {
            controller_told,
            new_identity,
        })
    }

    // ───────────────────────────── pairing ─────────────────────────────

    /// This machine joins a circle: allocate and display a code.
    pub async fn pair_host(self: &Arc<Self>) -> Result<PairingView> {
        ensure!(
            self.paths.secret_key().exists(),
            "this machine left its circle and is starting again with a new key; try in a moment"
        );
        if let Some(state) = self.circle_state() {
            ensure!(
                state.members.len() <= 1,
                "this machine is already in a circle with other machines; leave it first"
            );
        }
        let pairing = HostPairing::open(&self.config().rendezvous_url)
            .await
            .inspect_err(|err| {
                warn!("pairing: could not open a code at the rendezvous: {err:#}")
            })?;
        let id = new_job_id();
        info!("pairing: showing a code to join a circle (job {id})");
        let code = pairing.code.clone();
        let state = PairingState::ShowingCode {
            code,
            expires_at: now_secs() + crate::pairing::CODE_LIFETIME.as_secs(),
        };
        let me = self.clone();
        let job_id = id.clone();
        let task = tokio::spawn(async move {
            let identity = me.local_identity();
            let result = pairing
                .complete(&identity, async |joined| {
                    me.confirm_joining(&job_id, joined).await?;
                    me.adopt_joined_circle(joined)
                })
                .await;
            let state = match result {
                Ok(joined) => {
                    me.after_join(&joined).await;
                    PairingState::Done {
                        circle_name: joined.circle_name,
                        machine_name: joined.controller_name,
                    }
                }
                Err(err) => {
                    warn!("pairing: joining a circle failed (job {job_id}): {err:#}");
                    PairingState::Failed {
                        error: format!("{err:#}"),
                    }
                }
            };
            me.set_pairing_state(&job_id, state);
        });
        self.pairings.lock().unwrap().insert(
            id.clone(),
            PairingJob {
                role: "host",
                state: state.clone(),
                slot: PairingSlot::Host(None),
                task: Some(task),
            },
        );
        Ok(PairingView {
            id,
            role: "host".into(),
            state,
        })
    }

    /// Whoever types a code first becomes the controller, so the person here
    /// confirms which circle this is before it is stored: by name, and by the
    /// check words their own controller showed when it added this machine.
    async fn confirm_joining(&self, job_id: &str, joined: &Joined) -> Result<()> {
        if cfg!(target_os = "ios") {
            return self.app_confirms_joining(job_id, joined).await;
        }
        self.confirm_on_screen(
            &format!(
                "Join \"{}\", controlled by \"{}\"?",
                joined.circle_name, joined.controller_name
            ),
            &format!(
                "Check words: {}\n\nYour controller showed the same words when you typed this \
                 Mac's code there. If it showed other words, or said the code was already used, \
                 someone else typed the code: click Cancel.",
                joined.check
            ),
        )
        .await
    }

    /// The iPhone app asks in its own UI: the job waits in `confirming_join`
    /// for `POST /v1/circle/pair/{job}/confirm`.
    async fn app_confirms_joining(&self, job_id: &str, joined: &Joined) -> Result<()> {
        let (answer, answered) = tokio::sync::oneshot::channel();
        {
            let mut jobs = self.pairings.lock().unwrap();
            let job = jobs
                .get_mut(job_id)
                .ok_or_else(|| anyhow!("the pairing was cancelled"))?;
            job.slot = PairingSlot::Host(Some(answer));
            job.state = PairingState::ConfirmingJoin {
                circle_name: joined.circle_name.clone(),
                controller_name: joined.controller_name.clone(),
                check: joined.check.clone(),
            };
        }
        // The controller waits 150 s for the answer.
        match tokio::time::timeout(Duration::from_secs(120), answered).await {
            Ok(Ok(true)) => Ok(()),
            Ok(Ok(false)) => bail!("declined on this iPhone"),
            _ => bail!("nobody answered on this iPhone in time"),
        }
    }

    fn adopt_joined_circle(&self, joined: &Joined) -> Result<()> {
        *self.circle.write().unwrap() = Some(joined.circle.clone());
        self.save_circle()
    }

    async fn after_join(&self, joined: &Joined) {
        self.node
            .remember_addr(joined.controller_addr.clone())
            .await;
        self.save_peers().await;
        info!(
            "joined circle '{}' controlled by {}",
            joined.circle_name, joined.controller_name
        );
    }

    /// This machine (the controller) adds another one using its code.
    pub async fn pair_guest(self: &Arc<Self>, code: &str) -> Result<PairingView> {
        if let Some(state) = self.circle_state() {
            ensure!(
                state.controller == self.id(),
                "only the circle's controller can add machines"
            );
        }
        let id = new_job_id();
        let me = self.clone();
        let job_id = id.clone();
        let code = code.to_string();
        let rendezvous = self.config().rendezvous_url;
        info!("pairing: adding a machine with a code (job {id})");
        let task = tokio::spawn(async move {
            match GuestPairing::begin(&rendezvous, &code).await {
                Ok(pairing) => {
                    info!(
                        "pairing: {} asks to join (job {job_id}); waiting for confirmation",
                        pairing.request.name
                    );
                    let state = PairingState::AwaitingConfirmation {
                        request: pairing.request.clone(),
                    };
                    let mut jobs = me.pairings.lock().unwrap();
                    if let Some(job) = jobs.get_mut(&job_id) {
                        job.state = state;
                        job.slot = PairingSlot::Guest(Some(pairing));
                    }
                }
                Err(err) => {
                    warn!("pairing: adding a machine failed (job {job_id}): {err:#}");
                    me.set_pairing_state(
                        &job_id,
                        PairingState::Failed {
                            error: format!("{err:#}"),
                        },
                    )
                }
            }
        });
        let state = PairingState::Connecting;
        self.pairings.lock().unwrap().insert(
            id.clone(),
            PairingJob {
                role: "guest",
                state: state.clone(),
                slot: PairingSlot::Guest(None),
                task: Some(task),
            },
        );
        Ok(PairingView {
            id,
            role: "guest".into(),
            state,
        })
    }

    /// The user confirmed (or declined) adding the machine.
    pub async fn pair_confirm(&self, job_id: &str, accept: bool) -> Result<PairingView> {
        let pairing = {
            let mut jobs = self.pairings.lock().unwrap();
            let job = jobs
                .get_mut(job_id)
                .ok_or_else(|| anyhow!("no pairing {job_id}"))?;
            match &mut job.slot {
                PairingSlot::Guest(slot) => {
                    slot.take().ok_or_else(|| anyhow!("nothing to confirm"))?
                }
                PairingSlot::Host(answer) => {
                    let answer = answer.take().ok_or_else(|| anyhow!("nothing to confirm"))?;
                    if accept {
                        job.state = PairingState::Connecting;
                    }
                    let _ = answer.send(accept);
                    drop(jobs);
                    return self.pairing(job_id);
                }
            }
        };
        if !accept {
            pairing.reject("declined by the user").await;
            self.set_pairing_state(job_id, PairingState::Cancelled);
            return self.pairing(job_id);
        }
        let request = pairing.request.clone();
        let result: Result<()> = async {
            self.ensure_circle()?;
            let snapshot = {
                let mut circle = self.circle.write().unwrap();
                let log = circle.as_mut().expect("ensured");
                let mut candidate = log.clone();
                let state = candidate.verify()?;
                if !state.is_member(&request.id) {
                    candidate.append(
                        &self.key,
                        Op::AddMember {
                            id: request.id,
                            name: distinct_name(&state, &request.id, &request.name),
                        },
                    )?;
                }
                candidate
            };
            pairing.confirm(&self.local_identity(), &snapshot).await?;
            *self.circle.write().unwrap() = Some(snapshot);
            self.save_circle()?;
            self.node.remember_addr(request.addr.clone()).await;
            self.save_peers().await;
            Ok(())
        }
        .await;
        let state = match result {
            Ok(()) => {
                info!("added {} to the circle", request.name);
                let circle_name = self.circle_state().map(|s| s.name).unwrap_or_default();
                PairingState::Done {
                    circle_name,
                    machine_name: request.name,
                }
            }
            Err(err) => {
                warn!(
                    "pairing: confirming {} failed (job {job_id}): {err:#}",
                    request.name
                );
                PairingState::Failed {
                    error: format!("{err:#}"),
                }
            }
        };
        self.set_pairing_state(job_id, state);
        self.pairing(job_id)
    }

    pub fn pairing(&self, job_id: &str) -> Result<PairingView> {
        let jobs = self.pairings.lock().unwrap();
        let job = jobs
            .get(job_id)
            .ok_or_else(|| anyhow!("no pairing {job_id}"))?;
        Ok(PairingView {
            id: job_id.to_string(),
            role: job.role.into(),
            state: job.state.clone(),
        })
    }

    pub fn pair_cancel(&self, job_id: &str) -> Result<()> {
        let mut jobs = self.pairings.lock().unwrap();
        let job = jobs
            .get_mut(job_id)
            .ok_or_else(|| anyhow!("no pairing {job_id}"))?;
        if let Some(task) = job.task.take() {
            task.abort();
        }
        job.slot = PairingSlot::Host(None);
        job.state = PairingState::Cancelled;
        Ok(())
    }

    fn set_pairing_state(&self, job_id: &str, state: PairingState) {
        if let Some(job) = self.pairings.lock().unwrap().get_mut(job_id) {
            job.state = state;
        }
    }

    // ───────────────────────────── peers ─────────────────────────────

    async fn serve_peers(self: Arc<Self>) {
        while let Some(incoming) = self.node.endpoint().accept().await {
            let me = self.clone();
            tokio::spawn(async move {
                let conn = match incoming.await {
                    Ok(conn) => conn,
                    Err(err) => {
                        debug!("incoming connection failed: {err}");
                        return;
                    }
                };
                let peer = conn.remote_id();
                if !me.is_member(&peer) {
                    if me.serve_farewell(peer, &conn).await {
                        info!(
                            "told {} that it was removed from the circle",
                            peer.fmt_short()
                        );
                    } else {
                        warn!("refusing connection from non-member {}", peer.fmt_short());
                    }
                    conn.close(403u32.into(), b"not a circle member");
                    return;
                }
                me.track_inbound(peer, &conn);
                me.serve_connection(peer, conn).await;
            });
        }
    }

    async fn serve_connection(self: &Arc<Self>, peer: MachineId, conn: Connection) {
        loop {
            let (send, recv) = match conn.accept_bi().await {
                Ok(streams) => streams,
                Err(_) => return,
            };
            // Membership can change while a connection is open.
            if !self.is_member(&peer) {
                conn.close(403u32.into(), b"removed from circle");
                return;
            }
            let me = self.clone();
            let conn = conn.clone();
            tokio::spawn(async move {
                if let Err(err) = me.handle_stream(peer, conn, send, recv).await {
                    debug!("stream from {}: {err:#}", peer.fmt_short());
                }
            });
        }
    }

    async fn handle_stream(
        self: Arc<Self>,
        peer: MachineId,
        conn: Connection,
        mut send: SendStream,
        mut recv: RecvStream,
    ) -> Result<()> {
        // A stream that is opened and then says nothing is dropped.
        let request: Request = tokio::time::timeout(Duration::from_secs(30), read_frame(&mut recv))
            .await
            .map_err(|_| anyhow!("no request arrived"))??;
        let _ = send.set_priority(request.priority());
        self.mark_seen(peer);
        if let Err(err) = self.check_isolation(&peer, &request) {
            write_frame(&mut send, &Response::error(err)).await?;
            let _ = send.finish();
            return Ok(());
        }
        match request {
            Request::Status => {
                let status = self.status_for(peer).await;
                write_frame(&mut send, &Response::Status(Box::new(status))).await?;
            }
            Request::Log => {
                let log = self
                    .circle
                    .read()
                    .unwrap()
                    .clone()
                    .ok_or_else(|| anyhow!("no circle"))?;
                write_frame(&mut send, &Response::Log(log)).await?;
            }
            Request::Tcp { service } => {
                let target = self
                    .services
                    .get(&service)
                    .filter(|s| s.visibility.allows(&peer))
                    .ok_or_else(|| anyhow!("no service '{service}' available to you"))
                    .and_then(|s| s.target());
                let target = match target {
                    Ok(target) => target,
                    Err(err) => return write_frame(&mut send, &Response::error(err)).await,
                };
                match self.upstream_keys.connect(target).await {
                    Ok(stream) => {
                        write_frame(&mut send, &Response::Ok).await?;
                        let send = self.node.throttled(send, Some(conn));
                        pipe(tokio::io::join(recv, send), stream).await?;
                    }
                    Err(err) => {
                        write_frame(
                            &mut send,
                            &Response::error(format!(
                                "service '{service}' is not reachable: {err}"
                            )),
                        )
                        .await?
                    }
                }
                return Ok(());
            }
            Request::WorkshopManifest => {
                let manifest = if self.config().workshop_enabled {
                    self.workshop.manifest()
                } else {
                    Default::default()
                };
                write_frame(&mut send, &Response::Manifest(manifest)).await?;
            }
            Request::WorkshopApprove { path, hash } => {
                let response = match self.approve_for_peer(peer, &path, hash.as_deref()) {
                    Ok(()) => Response::Ok,
                    Err(err) => Response::error(err),
                };
                write_frame(&mut send, &response).await?;
            }
            Request::WorkshopFile { path, hash } => match self
                .config()
                .workshop_enabled
                .then_some(())
                .context("the workshop is turned off on this machine")
                .and_then(|_| self.workshop.read_for_peer(&path, &hash))
            {
                Ok(bytes) => {
                    write_frame(&mut send, &Response::Ok).await?;
                    let mut out = self.node.throttled(&mut send, Some(conn.clone()));
                    tokio::io::AsyncWriteExt::write_all(&mut out, &bytes).await?;
                }
                Err(err) => write_frame(&mut send, &Response::error(err)).await?,
            },
            Request::AgentStart(start) => {
                let response = match self
                    .check_remote_agents()
                    .and_then(|_| self.check_remote_args(&peer, &start))
                {
                    Ok(()) => match self.sessions.start(&start, peer) {
                        Ok(info) => Response::AgentStarted(info),
                        Err(err) => Response::error(format!("{err:#}")),
                    },
                    Err(err) => Response::error(err),
                };
                write_frame(&mut send, &response).await?;
            }
            Request::AgentStop { id } => {
                let response = match self
                    .check_remote_agents()
                    .and_then(|_| self.check_drives_session(&peer, &id))
                    .and_then(|_| self.sessions.stop(&id))
                {
                    Ok(()) => Response::Ok,
                    Err(err) => Response::error(err),
                };
                write_frame(&mut send, &response).await?;
            }
            Request::AgentInput { id, data } => {
                let result = match self
                    .check_remote_agents()
                    .and_then(|_| self.check_drives_session(&peer, &id))
                {
                    Ok(()) => self.sessions.input(&id, data.as_bytes()).await,
                    Err(err) => Err(err),
                };
                let response = match result {
                    Ok(()) => Response::Ok,
                    Err(err) => Response::error(err),
                };
                write_frame(&mut send, &response).await?;
            }
            Request::LeaveCircle => {
                let controller = self
                    .circle_state()
                    .is_some_and(|s| s.controller == self.id());
                if !controller {
                    let response = Response::error("this machine is not the circle's controller");
                    write_frame(&mut send, &response).await?;
                } else {
                    // Answer first: removing it closes the connection.
                    write_frame(&mut send, &Response::Ok).await?;
                    let _ = send.finish();
                    let _ = tokio::time::timeout(Duration::from_secs(5), send.stopped()).await;
                    match self.remove_member(&peer.to_string()).await {
                        Ok(()) => info!("{} left the circle", peer.fmt_short()),
                        Err(err) => warn!("{} asked to leave: {err:#}", peer.fmt_short()),
                    }
                    return Ok(());
                }
            }
            Request::RenameSelf { name } => {
                let response = match self.circle_state() {
                    Some(state) if state.controller == self.id() => {
                        // Each rename adds an entry every machine keeps for good:
                        // a member may not grow the log as fast as it likes.
                        let too_soon = {
                            let mut renamed = self.renamed_at.lock().unwrap();
                            let recent = renamed
                                .get(&peer)
                                .is_some_and(|at| at.elapsed() < RENAME_EVERY);
                            if !recent {
                                renamed.insert(peer, std::time::Instant::now());
                            }
                            recent
                        };
                        if too_soon {
                            Response::error(
                                "this machine was renamed a moment ago; try again in a minute",
                            )
                        } else {
                            match self.rename_member(&peer.to_string(), name.trim()) {
                                Ok(()) => Response::Ok,
                                Err(err) => Response::error(err),
                            }
                        }
                    }
                    _ => Response::error("this machine is not the circle's controller"),
                };
                write_frame(&mut send, &response).await?;
            }
            Request::GetConfig => {
                let response = self.settings_for_controller(peer, None).await;
                write_frame(&mut send, &response).await?;
            }
            Request::PatchConfig(patch) => {
                let response = self.settings_for_controller(peer, Some(*patch)).await;
                write_frame(&mut send, &response).await?;
            }
            Request::Fs { project, op } => {
                let data = Self::read_fs_payload(&op, &mut recv).await?;
                let (reply, bytes) = self.serve_fs(peer, &project, op, data).await;
                write_frame(&mut send, &Response::Fs(reply)).await?;
                if !bytes.is_empty() {
                    let mut out = self.node.throttled(&mut send, Some(conn.clone()));
                    tokio::io::AsyncWriteExt::write_all(&mut out, &bytes).await?;
                }
            }
            Request::HandoffReceive(offer) => {
                let response = match self.handoff_receive(peer, *offer, &mut recv).await {
                    Ok(result) => Response::HandoffDone(result),
                    Err(err) => Response::error(format!("{err:#}")),
                };
                write_frame(&mut send, &response).await?;
            }
            Request::HandoffStart(mut request) => {
                request.requested_by = Some(peer);
                let allowed = self
                    .check_remote_agents()
                    .and_then(|_| self.check_moves_work(&peer, &request));
                let response = match allowed {
                    Ok(()) => match self.handoff_out(request).await {
                        Ok(result) => Response::HandoffDone(result),
                        Err(err) => Response::error(format!("{err:#}")),
                    },
                    Err(err) => Response::error(err),
                };
                write_frame(&mut send, &response).await?;
            }
            Request::CodeServer { path } => {
                let result = match self.check_remote_agents() {
                    Ok(()) => self.code_server_for(peer, &path).await,
                    Err(err) => Err(err),
                };
                let response = match result {
                    Ok(info) => Response::CodeServer(info),
                    Err(err) => Response::error(format!("{err:#}")),
                };
                write_frame(&mut send, &response).await?;
            }
            Request::AgentPeek { id, bytes } => {
                let response = match self
                    .check_remote_agents()
                    .and_then(|_| self.agent_peek_local(&id, bytes as usize))
                {
                    Ok(peek) => Response::Peek(peek),
                    Err(err) => Response::error(err),
                };
                write_frame(&mut send, &response).await?;
            }
            Request::ExternalList => {
                let response = match self.external_shared_with(&peer) {
                    Ok(()) => Response::External {
                        shared: true,
                        sessions: self.external_for(&peer).await,
                    },
                    Err(_) => Response::External {
                        shared: false,
                        sessions: Vec::new(),
                    },
                };
                write_frame(&mut send, &response).await?;
            }
            Request::ExternalTranscript { agent, id, limit } => {
                let result = match self.external_shared_with(&peer) {
                    Ok(()) => self
                        .external_transcript_local(agent, id, limit as usize)
                        .await
                        .map(|mut t| {
                            if !self.answers_external(&peer) {
                                t.session.hide_from_others();
                            }
                            t
                        }),
                    Err(err) => Err(err),
                };
                let response = match result {
                    Ok(t) => Response::Transcript(Box::new(t)),
                    Err(err) => Response::error(format!("{err:#}")),
                };
                write_frame(&mut send, &response).await?;
            }
            Request::ExternalResume {
                agent,
                id,
                fork,
                cols,
                rows,
                prompt,
            } => {
                let result = match self
                    .external_shared_with(&peer)
                    .and_then(|_| self.check_remote_agents())
                {
                    Ok(()) => {
                        self.external_resume_local(agent, id, fork, cols, rows, prompt, peer)
                            .await
                    }
                    Err(err) => Err(err),
                };
                let response = match result {
                    Ok(info) => Response::AgentStarted(info),
                    Err(err) => Response::error(format!("{err:#}")),
                };
                write_frame(&mut send, &response).await?;
            }
            Request::QuestionAnswer { id, answer } => {
                let response = match self.serve_question_answer(&peer, &id, answer) {
                    Ok(()) => Response::Ok,
                    Err(err) => Response::error(format!("{err:#}")),
                };
                write_frame(&mut send, &response).await?;
            }
            Request::Steer { id, text } => {
                let response = match self.serve_steer(&peer, id, text).await {
                    Ok(()) => Response::Ok,
                    Err(err) => Response::error(format!("{err:#}")),
                };
                write_frame(&mut send, &response).await?;
            }
            Request::Changed => {
                self.gossip_wake.notify_waiters();
                write_frame(&mut send, &Response::Ok).await?;
            }
            Request::BoardPost { note } => {
                let response = self.serve_board_post(peer, note);
                write_frame(&mut send, &response).await?;
            }
            Request::BoardApprove { id, approve } => {
                let response = self.serve_board_approve(peer, &id, approve);
                write_frame(&mut send, &response).await?;
            }
            Request::VaultAnswer {
                id,
                approve,
                sealed,
            } => {
                let response = self.serve_vault_answer(peer, &id, approve, sealed);
                write_frame(&mut send, &response).await?;
            }
            Request::BoardRead { since, thread } => {
                let notes = self.board.list(since, thread.as_deref());
                write_frame(&mut send, &Response::Notes { notes }).await?;
            }
            Request::AgentAttach {
                id,
                cols,
                rows,
                tail,
            } => {
                let handle = self
                    .check_remote_agents()
                    .and_then(|_| self.check_drives_session(&peer, &id))
                    .and_then(|_| {
                        self.sessions
                            .attach_with(&id, cols, rows, tail.map(|t| t as usize))
                    });
                match handle {
                    Ok(handle) => {
                        write_frame(&mut send, &Response::Ok).await?;
                        attach::serve_handle_on_stream(handle, recv, send).await?;
                        return Ok(());
                    }
                    Err(err) => write_frame(&mut send, &Response::error(err)).await?,
                }
            }
        }
        let _ = send.finish();
        // Keep the stream alive until the peer has read everything.
        let _ = send.stopped().await;
        Ok(())
    }

    fn check_remote_agents(&self) -> Result<()> {
        let config = self.config();
        ensure!(
            !config.agent_work_via_board,
            "{} takes agent work only through its board: leave a task there (MCP board_post, or `agonso board post {} --task \"…\"`)",
            config.machine_name,
            slugify(&config.machine_name)
        );
        ensure!(
            self.config().agents_enabled,
            "{} does not run agent sessions",
            self.config().machine_name
        );
        ensure!(
            self.config().allow_remote_agents,
            "{} does not accept agent sessions from other machines (enable it in Agonso settings)",
            self.config().machine_name
        );
        Ok(())
    }

    /// Arguments for the agent's command line come only from the controller:
    /// from any other member they could turn the agent's own safeguards off
    /// (`--dangerously-skip-permissions`, a settings file with hooks, ...).
    fn check_remote_args(&self, peer: &MachineId, start: &StartAgent) -> Result<()> {
        if start.args.is_empty() || self.circle_state().is_some_and(|s| s.controller == *peer) {
            return Ok(());
        }
        bail!(
            "{} takes command-line arguments for agents only from the circle's controller",
            self.config().machine_name
        )
    }

    /// Typing into, attaching to, moving or stopping a session from another
    /// machine: the machine that started it, the controller, the approvers
    /// named in this machine's settings (`remote_approvers`) and the phones
    /// the controller confirmed may. Other members can't drive sessions the
    /// user started here.
    ///
    /// What a machine says it is (`device_kind`) counts for nothing here: any
    /// member can say "mobile".
    fn check_drives_session(&self, peer: &MachineId, id: &str) -> Result<()> {
        let info = self.sessions.info(id)?;
        if info.started_by == *peer
            || self.is_confirmed_phone(peer)
            || self.accepts_approvals_from(peer)
        {
            return Ok(());
        }
        bail!(
            "this session was not started by {}: only the machine that started it, the circle's \
             controller, phones confirmed on the controller's screen and the approvers {} names \
             may type into it",
            self.machine_name(peer),
            self.config().machine_name
        )
    }

    fn mark_seen(&self, peer: MachineId) {
        let mut peers = self.peers.write().unwrap();
        let view = peers.entry(peer).or_default();
        view.last_seen = Some(now_secs());
    }

    async fn status_for(&self, peer: MachineId) -> PeerStatus {
        let config = self.config();
        let adapters = if config.agents_enabled {
            self.adapters().await
        } else {
            Vec::new()
        };
        let activity = self.activity_for(&peer).await;
        // Between an isolated machine and the others only the board passes.
        let fenced = self.isolation_between(&peer);
        let mut status = PeerStatus {
            name: config.machine_name,
            version: VERSION.into(),
            platform: std::env::consts::OS.into(),
            addr: self.node.addr(),
            circle_head: self
                .circle
                .read()
                .unwrap()
                .as_ref()
                .map(|l| l.head())
                .unwrap_or_default(),
            services: self.services.visible_to(&peer),
            adapters,
            sessions: self.sessions.list(),
            accepts_remote_agents: config.allow_remote_agents && !config.agent_work_via_board,
            workshop_digest: if config.workshop_enabled {
                self.workshop.digest()
            } else {
                String::new()
            },
            pending_approvals: if config.workshop_enabled {
                self.pending_approvals()
            } else {
                Vec::new()
            },
            accepts_approvals_from_you: self.accepts_approvals_from(&peer),
            device_kind: if cfg!(any(target_os = "ios", target_os = "tvos")) {
                "mobile".into()
            } else {
                "desktop".into()
            },
            projects: self.projects.visible_to(&peer),
            ssh: (cfg!(not(any(target_os = "ios", target_os = "tvos"))) && self.is_member(&peer))
                .then(|| self.ssh_peer_info()),
            activity,
            isolation: self.isolation(),
            board: Some(self.board.summary()),
            board_only: config.agent_work_via_board,
            // Also across an isolation fence: the board's questions reach
            // the phone this way.
            push: self.is_member(&peer).then(|| self.push_device()).flatten(),
            vault_key: self
                .is_member(&peer)
                .then(|| self.vault_own_key())
                .flatten(),
            vault_requests: if self.is_member(&peer) {
                self.vault_requests_for(&peer)
            } else {
                Vec::new()
            },
            vault_recipients: self.is_member(&peer).then(|| self.vault_list()).flatten(),
        };
        if fenced {
            status.services.clear();
            status.sessions.clear();
            status.projects.clear();
            status.pending_approvals.clear();
            status.ssh = None;
            status.accepts_remote_agents = false;
            status.accepts_approvals_from_you = false;
            status.workshop_digest = String::new();
            status.vault_requests.clear();
        }
        status
    }

    /// Re-check the network and poll peers now (after a network change or
    /// when a mobile app returns to the foreground).
    pub async fn network_changed(&self) {
        self.node.endpoint().network_change().await;
        self.gossip_wake.notify_waiters();
    }

    /// Agent CLI detection spawns a login shell, so run it off the async threads.
    async fn adapters(&self) -> Vec<crate::agents::AdapterInfo> {
        let sessions = self.sessions.clone();
        tokio::task::spawn_blocking(move || sessions.adapters())
            .await
            .unwrap_or_default()
    }

    async fn gossip_loop(self: Arc<Self>) {
        // Give the endpoint a moment to find its addresses.
        self.node.wait_online(Duration::from_secs(5)).await;
        loop {
            let me = self.id();
            let mut polls = JoinSet::new();
            for peer in self.member_ids().into_iter().filter(|id| *id != me) {
                let daemon = self.clone();
                polls.spawn(async move { daemon.poll_peer(peer).await });
            }
            while polls.join_next().await.is_some() {}
            let interval = self.config().gossip_interval_secs.max(1);
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_secs(interval)) => {}
                _ = self.gossip_wake.notified() => {}
            }
        }
    }

    async fn poll_peer(self: Arc<Self>, peer: MachineId) {
        let started = std::time::Instant::now();
        let result = tokio::time::timeout(
            Duration::from_secs(15),
            self.node.request(peer, &Request::Status),
        )
        .await;
        let status = match result {
            Ok(Ok(Response::Status(status))) => {
                // Authenticated is not trusted: clean everything before it is stored.
                let mut status = *status;
                status.sanitize();
                status
            }
            Ok(Ok(other)) => {
                return self.mark_offline(peer, format!("unexpected response {other:?}"));
            }
            Ok(Err(err)) => {
                self.mark_offline(peer, format!("{err:#}"));
                return self.ask_if_removed(peer).await;
            }
            Err(_) => return self.mark_offline(peer, "timed out".into()),
        };
        let was_online = self
            .peers
            .read()
            .unwrap()
            .get(&peer)
            .is_some_and(|p| p.online);
        let digest = status.workshop_digest.clone();
        let peer_has_workshop = status.device_kind != "mobile";
        if let Some(isolation) = &status.isolation {
            let fenced = self.adopt_isolation(isolation);
            if !fenced.is_empty() {
                // On its own task: this one may be running over a connection
                // that is about to be closed.
                let me = self.clone();
                tokio::spawn(async move { me.drop_fenced(&fenced).await });
            }
        }
        if let Some(list) = &status.vault_recipients {
            self.adopt_vault_list(list);
        }
        let remote_len = status.circle_head.0;
        // A machine may only tell us where *it* is, not where others are.
        if status.addr.id == peer {
            self.node.remember_addr(status.addr.clone()).await;
        }
        {
            let mut peers = self.peers.write().unwrap();
            let view = peers.entry(peer).or_default();
            view.online = true;
            view.failures = 0;
            view.last_seen = Some(now_secs());
            view.last_error = None;
            view.rtt_ms = Some(started.elapsed().as_millis() as u64);
            view.status = Some(status);
        }
        if !was_online {
            info!("{} is online", self.machine_name(&peer));
            self.save_peers().await;
        }
        self.vault_review();

        let local_len = self
            .circle
            .read()
            .unwrap()
            .as_ref()
            .map(|l| l.head().0)
            .unwrap_or(0);
        if remote_len > local_len
            && let Err(err) = self.pull_circle(peer).await
        {
            warn!("circle sync with {}: {err:#}", peer.fmt_short());
        }
        if self.config().workshop_enabled
            && peer_has_workshop
            && !self.isolation_between(&peer)
            && digest != self.workshop.digest()
            && let Err(err) = self.sync_workshop(peer).await
        {
            warn!("workshop sync with {}: {err:#}", peer.fmt_short());
        }
    }

    /// Record a failed status poll; the peer goes offline only after
    /// [`OFFLINE_AFTER_FAILURES`] in a row, and not while it is still
    /// sending us requests itself.
    fn mark_offline(&self, peer: MachineId, error: String) {
        let name = self.machine_name(&peer);
        let mut peers = self.peers.write().unwrap();
        let view = peers.entry(peer).or_default();
        view.failures = view.failures.saturating_add(1);
        let recently_seen = view
            .last_seen
            .is_some_and(|t| now_secs().saturating_sub(t) < RECENTLY_SEEN_SECS);
        if view.online && (view.failures < OFFLINE_AFTER_FAILURES || recently_seen) {
            debug!(
                "{name}: status poll failed ({} in a row): {error}",
                view.failures
            );
            view.last_error = Some(format!("slow replies ({error})"));
            return;
        }
        if view.online {
            info!(
                "{name} went offline after {} failed polls: {error}",
                view.failures
            );
        }
        view.online = false;
        view.last_error = Some(error);
    }

    async fn pull_circle(&self, peer: MachineId) -> Result<()> {
        let Response::Log(remote) = self.node.request(peer, &Request::Log).await? else {
            bail!("unexpected response to log request");
        };
        let changed = {
            let mut circle = self.circle.write().unwrap();
            let log = circle.as_mut().ok_or_else(|| anyhow!("no local circle"))?;
            log.merge(&remote)?
        };
        if changed {
            self.save_circle()?;
            info!("circle updated from {}", peer.fmt_short());
            // We might have been removed.
            if !self.is_member(&self.id()) {
                warn!(
                    "this machine was removed from the circle (learned from {})",
                    self.machine_name(&peer)
                );
                *self.circle.write().unwrap() = None;
                self.save_circle()?;
            }
            // Someone else might have been.
            self.drop_non_members().await;
        }
        Ok(())
    }

    // ───────────────────────────── workshop ─────────────────────────────

    async fn workshop_loop(self: Arc<Self>) {
        if !self.config().workshop_enabled {
            return;
        }
        loop {
            self.migrate_approvers();
            self.workshop
                .set_auto_approve(self.config().workshop_auto_approve);
            let workshop = self.workshop.clone();
            match tokio::task::spawn_blocking(move || workshop.scan()).await {
                Ok(Ok(_)) => {}
                Ok(Err(err)) => warn!("workshop scan: {err:#}"),
                Err(err) => warn!("workshop scan panicked: {err}"),
            }
            let secs = self.config().workshop_scan_secs.max(1);
            tokio::time::sleep(Duration::from_secs(secs)).await;
        }
    }

    async fn sync_workshop(&self, peer: MachineId) -> Result<()> {
        let _guard = self.workshop_sync.lock().await;
        let Response::Manifest(manifest) =
            self.node.request(peer, &Request::WorkshopManifest).await?
        else {
            bail!("unexpected response to manifest request");
        };
        let actions = self.workshop.plan_sync(&manifest, |id| self.is_member(id));
        for action in actions {
            match action {
                SyncAction::Fetch { path, entry } => {
                    let Some(bytes) = self.fetch_workshop_file(peer, &path, &entry).await? else {
                        continue;
                    };
                    if let Err(err) = self.workshop.apply_file(&path, &entry, &bytes) {
                        warn!("workshop: {err:#}");
                    }
                }
                SyncAction::FetchVersion { path, entry } => {
                    let Some(bytes) = self.fetch_workshop_file(peer, &path, &entry).await? else {
                        continue;
                    };
                    if let Err(err) = self.workshop.apply_version(&path, &entry, &bytes) {
                        warn!("workshop: {err:#}");
                    }
                }
                SyncAction::Delete { path, entry } => {
                    if let Err(err) = self.workshop.apply_delete(&path, &entry) {
                        warn!("workshop: {err:#}");
                    }
                }
            }
        }
        Ok(())
    }

    /// One file version's content from `peer` (`None`: the peer refused).
    async fn fetch_workshop_file(
        &self,
        peer: MachineId,
        path: &str,
        entry: &crate::workshop::FileEntry,
    ) -> Result<Option<Vec<u8>>> {
        let request = Request::WorkshopFile {
            path: path.to_string(),
            hash: entry.hash.clone(),
        };
        let (_send, recv, response) = self.node.open(peer, &request).await?;
        if let Response::Error { message } = response {
            warn!("workshop: {path} v{}: {message}", entry.version);
            return Ok(None);
        }
        let mut bytes = Vec::new();
        recv.take(MAX_FILE_BYTES + 1)
            .read_to_end(&mut bytes)
            .await?;
        Ok(Some(bytes))
    }

    pub async fn workshop_view(&self) -> WorkshopView {
        let mut entries = Vec::new();
        for entry in self.workshop.list() {
            entries.push(WorkshopEntryView {
                author_name: self.machine_name(&entry.author),
                entry,
            });
        }
        WorkshopView {
            dir: self.workshop.dir().display().to_string(),
            digest: self.workshop.digest(),
            entries,
            blocked: self.workshop.blocked(),
            auto_approve: self.workshop.auto_approve(),
            git: self.workshop_git.lock().unwrap().clone(),
        }
    }

    pub fn workshop_approve(&self, path: &str, hash: Option<&str>) -> Result<()> {
        self.workshop.approve(path, hash).map(|_| ())
    }

    /// Scan now and sync with every online peer.
    pub async fn workshop_sync_now(self: &Arc<Self>) -> Result<()> {
        let workshop = self.workshop.clone();
        tokio::task::spawn_blocking(move || workshop.scan()).await??;
        let online: Vec<MachineId> = self
            .peers
            .read()
            .unwrap()
            .iter()
            .filter(|(_, p)| p.online)
            .map(|(id, _)| *id)
            .collect();
        for peer in online {
            if let Err(err) = self.sync_workshop(peer).await {
                warn!("workshop sync with {}: {err:#}", peer.fmt_short());
            }
        }
        Ok(())
    }

    // ───────────────────────────── services ─────────────────────────────

    pub async fn services_view(&self) -> ServicesView {
        let mut remote = Vec::new();
        let peers: Vec<(MachineId, PeerView)> = self
            .peers
            .read()
            .unwrap()
            .iter()
            .map(|(id, p)| (*id, p.clone()))
            .collect();
        for (id, view) in peers {
            if !self.is_member(&id) {
                continue;
            }
            if let Some(status) = view.status {
                remote.push(RemoteServices {
                    machine: self.machine_view(&id).await,
                    services: status.services,
                });
            }
        }
        let mut forwards = Vec::new();
        for spec in self.forwards.list().await {
            forwards.push(ForwardView {
                machine: self.machine_view(&spec.machine).await,
                url: format!("127.0.0.1:{}", spec.local_port),
                service: spec.service,
                local_port: spec.local_port,
                auto: spec.auto,
            });
        }
        ServicesView {
            local: self.services.list(),
            remote,
            forwards,
            proxy_port: self.config().proxy_port,
        }
    }

    fn wanted_visibility(&self, request: &ExposeRequest) -> Result<Visibility> {
        if request.allow.is_empty() || request.allow.iter().any(|a| a == "all" || a == "circle") {
            return Ok(Visibility::Circle);
        }
        let ids = request
            .allow
            .iter()
            .map(|m| self.resolve_machine(m))
            .collect::<Result<Vec<_>>>()?;
        Ok(Visibility::Machines { ids })
    }

    /// Ask on screen before this Mac's logins (SSH, Screen Sharing) are shared
    /// as a service, whichever name or request they are shared through:
    /// turning them on in the settings asks as well. Letting in nobody new,
    /// and every other service, needs no question.
    pub async fn confirm_exposing(&self, request: &ExposeRequest) -> Result<()> {
        let config = self.config();
        let Some(what) = login_service(&config, request) else {
            return Ok(());
        };
        let wanted = self.wanted_visibility(request)?;
        let shared_already = self.services.get(&request.name).is_some_and(|s| {
            s.port == request.port
                && crate::services::is_local_host(&s.host)
                && covers(&s.visibility, &wanted)
        });
        // What the automation shares with the whole circle by itself.
        let automatic = (request.name == crate::ssh::SSH_SERVICE
            && request.port == config.ssh_port
            && config.auto_share_ssh
            || request.name == desktop::SCREEN_SERVICE
                && request.port == desktop::VNC_PORT
                && config.auto_share_screen)
            && self.services.get(&request.name).is_none();
        if shared_already || automatic {
            return Ok(());
        }
        let with = match &wanted {
            Visibility::Circle => "every machine of the circle".to_string(),
            Visibility::Machines { ids } => ids
                .iter()
                .map(|id| self.machine_name(id))
                .collect::<Vec<_>>()
                .join(", "),
        };
        self.confirm_on_screen(
            &format!("Share {what} of this Mac?"),
            &format!("It becomes reachable from: {with}."),
        )
        .await
    }

    pub fn expose(&self, request: ExposeRequest) -> Result<ServiceInfo> {
        let visibility = self.wanted_visibility(&request)?;
        let host = request.host.unwrap_or_else(|| "127.0.0.1".into());
        check_exposable(&self.config(), &host, request.port)?;
        self.services.expose(ServiceInfo {
            name: request.name,
            host,
            port: request.port,
            visibility,
            provider: "manual".into(),
            protocol: request.protocol.unwrap_or_else(|| "tcp".into()),
            description: request.description,
        })
    }

    pub fn unexpose(&self, name: &str) -> Result<bool> {
        self.services.unexpose(name)
    }

    pub async fn forward(&self, request: ForwardRequest) -> Result<ForwardView> {
        let machine = self.resolve_machine(&request.machine)?;
        let spec = self
            .forwards
            .start(ForwardSpec {
                machine,
                service: request.service,
                local_port: request.local_port.unwrap_or(0),
                auto: false,
            })
            .await?;
        Ok(ForwardView {
            machine: self.machine_view(&machine).await,
            url: format!("127.0.0.1:{}", spec.local_port),
            service: spec.service,
            local_port: spec.local_port,
            auto: false,
        })
    }

    pub async fn unforward(&self, port: u16) -> Result<bool> {
        self.forwards.stop(port).await
    }

    // ───────────────────────────── agents ─────────────────────────────

    pub async fn agents_view(&self) -> AgentsView {
        let mut machines = Vec::new();
        if self.config().agents_enabled {
            let adapters = self.adapters().await;
            machines.push(MachineAgents {
                machine: self.machine_view(&self.id()).await,
                accepts_remote_agents: self.config().allow_remote_agents,
                adapters,
                sessions: self.sessions.list(),
            });
        }
        let peers: Vec<(MachineId, PeerView)> = self
            .peers
            .read()
            .unwrap()
            .iter()
            .map(|(id, p)| (*id, p.clone()))
            .collect();
        for (id, view) in peers {
            if !self.is_member(&id) {
                continue;
            }
            if let Some(status) = view.status {
                machines.push(MachineAgents {
                    machine: self.machine_view(&id).await,
                    accepts_remote_agents: status.accepts_remote_agents,
                    adapters: status.adapters,
                    sessions: if view.online {
                        status.sessions
                    } else {
                        Vec::new()
                    },
                });
            }
        }
        AgentsView { machines }
    }

    pub async fn start_agent(&self, request: StartAgentRequest) -> Result<StartedAgent> {
        let machine = self.resolve_machine(request.machine.as_deref().unwrap_or(""))?;
        let start = StartAgent {
            adapter: request.adapter,
            runtime: request.runtime,
            cwd: request.cwd,
            args: request.args,
            prompt: request.prompt,
            cols: request.cols.unwrap_or(120),
            rows: request.rows.unwrap_or(36),
        };
        let session = if machine == self.id() {
            self.sessions.start(&start, self.id())?
        } else {
            match self
                .node
                .request(machine, &Request::AgentStart(start))
                .await?
            {
                Response::AgentStarted(info) => {
                    let info = crate::net::sanitize::checked_session(info)?;
                    self.started_remote.add(machine, &info.id);
                    info
                }
                other => bail!("unexpected response {other:?}"),
            }
        };
        Ok(StartedAgent {
            machine: self.machine_view(&machine).await,
            session,
        })
    }

    pub async fn agent_input(
        &self,
        machine: &str,
        id: &str,
        text: &str,
        enter: bool,
    ) -> Result<()> {
        let machine = self.resolve_machine(machine)?;
        let mut data = text.to_string();
        if enter {
            data.push('\r');
        }
        if machine == self.id() {
            self.sessions.input(id, data.as_bytes()).await
        } else {
            self.node
                .request(
                    machine,
                    &Request::AgentInput {
                        id: id.into(),
                        data,
                    },
                )
                .await
                .map(|_| ())
        }
    }

    pub async fn agent_stop(&self, machine: &str, id: &str) -> Result<()> {
        let machine = self.resolve_machine(machine)?;
        if machine == self.id() {
            self.sessions.stop(id)
        } else {
            self.node
                .request(machine, &Request::AgentStop { id: id.into() })
                .await
                .map(|_| ())
        }
    }

    pub async fn agent_attach(
        &self,
        machine: &str,
        id: &str,
        cols: u16,
        rows: u16,
    ) -> Result<AttachHandle> {
        self.agent_attach_with(machine, id, cols, rows, None).await
    }

    /// Attach, optionally in peek mode (`tail` bytes of scrollback, not a viewer).
    pub async fn agent_attach_with(
        &self,
        machine: &str,
        id: &str,
        cols: u16,
        rows: u16,
        tail: Option<usize>,
    ) -> Result<AttachHandle> {
        let machine = self.resolve_machine(machine)?;
        if machine == self.id() {
            return self.sessions.attach_with(id, cols, rows, tail);
        }
        let (send, recv, response) = self
            .node
            .open(
                machine,
                &Request::AgentAttach {
                    id: id.into(),
                    cols,
                    rows,
                    tail: tail.map(|t| t.min(u32::MAX as usize) as u32),
                },
            )
            .await?;
        response.into_result()?;
        Ok(attach::handle_from_stream(recv, send))
    }

    // ───────────────────────────── config ─────────────────────────────

    /// Change settings on behalf of the daemon itself (or where the person
    /// here was already asked about exactly this).
    pub(super) fn patch_config(&self, patch: ConfigPatch) -> Result<Config> {
        self.patch_config_confirmed(patch, None)
    }

    /// `PATCH /v1/config`: ask on screen about whatever `patch` loosens, then
    /// apply it.
    pub async fn patch_config_asking(&self, patch: ConfigPatch, what: &str) -> Result<Config> {
        let patch = self.with_approver_ids(patch)?;
        let changes = loosened(&patch, Some(&self.config()))?;
        self.check_relay_patch(&patch).await?;
        if !changes.is_empty() {
            self.confirm_on_screen(what, &self.with_names(&changes.join("\n")))
                .await?;
        }
        self.patch_config_confirmed(patch, Some(&changes))
    }

    /// `patch` with the machines in `remote_approvers` named by id, as they are
    /// stored: what is asked about is then exactly what is applied.
    pub(super) fn with_approver_ids(&self, mut patch: ConfigPatch) -> Result<ConfigPatch> {
        if let Some(approvers) = &patch.remote_approvers {
            patch.remote_approvers = Some(self.approver_ids(approvers)?);
        }
        Ok(patch)
    }

    /// `text` with members' ids replaced by their names, for the person here.
    pub(super) fn with_names(&self, text: &str) -> String {
        self.member_ids().iter().fold(text.to_string(), |text, id| {
            text.replace(&id.to_string(), &self.machine_name(id))
        })
    }

    /// Apply `patch` as a whole or not at all: the new settings are worked out
    /// on copies, saved, and only then put in force. With `confirmed` (what the
    /// person here agreed to), a patch that by now loosens anything else is
    /// refused: settings may have changed while the question was on screen.
    pub(super) fn patch_config_confirmed(
        &self,
        patch: ConfigPatch,
        confirmed: Option<&[String]>,
    ) -> Result<Config> {
        // Before the configuration is locked: resolving reads it.
        let patch = self.with_approver_ids(patch)?;
        let renamed = patch.machine_name.as_ref().map(|n| n.trim().to_string());
        let before = self.config();
        let vscode_auto_before = before.vscode_extension_auto;
        let updated = {
            let mut config = self.config.write().unwrap();
            // Re-read the file so we never persist environment overrides.
            let stored =
                read_json::<Config>(&self.paths.config())?.unwrap_or_else(|| config.clone());
            let (next, stored) = patched(&config, &stored, renamed.as_deref(), &patch, confirmed)?;
            stored.save(&self.paths)?;
            *config = next.clone();
            next
        };
        self.sessions.set_mcp(self.mcp_server());
        self.sessions
            .set_credentials(updated.container_credentials.clone());
        if patch
            .other
            .as_ref()
            .is_some_and(|o| o.contains_key("session_start_context"))
        {
            // Add or remove Claude Code's context hook right away.
            self.sync_integrations();
        }
        if updated.vscode_extension_auto == Some(true) && vscode_auto_before != Some(true) {
            integrations_ext::install_vscode_extension_soon();
        }
        self.sync_power();
        self.workshop
            .set_auto_approve(updated.workshop_auto_approve);
        self.relay_setting_changed(&before, &updated);
        // Names live in the circle log, which only the controller writes:
        // rename ourselves directly, or ask the controller to do it.
        if let (Some(name), Some(state)) = (renamed, self.circle_state()) {
            if state.controller == self.id() {
                self.rename_member("self", &name)?;
            } else {
                let node = self.node.clone();
                tokio::spawn(async move {
                    if let Err(err) = node
                        .request(state.controller, &Request::RenameSelf { name })
                        .await
                    {
                        warn!("could not ask the controller to rename this machine: {err:#}");
                    }
                });
            }
        }
        Ok(updated)
    }

    /// The circle's controller renames members through the log.
    pub fn rename_member(&self, machine: &str, name: &str) -> Result<()> {
        let id = self.resolve_machine(machine)?;
        let name = crate::net::sanitize::clean_line(name, crate::net::sanitize::MAX_NAME);
        let name = name.as_str();
        ensure!(!name.is_empty(), "a machine needs a name");
        {
            let mut circle = self.circle.write().unwrap();
            let log = circle.as_mut().ok_or_else(|| anyhow!("no circle"))?;
            let state = log.verify()?;
            let current = state.members.get(&id).map(|m| m.name.as_str());
            if current == Some(name) {
                return Ok(()); // nothing to record
            }
            // Machines are addressed by name and slug: two must not share one.
            let slug = slugify(name);
            if let Some(other) = state
                .members
                .values()
                .find(|m| m.id != id && (m.name == name || slugify(&m.name) == slug))
            {
                bail!("another machine is already called {}", other.name);
            }
            log.append(
                &self.key,
                Op::RenameMember {
                    id,
                    name: name.to_string(),
                },
            )?;
        }
        self.save_circle()
    }
}

/// How sessions start the MCP server: this very binary (`agonso mcp`), so it
/// always matches the daemon's version.
fn mcp_server_for(config: &Config, exe: &std::path::Path) -> Option<crate::agents::McpServer> {
    if !config.session_mcp
        || exe.as_os_str().is_empty()
        || cfg!(any(target_os = "ios", target_os = "tvos"))
    {
        return None;
    }
    let env = std::env::var("AGONSO_HOME")
        .map(|home| vec![("AGONSO_HOME".to_string(), home)])
        .unwrap_or_default();
    Some(crate::agents::McpServer {
        command: exe.to_string_lossy().into(),
        args: vec!["mcp".into()],
        env,
    })
}

impl Daemon {
    fn mcp_server(&self) -> Option<crate::agents::McpServer> {
        mcp_server_for(&self.config(), &std::env::current_exe().unwrap_or_default())
    }
}

/// How long a daemon that replaces another one (after an update) waits for
/// the old one to release the instance lock.
const SUCCESSOR_LOCK_WAIT: Duration = Duration::from_secs(120);
/// How long any other daemon waits before concluding that one already runs.
const DUPLICATE_LOCK_WAIT: Duration = Duration::from_secs(10);

/// Take the home's exclusive daemon lock (`daemon.lock`). The OS releases it
/// when the process exits.
///
/// While another daemon holds it, only a successor (started to replace that
/// daemon) waits long; any other instance (a client that auto-started a
/// daemon while the old one was restarting) gives up after a few seconds and
/// exits, instead of lingering forever as a duplicate.
async fn lock_instance(paths: &Paths) -> Result<std::fs::File> {
    use std::os::fd::AsRawFd;
    let path = paths.home.join("daemon.lock");
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&path)
        .with_context(|| format!("opening {}", path.display()))?;
    // SAFETY: flock on a file descriptor we own.
    let try_lock =
        |f: &std::fs::File| unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0;
    if try_lock(&file) {
        return Ok(file);
    }
    if crate::updates::restart::under_launchd() {
        // launchd owns this job and would restart it right away if it gave
        // up, so keep waiting for the lock as before.
        warn!(
            "another Agonso daemon is running for {}; waiting for it to stop",
            paths.home.display()
        );
        return tokio::task::spawn_blocking(move || {
            // SAFETY: as above; blocks until the other daemon exits.
            if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX) } == 0 {
                Ok(file)
            } else {
                Err(anyhow!("could not lock {}", path.display()))
            }
        })
        .await?;
    }
    let patience = if crate::launcher::is_successor() {
        SUCCESSOR_LOCK_WAIT
    } else {
        DUPLICATE_LOCK_WAIT
    };
    warn!(
        "another Agonso daemon is running for {}; waiting up to {}s for it to stop",
        paths.home.display(),
        patience.as_secs()
    );
    let deadline = tokio::time::Instant::now() + patience;
    while tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(250)).await;
        if try_lock(&file) {
            return Ok(file);
        }
    }
    bail!(
        "another Agonso daemon is already running for {}; not starting a second one",
        paths.home.display()
    )
}

/// If `control.json` names another live daemon (an old version without the
/// instance lock, e.g. started by a stale launchd job), ask it to shut down.
async fn stop_unlocked_daemon(paths: &Paths) {
    let Ok(Some(info)) = ControlInfo::read(paths) else {
        return;
    };
    let pid = info.pid as libc::pid_t;
    // SAFETY: signal 0 only checks that the process exists.
    let alive = pid > 0 && pid as u32 != std::process::id() && unsafe { libc::kill(pid, 0) } == 0;
    if !alive {
        return;
    }
    warn!(
        "another Agonso daemon (pid {pid}, version {}) runs for this home; asking it to stop",
        info.version
    );
    let client = crate::control::client::ControlClient::new(info);
    let _ = tokio::time::timeout(
        Duration::from_secs(5),
        client.post::<_, serde_json::Value>("/v1/shutdown", &serde_json::json!({})),
    )
    .await;
    for _ in 0..50 {
        // SAFETY: as above.
        if unsafe { libc::kill(pid, 0) } != 0 {
            info!("the other daemon stopped");
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    warn!("the other daemon (pid {pid}) is still running; other machines may see this one flap");
}

/// A daemon process holds this home's instance lock (it may still be starting
/// up, or waiting for a predecessor), so clients should wait for its control
/// API rather than start another one.
pub fn instance_running(paths: &Paths) -> bool {
    use std::os::fd::AsRawFd;
    let Ok(file) = std::fs::File::open(paths.home.join("daemon.lock")) else {
        return false;
    };
    // SAFETY: flock on a file descriptor we own; released when `file` drops.
    unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) != 0 }
}

/// Number of `agonso daemon` processes of this user (any version).
#[cfg(target_os = "linux")]
pub fn daemon_process_count() -> usize {
    crate::procs::processes()
        .values()
        .filter(|p| {
            p.args
                .first()
                .is_some_and(|a| a.ends_with("/agonso") || a == "agonso")
                && p.args.get(1).is_some_and(|a| a == "daemon")
        })
        .count()
}

/// Number of `agonso daemon` processes of this user (any version).
#[cfg(not(target_os = "linux"))]
pub fn daemon_process_count() -> usize {
    std::process::Command::new("/bin/ps")
        .args(["-x", "-o", "command="])
        .output()
        .map(|out| {
            String::from_utf8_lossy(&out.stdout)
                .lines()
                .filter(|l| {
                    let mut parts = l.split_whitespace();
                    parts
                        .next()
                        .is_some_and(|p| p.ends_with("/agonso") || p == "agonso")
                        && parts.next() == Some("daemon")
                })
                .count()
        })
        .unwrap_or(0)
}

/// Resolves on SIGTERM (launchd, `kill`), so mounts are cleaned up.
async fn terminated() {
    #[cfg(unix)]
    {
        if let Ok(mut signal) =
            tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        {
            signal.recv().await;
            return;
        }
    }
    std::future::pending::<()>().await
}

fn new_job_id() -> String {
    hex::encode(rand::random::<[u8; 6]>())
}

/// Settings the generic `ConfigPatch::other` may not change: renaming goes
/// through the circle log (`machine_name`), and the control port and token
/// file must stay where clients look for them. `confirm_on_screen` is only
/// changed by hand in `config.json`: no program may turn the question off.
const PROTECTED_SETTINGS: &[&str] = &["machine_name", "control_port", "confirm_on_screen"];

/// Which way to log in to this machine `request` would share, if any.
fn login_service(config: &Config, request: &ExposeRequest) -> Option<&'static str> {
    let local = crate::services::is_local_host(request.host.as_deref().unwrap_or("127.0.0.1"));
    // The keys of the machines that see a service called `ssh` are let in.
    if request.name == crate::ssh::SSH_SERVICE
        || local && (request.port == 22 || request.port == config.ssh_port)
    {
        Some("SSH (Remote Login)")
    } else if local
        && (request.name == desktop::SCREEN_SERVICE || request.port == desktop::VNC_PORT)
    {
        Some("the screen")
    } else {
        None
    }
}

/// Whether everyone `wanted` lets in is let in by `now` already.
fn covers(now: &Visibility, wanted: &Visibility) -> bool {
    match (now, wanted) {
        (Visibility::Circle, _) => true,
        (Visibility::Machines { .. }, Visibility::Circle) => false,
        (Visibility::Machines { ids: now }, Visibility::Machines { ids }) => {
            ids.iter().all(|id| now.contains(id))
        }
    }
}

fn check_exposable(config: &Config, host: &str, port: u16) -> Result<()> {
    let own = [config.control_port, config.proxy_port, config.models_port];
    crate::services::check_exposable(&own, host, port)
}

/// The settings in force and the stored ones after `patch`, or why it can't be
/// applied; `config` and `stored` themselves are not touched. Everything that
/// loosens must be in `confirmed`, when given.
fn patched(
    config: &Config,
    stored: &Config,
    renamed: Option<&str>,
    patch: &ConfigPatch,
    confirmed: Option<&[String]>,
) -> Result<(Config, Config)> {
    let (mut next, mut next_stored) = (config.clone(), stored.clone());
    if let Some(name) = renamed {
        ensure!(!name.is_empty(), "machine name cannot be empty");
        next.machine_name = name.to_string();
        next_stored.machine_name = name.to_string();
    }
    apply_patch(&mut next, patch)?;
    apply_patch(&mut next_stored, patch)?;
    if let Some(confirmed) = confirmed {
        ensure!(
            confirm::loosened_between(config, &next)
                .iter()
                .all(|change| confirmed.contains(change)),
            "the settings changed while this was being confirmed; nothing was changed, try again"
        );
    }
    Ok((next, next_stored))
}

/// Apply `patch` to `config` (everything but the machine's name, which
/// `patch_config` handles). Also used to see what a patch would change before
/// it is applied ([`confirm::loosened`]): one function, so the question on
/// screen and the change itself can't read a patch differently.
pub(super) fn apply_patch(config: &mut Config, patch: &ConfigPatch) -> Result<()> {
    let vscode_auto_before = config.vscode_extension_auto;
    let rendezvous_before = config.rendezvous_url.clone();
    if let Some(allow) = patch.allow_remote_agents {
        config.allow_remote_agents = allow;
    }
    if let Some(url) = &patch.rendezvous_url {
        config.rendezvous_url = url.clone();
    }
    if let Some(approvers) = &patch.remote_approvers {
        config.remote_approvers = approvers.clone();
    }
    if let Some(on) = patch.auto_forward_session_ports {
        config.auto_forward_session_ports = on;
    }
    if let Some(on) = patch.auto_expose_docker {
        config.auto_expose_docker = on;
    }
    if let Some(on) = patch.auto_mount_projects {
        config.auto_mount_projects = on;
    }
    if let Some(on) = patch.auto_share_screen {
        config.auto_share_screen = on;
    }
    if let Some(other) = &patch.other {
        *config = merge_settings(config, other)?;
    }
    if let Some(relay) = &patch.relay {
        crate::config::RelayChoice::parse(relay)?.apply(config);
    }
    if let Some(on) = patch.auto_share_models {
        config.auto_share_models = on;
    }
    if let Some(on) = patch.workshop_auto_approve {
        config.workshop_auto_approve = on;
    }
    if let Some(on) = patch.keep_awake {
        config.keep_awake = on;
    }
    if let Some(on) = patch.external_sessions {
        config.external_sessions = on;
    }
    if let Some(on) = patch.share_external_with_controller {
        config.share_external_with_controller = on;
    }
    if let Some(on) = patch.phones_answer_external {
        config.phones_answer_external = on;
    }
    if let Some(on) = patch.share_external_with_circle {
        config.share_external_with_circle = on;
    }
    if let Some(on) = patch.auto_share_ssh {
        config.auto_share_ssh = on;
    }
    if let Some(on) = patch.ssh_client_config {
        config.ssh_client_config = on;
    }
    if let Some(on) = patch.auto_share_session_folders {
        config.auto_share_session_folders = on;
    }
    if let Some(on) = patch.session_mcp {
        config.session_mcp = on;
    }
    if let Some(on) = patch.integrate_agents {
        config.integrate_agents = on;
    }
    if let Some(ids) = &patch.integrations_disabled {
        config.integrations_disabled = ids.clone();
    }
    if let Some(auto) = patch.vscode_extension_auto {
        config.vscode_extension_auto = Some(auto);
    }
    if config.vscode_extension_auto == Some(true) && vscode_auto_before != Some(true) {
        // Chosen now: a disconnect from before no longer applies.
        let id = crate::integrations::VSCODE_EXTENSION;
        config.integrations_disabled.retain(|d| d != id);
    }
    if let Some(auto) = patch.auto_update {
        config.auto_update = auto;
    }
    if let Some(channel) = &patch.update_channel {
        let channel = channel.trim().to_lowercase();
        ensure!(
            !channel.is_empty()
                && channel
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-'),
            "invalid update channel '{channel}'"
        );
        config.update_channel = channel;
    }
    // Pairing and usage reports are not sent in the clear (a server on this
    // machine, for development, is the exception).
    let rendezvous = config.rendezvous_url.trim();
    let local = [
        "http://127.0.0.1",
        "http://localhost",
        "ws://127.0.0.1",
        "ws://localhost",
    ]
    .iter()
    .any(|p| {
        rendezvous
            .strip_prefix(p)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with([':', '/']))
    });
    ensure!(
        config.rendezvous_url == rendezvous_before
            || rendezvous.is_empty()
            || rendezvous.starts_with("https://")
            || rendezvous.starts_with("wss://")
            || local,
        "the rendezvous address must start with https://"
    );
    Ok(())
}

/// `config` with `other`'s keys replaced, checked against `Config`'s types.
fn merge_settings(
    config: &Config,
    other: &serde_json::Map<String, serde_json::Value>,
) -> Result<Config> {
    let serde_json::Value::Object(mut map) = serde_json::to_value(config)? else {
        bail!("configuration is not an object");
    };
    for (key, value) in other {
        let key = key.replace('-', "_");
        ensure!(
            !PROTECTED_SETTINGS.contains(&key.as_str()),
            "'{key}' can't be changed this way"
        );
        ensure!(map.contains_key(&key), "unknown setting '{key}'");
        map.insert(key, value.clone());
    }
    serde_json::from_value(serde_json::Value::Object(map))
        .map_err(|err| anyhow!("invalid setting: {err}"))
}

/// The name a joining machine gets: its own, made distinct from the members'
/// names and slugs (`Mac`, `Mac 2`, …), because machines are addressed by them.
fn distinct_name(state: &crate::circle::CircleState, id: &MachineId, wanted: &str) -> String {
    let base = crate::net::sanitize::clean_line(wanted, crate::net::sanitize::MAX_NAME - 4);
    let base = if base.is_empty() {
        "machine".to_string()
    } else {
        base
    };
    let taken = |name: &str| {
        let slug = slugify(name);
        state
            .members
            .values()
            .any(|m| m.id != *id && (m.name == name || slugify(&m.name) == slug))
    };
    if !taken(&base) {
        return base;
    }
    (2..)
        .map(|n| format!("{base} {n}"))
        .find(|name| !taken(name))
        .expect("an unbounded range")
}

#[cfg(test)]
mod settings_tests {
    use super::*;

    #[test]
    fn relay_patch_is_applied_and_asked_about() {
        let patch = |v: &str| ConfigPatch {
            relay: Some(v.into()),
            ..ConfigPatch::default()
        };
        let mut config = Config::default();
        apply_patch(&mut config, &patch("relay.example.com")).unwrap();
        assert_eq!(
            config.relay_url.as_deref(),
            Some("https://relay.example.com")
        );
        // Another relay carries this machine's connections: asked on screen.
        let asked = loosened(&patch("relay.example.org"), Some(&config)).unwrap();
        assert!(
            asked
                .iter()
                .any(|c| c.contains("relayed by") && c.contains("relay.example.org"))
        );
        // A bad address changes nothing.
        let before = config.clone();
        assert!(apply_patch(&mut config, &patch("ftp://relay.example.com")).is_err());
        assert_eq!(config.relay_url, before.relay_url);
        apply_patch(&mut config, &patch("off")).unwrap();
        assert!(config.disable_relay);
    }

    #[test]
    fn own_ports_are_not_services() {
        let config = Config::default();
        assert!(check_exposable(&config, "127.0.0.1", 3000).is_ok());
        assert!(check_exposable(&config, "192.168.1.20", 7770).is_ok());
        assert!(check_exposable(&config, "127.0.0.1", config.control_port).is_err());
        assert!(check_exposable(&config, "localhost", config.proxy_port).is_err());
        assert!(check_exposable(&config, "[::1]", config.models_port).is_err());
        assert!(check_exposable(&config, "169.254.169.254", 80).is_err());
        // An IPv4 address written as IPv6 is the same address.
        assert!(check_exposable(&config, "::ffff:127.0.0.1", config.control_port).is_err());
        assert!(check_exposable(&config, "[::ffff:0.0.0.0]", config.proxy_port).is_err());
        assert!(check_exposable(&config, "::ffff:169.254.169.254", 80).is_err());
        let patch = serde_json::json!({"confirm_on_screen": false});
        assert!(merge_settings(&config, patch.as_object().unwrap()).is_err());
    }

    #[test]
    fn logins_are_recognized_however_they_are_exposed() {
        let config = Config {
            ssh_port: 2222,
            ..Config::default()
        };
        let request = |name: &str, host: Option<&str>, port| ExposeRequest {
            name: name.into(),
            port,
            host: host.map(Into::into),
            protocol: None,
            description: None,
            allow: Vec::new(),
        };
        for r in [
            request("ssh", None, 9999),
            request("web", None, 22),
            request("web", Some("localhost"), 2222),
            request("web", Some("[::1]"), 5900),
            request("web", Some("::ffff:127.0.0.1"), 5900),
            request("screen", None, 5901),
        ] {
            assert!(login_service(&config, &r).is_some(), "{r:?}");
        }
        for r in [
            request("web", None, 3000),
            request("nas", Some("192.168.1.20"), 22),
        ] {
            assert!(login_service(&config, &r).is_none(), "{r:?}");
        }

        let (a, b) = (
            iroh::SecretKey::generate().public(),
            iroh::SecretKey::generate().public(),
        );
        let only = |ids: &[MachineId]| Visibility::Machines { ids: ids.to_vec() };
        assert!(covers(&Visibility::Circle, &only(&[a])));
        assert!(covers(&only(&[a, b]), &only(&[a])));
        assert!(!covers(&only(&[a]), &only(&[a, b])));
        assert!(!covers(&only(&[a]), &Visibility::Circle));
    }

    #[test]
    fn a_patch_applies_as_a_whole_and_only_as_confirmed() {
        let config = Config {
            allow_remote_agents: false,
            auto_share_ssh: false,
            ..Config::default()
        };
        let patch = |json| serde_json::from_value::<ConfigPatch>(json).unwrap();
        let opening = patch(serde_json::json!({ "allow_remote_agents": true }));
        let yes = loosened(&opening, Some(&config)).unwrap();
        assert_eq!(yes.len(), 1);

        // A later field that is refused takes the earlier ones with it.
        let broken = patch(serde_json::json!({
            "allow_remote_agents": true, "other": { "no_such_setting": 1 }
        }));
        assert!(patched(&config, &config, None, &broken, None).is_err());
        assert!(patched(&config, &config, Some(""), &opening, None).is_err());

        let (next, stored) = patched(&config, &config, None, &opening, Some(&yes)).unwrap();
        assert!(next.allow_remote_agents && stored.allow_remote_agents);
        // Not what was agreed to.
        assert!(patched(&config, &config, None, &opening, Some(&[])).is_err());
        let more = patch(serde_json::json!({
            "allow_remote_agents": true, "auto_share_ssh": true
        }));
        assert!(patched(&config, &config, None, &more, Some(&yes)).is_err());
        // Tightening needs no one.
        let closing = patch(serde_json::json!({ "allow_remote_agents": false }));
        assert!(patched(&next, &next, None, &closing, Some(&[])).is_ok());
    }

    #[test]
    fn merges_known_settings_and_rejects_others() {
        let config = Config::default();
        let mut other = serde_json::Map::new();
        other.insert("ssh-port".into(), serde_json::json!(2222));
        other.insert("auto_share_models".into(), serde_json::json!(false));
        let merged = merge_settings(&config, &other).unwrap();
        assert_eq!(merged.ssh_port, 2222);
        assert!(!merged.auto_share_models);

        let bad = |key: &str, value: serde_json::Value| {
            let mut other = serde_json::Map::new();
            other.insert(key.into(), value);
            merge_settings(&config, &other).is_err()
        };
        assert!(bad("no_such_setting", serde_json::json!(1)));
        assert!(bad("ssh_port", serde_json::json!("twenty-two")));
        assert!(bad("machine_name", serde_json::json!("x")));
    }

    #[test]
    fn vscode_extension_choice_is_three_way() {
        let config = Config::default();
        assert_eq!(config.vscode_extension_auto, None, "not decided yet");
        let json = serde_json::to_value(&config).unwrap();
        assert!(json["vscode_extension_auto"].is_null());
        // Configs from before 0.6.7 have no key: not decided.
        let old: Config = serde_json::from_value(serde_json::json!({})).unwrap();
        assert_eq!(old.vscode_extension_auto, None);

        let set = |value: serde_json::Value, base: &Config| {
            let mut other = serde_json::Map::new();
            other.insert("vscode-extension-auto".into(), value);
            merge_settings(base, &other).unwrap().vscode_extension_auto
        };
        assert_eq!(set(serde_json::json!(true), &config), Some(true));
        assert_eq!(set(serde_json::json!(false), &config), Some(false));
        let decided = Config {
            vscode_extension_auto: Some(true),
            ..Config::default()
        };
        assert_eq!(set(serde_json::Value::Null, &decided), None);

        let patch: ConfigPatch =
            serde_json::from_value(serde_json::json!({"vscode_extension_auto": false})).unwrap();
        assert_eq!(patch.vscode_extension_auto, Some(false));
    }
}
