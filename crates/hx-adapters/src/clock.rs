//! The time: the real one, and one that tests move.

use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration as StdDuration, Instant};

use chrono::{DateTime, Duration, Utc};

/// Time source owned by the harness. Vendor-printed timestamps are never trusted.
pub trait Clock: Send + Sync {
    /// Current UTC timestamp stamped by the harness.
    fn now(&self) -> DateTime<Utc>;

    /// Time since some fixed moment. It never goes back, whatever happens to the date.
    fn monotonic(&self) -> StdDuration;
}

/// Real wall-clock implementation for production runs.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }

    fn monotonic(&self) -> StdDuration {
        static START: OnceLock<Instant> = OnceLock::new();
        START.get_or_init(Instant::now).elapsed()
    }
}

/// Controllable virtual clock for deterministic tests.
/// Its clones share the same time.
#[derive(Debug, Clone)]
pub struct TestClock {
    inner: Arc<Mutex<TestClockState>>,
}

#[derive(Debug)]
struct TestClockState {
    start: DateTime<Utc>,
    now: DateTime<Utc>,
}

impl TestClock {
    /// Creates a new `TestClock` fixed at `start`.
    pub fn new(start: DateTime<Utc>) -> Self {
        Self {
            inner: Arc::new(Mutex::new(TestClockState { start, now: start })),
        }
    }

    /// Parses an RFC 3339 timestamp string into a `TestClock`.
    pub fn from_rfc3339(s: &str) -> Result<Self, chrono::ParseError> {
        let dt = DateTime::parse_from_rfc3339(s)?.with_timezone(&Utc);
        Ok(Self::new(dt))
    }

    /// Sets the virtual clock to `instant`.
    pub fn set(&self, instant: DateTime<Utc>) {
        let mut guard = self.inner.lock().expect("TestClock mutex poisoned");
        guard.now = instant;
    }

    /// Advances the virtual clock by `delta`.
    pub fn advance(&self, delta: Duration) {
        let mut guard = self.inner.lock().expect("TestClock mutex poisoned");
        guard.now += delta;
    }

    /// Sets the date back, as when a wrong clock is put right: no time has passed.
    pub fn set_back(&self, delta: Duration) {
        let mut guard = self.inner.lock().expect("TestClock mutex poisoned");
        guard.start -= delta;
        guard.now -= delta;
    }

    /// Advances the virtual clock by `secs` seconds.
    pub fn advance_secs(&self, secs: i64) {
        self.advance(Duration::seconds(secs));
    }

    /// Advances the virtual clock by `mins` minutes.
    pub fn advance_mins(&self, mins: i64) {
        self.advance(Duration::minutes(mins));
    }

    /// Advances the virtual clock by `hours` hours.
    pub fn advance_hours(&self, hours: i64) {
        self.advance(Duration::hours(hours));
    }
}

impl Clock for TestClock {
    fn now(&self) -> DateTime<Utc> {
        let guard = self.inner.lock().expect("TestClock mutex poisoned");
        guard.now
    }

    fn monotonic(&self) -> StdDuration {
        let guard = self.inner.lock().expect("TestClock mutex poisoned");
        (guard.now - guard.start).to_std().unwrap_or_default()
    }
}
