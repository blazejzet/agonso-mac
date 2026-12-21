//! Things Agonso keeps in sync by itself, so nobody has to expose or
//! forward ports by hand:
//!
//! * **Session ports** — dev servers an agent session starts (any port its
//!   process tree listens on) are exposed as `port-<n>` services, only to the
//!   machine that started the session.
//! * **Auto forwards** — on that machine, those services appear on
//!   `127.0.0.1:<same port>` (another port if it is taken) and disappear
//!   when the dev server stops.
//! * **Docker** — with `auto_expose_docker`, running containers' published
//!   ports are exposed to the circle.
//! * **Session folders** — a session started from another machine shares its
//!   folder with that machine (`auto_share_session_folders`).
//! * **Mounts** — projects shared with this machine are mounted
//!   (`auto_mount_projects`), except ones the user unmounted.
//! * **Screen** — with macOS Screen Sharing on, the screen is shared with the
//!   circle (`auto_share_screen`), so "Open Screen" just works.
//! * **Models** — model servers running here are shared with the circle
//!   (`auto_share_models`), except ones the user stopped sharing.
//! * **SSH** — with Remote Login on, SSH is shared and keys are exchanged
//!   (`auto_share_ssh`, `ssh_client_config`; see `ssh_ext`).
//! * **Sleep** — on AC power and with other machines in the circle, the Mac
//!   doesn't sleep when idle (`keep_awake`; see [`crate::power`]).

use std::{
    collections::{BTreeSet, HashMap},
    net::SocketAddr,
    sync::Arc,
    time::{Duration, Instant},
};

use tracing::{debug, info, warn};

use super::Daemon;
use crate::{
    MachineId,
    services::{
        ServiceInfo, ServiceProvider, Visibility, docker::DockerProvider, forward::ForwardSpec,
        ports,
    },
};

/// Provider id of services created for session ports.
pub const SESSION_PROVIDER: &str = "session";
/// Provider id of automatically exposed Docker containers.
pub const DOCKER_AUTO_PROVIDER: &str = "docker-auto";

const TICK: Duration = Duration::from_secs(3);
const DOCKER_EVERY: Duration = Duration::from_secs(15);

/// State the automation loop keeps between ticks.
#[derive(Default)]
pub(super) struct AutomationState {
    /// What a local address answered: `http`, `https` or `tcp` (probed once).
    http: HashMap<SocketAddr, &'static str>,
    last_docker: Option<Instant>,
    /// Last automatic mount attempt per `machine/project` (retry backoff).
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    mount_attempts: HashMap<String, Instant>,
}

/// Wait this long before retrying a failed automatic mount.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
const MOUNT_RETRY: Duration = Duration::from_secs(60);

impl Daemon {
    pub(super) async fn automation_loop(self: Arc<Self>) {
        // Session services don't survive a restart (their sessions didn't).
        if let Err(err) = self.services.sync_provider(SESSION_PROVIDER, Vec::new()) {
            warn!("could not reset session services: {err:#}");
        }
        let mut state = AutomationState::default();
        loop {
            self.drop_non_members().await;
            self.sync_session_ports(&mut state).await;
            self.sync_session_folders();
            self.sync_auto_forwards().await;
            #[cfg(target_os = "macos")]
            self.sync_auto_mounts(&mut state).await;
            if state
                .last_docker
                .is_none_or(|at| at.elapsed() >= DOCKER_EVERY)
            {
                state.last_docker = Some(Instant::now());
                self.sync_docker().await;
                self.sync_screen().await;
                self.sync_ssh().await;
                self.sync_models().await;
                self.sync_power();
                self.external_track_own().await;
            }
            tokio::time::sleep(TICK).await;
        }
    }

    /// Hold or release the idle-sleep assertion (`keep_awake`).
    pub(super) fn sync_power(&self) {
        let others = self.member_ids().iter().any(|id| *id != self.id());
        let wanted = self.config().keep_awake && others && crate::power::on_ac_power();
        let mut slot = self.sleep_blocker.lock().unwrap();
        match (wanted, slot.is_some()) {
            (true, false) => match crate::power::SleepBlocker::new() {
                Ok(blocker) => {
                    info!("keeping this Mac awake while it is on AC power (keep_awake)");
                    *slot = Some(blocker);
                }
                Err(err) => warn!("could not keep this Mac awake: {err:#}"),
            },
            (false, true) => {
                info!("letting this Mac sleep again");
                *slot = None;
            }
            _ => {}
        }
    }

    /// Find ports the sessions' processes listen on; expose them to the
    /// machine that started each session.
    async fn sync_session_ports(&self, state: &mut AutomationState) {
        let sessions: Vec<_> = self
            .sessions
            .running_processes()
            .into_iter()
            .filter(|s| s.runtime == "native")
            .collect();
        if sessions.is_empty() {
            let _ = self.services.sync_provider(SESSION_PROVIDER, Vec::new());
            return;
        }
        let roots: Vec<u32> = sessions.iter().map(|s| s.pid).collect();
        let trees = tokio::task::spawn_blocking(move || {
            let listeners = ports::listening();
            let parents = ports::process_parents();
            ports::ports_of_trees(&roots, &parents, &listeners)
        })
        .await
        .unwrap_or_default();

        let me = self.id();
        let mut services = Vec::new();
        for session in &sessions {
            let found = trees.get(&session.pid).cloned().unwrap_or_default();
            self.sessions
                .set_ports(&session.id, found.keys().copied().collect());
            if session.started_by == me {
                continue; // already local
            }
            let folder = std::path::Path::new(&session.cwd)
                .file_name()
                .map(|f| f.to_string_lossy().to_string())
                .unwrap_or_default();
            for (port, addr) in found {
                let protocol = match state.http.get(&addr) {
                    Some(known) => *known,
                    None => {
                        let probed = if ports::speaks_http(addr).await {
                            "http"
                        } else if crate::services::tls::speaks_tls(addr).await {
                            "https"
                        } else {
                            "tcp"
                        };
                        state.http.insert(addr, probed);
                        probed
                    }
                };
                services.push(ServiceInfo {
                    name: format!("port-{port}"),
                    host: addr.ip().to_string(),
                    port,
                    visibility: Visibility::Machines {
                        ids: vec![session.started_by],
                    },
                    provider: SESSION_PROVIDER.into(),
                    protocol: protocol.into(),
                    description: Some(format!(
                        "{} session in {folder} ({})",
                        session.adapter_name, session.id
                    )),
                });
            }
        }
        // Forget probes of ports that are gone.
        let live: BTreeSet<SocketAddr> = trees.values().flat_map(|p| p.values().copied()).collect();
        state.http.retain(|addr, _| live.contains(addr));
        let audience: BTreeSet<MachineId> = sessions
            .iter()
            .map(|s| s.started_by)
            .filter(|m| *m != me)
            .collect();
        match self.services.sync_provider(SESSION_PROVIDER, services) {
            Ok(true) => {
                debug!("session ports changed");
                // Tell those machines to look now instead of at their next poll.
                for machine in audience {
                    let node = self.node.clone();
                    tokio::spawn(async move {
                        let _ = node.request(machine, &crate::net::Request::Changed).await;
                    });
                }
            }
            Ok(false) => {}
            Err(err) => warn!("could not update session ports: {err:#}"),
        }
    }

    /// Ports another machine's dev server must not take over on this Mac just
    /// because they happen to be free: system ports, Agonso's own, the ports
    /// of services this machine shares, and the usual local model servers and
    /// databases. A program here that expects its own server behind such a
    /// port would silently talk to the other machine instead.
    fn port_is_spoken_for(&self, port: u16) -> bool {
        const WELL_KNOWN: [u16; 9] = [1234, 3306, 5432, 5900, 6379, 8000, 11434, 27017, 1337];
        let config = self.config();
        port < 1024
            || WELL_KNOWN.contains(&port)
            || [config.control_port, config.proxy_port, config.models_port].contains(&port)
            || self.services.list().iter().any(|s| s.port == port)
    }

    /// Keep local forwards for remote session ports meant for this machine.
    async fn sync_auto_forwards(&self) {
        let enabled = self.config().auto_forward_session_ports;
        let mut wanted: Vec<(MachineId, String, u16)> = Vec::new();
        if enabled {
            let me = self.id();
            let peers = self.peers.read().unwrap();
            for (id, view) in peers.iter() {
                if !self.is_member(id) {
                    continue;
                }
                if let Some(status) = &view.status {
                    self.started_remote
                        .keep(*id, status.sessions.iter().map(|s| s.id.as_str()));
                    for service in &status.services {
                        // Only what this feature is for: a port opened by a session
                        // that this machine started there. Anything else a machine
                        // labels "session" is not forwarded by itself. That this
                        // machine started the session is not taken from the other
                        // machine's word: this machine remembers what it started.
                        let of_my_session = status.sessions.iter().any(|s| {
                            s.started_by == me
                                && s.ports.contains(&service.port)
                                && self.started_remote.knows(*id, &s.id)
                        });
                        if service.provider == SESSION_PROVIDER
                            && service.name == format!("port-{}", service.port)
                            && of_my_session
                        {
                            wanted.push((*id, service.name.clone(), service.port));
                        }
                    }
                }
            }
        }
        let current: Vec<ForwardSpec> = self
            .forwards
            .list()
            .await
            .into_iter()
            .filter(|f| f.auto)
            .collect();
        for spec in &current {
            if !wanted
                .iter()
                .any(|(m, s, _)| *m == spec.machine && *s == spec.service)
            {
                let _ = self.forwards.stop(spec.local_port).await;
                info!(
                    "dev server {} on {} stopped; closed 127.0.0.1:{}",
                    spec.service,
                    self.machine_name(&spec.machine),
                    spec.local_port
                );
            }
        }
        for (machine, service, port) in wanted {
            if current
                .iter()
                .any(|f| f.machine == machine && f.service == service)
            {
                continue;
            }
            // Same port as on the other machine when it's free here, unless
            // programs on this Mac expect something of their own behind it.
            let mut started = None;
            let same = if self.port_is_spoken_for(port) {
                0
            } else {
                port
            };
            for local_port in [same, 0] {
                let spec = ForwardSpec {
                    machine,
                    service: service.clone(),
                    local_port,
                    auto: true,
                };
                if let Ok(spec) = self.forwards.start(spec).await {
                    started = Some(spec);
                    break;
                }
            }
            match started {
                Some(spec) => info!(
                    "dev server {service} on {} is at 127.0.0.1:{}",
                    self.machine_name(&machine),
                    spec.local_port
                ),
                None => warn!(
                    "could not forward {service} from {}",
                    self.machine_name(&machine)
                ),
            }
        }
    }

    /// Share the folders of sessions started from other machines with those
    /// machines; stop sharing when the sessions are gone.
    fn sync_session_folders(&self) {
        let me = self.id();
        let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
        let mut wanted: HashMap<String, BTreeSet<MachineId>> = HashMap::new();
        if self.config().auto_share_session_folders {
            for session in self.sessions.list() {
                if session.started_by == me || session.runtime != "native" {
                    continue;
                }
                let Ok(path) = crate::projects::canonical(std::path::Path::new(&session.cwd))
                else {
                    continue;
                };
                if Some(&path) == home.as_ref() || path == std::path::Path::new("/") {
                    continue; // never share a whole home folder automatically
                }
                wanted
                    .entry(path.to_string_lossy().into())
                    .or_default()
                    .insert(session.started_by);
            }
        }
        let mut audience = BTreeSet::new();
        for project in self.projects.list() {
            if !project.auto {
                continue;
            }
            match wanted.remove(&project.path) {
                None => {
                    let _ = self.projects.unshare(&project.name);
                    debug!("stopped sharing session folder {}", project.path);
                }
                Some(machines) => {
                    let ids: Vec<MachineId> = machines.into_iter().collect();
                    if project.visibility != (Visibility::Machines { ids: ids.clone() }) {
                        audience.extend(ids.iter().copied());
                        let _ = self.projects.update(&project.name, |p| {
                            p.visibility = Visibility::Machines { ids };
                        });
                    }
                }
            }
        }
        for (path, machines) in wanted {
            // A folder the user shared (or moved) already: leave it alone.
            if self.projects.by_path(std::path::Path::new(&path)).is_some() {
                continue;
            }
            let whole = crate::projects::canonical(std::path::Path::new(&path));
            if let Err(err) = whole.and_then(|p| self.check_shareable(&p)) {
                debug!("not sharing session folder {path}: {err:#}");
                continue;
            }
            let ids: Vec<MachineId> = machines.into_iter().collect();
            let name = self
                .projects
                .free_name(&crate::projects::default_name(std::path::Path::new(&path)));
            let shared = self.projects.share(crate::projects::ProjectInfo {
                name,
                path: path.clone(),
                visibility: Visibility::Machines { ids: ids.clone() },
                read_only: false,
                description: Some("Folder of an agent session started from there".into()),
                origin: None,
                moved_to: None,
                auto: true,
            });
            match shared {
                Ok(project) => {
                    info!("sharing session folder {} as '{}'", path, project.name);
                    audience.extend(ids);
                }
                Err(err) => debug!("not sharing session folder {path}: {err:#}"),
            }
        }
        for machine in audience {
            let node = self.node.clone();
            tokio::spawn(async move {
                let _ = node.request(machine, &crate::net::Request::Changed).await;
            });
        }
    }

    /// Mount what other machines share with this one; unmount automatic
    /// mounts whose project went away.
    #[cfg(target_os = "macos")]
    async fn sync_auto_mounts(&self, state: &mut AutomationState) {
        // With automatic mounting off, the ones made earlier still go away
        // with their projects.
        let enabled = self.config().auto_mount_projects;
        let offered: Vec<(MachineId, String)> = {
            let peers = self.peers.read().unwrap();
            peers
                .iter()
                .filter(|(id, _)| self.is_member(id))
                .filter_map(|(id, view)| Some((*id, view.status.as_ref()?)))
                .flat_map(|(id, status)| status.projects.iter().map(move |p| (id, p.name.clone())))
                .collect()
        };
        let known: Vec<MachineId> = self
            .peers
            .read()
            .unwrap()
            .iter()
            .filter(|(_, v)| v.status.is_some())
            .map(|(id, _)| *id)
            .collect();
        let mounted = self.mounts.list().await;
        // Gone from a machine we hear from: unmount (automatic mounts only).
        for spec in &mounted {
            let still = offered
                .iter()
                .any(|(m, p)| *m == spec.machine && *p == spec.project);
            if spec.auto && !still && known.contains(&spec.machine) {
                match self.mounts.unmount(&spec.machine, &spec.project).await {
                    Ok(_) => info!("unmounted {} (no longer shared)", spec.mount_point),
                    Err(err) => debug!("could not unmount {}: {err:#}", spec.mount_point),
                }
            }
        }
        if !enabled {
            return;
        }
        for (machine, project) in offered {
            let key = format!("{machine}/{project}");
            let is_mounted = mounted
                .iter()
                .any(|s| s.machine == machine && s.project == project);
            let recently_tried = state
                .mount_attempts
                .get(&key)
                .is_some_and(|at| at.elapsed() < MOUNT_RETRY);
            if is_mounted || recently_tried || self.mounts.is_excluded(&key) {
                continue;
            }
            state.mount_attempts.insert(key, Instant::now());
            match self.mount_project_id(machine, &project, true).await {
                Ok(view) => info!(
                    "mounted {project} from {} at {}",
                    view.machine.name, view.path
                ),
                Err(err) => warn!(
                    "could not mount {project} from {}: {err:#}",
                    self.machine_name(&machine)
                ),
            }
        }
    }

    /// Share the screen whenever macOS Screen Sharing is on (if enabled).
    async fn sync_screen(&self) {
        if !self.config().auto_share_screen {
            return self.withdraw_screen();
        }
        if self.services.get(super::desktop::SCREEN_SERVICE).is_some() {
            return;
        }
        if self.desktop_status().await.screen_sharing_enabled {
            match self.share_screen_service() {
                Ok(()) => info!("sharing this Mac's screen with the circle (Screen Sharing is on)"),
                Err(err) => debug!("could not share the screen: {err:#}"),
            }
        }
    }

    /// Expose running containers to the circle when enabled.
    async fn sync_docker(&self) {
        if !self.config().auto_expose_docker {
            let _ = self
                .services
                .sync_provider(DOCKER_AUTO_PROVIDER, Vec::new());
            return;
        }
        let found = tokio::task::spawn_blocking(|| {
            let engine = crate::util::find_container_engine("docker");
            DockerProvider::new(engine).discover().unwrap_or_default()
        })
        .await
        .unwrap_or_default();
        let manual: Vec<String> = self
            .services
            .list()
            .into_iter()
            .filter(|s| s.provider != DOCKER_AUTO_PROVIDER)
            .map(|s| s.name)
            .collect();
        let services = found
            .into_iter()
            .filter(|s| !manual.contains(&s.name))
            .map(|s| ServiceInfo {
                visibility: Visibility::Circle,
                provider: DOCKER_AUTO_PROVIDER.into(),
                ..s
            })
            .collect();
        if let Err(err) = self.services.sync_provider(DOCKER_AUTO_PROVIDER, services) {
            warn!("could not update Docker services: {err:#}");
        }
    }
}

/// The sessions this machine started on other machines, kept across restarts.
/// Only their ports are forwarded here by themselves: a machine that merely
/// says "you started this" gets nothing opened on this machine's localhost.
pub(super) struct StartedRemote {
    path: std::path::PathBuf,
    sessions: std::sync::Mutex<std::collections::BTreeSet<(MachineId, String)>>,
    /// Daemons before 0.6.16 kept no such list. The first time, sessions that
    /// are already running are taken on the other machines' word for a moment,
    /// so that an update does not close the forwards of work in progress.
    learn_until: Option<std::time::Instant>,
}

impl StartedRemote {
    pub(super) fn load(home: &std::path::Path) -> Self {
        let path = home.join("started-sessions.json");
        let stored = crate::util::read_json::<Vec<(MachineId, String)>>(&path).unwrap_or_default();
        Self {
            learn_until: stored
                .is_none()
                .then(|| std::time::Instant::now() + std::time::Duration::from_secs(120)),
            sessions: std::sync::Mutex::new(stored.unwrap_or_default().into_iter().collect()),
            path,
        }
    }

    pub(super) fn add(&self, machine: MachineId, session: &str) {
        let mut sessions = self.sessions.lock().unwrap();
        if sessions.insert((machine, session.to_string())) {
            self.save(&sessions);
        }
    }

    fn knows(&self, machine: MachineId, session: &str) -> bool {
        if self
            .sessions
            .lock()
            .unwrap()
            .contains(&(machine, session.to_string()))
        {
            return true;
        }
        if self
            .learn_until
            .is_some_and(|until| std::time::Instant::now() < until)
        {
            self.add(machine, session);
            return true;
        }
        false
    }

    /// Forget the sessions of `machine` that it no longer lists.
    fn keep<'a>(&self, machine: MachineId, listed: impl Iterator<Item = &'a str>) {
        let listed: std::collections::BTreeSet<&str> = listed.collect();
        let mut sessions = self.sessions.lock().unwrap();
        let before = sessions.len();
        sessions.retain(|(m, id)| *m != machine || listed.contains(id.as_str()));
        if sessions.len() != before {
            self.save(&sessions);
        }
    }

    fn save(&self, sessions: &std::collections::BTreeSet<(MachineId, String)>) {
        let list: Vec<&(MachineId, String)> = sessions.iter().collect();
        if let Ok(bytes) = serde_json::to_vec(&list)
            && let Err(err) = crate::util::write_private_atomic(&self.path, &bytes)
        {
            tracing::warn!("saving the list of started sessions: {err:#}");
        }
    }
}
