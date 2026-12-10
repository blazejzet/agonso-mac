//! Starting `agonso daemon` in the background, detached from whoever asked.
//!
//! On macOS the daemon is started as its *own responsible process*. macOS
//! attributes privacy decisions (above all Local Network access, without which
//! Macs on the same network can't connect directly) to the process responsible
//! for a program: normally the app or terminal that started it. A daemon started
//! from Terminal, by the app, or by a previous daemon restarting into an update
//! would then be judged as three different programs, and only some of them
//! allowed. Disclaiming responsibility makes the daemon always judged as itself
//! (the signed `agonso` binary, whose embedded Info.plist explains why it needs
//! the local network), so one "Allow" covers every way it is started.
//!
//! The daemon also gets its own process group, so it isn't taken down with the
//! terminal or app that started it.

use std::{ffi::OsStr, path::Path};

use anyhow::{Context, Result};

/// Environment variable naming a process the new daemon waits for before it
/// starts (the daemon it replaces after an update).
pub const WAIT_FOR_PID_ENV: &str = "AGONSO_WAIT_FOR_PID";

/// Set on a daemon started to replace another one after an update (and kept
/// across a detached respawn), so it waits long for the instance lock.
pub const SUCCESSOR_ENV: &str = "AGONSO_SUCCESSOR";

/// Start `exe daemon` with stdout/stderr appended to `log` and `extra_env`
/// added to the environment. Returns the new process id.
pub fn spawn_daemon(exe: &Path, log: &Path, extra_env: &[(&str, String)]) -> Result<u32> {
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log)
        .with_context(|| format!("opening {}", log.display()))?;
    imp::spawn(exe, &[OsStr::new("daemon")], &log, extra_env)
        .with_context(|| format!("starting {} daemon", exe.display()))
}

#[cfg(target_os = "macos")]
mod imp {
    use std::{
        ffi::{CString, OsStr, c_int, c_void},
        os::fd::AsRawFd,
        os::unix::ffi::OsStrExt,
        path::Path,
        ptr,
    };

    use anyhow::{Result, bail};

    /// `RTLD_DEFAULT` on Apple platforms.
    const RTLD_DEFAULT: *mut c_void = -2isize as *mut c_void;

    type Disclaim = unsafe extern "C" fn(*mut libc::posix_spawnattr_t, c_int) -> c_int;
    type ResponsibleFor = unsafe extern "C" fn(libc::pid_t) -> libc::pid_t;

    /// Whether macOS treats this process as responsible for itself (`None`:
    /// can't tell).
    pub fn self_responsible() -> Option<bool> {
        // SAFETY: looking up and calling a libSystem function with its
        // documented-by-use signature `pid_t (pid_t)`.
        unsafe {
            let symbol = libc::dlsym(
                RTLD_DEFAULT,
                c"responsibility_get_pid_responsible_for_pid".as_ptr(),
            );
            if symbol.is_null() {
                return None;
            }
            let responsible_for: ResponsibleFor = std::mem::transmute(symbol);
            let me = libc::getpid();
            let responsible = responsible_for(me);
            (responsible > 0).then_some(responsible == me)
        }
    }

    fn cstring(bytes: &[u8]) -> Result<CString> {
        Ok(CString::new(bytes)?)
    }

    pub fn spawn(
        exe: &Path,
        args: &[&OsStr],
        log: &std::fs::File,
        extra_env: &[(&str, String)],
    ) -> Result<u32> {
        let program = cstring(exe.as_os_str().as_bytes())?;
        let mut argv_owned = vec![program.clone()];
        for arg in args {
            argv_owned.push(cstring(arg.as_bytes())?);
        }
        let mut envp_owned = Vec::new();
        for (key, value) in std::env::vars_os() {
            if extra_env.iter().any(|(k, _)| OsStr::new(k) == key) {
                continue;
            }
            let mut pair = key.as_bytes().to_vec();
            pair.push(b'=');
            pair.extend_from_slice(value.as_bytes());
            envp_owned.push(cstring(&pair)?);
        }
        for (key, value) in extra_env {
            envp_owned.push(cstring(format!("{key}={value}").as_bytes())?);
        }
        let mut argv: Vec<*mut libc::c_char> =
            argv_owned.iter().map(|s| s.as_ptr() as *mut _).collect();
        argv.push(ptr::null_mut());
        let mut envp: Vec<*mut libc::c_char> =
            envp_owned.iter().map(|s| s.as_ptr() as *mut _).collect();
        envp.push(ptr::null_mut());
        let dev_null = c"/dev/null";

        // SAFETY: plain posix_spawn with attributes and file actions that are
        // initialised here and destroyed before returning; all strings outlive
        // the call.
        unsafe {
            let mut attr: libc::posix_spawnattr_t = ptr::null_mut();
            let mut actions: libc::posix_spawn_file_actions_t = ptr::null_mut();
            if libc::posix_spawnattr_init(&mut attr) != 0 {
                bail!("posix_spawnattr_init failed");
            }
            if libc::posix_spawn_file_actions_init(&mut actions) != 0 {
                libc::posix_spawnattr_destroy(&mut attr);
                bail!("posix_spawn_file_actions_init failed");
            }
            // Own process group; no inherited descriptors besides 0, 1, 2.
            let flags = libc::POSIX_SPAWN_SETPGROUP | libc::POSIX_SPAWN_CLOEXEC_DEFAULT;
            libc::posix_spawnattr_setflags(&mut attr, flags as libc::c_short);
            libc::posix_spawnattr_setpgroup(&mut attr, 0);
            // Private but long-standing libSystem API; looked up at run time
            // so a missing symbol only costs the attribution, not the start.
            let symbol = libc::dlsym(
                RTLD_DEFAULT,
                c"responsibility_spawnattrs_setdisclaim".as_ptr(),
            );
            if !symbol.is_null() {
                let disclaim: Disclaim = std::mem::transmute(symbol);
                disclaim(&mut attr, 1);
            }
            libc::posix_spawn_file_actions_addopen(
                &mut actions,
                0,
                dev_null.as_ptr(),
                libc::O_RDONLY,
                0,
            );
            libc::posix_spawn_file_actions_adddup2(&mut actions, log.as_raw_fd(), 1);
            libc::posix_spawn_file_actions_adddup2(&mut actions, log.as_raw_fd(), 2);

            let mut pid: libc::pid_t = 0;
            let rc = libc::posix_spawn(
                &mut pid,
                program.as_ptr(),
                &actions,
                &attr,
                argv.as_ptr(),
                envp.as_ptr(),
            );
            libc::posix_spawn_file_actions_destroy(&mut actions);
            libc::posix_spawnattr_destroy(&mut attr);
            if rc != 0 {
                return Err(std::io::Error::from_raw_os_error(rc).into());
            }
            Ok(pid as u32)
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use std::{ffi::OsStr, path::Path, process::Stdio};

    use anyhow::Result;

    pub fn self_responsible() -> Option<bool> {
        None
    }

    pub fn spawn(
        exe: &Path,
        args: &[&OsStr],
        log: &std::fs::File,
        extra_env: &[(&str, String)],
    ) -> Result<u32> {
        let mut command = std::process::Command::new(exe);
        command
            .args(args)
            .envs(extra_env.iter().map(|(k, v)| (*k, v.as_str())))
            .stdin(Stdio::null())
            .stdout(log.try_clone()?)
            .stderr(log.try_clone()?);
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        Ok(command.spawn()?.id())
    }
}

/// Set on a daemon that restarted itself through [`respawn_if_attributed_elsewhere`],
/// so it never does so twice.
const RESPAWNED_ENV: &str = "AGONSO_RESPAWNED";

/// A daemon started the old way (by a terminal, or by an older daemon after an
/// update) is attributed to whoever started it. Start a properly detached copy
/// of `exe` and return `true`; the caller then exits. Development builds (in a
/// cargo `target` directory) are left alone, so tests can manage them.
pub fn respawn_if_attributed_elsewhere(exe: &Path, log: &Path) -> bool {
    if std::env::var_os(RESPAWNED_ENV).is_some()
        || std::env::var_os("AGONSO_NO_RESPAWN").is_some()
        || exe.components().any(|c| c.as_os_str() == "target")
        || imp::self_responsible() != Some(false)
    {
        return false;
    }
    let mut env = vec![
        (RESPAWNED_ENV, "1".to_string()),
        (WAIT_FOR_PID_ENV, std::process::id().to_string()),
    ];
    if is_successor() {
        env.push((SUCCESSOR_ENV, "1".to_string()));
    }
    match spawn_daemon(exe, log, &env) {
        Ok(pid) => {
            eprintln!("restarting the daemon detached from its parent (new pid {pid})");
            true
        }
        Err(err) => {
            eprintln!("could not restart the daemon detached: {err:#}");
            false
        }
    }
}

/// This daemon was started to replace another one after an update, rather
/// than by a client that found no daemon running.
pub fn is_successor() -> bool {
    std::env::var_os(SUCCESSOR_ENV).is_some()
}

/// Called first thing by a daemon: if it replaces another one (after an
/// update), wait until that process has exited, at most `limit`.
pub fn wait_for_predecessor(limit: std::time::Duration) {
    let Some(pid) = std::env::var(WAIT_FOR_PID_ENV)
        .ok()
        .and_then(|p| p.trim().parse::<i32>().ok())
        .filter(|p| *p > 1)
    else {
        return;
    };
    let deadline = std::time::Instant::now() + limit;
    while alive(pid) && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
}

fn alive(pid: i32) -> bool {
    #[cfg(unix)]
    {
        // SAFETY: signal 0 only checks that the process exists.
        unsafe { libc::kill(pid, 0) == 0 }
    }
    #[cfg(not(unix))]
    {
        let _ = pid;
        false
    }
}
