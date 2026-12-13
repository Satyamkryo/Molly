//! Time source seam shared by the store and the job engine.
//!
//! Lease expiry and retry timing must be testable without sleeping, so
//! everything time-based goes through [`Clock`]; tests inject
//! [`FakeClock`].

use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

/// Millisecond time source. Values are milliseconds since the Unix epoch
/// for the system clock; the fake clock starts wherever a test puts it.
pub trait Clock: Send + Sync {
    fn now_ms(&self) -> i64;
}

/// Wall-clock implementation used by the application.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now_ms(&self) -> i64 {
        system_now_ms()
    }
}

/// Current wall-clock time in milliseconds since the Unix epoch.
pub fn system_now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Test clock advanced explicitly by tests; never moves on its own.
#[derive(Debug, Clone)]
pub struct FakeClock {
    now: std::sync::Arc<Mutex<i64>>,
}

impl FakeClock {
    pub fn new(start_ms: i64) -> Self {
        Self {
            now: std::sync::Arc::new(Mutex::new(start_ms)),
        }
    }

    pub fn advance_ms(&self, delta_ms: i64) {
        let mut now = self.now.lock().expect("fake clock poisoned");
        *now += delta_ms;
    }

    pub fn set_ms(&self, value_ms: i64) {
        let mut now = self.now.lock().expect("fake clock poisoned");
        *now = value_ms;
    }
}

impl Default for FakeClock {
    fn default() -> Self {
        Self::new(0)
    }
}

impl Clock for FakeClock {
    fn now_ms(&self) -> i64 {
        *self.now.lock().expect("fake clock poisoned")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fake_clock_advances_only_when_told() {
        let clock = FakeClock::new(1_000);
        assert_eq!(clock.now_ms(), 1_000);
        clock.advance_ms(250);
        assert_eq!(clock.now_ms(), 1_250);
        clock.set_ms(9_000);
        assert_eq!(clock.now_ms(), 9_000);
    }

    #[test]
    fn system_clock_is_plausible_epoch_millis() {
        assert!(SystemClock.now_ms() > 1_700_000_000_000);
    }
}
