//! Rescue for a menu bar app that hangs while quitting to relaunch after an
//! update.
//!
//! Apps up to 0.5.5 could deadlock in `terminate` right after deciding to
//! relaunch into an updated bundle: the panel froze and the app could only be
//! force quit. Such an app has already announced the relaunch in the daemon
//! log ("… [app] The app was updated on disk (…); relaunching."). If an app
//! process started before that line is still running a while later, it is
//! stuck: the daemon kills it and opens the bundle again.
//!
//! Only an app that decided to quit is touched; an app postponing its
//! relaunch (panel open, a pairing in progress) writes no such line.

use std::{
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    time::Duration,
};

use tracing::{info, warn};

/// How often the log is checked for new lines.
const POLL: Duration = Duration::from_secs(5);
/// How long a relaunching app gets to quit on its own.
const GRACE: Duration = Duration::from_secs(30);
/// How much of the existing log is checked at start.
const LOOKBACK_BYTES: u64 = 64 * 1024;
/// Announcements older than this are history, not a relaunch in progress.
const RECENT: Duration = Duration::from_secs(5 * 60);
/// Line the app writes just before it quits to relaunch.
const RELAUNCH_LINE: &str = " [app] The app was updated on disk";

/// Watch `log` for as long as the daemon runs. Does nothing unless the daemon
/// runs from inside an app bundle.
pub async fn run(log: PathBuf) {
    let Some(bundle) = std::env::current_exe()
        .ok()
        .and_then(|exe| super::install::enclosing_app_bundle(&exe))
    else {
        return;
    };
    let app_exe = bundle.join("Contents/MacOS/Agonso");
    // Also look at the end of the log as it is: the app may have announced its
    // relaunch just before this daemon (restarting into the same update)
    // started. Old announcements are skipped by their time below.
    let mut offset = std::fs::metadata(&log)
        .map(|m| m.len().saturating_sub(LOOKBACK_BYTES))
        .unwrap_or(0);
    // Unix time (seconds) of the latest relaunch line, and when it was seen.
    let mut pending: Option<(i64, tokio::time::Instant)> = None;
    loop {
        tokio::time::sleep(POLL).await;
        if let Some(at) = read_new_lines(&log, &mut offset)
            .lines()
            .filter(|line| line.contains(RELAUNCH_LINE) && line.contains("relaunching"))
            .filter_map(line_time)
            .next_back()
            && unix_now() - at <= RECENT.as_secs() as i64
        {
            pending = Some((at, tokio::time::Instant::now()));
        }
        let Some((announced, seen)) = pending else {
            continue;
        };
        if seen.elapsed() < GRACE {
            continue;
        }
        pending = None;
        let stuck: Vec<i32> = imp::processes(&app_exe)
            .into_iter()
            .filter(|(_, started)| *started < announced)
            .map(|(pid, _)| pid)
            .collect();
        if stuck.is_empty() {
            continue;
        }
        for pid in &stuck {
            warn!(
                "the menu bar app (pid {pid}) hung while relaunching after an update; restarting it"
            );
            // SAFETY: sending a signal to a process of this user.
            unsafe { libc::kill(*pid, libc::SIGKILL) };
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
        match std::process::Command::new("/usr/bin/open")
            .arg(&bundle)
            .spawn()
        {
            Ok(mut child) => {
                let _ = tokio::task::spawn_blocking(move || child.wait()).await;
                info!("opened {} again", bundle.display());
            }
            Err(err) => warn!("could not open {}: {err}", bundle.display()),
        }
    }
}

fn unix_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Text appended to `log` since `offset` (which is advanced). Starts over if
/// the file shrank.
fn read_new_lines(log: &Path, offset: &mut u64) -> String {
    let Ok(mut file) = std::fs::File::open(log) else {
        return String::new();
    };
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    if len < *offset {
        *offset = 0;
    }
    if len == *offset || file.seek(SeekFrom::Start(*offset)).is_err() {
        return String::new();
    }
    let mut bytes = Vec::new();
    let _ = file.take(len - *offset).read_to_end(&mut bytes);
    *offset += bytes.len() as u64;
    String::from_utf8_lossy(&bytes).into_owned()
}

/// Unix time of a line starting with `YYYY-MM-DDTHH:MM:SSZ` (how the app
/// stamps its lines).
fn line_time(line: &str) -> Option<i64> {
    let stamp = line.get(..20)?;
    let b = stamp.as_bytes();
    if b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' || b[16] != b':' {
        return None;
    }
    if b[19] != b'Z' {
        return None;
    }
    let num = |range: std::ops::Range<usize>| stamp.get(range)?.parse::<i64>().ok();
    let (y, m, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (hh, mm, ss) = (num(11..13)?, num(14..16)?, num(17..19)?);
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    // Days from 1970-01-01 (Howard Hinnant's days_from_civil).
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    Some(days * 86_400 + hh * 3600 + mm * 60 + ss)
}

#[cfg(target_os = "macos")]
mod imp {
    use std::{ffi::c_void, os::unix::ffi::OsStrExt, path::Path};

    /// Processes of this user running `exe`, with their start time (Unix
    /// seconds).
    pub fn processes(exe: &Path) -> Vec<(i32, i64)> {
        let want = exe.as_os_str().as_bytes();
        // SAFETY: libproc calls with buffers of the sizes passed in.
        unsafe {
            let count = libc::proc_listallpids(std::ptr::null_mut(), 0);
            if count <= 0 {
                return Vec::new();
            }
            let mut pids = vec![0i32; count as usize + 64];
            let bytes = (pids.len() * std::mem::size_of::<i32>()) as libc::c_int;
            let count = libc::proc_listallpids(pids.as_mut_ptr() as *mut c_void, bytes);
            if count <= 0 {
                return Vec::new();
            }
            pids.truncate(count as usize);
            let uid = libc::getuid();
            let mut found = Vec::new();
            for pid in pids.into_iter().filter(|p| *p > 1) {
                let mut path = [0u8; libc::PROC_PIDPATHINFO_MAXSIZE as usize];
                let len =
                    libc::proc_pidpath(pid, path.as_mut_ptr() as *mut c_void, path.len() as u32);
                if len <= 0 || &path[..len as usize] != want {
                    continue;
                }
                let mut info: libc::proc_bsdinfo = std::mem::zeroed();
                let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
                let got = libc::proc_pidinfo(
                    pid,
                    libc::PROC_PIDTBSDINFO,
                    0,
                    &mut info as *mut _ as *mut c_void,
                    size,
                );
                if got == size && info.pbi_uid == uid {
                    found.push((pid, info.pbi_start_tvsec as i64));
                }
            }
            found
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    pub fn processes(_exe: &std::path::Path) -> Vec<(i32, i64)> {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_app_line_time() {
        let line =
            "2026-11-26T16:04:14Z [app] The app was updated on disk (0.5.4 → 0.5.5); relaunching.";
        assert_eq!(line_time(line), Some(1_795_709_054));
        assert_eq!(line_time("\u{1b}[2m2026-11-27T08:43:09.883801Z"), None);
        assert_eq!(line_time("short"), None);
    }

    #[test]
    fn reads_only_appended_text() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("daemon.log");
        std::fs::write(&log, "old\n").unwrap();
        let mut offset = std::fs::metadata(&log).unwrap().len();
        assert_eq!(read_new_lines(&log, &mut offset), "");
        std::fs::write(&log, "old\nnew\n").unwrap();
        assert_eq!(read_new_lines(&log, &mut offset), "new\n");
        std::fs::write(&log, "x\n").unwrap();
        assert_eq!(read_new_lines(&log, &mut offset), "x\n");
    }

    #[test]
    fn finds_this_process() {
        let exe = std::env::current_exe().unwrap();
        let me = std::process::id() as i32;
        let found = imp::processes(&exe);
        if cfg!(target_os = "macos") {
            assert!(
                found
                    .iter()
                    .any(|(pid, started)| *pid == me && *started > 0)
            );
        }
    }
}
