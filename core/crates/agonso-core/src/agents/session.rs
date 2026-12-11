//! PTY-backed agent sessions owned by the daemon.

use std::{
    collections::{BTreeMap, VecDeque},
    io::{Read, Write},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

use anyhow::{Context, Result, anyhow, bail};
use bytes::Bytes;
use portable_pty::{ChildKiller, MasterPty, PtySize, native_pty_system};
use tokio::sync::{broadcast, mpsc};
use tracing::info;

use super::{
    AdapterInfo, AdapterRegistry, AgentAdapter, Launch, RuntimeRegistry, SessionInfo,
    SessionStatus, StartAgent,
    attach::{AttachHandle, ClientMsg, ServerMsg},
};
use crate::{MachineId, util::now_secs};

/// Bytes of output kept for viewers who attach later.
const SCROLLBACK_BYTES: usize = 512 * 1024;
/// Output must have paused this long before we look for a prompt.
const ATTENTION_QUIET: std::time::Duration = std::time::Duration::from_millis(1200);
/// How much of the scrollback the detector reads.
const ATTENTION_TAIL_BYTES: usize = 6 * 1024;
/// Pause between typed text and the Enter that sends it (see
/// [`SessionManager::input`]).
const ENTER_DELAY: std::time::Duration = std::time::Duration::from_millis(250);
/// Finished sessions are kept visible this long.
const KEEP_EXITED_SECS: u64 = 3600;

struct Scrollback {
    data: VecDeque<u8>,
    exit: Option<Option<i32>>,
}

struct Session {
    info: Mutex<SessionInfo>,
    writer: Mutex<Box<dyn Write + Send>>,
    master: Mutex<Box<dyn MasterPty + Send>>,
    killer: Mutex<Box<dyn ChildKiller + Send + Sync>>,
    scrollback: Mutex<Scrollback>,
    events: broadcast::Sender<ServerMsg>,
    viewers: AtomicUsize,
    exited_at: Mutex<Option<u64>>,
    /// When output was last produced (for "waiting for you" detection).
    last_output: Mutex<Option<(std::time::Instant, u64)>>,
    /// Adapter-specific attention patterns.
    attention_patterns: Vec<regex::Regex>,
    /// The agent's own attention detector runs before the generic one.
    adapter: Arc<dyn AgentAdapter>,
    /// Process id of the agent (the PTY child).
    pid: Option<u32>,
    /// Ports the session's processes listen on (set by the port watcher).
    ports: Mutex<Vec<u16>>,
    /// The terminal as rendered (for peeks and prompt detection).
    screen: Mutex<super::screen::Screen>,
}

impl Session {
    fn info(&self) -> SessionInfo {
        let mut info = self.info.lock().unwrap().clone();
        info.viewers = self.viewers.load(Ordering::Relaxed);
        info.ports = self.ports.lock().unwrap().clone();
        let last_output = *self.last_output.lock().unwrap();
        info.last_output_at = last_output.map(|(_, ts)| ts);
        if info.status == SessionStatus::Running {
            let quiet = last_output.is_some_and(|(at, _)| at.elapsed() >= ATTENTION_QUIET);
            if quiet {
                info.attention = self.detect_attention();
            }
        }
        info
    }

    /// Run the attention detector over what the terminal shows.
    fn detect_attention(&self) -> Option<super::attention::Attention> {
        let text = self.screen.lock().unwrap().visible();
        let start = text.len().saturating_sub(ATTENTION_TAIL_BYTES);
        let start = (start..text.len())
            .find(|i| text.is_char_boundary(*i))
            .unwrap_or(text.len());
        let tail = &text[start..];
        self.adapter
            .detect_attention(tail)
            .or_else(|| super::attention::detect(tail, &self.attention_patterns))
    }

    fn write_input(&self, data: &[u8]) -> Result<()> {
        let mut writer = self.writer.lock().unwrap();
        writer.write_all(data)?;
        writer.flush()?;
        Ok(())
    }

    fn resize(&self, cols: u16, rows: u16) {
        let cols = cols.min(super::screen::MAX_COLS);
        let rows = rows.min(super::screen::MAX_ROWS);
        self.screen.lock().unwrap().resize(rows, cols);
        let _ = self.master.lock().unwrap().resize(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        });
    }
}

/// All agent sessions on this machine.
pub struct SessionManager {
    adapters: AdapterRegistry,
    runtimes: RuntimeRegistry,
    sessions: Mutex<BTreeMap<String, Arc<Session>>>,
    /// The Agonso MCP server given to native sessions (None: don't).
    mcp: Mutex<Option<super::McpServer>>,
    /// Credentials for sandboxed sessions: name → agent ids (empty: all).
    credentials: Mutex<BTreeMap<String, Vec<String>>>,
}

impl SessionManager {
    pub fn new(adapters: AdapterRegistry, runtimes: RuntimeRegistry) -> Self {
        Self {
            adapters,
            runtimes,
            sessions: Mutex::new(BTreeMap::new()),
            mcp: Mutex::new(None),
            credentials: Mutex::new(BTreeMap::new()),
        }
    }

    /// Which Keychain credentials sandboxed sessions get (names only).
    pub fn set_credentials(&self, credentials: BTreeMap<String, Vec<String>>) {
        *self.credentials.lock().unwrap() = credentials;
    }

    /// Give new native sessions the Agonso MCP server (or stop doing so).
    pub fn set_mcp(&self, server: Option<super::McpServer>) {
        *self.mcp.lock().unwrap() = server;
    }

    pub fn adapters(&self) -> Vec<AdapterInfo> {
        self.adapters.detect(&self.runtimes)
    }

    pub fn runtime_ids(&self) -> Vec<&'static str> {
        self.runtimes.ids()
    }

    /// Sessions whose process is still running (cheap; no attention detection).
    pub fn running_count(&self) -> usize {
        self.sessions
            .lock()
            .unwrap()
            .values()
            .filter(|s| s.exited_at.lock().unwrap().is_none())
            .count()
    }

    pub fn list(&self) -> Vec<SessionInfo> {
        let mut sessions = self.sessions.lock().unwrap();
        let now = now_secs();
        sessions.retain(|_, s| {
            s.exited_at
                .lock()
                .unwrap()
                .is_none_or(|t| now - t < KEEP_EXITED_SECS)
        });
        sessions.values().map(|s| s.info()).collect()
    }

    /// Spawn a new session in a PTY.
    pub fn start(&self, request: &StartAgent, started_by: MachineId) -> Result<SessionInfo> {
        let adapter = self
            .adapters
            .get(&request.adapter)
            .ok_or_else(|| anyhow!("unknown agent '{}'", request.adapter))?;
        let runtime_id = request
            .runtime
            .clone()
            .unwrap_or_else(|| "native".to_string());
        let runtime = self
            .runtimes
            .get(&runtime_id)
            .ok_or_else(|| anyhow!("unknown runtime '{runtime_id}'"))?;
        if !runtime.available() {
            bail!("the {runtime_id} runtime is not available on this machine");
        }
        let cwd = resolve_cwd(request.cwd.as_deref())?;
        let mut args = adapter.default_args();
        // The MCP server path is only valid on this Mac, not in containers.
        let mcp = match self.mcp.lock().unwrap().clone() {
            Some(server) if runtime_id == "native" => adapter.mcp_launch(&server),
            _ => Default::default(),
        };
        args.extend(mcp.args);
        args.extend(request.args.iter().cloned());
        if let Some(prompt) = request.prompt.as_deref().filter(|p| !p.trim().is_empty()) {
            args.extend(adapter.prompt_args(prompt));
        }
        args.extend(mcp.trailing_args);
        let env = mcp.env;
        let secrets = if runtime_id == "native" {
            Vec::new()
        } else {
            let configured = self.credentials.lock().unwrap().clone();
            crate::credentials::values_for(&configured, adapter.id())
        };
        let launch = Launch {
            adapter: adapter.as_ref(),
            program: self.adapters.program_for(adapter.as_ref()),
            args,
            cwd: cwd.clone(),
            env,
            secrets,
        };
        let command = runtime.command(&launch)?;

        let pair = native_pty_system()
            .openpty(PtySize {
                rows: request.rows.clamp(5, super::screen::MAX_ROWS),
                cols: request.cols.clamp(20, super::screen::MAX_COLS),
                pixel_width: 0,
                pixel_height: 0,
            })
            .map_err(|e| anyhow!("opening pty: {e}"))?;
        let mut child = pair
            .slave
            .spawn_command(command)
            .map_err(|e| anyhow!("starting {}: {e}", adapter.name()))?;
        drop(pair.slave);
        let reader = pair
            .master
            .try_clone_reader()
            .map_err(|e| anyhow!("pty reader: {e}"))?;
        let writer = pair
            .master
            .take_writer()
            .map_err(|e| anyhow!("pty writer: {e}"))?;
        let killer = child.clone_killer();
        let pid = child.process_id();

        let id = new_session_id();
        let folder = cwd
            .file_name()
            .map(|f| f.to_string_lossy().to_string())
            .unwrap_or_else(|| "~".into());
        let info = SessionInfo {
            id: id.clone(),
            adapter: adapter.id().to_string(),
            adapter_name: adapter.name().to_string(),
            runtime: runtime_id,
            cwd: cwd.display().to_string(),
            title: format!("{} · {folder}", adapter.name()),
            started_at: now_secs(),
            started_by,
            status: SessionStatus::Running,
            viewers: 0,
            attention: None,
            last_output_at: None,
            ports: Vec::new(),
        };
        let (events, _) = broadcast::channel(1024);
        let session = Arc::new(Session {
            info: Mutex::new(info.clone()),
            writer: Mutex::new(writer),
            master: Mutex::new(pair.master),
            killer: Mutex::new(killer),
            scrollback: Mutex::new(Scrollback {
                data: VecDeque::new(),
                exit: None,
            }),
            events,
            viewers: AtomicUsize::new(0),
            exited_at: Mutex::new(None),
            last_output: Mutex::new(None),
            attention_patterns: adapter
                .attention_patterns()
                .iter()
                .filter_map(|p| regex::Regex::new(p).ok())
                .collect(),
            adapter: adapter.clone(),
            pid,
            ports: Mutex::new(Vec::new()),
            screen: Mutex::new(super::screen::Screen::new(
                request.rows.max(5),
                request.cols.max(20),
            )),
        });

        // Output pump (blocking PTY reads on a dedicated thread).
        let pump = session.clone();
        std::thread::Builder::new()
            .name(format!("agonso-pty-{id}"))
            .spawn(move || pump_output(pump, reader))?;
        // Exit watcher.
        let watcher = session.clone();
        std::thread::Builder::new()
            .name(format!("agonso-wait-{id}"))
            .spawn(move || {
                let code = child.wait().ok().map(|s| s.exit_code() as i32);
                // Give the output pump a moment to drain the final bytes.
                std::thread::sleep(std::time::Duration::from_millis(150));
                let mut scrollback = watcher.scrollback.lock().unwrap();
                scrollback.exit = Some(code);
                watcher.info.lock().unwrap().status = SessionStatus::Exited { code };
                *watcher.exited_at.lock().unwrap() = Some(now_secs());
                let _ = watcher.events.send(ServerMsg::Exit(code));
            })?;

        info!("started {} session {id} in {}", info.adapter_name, info.cwd);
        self.sessions.lock().unwrap().insert(id, session);
        Ok(info)
    }

    fn get(&self, id: &str) -> Result<Arc<Session>> {
        self.sessions
            .lock()
            .unwrap()
            .get(id)
            .cloned()
            .ok_or_else(|| anyhow!("no session '{id}'"))
    }

    /// The adapter registered as `id`.
    pub fn adapter(&self, id: &str) -> Option<Arc<dyn super::AgentAdapter>> {
        self.adapters.get(id)
    }

    /// One session's current state.
    pub fn info(&self, id: &str) -> Result<SessionInfo> {
        Ok(self.get(id)?.info())
    }

    /// Running sessions with their process ids (for the port watcher).
    pub fn running_processes(&self) -> Vec<RunningSession> {
        self.sessions
            .lock()
            .unwrap()
            .values()
            .filter(|s| s.exited_at.lock().unwrap().is_none())
            .filter_map(|s| {
                let info = s.info.lock().unwrap();
                Some(RunningSession {
                    id: info.id.clone(),
                    pid: s.pid?,
                    runtime: info.runtime.clone(),
                    started_by: info.started_by,
                    adapter_name: info.adapter_name.clone(),
                    cwd: info.cwd.clone(),
                })
            })
            .collect()
    }

    /// Record the ports a session listens on.
    pub fn set_ports(&self, id: &str, ports: Vec<u16>) {
        if let Ok(session) = self.get(id) {
            *session.ports.lock().unwrap() = ports;
        }
    }

    /// The last `max_bytes` of what the session's terminal shows (lines
    /// that scrolled away, then the screen), as plain text.
    pub fn transcript_tail(&self, id: &str, max_bytes: usize) -> Result<String> {
        Ok(self.get(id)?.screen.lock().unwrap().tail(max_bytes))
    }

    /// The rendered terminal (see [`Self::transcript_tail`]) and, once the
    /// session ended, its exit code.
    pub fn peek(&self, id: &str, max_bytes: usize) -> Result<(String, Option<Option<i32>>)> {
        let session = self.get(id)?;
        let exit = session.scrollback.lock().unwrap().exit;
        let text = session.screen.lock().unwrap().tail(max_bytes);
        Ok((text, exit))
    }

    /// Stop a session and wait (bounded) until its process has exited.
    pub async fn stop_and_wait(&self, id: &str, timeout: std::time::Duration) -> Result<()> {
        let session = self.get(id)?;
        if session.exited_at.lock().unwrap().is_some() {
            return Ok(());
        }
        // Ctrl-C first so the agent can save; then kill.
        let _ = session.write_input(b"\x03");
        let deadline = tokio::time::Instant::now() + timeout;
        let mut killed = false;
        while session.exited_at.lock().unwrap().is_none() {
            if tokio::time::Instant::now() >= deadline {
                bail!("the session did not stop");
            }
            if !killed && deadline - tokio::time::Instant::now() < timeout / 2 {
                let _ = session.killer.lock().unwrap().kill();
                killed = true;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        Ok(())
    }

    /// Type text into a session. Text ending in Enter is typed first and
    /// Enter follows [`ENTER_DELAY`] later: agent CLIs (Codex, Claude Code)
    /// take text and Enter arriving in one burst for a paste and leave the
    /// message unsent in their input box.
    pub async fn input(&self, id: &str, data: &[u8]) -> Result<()> {
        let session = self.get(id)?;
        match data.split_last() {
            Some((b'\r', text)) if !text.is_empty() => {
                session.write_input(text)?;
                tokio::time::sleep(ENTER_DELAY).await;
                session.write_input(b"\r")
            }
            _ => session.write_input(data),
        }
    }

    pub fn stop(&self, id: &str) -> Result<()> {
        let session = self.get(id)?;
        session
            .killer
            .lock()
            .unwrap()
            .kill()
            .context("stopping session")?;
        Ok(())
    }

    /// Attach a viewer: replays the scrollback, then streams live output.
    pub fn attach(&self, id: &str, cols: u16, rows: u16) -> Result<AttachHandle> {
        self.attach_with(id, cols, rows, None)
    }

    /// Attach; with `tail`, only the last `tail` bytes of scrollback are sent
    /// and the attachment is not counted as a viewer (used for peeking).
    pub fn attach_with(
        &self,
        id: &str,
        cols: u16,
        rows: u16,
        tail: Option<usize>,
    ) -> Result<AttachHandle> {
        let session = self.get(id)?;
        let (snapshot, exit, mut live) = {
            let scrollback = session.scrollback.lock().unwrap();
            let snapshot: Vec<u8> = match tail {
                // A peek gets the rendered terminal, not raw output: older
                // machines strip escape codes from what they receive, which
                // glues a full-screen program's redraws together.
                Some(t) => session
                    .screen
                    .lock()
                    .unwrap()
                    .tail(t)
                    .replace('\n', "\r\n")
                    .into_bytes(),
                None => scrollback.data.iter().copied().collect(),
            };
            (snapshot, scrollback.exit, session.events.subscribe())
        };
        if exit.is_none() && cols > 0 && rows > 0 {
            session.resize(cols, rows);
        }
        let counted = tail.is_none();
        if counted {
            session.viewers.fetch_add(1, Ordering::Relaxed);
        }

        let (out_tx, out_rx) = mpsc::channel::<ServerMsg>(512);
        let (in_tx, mut in_rx) = mpsc::channel::<ClientMsg>(256);

        let out_session = session.clone();
        tokio::spawn(async move {
            if !snapshot.is_empty()
                && out_tx
                    .send(ServerMsg::Output(Bytes::from(snapshot)))
                    .await
                    .is_err()
            {
                return;
            }
            if let Some(code) = exit {
                let _ = out_tx.send(ServerMsg::Exit(code)).await;
                return;
            }
            if !counted {
                // A peek: the rendered snapshot is all it gets (raw output
                // after it would not fit the rendered text).
                out_tx.closed().await;
                return;
            }
            loop {
                match live.recv().await {
                    Ok(msg) => {
                        let done = matches!(msg, ServerMsg::Exit(_));
                        if out_tx.send(msg).await.is_err() || done {
                            break;
                        }
                    }
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                }
            }
            drop(out_session);
        });

        let in_session = session;
        tokio::spawn(async move {
            while let Some(msg) = in_rx.recv().await {
                match msg {
                    ClientMsg::Input(data) => {
                        let s = in_session.clone();
                        let _ = tokio::task::spawn_blocking(move || s.write_input(&data)).await;
                    }
                    ClientMsg::Resize { cols, rows } => in_session.resize(cols, rows),
                    ClientMsg::Detach => break,
                }
            }
            if counted {
                in_session.viewers.fetch_sub(1, Ordering::Relaxed);
            }
        });

        Ok(AttachHandle {
            output: out_rx,
            input: in_tx,
        })
    }
}

/// A running session as seen by the port watcher.
#[derive(Debug, Clone)]
pub struct RunningSession {
    pub id: String,
    pub pid: u32,
    pub runtime: String,
    pub started_by: MachineId,
    pub adapter_name: String,
    pub cwd: String,
}

fn pump_output(session: Arc<Session>, mut reader: Box<dyn Read + Send>) {
    let mut buf = [0u8; 8192];
    loop {
        match reader.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let chunk = Bytes::copy_from_slice(&buf[..n]);
                session.screen.lock().unwrap().process(&chunk);
                let mut scrollback = session.scrollback.lock().unwrap();
                scrollback.data.extend(chunk.iter());
                let excess = scrollback.data.len().saturating_sub(SCROLLBACK_BYTES);
                if excess > 0 {
                    scrollback.data.drain(..excess);
                }
                *session.last_output.lock().unwrap() =
                    Some((std::time::Instant::now(), now_secs()));
                // Sent under the lock so attach() never misses or duplicates bytes.
                let _ = session.events.send(ServerMsg::Output(chunk));
            }
        }
    }
}

fn resolve_cwd(cwd: Option<&str>) -> Result<PathBuf> {
    let home = std::env::var("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("/"));
    let path = match cwd {
        None | Some("") | Some("~") => home,
        Some(p) if p.starts_with("~/") => home.join(&p[2..]),
        Some(p) => PathBuf::from(p),
    };
    if !path.is_dir() {
        bail!(
            "working directory {} does not exist on this machine",
            path.display()
        );
    }
    Ok(path)
}

fn new_session_id() -> String {
    hex::encode(rand::random::<[u8; 4]>())
}
