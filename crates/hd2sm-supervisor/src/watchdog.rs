//! The watchdog's bookkeeping (`docs/02-plan.md` §6.1): restart backoff, crash-loop detection and the
//! runaway-CPU rule. Pure logic, driven by the actor.

use std::collections::VecDeque;
use std::time::Duration;

use jiff::Timestamp;

use crate::clock::since;
use crate::config::{CpuRunaway, CrashLoopLimit};

/// Exponential delay before restarting: `initial`, doubling, capped at `max`.
#[derive(Debug, Clone)]
pub struct Backoff {
    initial: Duration,
    max: Duration,
    failures: u32,
}

impl Backoff {
    pub fn new(initial: Duration, max: Duration) -> Self {
        Self {
            initial,
            max,
            failures: 0,
        }
    }

    pub fn next_delay(&mut self) -> Duration {
        let factor = 2u32.saturating_pow(self.failures);
        self.failures = self.failures.saturating_add(1);
        self.initial.saturating_mul(factor).min(self.max)
    }

    pub fn reset(&mut self) {
        self.failures = 0;
    }
}

/// Counts crashes in a sliding window.
#[derive(Debug, Clone)]
pub struct CrashLoop {
    limit: CrashLoopLimit,
    recent: VecDeque<Timestamp>,
}

impl CrashLoop {
    pub fn new(limit: CrashLoopLimit) -> Self {
        Self {
            limit,
            recent: VecDeque::new(),
        }
    }

    /// Records a crash; `true` when the limit is reached.
    pub fn record(&mut self, now: Timestamp) -> bool {
        self.recent.push_back(now);
        self.forget_old(now);
        self.recent.len() >= self.limit.crashes as usize
    }

    pub fn count(&mut self, now: Timestamp) -> u32 {
        self.forget_old(now);
        u32::try_from(self.recent.len()).unwrap_or(u32::MAX)
    }

    pub fn clear(&mut self) {
        self.recent.clear();
    }

    fn forget_old(&mut self, now: Timestamp) {
        while self
            .recent
            .front()
            .is_some_and(|&crash| since(now, crash) >= self.limit.within)
        {
            self.recent.pop_front();
        }
    }
}

/// CPU use from successive samples, and ServerManager's runaway rule.
#[derive(Debug, Clone)]
pub struct CpuWatch {
    rule: Option<CpuRunaway>,
    previous: Option<(Timestamp, Duration)>,
    above_since: Option<Timestamp>,
}

impl CpuWatch {
    pub fn new(rule: Option<CpuRunaway>) -> Self {
        Self {
            rule,
            previous: None,
            above_since: None,
        }
    }

    pub fn reset(&mut self) {
        self.previous = None;
        self.above_since = None;
    }

    /// Feeds a sample of the process's total CPU time. Returns the percent of one core since the previous
    /// sample, and whether the runaway rule fires.
    pub fn observe(&mut self, now: Timestamp, cpu_time: Duration) -> (Option<f64>, bool) {
        let percent = self.previous.and_then(|(at, used)| {
            let wall = since(now, at);
            (!wall.is_zero())
                .then(|| cpu_time.saturating_sub(used).as_secs_f64() / wall.as_secs_f64() * 100.0)
        });
        self.previous = Some((now, cpu_time));
        let (Some(rule), Some(percent)) = (self.rule, percent) else {
            return (percent, false);
        };
        if percent <= rule.percent {
            self.above_since = None;
            return (Some(percent), false);
        }
        let above_since = *self.above_since.get_or_insert(now);
        (Some(percent), since(now, above_since) >= rule.lasting)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::after;

    fn t0() -> Timestamp {
        "2026-11-11T12:00:00Z".parse().unwrap()
    }

    #[test]
    fn backoff_doubles_up_to_the_cap() {
        let mut backoff = Backoff::new(Duration::from_secs(10), Duration::from_secs(60));
        let delays: Vec<u64> = (0..6).map(|_| backoff.next_delay().as_secs()).collect();
        assert_eq!(delays, [10, 20, 40, 60, 60, 60]);
        backoff.reset();
        assert_eq!(backoff.next_delay(), Duration::from_secs(10));
    }

    #[test]
    fn crash_loops_are_counted_in_a_window() {
        let mut crashes = CrashLoop::new(CrashLoopLimit {
            crashes: 3,
            within: Duration::from_secs(600),
        });
        assert!(!crashes.record(t0()));
        assert!(!crashes.record(after(t0(), Duration::from_secs(100))));
        assert!(crashes.record(after(t0(), Duration::from_secs(200))));
        assert_eq!(crashes.count(after(t0(), Duration::from_secs(650))), 2);
        assert!(
            !crashes.record(after(t0(), Duration::from_secs(1000))),
            "old crashes expire"
        );
        crashes.clear();
        assert_eq!(crashes.count(t0()), 0);
    }

    #[test]
    fn cpu_runaway_needs_to_last() {
        let mut watch = CpuWatch::new(Some(CpuRunaway {
            percent: 80.0,
            lasting: Duration::from_secs(40),
        }));
        let at = |s: u64| after(t0(), Duration::from_secs(s));
        let cpu = |ms: u64| Duration::from_millis(ms);
        assert_eq!(watch.observe(at(0), cpu(0)), (None, false));
        let (percent, runaway) = watch.observe(at(10), cpu(9_000));
        assert!((percent.unwrap() - 90.0).abs() < 1e-9 && !runaway);
        assert!(!watch.observe(at(40), cpu(36_000)).1, "30 s above");
        assert!(watch.observe(at(50), cpu(45_000)).1, "40 s above");
        assert!(!watch.observe(at(60), cpu(46_000)).1, "dropped below");
        assert!(
            !watch.observe(at(70), cpu(55_000)).1,
            "starts counting again"
        );
    }

    #[test]
    fn cpu_without_a_rule_only_measures() {
        let mut watch = CpuWatch::new(None);
        watch.observe(t0(), Duration::ZERO);
        let (percent, runaway) =
            watch.observe(after(t0(), Duration::from_secs(1)), Duration::from_secs(2));
        assert!((percent.unwrap() - 200.0).abs() < 1e-9 && !runaway);
    }
}
