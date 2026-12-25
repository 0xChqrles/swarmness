//! Clock abstraction and deterministic `TestClock` for virtual-time tests (M1-04).

use std::sync::{Arc, Mutex};
use std::time::Duration as StdDuration;

use chrono::{DateTime, Duration, Utc};

/// Time source owned by the harness. Vendor-printed timestamps are never trusted.
pub trait Clock: Send + Sync {
    /// Current UTC timestamp stamped by the harness.
    fn now(&self) -> DateTime<Utc>;

    /// Waits for `dur`. Production clocks sleep wall time; `TestClock` advances
    /// virtual time instantaneously so multi-hour waits execute in milliseconds.
    fn sleep(&self, dur: StdDuration);
}

/// Real wall-clock implementation for production runs.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }

    fn sleep(&self, dur: StdDuration) {
        std::thread::sleep(dur);
    }
}

/// Controllable virtual clock for deterministic tests.
///
/// Cloning a `TestClock` shares the same underlying instant so tests, adapters,
/// stub drivers, and quota pacers observe synchronized virtual time.
#[derive(Debug, Clone)]
pub struct TestClock {
    inner: Arc<Mutex<TestClockState>>,
}

#[derive(Debug)]
struct TestClockState {
    now: DateTime<Utc>,
    sleep_advances: bool,
    total_slept: Duration,
}

impl TestClock {
    /// Creates a new `TestClock` fixed at `start`.
    pub fn new(start: DateTime<Utc>) -> Self {
        Self {
            inner: Arc::new(Mutex::new(TestClockState {
                now: start,
                sleep_advances: true,
                total_slept: Duration::zero(),
            })),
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

    /// Controls whether `Clock::sleep` advances virtual time automatically.
    pub fn set_sleep_advances(&self, enabled: bool) {
        let mut guard = self.inner.lock().expect("TestClock mutex poisoned");
        guard.sleep_advances = enabled;
    }

    /// Advances the virtual clock by `delta`.
    pub fn advance(&self, delta: Duration) {
        let mut guard = self.inner.lock().expect("TestClock mutex poisoned");
        guard.now += delta;
    }

    /// Advances the virtual clock by `ms` milliseconds.
    pub fn advance_ms(&self, ms: i64) {
        self.advance(Duration::milliseconds(ms));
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

    /// Simulates a sudden host wall-clock jump (e.g., laptop sleep/resume).
    pub fn jump_wall(&self, delta: Duration) {
        self.advance(delta);
    }

    /// Total virtual duration elapsed via `Clock::sleep`.
    pub fn total_slept(&self) -> Duration {
        let guard = self.inner.lock().expect("TestClock mutex poisoned");
        guard.total_slept
    }
}

impl Clock for TestClock {
    fn now(&self) -> DateTime<Utc> {
        let guard = self.inner.lock().expect("TestClock mutex poisoned");
        guard.now
    }

    fn sleep(&self, dur: StdDuration) {
        let mut guard = self.inner.lock().expect("TestClock mutex poisoned");
        let delta = Duration::from_std(dur).unwrap_or(Duration::MAX);
        if guard.sleep_advances {
            guard.now += delta;
        }
        guard.total_slept += delta;
    }
}
