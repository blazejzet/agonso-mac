//! Agent sessions Agonso did not start: Claude Code and Codex running in
//! VS Code, Xcode, Cursor, a terminal or their own apps.
//!
//! Nothing is attached to those processes; everything comes from what the
//! agents write to disk anyway:
//!
//! * Claude Code keeps one JSON file per running process in
//!   `~/.claude/sessions/<pid>.json` (conversation id, folder, where it was
//!   started from, busy or idle), and every conversation in
//!   `~/.claude/projects/<folder>/<id>.jsonl`. Xcode runs its own copy of
//!   Claude Code with a configuration folder under
//!   `~/Library/Developer/Xcode/CodingAssistant`, laid out the same way.
//!   (The `<pid>.*.key` files next to the registry hold secrets and are never
//!   read.)
//! * Codex writes every conversation to
//!   `~/.codex/sessions/YYYY/MM/DD/rollout-*.jsonl`; its first line records the
//!   id, folder and the app that started it.
//!
//! [`ExternalScanner::scan`] lists the sessions active in the last
//! [`RECENT_SECS`], newest first, without Agonso's own sessions (processes
//! under the daemon). [`read_transcript`] turns a conversation into plain
//! messages for viewing; a session continues in Agonso with the agent's own
//! resume (or fork, while the original still has it open).

use std::{
    collections::HashMap,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::Mutex,
    time::UNIX_EPOCH,
};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::activity::{Doing, Marks, TailFacts};
use crate::util::now_secs;

/// Conversations touched within this many seconds are listed.
pub const RECENT_SECS: u64 = 24 * 3600;
/// Most sessions listed per machine.
pub const MAX_SESSIONS: usize = 50;
/// A Codex turn without a newer write than this is not "working" any more.
const CODEX_WORKING_SECS: u64 = 10 * 60;
/// A finished Codex conversation counts as open (in its app) this long.
const CODEX_OPEN_SECS: u64 = 2 * 3600;
/// Longest text kept per message.
const MESSAGE_CHARS: usize = 4000;
/// Bytes read from the start / end of a conversation for its summary.
const HEAD_BYTES: u64 = 512 * 1024;
const TAIL_BYTES: u64 = 512 * 1024;
/// Bytes read from the end of a conversation for its transcript.
const TRANSCRIPT_BYTES: u64 = 8 * 1024 * 1024;
/// Own conversation ids remembered (so they never show as external).
const MAX_OWN: usize = 500;

pub const CLAUDE: &str = "claude-code";
pub const CODEX: &str = "codex";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExternalState {
    /// The agent is in the middle of a turn.
    Working,
    /// Open in its app and waiting for the next message.
    Ready,
    /// No process holds it any more.
    Closed,
}

/// A session found outside Agonso.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalSession {
    /// Conversation id (what the agent resumes by).
    pub id: String,
    /// Adapter id: `claude-code` or `codex`.
    pub agent: String,
    pub agent_name: String,
    /// `vscode`, `xcode`, `cursor`, `jetbrains`, `terminal`, `claude-app`,
    /// `codex-app`, `sdk` or `other`.
    pub source: String,
    /// Display name of `source`, e.g. "VS Code".
    pub source_name: String,
    pub cwd: String,
    pub title: String,
    pub state: ExternalState,
    /// Whether the app that started it still has it open (exact for Claude
    /// Code, inferred from recent activity for Codex).
    pub open: bool,
    #[serde(default)]
    pub started_at: Option<u64>,
    /// Last write to the conversation (unix seconds).
    pub updated_at: u64,
    /// Start of the agent's last reply.
    #[serde(default)]
    pub last_message: Option<String>,
    #[serde(default)]
    pub pid: Option<u32>,
    /// The kind of work of its current turn (see [`super::activity`]).
    #[serde(default)]
    pub doing: Option<Doing>,
    /// Helper agents (subagents) running.
    #[serde(default)]
    pub helpers: u32,
    /// Tool calls and file changes in its recent turns.
    #[serde(default)]
    pub steps: u32,
    #[serde(default)]
    pub edits: u32,
    /// When the current kind of work began.
    #[serde(default)]
    pub since: Option<u64>,
    /// It waits for the human: a permission prompt, a question or a plan.
    #[serde(default)]
    pub waiting: bool,
    /// Its last turn ended with an error.
    #[serde(default)]
    pub failed: bool,
    /// What it asks, when a phone can answer it there (see [`super::questions`]).
    #[serde(default)]
    pub question: Option<super::questions::Question>,
    /// A phone can write to it while it works (see [`super::steer`]).
    #[serde(default)]
    pub can_steer: bool,
    /// What the phone wrote to it.
    #[serde(default)]
    pub messages: Vec<super::steer::SteerMessage>,
}

impl ExternalSession {
    /// What only the phones that may answer and write to it get to see.
    pub fn hide_from_others(&mut self) {
        self.question = None;
        self.can_steer = false;
        self.messages.clear();
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TranscriptMessage {
    /// `user`, `assistant`, `tool` (a tool call) or `event` (notices,
    /// command output, background task reports).
    pub role: String,
    pub text: String,
    #[serde(default)]
    pub at: Option<u64>,
}

/// A conversation's recent messages.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExternalTranscript {
    pub session: ExternalSession,
    pub messages: Vec<TranscriptMessage>,
    /// Older messages were left out.
    pub truncated: bool,
}

/// Where an app keeps a Claude Code configuration (`projects/`, `sessions/`).
#[derive(Debug, Clone)]
struct ClaudeHome {
    dir: PathBuf,
    /// Source forced for everything in it (Xcode's own copy).
    source: Option<&'static str>,
}

/// One running Claude Code process (`sessions/<pid>.json`).
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClaudeProcess {
    pid: u32,
    session_id: Option<String>,
    cwd: Option<String>,
    #[serde(default)]
    entrypoint: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    started_at: Option<u64>,
}

/// What a conversation file says about itself.
#[derive(Debug, Clone, Default)]
struct Summary {
    id: String,
    cwd: String,
    entrypoint: String,
    title: Option<String>,
    first_prompt: Option<String>,
    last_message: Option<String>,
    started_at: Option<u64>,
    /// The last turn has not finished (Codex).
    turn_open: bool,
    has_user: bool,
    /// What the end of the file says about the work going on.
    facts: TailFacts,
}

/// Processes on this Mac: pid → (parent pid, executable).
type ProcessTable = HashMap<u32, (u32, String)>;

pub struct ExternalScanner {
    home: PathBuf,
    /// Remembered ids of conversations Agonso's own sessions used.
    own_file: PathBuf,
    own: Mutex<Vec<String>>,
    cache: Mutex<HashMap<PathBuf, (u64, u64, Summary)>>,
    /// Marks left by Claude Code's `Notification` hook.
    marks: Option<Marks>,
}

/// One of Agonso's own Claude Code sessions, as its conversation file shows it.
#[derive(Debug, Clone)]
pub struct OwnClaude {
    pub pid: u32,
    pub cwd: String,
    /// Process start (unix seconds).
    pub started_at: Option<u64>,
    pub facts: TailFacts,
    pub waiting: bool,
}

impl ExternalScanner {
    pub fn new(home: PathBuf, own_file: PathBuf) -> Self {
        let own = std::fs::read(&own_file)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        Self {
            home,
            own_file,
            own: Mutex::new(own),
            cache: Mutex::new(HashMap::new()),
            marks: None,
        }
    }

    /// Also read the marks Claude Code's hook leaves in `dir`.
    pub fn with_marks(mut self, dir: PathBuf) -> Self {
        self.marks = Some(Marks::new(dir));
        self
    }

    fn read_marks(&self) -> HashMap<String, super::activity::Mark> {
        self.marks.as_ref().map(Marks::read).unwrap_or_default()
    }

    /// What Agonso's own Claude Code sessions are doing, from their
    /// conversation files (their terminal shows only the screen).
    pub fn own_claude(&self) -> Vec<OwnClaude> {
        let table = process_table();
        let daemon = std::process::id();
        let marks = self.read_marks();
        let mut found = Vec::new();
        for home in self.claude_homes() {
            for process in live_claude(&home.dir, &table) {
                if !descends_from(process.pid, daemon, &table) {
                    continue;
                }
                let Some(id) = process.session_id.as_deref() else {
                    continue;
                };
                let Some(path) = claude_conversation(&home.dir, process.cwd.as_deref(), id) else {
                    continue;
                };
                let Some(summary) = self.summary(&path, CLAUDE) else {
                    continue;
                };
                let facts = summary.facts;
                let waiting = facts.asks
                    || marks
                        .get(id)
                        .is_some_and(|m| m.waiting(facts.last_answer_at));
                found.push(OwnClaude {
                    pid: process.pid,
                    cwd: process.cwd.clone().unwrap_or(summary.cwd.clone()),
                    started_at: process.started_at.map(|t| t / 1000),
                    facts,
                    waiting,
                });
            }
        }
        found
    }

    /// Remember conversations of Agonso's own sessions. `codex` lists the
    /// folder and start time of each running Codex session of Agonso's.
    pub fn track_own(&self, codex: &[(PathBuf, u64)]) {
        let table = process_table();
        let daemon = std::process::id();
        let mut ids: Vec<String> = Vec::new();
        for home in self.claude_homes() {
            for process in live_claude(&home.dir, &table) {
                if descends_from(process.pid, daemon, &table)
                    && let Some(id) = process.session_id
                {
                    ids.push(id);
                }
            }
        }
        use super::conversation::ConversationStore;
        for (cwd, since) in codex {
            if let Some(found) = super::conversation::CodexStore.find(&self.home, cwd, *since) {
                ids.push(found.id);
            }
        }
        self.remember_own(ids);
    }

    pub fn remember_own(&self, ids: Vec<String>) {
        let mut own = self.own.lock().unwrap();
        let mut changed = false;
        for id in ids {
            if !own.contains(&id) {
                own.push(id);
                changed = true;
            }
        }
        if changed {
            let excess = own.len().saturating_sub(MAX_OWN);
            own.drain(..excess);
            if let Ok(bytes) = serde_json::to_vec(&*own) {
                let _ = std::fs::write(&self.own_file, bytes);
            }
        }
    }

    /// Sessions active recently, newest first.
    pub fn scan(&self) -> Vec<ExternalSession> {
        let table = process_table();
        let daemon = std::process::id();
        let now = now_secs();
        let mut found: HashMap<String, ExternalSession> = HashMap::new();
        let mut own_now = Vec::new();
        let marks = self.read_marks();

        for home in self.claude_homes() {
            let live: HashMap<String, ClaudeProcess> = live_claude(&home.dir, &table)
                .into_iter()
                .filter_map(|p| {
                    let id = p.session_id.clone()?;
                    if descends_from(p.pid, daemon, &table) {
                        own_now.push(id);
                        None
                    } else {
                        Some((id, p))
                    }
                })
                .collect();
            let mut files = recent_files(&home.dir.join("projects"), 2, now);
            // A live conversation may be older than the window.
            for (id, process) in &live {
                if let Some(path) = claude_conversation(&home.dir, process.cwd.as_deref(), id)
                    && !files.iter().any(|(p, _)| p == &path)
                    && let Some(at) = modified(&path)
                {
                    files.push((path, at));
                }
            }
            for (path, updated) in files {
                let Some(summary) = self.summary(&path, CLAUDE) else {
                    continue;
                };
                let process = live.get(&summary.id);
                if !summary.has_user && process.is_none() {
                    continue;
                }
                let entrypoint = process
                    .and_then(|p| p.entrypoint.clone())
                    .unwrap_or(summary.entrypoint.clone());
                let (source, source_name) = match home.source {
                    Some(source) => (source, source_label(source)),
                    None => claude_source(&entrypoint),
                };
                let state = match process {
                    Some(p) if p.status.as_deref() == Some("busy") => ExternalState::Working,
                    Some(_) => ExternalState::Ready,
                    None => ExternalState::Closed,
                };
                let cwd = process
                    .and_then(|p| p.cwd.clone())
                    .filter(|c| !c.is_empty())
                    .unwrap_or(summary.cwd.clone());
                let facts = summary.facts;
                let live = process.is_some();
                let busy = state == ExternalState::Working;
                let waiting = live
                    && (facts.asks
                        || marks
                            .get(&summary.id)
                            .is_some_and(|m| m.waiting(facts.last_answer_at)));
                let session = ExternalSession {
                    id: summary.id.clone(),
                    agent: CLAUDE.into(),
                    agent_name: "Claude Code".into(),
                    source: source.into(),
                    source_name: source_name.into(),
                    title: title_for(&summary, &cwd),
                    cwd,
                    state,
                    open: process.is_some(),
                    started_at: summary
                        .started_at
                        .or(process.and_then(|p| p.started_at.map(|t| t / 1000))),
                    updated_at: updated,
                    last_message: summary.last_message.clone(),
                    pid: process.map(|p| p.pid),
                    doing: Some(if busy || waiting {
                        facts.doing
                    } else {
                        Doing::Idle
                    }),
                    helpers: if busy { facts.helpers } else { 0 },
                    steps: facts.steps,
                    edits: facts.edits,
                    since: facts.since,
                    waiting,
                    failed: facts.failed,
                    question: None,
                    can_steer: false,
                    messages: Vec::new(),
                };
                found.insert(format!("{CLAUDE}:{}", session.id), session);
            }
        }

        let codex_running = table
            .values()
            .any(|(_, exe)| exe_name(exe).eq_ignore_ascii_case("codex"));
        for (path, updated) in recent_files(&self.home.join(".codex/sessions"), 4, now) {
            let Some(summary) = self.summary(&path, CODEX) else {
                continue;
            };
            if !summary.has_user {
                continue;
            }
            let age = now.saturating_sub(updated);
            let state = if !codex_running {
                ExternalState::Closed
            } else if summary.turn_open && age < CODEX_WORKING_SECS {
                ExternalState::Working
            } else if age < CODEX_OPEN_SECS {
                ExternalState::Ready
            } else {
                ExternalState::Closed
            };
            let (source, source_name) = codex_source(&summary.entrypoint);
            let facts = summary.facts;
            let session = ExternalSession {
                id: summary.id.clone(),
                agent: CODEX.into(),
                agent_name: "Codex".into(),
                source: source.into(),
                source_name: source_name.into(),
                title: title_for(&summary, &summary.cwd),
                cwd: summary.cwd.clone(),
                state,
                open: state != ExternalState::Closed,
                started_at: summary.started_at,
                updated_at: updated,
                last_message: summary.last_message.clone(),
                pid: None,
                doing: Some(if state == ExternalState::Working {
                    facts.doing
                } else {
                    Doing::Idle
                }),
                helpers: 0,
                steps: facts.steps,
                edits: facts.edits,
                since: facts.since,
                waiting: false,
                failed: facts.failed,
                question: None,
                can_steer: false,
                messages: Vec::new(),
            };
            found.insert(format!("{CODEX}:{}", session.id), session);
        }

        self.remember_own(own_now);
        let own = self.own.lock().unwrap().clone();
        let mut sessions: Vec<ExternalSession> = found
            .into_values()
            .filter(|s| !own.contains(&s.id))
            .collect();
        sessions.sort_by(|a, b| {
            (b.state != ExternalState::Closed, b.updated_at)
                .cmp(&(a.state != ExternalState::Closed, a.updated_at))
        });
        sessions.truncate(MAX_SESSIONS);
        self.prune_cache();
        sessions
    }

    /// Whether Claude Code conversation `id` runs outside Agonso in an app
    /// with a person at it: scripts (`claude -p`, the Agent SDK) have nobody
    /// to ask and must not be kept waiting.
    pub fn attended(&self, id: &str) -> bool {
        let table = process_table();
        let daemon = std::process::id();
        self.claude_homes().iter().any(|home| {
            live_claude(&home.dir, &table).iter().any(|p| {
                p.session_id.as_deref() == Some(id)
                    && !descends_from(p.pid, daemon, &table)
                    && !p.entrypoint.as_deref().unwrap_or("").starts_with("sdk")
            })
        })
    }

    /// One session by agent and id, with the file it lives in.
    pub fn find(&self, agent: Option<&str>, id: &str) -> Option<(ExternalSession, PathBuf)> {
        let session = self
            .scan()
            .into_iter()
            .find(|s| s.id == id && agent.is_none_or(|a| a == s.agent))?;
        let path = self.conversation_path(&session)?;
        Some((session, path))
    }

    /// A session's recent messages (at most `limit`).
    pub fn transcript(
        &self,
        agent: Option<&str>,
        id: &str,
        limit: usize,
    ) -> Option<ExternalTranscript> {
        let (session, path) = self.find(agent, id)?;
        let (messages, truncated) = read_transcript(&path, &session.agent, limit);
        Some(ExternalTranscript {
            session,
            messages,
            truncated,
        })
    }

    fn conversation_path(&self, session: &ExternalSession) -> Option<PathBuf> {
        let cache = self.cache.lock().unwrap();
        cache
            .iter()
            .find(|(path, (_, _, s))| {
                s.id == session.id && agent_of(path, &self.home) == session.agent
            })
            .map(|(path, _)| path.clone())
    }

    /// `~/.claude` plus the Claude Code configurations of other apps (Xcode).
    fn claude_homes(&self) -> Vec<ClaudeHome> {
        let mut homes = vec![ClaudeHome {
            dir: self.home.join(".claude"),
            source: None,
        }];
        let xcode = self.home.join("Library/Developer/Xcode/CodingAssistant");
        for entry in walkdir::WalkDir::new(&xcode)
            .max_depth(4)
            .into_iter()
            .filter_map(|e| e.ok())
        {
            if entry.file_type().is_dir()
                && entry.file_name() == "projects"
                && let Some(parent) = entry.path().parent()
            {
                homes.push(ClaudeHome {
                    dir: parent.to_path_buf(),
                    source: Some("xcode"),
                });
            }
        }
        homes
    }

    fn summary(&self, path: &Path, agent: &str) -> Option<Summary> {
        let meta = std::fs::metadata(path).ok()?;
        let stamp = meta
            .modified()
            .ok()?
            .duration_since(UNIX_EPOCH)
            .ok()?
            .as_millis() as u64;
        if let Some((at, len, summary)) = self.cache.lock().unwrap().get(path)
            && *at == stamp
            && *len == meta.len()
        {
            return Some(summary.clone());
        }
        let summary = match agent {
            CLAUDE => summarize_claude(path)?,
            _ => summarize_codex(path)?,
        };
        self.cache
            .lock()
            .unwrap()
            .insert(path.to_path_buf(), (stamp, meta.len(), summary.clone()));
        Some(summary)
    }

    fn prune_cache(&self) {
        let horizon = now_secs().saturating_sub(RECENT_SECS * 2) * 1000;
        self.cache
            .lock()
            .unwrap()
            .retain(|path, (at, _, _)| *at >= horizon && path.exists());
    }
}

fn agent_of(path: &Path, home: &Path) -> &'static str {
    if path.starts_with(home.join(".codex")) {
        CODEX
    } else {
        CLAUDE
    }
}

// ───────────────────────────── processes ─────────────────────────────

/// Linux: the executable as started (`argv[0]`), like macOS `ps -o comm=`.
#[cfg(target_os = "linux")]
fn process_table() -> ProcessTable {
    crate::procs::processes()
        .into_iter()
        .map(|(pid, p)| (pid, (p.ppid, p.args.into_iter().next().unwrap_or_default())))
        .collect()
}

#[cfg(not(target_os = "linux"))]
fn process_table() -> ProcessTable {
    let Ok(out) = std::process::Command::new("ps")
        .args(["-axo", "pid=,ppid=,comm="])
        .output()
    else {
        return HashMap::new();
    };
    parse_process_table(&String::from_utf8_lossy(&out.stdout))
}

#[cfg_attr(target_os = "linux", allow(dead_code))]
fn parse_process_table(text: &str) -> ProcessTable {
    text.lines()
        .filter_map(|line| {
            let mut parts = line.trim_start().splitn(2, char::is_whitespace);
            let pid = parts.next()?.parse().ok()?;
            let rest = parts.next()?.trim_start();
            let mut rest = rest.splitn(2, char::is_whitespace);
            let ppid = rest.next()?.parse().ok()?;
            let exe = rest.next().unwrap_or("").trim().to_string();
            Some((pid, (ppid, exe)))
        })
        .collect()
}

fn exe_name(exe: &str) -> &str {
    exe.rsplit('/').next().unwrap_or(exe)
}

/// Whether `ancestor` is `pid` or one of its ancestors.
fn descends_from(pid: u32, ancestor: u32, table: &ProcessTable) -> bool {
    let mut current = pid;
    for _ in 0..64 {
        if current == ancestor {
            return true;
        }
        match table.get(&current) {
            Some((parent, _)) if *parent != current && *parent != 0 => current = *parent,
            _ => return false,
        }
    }
    false
}

/// Claude Code processes registered in `<home>/sessions` that still run.
fn live_claude(home: &Path, table: &ProcessTable) -> Vec<ClaudeProcess> {
    let Ok(entries) = std::fs::read_dir(home.join("sessions")) else {
        return Vec::new();
    };
    entries
        .filter_map(|e| e.ok())
        .filter(|e| {
            // Only `<pid>.json`; the `<pid>.<hash>.key` files hold secrets.
            let name = e.file_name();
            let name = name.to_string_lossy();
            name.strip_suffix(".json")
                .is_some_and(|stem| !stem.is_empty() && stem.chars().all(|c| c.is_ascii_digit()))
        })
        .filter_map(|e| {
            let bytes = std::fs::read(e.path()).ok()?;
            serde_json::from_slice::<ClaudeProcess>(&bytes).ok()
        })
        .filter(|p| {
            table
                .get(&p.pid)
                .is_some_and(|(_, exe)| exe_name(exe).to_ascii_lowercase().contains("claude"))
        })
        .collect()
}

// ───────────────────────────── files ─────────────────────────────

fn modified(path: &Path) -> Option<u64> {
    let at = std::fs::metadata(path).ok()?.modified().ok()?;
    Some(at.duration_since(UNIX_EPOCH).ok()?.as_secs())
}

/// `.jsonl` files under `root` (at most `depth` levels down) written within
/// [`RECENT_SECS`].
fn recent_files(root: &Path, depth: usize, now: u64) -> Vec<(PathBuf, u64)> {
    walkdir::WalkDir::new(root)
        .max_depth(depth)
        .into_iter()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_type().is_file())
        .filter(|e| e.path().extension().is_some_and(|x| x == "jsonl"))
        .filter_map(|e| {
            let at = modified(e.path())?;
            (now.saturating_sub(at) < RECENT_SECS).then(|| (e.path().to_path_buf(), at))
        })
        .collect()
}

/// The file of Claude conversation `id`, looked up by folder first.
fn claude_conversation(home: &Path, cwd: Option<&str>, id: &str) -> Option<PathBuf> {
    let projects = home.join("projects");
    let name = format!("{id}.jsonl");
    if let Some(cwd) = cwd {
        let rel = super::conversation::ClaudeCodeStore::project_dir(Path::new(cwd));
        let dir = rel.strip_prefix(".claude/projects").unwrap_or(&rel);
        let path = projects.join(dir).join(&name);
        if path.is_file() {
            return Some(path);
        }
    }
    std::fs::read_dir(&projects)
        .ok()?
        .filter_map(|e| e.ok())
        .map(|e| e.path().join(&name))
        .find(|p| p.is_file())
}

/// Complete lines from the first `head` and last `tail` bytes of a file
/// (whole file when it is small).
fn read_ends(path: &Path, head: u64, tail: u64) -> Option<(Vec<String>, Vec<String>, bool)> {
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    if len <= head + tail {
        let mut text = String::new();
        file.read_to_string(&mut text).ok()?;
        let lines: Vec<String> = text.lines().map(str::to_string).collect();
        return Some((lines.clone(), lines, false));
    }
    let mut buf = vec![0u8; head as usize];
    file.read_exact(&mut buf).ok()?;
    let mut first: Vec<String> = String::from_utf8_lossy(&buf)
        .lines()
        .map(str::to_string)
        .collect();
    first.pop(); // cut mid-line
    let last = read_tail(&mut file, len, tail)?;
    Some((first, last, true))
}

/// Complete lines from the last `tail` bytes of a file.
pub(super) fn tail_lines(path: &Path, tail: u64) -> Option<Vec<String>> {
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    read_tail(&mut file, len, tail)
}

fn read_tail(file: &mut std::fs::File, len: u64, tail: u64) -> Option<Vec<String>> {
    let start = len.saturating_sub(tail);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::new();
    file.read_to_end(&mut buf).ok()?;
    let mut lines: Vec<String> = String::from_utf8_lossy(&buf)
        .lines()
        .map(str::to_string)
        .collect();
    if start > 0 && !lines.is_empty() {
        lines.remove(0); // cut mid-line
    }
    Some(lines)
}

// ───────────────────────────── Claude Code ─────────────────────────────

fn summarize_claude(path: &Path) -> Option<Summary> {
    let (head, tail, _) = read_ends(path, HEAD_BYTES, TAIL_BYTES)?;
    let mut summary = Summary {
        id: path.file_stem()?.to_string_lossy().to_string(),
        ..Default::default()
    };
    // The folder the conversation belongs to (its project directory's
    // name), even if the agent moved elsewhere later; `claude --resume`
    // looks for it there.
    let project = path
        .parent()
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default();
    let mut cwds: Vec<String> = Vec::new();
    for line in head.iter().chain(tail.iter()) {
        if let Ok(v) = serde_json::from_str::<Value>(line) {
            if let Some(cwd) = v["cwd"].as_str()
                && !cwds.iter().any(|c| c == cwd)
            {
                cwds.push(cwd.to_string());
            }
            if summary.entrypoint.is_empty()
                && let Some(e) = v["entrypoint"].as_str()
            {
                summary.entrypoint = e.to_string();
            }
        }
    }
    // Folders seen, then their parents (the agent may have moved into a
    // subfolder after the part of the file that was read).
    let belongs = |dir: &Path| {
        super::conversation::ClaudeCodeStore::project_dir(dir)
            .file_name()
            .is_some_and(|n| n.to_string_lossy() == project)
    };
    summary.cwd = cwds
        .iter()
        .map(PathBuf::from)
        .find(|c| belongs(c))
        .or_else(|| {
            cwds.iter()
                .flat_map(|c| {
                    Path::new(c)
                        .ancestors()
                        .skip(1)
                        .map(Path::to_path_buf)
                        .collect::<Vec<_>>()
                })
                .find(|c| belongs(c))
        })
        .map(|c| c.display().to_string())
        .or(cwds.first().cloned())
        .unwrap_or_default();
    for line in &head {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if summary.entrypoint.is_empty()
            && let Some(e) = v["entrypoint"].as_str()
        {
            summary.entrypoint = e.to_string();
        }
        if summary.started_at.is_none() {
            summary.started_at = v["timestamp"].as_str().and_then(parse_time);
        }
        if summary.first_prompt.is_none()
            && let Some(m) = claude_message(&v).into_iter().find(|m| m.role == "user")
        {
            summary.first_prompt = Some(m.text);
        }
    }
    for line in tail.iter().rev() {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if summary.title.is_none()
            && let Some(t) = v["aiTitle"]
                .as_str()
                .or(v["customTitle"].as_str())
                .or((v["type"] == "summary")
                    .then(|| v["summary"].as_str())
                    .flatten())
        {
            summary.title = Some(t.to_string());
        }
        if summary.last_message.is_none()
            && let Some(m) = claude_message(&v)
                .into_iter()
                .rev()
                .find(|m| m.role == "assistant")
        {
            summary.last_message = Some(shorten(&m.text, 300));
        }
        if summary.title.is_some() && summary.last_message.is_some() {
            break;
        }
    }
    summary.has_user = summary.first_prompt.is_some()
        || tail
            .iter()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .any(|v| claude_message(&v).iter().any(|m| m.role == "user"));
    summary.facts = TailFacts::from_claude(&tail);
    Some(summary)
}

/// The messages in one line of a Claude Code conversation.
fn claude_message(v: &Value) -> Vec<TranscriptMessage> {
    let kind = v["type"].as_str().unwrap_or("");
    if !matches!(kind, "user" | "assistant") || v["isSidechain"] == true {
        return Vec::new();
    }
    let at = v["timestamp"].as_str().and_then(parse_time);
    let message = &v["message"];
    let mut out = Vec::new();
    let mut push = |role: &str, text: String| {
        let text = text.trim().to_string();
        if !text.is_empty() {
            out.push(TranscriptMessage {
                role: role.into(),
                text: shorten(&text, MESSAGE_CHARS),
                at,
            });
        }
    };
    let user_role = |text: &str| {
        if v["isMeta"] == true || is_notice(text) {
            "event"
        } else {
            "user"
        }
    };
    match &message["content"] {
        Value::String(text) if kind == "user" => push(user_role(text), text.clone()),
        Value::String(text) => push("assistant", text.clone()),
        Value::Array(blocks) => {
            for block in blocks {
                match block["type"].as_str().unwrap_or("") {
                    "text" => {
                        let text = block["text"].as_str().unwrap_or("").to_string();
                        if kind == "user" {
                            push(user_role(&text), text)
                        } else {
                            push("assistant", text)
                        }
                    }
                    "tool_use" => push(
                        "tool",
                        tool_summary(block["name"].as_str().unwrap_or("tool"), &block["input"]),
                    ),
                    _ => {} // thinking, tool results, images
                }
            }
        }
        _ => {}
    }
    out
}

fn claude_source(entrypoint: &str) -> (&'static str, &'static str) {
    let e = entrypoint.to_ascii_lowercase();
    let source = if e.contains("vscode") {
        "vscode"
    } else if e.contains("cursor") {
        "cursor"
    } else if e.contains("xcode") {
        "xcode"
    } else if e.contains("jetbrains") || e.contains("intellij") {
        "jetbrains"
    } else if e.contains("desktop") {
        "claude-app"
    } else if e.starts_with("sdk") {
        "sdk"
    } else if e == "cli" || e.is_empty() {
        "terminal"
    } else {
        "other"
    };
    (source, source_label(source))
}

// ───────────────────────────── Codex ─────────────────────────────

fn summarize_codex(path: &Path) -> Option<Summary> {
    let (head, tail, _) = read_ends(path, HEAD_BYTES, TAIL_BYTES)?;
    let mut summary = Summary::default();
    for line in &head {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if v["type"] == "session_meta" && summary.id.is_empty() {
            let p = &v["payload"];
            summary.id = p["id"].as_str().unwrap_or("").to_string();
            summary.cwd = p["cwd"].as_str().unwrap_or("").to_string();
            summary.entrypoint = p["originator"]
                .as_str()
                .or(p["source"].as_str())
                .unwrap_or("")
                .to_string();
            summary.started_at = p["timestamp"]
                .as_str()
                .or(v["timestamp"].as_str())
                .and_then(parse_time);
        }
        if summary.first_prompt.is_none()
            && let Some(m) = codex_message(&v).filter(|m| m.role == "user")
        {
            summary.first_prompt = Some(m.text);
        }
    }
    if summary.id.is_empty() {
        return None;
    }
    let mut turn_seen = false;
    for line in tail.iter().rev() {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if !turn_seen && v["type"] == "event_msg" {
            match v["payload"]["type"].as_str() {
                Some("task_started") => {
                    summary.turn_open = true;
                    turn_seen = true;
                }
                Some("task_complete" | "turn_aborted") => turn_seen = true,
                _ => {}
            }
        }
        if summary.last_message.is_none()
            && let Some(m) = codex_message(&v).filter(|m| m.role == "assistant")
        {
            summary.last_message = Some(shorten(&m.text, 300));
        }
        if summary.title.is_none()
            && let Some(name) = v["payload"]["thread_name"].as_str()
        {
            summary.title = Some(name.to_string());
        }
        if turn_seen && summary.last_message.is_some() {
            break;
        }
    }
    summary.has_user = summary.first_prompt.is_some()
        || tail
            .iter()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .any(|v| codex_message(&v).is_some_and(|m| m.role == "user"));
    summary.facts = TailFacts::from_codex(&tail);
    Some(summary)
}

/// The message in one line of a Codex conversation.
fn codex_message(v: &Value) -> Option<TranscriptMessage> {
    if v["type"] != "response_item" {
        return None;
    }
    let p = &v["payload"];
    let at = v["timestamp"].as_str().and_then(parse_time);
    let (role, text) = match p["type"].as_str()? {
        "message" => {
            let role = p["role"].as_str()?;
            if !matches!(role, "user" | "assistant") {
                return None;
            }
            let text: Vec<&str> = p["content"]
                .as_array()?
                .iter()
                .filter_map(|c| c["text"].as_str())
                .collect();
            let text = text.join("\n");
            let role = if role == "user" && is_notice(&text) {
                "event"
            } else {
                role
            };
            (role, text)
        }
        "function_call" | "custom_tool_call" => {
            let name = p["name"].as_str().unwrap_or("tool");
            let input = p["arguments"]
                .as_str()
                .or(p["input"].as_str())
                .map(|s| serde_json::from_str(s).unwrap_or(Value::String(s.to_string())))
                .unwrap_or(Value::Null);
            ("tool", tool_summary(name, &input))
        }
        "local_shell_call" => {
            let command: Vec<&str> = p["action"]["command"]
                .as_array()
                .map(|a| a.iter().filter_map(|c| c.as_str()).collect())
                .unwrap_or_default();
            ("tool", format!("shell: {}", command.join(" ")))
        }
        _ => return None,
    };
    let text = text.trim();
    (!text.is_empty()).then(|| TranscriptMessage {
        role: role.into(),
        text: shorten(text, MESSAGE_CHARS),
        at,
    })
}

fn codex_source(originator: &str) -> (&'static str, &'static str) {
    let o = originator.to_ascii_lowercase();
    let source = if o.contains("vscode") {
        "vscode"
    } else if o.contains("cursor") {
        "cursor"
    } else if o.contains("xcode") {
        "xcode"
    } else if o.contains("jetbrains") {
        "jetbrains"
    } else if o.contains("desktop") || o.contains("app") {
        "codex-app"
    } else if o.contains("tui") || o.contains("cli") || o.contains("exec") || o.is_empty() {
        "terminal"
    } else {
        "other"
    };
    (source, source_label(source))
}

// ───────────────────────────── transcripts ─────────────────────────────

/// The last `limit` messages of a conversation file.
pub fn read_transcript(path: &Path, agent: &str, limit: usize) -> (Vec<TranscriptMessage>, bool) {
    let Ok(mut file) = std::fs::File::open(path) else {
        return (Vec::new(), false);
    };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    let lines = read_tail(&mut file, len, TRANSCRIPT_BYTES).unwrap_or_default();
    let mut messages: Vec<TranscriptMessage> = lines
        .iter()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .flat_map(|v| match agent {
            CLAUDE => claude_message(&v),
            _ => codex_message(&v).into_iter().collect(),
        })
        .collect();
    let mut truncated = len > TRANSCRIPT_BYTES;
    if messages.len() > limit {
        messages.drain(..messages.len() - limit);
        truncated = true;
    }
    (messages, truncated)
}

// ───────────────────────────── helpers ─────────────────────────────

pub fn source_label(source: &str) -> &'static str {
    match source {
        "vscode" => "VS Code",
        "cursor" => "Cursor",
        "xcode" => "Xcode",
        "jetbrains" => "JetBrains",
        "terminal" => "Terminal",
        "claude-app" => "Claude app",
        "codex-app" => "Codex app",
        "sdk" => "Agent SDK",
        _ => "Other app",
    }
}

/// Text the user did not type: command output, reminders, task reports.
fn is_notice(text: &str) -> bool {
    let t = text.trim_start();
    t.starts_with('<') || t.starts_with("Caveat:") || t.starts_with("[Request interrupted")
}

fn title_for(summary: &Summary, cwd: &str) -> String {
    summary
        .title
        .clone()
        .or_else(|| summary.first_prompt.as_deref().map(|p| shorten(p, 80)))
        .unwrap_or_else(|| {
            Path::new(cwd)
                .file_name()
                .map(|f| f.to_string_lossy().to_string())
                .unwrap_or_else(|| "Untitled".into())
        })
}

/// One line describing a tool call.
fn tool_summary(name: &str, input: &Value) -> String {
    let detail = [
        "command",
        "cmd",
        "file_path",
        "path",
        "pattern",
        "url",
        "query",
        "description",
        "prompt",
    ]
    .iter()
    .find_map(|k| match &input[*k] {
        Value::String(s) => Some(s.clone()),
        Value::Array(a) => Some(
            a.iter()
                .filter_map(|x| x.as_str())
                .collect::<Vec<_>>()
                .join(" "),
        ),
        _ => None,
    })
    .or_else(|| input.as_str().map(str::to_string));
    match detail {
        Some(d) => format!("{name}: {}", shorten(&d, 200)),
        None => name.to_string(),
    }
}

/// `text` on one line... or kept as is up to `max` characters.
fn shorten(text: &str, max: usize) -> String {
    let text = text.trim();
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max).collect();
    out.push('…');
    out
}

/// `2026-11-24T20:04:13.592Z` (or with an offset) → unix seconds.
pub(crate) fn parse_time(s: &str) -> Option<u64> {
    let (date, rest) = s.split_once('T')?;
    let mut d = date.split('-').map(|x| x.parse::<i64>());
    let (y, m, day) = (d.next()?.ok()?, d.next()?.ok()?, d.next()?.ok()?);
    let time: String = rest
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == ':')
        .collect();
    let mut t = time.split(':').map(|x| x.parse::<i64>());
    let (h, min, sec) = (
        t.next()?.ok()?,
        t.next()?.ok()?,
        t.next().and_then(|x| x.ok()).unwrap_or(0),
    );
    let tail = &rest[time.len()..];
    let tail = tail.trim_start_matches(|c: char| c == '.' || c.is_ascii_digit());
    let offset = match tail.chars().next() {
        Some(sign @ ('+' | '-')) => {
            let mut o = tail[1..].split(':').map(|x| x.parse::<i64>());
            let secs = o.next()?.ok()? * 3600 + o.next().and_then(|x| x.ok()).unwrap_or(0) * 60;
            if sign == '+' { secs } else { -secs }
        }
        _ => 0,
    };
    // Days from civil (Howard Hinnant).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let secs = days * 86_400 + h * 3600 + min * 60 + sec - offset;
    u64::try_from(secs).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(path: &Path, lines: &[Value]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let text: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
        std::fs::write(path, text.join("\n") + "\n").unwrap();
    }

    fn claude_lines(id: &str, cwd: &str, entrypoint: &str) -> Vec<Value> {
        vec![
            serde_json::json!({"type":"session-owner","sessionId":id}),
            serde_json::json!({"type":"user","sessionId":id,"cwd":cwd,"entrypoint":entrypoint,
                "timestamp":"2026-11-24T20:04:13.592Z",
                "message":{"role":"user","content":[{"type":"text","text":"Fix the login bug"}]}}),
            serde_json::json!({"type":"assistant","sessionId":id,"cwd":cwd,"timestamp":"2026-11-24T20:04:20Z",
                "message":{"role":"assistant","stop_reason":"tool_use","content":[
                    {"type":"thinking","thinking":""},
                    {"type":"tool_use","name":"Bash","input":{"command":"npm test"}}]}}),
            serde_json::json!({"type":"user","sessionId":id,"timestamp":"2026-11-24T20:04:25Z",
                "message":{"role":"user","content":[{"type":"tool_result","content":"ok"}]}}),
            serde_json::json!({"type":"user","sessionId":id,"isMeta":true,
                "message":{"role":"user","content":"<command-name>/clear</command-name>"}}),
            serde_json::json!({"type":"assistant","sessionId":id,"timestamp":"2026-11-24T20:05:00Z",
                "message":{"role":"assistant","stop_reason":"end_turn","content":[{"type":"text","text":"Fixed it."}]}}),
            serde_json::json!({"type":"ai-title","aiTitle":"Login bug","sessionId":id}),
        ]
    }

    #[test]
    fn finds_claude_and_codex_sessions_but_not_own() {
        let home = tempfile::tempdir().unwrap();
        let h = home.path();
        let project = h.join(".claude/projects/-Users-me-app");
        write(
            &project.join("c1.jsonl"),
            &claude_lines("c1", "/Users/me/app", "claude-vscode"),
        );
        write(
            &project.join("c2.jsonl"),
            &claude_lines("c2", "/Users/me/app", "cli"),
        );
        // An empty conversation (a tab opened without a prompt) is skipped.
        write(
            &project.join("c3.jsonl"),
            &[serde_json::json!({"type":"session-owner","sessionId":"c3"})],
        );
        write(
            &h.join(".codex/sessions/2026/11/25/rollout-2026-11-25T10-00-00-x1.jsonl"),
            &[
                serde_json::json!({"type":"session_meta","timestamp":"2026-11-25T10:00:00Z",
                    "payload":{"id":"x1","cwd":"/Users/me/api","originator":"codex_vscode"}}),
                serde_json::json!({"type":"response_item","payload":{"type":"message","role":"user",
                    "content":[{"type":"input_text","text":"<environment_context>x</environment_context>"}]}}),
                serde_json::json!({"type":"event_msg","payload":{"type":"task_started"}}),
                serde_json::json!({"type":"response_item","payload":{"type":"message","role":"user",
                    "content":[{"type":"input_text","text":"Add an endpoint"}]}}),
                serde_json::json!({"type":"response_item","payload":{"type":"function_call","name":"shell",
                    "arguments":"{\"command\":[\"ls\",\"-la\"]}"}}),
                serde_json::json!({"type":"response_item","payload":{"type":"message","role":"assistant",
                    "content":[{"type":"output_text","text":"Done."}]}}),
                serde_json::json!({"type":"event_msg","payload":{"type":"task_complete"}}),
            ],
        );
        let scanner = ExternalScanner::new(h.to_path_buf(), h.join("own.json"));
        scanner.remember_own(vec!["c2".into()]);
        let sessions = scanner.scan();
        let ids: Vec<&str> = sessions.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(ids.len(), 2, "{ids:?}");
        assert!(ids.contains(&"c1") && ids.contains(&"x1"));

        let c1 = sessions.iter().find(|s| s.id == "c1").unwrap();
        assert_eq!(c1.source, "vscode");
        assert_eq!(c1.title, "Login bug");
        assert_eq!(c1.cwd, "/Users/me/app");
        assert_eq!(c1.state, ExternalState::Closed);
        assert_eq!(c1.last_message.as_deref(), Some("Fixed it."));
        let x1 = sessions.iter().find(|s| s.id == "x1").unwrap();
        assert_eq!((x1.agent.as_str(), x1.source.as_str()), (CODEX, "vscode"));
        assert_eq!(x1.title, "Add an endpoint");

        let t = scanner.transcript(Some(CLAUDE), "c1", 100).unwrap();
        let roles: Vec<&str> = t.messages.iter().map(|m| m.role.as_str()).collect();
        assert_eq!(roles, ["user", "tool", "event", "assistant"]);
        assert_eq!(t.messages[1].text, "Bash: npm test");
        let t = scanner.transcript(None, "x1", 2).unwrap();
        assert!(t.truncated);
        assert_eq!(t.messages[0].text, "shell: ls -la");
        assert_eq!(t.messages[1].text, "Done.");

        // Own ids survive a restart.
        let again = ExternalScanner::new(h.to_path_buf(), h.join("own.json"));
        assert!(again.scan().iter().all(|s| s.id != "c2"));
    }

    #[test]
    fn processes_and_sources() {
        let table = parse_process_table(
            "    1     0 /sbin/launchd\n  100     1 /Applications/Agonso.app/agonso\n  200   100 /bin/zsh\n  300   200 /Users/me/.local/bin/claude\n  400     1 /Applications/Visual Studio Code.app/Contents/MacOS/Code\n",
        );
        assert!(descends_from(300, 100, &table));
        assert!(!descends_from(400, 100, &table));
        assert_eq!(
            table[&400].1,
            "/Applications/Visual Studio Code.app/Contents/MacOS/Code"
        );
        assert_eq!(claude_source("claude-vscode").0, "vscode");
        assert_eq!(claude_source("cli").0, "terminal");
        assert_eq!(codex_source("codex-tui").0, "terminal");
        assert_eq!(codex_source("codex_vscode").0, "vscode");
    }

    #[test]
    fn times_parse() {
        assert_eq!(parse_time("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_time("2026-11-24T20:04:13.592Z"), Some(1795550653));
        assert_eq!(parse_time("2026-11-24T21:04:13+01:00"), Some(1795550653));
    }
}

#[cfg(test)]
mod live_check {
    #[test]
    #[ignore]
    fn print_real_sessions() {
        let home = std::path::PathBuf::from(std::env::var("HOME").unwrap());
        let s =
            super::ExternalScanner::new(home, std::env::temp_dir().join("agonso-own-test.json"));
        let t = std::time::Instant::now();
        let list = s.scan();
        let first = t.elapsed();
        let t = std::time::Instant::now();
        let _ = s.scan();
        println!("scan {first:?}, cached {:?}", t.elapsed());
        for x in &list {
            println!(
                "{:?} {} {} [{}] {:?} helpers={} steps={} edits={} waiting={} | {:?}",
                x.state,
                x.agent,
                x.source_name,
                x.cwd,
                x.doing,
                x.helpers,
                x.steps,
                x.edits,
                x.waiting,
                x.pid
            );
        }
        if let Some(x) = list.first() {
            let tr = s.transcript(Some(&x.agent), &x.id, 6).unwrap();
            for m in tr.messages {
                println!(
                    "  {}: {}",
                    m.role,
                    m.text.chars().take(120).collect::<String>()
                );
            }
        }
    }
}
