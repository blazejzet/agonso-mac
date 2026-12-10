//! Start the daemon at login with a per-user LaunchAgent (macOS).

use std::path::PathBuf;

use anyhow::{Context, Result, bail};

const LABEL: &str = agonso_core::updates::restart::LAUNCHD_LABEL;

fn plist_path() -> Result<PathBuf> {
    let home = std::env::var_os("HOME").context("HOME is not set")?;
    Ok(PathBuf::from(home)
        .join("Library/LaunchAgents")
        .join(format!("{LABEL}.plist")))
}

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

fn domain() -> String {
    // `id -u` avoids a libc dependency just for getuid().
    let uid = std::process::Command::new("/usr/bin/id")
        .arg("-u")
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_else(|_| "501".into());
    format!("gui/{uid}")
}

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

pub fn is_enabled() -> bool {
    plist_path().map(|p| p.exists()).unwrap_or(false)
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}
