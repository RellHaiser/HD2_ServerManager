//! Restart schedules, the countdown before a restart, and maintenance windows (`docs/02-plan.md` §6.3).
//!
//! Wall-clock rules ("daily at 04:00") are evaluated in the manager's time zone, with daylight saving
//! handled by `jiff`: a time that does not exist on the spring-forward day runs at the first valid time
//! after it, and a time that happens twice on the fall-back day runs the first time.

use jiff::civil::{Time, Weekday};
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use thiserror::Error;

const DAY_NAMES: [(&str, Weekday); 7] = [
    ("monday", Weekday::Monday),
    ("tuesday", Weekday::Tuesday),
    ("wednesday", Weekday::Wednesday),
    ("thursday", Weekday::Thursday),
    ("friday", Weekday::Friday),
    ("saturday", Weekday::Saturday),
    ("sunday", Weekday::Sunday),
];

/// A set of weekdays; serialised as a list of day names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(try_from = "Vec<String>", into = "Vec<String>")]
pub struct Weekdays(u8);

impl Weekdays {
    pub const EVERY_DAY: Self = Self(0x7F);

    pub fn of(days: &[Weekday]) -> Self {
        days.iter().fold(Self(0), |set, &day| set.with(day))
    }

    pub fn with(self, day: Weekday) -> Self {
        Self(self.0 | bit(day))
    }

    pub fn contains(self, day: Weekday) -> bool {
        self.0 & bit(day) != 0
    }

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }
}

fn bit(day: Weekday) -> u8 {
    1 << day.to_monday_zero_offset()
}

impl TryFrom<Vec<String>> for Weekdays {
    type Error = ScheduleError;
    fn try_from(names: Vec<String>) -> Result<Self, ScheduleError> {
        names.iter().try_fold(Self(0), |set, name| {
            DAY_NAMES
                .iter()
                .find(|(n, _)| n.eq_ignore_ascii_case(name))
                .map(|&(_, day)| set.with(day))
                .ok_or_else(|| ScheduleError::UnknownDay(name.clone()))
        })
    }
}

impl From<Weekdays> for Vec<String> {
    fn from(days: Weekdays) -> Self {
        DAY_NAMES
            .iter()
            .filter(|(_, day)| days.contains(*day))
            .map(|(name, _)| (*name).to_owned())
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum ScheduleError {
    #[error("{0:?} is not a day of the week")]
    UnknownDay(String),
    #[error("pick at least one day")]
    NoDays,
    #[error("the interval must be at least one hour")]
    ZeroInterval,
    #[error("a maintenance window must last between 1 minute and 7 days")]
    BadWindowLength,
    #[error("at most {0} maintenance windows")]
    TooManyWindows(usize),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum ScheduleRule {
    /// This many hours after the previous restart (or after the server started).
    Every { hours: u16 },
    /// At a wall-clock time on the chosen days.
    Daily { at: Time, days: Weekdays },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestartSchedule {
    pub rule: ScheduleRule,
    /// After the scheduled time, wait up to this many minutes for the server to empty before restarting
    /// anyway. `None`: restart at the scheduled time.
    pub wait_for_empty_minutes: Option<u32>,
    /// Warn players in game before the restart (5 min, 1 min, 10 s, now).
    pub announce: bool,
}

impl RestartSchedule {
    pub fn validate(&self) -> Result<(), ScheduleError> {
        match &self.rule {
            ScheduleRule::Every { hours: 0 } => Err(ScheduleError::ZeroInterval),
            ScheduleRule::Daily { days, .. } if days.is_empty() => Err(ScheduleError::NoDays),
            _ => Ok(()),
        }
    }

    /// When the next restart is due. `anchor` is the later of the last restart and the time the running
    /// server started; `Every` counts from it, `Daily` from `now`. `None` for an invalid schedule.
    pub fn next(&self, anchor: Timestamp, now: Timestamp, tz: &TimeZone) -> Option<Timestamp> {
        self.validate().ok()?;
        match &self.rule {
            ScheduleRule::Every { hours } => anchor
                .checked_add(SignedDuration::from_hours(i64::from(*hours)))
                .ok(),
            ScheduleRule::Daily { at, days } => {
                let mut date = now.to_zoned(tz.clone()).date();
                for _ in 0..=7 {
                    if days.contains(date.weekday()) {
                        let candidate =
                            date.to_datetime(*at).to_zoned(tz.clone()).ok()?.timestamp();
                        if candidate > now {
                            return Some(candidate);
                        }
                    }
                    date = date.tomorrow().ok()?;
                }
                None
            }
        }
    }

    pub fn pending(&self, scheduled_at: Timestamp) -> PendingRestart {
        let wait = self
            .wait_for_empty_minutes
            .map(|minutes| SignedDuration::from_mins(i64::from(minutes)));
        PendingRestart::new(scheduled_at, wait, self.announce)
    }
}

/// Countdown stages: seconds before the restart and the message players see.
pub const COUNTDOWN: [(i64, &str); 4] = [
    (300, "Server restart in 5 minutes."),
    (60, "Server restart in 1 minute."),
    (10, "Server restart in 10 seconds."),
    (0, "Restarting now."),
];

/// A restart that has been scheduled, ticked by the supervisor every few seconds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingRestart {
    scheduled_at: Timestamp,
    deadline: Timestamp,
    announce: bool,
    stages_done: usize,
}

/// What to do on this tick.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RestartTick {
    /// Countdown message to send now.
    pub announce: Option<&'static str>,
    /// Restart now.
    pub restart: bool,
}

impl PendingRestart {
    /// `wait_for_empty`: how long after `scheduled_at` to wait for an empty server.
    pub fn new(
        scheduled_at: Timestamp,
        wait_for_empty: Option<SignedDuration>,
        announce: bool,
    ) -> Self {
        let deadline = wait_for_empty
            .and_then(|wait| scheduled_at.checked_add(wait).ok())
            .unwrap_or(scheduled_at);
        Self {
            scheduled_at,
            deadline,
            announce,
            stages_done: 0,
        }
    }

    pub fn scheduled_at(&self) -> Timestamp {
        self.scheduled_at
    }

    /// The restart happens by this time whether or not players are still on.
    pub fn deadline(&self) -> Timestamp {
        self.deadline
    }

    /// Whether players have been told about it (a cancellation is then announced too).
    pub fn announced(&self) -> bool {
        self.stages_done > 0
    }

    /// Restarts as soon as the server is empty from the scheduled time on, and at the deadline in any
    /// case. With players on, counts down to the deadline; if ticks were missed, only the most imminent
    /// due message is sent.
    pub fn tick(&mut self, now: Timestamp, players: u32) -> RestartTick {
        if players == 0 {
            return RestartTick {
                announce: None,
                restart: now >= self.scheduled_at,
            };
        }
        let mut announce = None;
        if self.announce {
            let remaining = self.deadline.duration_since(now).as_secs();
            while let Some(&(before, message)) = COUNTDOWN.get(self.stages_done) {
                if remaining > before {
                    break;
                }
                announce = Some(message);
                self.stages_done += 1;
            }
        }
        RestartTick {
            announce,
            restart: now >= self.deadline,
        }
    }
}

/// When the global "restart all" schedules fire (`hd2sm run` keeps one in memory). Each occurrence fires
/// once, `lead` before its time, so the servers can count down to it. `Every` counts from the last
/// occurrence (or from when hd2sm started); an occurrence missed while hd2sm was not running is skipped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestartAllTimer {
    started: Timestamp,
    last: Option<Timestamp>,
}

impl RestartAllTimer {
    pub fn new(started: Timestamp) -> Self {
        Self {
            started,
            last: None,
        }
    }

    /// The next occurrence across the schedules, and which schedule it is.
    pub fn next(
        &self,
        schedules: &[RestartSchedule],
        now: Timestamp,
        tz: &TimeZone,
    ) -> Option<(Timestamp, usize)> {
        let anchor = self.last.unwrap_or(self.started);
        let after = self.last.map_or(now, |last| last.max(now));
        schedules
            .iter()
            .enumerate()
            .filter_map(|(index, schedule)| schedule.next(anchor, after, tz).map(|at| (at, index)))
            .min()
    }

    /// The occurrence to set going now, once `now` is within `lead` of it (then never again).
    pub fn due(
        &mut self,
        schedules: &[RestartSchedule],
        now: Timestamp,
        lead: SignedDuration,
        tz: &TimeZone,
    ) -> Option<(Timestamp, usize)> {
        let (at, index) = self.next(schedules, now, tz)?;
        if now >= at.checked_sub(lead).unwrap_or(at) {
            self.last = Some(at);
            Some((at, index))
        } else {
            None
        }
    }
}

/// A recurring period in which the watchdog and public self-service actions stand down.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MaintenanceWindow {
    pub days: Weekdays,
    pub start: Time,
    pub minutes: u32,
}

impl MaintenanceWindow {
    pub const MAX_MINUTES: u32 = 7 * 24 * 60;

    pub fn validate(&self) -> Result<(), ScheduleError> {
        if self.days.is_empty() {
            return Err(ScheduleError::NoDays);
        }
        if self.minutes == 0 || self.minutes > Self::MAX_MINUTES {
            return Err(ScheduleError::BadWindowLength);
        }
        Ok(())
    }

    /// Whether `now` falls in a window that started on one of the chosen days (windows may run past
    /// midnight).
    pub fn contains(&self, now: Timestamp, tz: &TimeZone) -> bool {
        self.open_until(now, tz).is_some()
    }

    /// The end of the window open at `now`, if one is (the latest, should two of its days overlap).
    pub fn open_until(&self, now: Timestamp, tz: &TimeZone) -> Option<Timestamp> {
        if self.validate().is_err() {
            return None;
        }
        let length = SignedDuration::from_mins(i64::from(self.minutes));
        let mut date = now.to_zoned(tz.clone()).date();
        let mut end = None;
        for _ in 0..=8 {
            if self.days.contains(date.weekday()) {
                let start = date.to_datetime(self.start).to_zoned(tz.clone()).ok()?;
                let start = start.timestamp();
                if let Ok(until) = start.checked_add(length)
                    && start <= now
                    && now < until
                {
                    end = end.max(Some(until));
                }
            }
            date = date.yesterday().ok()?;
        }
        end
    }
}

/// When a server is under maintenance: weekly windows, and an end set by hand ("maintenance for an
/// hour"). A server's own and the installation's are combined with [`Maintenance::with`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Maintenance {
    pub windows: Vec<MaintenanceWindow>,
    /// Under maintenance until then; `None` or past: not (by hand).
    pub until: Option<Timestamp>,
}

impl Maintenance {
    pub const MAX_WINDOWS: usize = 16;

    pub fn validate(&self) -> Result<(), ScheduleError> {
        if self.windows.len() > Self::MAX_WINDOWS {
            return Err(ScheduleError::TooManyWindows(Self::MAX_WINDOWS));
        }
        self.windows
            .iter()
            .try_for_each(MaintenanceWindow::validate)
    }

    /// Both together: every window, and the later end set by hand.
    pub fn with(&self, other: &Maintenance) -> Maintenance {
        Maintenance {
            windows: self.windows.iter().chain(&other.windows).cloned().collect(),
            until: self.until.max(other.until),
        }
    }

    /// Until when maintenance lasts at `now`, following windows (and the end set by hand) that run into
    /// one another; `None` when it is not under maintenance.
    pub fn open_until(&self, now: Timestamp, tz: &TimeZone) -> Option<Timestamp> {
        let by_hand = self.until.filter(|until| *until > now);
        let open_at = |at: Timestamp| {
            self.windows
                .iter()
                .filter_map(|w| w.open_until(at, tz))
                .chain(by_hand.filter(|until| *until > at))
                .max()
        };
        let mut end = open_at(now)?;
        for _ in 0..64 {
            match open_at(end) {
                Some(later) if later > end => end = later,
                _ => break,
            }
        }
        Some(end)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use jiff::civil::time;

    fn ts(text: &str) -> Timestamp {
        text.parse().unwrap()
    }

    #[test]
    fn restart_all_fires_each_occurrence_once_ahead_of_time() {
        let daily = RestartSchedule {
            rule: ScheduleRule::Daily {
                at: time(4, 0, 0, 0),
                days: Weekdays::EVERY_DAY,
            },
            wait_for_empty_minutes: None,
            announce: true,
        };
        let lead = SignedDuration::from_mins(5);
        let utc = TimeZone::UTC;
        let mut timer = RestartAllTimer::new(ts("2026-11-12T03:00:00Z"));
        let schedules = std::slice::from_ref(&daily);
        assert_eq!(
            timer.due(schedules, ts("2026-11-12T03:54:00Z"), lead, &utc),
            None
        );
        assert_eq!(
            timer.due(schedules, ts("2026-11-12T03:55:30Z"), lead, &utc),
            Some((ts("2026-11-12T04:00:00Z"), 0))
        );
        assert_eq!(
            timer.due(schedules, ts("2026-11-12T03:58:00Z"), lead, &utc),
            None,
            "once"
        );
        assert_eq!(
            timer.next(schedules, ts("2026-11-12T04:00:30Z"), &utc),
            Some((ts("2026-11-13T04:00:00Z"), 0))
        );

        let every = RestartSchedule {
            rule: ScheduleRule::Every { hours: 6 },
            ..daily.clone()
        };
        let mut timer = RestartAllTimer::new(ts("2026-11-12T00:00:00Z"));
        let both = [every, daily];
        assert_eq!(
            timer.due(&both, ts("2026-11-12T03:56:00Z"), lead, &utc),
            Some((ts("2026-11-12T04:00:00Z"), 1)),
            "the earliest of the schedules"
        );
        assert_eq!(
            timer.next(&both, ts("2026-11-12T04:01:00Z"), &utc),
            Some((ts("2026-11-12T10:00:00Z"), 0)),
            "every 6 h counts from the last one"
        );
        assert_eq!(timer.next(&[], ts("2026-11-12T04:01:00Z"), &utc), None);
    }

    /// Central European time with its daylight saving rules, without needing a time zone database.
    fn cet() -> TimeZone {
        TimeZone::posix("CET-1CEST,M3.5.0,M10.5.0/3").unwrap()
    }

    fn daily(at: Time, days: Weekdays) -> RestartSchedule {
        RestartSchedule {
            rule: ScheduleRule::Daily { at, days },
            wait_for_empty_minutes: None,
            announce: true,
        }
    }

    #[test]
    fn daily_restarts() {
        let now = ts("2026-11-11T12:00:00Z"); // a Wednesday, 13:00 CET
        let every_day = daily(time(4, 0, 0, 0), Weekdays::EVERY_DAY);
        assert_eq!(
            every_day.next(now, now, &cet()),
            Some(ts("2026-11-12T03:00:00Z"))
        );
        let mondays = daily(time(4, 0, 0, 0), Weekdays::of(&[Weekday::Monday]));
        assert_eq!(
            mondays.next(now, now, &cet()),
            Some(ts("2026-11-16T03:00:00Z"))
        );
        let later_today = daily(time(18, 30, 0, 0), Weekdays::of(&[Weekday::Wednesday]));
        assert_eq!(
            later_today.next(now, now, &cet()),
            Some(ts("2026-11-11T17:30:00Z"))
        );
        let exactly_now = daily(time(13, 0, 0, 0), Weekdays::of(&[Weekday::Wednesday]));
        assert_eq!(
            exactly_now.next(now, now, &cet()),
            Some(ts("2026-11-18T12:00:00Z"))
        );
    }

    #[test]
    fn daylight_saving_days() {
        let at = time(2, 30, 0, 0);
        let spring = daily(at, Weekdays::EVERY_DAY);
        // 02:30 does not exist on 29 March 2026: it runs at 03:30 CEST.
        assert_eq!(
            spring.next(
                ts("2026-03-28T12:00:00Z"),
                ts("2026-03-28T12:00:00Z"),
                &cet()
            ),
            Some(ts("2026-03-29T01:30:00Z"))
        );
        // 02:30 happens twice on 25 October 2026: it runs the first time (still CEST).
        assert_eq!(
            spring.next(
                ts("2026-10-24T12:00:00Z"),
                ts("2026-10-24T12:00:00Z"),
                &cet()
            ),
            Some(ts("2026-10-25T00:30:00Z"))
        );
    }

    #[test]
    fn interval_restarts_and_validation() {
        let anchor = ts("2026-11-10T06:00:00Z");
        let every_two_days = RestartSchedule {
            rule: ScheduleRule::Every { hours: 48 },
            wait_for_empty_minutes: None,
            announce: false,
        };
        assert_eq!(
            every_two_days.next(anchor, ts("2026-11-11T12:00:00Z"), &TimeZone::UTC),
            Some(ts("2026-11-12T06:00:00Z"))
        );
        let zero = RestartSchedule {
            rule: ScheduleRule::Every { hours: 0 },
            ..every_two_days
        };
        assert_eq!(zero.validate(), Err(ScheduleError::ZeroInterval));
        assert_eq!(zero.next(anchor, anchor, &TimeZone::UTC), None);
        let no_days = daily(time(4, 0, 0, 0), Weekdays::default());
        assert_eq!(no_days.validate(), Err(ScheduleError::NoDays));
    }

    #[test]
    fn weekdays_serialise_as_names() {
        let days = Weekdays::of(&[Weekday::Friday, Weekday::Monday]);
        assert_eq!(
            serde_json::to_string(&days).unwrap(),
            r#"["monday","friday"]"#
        );
        let back: Weekdays = serde_json::from_str(r#"["Monday","FRIDAY"]"#).unwrap();
        assert_eq!(back, days);
        assert!(serde_json::from_str::<Weekdays>(r#"["someday"]"#).is_err());
        let schedule = daily(time(4, 0, 0, 0), days);
        let json = serde_json::to_string(&schedule).unwrap();
        assert!(json.contains(r#""kind":"daily""#), "{json}");
        assert_eq!(
            serde_json::from_str::<RestartSchedule>(&json).unwrap(),
            schedule
        );
    }

    fn ticks(
        pending: &mut PendingRestart,
        players: u32,
        times: &[&str],
    ) -> Vec<(Option<&'static str>, bool)> {
        times
            .iter()
            .map(|t| {
                let tick = pending.tick(ts(t), players);
                (tick.announce, tick.restart)
            })
            .collect()
    }

    #[test]
    fn countdown_to_a_fixed_time() {
        let mut pending = PendingRestart::new(ts("2026-11-11T12:00:00Z"), None, true);
        assert_eq!(
            ticks(
                &mut pending,
                5,
                &[
                    "2026-11-11T11:54:00Z",
                    "2026-11-11T11:55:00Z",
                    "2026-11-11T11:56:00Z",
                    "2026-11-11T11:59:00Z",
                    "2026-11-11T11:59:50Z",
                    "2026-11-11T12:00:00Z",
                ]
            ),
            [
                (None, false),
                (Some("Server restart in 5 minutes."), false),
                (None, false),
                (Some("Server restart in 1 minute."), false),
                (Some("Server restart in 10 seconds."), false),
                (Some("Restarting now."), true),
            ]
        );
    }

    #[test]
    fn missed_ticks_send_only_the_latest_message() {
        let mut pending = PendingRestart::new(ts("2026-11-11T12:00:00Z"), None, true);
        assert_eq!(
            ticks(
                &mut pending,
                2,
                &["2026-11-11T11:59:55Z", "2026-11-11T12:00:03Z"]
            ),
            [
                (Some("Server restart in 10 seconds."), false),
                (Some("Restarting now."), true)
            ]
        );
    }

    #[test]
    fn empty_servers_restart_at_the_scheduled_time_without_messages() {
        let mut pending = PendingRestart::new(ts("2026-11-11T12:00:00Z"), None, true);
        assert_eq!(
            ticks(
                &mut pending,
                0,
                &["2026-11-11T11:58:00Z", "2026-11-11T12:00:00Z"]
            ),
            [(None, false), (None, true)]
        );
    }

    #[test]
    fn waiting_for_an_empty_server() {
        let schedule = RestartSchedule {
            rule: ScheduleRule::Every { hours: 24 },
            wait_for_empty_minutes: Some(30),
            announce: true,
        };
        let mut pending = schedule.pending(ts("2026-11-11T12:00:00Z"));
        assert_eq!(pending.deadline(), ts("2026-11-11T12:30:00Z"));
        assert_eq!(
            ticks(
                &mut pending,
                3,
                &[
                    "2026-11-11T12:00:00Z",
                    "2026-11-11T12:10:00Z",
                    "2026-11-11T12:25:00Z"
                ]
            ),
            [
                (None, false),
                (None, false),
                (Some("Server restart in 5 minutes."), false)
            ]
        );
        assert_eq!(
            pending.tick(ts("2026-11-11T12:26:00Z"), 0),
            RestartTick {
                announce: None,
                restart: true
            }
        );

        let mut busy = schedule.pending(ts("2026-11-11T12:00:00Z"));
        assert!(
            busy.tick(ts("2026-11-11T12:30:00Z"), 4).restart,
            "deadline reached"
        );
    }

    #[test]
    fn silent_restarts() {
        let mut pending = PendingRestart::new(ts("2026-11-11T12:00:00Z"), None, false);
        assert_eq!(
            ticks(
                &mut pending,
                5,
                &["2026-11-11T11:55:00Z", "2026-11-11T12:00:00Z"]
            ),
            [(None, false), (None, true)]
        );
    }

    #[test]
    fn maintenance_windows() {
        let sunday_night = MaintenanceWindow {
            days: Weekdays::of(&[Weekday::Sunday]),
            start: time(23, 0, 0, 0),
            minutes: 120,
        };
        let utc = TimeZone::UTC;
        assert!(!sunday_night.contains(ts("2026-11-15T22:59:00Z"), &utc));
        assert!(sunday_night.contains(ts("2026-11-15T23:00:00Z"), &utc));
        assert!(
            sunday_night.contains(ts("2026-11-16T00:30:00Z"), &utc),
            "past midnight"
        );
        assert!(
            !sunday_night.contains(ts("2026-11-16T01:00:00Z"), &utc),
            "end is exclusive"
        );
        assert!(
            !sunday_night.contains(ts("2026-11-14T23:30:00Z"), &utc),
            "Saturday"
        );
        let bad = MaintenanceWindow {
            minutes: 0,
            ..sunday_night
        };
        assert_eq!(bad.validate(), Err(ScheduleError::BadWindowLength));
        assert!(!bad.contains(ts("2026-11-15T23:00:00Z"), &utc));
        assert_eq!(
            sunday_night.open_until(ts("2026-11-16T00:30:00Z"), &utc),
            Some(ts("2026-11-16T01:00:00Z"))
        );
    }

    #[test]
    fn maintenance_follows_windows_that_run_into_one_another() {
        let utc = TimeZone::UTC;
        let window = |days: &[Weekday], h: i8, m: i8, minutes: u32| MaintenanceWindow {
            days: Weekdays::of(days),
            start: time(h, m, 0, 0),
            minutes,
        };
        // Sunday 2026-11-15: 02:00–04:00 and 03:30–05:00 overlap, 05:00–05:30 follows at once.
        let m = Maintenance {
            windows: vec![
                window(&[Weekday::Sunday], 2, 0, 120),
                window(&[Weekday::Sunday], 3, 30, 90),
                window(&[Weekday::Sunday], 5, 0, 30),
                window(&[Weekday::Sunday], 7, 0, 30),
            ],
            until: None,
        };
        assert_eq!(m.open_until(ts("2026-11-15T01:59:00Z"), &utc), None);
        assert_eq!(
            m.open_until(ts("2026-11-15T02:30:00Z"), &utc),
            Some(ts("2026-11-15T05:30:00Z")),
            "through the overlap and the next window"
        );
        assert_eq!(m.open_until(ts("2026-11-15T06:00:00Z"), &utc), None);

        // Set by hand: it counts while in the future, and windows chain from it.
        let by_hand = Maintenance {
            until: Some(ts("2026-11-15T07:10:00Z")),
            ..m.clone()
        };
        assert_eq!(
            by_hand.open_until(ts("2026-11-15T06:00:00Z"), &utc),
            Some(ts("2026-11-15T07:30:00Z"))
        );
        assert_eq!(
            by_hand.open_until(ts("2026-11-15T07:40:00Z"), &utc),
            None,
            "a past end set by hand is nothing"
        );

        // A window across midnight in a zone with daylight saving: the night summer time ends in
        // Central Europe (25 October 2026, 03:00 CEST → 02:00 CET), 01:00–04:00 local lasts four hours.
        let night = Maintenance {
            windows: vec![window(&[Weekday::Sunday], 1, 0, 180)],
            until: None,
        };
        let cet = cet();
        assert_eq!(
            night.open_until(ts("2026-10-25T00:30:00Z"), &cet),
            Some(ts("2026-10-25T02:00:00Z")),
            "three hours from 01:00 CEST (23:00 UTC) end at 03:00 CET"
        );

        // A server's and the installation's together.
        let global = Maintenance {
            windows: vec![window(&[Weekday::Monday], 4, 0, 60)],
            until: Some(ts("2026-11-15T08:00:00Z")),
        };
        let both = m.with(&global);
        assert_eq!(both.windows.len(), 5);
        assert_eq!(both.until, Some(ts("2026-11-15T08:00:00Z")));
        assert!(both.validate().is_ok());
        let too_many = Maintenance {
            windows: vec![window(&[Weekday::Monday], 4, 0, 60); 17],
            until: None,
        };
        assert_eq!(too_many.validate(), Err(ScheduleError::TooManyWindows(16)));
    }
}
