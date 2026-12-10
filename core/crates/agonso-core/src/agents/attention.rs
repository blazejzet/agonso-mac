//! Detecting when an agent is waiting for the human.
//!
//! Agent CLIs ask for permission or confirmation in their terminal UI
//! ("Do you want to proceed?  ❯ 1. Yes  2. No"). When a session has been quiet
//! for a moment and its last lines look like such a prompt, we surface the
//! prompt and its choices so a phone (or the menu bar) can answer with one tap
//! by typing the choice's key into the session.

use std::sync::OnceLock;

use regex::Regex;
use serde::{Deserialize, Serialize};

/// A prompt waiting for an answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attention {
    /// The question, as shown by the agent.
    pub prompt: String,
    /// Answers offered by the agent, if it listed any.
    pub choices: Vec<Choice>,
}

/// One answer to a prompt: typing `key` (then Enter when `enter` is set) selects it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Choice {
    pub key: String,
    pub label: String,
    pub enter: bool,
}

/// Prompts common to many agent CLIs. Adapters can add their own.
const GENERIC_PATTERNS: &[&str] = &[
    r"(?i)\bdo you want to\b.*\?",
    r"(?i)\b(allow|approve|permit|trust)\b.*\?\s*$",
    r"(?i)\bproceed\?\s*$",
    r"\((y/n|Y/n|y/N|yes/no)\)\s*:?\s*$",
    r"\[(y/n|Y/n|y/N)\]\s*:?\s*$",
    r"(?i)press enter to (continue|confirm)",
    r"(?i)waiting for (your )?(input|approval|confirmation)",
];

fn generic() -> &'static [Regex] {
    static CACHE: OnceLock<Vec<Regex>> = OnceLock::new();
    CACHE.get_or_init(|| {
        GENERIC_PATTERNS
            .iter()
            .map(|p| Regex::new(p).expect("valid pattern"))
            .collect()
    })
}

fn choice_line() -> &'static Regex {
    static CACHE: OnceLock<Regex> = OnceLock::new();
    CACHE.get_or_init(|| {
        Regex::new(r"^(?:[❯›>▸●]\s*)?(\d{1,2})[.)]\s+(.{1,100}?)\s*$").expect("valid pattern")
    })
}

/// Strip box-drawing borders and selection markers from a TUI line.
fn clean(line: &str) -> String {
    line.trim_matches(|c: char| c.is_whitespace() || "│┃║╭╮╰╯─━═┌┐└┘|".contains(c))
        .trim()
        .to_string()
}

fn ends_like_question(line: &str) -> bool {
    let trimmed = line.trim_end();
    trimmed.ends_with('?')
        || trimmed.ends_with(':')
        || trimmed.ends_with(')')
        || trimmed.ends_with(']')
        || trimmed.to_lowercase().contains("press enter")
        || trimmed.to_lowercase().starts_with("waiting for")
}

/// Key hints TUIs print under a prompt ("Esc to cancel · Tab to amend").
fn is_hint(line: &str) -> bool {
    let lower = line.to_lowercase();
    line.chars().count() <= 100
        && [
            "esc",
            "enter to",
            "tab to",
            "to navigate",
            "to select",
            "to cancel",
            "↑",
            "↓",
            "ctrl+",
        ]
        .iter()
        .any(|hint| lower.contains(hint))
}

/// Look at the last lines of a session's (escape-free) output.
pub fn detect(tail: &str, extra: &[Regex]) -> Option<Attention> {
    let lines: Vec<String> = tail
        .lines()
        .map(clean)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .take(25)
        .collect();
    let lines: Vec<String> = lines.into_iter().rev().collect();
    let prompt_index = lines
        .iter()
        .rposition(|line| generic().iter().chain(extra).any(|re| re.is_match(line)))?;
    let prompt = lines[prompt_index].clone();
    // Still waiting only if the question is the last thing on screen (apart
    // from its choices and key hints) and nothing was typed after it.
    if !ends_like_question(&prompt) {
        return None;
    }
    let after = &lines[prompt_index + 1..];
    if !after
        .iter()
        .all(|line| choice_line().is_match(line) || is_hint(line))
    {
        return None;
    }

    let mut choices: Vec<Choice> = lines[prompt_index + 1..]
        .iter()
        .filter_map(|line| {
            let caps = choice_line().captures(line)?;
            Some(Choice {
                key: caps[1].to_string(),
                label: caps[2].trim().to_string(),
                enter: false,
            })
        })
        .collect();
    choices.dedup_by(|a, b| a.key == b.key);

    if choices.is_empty() {
        let lower = prompt.to_lowercase();
        if lower.contains("y/n") || lower.contains("yes/no") {
            choices = vec![
                Choice {
                    key: "y".into(),
                    label: "Yes".into(),
                    enter: true,
                },
                Choice {
                    key: "n".into(),
                    label: "No".into(),
                    enter: true,
                },
            ];
        } else if lower.contains("press enter") {
            choices = vec![Choice {
                key: String::new(),
                label: "Continue".into(),
                enter: true,
            }];
        }
    }
    Some(Attention { prompt, choices })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_style_permission_prompt() {
        let tail = "╭──────────────╮\n│ Bash command │\n│   npm test   │\n│ Do you want to proceed? │\n│ ❯ 1. Yes │\n│   2. Yes, and don't ask again │\n│   3. No, and tell Claude what to do differently (esc) │\n╰──────────────╯";
        let a = detect(tail, &[]).unwrap();
        assert_eq!(a.prompt, "Do you want to proceed?");
        assert_eq!(a.choices.len(), 3);
        assert_eq!(
            a.choices[0],
            Choice {
                key: "1".into(),
                label: "Yes".into(),
                enter: false
            }
        );
    }

    #[test]
    fn yes_no_prompt_and_quiet_output() {
        let a = detect("Overwrite file.txt? (y/N)", &[]).unwrap();
        assert_eq!(
            a.choices.iter().map(|c| c.key.as_str()).collect::<Vec<_>>(),
            ["y", "n"]
        );
        assert!(detect("Compiling...\nDone in 3.2s\n$", &[]).is_none());
        // Answered prompts no longer need attention.
        assert!(detect("Overwrite file.txt? (y/N) y\nOverwritten.", &[]).is_none());
        assert!(
            detect(
                "Do you want to proceed?\n❯ 1. Yes\n  2. No\nRunning npm test...",
                &[]
            )
            .is_none()
        );
        assert!(
            detect(
                "Do you want to proceed?\n❯ 1. Yes\n  2. No\nEsc to cancel · Tab to amend",
                &[]
            )
            .is_some()
        );
    }
}
