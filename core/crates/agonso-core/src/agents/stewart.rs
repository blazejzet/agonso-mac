//! DF Stewart: a personal on-prem agent on DeepFellow.
//!
//! Its daemon runs under launchd; a session is a `stewart chat` attached to
//! it. Pick the assistant with `STEWART_USER` (or `--session` among chat
//! arguments).
//!
//! Risky actions wait for the owner's approval. `stewart chat` announces one
//! as a block ending in `Zatwierdź: /tak AB3D   Odrzuć: /nie AB3D …` and then
//! keeps printing (the reply, the `ty>` prompt), so the generic "the question
//! is the last line" rule never sees it. [`StewartAdapter::detect_attention`]
//! surfaces every announced request nobody has answered yet.

use std::sync::OnceLock;

use regex::Regex;

use super::{
    adapter::AgentAdapter,
    attention::{Attention, Choice},
};

/// At most this many requests get buttons (two each).
const MAX_REQUESTS: usize = 3;
/// How far above the "Zatwierdź" line the `[CODE] action (level)` header may be.
const HEADER_LOOKBACK: usize = 12;

pub struct StewartAdapter;

impl AgentAdapter for StewartAdapter {
    fn id(&self) -> &str {
        "stewart"
    }
    fn name(&self) -> &str {
        "DF Stewart"
    }
    fn program(&self) -> &str {
        "stewart"
    }
    fn default_args(&self) -> Vec<String> {
        vec!["chat".into()]
    }
    /// `stewart chat <text>` sends the text first, then stays interactive.
    fn prompt_args(&self, prompt: &str) -> Vec<String> {
        vec!["--".into(), prompt.to_string()]
    }
    fn detect_attention(&self, screen: &str) -> Option<Attention> {
        pending_approvals(screen)
    }
}

/// `Zatwierdź: /tak AB3D` — the last line of an approval request.
fn request_line() -> &'static Regex {
    static CACHE: OnceLock<Regex> = OnceLock::new();
    CACHE.get_or_init(|| {
        Regex::new(r"^Zatwierdź:\s*/tak\s+([A-Za-z0-9]{4})\b").expect("valid pattern")
    })
}

/// Approval requests on the screen that have no answer below them.
fn pending_approvals(screen: &str) -> Option<Attention> {
    let lines: Vec<&str> = screen
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    let mut pending: Vec<(String, String)> = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        let Some(caps) = request_line().captures(line) else {
            continue;
        };
        let code = caps[1].to_uppercase();
        // `/zgody` lists open requests again; the first sighting decides.
        if pending.iter().any(|(c, _)| *c == code) || answered(&lines[i + 1..], &code) {
            continue;
        }
        let tag = format!("[{code}]");
        let header = lines[i.saturating_sub(HEADER_LOOKBACK)..i]
            .iter()
            .rev()
            .find(|l| l.starts_with(&tag))
            .map_or(tag.clone(), |l| l.to_string());
        pending.push((code, header));
    }
    if pending.is_empty() {
        return None;
    }
    // The newest requests matter most when there are many.
    let skip = pending.len().saturating_sub(MAX_REQUESTS);
    let pending = &pending[skip..];
    let several = pending.len() > 1;
    let choices = pending
        .iter()
        .flat_map(|(code, _)| {
            let label = |verb: &str| {
                if several {
                    format!("{verb} {code}")
                } else {
                    verb.to_string()
                }
            };
            [
                Choice {
                    key: format!("/tak {code}"),
                    label: label("Approve"),
                    enter: true,
                },
                Choice {
                    key: format!("/nie {code}"),
                    label: label("Reject"),
                    enter: true,
                },
            ]
        })
        .collect();
    let headers: Vec<&str> = pending.iter().map(|(_, h)| h.as_str()).collect();
    let prompt = if several {
        format!("Prośby o zgodę: {}", headers.join(" · "))
    } else {
        format!("Prośba o zgodę: {}", headers[0])
    };
    Some(Attention { prompt, choices })
}

/// Whether a line below the request answers it: the typed `/tak CODE` or
/// `/nie CODE` (the slash is optional), or Stewart's verdict (`✔ CODE: …`,
/// `✖ CODE: …`, `odrzucono CODE`). Re-announcements don't count.
fn answered(below: &[&str], code: &str) -> bool {
    let answer = Regex::new(&format!(
        r"(?i)(?:^|[\s>])/?(?:tak|nie)\s+{code}\b|[✔✖]\s*{code}\b|\bodrzucono\s+{code}\b"
    ))
    .expect("code is alphanumeric");
    below
        .iter()
        .any(|line| !request_line().is_match(line) && answer.is_match(line))
}

#[cfg(test)]
mod tests {
    use super::*;

    const REQUEST: &str = "‼ [12:34] 🔐 Prośba o zgodę
[AB3D] web_send (L3)
  to: jan@example.com
  body: Dzień dobry
Zatwierdź: /tak AB3D   Odrzuć: /nie AB3D   (ważne 240 min)
";

    fn detect(screen: &str) -> Option<Attention> {
        StewartAdapter.detect_attention(screen)
    }

    #[test]
    fn open_request_after_reply_needs_you() {
        let screen = format!(
            "ty> wyślij maila do Jana\n{REQUEST}\nstewart> Przygotowałem wiadomość.\n(czeka na zgodę: AB3D)\n   (3.1 s)\nty>"
        );
        let a = detect(&screen).unwrap();
        assert_eq!(a.prompt, "Prośba o zgodę: [AB3D] web_send (L3)");
        assert_eq!(
            a.choices,
            [
                Choice {
                    key: "/tak AB3D".into(),
                    label: "Approve".into(),
                    enter: true
                },
                Choice {
                    key: "/nie AB3D".into(),
                    label: "Reject".into(),
                    enter: true
                },
            ]
        );
        // A notification that arrives while `ty>` waits ends the screen.
        assert!(detect(&format!("ty>\n{REQUEST}")).is_some());
    }

    #[test]
    fn answered_requests_are_done() {
        assert!(
            detect(&format!(
                "{REQUEST}ty> /tak AB3D\nstewart> ✔ AB3D: wysłano\nty>"
            ))
            .is_none()
        );
        assert!(detect(&format!("{REQUEST}/nie ab3d\nstewart> odrzucono AB3D\nty>")).is_none());
        // Decided from another channel, verdict pushed here.
        assert!(
            detect(&format!(
                "{REQUEST}\n• [12:40] ✖ AB3D: nie wykonano - limit\nty>"
            ))
            .is_none()
        );
        // Talking about something else doesn't answer it.
        assert!(
            detect(&format!(
                "{REQUEST}ty> a jaka pogoda?\nstewart> Słonecznie.\nty>"
            ))
            .is_some()
        );
        assert!(detect("ty> cześć\nstewart> Cześć!\nty>").is_none());
    }

    #[test]
    fn several_requests_and_relisting() {
        let second = "[XY9Z] kb_upload_note (L4)\n  title: Notatka\nZatwierdź: /tak XY9Z   Odrzuć: /nie XY9Z   (ważne 240 min)\n";
        // `/zgody` repeats AB3D; it still counts once.
        let screen = format!("{REQUEST}{second}ty> /zgody\n{REQUEST}\nty>");
        let a = detect(&screen).unwrap();
        assert_eq!(
            a.prompt,
            "Prośby o zgodę: [AB3D] web_send (L3) · [XY9Z] kb_upload_note (L4)"
        );
        let labels: Vec<&str> = a.choices.iter().map(|c| c.label.as_str()).collect();
        assert_eq!(
            labels,
            ["Approve AB3D", "Reject AB3D", "Approve XY9Z", "Reject XY9Z"]
        );
        // Answering one leaves the other.
        let a = detect(&format!(
            "{screen} /tak XY9Z\nstewart> ✔ XY9Z: zapisano\nty>"
        ))
        .unwrap();
        assert_eq!(a.prompt, "Prośba o zgodę: [AB3D] web_send (L3)");
    }
}
