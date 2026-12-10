//! Limiting what this machine sends over relayed connections while the circle
//! is over its relay allowance (`docs/USAGE_AND_LICENSES.md`, "Over the
//! limit").
//!
//! One [`RelayThrottle`] per daemon (owned by [`super::Node`]) holds a shared
//! token bucket. Agonso's bulk byte paths (service tunnels, file reads and
//! writes of mounted projects, workshop files, handoff archives) write through
//! [`Throttled`], which takes tokens only while the throttle is on *and* the
//! connection's selected path goes through a relay. Direct paths, and
//! everything while the throttle is off, pass straight through.

use std::{
    future::Future,
    io,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    task::{Context, Poll},
    time::{Duration, Instant},
};

use iroh::endpoint::Connection;
use tokio::io::AsyncWrite;

/// Smallest write worth waking up for (unless the caller writes less).
const MIN_WRITE: u64 = 1024;
/// How long a connection's "relayed or not" answer is reused.
const PATH_RECHECK: Duration = Duration::from_secs(1);

/// A token bucket in bytes. Pure (time is passed in) so it can be tested.
#[derive(Debug, Clone)]
pub struct TokenBucket {
    rate: u64,
    burst: u64,
    tokens: f64,
    last: Instant,
}

impl TokenBucket {
    /// A full bucket for `rate` bytes/s.
    pub fn new(rate: u64, now: Instant) -> Self {
        let rate = rate.max(1);
        let burst = Self::burst_for(rate);
        Self {
            rate,
            burst,
            tokens: burst as f64,
            last: now,
        }
    }

    /// A quarter second of traffic, at least one minimal write.
    fn burst_for(rate: u64) -> u64 {
        (rate / 4).max(MIN_WRITE.min(rate)).max(1)
    }

    pub fn rate(&self) -> u64 {
        self.rate
    }

    pub fn burst(&self) -> u64 {
        self.burst
    }

    pub fn set_rate(&mut self, rate: u64, now: Instant) {
        self.refill(now);
        self.rate = rate.max(1);
        self.burst = Self::burst_for(self.rate);
        self.tokens = self.tokens.min(self.burst as f64);
    }

    fn refill(&mut self, now: Instant) {
        let elapsed = now.saturating_duration_since(self.last).as_secs_f64();
        self.tokens = (self.tokens + elapsed * self.rate as f64).min(self.burst as f64);
        self.last = now;
    }

    /// Take up to `want` bytes. `Ok(n)` (n ≥ 1) may be written now; `Err(d)`:
    /// try again after `d`.
    pub fn take(&mut self, want: usize, now: Instant) -> Result<usize, Duration> {
        if want == 0 {
            return Ok(0);
        }
        self.refill(now);
        let want = (want as u64).min(self.burst);
        let needed = want.min(MIN_WRITE).min(self.burst);
        let available = self.tokens.floor() as u64;
        if available >= needed {
            let n = available.min(want);
            self.tokens -= n as f64;
            return Ok(n as usize);
        }
        let missing = needed as f64 - self.tokens;
        Err(Duration::from_secs_f64(missing / self.rate as f64).max(Duration::from_millis(1)))
    }

    /// Give back tokens taken for bytes that were not written.
    pub fn refund(&mut self, n: usize) {
        self.tokens = (self.tokens + n as f64).min(self.burst as f64);
    }
}

/// The daemon-wide limit for relayed sends. Cheap to share (`Arc`).
#[derive(Debug)]
pub struct RelayThrottle {
    /// Bytes/s, 0 = off.
    rate: AtomicU64,
    bucket: Mutex<TokenBucket>,
}

impl Default for RelayThrottle {
    fn default() -> Self {
        Self {
            rate: AtomicU64::new(0),
            bucket: Mutex::new(TokenBucket::new(1, Instant::now())),
        }
    }
}

impl RelayThrottle {
    /// Limit relayed sends to `rate` bytes/s, or lift the limit (`None`).
    pub fn set_rate(&self, rate: Option<u64>) {
        let rate = rate.unwrap_or(0);
        let old = self.rate.swap(rate, Ordering::SeqCst);
        if rate != 0 && rate != old {
            let mut bucket = self.bucket.lock().unwrap();
            if old == 0 {
                *bucket = TokenBucket::new(rate, Instant::now());
            } else {
                bucket.set_rate(rate, Instant::now());
            }
        }
    }

    pub fn rate(&self) -> Option<u64> {
        match self.rate.load(Ordering::Relaxed) {
            0 => None,
            rate => Some(rate),
        }
    }

    pub fn active(&self) -> bool {
        self.rate.load(Ordering::Relaxed) != 0
    }

    fn take(&self, want: usize) -> Result<usize, Duration> {
        self.bucket.lock().unwrap().take(want, Instant::now())
    }

    fn refund(&self, n: usize) {
        if n > 0 {
            self.bucket.lock().unwrap().refund(n);
        }
    }
}

/// Whether `conn` currently sends over a relay: its selected path is a relay
/// path (or, with no path selected yet, it has only relay paths).
pub fn is_relayed(conn: &Connection) -> bool {
    let paths = conn.paths();
    if let Some(selected) = paths.iter().find(|p| p.is_selected()) {
        return selected.is_relay();
    }
    !paths.is_empty() && paths.iter().all(|p| p.is_relay())
}

/// How a [`Throttled`] writer learns whether its connection is relayed.
enum Probe {
    /// Not a peer connection: never limited.
    None,
    Conn(Connection),
    /// Tests: a fixed answer.
    #[cfg(test)]
    Fixed(bool),
}

/// A writer to a peer that respects the [`RelayThrottle`].
pub struct Throttled<W> {
    inner: W,
    probe: Probe,
    throttle: Arc<RelayThrottle>,
    relayed: Option<(bool, Instant)>,
    sleep: Option<Pin<Box<tokio::time::Sleep>>>,
}

impl<W> Throttled<W> {
    /// `conn` is the connection `inner` belongs to (`None`: never limited).
    pub fn new(inner: W, conn: Option<Connection>, throttle: Arc<RelayThrottle>) -> Self {
        Self {
            inner,
            probe: conn.map_or(Probe::None, Probe::Conn),
            throttle,
            relayed: None,
            sleep: None,
        }
    }

    pub fn into_inner(self) -> W {
        self.inner
    }

    fn limited(&mut self) -> bool {
        if !self.throttle.active() {
            return false;
        }
        let conn = match &self.probe {
            Probe::None => return false,
            Probe::Conn(conn) => conn,
            #[cfg(test)]
            Probe::Fixed(relayed) => return *relayed,
        };
        match self.relayed {
            Some((relayed, at)) if at.elapsed() < PATH_RECHECK => relayed,
            _ => {
                let relayed = is_relayed(conn);
                self.relayed = Some((relayed, Instant::now()));
                relayed
            }
        }
    }
}

impl<W: AsyncWrite + Unpin> AsyncWrite for Throttled<W> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        let this = self.get_mut();
        if buf.is_empty() || !this.limited() {
            this.sleep = None;
            return Pin::new(&mut this.inner).poll_write(cx, buf);
        }
        loop {
            if let Some(sleep) = this.sleep.as_mut() {
                if sleep.as_mut().poll(cx).is_pending() {
                    return Poll::Pending;
                }
                this.sleep = None;
            }
            match this.throttle.take(buf.len()) {
                Ok(n) => {
                    return match Pin::new(&mut this.inner).poll_write(cx, &buf[..n]) {
                        Poll::Ready(Ok(written)) => {
                            this.throttle.refund(n.saturating_sub(written));
                            Poll::Ready(Ok(written))
                        }
                        other => {
                            this.throttle.refund(n);
                            other
                        }
                    };
                }
                Err(wait) => this.sleep = Some(Box::pin(tokio::time::sleep(wait))),
            }
        }
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bucket_starts_full_and_refills_at_rate() {
        let t0 = Instant::now();
        let mut b = TokenBucket::new(125_000, t0);
        assert_eq!(b.burst(), 31_250);
        // A big write gets at most the burst.
        assert_eq!(b.take(1_000_000, t0), Ok(31_250));
        // Empty: wait for a minimal write (1024 B at 125 kB/s ≈ 8.2 ms).
        let wait = b.take(64 * 1024, t0).unwrap_err();
        assert!(
            (Duration::from_millis(8)..Duration::from_millis(9)).contains(&wait),
            "{wait:?}"
        );
        // 100 ms later: 12 500 bytes.
        assert_eq!(
            b.take(1_000_000, t0 + Duration::from_millis(100)),
            Ok(12_500)
        );
        // Refill never exceeds the burst.
        assert_eq!(b.take(1_000_000, t0 + Duration::from_secs(60)), Ok(31_250));
    }

    #[test]
    fn bucket_holds_the_long_run_rate() {
        let t0 = Instant::now();
        let mut b = TokenBucket::new(125_000, t0);
        let mut now = t0;
        let mut sent = 0u64;
        while now < t0 + Duration::from_secs(10) {
            match b.take(16 * 1024, now) {
                Ok(n) => sent += n as u64,
                Err(wait) => now += wait,
            }
        }
        // 10 s at 125 kB/s plus the initial burst.
        let expected = 10 * 125_000 + 31_250;
        assert!(
            sent.abs_diff(expected) <= 16 * 1024,
            "sent {sent}, expected about {expected}"
        );
    }

    #[test]
    fn small_writes_and_refunds() {
        let t0 = Instant::now();
        let mut b = TokenBucket::new(10_000, t0);
        assert_eq!(b.burst(), 2_500);
        assert_eq!(b.take(0, t0), Ok(0));
        assert_eq!(b.take(100, t0), Ok(100));
        assert_eq!(b.take(10_000, t0), Ok(2_400));
        assert!(b.take(10, t0).is_err(), "empty");
        b.refund(50);
        assert_eq!(b.take(10, t0), Ok(10), "small writes need only their size");
        b.refund(1_000_000);
        assert_eq!(b.take(10_000, t0), Ok(2_500), "refunds are capped too");
    }

    #[test]
    fn rate_changes_keep_tokens_within_the_new_burst() {
        let t0 = Instant::now();
        let mut b = TokenBucket::new(1_000_000, t0);
        b.set_rate(8_000, t0);
        assert_eq!(b.burst(), 2_000);
        assert_eq!(b.take(100_000, t0), Ok(2_000));
        // Tiny rates still make progress.
        let mut tiny = TokenBucket::new(1, t0);
        assert_eq!(tiny.take(10, t0), Ok(1));
        assert!(tiny.take(10, t0).is_err());
        assert_eq!(tiny.take(10, t0 + Duration::from_secs(1)), Ok(1));
    }

    #[test]
    fn throttle_switches_on_and_off() {
        let throttle = RelayThrottle::default();
        assert!(!throttle.active());
        assert_eq!(throttle.rate(), None);
        throttle.set_rate(Some(125_000));
        assert!(throttle.active());
        assert_eq!(throttle.rate(), Some(125_000));
        assert_eq!(throttle.take(1 << 20), Ok(31_250));
        throttle.set_rate(Some(125_000)); // same rate: the bucket is not refilled
        assert!(!matches!(throttle.take(1 << 20), Ok(31_250)));
        throttle.set_rate(None);
        assert!(!throttle.active());
    }

    fn fixed<W>(inner: W, relayed: bool, throttle: Arc<RelayThrottle>) -> Throttled<W> {
        let mut writer = Throttled::new(inner, None, throttle);
        writer.probe = Probe::Fixed(relayed);
        writer
    }

    #[tokio::test]
    async fn relayed_writes_wait_for_tokens_and_direct_ones_do_not() {
        use tokio::io::AsyncWriteExt;
        let throttle = Arc::new(RelayThrottle::default());
        throttle.set_rate(Some(100_000)); // burst 25 000
        let data = vec![1u8; 55_000];

        // Direct: everything at once.
        let started = Instant::now();
        let mut direct = fixed(Vec::new(), false, throttle.clone());
        direct.write_all(&data).await.unwrap();
        assert_eq!(direct.into_inner().len(), 55_000);
        assert!(started.elapsed() < Duration::from_millis(100));

        // Relayed: the burst, then 30 000 B at 100 kB/s ≈ 300 ms.
        let started = Instant::now();
        let mut relayed = fixed(Vec::new(), true, throttle.clone());
        relayed.write_all(&data).await.unwrap();
        assert_eq!(relayed.into_inner().len(), 55_000);
        let took = started.elapsed();
        assert!(took >= Duration::from_millis(250), "{took:?}");
        assert!(took < Duration::from_secs(3), "{took:?}");

        // Lifting the limit applies to the next write right away.
        throttle.set_rate(None);
        let started = Instant::now();
        let mut relayed = fixed(Vec::new(), true, throttle);
        relayed.write_all(&data).await.unwrap();
        assert!(started.elapsed() < Duration::from_millis(100));
    }

    #[tokio::test]
    async fn writer_without_a_connection_is_never_limited() {
        let throttle = Arc::new(RelayThrottle::default());
        throttle.set_rate(Some(1));
        let mut out = Throttled::new(Vec::new(), None, throttle);
        let data = vec![7u8; 1 << 20];
        tokio::io::AsyncWriteExt::write_all(&mut out, &data)
            .await
            .unwrap();
        assert_eq!(out.into_inner().len(), 1 << 20);
    }
}
