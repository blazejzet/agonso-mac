//! Restarting the daemon into a newly installed version.
//!
//! The daemon can't exec itself in place: agent sessions, the control port and
//! the iroh endpoint must be released first. So it exits, and something starts
//! the new binary:
//!
//! * under launchd or systemd (`agonso autostart on`) — the supervisor: the
//!   daemon exits with [`RESTART_EXIT_CODE`] and `KeepAlive` (launchd) or
//!   `Restart=on-failure` (systemd) brings it back;
//! * otherwise — the new `agonso daemon`, started just before exiting (see
//!   [`crate::launcher`]); it waits for the old process to end before starting.
//!
//! Meanwhile a marker file tells clients (the app, the CLI) that a restart is
//! under way, so they wait for it instead of starting a second daemon.

use std::{path::Path, time::Duration};

use anyhow::Result;

use crate::{config::Paths, util::now_secs};

/// Label of the LaunchAgent written by `agonso autostart on`.
pub const LAUNCHD_LABEL: &str = "com.simplito.agonso.daemon";

/// Exit code meaning "start me again" (EX_TEMPFAIL); any non-zero code makes
/// launchd restart a `KeepAlive: {SuccessfulExit: false}` job.
pub const RESTART_EXIT_CODE: i32 = 75;

/// How long clients trust a restart marker.
pub const MARKER_TTL: Duration = Duration::from_secs(30);

/// This process was started by the Agonso LaunchAgent, or the systemd user
/// unit on Linux (`AGONSO_SUPERVISED`), which restarts it when it exits.
pub fn under_launchd() -> bool {
    std::env::var("AGONSO_LAUNCHD").is_ok_and(|v| v == "1")
        || std::env::var("AGONSO_SUPERVISED").is_ok_and(|v| v == "1")
        || std::env::var("XPC_SERVICE_NAME").is_ok_and(|v| v == LAUNCHD_LABEL)
}

pub fn write_marker(paths: &Paths) {
    let _ = std::fs::write(paths.restart_marker(), now_secs().to_string());
}

pub fn clear_marker(paths: &Paths) {
    let _ = std::fs::remove_file(paths.restart_marker());
}

/// A daemon restart is under way (marker younger than [`MARKER_TTL`]).
pub fn in_progress(paths: &Paths) -> bool {
    std::fs::read_to_string(paths.restart_marker())
        .ok()
        .and_then(|text| text.trim().parse::<u64>().ok())
        .is_some_and(|at| now_secs().saturating_sub(at) < MARKER_TTL.as_secs())
}

/// Arrange for `exe daemon` to start once this process has exited, and
/// return the exit code the caller should exit with.
pub fn relaunch(paths: &Paths, exe: &Path) -> i32 {
    write_marker(paths);
    if under_launchd() {
        return RESTART_EXIT_CODE;
    }
    match spawn_successor(exe, &paths.daemon_log()) {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("error: could not restart the daemon: {err:#}");
            clear_marker(paths);
            1
        }
    }
}

fn spawn_successor(exe: &Path, log: &Path) -> Result<()> {
    crate::launcher::spawn_daemon(
        exe,
        log,
        &[
            (
                crate::launcher::WAIT_FOR_PID_ENV,
                std::process::id().to_string(),
            ),
            (crate::launcher::SUCCESSOR_ENV, "1".to_string()),
        ],
    )?;
    Ok(())
}
