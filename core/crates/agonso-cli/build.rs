//! Embeds `macos/Info.plist` into the `agonso` binary (`__TEXT,__info_plist`).
//!
//! macOS asks for "Local Network" access only for programs that explain why
//! (`NSLocalNetworkUsageDescription`). Without it, a standalone daemon (e.g.
//! started by launchd on a headless Mac) is silently cut off from the LAN and
//! can only reach other Macs through the relay.

fn main() {
    let plist = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("macos/Info.plist");
    println!("cargo:rerun-if-changed={}", plist.display());
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        println!(
            "cargo:rustc-link-arg-bins=-Wl,-sectcreate,__TEXT,__info_plist,{}",
            plist.display()
        );
    }
}
