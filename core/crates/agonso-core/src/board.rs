//! A machine's board: notes other machines (and their agents) leave here.
//!
//! Every machine has one. For an isolated machine (see [`crate::isolation`])
//! it is the only way in: an agent elsewhere can only leave a note (a task, a
//! question, a thread) or answer one, and a process on this machine can read
//! the notes, take them, answer and mark them done.
//!
//! A note is text an agent or a person wrote *for* the board, so it is kept
//! and shown as written (cleaned of control and invisible characters). What
//! the circle sees in status answers is [`BoardSummary`]: who wrote what kind
//! of note when, never the text.

use std::{
    collections::{HashMap, VecDeque},
    path::PathBuf,
    sync::Mutex,
};

use anyhow::{Result, bail, ensure};
use serde::{Deserialize, Serialize};

use crate::{
    MachineId,
    net::sanitize::{clean_text, is_token},
    util::{read_json, write_json},
};

/// Longest note, in characters.
pub const MAX_TEXT: usize = 8000;
/// Notes kept on one board; the oldest finished threads go first.
pub const MAX_NOTES: usize = 1000;
/// Notes in a status summary.
pub const MAX_SUMMARY: usize = 120;
/// Notes one machine may leave per minute.
const PER_MINUTE: usize = 30;

/// What a note is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoteKind {
    /// Work for this machine.
    Task,
    /// Something to answer.
    Question,
    /// A conversation.
    Thread,
    /// An answer to one of the above (`reply_to`).
    Reply,
    #[serde(other)]
    Other,
}

/// Where a task, question or thread stands. Replies are always `open`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NoteState {
    #[default]
    Open,
    /// Waits for someone who may approve on this machine (see
    /// `board_ask_first`) before its agent starts on it.
    Asking,
    /// Someone on this machine works on it.
    Taken,
    Done,
    /// Dropped without being done.
    Closed,
    #[serde(other)]
    Other,
}

impl NoteState {
    pub fn is_finished(self) -> bool {
        matches!(self, NoteState::Done | NoteState::Closed)
    }
}

/// A note on a board.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Note {
    pub id: String,
    pub kind: NoteKind,
    /// The machine whose agent or person wrote it.
    pub author: MachineId,
    /// The agent that wrote it (`claude-code`, `codex`, …), if one did.
    #[serde(default)]
    pub agent: Option<String>,
    /// The note this one answers.
    #[serde(default)]
    pub reply_to: Option<String>,
    pub text: String,
    #[serde(default)]
    pub state: NoteState,
    /// Answers so far (tasks, questions, threads).
    #[serde(default)]
    pub replies: u32,
    pub created_at: u64,
    pub updated_at: u64,
    /// The machine whose person approved it for this machine's agent.
    #[serde(default)]
    pub approved_by: Option<MachineId>,
}

/// A note as it is asked for.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NewNote {
    pub kind: NoteKind,
    pub text: String,
    #[serde(default)]
    pub reply_to: Option<String>,
    #[serde(default)]
    pub agent: Option<String>,
}

/// A note without its text, for the circle's status answers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NoteMeta {
    pub id: String,
    pub kind: NoteKind,
    pub author: MachineId,
    #[serde(default)]
    pub agent: Option<String>,
    #[serde(default)]
    pub reply_to: Option<String>,
    #[serde(default)]
    pub state: NoteState,
    #[serde(default)]
    pub replies: u32,
    pub created_at: u64,
    pub updated_at: u64,
}

/// What a board holds, without text.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BoardSummary {
    /// Most recently changed first.
    pub notes: Vec<NoteMeta>,
}

impl From<&Note> for NoteMeta {
    fn from(note: &Note) -> Self {
        NoteMeta {
            id: note.id.clone(),
            kind: note.kind,
            author: note.author,
            agent: note.agent.clone(),
            reply_to: note.reply_to.clone(),
            state: note.state,
            replies: note.replies,
            created_at: note.created_at,
            updated_at: note.updated_at,
        }
    }
}

/// This machine's board, kept in a file.
pub struct Board {
    path: PathBuf,
    notes: Mutex<Vec<Note>>,
    /// When each machine left its recent notes.
    recent: Mutex<HashMap<MachineId, VecDeque<u64>>>,
}

impl Board {
    pub fn load(path: PathBuf) -> Result<Self> {
        let notes: Vec<Note> = read_json(&path)?.unwrap_or_default();
        Ok(Self {
            path,
            notes: Mutex::new(notes),
            recent: Mutex::new(HashMap::new()),
        })
    }

    /// Leave a note (or an answer, with `reply_to`) from `author`.
    pub fn post(&self, author: MachineId, new: NewNote, now: u64) -> Result<Note> {
        let text = clean_text(new.text.trim(), MAX_TEXT);
        ensure!(!text.trim().is_empty(), "a note needs text");
        ensure!(
            new.text.chars().count() <= MAX_TEXT,
            "a note may be at most {MAX_TEXT} characters"
        );
        let agent = new.agent.filter(|a| is_token(a) && a.len() <= 40);
        self.check_rate(author, now)?;
        let mut notes = self.notes.lock().unwrap();
        let (kind, reply_to) = match new.reply_to.as_deref() {
            Some(parent) => {
                let Some(parent) = notes
                    .iter_mut()
                    .find(|n| n.id == parent && n.kind != NoteKind::Reply)
                else {
                    bail!("there is no note '{parent}' on this board to answer");
                };
                parent.replies = parent.replies.saturating_add(1);
                parent.updated_at = now;
                (NoteKind::Reply, Some(parent.id.clone()))
            }
            None => match new.kind {
                NoteKind::Task | NoteKind::Question | NoteKind::Thread => (new.kind, None),
                _ => bail!("a new note is a task, a question or a thread"),
            },
        };
        let note = Note {
            id: hex::encode(rand::random::<[u8; 6]>()),
            kind,
            author,
            agent,
            reply_to,
            text,
            state: NoteState::Open,
            replies: 0,
            created_at: now,
            updated_at: now,
            approved_by: None,
        };
        notes.push(note.clone());
        prune(&mut notes);
        self.save(&notes)?;
        Ok(note)
    }

    /// Change where a task, question or thread stands.
    pub fn mark(&self, id: &str, state: NoteState, now: u64) -> Result<Note> {
        ensure!(state != NoteState::Other, "unknown state");
        let mut notes = self.notes.lock().unwrap();
        let Some(note) = notes.iter_mut().find(|n| n.id == id) else {
            bail!("there is no note '{id}' on this board");
        };
        ensure!(
            note.kind != NoteKind::Reply,
            "an answer has no state of its own"
        );
        note.state = state;
        note.updated_at = now;
        let note = note.clone();
        self.save(&notes)?;
        Ok(note)
    }

    /// Approve (or decline) a note that waits for approval: it goes back to
    /// `open` for this machine's agent, or is `closed`.
    pub fn approve(&self, id: &str, by: MachineId, approve: bool, now: u64) -> Result<Note> {
        let mut notes = self.notes.lock().unwrap();
        let Some(note) = notes.iter_mut().find(|n| n.id == id) else {
            bail!("there is no note '{id}' on this board");
        };
        ensure!(
            note.state == NoteState::Asking,
            "note '{id}' doesn't wait for approval"
        );
        if approve {
            note.state = NoteState::Open;
            note.approved_by = Some(by);
        } else {
            note.state = NoteState::Closed;
        }
        note.updated_at = now;
        let note = note.clone();
        self.save(&notes)?;
        Ok(note)
    }

    /// Notes changed at or after `since`; with `thread`, only that note and
    /// its answers. Oldest first.
    pub fn list(&self, since: u64, thread: Option<&str>) -> Vec<Note> {
        let notes = self.notes.lock().unwrap();
        let mut out: Vec<Note> = notes
            .iter()
            .filter(|n| n.updated_at >= since)
            .filter(|n| thread.is_none_or(|t| n.id == t || n.reply_to.as_deref() == Some(t)))
            .cloned()
            .collect();
        out.sort_by_key(|n| (n.created_at, n.id.clone()));
        out
    }

    /// The board without text, most recently changed first.
    pub fn summary(&self) -> BoardSummary {
        let notes = self.notes.lock().unwrap();
        let mut metas: Vec<NoteMeta> = notes.iter().map(NoteMeta::from).collect();
        metas.sort_by(|a, b| b.updated_at.cmp(&a.updated_at).then(a.id.cmp(&b.id)));
        metas.truncate(MAX_SUMMARY);
        BoardSummary { notes: metas }
    }

    fn check_rate(&self, author: MachineId, now: u64) -> Result<()> {
        let mut recent = self.recent.lock().unwrap();
        let times = recent.entry(author).or_default();
        while times.front().is_some_and(|t| now.saturating_sub(*t) >= 60) {
            times.pop_front();
        }
        ensure!(
            times.len() < PER_MINUTE,
            "too many notes from this machine; try again in a minute"
        );
        times.push_back(now);
        Ok(())
    }

    fn save(&self, notes: &[Note]) -> Result<()> {
        write_json(&self.path, &notes)
    }
}

/// Keep at most [`MAX_NOTES`]: first drop whole finished threads, oldest
/// first, then the oldest notes of all.
fn prune(notes: &mut Vec<Note>) {
    while notes.len() > MAX_NOTES {
        let finished = notes
            .iter()
            .filter(|n| n.kind != NoteKind::Reply && n.state.is_finished())
            .min_by_key(|n| n.updated_at)
            .map(|n| n.id.clone());
        let root =
            finished.unwrap_or_else(|| notes[0].reply_to.clone().unwrap_or(notes[0].id.clone()));
        let before = notes.len();
        notes.retain(|n| n.id != root && n.reply_to.as_deref() != Some(root.as_str()));
        if notes.len() == before {
            notes.remove(0);
        }
    }
}

/// Notes as text for a terminal or an agent: each task, question or thread
/// with its answers below it. `name` gives a machine's name.
pub fn render(notes: &[Note], now: u64, name: impl Fn(&MachineId) -> String) -> String {
    let mut out = String::new();
    let line = |out: &mut String, note: &Note, indent: &str| {
        let mut head = format!(
            "{indent}[{} {}] from {}",
            kind_word(note.kind),
            note.id,
            name(&note.author)
        );
        if let Some(agent) = &note.agent {
            head.push_str(&format!(" ({agent})"));
        }
        if note.kind != NoteKind::Reply {
            head.push_str(&format!(" · {}", state_word(note.state)));
            if note.replies > 0 {
                head.push_str(&format!(
                    " · {} answer{}",
                    note.replies,
                    if note.replies == 1 { "" } else { "s" }
                ));
            }
        }
        head.push_str(&format!(" · {}\n", ago(now, note.created_at)));
        out.push_str(&head);
        for text in note.text.lines() {
            out.push_str(&format!("{indent}  {text}\n"));
        }
    };
    let ids: std::collections::HashSet<&str> = notes.iter().map(|n| n.id.as_str()).collect();
    for note in notes.iter().filter(|n| n.kind != NoteKind::Reply) {
        line(&mut out, note, "");
        for reply in notes
            .iter()
            .filter(|n| n.reply_to.as_deref() == Some(note.id.as_str()))
        {
            line(&mut out, reply, "  ↳ ");
        }
    }
    // Answers whose note is not in this list (read with `since`).
    for reply in notes.iter().filter(|n| {
        n.kind == NoteKind::Reply && n.reply_to.as_deref().is_none_or(|r| !ids.contains(r))
    }) {
        let mut text = String::new();
        line(&mut text, reply, "");
        out.push_str(&text.replacen(
            "[answer ",
            &format!("[answer to {} · ", reply.reply_to.as_deref().unwrap_or("?")),
            1,
        ));
    }
    out
}

fn kind_word(kind: NoteKind) -> &'static str {
    match kind {
        NoteKind::Task => "task",
        NoteKind::Question => "question",
        NoteKind::Thread => "thread",
        NoteKind::Reply => "answer",
        NoteKind::Other => "note",
    }
}

fn state_word(state: NoteState) -> &'static str {
    match state {
        NoteState::Open => "open",
        NoteState::Asking => "waits for approval",
        NoteState::Taken => "taken",
        NoteState::Done => "done",
        NoteState::Closed => "closed",
        NoteState::Other => "?",
    }
}

fn ago(now: u64, at: u64) -> String {
    let secs = now.saturating_sub(at);
    match secs {
        0..60 => "just now".into(),
        60..3600 => format!("{} min ago", secs / 60),
        3600..86400 => format!("{} h ago", secs / 3600),
        _ => format!("{} d ago", secs / 86400),
    }
}

/// Make notes received from another machine safe to show and store.
pub fn sanitize_notes(notes: &mut Vec<Note>) {
    notes.truncate(MAX_NOTES);
    notes.retain_mut(|note| {
        note.text = clean_text(&note.text, MAX_TEXT);
        note.agent = note.agent.take().filter(|a| is_token(a) && a.len() <= 40);
        is_token(&note.id)
            && note.id.len() <= 32
            && note
                .reply_to
                .as_deref()
                .is_none_or(|r| is_token(r) && r.len() <= 32)
    });
}

/// Make a summary received from another machine safe to store.
pub fn sanitize_summary(summary: &mut BoardSummary) {
    summary.notes.truncate(MAX_SUMMARY);
    summary.notes.retain_mut(|note| {
        note.agent = note.agent.take().filter(|a| is_token(a) && a.len() <= 40);
        is_token(&note.id)
            && note.id.len() <= 32
            && note
                .reply_to
                .as_deref()
                .is_none_or(|r| is_token(r) && r.len() <= 32)
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn machine(n: u8) -> MachineId {
        iroh::SecretKey::from_bytes(&[n; 32]).public()
    }

    fn board() -> (tempfile::TempDir, Board) {
        let dir = tempfile::tempdir().unwrap();
        let board = Board::load(dir.path().join("board.json")).unwrap();
        (dir, board)
    }

    fn new(kind: NoteKind, text: &str) -> NewNote {
        NewNote {
            kind,
            text: text.into(),
            reply_to: None,
            agent: Some("claude-code".into()),
        }
    }

    #[test]
    fn notes_answers_and_states() {
        let (dir, board) = board();
        let task = board
            .post(machine(1), new(NoteKind::Task, "build the shop"), 10)
            .unwrap();
        assert_eq!(task.kind, NoteKind::Task);
        let mut answer = new(NoteKind::Thread, "on it\u{200B}");
        answer.reply_to = Some(task.id.clone());
        let reply = board.post(machine(2), answer, 20).unwrap();
        assert_eq!(reply.kind, NoteKind::Reply);
        assert_eq!(reply.text, "on it");
        board.mark(&task.id, NoteState::Done, 30).unwrap();
        assert!(board.mark(&reply.id, NoteState::Done, 31).is_err());

        let thread = board.list(0, Some(&task.id));
        assert_eq!(thread.len(), 2);
        assert_eq!(thread[0].replies, 1);
        assert_eq!(thread[0].state, NoteState::Done);
        assert_eq!(board.list(25, None).len(), 1);
        assert!(board.summary().notes.iter().all(|n| n.id.len() == 12));

        // Kept across restarts.
        let again = Board::load(dir.path().join("board.json")).unwrap();
        assert_eq!(again.list(0, None).len(), 2);
    }

    #[test]
    fn a_note_waits_for_approval() {
        let (_dir, board) = board();
        let task = board
            .post(machine(1), new(NoteKind::Task, "deploy"), 10)
            .unwrap();
        // Only a note that asks can be approved.
        assert!(board.approve(&task.id, machine(9), true, 11).is_err());
        board.mark(&task.id, NoteState::Asking, 11).unwrap();
        let approved = board.approve(&task.id, machine(9), true, 12).unwrap();
        assert_eq!(approved.state, NoteState::Open);
        assert_eq!(approved.approved_by, Some(machine(9)));
        assert!(board.approve(&task.id, machine(9), true, 13).is_err());

        let other = board
            .post(machine(1), new(NoteKind::Question, "rm -rf?"), 20)
            .unwrap();
        board.mark(&other.id, NoteState::Asking, 21).unwrap();
        let declined = board.approve(&other.id, machine(9), false, 22).unwrap();
        assert_eq!(declined.state, NoteState::Closed);
        assert_eq!(declined.approved_by, None);
    }

    #[test]
    fn refuses_what_is_not_a_note() {
        let (_dir, board) = board();
        assert!(
            board
                .post(machine(1), new(NoteKind::Task, "  "), 1)
                .is_err()
        );
        assert!(
            board
                .post(machine(1), new(NoteKind::Reply, "hi"), 1)
                .is_err()
        );
        let mut orphan = new(NoteKind::Reply, "hi");
        orphan.reply_to = Some("nothere".into());
        assert!(board.post(machine(1), orphan, 1).is_err());
        let long = "x".repeat(MAX_TEXT + 1);
        assert!(
            board
                .post(machine(1), new(NoteKind::Task, &long), 1)
                .is_err()
        );
    }

    #[test]
    fn one_machine_cannot_flood_it() {
        let (_dir, board) = board();
        for i in 0..PER_MINUTE {
            board
                .post(machine(1), new(NoteKind::Thread, &format!("n{i}")), 100)
                .unwrap();
        }
        assert!(
            board
                .post(machine(1), new(NoteKind::Thread, "more"), 110)
                .is_err()
        );
        assert!(
            board
                .post(machine(2), new(NoteKind::Thread, "other"), 110)
                .is_ok()
        );
        assert!(
            board
                .post(machine(1), new(NoteKind::Thread, "later"), 161)
                .is_ok()
        );
    }

    #[test]
    fn prunes_finished_threads_first() {
        let mut notes: Vec<Note> = (0..MAX_NOTES + 1)
            .map(|i| Note {
                id: format!("n{i}"),
                kind: NoteKind::Task,
                author: machine(1),
                agent: None,
                reply_to: None,
                text: "t".into(),
                state: if i == 500 {
                    NoteState::Done
                } else {
                    NoteState::Open
                },
                replies: 0,
                created_at: i as u64,
                updated_at: i as u64,
                approved_by: None,
            })
            .collect();
        prune(&mut notes);
        assert_eq!(notes.len(), MAX_NOTES);
        assert!(!notes.iter().any(|n| n.id == "n500"));
        assert!(notes.iter().any(|n| n.id == "n0"));
    }
}
