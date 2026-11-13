//! Timed in-game announcements (`docs/02-plan.md` §6.3).

use jiff::Timestamp;

use crate::clock::after;
use crate::config::{AnnounceMode, Announcements};

#[derive(Debug, Clone)]
pub struct Announcer {
    settings: Announcements,
    next_at: Option<Timestamp>,
    index: usize,
}

impl Announcer {
    pub fn new(settings: Announcements) -> Self {
        Self {
            settings,
            next_at: None,
            index: 0,
        }
    }

    pub fn set(&mut self, settings: Announcements) {
        self.settings = settings;
        self.index = 0;
    }

    /// Starts the clock: the first announcement comes one interval from `now`.
    pub fn restart(&mut self, now: Timestamp) {
        self.next_at = Some(after(now, self.settings.interval));
    }

    /// Messages to send now (whole messages; the actor splits them into `asay` lines).
    pub fn due(&mut self, now: Timestamp, players: u32) -> Vec<String> {
        let messages: Vec<&String> = self
            .settings
            .messages
            .iter()
            .filter(|m| !m.trim().is_empty())
            .collect();
        if messages.is_empty() || self.settings.interval.is_zero() {
            return Vec::new();
        }
        let next = *self
            .next_at
            .get_or_insert_with(|| after(now, self.settings.interval));
        if now < next {
            return Vec::new();
        }
        self.next_at = Some(after(now, self.settings.interval));
        if players == 0 && self.settings.skip_when_empty {
            return Vec::new();
        }
        match self.settings.mode {
            AnnounceMode::Rotate => {
                let message = messages[self.index % messages.len()].clone();
                self.index = self.index.wrapping_add(1);
                vec![message]
            }
            AnnounceMode::Burst => messages.into_iter().cloned().collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn t(seconds: u64) -> Timestamp {
        after(
            "2026-11-11T12:00:00Z".parse().unwrap(),
            Duration::from_secs(seconds),
        )
    }

    fn announcer(mode: AnnounceMode) -> Announcer {
        let mut announcer = Announcer::new(Announcements {
            mode,
            interval: Duration::from_secs(60),
            messages: vec!["one".into(), " ".into(), "two".into()],
            skip_when_empty: true,
            welcome: String::new(),
        });
        announcer.restart(t(0));
        announcer
    }

    #[test]
    fn rotates_one_message_per_interval() {
        let mut a = announcer(AnnounceMode::Rotate);
        assert!(a.due(t(59), 3).is_empty());
        assert_eq!(a.due(t(60), 3), ["one"]);
        assert!(a.due(t(61), 3).is_empty());
        assert_eq!(a.due(t(120), 3), ["two"]);
        assert_eq!(a.due(t(180), 3), ["one"]);
    }

    #[test]
    fn burst_sends_all() {
        let mut a = announcer(AnnounceMode::Burst);
        assert_eq!(a.due(t(60), 1), ["one", "two"]);
    }

    #[test]
    fn empty_servers_are_skipped_but_time_moves_on() {
        let mut a = announcer(AnnounceMode::Rotate);
        assert!(a.due(t(60), 0).is_empty());
        assert!(a.due(t(100), 5).is_empty(), "next one is at 120");
        assert_eq!(a.due(t(120), 5), ["one"]);
    }

    #[test]
    fn nothing_to_say() {
        let mut a = Announcer::new(Announcements::default());
        a.restart(t(0));
        assert!(a.due(t(10_000), 5).is_empty());
    }
}
