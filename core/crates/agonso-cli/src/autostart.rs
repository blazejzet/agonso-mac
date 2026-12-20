//! Start the daemon at login: a per-user LaunchAgent on macOS, a systemd
//! user unit on Linux.

#[cfg(target_os = "linux")]
pub use linux::{disable, enable, is_enabled};

#[cfg(target_os = "macos")]
use std::path::PathBuf;

#[cfg(target_os = "macos")]
use anyhow::{Context, Result, bail};

#[cfg(target_os = "macos")]
const LABEL: &str = agonso_core::updates::restart::LAUNCHD_LABEL;

#[cfg(target_os = "macos")]
fn plist_path() -> Result<PathBuf> {
    let home = std::env::var_os("HOME").context("HOME is not set")?;
    Ok(PathBuf::from(home)
        .join("Library/LaunchAgents")
        .join(format!("{LABEL}.plist")))
}

#[cfg(target_os = "macos")]
fn launchctl(args: &[&str]) -> Result<()> {
    let status = std::process::Command::new("/bin/launchctl")
        .args(args)
        .status()
        .context("running launchctl")?;
    if !status.success() {
        bail!("launchctl {} failed", args.join(" "));
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn domain() -> String {
    // `id -u` avoids a libc dependency just for getuid().
    let uid = std::process::Command::new("/usr/bin/id")
        .arg("-u")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_else(|_| "501".into());
    format!("gui/{uid}")
}

#[cfg(target_os = "macos")]
/// Install and load the LaunchAgent pointing at the current executable.
pub fn enable(log: &std::path::Path) -> Result<PathBuf> {
    let exe = std::env::current_exe()?.canonicalize()?;
    let path = plist_path()?;
    // AGONSO_LAUNCHD tells the daemon that launchd restarts it after an update.
    let mut vars = String::from("<key>AGONSO_LAUNCHD</key><string>1</string>");
    if let Some(home) = std::env::var_os("AGONSO_HOME") {
        vars.push_str(&format!(
            "<key>AGONSO_HOME</key><string>{}</string>",
            xml_escape(&home.to_string_lossy())
        ));
    }
    let env = format!("  <key>EnvironmentVariables</key>\n  <dict>{vars}</dict>\n");
    let plist = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>{LABEL}</string>
  <key>ProgramArguments</key>
  <array><string>{exe}</string><string>daemon</string></array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>
  <key>ProcessType</key><string>Background</string>
  <key>StandardOutPath</key><string>{log}</string>
  <key>StandardErrorPath</key><string>{log}</string>
{env}</dict>
</plist>
"#,
        exe = xml_escape(&exe.to_string_lossy()),
        log = xml_escape(&log.to_string_lossy()),
    );
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let _ = launchctl(&["bootout", &format!("{}/{LABEL}", domain())]);
    std::fs::write(&path, plist)?;
    launchctl(&["bootstrap", &domain(), &path.to_string_lossy()])?;
    Ok(path)
}

#[cfg(target_os = "macos")]
/// Unload and remove the LaunchAgent.
pub fn disable() -> Result<bool> {
    let path = plist_path()?;
    let _ = launchctl(&["bootout", &format!("{}/{LABEL}", domain())]);
    if path.exists() {
        std::fs::remove_file(&path)?;
        return Ok(true);
    }
    Ok(false)
}

#[cfg(target_os = "macos")]
pub fn is_enabled() -> bool {
    plist_path().map(|p| p.exists()).unwrap_or(false)
}

#[cfg(target_os = "macos")]
fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(target_os = "linux")]
mod linux {
    use std::path::{Path, PathBuf};

    use anyhow::{Context, Result, bail};

    const UNIT: &str = "agonso.service";

    fn unit_path() -> Result<PathBuf> {
        let config = match std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
            Some(dir) => PathBuf::from(dir),
            None => {
                PathBuf::from(std::env::var_os("HOME").context("HOME is not set")?).join(".config")
            }
        };
        Ok(config.join("systemd/user").join(UNIT))
    }

    fn systemctl(args: &[&str]) -> Result<()> {
        let status = std::process::Command::new("systemctl")
            .arg("--user")
            .args(args)
            .status()
            .context("running systemctl (is systemd running for this user?)")?;
        if !status.success() {
            bail!("systemctl --user {} failed", args.join(" "));
        }
        Ok(())
    }

    /// Values in a unit file: quoted, with `%`, `\` and `"` escaped.
    fn quoted(value: &str) -> String {
        format!(
            "\"{}\"",
            value
                .replace('\\', "\\\\")
                .replace('"', "\\\"")
                .replace('%', "%%")
        )
    }

    pub(crate) fn unit_text(exe: &Path, log: &Path, home: Option<&str>) -> String {
        let mut env = String::from("Environment=AGONSO_SUPERVISED=1\n");
        if let Some(home) = home {
            env.push_str(&format!(
                "Environment={}\n",
                quoted(&format!("AGONSO_HOME={home}"))
            ));
        }
        format!(
            "[Unit]\n\
             Description=Agonso: this computer in your circle\n\
             Wants=network-online.target\n\
             After=network-online.target\n\
             \n\
             [Service]\n\
             ExecStart={exe} daemon\n\
             {env}\
             Restart=on-failure\n\
             RestartSec=2\n\
             StandardOutput=append:{log}\n\
             StandardError=append:{log}\n\
             \n\
             [Install]\n\
             WantedBy=default.target\n",
            exe = quoted(&exe.to_string_lossy()),
            log = log.to_string_lossy().replace('%', "%%"),
        )
    }

    /// Install, enable and start the user unit for the current executable.
    pub fn enable(log: &Path) -> Result<PathBuf> {
        let exe = std::env::current_exe()?.canonicalize()?;
        let path = unit_path()?;
        let home = std::env::var("AGONSO_HOME").ok();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&path, unit_text(&exe, log, home.as_deref()))?;
        systemctl(&["daemon-reload"])?;
        systemctl(&["enable", "--now", UNIT])?;
        Ok(path)
    }

    /// Stop, disable and remove the user unit.
    pub fn disable() -> Result<bool> {
        let path = unit_path()?;
        let _ = systemctl(&["disable", "--now", UNIT]);
        if path.exists() {
            std::fs::remove_file(&path)?;
            let _ = systemctl(&["daemon-reload"]);
            return Ok(true);
        }
        Ok(false)
    }

    pub fn is_enabled() -> bool {
        unit_path().map(|p| p.exists()).unwrap_or(false)
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn unit_quotes_paths() {
            let text = super::unit_text(
                std::path::Path::new("/home/a b/.local/bin/agonso"),
                std::path::Path::new("/home/a b/.agonso/daemon.log"),
                Some("/srv/100%"),
            );
            assert!(text.contains("ExecStart=\"/home/a b/.local/bin/agonso\" daemon"));
            assert!(text.contains("Environment=\"AGONSO_HOME=/srv/100%%\""));
            assert!(text.contains("Restart=on-failure"));
        }
    }
}
