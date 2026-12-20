//! Second addresses of the edition's servers ([`crate::edition::MIRRORS`]).
//!
//! Some networks block the main domain (a firewall that filters "unrated"
//! sites, or one that inspects TLS). Every place that talks to the edition's
//! servers asks [`alternatives`] for the addresses to try, in order: the one
//! it was given, then its twin. The twin of a mirror is the main address, so a
//! machine configured with the mirror still tries the main one.
//!
//! Nothing here weakens what is checked: update feeds are signed and every
//! download is checked against the feed, the Worker verifies signatures, and
//! the relay only carries end-to-end encrypted QUIC.

use std::future::Future;

use crate::edition::MIRRORS;

/// `url` and, when it points at one of the edition's servers, the same path at
/// the other address. Order: `url` first.
pub fn alternatives(url: &str) -> Vec<String> {
    alternatives_in(MIRRORS, url)
}

/// The same address at the other name, if `url` points at one of the
/// edition's servers.
pub fn twin(url: &str) -> Option<String> {
    twin_in(MIRRORS, url)
}

/// Every address of the server at `url`, `url` first (see [`alternatives`]).
pub fn alternatives_in(table: &[(&str, &str)], url: &str) -> Vec<String> {
    let mut all = vec![url.to_string()];
    all.extend(twin_in(table, url));
    all
}

fn twin_in(table: &[(&str, &str)], url: &str) -> Option<String> {
    let url = url.trim();
    for (main, mirror) in table {
        for (from, to) in [(main, mirror), (mirror, main)] {
            if let Some(rest) = strip_origin(url, from) {
                return Some(format!("{to}{rest}"));
            }
        }
    }
    None
}

/// The rest of `url` after `origin`, when `url` is at that origin (same scheme
/// and host, any case; a longer host such as `origin.evil` is not).
fn strip_origin<'a>(url: &'a str, origin: &str) -> Option<&'a str> {
    let head = url.get(..origin.len())?;
    if !head.eq_ignore_ascii_case(origin) {
        return None;
    }
    let rest = &url[origin.len()..];
    (rest.is_empty() || rest.starts_with(['/', '?', '#'])).then_some(rest)
}

/// Run `attempt` on every address of `url` until one succeeds; `retry` says
/// whether an error is worth trying the next address for (a network that
/// can't reach the server, not the server's own answer). The error of the
/// first address is returned when none works, since that is the one people
/// configured.
pub async fn first_ok<T, E, F, Fut>(
    url: &str,
    retry: impl Fn(&E) -> bool,
    mut attempt: F,
) -> Result<T, E>
where
    F: FnMut(String) -> Fut,
    Fut: Future<Output = Result<T, E>>,
{
    let mut first_err = None;
    for candidate in alternatives(url) {
        match attempt(candidate.clone()).await {
            Ok(v) => {
                if first_err.is_some() {
                    tracing::info!("reached {candidate} (the main address did not answer)");
                }
                return Ok(v);
            }
            Err(e) => {
                let again = retry(&e);
                if first_err.is_none() {
                    first_err = Some(e);
                }
                if !again {
                    break;
                }
            }
        }
    }
    Err(first_err.expect("alternatives() is never empty"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const TABLE: &[(&str, &str)] = &[
        ("https://example.com", "https://mirror.example.net"),
        ("https://app.example.com", "https://app.mirror.example.net"),
    ];

    #[test]
    fn a_main_address_gets_its_mirror_and_back() {
        assert_eq!(
            alternatives_in(TABLE, "https://example.com/updates/stable.json"),
            [
                "https://example.com/updates/stable.json",
                "https://mirror.example.net/updates/stable.json"
            ]
        );
        assert_eq!(
            alternatives_in(TABLE, "https://app.mirror.example.net"),
            ["https://app.mirror.example.net", "https://app.example.com"]
        );
        assert_eq!(
            alternatives_in(TABLE, "HTTPS://App.Example.com/v1/usage?x=1"),
            [
                "HTTPS://App.Example.com/v1/usage?x=1",
                "https://app.mirror.example.net/v1/usage?x=1"
            ]
        );
    }

    #[test]
    fn other_hosts_get_no_mirror() {
        for url in [
            "https://example.community/x",
            "https://example.com.evil.test/x",
            "https://evil.test/https://example.com",
            "http://example.com/x",
            "https://example.com:8443/x",
            "",
        ] {
            assert_eq!(alternatives_in(TABLE, url), [url], "{url}");
        }
    }

    #[tokio::test]
    async fn first_ok_moves_on_only_when_asked() {
        // The official edition has mirrors; the public one has none (one attempt).
        let Some((main, mirror)) = MIRRORS.first() else {
            return;
        };
        let tried = std::sync::Mutex::new(Vec::new());
        let got: Result<String, &str> = first_ok(
            main,
            |_| true,
            |u| {
                tried.lock().unwrap().push(u.clone());
                async move { if u == *main { Err("blocked") } else { Ok(u) } }
            },
        )
        .await;
        assert_eq!(got.as_deref(), Ok(*mirror));
        assert_eq!(tried.lock().unwrap().len(), 2);

        let got: Result<String, &str> =
            first_ok(main, |_| false, |_| async { Err("the server said no") }).await;
        assert_eq!(got, Err("the server said no"));

        let got: Result<String, String> = first_ok(
            main,
            |_| true,
            |u| async move { Err(format!("failed {u}")) },
        )
        .await;
        assert_eq!(got, Err(format!("failed {main}")));
    }
}
