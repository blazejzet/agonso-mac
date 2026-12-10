//! Pointing agents at the workshop through their instruction files
//! (`CLAUDE.md`, `AGENTS.md`). The text lives in a marked block that is
//! replaced on every update and never touches the rest of the file.

use std::path::{Path, PathBuf};

use anyhow::Result;

const BEGIN: &str = "<!-- agonso:workshop -->";
const END: &str = "<!-- /agonso:workshop -->";

/// Instructions for agents, mentioning the workshop directory.
pub fn agent_instructions(dir: &str) -> String {
    format!(
        "## Agonso workshop\n\n\
         Shared scripts, tools and skills for all of my machines live in `{dir}`.\n\
         - Before writing a new helper script, check the workshop for an existing one.\n\
         - When you write a reusable tool, save it there so other machines and agents can use it.\n\
         - Never put secrets (keys, tokens, passwords) in the workshop; they are blocked from syncing.\n\
         - Every version is kept on every machine: version N of `tools/x.sh` is\n\
           `{dir}/.versions/tools/x@vN.sh`. Pin a version when you depend on its behavior.\n\
         - Scripts that came from another machine run once approved (`agonso workshop approve <path>`,\n\
           or automatically with `agonso config set workshop-auto-approve on`).\n\
         - If the `agonso` MCP server is available, prefer its `workshop_*` tools."
    )
}

/// Insert or replace the marked block in `file`. Returns `true` if the file changed.
pub fn upsert_block(file: &Path, dir: &str) -> Result<bool> {
    upsert_marked(file, BEGIN, END, &agent_instructions(dir))
}

/// Insert or replace the text between `begin` and `end` markers in `file`
/// (appended when absent); the rest of the file is left alone.
pub fn upsert_marked(file: &Path, begin: &str, end: &str, body: &str) -> Result<bool> {
    let block = format!("{begin}\n{}\n{end}\n", body.trim_end());
    let current = std::fs::read_to_string(file).unwrap_or_default();
    let updated = match (current.find(begin), current.find(end)) {
        (Some(start), Some(stop)) if stop > start => {
            format!(
                "{}{}{}",
                &current[..start],
                block,
                current[stop + end.len()..].trim_start_matches('\n')
            )
        }
        _ if current.trim().is_empty() => block,
        _ => format!("{}\n\n{}", current.trim_end(), block),
    };
    if updated == current {
        return Ok(false);
    }
    if let Some(parent) = file.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(file, updated)?;
    Ok(true)
}

/// Remove the marked block from `file`. Returns `true` if it was there.
pub fn remove_marked(file: &Path, begin: &str, end: &str) -> Result<bool> {
    let Ok(current) = std::fs::read_to_string(file) else {
        return Ok(false);
    };
    let (Some(start), Some(stop)) = (current.find(begin), current.find(end)) else {
        return Ok(false);
    };
    if stop < start {
        return Ok(false);
    }
    let before = current[..start].trim_end_matches('\n');
    let after = current[stop + end.len()..].trim_start_matches('\n');
    let updated = match (before.is_empty(), after.is_empty()) {
        (true, _) => after.to_string(),
        (false, true) => format!("{before}\n"),
        (false, false) => format!("{before}\n\n{after}"),
    };
    std::fs::write(file, updated)?;
    Ok(true)
}

/// Global instruction files of installed agents (only where the agent's
/// config directory exists; Claude Code's is created if nothing else is found).
pub fn global_instruction_files() -> Vec<PathBuf> {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return Vec::new();
    };
    let candidates = [
        (home.join(".claude"), "CLAUDE.md"),
        (home.join(".codex"), "AGENTS.md"),
        (home.join(".config/opencode"), "AGENTS.md"),
        (home.join(".gemini"), "GEMINI.md"),
    ];
    let mut files: Vec<PathBuf> = candidates
        .iter()
        .filter(|(dir, _)| dir.is_dir())
        .map(|(dir, name)| dir.join(name))
        .collect();
    if files.is_empty() {
        files.push(home.join(".claude/CLAUDE.md"));
    }
    files
}

/// Instruction files for a project directory.
pub fn project_instruction_files(project: &Path) -> Vec<PathBuf> {
    vec![project.join("CLAUDE.md"), project.join("AGENTS.md")]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn block_is_replaced_not_duplicated() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("CLAUDE.md");
        std::fs::write(&file, "# Project\n\nKeep this.\n").unwrap();
        assert!(upsert_block(&file, "/w1").unwrap());
        assert!(!upsert_block(&file, "/w1").unwrap());
        assert!(upsert_block(&file, "/w2").unwrap());
        let text = std::fs::read_to_string(&file).unwrap();
        assert_eq!(text.matches(BEGIN).count(), 1);
        assert!(text.contains("Keep this.") && text.contains("/w2") && !text.contains("/w1"));
    }
}
