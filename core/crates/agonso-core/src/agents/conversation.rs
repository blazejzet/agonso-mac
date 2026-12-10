//! Where agent CLIs keep their conversations, so a session can continue on
//! another machine (see [`crate::projects::handoff`]).
//!
//! Each agent stores conversations differently; a [`ConversationStore`]
//! knows one layout: how to find the conversation a session in a folder
//! produced, where its files belong on the target machine, and how to resume
//! it. Agents without a store still move: the new session starts fresh with
//! a summary of the old session's last output.

use std::{
    path::{Path, PathBuf},
    time::{Duration, UNIX_EPOCH},
};

use serde::{Deserialize, Serialize};

/// A conversation found on disk.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Conversation {
    /// Id the agent resumes by.
    pub id: String,
    /// Files and folders that make up the conversation, relative to the
    /// user's home directory.
    pub paths: Vec<PathBuf>,
}

/// One agent's conversation layout.
pub trait ConversationStore: Send + Sync {
    /// The conversation of a session that ran in `cwd` and was active after
    /// `since` (unix seconds). `home` is the user's home directory.
    fn find(&self, home: &Path, cwd: &Path, since: u64) -> Option<Conversation>;
    /// Where a conversation file (relative to home) goes when the project
    /// moves from `from_cwd` to `to_cwd`.
    fn relocate(&self, rel: &Path, _from_cwd: &Path, _to_cwd: &Path) -> PathBuf {
        rel.to_path_buf()
    }
    /// Arguments that resume conversation `id`.
    fn resume_args(&self, id: &str) -> Vec<String>;
    /// Arguments that continue conversation `id` as a new conversation,
    /// leaving the original to whoever still has it open.
    fn fork_args(&self, _id: &str) -> Option<Vec<String>> {
        None
    }
}

/// Claude Code: `~/.claude/projects/<cwd with every non-alphanumeric
/// character replaced by '-'>/<id>.jsonl`, plus `<id>/` (subagents, tool
/// results) and the project's `memory/`.
pub struct ClaudeCodeStore;

impl ClaudeCodeStore {
    pub fn project_dir(cwd: &Path) -> PathBuf {
        let escaped: String = cwd
            .to_string_lossy()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        PathBuf::from(".claude/projects").join(escaped)
    }
}

impl ConversationStore for ClaudeCodeStore {
    fn find(&self, home: &Path, cwd: &Path, since: u64) -> Option<Conversation> {
        let rel_dir = Self::project_dir(cwd);
        let dir = home.join(&rel_dir);
        let newest = std::fs::read_dir(&dir)
            .ok()?
            .filter_map(|e| e.ok())
            .filter(|e| e.path().extension().is_some_and(|x| x == "jsonl"))
            .filter_map(|e| Some((modified(&e.path())?, e.path())))
            .filter(|(at, _)| *at + 5 >= since)
            .max_by_key(|(at, _)| *at)?
            .1;
        let id = newest.file_stem()?.to_string_lossy().to_string();
        let mut paths = vec![rel_dir.join(format!("{id}.jsonl"))];
        for extra in [rel_dir.join(&id), rel_dir.join("memory")] {
            if home.join(&extra).is_dir() {
                paths.push(extra);
            }
        }
        Some(Conversation { id, paths })
    }

    fn relocate(&self, rel: &Path, _from_cwd: &Path, to_cwd: &Path) -> PathBuf {
        // `.claude/projects/<source folder>/rest` → `.../<target folder>/rest`
        // (the source folder may be spelled resolved or not).
        match rel.strip_prefix(".claude/projects") {
            Ok(rest) => {
                let mut parts = rest.components();
                parts.next();
                Self::project_dir(to_cwd).join(parts.as_path())
            }
            Err(_) => rel.to_path_buf(),
        }
    }

    fn resume_args(&self, id: &str) -> Vec<String> {
        vec!["--resume".into(), id.into()]
    }

    fn fork_args(&self, id: &str) -> Option<Vec<String>> {
        Some(vec!["--resume".into(), id.into(), "--fork-session".into()])
    }
}

/// Codex: `~/.codex/sessions/YYYY/MM/DD/rollout-<time>-<id>.jsonl`, whose
/// first line (`session_meta`) records the id and working directory.
pub struct CodexStore;

impl ConversationStore for CodexStore {
    fn find(&self, home: &Path, cwd: &Path, since: u64) -> Option<Conversation> {
        let root = home.join(".codex/sessions");
        let mut best: Option<(u64, PathBuf, String)> = None;
        for entry in walkdir::WalkDir::new(&root)
            .max_depth(4)
            .into_iter()
            .filter_map(|e| e.ok())
        {
            let path = entry.path();
            if path.extension().is_none_or(|x| x != "jsonl") {
                continue;
            }
            let Some(at) = modified(path) else { continue };
            if at + 5 < since || best.as_ref().is_some_and(|(b, _, _)| *b >= at) {
                continue;
            }
            if let Some(id) = codex_session_for(path, cwd) {
                best = Some((at, path.to_path_buf(), id));
            }
        }
        let (_, path, id) = best?;
        Some(Conversation {
            id,
            paths: vec![path.strip_prefix(home).ok()?.to_path_buf()],
        })
    }

    fn resume_args(&self, id: &str) -> Vec<String> {
        vec!["resume".into(), id.into()]
    }

    fn fork_args(&self, id: &str) -> Option<Vec<String>> {
        Some(vec!["fork".into(), id.into()])
    }
}

/// The session id in a Codex rollout file, if it ran in `cwd`.
fn codex_session_for(path: &Path, cwd: &Path) -> Option<String> {
    use std::io::BufRead;
    let file = std::fs::File::open(path).ok()?;
    let mut line = String::new();
    std::io::BufReader::new(file).read_line(&mut line).ok()?;
    let meta: serde_json::Value = serde_json::from_str(&line).ok()?;
    let payload = meta.get("payload")?;
    let ran_in = payload.get("cwd")?.as_str()?;
    (Path::new(ran_in) == cwd).then(|| payload.get("id")?.as_str().map(String::from))?
}

fn modified(path: &Path) -> Option<u64> {
    std::fs::metadata(path)
        .ok()?
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d: Duration| d.as_secs())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_layout() {
        let home = tempfile::tempdir().unwrap();
        let cwd = Path::new("/Users/me/Code/agonso.com");
        let rel = ClaudeCodeStore::project_dir(cwd);
        assert_eq!(rel, Path::new(".claude/projects/-Users-me-Code-agonso-com"));
        let dir = home.path().join(&rel);
        std::fs::create_dir_all(dir.join("abc/subagents")).unwrap();
        std::fs::create_dir_all(dir.join("memory")).unwrap();
        std::fs::write(dir.join("abc.jsonl"), "{}").unwrap();
        let found = ClaudeCodeStore.find(home.path(), cwd, 0).unwrap();
        assert_eq!(found.id, "abc");
        assert_eq!(found.paths.len(), 3);
        let moved = ClaudeCodeStore.relocate(
            &found.paths[0],
            cwd,
            Path::new("/Users/studio/Code/agonso.com"),
        );
        assert_eq!(
            moved,
            Path::new(".claude/projects/-Users-studio-Code-agonso-com/abc.jsonl")
        );
        assert_eq!(ClaudeCodeStore.resume_args("abc"), ["--resume", "abc"]);
        // A conversation older than the session isn't picked.
        assert!(
            ClaudeCodeStore
                .find(home.path(), cwd, u64::MAX / 2)
                .is_none()
        );
    }

    #[test]
    fn codex_layout() {
        let home = tempfile::tempdir().unwrap();
        let day = home.path().join(".codex/sessions/2026/11/25");
        std::fs::create_dir_all(&day).unwrap();
        std::fs::write(
            day.join("rollout-2026-11-25T10-00-00-u1.jsonl"),
            r#"{"type":"session_meta","payload":{"id":"u1","cwd":"/w/shop"}}"#,
        )
        .unwrap();
        std::fs::write(
            day.join("rollout-2026-11-25T10-00-01-u2.jsonl"),
            r#"{"type":"session_meta","payload":{"id":"u2","cwd":"/w/other"}}"#,
        )
        .unwrap();
        let found = CodexStore
            .find(home.path(), Path::new("/w/shop"), 0)
            .unwrap();
        assert_eq!(found.id, "u1");
        assert_eq!(
            found.paths,
            [PathBuf::from(
                ".codex/sessions/2026/11/25/rollout-2026-11-25T10-00-00-u1.jsonl"
            )]
        );
    }
}
