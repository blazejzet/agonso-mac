//! Relay usage: metering, reports to the Worker, the circle's plan and the
//! over-limit throttle (see [`crate::usage`] and
//! `docs/USAGE_AND_LICENSES.md`).
//!
//! The loop samples iroh's counters every few seconds, saves `usage.json`
//! every minute and reports every 10 minutes (and at start, on
//! `POST /v1/usage/refresh`, best effort at shutdown). Failures back off and
//! never block anything else.

use std::{
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use tracing::{debug, info, warn};

use super::Daemon;
use crate::{
    VERSION,
    config::{Config, Relays},
    control::types::{UsageNotice, UsageView},
    usage::{self, LicenseSubmission, Meter, UsageReport, WorkerError},
    util::now_secs,
};

const SAMPLE_EVERY: Duration = Duration::from_secs(5);
const SAVE_EVERY: Duration = Duration::from_secs(60);
const REPORT_EVERY: Duration = Duration::from_secs(10 * 60);
/// First retry after a failure; doubles up to [`MAX_BACKOFF`].
const FIRST_RETRY: Duration = Duration::from_secs(60);
const MAX_BACKOFF: Duration = Duration::from_secs(30 * 60);
/// When not in a circle (nothing to report yet), look again this often.
const NO_CIRCLE_RETRY: Duration = Duration::from_secs(60);
/// The Worker accepts one report per machine per 20 s.
const MIN_RETRY_AFTER_429: Duration = Duration::from_secs(30);
const MIN_REPORT_GAP_SECS: u64 = 20;

/// The daemon's usage state.
pub(super) struct UsageRuntime {
    meter: Mutex<Meter>,
    last_error: Mutex<Option<String>>,
    /// One Worker request at a time.
    report_lock: tokio::sync::Mutex<()>,
    http: Option<reqwest::Client>,
}

impl UsageRuntime {
    pub(super) fn load(home: &std::path::Path, config: &Config) -> Self {
        let http = usage::http_client()
            .inspect_err(|err| warn!("usage reports disabled: {err:#}"))
            .ok();
        Self {
            meter: Mutex::new(Meter::load(
                &usage::usage_path(home),
                now_secs(),
                meters_relay(config),
            )),
            last_error: Mutex::new(None),
            report_lock: tokio::sync::Mutex::new(()),
            http,
        }
    }
}

/// Only traffic through the edition's own relay is metered (and throttled).
fn meters_relay(config: &Config) -> bool {
    crate::edition::RELAY_PLANS
        && crate::edition::DEFAULT_RELAY_URL.is_some_and(|d| config.relays() == Relays::Custom(d))
}

/// Why a report did not happen.
enum ReportError {
    /// Not in a circle yet: nothing to report.
    NoCircle,
    Worker(WorkerError),
}

impl Daemon {
    /// The circle's plan and usage as last reported by the Worker, if known.
    pub(super) fn usage_status(&self) -> Option<crate::control::types::CircleUsageStatus> {
        self.usage.meter.lock().unwrap().file().status.clone()
    }

    pub(super) async fn usage_loop(self: Arc<Self>) {
        // A limit from the last status applies right away (also after a
        // restart); the first report waits until the network is up (bounded).
        self.apply_throttle();
        self.node.wait_online(Duration::from_secs(15)).await;
        let mut next_report = Instant::now();
        let mut next_save = Instant::now() + SAVE_EVERY;
        let mut failures: u32 = 0;
        let mut circle = self.reported_circle();
        loop {
            self.sample_usage();
            let now = Instant::now();
            // Joined (or created) a circle: report right away. Agonso's relay may admit only
            // machines that have reported (`relay_access: registered` in the Worker).
            // The controller also reports when the circle's machines change:
            // its list is what admits a new machine and drops a removed one.
            let current = self.reported_circle();
            if current != circle {
                if current.is_some() {
                    info!("circle changed: reporting relay usage now");
                    next_report = now;
                    failures = 0;
                }
                circle = current;
            }
            if now >= next_report {
                next_report = now
                    + match self.report_usage().await {
                        Ok(()) => {
                            failures = 0;
                            REPORT_EVERY
                        }
                        Err(ReportError::NoCircle) => NO_CIRCLE_RETRY,
                        Err(ReportError::Worker(err)) => {
                            failures += 1;
                            retry_delay(&err, failures)
                        }
                    };
            }
            if now >= next_save {
                self.save_usage();
                next_save = now + SAVE_EVERY;
            }
            tokio::time::sleep(SAMPLE_EVERY).await;
        }
    }

    /// Add what iroh counted since the last sample.
    pub(super) fn sample_usage(&self) {
        let raw = usage::endpoint_counters(self.node.endpoint());
        let rolled = {
            let mut meter = self.usage.meter.lock().unwrap();
            let rolled = meter.rollover(now_secs());
            meter.sample(raw, now_secs());
            rolled
        };
        if rolled {
            info!("new month: relay usage starts over");
            self.apply_throttle();
            self.save_usage();
        }
    }

    pub(super) fn save_usage(&self) {
        let path = usage::usage_path(&self.paths.home);
        if let Err(err) = self.usage.meter.lock().unwrap().save(&path) {
            warn!("saving relay usage: {err:#}");
        }
    }

    /// Limit relayed sends as the last status says (or lift the limit).
    fn apply_throttle(&self) {
        let rate = self.usage.meter.lock().unwrap().throttle_rate();
        let before = self.node.throttle().rate();
        if rate != before {
            match rate {
                Some(bps) => warn!(
                    "the circle is over its relay limit: relayed sends limited to {}",
                    usage::format_speed(bps)
                ),
                None => info!("relayed sends are no longer limited"),
            }
            self.node.throttle().set_rate(rate);
        }
    }

    fn circle_id(&self) -> Option<String> {
        self.circle_state().map(|s| s.circle_id)
    }

    /// What the reports say about the circle: its id and, on the controller,
    /// its machines. A change means "report now".
    fn reported_circle(&self) -> Option<(String, Option<Vec<String>>)> {
        let state = self.circle_state()?;
        let members = (state.controller == self.id())
            .then(|| state.members.keys().map(|id| id.to_string()).collect());
        Some((state.circle_id, members))
    }

    /// Report this month's totals to the Worker and keep its answer.
    async fn report_usage(&self) -> Result<(), ReportError> {
        let Some(state) = self.circle_state() else {
            return Err(ReportError::NoCircle);
        };
        let Some((circle, members)) = self.reported_circle() else {
            return Err(ReportError::NoCircle);
        };
        let controller = state.controller.to_string();
        let circle_proof = members.as_ref().and_then(|_| {
            let log = self.circle.read().unwrap();
            log.as_ref()?.controller_proof(&self.key)
        });
        let _guard = self.usage.report_lock.lock().await;
        self.sample_usage();
        let config = self.config();
        let traffic = self.usage.meter.lock().unwrap().this_machine();
        let report = UsageReport {
            circle,
            machine: self.id().to_string(),
            platform: std::env::consts::OS.into(),
            version: VERSION.into(),
            controller,
            members,
            circle_proof,
            month: traffic.month,
            relay_tx: traffic.relay_tx,
            relay_rx: traffic.relay_rx,
            direct_tx: traffic.direct_tx,
            direct_rx: traffic.direct_rx,
            ts: now_secs(),
        };
        let body = serde_json::to_vec(&report)
            .map_err(|e| ReportError::Worker(WorkerError::local(e.to_string())))?;
        let result = self.post_to_worker(&config, "/v1/usage/report", body).await;
        self.keep_answer(result).map_err(ReportError::Worker)
    }

    async fn post_to_worker(
        &self,
        config: &Config,
        path: &str,
        body: Vec<u8>,
    ) -> Result<crate::control::types::CircleUsageStatus, WorkerError> {
        let http = self
            .usage
            .http
            .as_ref()
            .ok_or_else(|| WorkerError::local("no HTTP client"))?;
        let url = usage::worker_url(&config.rendezvous_url, path);
        usage::post_signed(http, &url, &self.key, body).await
    }

    /// Store a Worker answer: the status (thresholds, throttle) or the error.
    fn keep_answer(
        &self,
        result: Result<crate::control::types::CircleUsageStatus, WorkerError>,
    ) -> Result<(), WorkerError> {
        match result {
            Ok(status) => {
                let notice = self
                    .usage
                    .meter
                    .lock()
                    .unwrap()
                    .apply_status(status, now_secs());
                *self.usage.last_error.lock().unwrap() = None;
                if let Some(notice) = &notice {
                    announce(notice);
                }
                self.apply_throttle();
                self.save_usage();
                Ok(())
            }
            Err(err) => {
                debug!("usage report failed: {err}");
                *self.usage.last_error.lock().unwrap() = Some(err.message.clone());
                Err(err)
            }
        }
    }

    /// `GET /v1/usage`.
    pub fn usage_view(&self) -> UsageView {
        self.sample_usage();
        let meter = self.usage.meter.lock().unwrap();
        let file = meter.file();
        // The Worker knows machines by id only; the names come from this machine's circle.
        let mut status = file.status.clone();
        if let Some(status) = &mut status {
            for m in &mut status.machines {
                m.name = match m.machine.parse::<crate::MachineId>() {
                    Ok(id) => self.machine_name(&id),
                    Err(_) => String::new(),
                };
            }
        }
        UsageView {
            circle: self.circle_id(),
            status,
            this_machine: meter.this_machine(),
            throttled: self.node.throttle().active(),
            updated_at: file.updated_at,
            error: self.usage.last_error.lock().unwrap().clone(),
            notice: file.notice.clone(),
        }
    }

    /// `POST /v1/usage/refresh`: report now; the view carries any error.
    pub async fn refresh_usage(&self) -> UsageView {
        // A report that just succeeded is fresh enough (and the Worker would
        // answer 429 to another one this soon).
        let last = self.usage.meter.lock().unwrap().file().updated_at;
        if last.is_some_and(|t| now_secs().saturating_sub(t) < MIN_REPORT_GAP_SECS) {
            return self.usage_view();
        }
        if let Err(ReportError::NoCircle) = self.report_usage().await {
            *self.usage.last_error.lock().unwrap() =
                Some("this machine is not in a circle yet".into());
        }
        self.usage_view()
    }

    /// `POST /v1/license/appstore`: forward a StoreKit transaction to the
    /// Worker, which binds the subscription to this circle.
    pub async fn submit_appstore_license(
        &self,
        signed_transaction: &str,
    ) -> Result<UsageView, WorkerError> {
        let signed_transaction = signed_transaction.trim();
        if signed_transaction.is_empty() {
            return Err(WorkerError {
                status: Some(400),
                message: "signed_transaction is required".into(),
                retry_after: None,
            });
        }
        let Some(circle) = self.circle_id() else {
            return Err(WorkerError {
                status: Some(400),
                message: "this machine is not in a circle yet".into(),
                retry_after: None,
            });
        };
        let body = serde_json::to_vec(&LicenseSubmission {
            circle,
            machine: self.id().to_string(),
            signed_transaction: signed_transaction.to_string(),
            ts: now_secs(),
        })
        .map_err(|e| WorkerError::local(e.to_string()))?;
        let config = self.config();
        let result = {
            let _guard = self.usage.report_lock.lock().await;
            self.post_to_worker(&config, "/v1/license/appstore", body)
                .await
        };
        match result {
            Ok(status) => {
                info!(
                    "App Store license accepted: plan {}",
                    usage::plan_name(&status)
                );
                let _ = self.keep_answer(Ok(status));
                Ok(self.usage_view())
            }
            // A refused transaction says nothing about the usage reports.
            Err(err) => Err(err),
        }
    }

    /// Best effort at shutdown: the final totals, bounded in time.
    pub(super) async fn usage_at_shutdown(&self) {
        self.sample_usage();
        let _ = tokio::time::timeout(Duration::from_secs(2), self.report_usage()).await;
        self.save_usage();
    }

    /// One line for `agonso status`, agent context and MCP instructions.
    pub fn usage_line(&self) -> Option<String> {
        usage::summary_line(&self.usage_view())
    }
}

/// When to try again after a failed report.
fn retry_delay(err: &WorkerError, failures: u32) -> Duration {
    if err.status == Some(429) {
        return err
            .retry_after
            .map(Duration::from_secs)
            .unwrap_or_default()
            .max(MIN_RETRY_AFTER_429);
    }
    let factor = 1u32 << failures.saturating_sub(1).min(10);
    (FIRST_RETRY * factor).min(MAX_BACKOFF)
}

fn announce(notice: &UsageNotice) {
    match notice.threshold.as_str() {
        "over" => warn!(
            "the circle used {} of {} relay traffic this month: over the limit",
            usage::format_bytes(notice.used_bytes),
            usage::format_bytes(notice.limit_bytes)
        ),
        _ => warn!(
            "the circle used {:.0} % of its relay traffic this month ({} of {})",
            notice.ratio * 100.0,
            usage::format_bytes(notice.used_bytes),
            usage::format_bytes(notice.limit_bytes)
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retries_back_off_and_respect_429() {
        let err = WorkerError::local("down");
        assert_eq!(retry_delay(&err, 1), Duration::from_secs(60));
        assert_eq!(retry_delay(&err, 2), Duration::from_secs(120));
        assert_eq!(retry_delay(&err, 4), Duration::from_secs(480));
        assert_eq!(retry_delay(&err, 6), MAX_BACKOFF);
        assert_eq!(retry_delay(&err, 60), MAX_BACKOFF);
        let mut busy = WorkerError::local("busy");
        busy.status = Some(429);
        assert_eq!(retry_delay(&busy, 1), MIN_RETRY_AFTER_429);
        busy.retry_after = Some(120);
        assert_eq!(retry_delay(&busy, 5), Duration::from_secs(120));
    }

    #[test]
    fn only_agonso_relay_is_metered() {
        let mut config = Config::default();
        assert_eq!(
            meters_relay(&config),
            crate::edition::RELAY_PLANS && crate::edition::DEFAULT_RELAY_URL.is_some()
        );
        config.relay_url = Some("n0".into());
        assert!(!meters_relay(&config));
        config.relay_url = Some("https://relay.example.com".into());
        assert!(!meters_relay(&config));
        config.relay_url = None;
        config.disable_relay = true;
        assert!(!meters_relay(&config));
    }
}
