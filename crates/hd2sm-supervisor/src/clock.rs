//! Wall-clock time for the supervisor. Production uses the system clock; tests use [`TokioClock`], which
//! moves with tokio's clock, so a paused test runtime can fast-forward through hours of watchdog and
//! schedule behaviour.

use std::time::Duration;

use jiff::{SignedDuration, Timestamp};

pub trait Clock: Send + Sync + 'static {
    fn now(&self) -> Timestamp;
}

#[derive(Debug, Clone, Copy, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Timestamp {
        Timestamp::now()
    }
}

/// `base` plus the time tokio's clock has moved since this clock was made.
#[derive(Debug, Clone, Copy)]
pub struct TokioClock {
    base: Timestamp,
    start: tokio::time::Instant,
}

impl TokioClock {
    pub fn starting_at(base: Timestamp) -> Self {
        Self {
            base,
            start: tokio::time::Instant::now(),
        }
    }
}

impl Clock for TokioClock {
    fn now(&self) -> Timestamp {
        after(self.base, self.start.elapsed())
    }
}

/// Time from `earlier` to `now` (zero if `earlier` is later).
pub(crate) fn since(now: Timestamp, earlier: Timestamp) -> Duration {
    Duration::try_from(now.duration_since(earlier)).unwrap_or(Duration::ZERO)
}

/// `at + duration`, saturating at the end of time.
pub(crate) fn after(at: Timestamp, duration: Duration) -> Timestamp {
    SignedDuration::try_from(duration)
        .ok()
        .and_then(|d| at.checked_add(d).ok())
        .unwrap_or(Timestamp::MAX)
}

/// `at - duration`, saturating at the start of time.
pub(crate) fn before(at: Timestamp, duration: Duration) -> Timestamp {
    SignedDuration::try_from(duration)
        .ok()
        .and_then(|d| at.checked_sub(d).ok())
        .unwrap_or(Timestamp::MIN)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arithmetic() {
        let t: Timestamp = "2026-11-11T12:00:00Z".parse().unwrap();
        let later = after(t, Duration::from_secs(90));
        assert_eq!(later, "2026-11-11T12:01:30Z".parse::<Timestamp>().unwrap());
        assert_eq!(since(later, t), Duration::from_secs(90));
        assert_eq!(since(t, later), Duration::ZERO);
        assert_eq!(before(later, Duration::from_secs(90)), t);
        assert_eq!(after(t, Duration::MAX), Timestamp::MAX);
    }

    #[tokio::test(start_paused = true)]
    async fn tokio_clock_follows_paused_time() {
        let base: Timestamp = "2026-11-11T12:00:00Z".parse().unwrap();
        let clock = TokioClock::starting_at(base);
        tokio::time::sleep(Duration::from_secs(3600)).await;
        assert_eq!(
            clock.now(),
            "2026-11-11T13:00:00Z".parse::<Timestamp>().unwrap()
        );
    }
}
