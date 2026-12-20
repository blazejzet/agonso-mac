//! What every agent session is doing right now, without any of its text.
//!
//! A machine sums up each of its sessions, Agonso's own and the ones found
//! outside Agonso (VS Code, Xcode, a terminal; see [`super::external`]), as a
//! [`SessionActivity`]: which agent, where it was started from, the project
//! folder's name, its state and the kind of work it is doing (coding, writing
//! documents, reading, running tests, waiting for the human...). No titles,
//! prompts, messages, file names or commands leave the machine this way, so
//! a machine may show it to every member of the circle (see
//! `share_activity_with_circle`), including a TV in a shared room.
//!
//! The kind of work comes from the agent's own conversation file: the tool
//! calls of its last turn ([`TailFacts::from_claude`], [`TailFacts::from_codex`]).
//! Whether a Claude Code session outside Agonso waits for a permission
//! answer comes from Claude Code's `Notification` hook, which runs
//! `agonso activity --hook` ([`record_hook`]) and leaves a small mark per
//! conversation in Agonso's home ([`Marks`]).

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{MachineId, util::now_secs};

/// Most sessions one machine reports.
pub const MAX_SESSIONS: usize = 64;
/// Marks older than this are ignored and cleaned up.
const MARK_TTL_SECS: u64 = 6 * 3600;

/// The kind of work a session is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Doing {
    /// Nothing: between turns.
    #[default]
    Idle,
    /// The model is generating (no tool running).
    Thinking,
    /// Changing source code.
    Coding,
    /// Changing documents (Markdown, text, office files...).
    Writing,
    /// Reading or searching files.
    Reading,
    /// Running a command.
    Running,
    /// Building or testing.
    Testing,
    /// Fetching or searching the web.
    Browsing,
    /// Handing work to helper agents (subagents) or other machines.
    Delegating,
    /// Planning (todo lists, plans).
    Planning,
    /// Asking the human a question.
    Asking,
    /// Talking to other tools or machines (MCP).
    Talking,
    /// A kind a newer machine reports.
    #[serde(other)]
    Other,
}

/// A session's state as the circle sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActivityState {
    /// In the middle of a turn.
    Working,
    /// Waiting for the human: a permission prompt, a question, a plan to accept.
    Waiting,
    /// Open, between turns.
    #[default]
    Ready,
    /// Its last turn ended with an error.
    Failed,
    /// No process holds it any more.
    Closed,
    #[serde(other)]
    Other,
}

/// One agent session, summed up without its text.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionActivity {
    /// Stable id: `agonso:<session>` for Agonso's own sessions,
    /// `<agent>:<conversation>` for the others.
    pub id: String,
    /// Adapter id: `claude-code`, `codex`, `opencode`, `stewart`, ...
    pub agent: String,
    /// `agonso` for Agonso's own sessions, otherwise where it was started:
    /// `vscode`, `xcode`, `cursor`, `terminal`, `claude-app`, ...
    pub origin: String,
    /// Name of the project folder (last part of the path only).
    pub project: String,
    pub state: ActivityState,
    pub doing: Doing,
    /// Helper agents (subagents) it is running right now.
    #[serde(default)]
    pub helpers: u32,
    /// Tool calls in its recent turns (a measure of how busy it is).
    #[serde(default)]
    pub steps: u32,
    /// Files changed in its recent turns.
    #[serde(default)]
    pub edits: u32,
    #[serde(default)]
    pub started_at: Option<u64>,
    /// Last sign of life (unix seconds).
    pub updated_at: u64,
    /// When the current kind of work began.
    #[serde(default)]
    pub since: Option<u64>,
    /// The machine that started it, when that is another machine.
    #[serde(default)]
    pub started_by: Option<MachineId>,
}

/// How a machine reaches another one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerLink {
    pub peer: MachineId,
    /// `direct`, `relay` or `mixed`.
    pub connection: String,
    #[serde(default)]
    pub latency_ms: Option<u64>,
    /// This machine uses the peer's projects or services (mounts, forwards).
    #[serde(default)]
    pub uses: bool,
}

/// Everything one machine reports about its agents.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MachineActivity {
    /// When it was put together (unix seconds, the reporting machine's clock).
    pub at: u64,
    pub sessions: Vec<SessionActivity>,
    #[serde(default)]
    pub links: Vec<PeerLink>,
}

/// What the end of a conversation file says about the work going on.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TailFacts {
    pub doing: Doing,
    /// Helper agents still running (unanswered Task/Agent calls).
    pub helpers: u32,
    /// The agent asked the human something that is still open
    /// (`AskUserQuestion`, a plan to accept).
    pub asks: bool,
    /// Tool calls in the part read.
    pub steps: u32,
    /// File changes in the part read.
    pub edits: u32,
    /// When the current tool call (or the turn) began.
    pub since: Option<u64>,
    /// Last thing the human (or a tool result) added.
    pub last_answer_at: Option<u64>,
    /// The last turn ended with an API error.
    pub failed: bool,
    /// A tool call is waiting for its result.
    pub tool_open: bool,
}

impl TailFacts {
    /// Read the end of a Claude Code conversation (`projects/…/<id>.jsonl`).
    pub fn from_claude(lines: &[String]) -> TailFacts {
        let mut facts = TailFacts::default();
        // tool_use id → (kind, began)
        let mut open: Vec<(String, Doing, Option<u64>)> = Vec::new();
        let mut last_kind_is_user = false;
        let mut turn_began = None;
        for line in lines {
            let Ok(v) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            // Helper agents write their own lines into the same file in older
            // versions; they are counted through the call that started them.
            if v["isSidechain"] == true {
                continue;
            }
            let at = v["timestamp"].as_str().and_then(super_parse_time);
            match v["type"].as_str().unwrap_or("") {
                "assistant" => {
                    last_kind_is_user = false;
                    facts.failed = v["isApiErrorMessage"] == true;
                    if let Some(blocks) = v["message"]["content"].as_array() {
                        for block in blocks {
                            if block["type"] == "tool_use" {
                                let name = block["name"].as_str().unwrap_or("");
                                let kind = classify_tool(name, &block["input"]);
                                facts.steps += 1;
                                if is_edit(name) {
                                    facts.edits += 1;
                                }
                                let id = block["id"].as_str().unwrap_or("").to_string();
                                open.push((id, kind, at));
                            }
                        }
                    }
                }
                "user" => {
                    let content = &v["message"]["content"];
                    let mut answered_tool = false;
                    if let Some(blocks) = content.as_array() {
                        for block in blocks {
                            if block["type"] == "tool_result" {
                                answered_tool = true;
                                let id = block["tool_use_id"].as_str().unwrap_or("");
                                open.retain(|(open_id, _, _)| open_id != id);
                            }
                        }
                    }
                    if v["isMeta"] == true {
                        continue;
                    }
                    facts.failed = false;
                    facts.last_answer_at = at.or(facts.last_answer_at);
                    if !answered_tool {
                        // A new prompt: whatever was open was interrupted.
                        open.clear();
                        turn_began = at;
                    }
                    last_kind_is_user = true;
                }
                _ => {}
            }
        }
        facts.helpers = open
            .iter()
            .filter(|(_, kind, _)| *kind == Doing::Delegating)
            .count() as u32;
        facts.asks = open.iter().any(|(_, kind, _)| *kind == Doing::Asking);
        facts.tool_open = !open.is_empty();
        // The newest open call that is not a helper says what it does itself;
        // with only helpers running it is delegating.
        if let Some((_, kind, at)) = open
            .iter()
            .rev()
            .find(|(_, kind, _)| *kind != Doing::Delegating)
            .or(open.last())
        {
            facts.doing = *kind;
            facts.since = *at;
        } else if last_kind_is_user {
            facts.doing = Doing::Thinking;
            facts.since = facts.last_answer_at.or(turn_began);
        }
        facts
    }

    /// Read the end of a Codex conversation (`rollout-*.jsonl`).
    pub fn from_codex(lines: &[String]) -> TailFacts {
        let mut facts = TailFacts::default();
        let mut open: Vec<(String, Doing, Option<u64>)> = Vec::new();
        let mut in_turn = false;
        let mut turn_began = None;
        for line in lines {
            let Ok(v) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            let at = v["timestamp"].as_str().and_then(super_parse_time);
            let p = &v["payload"];
            match (v["type"].as_str(), p["type"].as_str()) {
                (Some("event_msg"), Some("task_started")) => {
                    in_turn = true;
                    open.clear();
                    turn_began = at;
                    facts.failed = false;
                }
                (Some("event_msg"), Some("task_complete" | "turn_aborted")) => {
                    in_turn = false;
                    open.clear();
                }
                (Some("event_msg"), Some("error" | "stream_error")) => facts.failed = true,
                (Some("response_item"), Some("function_call" | "custom_tool_call")) => {
                    let name = p["name"].as_str().unwrap_or("");
                    let input = p["arguments"]
                        .as_str()
                        .or(p["input"].as_str())
                        .map(|s| serde_json::from_str(s).unwrap_or(Value::String(s.to_string())))
                        .unwrap_or(Value::Null);
                    let kind = classify_codex(name, &input);
                    facts.steps += 1;
                    if kind == Doing::Coding || kind == Doing::Writing {
                        facts.edits += 1;
                    }
                    let id = p["call_id"].as_str().unwrap_or("").to_string();
                    open.push((id, kind, at));
                }
                (Some("response_item"), Some("local_shell_call")) => {
                    let command: Vec<&str> = p["action"]["command"]
                        .as_array()
                        .map(|a| a.iter().filter_map(|c| c.as_str()).collect())
                        .unwrap_or_default();
                    facts.steps += 1;
                    let id = p["call_id"].as_str().unwrap_or("").to_string();
                    open.push((id, classify_command(&command.join(" ")), at));
                }
                (
                    Some("response_item"),
                    Some("function_call_output" | "custom_tool_call_output"),
                ) => {
                    let id = p["call_id"].as_str().unwrap_or("");
                    facts.last_answer_at = at.or(facts.last_answer_at);
                    open.retain(|(open_id, _, _)| open_id != id);
                }
                (Some("response_item"), Some("message")) if p["role"] == "user" => {
                    facts.last_answer_at = at.or(facts.last_answer_at);
                }
                _ => {}
            }
        }
        facts.tool_open = !open.is_empty();
        if let Some((_, kind, at)) = open.last() {
            facts.doing = *kind;
            facts.since = *at;
        } else if in_turn {
            facts.doing = Doing::Thinking;
            facts.since = facts.last_answer_at.or(turn_began);
        }
        facts
    }
}

fn super_parse_time(s: &str) -> Option<u64> {
    super::external::parse_time(s)
}

fn is_edit(tool: &str) -> bool {
    matches!(tool, "Edit" | "Write" | "MultiEdit" | "NotebookEdit")
}

/// Extensions of documents (as opposed to source code).
const DOCUMENTS: &[&str] = &[
    "md", "mdx", "markdown", "txt", "text", "rst", "adoc", "org", "tex", "bib", "doc", "docx",
    "odt", "rtf", "pages", "pdf", "pptx", "key", "xlsx", "numbers", "csv", "tsv", "srt", "vtt",
];

fn is_document(path: &str) -> bool {
    Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| DOCUMENTS.contains(&e.to_ascii_lowercase().as_str()))
}

/// The kind of work behind a Claude Code tool call.
pub fn classify_tool(name: &str, input: &Value) -> Doing {
    let path = input["file_path"]
        .as_str()
        .or(input["notebook_path"].as_str())
        .or(input["path"].as_str())
        .unwrap_or("");
    match name {
        "Edit" | "Write" | "MultiEdit" | "NotebookEdit" => {
            if is_document(path) {
                Doing::Writing
            } else {
                Doing::Coding
            }
        }
        "Read" | "NotebookRead" | "Grep" | "Glob" | "LS" | "ToolSearch" => Doing::Reading,
        "Bash" | "BashOutput" | "KillShell" | "Monitor" => {
            classify_command(input["command"].as_str().unwrap_or(""))
        }
        "WebFetch" | "WebSearch" => Doing::Browsing,
        "Task" | "Agent" => Doing::Delegating,
        "TodoWrite" | "TaskCreate" | "TaskUpdate" | "TaskList" | "EnterPlanMode" => Doing::Planning,
        "AskUserQuestion" | "ExitPlanMode" => Doing::Asking,
        other if other.starts_with("mcp__") => {
            let lower = other.to_ascii_lowercase();
            if lower.contains("browser") || lower.contains("fetch") || lower.contains("search") {
                Doing::Browsing
            } else {
                Doing::Talking
            }
        }
        "" => Doing::Thinking,
        _ => Doing::Running,
    }
}

fn classify_codex(name: &str, input: &Value) -> Doing {
    match name {
        "shell" | "exec_command" | "container.exec" | "shell_command" => {
            let command = match &input["command"] {
                Value::Array(parts) => parts
                    .iter()
                    .filter_map(|p| p.as_str())
                    .collect::<Vec<_>>()
                    .join(" "),
                Value::String(s) => s.clone(),
                _ => input["cmd"].as_str().unwrap_or("").to_string(),
            };
            classify_command(&command)
        }
        "apply_patch" => {
            let patch = input
                .as_str()
                .or(input["input"].as_str())
                .or(input["patch"].as_str())
                .unwrap_or("");
            let files: Vec<&str> = patch
                .lines()
                .filter_map(|l| {
                    l.strip_prefix("*** Update File: ")
                        .or(l.strip_prefix("*** Add File: "))
                })
                .collect();
            if !files.is_empty() && files.iter().all(|f| is_document(f.trim())) {
                Doing::Writing
            } else {
                Doing::Coding
            }
        }
        "web_search" | "web.run" => Doing::Browsing,
        "update_plan" => Doing::Planning,
        "spawn_agent" | "delegate" => Doing::Delegating,
        other if other.contains("__") || other.starts_with("mcp") => Doing::Talking,
        _ => Doing::Running,
    }
}

/// The kind of work behind a shell command.
pub fn classify_command(command: &str) -> Doing {
    let lower = command.to_ascii_lowercase();
    let words: Vec<&str> = lower
        .split(|c: char| c.is_whitespace() || c == ';' || c == '&' || c == '|')
        .filter(|w| !w.is_empty())
        .collect();
    let has = |w: &str| words.contains(&w);
    if [
        "test",
        "tests",
        "pytest",
        "jest",
        "vitest",
        "xcodebuild",
        "build",
        "check",
        "clippy",
        "tsc",
        "make",
        "gradle",
        "mvn",
        "ctest",
        "swiftc",
    ]
    .iter()
    .any(|w| has(w))
        || lower.contains("cargo test")
        || lower.contains("npm run")
    {
        return Doing::Testing;
    }
    if [
        "rg", "grep", "find", "ls", "cat", "head", "tail", "sed", "less", "wc",
    ]
    .iter()
    .any(|w| words.first() == Some(w))
    {
        return Doing::Reading;
    }
    if ["curl", "wget"].iter().any(|w| has(w)) {
        return Doing::Browsing;
    }
    if has("agonso") && (has("start") || has("move")) {
        return Doing::Delegating;
    }
    Doing::Running
}

// ───────────────────────────── hook marks ─────────────────────────────

/// What Claude Code told us through its `Notification` hook.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MarkKind {
    /// A permission prompt is showing.
    Permission,
    /// A question (form, elicitation) is showing.
    Question,
    /// Idle, waiting for the next prompt (not a question).
    Idle,
    #[serde(other)]
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mark {
    pub kind: MarkKind,
    pub at: u64,
}

impl Mark {
    /// Whether the session waits for the human, given the last answer the
    /// conversation recorded (a later answer clears the mark).
    pub fn waiting(&self, last_answer_at: Option<u64>) -> bool {
        matches!(self.kind, MarkKind::Permission | MarkKind::Question)
            && last_answer_at.is_none_or(|answered| answered < self.at)
            && now_secs().saturating_sub(self.at) < MARK_TTL_SECS
    }
}

/// Marks left by the hook, one small file per conversation.
#[derive(Debug, Clone)]
pub struct Marks {
    dir: PathBuf,
}

impl Marks {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Current marks by conversation id; old ones are removed.
    pub fn read(&self) -> HashMap<String, Mark> {
        let mut marks = HashMap::new();
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return marks;
        };
        let now = now_secs();
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(id) = path
                .file_stem()
                .and_then(|s| s.to_str())
                .filter(|s| is_conversation_id(s))
            else {
                continue;
            };
            let mark = std::fs::read(&path)
                .ok()
                .and_then(|b| serde_json::from_slice::<Mark>(&b).ok());
            match mark {
                Some(mark) if now.saturating_sub(mark.at) < MARK_TTL_SECS => {
                    marks.insert(id.to_string(), mark);
                }
                _ => {
                    let _ = std::fs::remove_file(&path);
                }
            }
        }
        marks
    }

    pub fn write(&self, id: &str, mark: Mark) -> std::io::Result<()> {
        if !is_conversation_id(id) {
            return Err(std::io::Error::other("not a conversation id"));
        }
        std::fs::create_dir_all(&self.dir)?;
        let tmp = self.dir.join(format!(".{id}.tmp"));
        std::fs::write(&tmp, serde_json::to_vec(&mark)?)?;
        std::fs::rename(tmp, self.dir.join(format!("{id}.json")))
    }
}

fn is_conversation_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 80
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// Handle one Claude Code hook call (`agonso activity --hook`, JSON on
/// stdin). Only the kind of notification and the time are kept: never its
/// message.
pub fn record_hook(marks: &Marks, input: &Value) -> std::io::Result<()> {
    let Some(id) = input["session_id"].as_str() else {
        return Ok(());
    };
    let event = input["hook_event_name"].as_str().unwrap_or("Notification");
    let kind = match event {
        "Notification" => {
            let explicit = input["notification_type"].as_str().unwrap_or("");
            let message = input["message"].as_str().unwrap_or("").to_ascii_lowercase();
            match explicit {
                "permission_prompt" => MarkKind::Permission,
                "elicitation_dialog" => MarkKind::Question,
                "idle_prompt" => MarkKind::Idle,
                _ if message.contains("permission") => MarkKind::Permission,
                _ if message.contains("waiting for your input") => MarkKind::Idle,
                _ => MarkKind::Other,
            }
        }
        // A prompt or the end of a turn answers any question.
        _ => MarkKind::Idle,
    };
    marks.write(
        id,
        Mark {
            kind,
            at: now_secs(),
        },
    )
}

/// The project folder's name, which is all the circle sees of a path.
pub fn project_name(cwd: &str) -> String {
    Path::new(cwd)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn lines(values: &[Value]) -> Vec<String> {
        values.iter().map(|v| v.to_string()).collect()
    }

    fn assistant_tool(id: &str, name: &str, input: Value, at: &str) -> Value {
        json!({"type":"assistant","timestamp":at,"message":{"content":[
            {"type":"tool_use","id":id,"name":name,"input":input}]}})
    }

    fn result(id: &str, at: &str) -> Value {
        json!({"type":"user","timestamp":at,"message":{"content":[
            {"type":"tool_result","tool_use_id":id}]}})
    }

    #[test]
    fn claude_tail_tells_coding_documents_and_helpers() {
        let facts = TailFacts::from_claude(&lines(&[
            json!({"type":"user","timestamp":"2026-12-17T10:00:00Z","message":{"content":"go"}}),
            assistant_tool(
                "a",
                "Edit",
                json!({"file_path":"/x/src/main.rs"}),
                "2026-12-17T10:00:05Z",
            ),
            result("a", "2026-12-17T10:00:06Z"),
            assistant_tool("b", "Task", json!({}), "2026-12-17T10:00:07Z"),
            assistant_tool("c", "Task", json!({}), "2026-12-17T10:00:07Z"),
            assistant_tool(
                "d",
                "Write",
                json!({"file_path":"/x/README.md"}),
                "2026-12-17T10:00:08Z",
            ),
        ]));
        assert_eq!(facts.doing, Doing::Writing);
        assert_eq!(facts.helpers, 2);
        assert_eq!(facts.steps, 4);
        assert_eq!(facts.edits, 2);
        assert!(facts.tool_open && !facts.asks);
    }

    #[test]
    fn claude_tail_sees_open_questions_and_thinking() {
        let asking = TailFacts::from_claude(&lines(&[assistant_tool(
            "q",
            "AskUserQuestion",
            json!({}),
            "2026-12-17T10:00:00Z",
        )]));
        assert!(asking.asks);
        assert_eq!(asking.doing, Doing::Asking);

        let thinking = TailFacts::from_claude(&lines(&[
            assistant_tool(
                "a",
                "Bash",
                json!({"command":"cargo test"}),
                "2026-12-17T10:00:00Z",
            ),
            result("a", "2026-12-17T10:01:00Z"),
        ]));
        assert_eq!(thinking.doing, Doing::Thinking);
        assert!(!thinking.tool_open);
        assert_eq!(
            thinking.last_answer_at,
            super_parse_time("2026-12-17T10:01:00Z")
        );

        let idle = TailFacts::from_claude(&lines(&[json!({"type":"assistant",
            "message":{"content":[{"type":"text","text":"done"}]}})]));
        assert_eq!(idle.doing, Doing::Idle);
    }

    #[test]
    fn commands_are_classified() {
        assert_eq!(classify_command("cargo test -p x"), Doing::Testing);
        assert_eq!(
            classify_command("xcodebuild -scheme A build"),
            Doing::Testing
        );
        assert_eq!(classify_command("rg foo src"), Doing::Reading);
        assert_eq!(classify_command("git commit -m x"), Doing::Running);
        assert_eq!(
            classify_command("agonso agent start codex --on studio"),
            Doing::Delegating
        );
        assert_eq!(classify_tool("WebSearch", &Value::Null), Doing::Browsing);
        assert_eq!(
            classify_tool("mcp__agonso__sessions_list", &Value::Null),
            Doing::Talking
        );
    }

    #[test]
    fn codex_tail_tracks_calls_and_turns() {
        let facts = TailFacts::from_codex(&lines(&[
            json!({"type":"event_msg","payload":{"type":"task_started"}}),
            json!({"type":"response_item","payload":{"type":"function_call","name":"apply_patch",
                "call_id":"1","arguments":"*** Begin Patch\n*** Update File: docs/a.md\n"}}),
        ]));
        assert_eq!(facts.doing, Doing::Writing);
        let done = TailFacts::from_codex(&lines(&[
            json!({"type":"event_msg","payload":{"type":"task_started"}}),
            json!({"type":"event_msg","payload":{"type":"task_complete"}}),
        ]));
        assert_eq!(done.doing, Doing::Idle);
    }

    #[test]
    fn hook_marks_keep_no_text_and_expire_on_answers() {
        let dir = tempfile::tempdir().unwrap();
        let marks = Marks::new(dir.path().join("claude"));
        record_hook(
            &marks,
            &json!({"session_id":"abc-1","hook_event_name":"Notification",
                "message":"Claude needs your permission to use Bash: rm -rf secret"}),
        )
        .unwrap();
        let text = std::fs::read_to_string(dir.path().join("claude/abc-1.json")).unwrap();
        assert!(!text.contains("secret") && !text.contains("Bash"));
        let mark = marks.read()["abc-1"];
        assert_eq!(mark.kind, MarkKind::Permission);
        assert!(mark.waiting(None));
        assert!(mark.waiting(Some(mark.at - 5)));
        assert!(!mark.waiting(Some(mark.at + 1)));
        // Ids that could leave the folder are refused.
        assert!(
            record_hook(
                &marks,
                &json!({"session_id":"../x","hook_event_name":"Notification"})
            )
            .is_err()
        );
    }

    #[test]
    fn unknown_kinds_from_newer_machines_still_parse() {
        let s: SessionActivity = serde_json::from_value(json!({
            "id":"agonso:1","agent":"x","origin":"agonso","project":"p",
            "state":"hibernating","doing":"juggling","updated_at":1
        }))
        .unwrap();
        assert_eq!(s.state, ActivityState::Other);
        assert_eq!(s.doing, Doing::Other);
    }
}
