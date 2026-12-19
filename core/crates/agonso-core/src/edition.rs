//! Build edition: which servers this build may talk to.
//!
//! This is the **public** (LGPL) edition. It has no default servers: you run
//! your own pairing rendezvous (`rendezvous/` in this repository) and, if you
//! want a fallback for machines that can't connect directly, your own
//! `iroh-relay` (`packaging/relay/`). Servers operated by Agonso
//! (`*.agonso.com`) are refused, also when a config file names them.
//!
//! Without a relay, machines connect directly only (same network, or NAT
//! hole punching).

use anyhow::{Result, bail};

/// Edition name, reported in the daemon status.
pub const NAME: &str = "public";

/// No default rendezvous: set `rendezvous_url` to your own.
pub const DEFAULT_RENDEZVOUS: Option<&str> = None;

/// No default relay: set `relay_url` to your own `iroh-relay`.
pub const DEFAULT_RELAY_URL: Option<&str> = None;

/// Only relays you run yourself (`relay_url = "n0"` is not accepted).
pub const PUBLIC_N0_RELAYS: bool = false;

/// Second addresses of the servers above, `(main origin, mirror origin)`:
/// none in this edition. See [`crate::mirrors`].
pub const MIRRORS: &[(&str, &str)] = &[];

/// No default update feed (set `update_url` to a feed of your own builds).
pub const DEFAULT_FEED_BASE: Option<&str> = None;

/// Where people download this edition by hand.
pub const DOWNLOAD_PAGE: &str = "https://github.com/blazejzet/agonso-mac";

/// The Apple developer team that signs this edition's releases. This
/// edition is built by whoever uses it: updates must be signed by the team
/// of the installed copy, if it has one.
pub const SIGNING_TEAM: Option<&str> = None;

/// No relay plans, usage reports or App Store licenses.
pub const RELAY_PLANS: bool = false;

/// No push service by default: the official iPhone app's pushes need
/// Agonso's Apple key. `push_url` may name a push service of your own.
pub const DEFAULT_PUSH_URL: Option<&str> = None;

/// Domains this edition never connects to (they and their subdomains): Agonso's
/// servers under their main and second names.
const REFUSED_DOMAINS: &[&str] = &["agonso.com", "agonso.zyglarski.pl"];

/// Fail if this build may not connect to `url` (rendezvous, relay, update
/// feed): servers operated by Agonso are refused.
pub fn check_endpoint(url: &str) -> Result<()> {
    let url = url.trim();
    let parsed = match url::Url::parse(url) {
        Ok(parsed) => parsed,
        Err(err) => bail!("invalid server address {url:?}: {err}"),
    };
    let host = parsed
        .host_str()
        .unwrap_or_default()
        .trim_end_matches('.')
        .to_ascii_lowercase();
    for domain in REFUSED_DOMAINS {
        if host == *domain || host.ends_with(&format!(".{domain}")) {
            bail!(
                "{host} is operated by Agonso and is not available to the public edition; \
                 use a rendezvous/relay you run yourself"
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_agonso_servers() {
        for url in [
            "https://app.agonso.com",
            "https://relay.agonso.com/",
            "wss://APP.Agonso.com/v1/mailbox/12",
            "https://agonso.com./updates/stable.json",
            "https://app.agonso.zyglarski.pl",
            "https://relay.agonso.zyglarski.pl/",
            "not a url",
        ] {
            assert!(check_endpoint(url).is_err(), "{url}");
        }
        for url in [
            "https://rendezvous.example.com",
            "https://relay.example.org",
            "http://192.168.1.10:8787",
            "https://notagonso.com",
            "https://zyglarski.pl",
        ] {
            assert!(check_endpoint(url).is_ok(), "{url}");
        }
    }
}
