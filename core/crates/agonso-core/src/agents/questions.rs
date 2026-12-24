//! What a Claude Code session outside Agonso asks the human, and answering it
//! from a phone in that very session.
//!
//! Claude Code runs its `PermissionRequest` hook next to its own dialog and
//! takes whichever answers first. Agonso's hook (`agonso ask --hook`) hands
//! the question to the daemon and waits; a phone the user confirmed sees it
//! and answers, or the user answers on the Mac and the hook ends without a
//! word (see [`crate::daemon`]'s `questions_ext`).
//!
//! Unlike [`super::activity`] this carries text (the command, the question),
//! so it goes only where the conversation itself may be read.

use std::{collections::BTreeMap, path::Path};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

/// Longest command, patch or plan shown.
const DETAIL_CHARS: usize = 6000;
/// Longest typed answer.
pub const MAX_TEXT: usize = 4000;
/// Bytes read from the end of a conversation to see whether a call is answered.
const TAIL_BYTES: u64 = 2 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuestionKind {
    /// May a tool run? Answered with yes or no.
    Permission,
    /// The agent asks something, with options to choose from.
    Choice,
    /// A plan to accept.
    Plan,
    #[serde(other)]
    Other,
}

/// Something a session waits for the human to answer.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Question {
    pub id: String,
    pub kind: QuestionKind,
    pub tool: String,
    /// One line: what is asked.
    pub title: String,
    /// The command, the change or the plan.
    #[serde(default)]
    pub detail: Option<String>,
    /// For [`QuestionKind::Choice`].
    #[serde(default)]
    pub items: Vec<QuestionItem>,
    pub asked_at: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionItem {
    pub question: String,
    #[serde(default)]
    pub multi: bool,
    pub options: Vec<QuestionOption>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionOption {
    pub label: String,
    #[serde(default)]
    pub description: Option<String>,
}

/// The human's answer.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Answer {
    pub allow: bool,
    /// What the agent should do instead (with `allow: false`).
    #[serde(default)]
    pub message: Option<String>,
    /// For [`QuestionKind::Choice`]: one answer per item, in their order; an
    /// option's label or the user's own words.
    #[serde(default)]
    pub answers: Vec<String>,
}

fn shorten(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max).collect();
    out.push_str("\n… (cut: read the rest on the Mac)");
    out
}

impl Question {
    /// From what Claude Code gives its `PermissionRequest` hook.
    pub fn from_hook(id: String, input: &Value, asked_at: u64) -> Option<Self> {
        let tool = input["tool_name"].as_str()?.to_string();
        let args = &input["tool_input"];
        let text = |key: &str| args[key].as_str().map(str::to_string);
        let mut items = Vec::new();
        let (kind, title, detail) = match tool.as_str() {
            "AskUserQuestion" => {
                for q in args["questions"].as_array()? {
                    items.push(QuestionItem {
                        question: q["question"].as_str()?.to_string(),
                        multi: q["multiSelect"] == true,
                        options: q["options"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(|o| {
                                Some(QuestionOption {
                                    label: o["label"].as_str()?.to_string(),
                                    description: o["description"].as_str().map(str::to_string),
                                })
                            })
                            .collect(),
                    });
                }
                let first = items.first()?.question.clone();
                (QuestionKind::Choice, first, None)
            }
            "ExitPlanMode" => (
                QuestionKind::Plan,
                "Start on this plan?".to_string(),
                text("plan"),
            ),
            "Bash" => (
                QuestionKind::Permission,
                "Run this command?".to_string(),
                text("command"),
            ),
            "Edit" | "MultiEdit" | "Write" | "NotebookEdit" => {
                let path = text("file_path")
                    .or_else(|| text("notebook_path"))
                    .unwrap_or_default();
                let name = Path::new(&path)
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| "a file".into());
                let body = match (text("old_string"), text("new_string")) {
                    (Some(old), Some(new)) => {
                        let mark = |sign: &str, text: &str| {
                            text.lines()
                                .map(|l| format!("{sign} {l}"))
                                .collect::<Vec<_>>()
                                .join("\n")
                        };
                        format!("{}\n{}", mark("-", &old), mark("+", &new))
                    }
                    _ => text("content")
                        .or_else(|| text("new_source"))
                        .unwrap_or_else(|| args["edits"].to_string()),
                };
                (
                    QuestionKind::Permission,
                    format!("Change {name}?"),
                    Some(format!("{path}\n\n{body}")),
                )
            }
            _ => (
                QuestionKind::Permission,
                format!("Use {tool}?"),
                Some(serde_json::to_string_pretty(args).unwrap_or_default()),
            ),
        };
        Some(Self {
            id,
            kind,
            tool,
            title,
            detail: detail
                .filter(|d| !d.trim().is_empty())
                .map(|d| shorten(&d, DETAIL_CHARS)),
            items,
            asked_at,
        })
    }

    /// What the hook prints to give `answer`; `input` is what it was given.
    pub fn decision(&self, answer: &Answer, input: &Value) -> anyhow::Result<Value> {
        let message = answer
            .message
            .as_deref()
            .map(str::trim)
            .filter(|m| !m.is_empty());
        let decision = if !answer.allow {
            json!({
                "behavior": "deny",
                "message": match message {
                    Some(text) => format!("The user answered from their phone: {text}"),
                    None => "The user declined this from their phone.".to_string(),
                },
            })
        } else {
            let mut args = input["tool_input"].clone();
            if self.kind == QuestionKind::Choice {
                anyhow::ensure!(
                    answer.answers.len() == self.items.len()
                        && answer.answers.iter().all(|a| !a.trim().is_empty()),
                    "every question needs an answer"
                );
                let answers: BTreeMap<&str, &str> = self
                    .items
                    .iter()
                    .zip(&answer.answers)
                    .map(|(item, a)| (item.question.as_str(), a.trim()))
                    .collect();
                args["answers"] = json!(answers);
            }
            json!({ "behavior": "allow", "updatedInput": args })
        };
        Ok(json!({ "hookSpecificOutput": {
            "hookEventName": "PermissionRequest", "decision": decision } }))
    }
}

/// Whether the newest call of `tool` with `args` in a Claude Code
/// conversation still waits for its result; `None` when it isn't there (yet,
/// or it is a helper agent's, which has a file of its own). Claude Code may
/// write the arguments a little differently than it hands them to hooks:
/// without an exact match the newest call of the tool counts.
pub fn call_open(path: &Path, tool: &str, args: &Value) -> Option<bool> {
    let lines = super::external::tail_lines(path, TAIL_BYTES)?;
    // (call id, still open)
    let mut exact: Option<(String, bool)> = None;
    let mut by_name: Option<(String, bool)> = None;
    for line in &lines {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        for block in v["message"]["content"].as_array().into_iter().flatten() {
            match block["type"].as_str() {
                Some("tool_use") if block["name"] == tool => {
                    let call = (block["id"].as_str().unwrap_or("").to_string(), true);
                    if block["input"] == *args {
                        exact = Some(call.clone());
                    }
                    by_name = Some(call);
                }
                Some("tool_result") => {
                    for (id, open) in [&mut exact, &mut by_name].into_iter().flatten() {
                        if block["tool_use_id"] == id.as_str() {
                            *open = false;
                        }
                    }
                }
                _ => {}
            }
        }
    }
    exact.or(by_name).map(|(_, open)| open)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_choice_is_answered_by_question_text() {
        let input = json!({"tool_name":"AskUserQuestion","tool_input":{"questions":[
            {"question":"Which colour?","options":[{"label":"Red"},{"label":"Blue"}]}]}});
        let q = Question::from_hook("q".into(), &input, 1).unwrap();
        assert_eq!(q.kind, QuestionKind::Choice);
        assert_eq!(q.items[0].options[1].label, "Blue");
        let out = q
            .decision(
                &Answer {
                    allow: true,
                    answers: vec!["Blue".into()],
                    ..Default::default()
                },
                &input,
            )
            .unwrap();
        let decision = &out["hookSpecificOutput"]["decision"];
        assert_eq!(decision["behavior"], "allow");
        assert_eq!(decision["updatedInput"]["answers"]["Which colour?"], "Blue");
        assert!(decision["updatedInput"]["questions"].is_array());
        // Allowing without answers would tell the agent nothing.
        let empty = Answer {
            allow: true,
            ..Default::default()
        };
        assert!(q.decision(&empty, &input).is_err());
    }

    #[test]
    fn a_command_is_shown_whole_and_declined_with_words() {
        let input = json!({"tool_name":"Bash","tool_input":{"command":"rm -rf build"}});
        let q = Question::from_hook("q".into(), &input, 1).unwrap();
        assert_eq!(q.detail.as_deref(), Some("rm -rf build"));
        let no = Answer {
            allow: false,
            message: Some("use make clean".into()),
            ..Default::default()
        };
        let out = q.decision(&no, &input).unwrap();
        let decision = &out["hookSpecificOutput"]["decision"];
        assert_eq!(decision["behavior"], "deny");
        assert!(
            decision["message"]
                .as_str()
                .unwrap()
                .contains("use make clean")
        );
    }

    #[test]
    fn a_call_answered_on_the_mac_is_noticed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("c.jsonl");
        let args = json!({"command":"ls"});
        let call = |id: &str| {
            json!({"type":"assistant","message":{"content":[
            {"type":"tool_use","id":id,"name":"Bash","input":{"command":"ls"}}]}})
        };
        let result = json!({"type":"user","message":{"content":[
            {"type":"tool_result","tool_use_id":"a"}]}});
        std::fs::write(&path, "").unwrap();
        assert_eq!(call_open(&path, "Bash", &args), None);
        std::fs::write(&path, format!("{}\n", call("a"))).unwrap();
        assert_eq!(call_open(&path, "Bash", &args), Some(true));
        std::fs::write(&path, format!("{}\n{result}\n", call("a"))).unwrap();
        assert_eq!(call_open(&path, "Bash", &args), Some(false));
        // The same command asked about again.
        std::fs::write(&path, format!("{}\n{result}\n{}\n", call("a"), call("b"))).unwrap();
        assert_eq!(call_open(&path, "Bash", &args), Some(true));
    }
}
