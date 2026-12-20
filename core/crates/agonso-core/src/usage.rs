//! Relay usage metering and the circle's plan (`docs/USAGE_AND_LICENSES.md`).
//!
//! * **Metering.** iroh counts, endpoint-wide, the bytes its socket sends and
//!   receives per transport (`send_relay`, `recv_data_relay`, `send_ipv4/6`,
//!   `recv_data_ipv4/6`). [`Meter`] turns snapshots of those counters into
//!   monthly totals (UTC calendar months) that survive restarts (`usage.json`).
//! * **Reporting.** The totals go to the Worker (`POST /v1/usage/report`),
//!   signed with the machine key; the answer is the circle status (plan, used
//!   bytes, state, throttle speed), kept as the last status.
//! * **Thresholds.** Each threshold (`warning`, `over`) is announced once per
//!   month ([`UsageNotice`]); the apps turn it into a notification.
//!
//! The pure parts live here (unit-tested); the daemon glue is in
//! `daemon/usage_ext.rs`.

use std::path::{Path, PathBuf};

use anyhow::Result;
use base64::Engine;
use iroh::SecretKey;
use serde::{Deserialize, Serialize};

use crate::{
    control::types::{CircleUsageStatus, MachineTraffic, UsageNotice},
    util::{read_json, write_json},
};

/// Snapshot of the four counters.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Counters {
    pub relay_tx: u64,
    pub relay_rx: u64,
    pub direct_tx: u64,
    pub direct_rx: u64,
}

impl Counters {
    /// What was added since `earlier`. A counter that went down was reset
    /// (a new endpoint): all of its current value is new.
    pub fn since(&self, earlier: &Counters) -> Counters {
        let d = |now: u64, then: u64| if now >= then { now - then } else { now };
        Counters {
            relay_tx: d(self.relay_tx, earlier.relay_tx),
            relay_rx: d(self.relay_rx, earlier.relay_rx),
            direct_tx: d(self.direct_tx, earlier.direct_tx),
            direct_rx: d(self.direct_rx, earlier.direct_rx),
        }
    }

    fn add(&mut self, other: &Counters) {
        self.relay_tx = self.relay_tx.saturating_add(other.relay_tx);
        self.relay_rx = self.relay_rx.saturating_add(other.relay_rx);
        self.direct_tx = self.direct_tx.saturating_add(other.direct_tx);
        self.direct_rx = self.direct_rx.saturating_add(other.direct_rx);
    }
}

/// Read iroh's endpoint-wide socket counters (bytes).
pub fn endpoint_counters(endpoint: &iroh::Endpoint) -> Counters {
    let socket = &endpoint.metrics().socket;
    Counters {
        relay_tx: socket.send_relay.get(),
        relay_rx: socket.recv_data_relay.get(),
        direct_tx: socket.send_ipv4.get() + socket.send_ipv6.get(),
        direct_rx: socket.recv_data_ipv4.get() + socket.recv_data_ipv6.get(),
    }
}

// ───────────────────────────── calendar ─────────────────────────────

/// Days since 1970-01-01 → (year, month, day) (proleptic Gregorian, UTC).
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = yoe + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

/// (year, month, day) → days since 1970-01-01.
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let m = i64::from(month);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The UTC calendar month of a unix time, `"2026-12"`.
pub fn month_of(ts: u64) -> String {
    let (y, m, _) = civil_from_days((ts / 86_400) as i64);
    format!("{y:04}-{m:02}")
}

/// `"2026-12-10"` for a unix time (UTC).
pub fn date_of(ts: u64) -> String {
    let (y, m, d) = civil_from_days((ts / 86_400) as i64);
    format!("{y:04}-{m:02}-{d:02}")
}

/// Start of the month after `month` (`"2026-12"` → 2027-01-01 00:00 UTC).
pub fn next_month_start(month: &str) -> Option<u64> {
    let (y, m) = month.split_once('-')?;
    let (y, m): (i64, u32) = (y.parse().ok()?, m.parse().ok()?);
    if !(1..=12).contains(&m) {
        return None;
    }
    let (y, m) = if m == 12 { (y + 1, 1) } else { (y, m + 1) };
    u64::try_from(days_from_civil(y, m, 1) * 86_400).ok()
}

// ───────────────────────────── the meter ─────────────────────────────

/// `usage.json` in the Agonso home.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UsageFile {
    /// The month the totals are for.
    pub month: String,
    pub totals: Counters,
    /// Thresholds (`warning`, `over`) already announced for `month`.
    pub announced: Vec<String>,
    /// The latest of them.
    pub notice: Option<UsageNotice>,
    /// Last circle status from the Worker (for `month`).
    pub status: Option<CircleUsageStatus>,
    /// Last successful report (unix seconds).
    pub updated_at: Option<u64>,
}

/// Monthly totals from snapshots of iroh's counters.
#[derive(Debug, Clone)]
pub struct Meter {
    file: UsageFile,
    last: Option<Counters>,
    /// Count relay bytes (only traffic through Agonso's relay is metered).
    count_relay: bool,
}

impl Meter {
    pub fn new(mut file: UsageFile, now: u64, count_relay: bool) -> Self {
        if file.month.is_empty() {
            file.month = month_of(now);
        }
        let mut meter = Self {
            file,
            last: None,
            count_relay,
        };
        meter.rollover(now);
        meter
    }

    /// Load `usage.json` (a broken file starts the month over).
    pub fn load(path: &Path, now: u64, count_relay: bool) -> Self {
        let file = read_json::<UsageFile>(path)
            .ok()
            .flatten()
            .unwrap_or_default();
        Self::new(file, now, count_relay)
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        write_json(path, &self.file)
    }

    pub fn file(&self) -> &UsageFile {
        &self.file
    }

    pub fn count_relay(&self) -> bool {
        self.count_relay
    }

    /// Start a new month when `now` is in another one. Returns whether it did.
    pub fn rollover(&mut self, now: u64) -> bool {
        let month = month_of(now);
        if self.file.month == month {
            return false;
        }
        self.file.month = month;
        self.file.totals = Counters::default();
        self.file.announced.clear();
        self.file.notice = None;
        self.file.status = None;
        true
    }

    /// Add what iroh counted since the previous snapshot. The first snapshot
    /// counts in full: the counters start at zero when the endpoint binds.
    pub fn sample(&mut self, raw: Counters, now: u64) {
        self.rollover(now);
        let mut delta = match &self.last {
            Some(last) => raw.since(last),
            None => raw,
        };
        self.last = Some(raw);
        if !self.count_relay {
            delta.relay_tx = 0;
            delta.relay_rx = 0;
        }
        self.file.totals.add(&delta);
    }

    pub fn this_machine(&self) -> MachineTraffic {
        let t = &self.file.totals;
        MachineTraffic {
            relay_tx: t.relay_tx,
            relay_rx: t.relay_rx,
            direct_tx: t.direct_tx,
            direct_rx: t.direct_rx,
            month: self.file.month.clone(),
        }
    }

    /// Keep a status from the Worker; returns a newly announced threshold.
    pub fn apply_status(&mut self, status: CircleUsageStatus, now: u64) -> Option<UsageNotice> {
        self.rollover(now);
        self.file.updated_at = Some(now);
        let notice = self.announce(&status, now);
        self.file.status = Some(status);
        notice
    }

    /// Thresholds `status` reached that were not announced yet this month.
    fn announce(&mut self, status: &CircleUsageStatus, now: u64) -> Option<UsageNotice> {
        if status.month != self.file.month {
            return None; // another month (clock skew): nothing to say about this one
        }
        let warning_ratio = if status.warning_ratio > 0.0 {
            status.warning_ratio
        } else {
            0.8
        };
        let mut reached = Vec::new();
        if matches!(status.state.as_str(), "warning" | "over") || status.ratio >= warning_ratio {
            reached.push("warning");
        }
        if status.state == "over" {
            reached.push("over");
        }
        let mut newest = None;
        for threshold in reached {
            if !self.file.announced.iter().any(|a| a == threshold) {
                self.file.announced.push(threshold.to_string());
                newest = Some(threshold);
            }
        }
        let threshold = newest?;
        let notice = UsageNotice {
            key: format!("{}:{threshold}", status.month),
            threshold: threshold.to_string(),
            month: status.month.clone(),
            used_bytes: status.used_bytes,
            limit_bytes: status.limit_bytes,
            ratio: status.ratio,
            at: now,
        };
        self.file.notice = Some(notice.clone());
        Some(notice)
    }

    /// The speed relayed sends must be limited to, if any: the last status
    /// (for this month) says the circle is over its limit with a throttle.
    pub fn throttle_rate(&self) -> Option<u64> {
        if !self.count_relay {
            return None;
        }
        let status = self.file.status.as_ref()?;
        (status.month == self.file.month && status.state == "over")
            .then_some(status.throttle_bps?)
            .filter(|bps| *bps > 0)
    }
}

// ───────────────────────────── the Worker ─────────────────────────────

/// Body of `POST /v1/usage/report` (field order as in the contract).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsageReport {
    pub circle: String,
    pub machine: String,
    /// `macos`, `ios` or `linux`.
    pub platform: String,
    pub version: String,
    /// The circle's controller, as this machine knows it.
    pub controller: String,
    /// From the controller only: the ids of the circle's machines, so the
    /// server can tell them from machines that merely know the circle's id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub members: Option<Vec<String>>,
    /// From the controller only, for circles whose id was made from its key:
    /// the salt that shows it (see [`crate::circle::circle_id_for`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub circle_proof: Option<String>,
    pub month: String,
    pub relay_tx: u64,
    pub relay_rx: u64,
    pub direct_tx: u64,
    pub direct_rx: u64,
    pub ts: u64,
}

/// Body of `POST /v1/license/appstore`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LicenseSubmission {
    pub circle: String,
    pub machine: String,
    pub signed_transaction: String,
    pub ts: u64,
}

/// `X-Agonso-Signature`: standard padded base64 of the ed25519 signature of
/// the exact body bytes.
pub fn signature_header(key: &SecretKey, body: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(key.sign(body).to_bytes())
}

/// A failed Worker request.
#[derive(Debug, Clone)]
pub struct WorkerError {
    /// The Worker's HTTP status, if it answered.
    pub status: Option<u16>,
    pub message: String,
    /// Seconds to wait (`429` with `Retry-After`).
    pub retry_after: Option<u64>,
}

impl std::fmt::Display for WorkerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for WorkerError {}

impl WorkerError {
    pub fn local(message: impl Into<String>) -> Self {
        Self {
            status: None,
            message: message.into(),
            retry_after: None,
        }
    }
}

/// Parse a Worker answer: `200` → the circle status, else an error with the
/// Worker's `{"error": "..."}` text when it sent one.
pub fn parse_answer(
    status: u16,
    body: &[u8],
    retry_after: Option<u64>,
) -> Result<CircleUsageStatus, WorkerError> {
    if (200..300).contains(&status) {
        return serde_json::from_slice::<CircleUsageStatus>(body).map_err(|err| WorkerError {
            status: Some(status),
            message: format!("unexpected answer from the usage service: {err}"),
            retry_after: None,
        });
    }
    let text = serde_json::from_slice::<serde_json::Value>(body)
        .ok()
        .and_then(|v| v.get("error").and_then(|e| e.as_str()).map(str::to_string))
        .unwrap_or_else(|| {
            let raw = String::from_utf8_lossy(body);
            let raw = raw.trim();
            if raw.is_empty() || raw.starts_with('<') {
                String::new()
            } else {
                raw.chars().take(200).collect()
            }
        });
    let what = match status {
        401 => "the usage service refused this machine's signature",
        404 => "the usage service is not available yet",
        429 => "reported too often",
        422 => "the App Store transaction was not accepted",
        _ => "the usage service answered with an error",
    };
    Err(WorkerError {
        status: Some(status),
        message: if text.is_empty() {
            format!("{what} (HTTP {status})")
        } else {
            format!("{what} (HTTP {status}): {text}")
        },
        retry_after,
    })
}

/// `{rendezvous}/v1/...`.
pub fn worker_url(rendezvous: &str, path: &str) -> String {
    format!("{}{path}", rendezvous.trim().trim_end_matches('/'))
}

/// POST `body` (already serialized) to the Worker, signed: at `url`, or at its
/// mirror when the main address can't be reached ([`crate::mirrors`]).
pub async fn post_signed(
    http: &reqwest::Client,
    url: &str,
    key: &SecretKey,
    body: Vec<u8>,
) -> Result<CircleUsageStatus, WorkerError> {
    // Only "not reached" moves on: what the Worker answers is final.
    crate::mirrors::first_ok(
        url,
        |e: &WorkerError| e.status.is_none(),
        |url| {
            let body = body.clone();
            async move { post_signed_at(http, &url, key, body).await }
        },
    )
    .await
}

async fn post_signed_at(
    http: &reqwest::Client,
    url: &str,
    key: &SecretKey,
    body: Vec<u8>,
) -> Result<CircleUsageStatus, WorkerError> {
    crate::edition::check_endpoint(url).map_err(|e| WorkerError::local(format!("{e:#}")))?;
    let signature = signature_header(key, &body);
    let response = http
        .post(url)
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .header("X-Agonso-Signature", signature)
        .body(body)
        .send()
        .await
        .map_err(|err| {
            WorkerError::local(format!(
                "could not reach the usage service: {}",
                error_chain(&err)
            ))
        })?;
    let status = response.status().as_u16();
    let retry_after = response
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().parse::<u64>().ok());
    let bytes = response
        .bytes()
        .await
        .map_err(|err| WorkerError::local(format!("reading the usage service's answer: {err}")))?;
    parse_answer(status, &bytes, retry_after)
}

fn error_chain(err: &(dyn std::error::Error + 'static)) -> String {
    let mut text = err.to_string();
    let mut source = err.source();
    while let Some(s) = source {
        let part = s.to_string();
        if !text.contains(&part) {
            text.push_str(": ");
            text.push_str(&part);
        }
        source = s.source();
    }
    text
}

/// The HTTP client for the Worker.
pub fn http_client() -> Result<reqwest::Client> {
    crate::util::install_crypto_provider();
    Ok(reqwest::Client::builder()
        .user_agent(format!("agonso/{}", crate::VERSION))
        .connect_timeout(std::time::Duration::from_secs(8))
        .timeout(std::time::Duration::from_secs(20))
        .build()?)
}

/// `usage.json` in `home`.
pub fn usage_path(home: &Path) -> PathBuf {
    home.join("usage.json")
}

// ───────────────────────────── text ─────────────────────────────

/// Decimal sizes as in the plans (GB = 10^9 B): "8.1 GB", "10 GB", "1 TB".
pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "kB", "MB", "GB", "TB"];
    if bytes < 1000 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1000.0 && unit < UNITS.len() - 1 {
        value /= 1000.0;
        unit += 1;
    }
    let rounded = (value * 10.0).round() / 10.0;
    if rounded >= 100.0 || rounded.fract() == 0.0 {
        format!("{} {}", rounded.round() as u64, UNITS[unit])
    } else {
        format!("{rounded:.1} {}", UNITS[unit])
    }
}

/// Throttle speed: 125 000 B/s → "1 Mb/s".
pub fn format_speed(bytes_per_sec: u64) -> String {
    let mbit = bytes_per_sec as f64 * 8.0 / 1_000_000.0;
    let rounded = (mbit * 10.0).round() / 10.0;
    if rounded.fract() == 0.0 {
        format!("{} Mb/s", rounded as u64)
    } else {
        format!("{rounded:.1} Mb/s")
    }
}

/// The plan's display name.
pub fn plan_name(status: &CircleUsageStatus) -> String {
    // The name comes from the server and ends up on screen and in the text
    // given to agents: a short label, nothing that reads as a sentence.
    let label = |text: &str| -> String {
        text.chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, ' ' | '-' | '+'))
            .take(24)
            .collect::<String>()
            .trim()
            .to_string()
    };
    let name = label(&status.plan.name);
    if !name.is_empty() {
        return name;
    }
    match status.plan.id.as_str() {
        "" | "free" => "Free".into(),
        "tier1" => "Tier 1".into(),
        "tier3" => "Tier 3".into(),
        other => label(other),
    }
}

/// One line about relay usage (`agonso status`, agent context, MCP):
/// `8.1 GB of 10 GB this month (Free) — upgrade in the Agonso iPhone app`.
pub fn summary_line(view: &crate::control::types::UsageView) -> Option<String> {
    let Some(status) = &view.status else {
        let sent = view.this_machine.relay_tx;
        return (sent > 0).then(|| {
            format!(
                "{} sent through the relay by this machine this month (plan not known yet)",
                format_bytes(sent)
            )
        });
    };
    let mut line = format!(
        "{} of {} this month ({})",
        format_bytes(status.used_bytes),
        format_bytes(status.limit_bytes),
        plan_name(status)
    );
    if status.state == "over" {
        line.push_str(" — over the limit");
        if let (true, Some(bps)) = (view.throttled, status.throttle_bps) {
            line.push_str(&format!(
                ", relayed traffic limited to {}",
                format_speed(bps)
            ));
        }
    }
    if status.state != "ok" && status.plan.id != "tier3" {
        line.push_str(" — upgrade in the Agonso iPhone app");
    }
    Some(line)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status(month: &str, ratio: f64, state: &str, throttle: Option<u64>) -> CircleUsageStatus {
        CircleUsageStatus {
            circle: "3f0c".repeat(8),
            month: month.into(),
            used_bytes: (ratio * 10e9) as u64,
            limit_bytes: 10_000_000_000,
            ratio,
            state: state.into(),
            policy: "throttle".into(),
            throttle_bps: throttle,
            warning_ratio: 0.8,
            ..Default::default()
        }
    }

    /// 2026-12-10 12:00 UTC.
    const DEC_10: u64 = 1_796_904_000;
    /// 2027-01-01 00:00 UTC.
    const JAN_1: u64 = 1_798_761_600;

    #[test]
    fn months_and_dates() {
        assert_eq!(month_of(0), "1970-01");
        assert_eq!(month_of(DEC_10), "2026-12");
        assert_eq!(date_of(DEC_10), "2026-12-10");
        assert_eq!(month_of(JAN_1 - 1), "2026-12");
        assert_eq!(month_of(JAN_1), "2027-01");
        assert_eq!(next_month_start("2026-12"), Some(JAN_1));
        assert_eq!(next_month_start("2027-01"), Some(JAN_1 + 31 * 86_400));
        // Leap year: 2028-02 has 29 days.
        let mar_2028 = next_month_start("2028-02").unwrap();
        assert_eq!(mar_2028 - next_month_start("2028-01").unwrap(), 29 * 86_400);
        assert_eq!(date_of(mar_2028), "2028-03-01");
        assert_eq!(next_month_start("2026-13"), None);
        assert_eq!(next_month_start("nope"), None);
    }

    #[test]
    fn deltas_handle_counter_resets() {
        let a = Counters {
            relay_tx: 100,
            relay_rx: 50,
            direct_tx: 10,
            direct_rx: 5,
        };
        let b = Counters {
            relay_tx: 150,
            relay_rx: 20, // reset: 20 is all new
            direct_tx: 10,
            direct_rx: 6,
        };
        assert_eq!(
            b.since(&a),
            Counters {
                relay_tx: 50,
                relay_rx: 20,
                direct_tx: 0,
                direct_rx: 1
            }
        );
    }

    #[test]
    fn meter_accumulates_and_rolls_over_at_utc_month_start() {
        let mut meter = Meter::new(UsageFile::default(), DEC_10, true);
        let raw = |r: u64, d: u64| Counters {
            relay_tx: r,
            relay_rx: r / 2,
            direct_tx: d,
            direct_rx: d / 2,
        };
        meter.sample(raw(1000, 4000), DEC_10);
        meter.sample(raw(1500, 5000), DEC_10 + 10);
        assert_eq!(meter.this_machine().relay_tx, 1500);
        assert_eq!(meter.this_machine().direct_tx, 5000);
        assert_eq!(meter.this_machine().month, "2026-12");
        meter.apply_status(status("2026-12", 0.9, "warning", None), DEC_10 + 20);
        assert_eq!(meter.file().announced, vec!["warning".to_string()]);

        // Last second of December, then the first of January.
        meter.sample(raw(1600, 5000), JAN_1 - 1);
        assert_eq!(meter.this_machine().relay_tx, 1600);
        meter.sample(raw(1700, 5000), JAN_1);
        let jan = meter.this_machine();
        assert_eq!(jan.month, "2027-01");
        assert_eq!(jan.relay_tx, 100, "only bytes after the rollover count");
        assert!(meter.file().announced.is_empty());
        assert!(meter.file().status.is_none(), "December's status is stale");
        assert!(meter.file().notice.is_none());
    }

    #[test]
    fn relay_is_not_counted_with_another_relay() {
        let mut meter = Meter::new(UsageFile::default(), DEC_10, false);
        meter.sample(
            Counters {
                relay_tx: 500,
                relay_rx: 500,
                direct_tx: 7,
                direct_rx: 8,
            },
            DEC_10,
        );
        let t = meter.this_machine();
        assert_eq!(
            (t.relay_tx, t.relay_rx, t.direct_tx, t.direct_rx),
            (0, 0, 7, 8)
        );
        meter.apply_status(status("2026-12", 1.2, "over", Some(125_000)), DEC_10);
        assert_eq!(meter.throttle_rate(), None);
    }

    #[test]
    fn persists_and_reloads() {
        let dir = tempfile::tempdir().unwrap();
        let path = usage_path(dir.path());
        let mut meter = Meter::load(&path, DEC_10, true);
        meter.sample(
            Counters {
                relay_tx: 42,
                ..Default::default()
            },
            DEC_10,
        );
        meter.apply_status(status("2026-12", 1.1, "over", Some(125_000)), DEC_10 + 5);
        meter.save(&path).unwrap();

        // A restart: the totals continue, iroh's counters start from zero.
        let mut again = Meter::load(&path, DEC_10 + 60, true);
        assert_eq!(again.file(), meter.file());
        assert_eq!(again.throttle_rate(), Some(125_000));
        again.sample(
            Counters {
                relay_tx: 8,
                ..Default::default()
            },
            DEC_10 + 70,
        );
        assert_eq!(again.this_machine().relay_tx, 50);
        assert_eq!(again.file().updated_at, Some(DEC_10 + 5));

        // Loaded in the next month: a fresh start.
        let jan = Meter::load(&path, JAN_1 + 5, true);
        assert_eq!(jan.this_machine().relay_tx, 0);
        assert_eq!(jan.this_machine().month, "2027-01");
        assert_eq!(jan.throttle_rate(), None);

        // A damaged file starts over instead of failing.
        std::fs::write(&path, b"{not json").unwrap();
        assert_eq!(Meter::load(&path, DEC_10, true).this_machine().relay_tx, 0);
    }

    #[test]
    fn thresholds_are_announced_once_per_month() {
        let mut meter = Meter::new(UsageFile::default(), DEC_10, true);
        assert!(
            meter
                .apply_status(status("2026-12", 0.5, "ok", None), DEC_10)
                .is_none()
        );
        let n = meter
            .apply_status(status("2026-12", 0.85, "warning", None), DEC_10 + 1)
            .unwrap();
        assert_eq!(n.threshold, "warning");
        assert_eq!(n.key, "2026-12:warning");
        assert!(
            meter
                .apply_status(status("2026-12", 0.9, "warning", None), DEC_10 + 2)
                .is_none(),
            "warning only once"
        );
        let over = meter
            .apply_status(status("2026-12", 1.01, "over", Some(125_000)), DEC_10 + 3)
            .unwrap();
        assert_eq!(over.threshold, "over");
        assert_eq!(meter.file().notice.as_ref(), Some(&over));
        assert!(
            meter
                .apply_status(status("2026-12", 1.2, "over", Some(125_000)), DEC_10 + 4)
                .is_none()
        );
        assert_eq!(meter.throttle_rate(), Some(125_000));
        // Back under (a bigger plan): no throttle, nothing new to announce.
        assert!(
            meter
                .apply_status(status("2026-12", 0.1, "ok", None), DEC_10 + 5)
                .is_none()
        );
        assert_eq!(meter.throttle_rate(), None);
        assert_eq!(meter.file().announced, vec!["warning", "over"]);

        // A new month: announced again.
        let jan = meter
            .apply_status(status("2027-01", 1.5, "over", Some(1)), JAN_1 + 1)
            .unwrap();
        assert_eq!(jan.key, "2027-01:over");
        assert_eq!(meter.file().announced, vec!["warning", "over"]);

        // Straight to over: both are recorded, the notice is the higher one.
        let mut fresh = Meter::new(UsageFile::default(), DEC_10, true);
        let n = fresh
            .apply_status(status("2026-12", 1.0, "over", None), DEC_10)
            .unwrap();
        assert_eq!(n.threshold, "over");
        assert_eq!(fresh.file().announced, vec!["warning", "over"]);
        assert_eq!(fresh.throttle_rate(), None, "policy warn: no throttle_bps");

        // A status for another month (clock skew) announces nothing.
        let mut skew = Meter::new(UsageFile::default(), DEC_10, true);
        assert!(
            skew.apply_status(status("2027-01", 1.0, "over", Some(5)), DEC_10)
                .is_none()
        );
        assert_eq!(skew.throttle_rate(), None);
    }

    #[test]
    fn report_signature_verifies_over_the_exact_body() {
        let key = SecretKey::from_bytes(&[7u8; 32]);
        let report = UsageReport {
            circle: "3f0c".repeat(8),
            machine: key.public().to_string(),
            platform: "macos".into(),
            version: "0.6.7".into(),
            controller: key.public().to_string(),
            members: None,
            circle_proof: None,
            month: "2026-12".into(),
            relay_tx: 123_456_789,
            relay_rx: 98_765_432,
            direct_tx: 5_555_555_555,
            direct_rx: 4_444_444_444,
            ts: 1_796_907_528,
        };
        let body = serde_json::to_vec(&report).unwrap();
        let text = String::from_utf8(body.clone()).unwrap();
        assert!(text.starts_with(r#"{"circle":"3f0c"#), "{text}");
        assert!(text.contains(r#""relay_tx":123456789"#));
        assert_eq!(report.machine.len(), 64);
        assert!(
            report
                .machine
                .chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        );

        let header = signature_header(&key, &body);
        assert_eq!(header.len(), 88, "64 bytes, padded base64");
        assert!(header.ends_with("=="));
        let bytes: [u8; 64] = base64::engine::general_purpose::STANDARD
            .decode(&header)
            .unwrap()
            .try_into()
            .unwrap();
        let signature = iroh::Signature::from_bytes(&bytes);
        key.public().verify(&body, &signature).unwrap();
        let mut tampered = body.clone();
        tampered[10] ^= 1;
        assert!(key.public().verify(&tampered, &signature).is_err());
        // The Worker verifies with the id from the body.
        let id: crate::MachineId = report.machine.parse().unwrap();
        id.verify(&body, &signature).unwrap();
    }

    #[test]
    fn parses_worker_answers() {
        let body = br#"{
          "circle": "3f0c3f0c3f0c3f0c3f0c3f0c3f0c3f0c", "month": "2026-12",
          "plan": {"id": "tier1", "name": "Tier 1", "limit_bytes": 100000000000,
                   "expires_at": 1799500000, "source": "appstore",
                   "product_id": "pl.zyglarski.agonso.tier1.monthly", "will_renew": true},
          "used_bytes": 81234567890, "limit_bytes": 100000000000, "ratio": 0.8123,
          "state": "warning", "policy": "throttle", "throttle_bps": null,
          "warning_ratio": 0.8, "reset_at": 1798761600,
          "machines": [{"machine": "a1b2", "name": "Mac Studio", "platform": "macos",
                        "relay_tx": 81000000000, "last_seen": 1796907528}],
          "future_field": {"x": 1}
        }"#;
        let status = parse_answer(200, body, None).unwrap();
        assert_eq!(status.plan.id, "tier1");
        assert_eq!(status.plan.expires_at, Some(1_799_500_000));
        assert_eq!(status.plan.will_renew, Some(true));
        assert_eq!(status.used_bytes, 81_234_567_890);
        assert_eq!(status.state, "warning");
        assert_eq!(status.throttle_bps, None);
        assert_eq!(status.reset_at, JAN_1);
        assert_eq!(status.machines[0].relay_tx, 81_000_000_000);
        // Unknown fields survive a round trip to the apps.
        let again = serde_json::to_value(&status).unwrap();
        assert_eq!(again["future_field"]["x"], 1);
        assert_eq!(
            again["plan"]["product_id"],
            "pl.zyglarski.agonso.tier1.monthly"
        );

        // Missing fields default instead of failing.
        let sparse = parse_answer(200, br#"{"state":"over","throttle_bps":125000}"#, None).unwrap();
        assert_eq!(sparse.throttle_bps, Some(125_000));
        assert_eq!(plan_name(&sparse), "Free");

        let err = parse_answer(429, br#"{"error":"too frequent"}"#, Some(20)).unwrap_err();
        assert_eq!(err.status, Some(429));
        assert_eq!(err.retry_after, Some(20));
        assert!(err.message.contains("too frequent"));
        let err = parse_answer(404, b"<html>nope</html>", None).unwrap_err();
        assert_eq!(
            err.message,
            "the usage service is not available yet (HTTP 404)"
        );
        let err = parse_answer(422, br#"{"error":"bad bundle id"}"#, None).unwrap_err();
        assert!(err.message.ends_with("bad bundle id"));
        assert!(parse_answer(200, b"not json", None).is_err());
    }

    #[test]
    fn text_formatting() {
        assert_eq!(format_bytes(0), "0 B");
        assert_eq!(format_bytes(999), "999 B");
        assert_eq!(format_bytes(8_100_000_000), "8.1 GB");
        assert_eq!(format_bytes(10_000_000_000), "10 GB");
        assert_eq!(format_bytes(81_234_567_890), "81.2 GB");
        assert_eq!(format_bytes(100_000_000_000), "100 GB");
        assert_eq!(format_bytes(1_000_000_000_000), "1 TB");
        assert_eq!(format_speed(125_000), "1 Mb/s");
        assert_eq!(format_speed(62_500), "0.5 Mb/s");
        assert_eq!(
            worker_url("https://rendezvous.example.com/", "/v1/usage/report"),
            "https://rendezvous.example.com/v1/usage/report"
        );

        let mut view = crate::control::types::UsageView::default();
        assert_eq!(summary_line(&view), None);
        view.this_machine.relay_tx = 2_000_000;
        assert_eq!(
            summary_line(&view).unwrap(),
            "2 MB sent through the relay by this machine this month (plan not known yet)"
        );
        let mut s = status("2026-12", 0.81, "warning", None);
        s.used_bytes = 8_100_000_000;
        s.plan.name = "Free".into();
        s.plan.id = "free".into();
        view.status = Some(s);
        assert_eq!(
            summary_line(&view).unwrap(),
            "8.1 GB of 10 GB this month (Free) — upgrade in the Agonso iPhone app"
        );
        let mut s = status("2026-12", 1.2, "over", Some(125_000));
        s.used_bytes = 12_000_000_000;
        view.status = Some(s);
        view.throttled = true;
        assert_eq!(
            summary_line(&view).unwrap(),
            "12 GB of 10 GB this month (Free) — over the limit, relayed traffic limited to 1 Mb/s — upgrade in the Agonso iPhone app"
        );
    }
}
