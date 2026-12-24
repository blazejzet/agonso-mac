//! Hooks for every Claude Code session, also the ones Agonso did not start
//! (VS Code, Xcode, a terminal), in `~/.claude/settings.json`:
//!
//! * `SessionStart` runs `agonso context --hook`, whose output Claude Code
//!   adds to the conversation (machines online, sessions elsewhere,
//!   services, models);
//! * `Notification` runs `agonso activity --hook`, which notes only the kind
//!   of notification (a permission prompt, a question) so the circle sees
//!   that the session waits for the human;
//! * `PermissionRequest` runs `agonso ask --hook` next to Claude Code's own
//!   dialog, so a phone can answer (see [`crate::agents::questions`]);
//! * `PostToolUse` and `Stop` run `agonso steer --hook` while a message from
//!   the phone waits (else only a check for a file), so the agent reads it
//!   between two steps (see [`crate::agents::steer`]).
//!
//! Agonso's entries are recognized by their commands (`… context --hook`,
//! `… activity --hook`, `… ask --hook`, `… steer --hook`); hooks the user wrote are never changed. A backup of the file is kept the first
//! time it is changed.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use serde_json::{Map, Value, json};

use super::{ServerCommand, backup_once, write_atomic};

/// One hook Agonso adds: the event it runs on and what marks its command.
struct Hook {
    event: &'static str,
    mark: &'static str,
    /// Seconds Claude Code waits for it.
    timeout: u64,
}

const STEER: &str = " steer --hook";

/// Live circle context at the start of a session, and the kind of every
/// notification (a permission prompt, a question) so the circle sees that
/// the session waits for the human (see [`crate::agents::activity`]).
const HOOKS: &[Hook] = &[
    Hook {
        event: "SessionStart",
        mark: " context --hook",
        timeout: 5,
    },
    Hook {
        event: "Notification",
        mark: " activity --hook",
        timeout: 3,
    },
    Hook {
        event: "PermissionRequest",
        mark: " ask --hook",
        // Runs next to Claude Code's own dialog; longer than the daemon waits.
        timeout: 6 * 3600 + 60,
    },
    Hook {
        event: "PostToolUse",
        mark: STEER,
        timeout: 5,
    },
    Hook {
        event: "Stop",
        mark: STEER,
        timeout: 5,
    },
];

pub fn settings_path(home: &Path) -> PathBuf {
    home.join(".claude/settings.json")
}

/// The command of `hook` for `server` (the agonso binary).
fn hook_command(server: &ServerCommand, hook: &Hook) -> String {
    let exe = shell_quote(&server.command);
    let env: String = server
        .env
        .iter()
        .map(|(k, v)| format!("{k}={} ", shell_quote(v)))
        .collect();
    let run = format!("{env}{exe}{}", hook.mark);
    if hook.mark == STEER
        && let Some(file) = crate::daemon::steer_ext::waiting_file(&server.env)
    {
        // Runs after every tool call: start nothing unless a message waits.
        return format!("[ ! -e {} ] || {run}", shell_quote(&file.to_string_lossy()));
    }
    run
}

/// The session-start hook command for `server`.
pub fn command(server: &ServerCommand) -> String {
    hook_command(server, &HOOKS[0])
}

fn shell_quote(s: &str) -> String {
    if s.chars()
        .all(|c| c.is_ascii_alphanumeric() || "/._-+".contains(c))
    {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', "'\\''"))
    }
}

fn is_ours(hook: &Value, mark: &str) -> bool {
    hook.get("command")
        .and_then(Value::as_str)
        .is_some_and(|c| c.contains("agonso") && c.ends_with(mark))
}

fn load(path: &Path) -> Result<Map<String, Value>> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Map::new()),
        Err(err) => return Err(err).with_context(|| format!("reading {}", path.display())),
    };
    if text.trim().is_empty() {
        return Ok(Map::new());
    }
    match serde_json::from_str(&text) {
        Ok(Value::Object(root)) => Ok(root),
        Ok(_) => bail!("{} is not a JSON object", path.display()),
        Err(_) => bail!(
            "{} is not plain JSON; Agonso's session hook was not added",
            path.display()
        ),
    }
}

/// Remove Agonso's hooks from `root`; returns whether anything was removed.
fn strip(root: &mut Map<String, Value>) -> bool {
    let mut removed = false;
    for hook in HOOKS {
        removed |= strip_one(root, hook);
    }
    removed
}

fn strip_one(root: &mut Map<String, Value>, hook: &Hook) -> bool {
    let Some(Value::Array(groups)) = root
        .get_mut("hooks")
        .and_then(|h| h.as_object_mut())
        .and_then(|h| h.get_mut(hook.event))
    else {
        return false;
    };
    let mut removed = false;
    for group in groups.iter_mut() {
        if let Some(Value::Array(hooks)) = group.get_mut("hooks") {
            let before = hooks.len();
            hooks.retain(|h| !is_ours(h, hook.mark));
            removed |= hooks.len() != before;
        }
    }
    groups.retain(|g| {
        g.get("hooks")
            .and_then(Value::as_array)
            .is_none_or(|h| !h.is_empty())
    });
    if groups.is_empty()
        && let Some(hooks) = root.get_mut("hooks").and_then(|h| h.as_object_mut())
    {
        hooks.remove(hook.event);
        if hooks.is_empty() {
            root.remove("hooks");
        }
    }
    removed
}

/// Whether all of Agonso's hooks are in place with exactly their commands.
pub fn installed(home: &Path, server: &ServerCommand) -> bool {
    load(&settings_path(home)).is_ok_and(|root| {
        HOOKS.iter().all(|hook| {
            let wanted = hook_command(server, hook);
            root.get("hooks")
                .and_then(|h| h.get(hook.event))
                .and_then(Value::as_array)
                .is_some_and(|groups| {
                    groups.iter().any(|g| {
                        g.get("hooks")
                            .and_then(Value::as_array)
                            .is_some_and(|hooks| {
                                hooks.iter().any(|h| {
                                    is_ours(h, hook.mark)
                                        && h.get("command").and_then(Value::as_str) == Some(&wanted)
                                })
                            })
                    })
                })
        })
    })
}

/// Add (or update) Agonso's hooks. Returns whether the file changed.
pub fn upsert(home: &Path, server: &ServerCommand) -> Result<bool> {
    if installed(home, server) {
        return Ok(false);
    }
    let path = settings_path(home);
    let mut root = load(&path)?;
    strip(&mut root);
    let hooks = root
        .entry("hooks")
        .or_insert_with(|| Value::Object(Map::new()));
    let Value::Object(hooks) = hooks else {
        bail!("\"hooks\" in {} is not an object", path.display());
    };
    for hook in HOOKS {
        let groups = hooks
            .entry(hook.event)
            .or_insert_with(|| Value::Array(Vec::new()));
        let Value::Array(groups) = groups else {
            bail!(
                "\"hooks.{}\" in {} is not a list",
                hook.event,
                path.display()
            );
        };
        groups.push(json!({
            "hooks": [{
                "type": "command",
                "command": hook_command(server, hook),
                "timeout": hook.timeout,
            }]
        }));
    }
    save(&path, root)?;
    Ok(true)
}

/// Remove Agonso's hooks. Returns whether the file changed.
pub fn remove(home: &Path) -> Result<bool> {
    let path = settings_path(home);
    if !path.exists() {
        return Ok(false);
    }
    let mut root = load(&path)?;
    if !strip(&mut root) {
        return Ok(false);
    }
    save(&path, root)?;
    Ok(true)
}

fn save(path: &Path, root: Map<String, Value>) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    backup_once(path);
    let mut text = serde_json::to_string_pretty(&Value::Object(root))?;
    text.push('\n');
    write_atomic(path, &text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn server() -> ServerCommand {
        ServerCommand {
            command: "/Applications/Agonso.app/Contents/Helpers/agonso".into(),
            args: vec!["mcp".into()],
            env: vec![],
        }
    }

    #[test]
    fn adds_updates_and_removes_only_its_own_hook() {
        let home = tempfile::tempdir().unwrap();
        let path = settings_path(home.path());
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(
            &path,
            r#"{"model":"opus","hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"echo mine"}]}]}}"#,
        )
        .unwrap();
        assert!(upsert(home.path(), &server()).unwrap());
        assert!(installed(home.path(), &server()));
        assert!(!upsert(home.path(), &server()).unwrap());
        // A moved binary replaces the old entry instead of adding a second one.
        let moved = ServerCommand {
            command: "/opt/homebrew/bin/agonso".into(),
            ..server()
        };
        assert!(upsert(home.path(), &moved).unwrap());
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(text.matches("context --hook").count(), 1);
        assert_eq!(text.matches("activity --hook").count(), 1);
        assert_eq!(text.matches("steer --hook").count(), 2);
        assert!(
            text.contains("steer-waiting' ] || /opt") || text.contains("steer-waiting ] || /opt")
        );
        assert!(text.contains("\"Notification\""));
        assert!(text.contains("echo mine") && text.contains("\"model\""));
        assert!(remove(home.path()).unwrap());
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("context --hook") && text.contains("echo mine"));
        assert!(!text.contains("activity --hook") && !text.contains("Notification"));
        assert!(!remove(home.path()).unwrap());
    }

    #[test]
    fn removing_the_last_hook_removes_the_empty_sections() {
        let home = tempfile::tempdir().unwrap();
        assert!(upsert(home.path(), &server()).unwrap());
        assert!(remove(home.path()).unwrap());
        let text = std::fs::read_to_string(settings_path(home.path())).unwrap();
        assert!(!text.contains("hooks"));
    }

    #[test]
    fn quotes_paths_with_spaces() {
        let s = ServerCommand {
            command: "/Users/a b/agonso".into(),
            args: vec![],
            env: vec![("AGONSO_HOME".into(), "/tmp/x".into())],
        };
        assert_eq!(
            command(&s),
            "AGONSO_HOME=/tmp/x '/Users/a b/agonso' context --hook"
        );
    }
}
