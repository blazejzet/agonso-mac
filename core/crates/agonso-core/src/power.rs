//! Keeping the Mac awake for the circle.
//!
//! A sleeping Mac drops out of the circle: macOS wakes it briefly for
//! maintenance or an incoming packet, it reconnects, and a minute later it is
//! asleep again. Agonso's traffic doesn't count as user activity, so a Mac
//! Studio with a short sleep timer flickers online and offline.
//!
//! [`SleepBlocker`] holds a `PreventUserIdleSystemSleep` power assertion (what
//! `caffeinate -i` does): the system doesn't sleep when idle, the display
//! still does, and closing a laptop's lid or choosing Sleep still sleeps it.
//! The daemon holds it only while the Mac runs on AC power (see
//! `Daemon::sync_power`).

/// Name of the assertion as `pmset -g assertions` shows it.
pub const ASSERTION_NAME: &str = "Agonso: keeping this Mac reachable by the circle";

/// Whether the Mac runs on AC power (true when it can't tell, e.g. a
/// desktop Mac or another platform).
pub fn on_ac_power() -> bool {
    imp::on_ac_power()
}

/// While alive, idle system sleep is prevented. Dropping it lets the Mac
/// sleep again.
pub struct SleepBlocker(#[allow(dead_code)] imp::Assertion);

impl SleepBlocker {
    pub fn new() -> anyhow::Result<Self> {
        imp::Assertion::new(ASSERTION_NAME).map(Self)
    }
}

impl std::fmt::Debug for SleepBlocker {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SleepBlocker")
    }
}

#[cfg(target_os = "macos")]
mod imp {
    use std::{
        ffi::{CString, c_char, c_void},
        ptr,
    };

    use anyhow::{Result, anyhow};

    type CFStringRef = *const c_void;
    type CFTypeRef = *const c_void;

    const UTF8: u32 = 0x0800_0100;
    const ASSERTION_ON: u32 = 255;

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFStringCreateWithCString(
            alloc: *const c_void,
            text: *const c_char,
            encoding: u32,
        ) -> CFStringRef;
        fn CFStringGetCString(
            text: CFStringRef,
            buffer: *mut c_char,
            size: isize,
            encoding: u32,
        ) -> u8;
        fn CFRelease(value: CFTypeRef);
    }

    #[link(name = "IOKit", kind = "framework")]
    unsafe extern "C" {
        fn IOPMAssertionCreateWithName(
            kind: CFStringRef,
            level: u32,
            name: CFStringRef,
            id: *mut u32,
        ) -> i32;
        fn IOPMAssertionRelease(id: u32) -> i32;
        fn IOPSCopyPowerSourcesInfo() -> CFTypeRef;
        fn IOPSGetProvidingPowerSourceType(info: CFTypeRef) -> CFStringRef;
    }

    /// An owned CFString.
    struct CfString(CFStringRef);

    impl CfString {
        fn new(text: &str) -> Result<Self> {
            let text = CString::new(text)?;
            let value = unsafe { CFStringCreateWithCString(ptr::null(), text.as_ptr(), UTF8) };
            if value.is_null() {
                return Err(anyhow!("CFStringCreateWithCString failed"));
            }
            Ok(Self(value))
        }
    }

    impl Drop for CfString {
        fn drop(&mut self) {
            unsafe { CFRelease(self.0) }
        }
    }

    pub struct Assertion(u32);

    impl Assertion {
        pub fn new(name: &str) -> Result<Self> {
            let kind = CfString::new("PreventUserIdleSystemSleep")?;
            let name = CfString::new(name)?;
            let mut id = 0u32;
            let status =
                unsafe { IOPMAssertionCreateWithName(kind.0, ASSERTION_ON, name.0, &mut id) };
            if status != 0 {
                return Err(anyhow!("IOPMAssertionCreateWithName failed ({status:#x})"));
            }
            Ok(Self(id))
        }
    }

    impl Drop for Assertion {
        fn drop(&mut self) {
            unsafe {
                IOPMAssertionRelease(self.0);
            }
        }
    }

    pub fn on_ac_power() -> bool {
        unsafe {
            let info = IOPSCopyPowerSourcesInfo();
            if info.is_null() {
                return true;
            }
            // Not owned (Get rule); valid while `info` is.
            let source = IOPSGetProvidingPowerSourceType(info);
            let mut buffer = [0 as c_char; 64];
            let known = !source.is_null()
                && CFStringGetCString(source, buffer.as_mut_ptr(), buffer.len() as isize, UTF8)
                    != 0;
            CFRelease(info);
            if !known {
                return true;
            }
            let source = std::ffi::CStr::from_ptr(buffer.as_ptr()).to_string_lossy();
            source != "Battery Power"
        }
    }
}

#[cfg(not(target_os = "macos"))]
mod imp {
    use anyhow::Result;

    pub struct Assertion;

    impl Assertion {
        pub fn new(_name: &str) -> Result<Self> {
            Ok(Self)
        }
    }

    pub fn on_ac_power() -> bool {
        true
    }
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn assertion_is_visible_while_held() {
        let assertions = || {
            std::process::Command::new("pmset")
                .args(["-g", "assertions"])
                .output()
                .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
                .unwrap_or_default()
        };
        let blocker = SleepBlocker::new().unwrap();
        let pid = format!("pid {}(", std::process::id());
        let held = assertions();
        assert!(
            held.lines()
                .any(|l| l.contains(&pid) && l.contains(ASSERTION_NAME)),
            "{held}"
        );
        drop(blocker);
        let released = assertions();
        assert!(
            !released
                .lines()
                .any(|l| l.contains(&pid) && l.contains(ASSERTION_NAME))
        );
        // Doesn't crash, whatever the answer.
        let _ = on_ac_power();
    }
}
