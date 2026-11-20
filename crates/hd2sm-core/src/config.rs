//! What a managed server is told to run and how closely it is watched (`docs/02-plan.md` §6). Stored by
//! `hd2sm-store`, run by `hd2sm-supervisor`. Durations are stored as whole seconds.

use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::model::{DesiredState, ExeKind, GamePort, Profile, ServerId};
use crate::schedule::{Maintenance, RestartSchedule};

/// One managed server, as the supervisor runs it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ServerSpec {
    pub id: ServerId,
    pub name: String,
    pub port: GamePort,
    pub exe: ExeKind,
    /// The instance's game folder (exe, start script, data).
    pub game_dir: PathBuf,
    /// The active profile.
    pub profile: Profile,
    pub desired: DesiredState,
    pub policy: WatchPolicy,
    pub announcements: Announcements,
    pub schedules: Vec<RestartSchedule>,
    /// Extra line shown to banned players, e.g. where to appeal.
    pub appeal_hint: Option<String>,
    /// The server's whitelist entries (enforced when the profile has `whitelist_only`).
    #[serde(default)]
    pub whitelist: Vec<crate::access::WhitelistEntry>,
    /// Its maintenance windows with the installation's: the watchdog and scheduled restarts wait.
    #[serde(default)]
    pub maintenance: Maintenance,
    /// Where its rotation stood when it last ran. Read only when the supervisor takes the server on; the
    /// supervisor keeps the position itself from then on.
    #[serde(default)]
    pub rotation_resume: Option<crate::rotation::RotationPosition>,
}

impl ServerSpec {
    /// What the server enforces besides bans.
    pub fn access(&self) -> crate::access::AccessRules {
        crate::access::AccessRules {
            whitelist: self.profile.whitelist_only.then(|| self.whitelist.clone()),
            clan: self.profile.clan.clone(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CpuRunaway {
    /// Percent of one core (ServerManager: 80).
    pub percent: f64,
    /// For how long (ServerManager: 40 s).
    #[serde(with = "seconds")]
    pub lasting: Duration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CrashLoopLimit {
    pub crashes: u32,
    #[serde(with = "seconds")]
    pub within: Duration,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WatchPolicy {
    /// Restart crashed and hung servers whose desired state is running.
    pub watchdog: bool,
    /// How long a start may take before the attempt counts as failed.
    #[serde(with = "seconds")]
    pub start_timeout: Duration,
    /// Attempts before giving up (ServerManager: 3).
    pub start_attempts: u32,
    /// No valid status reply for this long: unresponsive.
    #[serde(with = "seconds")]
    pub unresponsive_after: Duration,
    /// Unresponsive for this long: restart (with the watchdog on).
    #[serde(with = "optional_seconds")]
    pub hang_restart_after: Option<Duration>,
    pub cpu_runaway: Option<CpuRunaway>,
    /// Console window not answering for this long: restart (with the watchdog on).
    #[serde(with = "optional_seconds")]
    pub window_hang_after: Option<Duration>,
    #[serde(with = "seconds")]
    pub backoff_initial: Duration,
    #[serde(with = "seconds")]
    pub backoff_max: Duration,
    /// Running this long resets the backoff.
    #[serde(with = "seconds")]
    pub stable_after: Duration,
    pub crash_loop: CrashLoopLimit,
    /// How long `quit` gets before the process is terminated.
    #[serde(with = "seconds")]
    pub stop_grace: Duration,
    #[serde(with = "seconds")]
    pub query_every: Duration,
    #[serde(with = "seconds")]
    pub players_every: Duration,
    #[serde(with = "seconds")]
    pub sample_every: Duration,
    #[serde(with = "seconds")]
    pub window_check_every: Duration,
    /// A restarted server starts on the map it was on, rather than the rotation's first.
    pub resume_rotation: bool,
    /// After a crash, hang or failed start, it starts on the map after the one it had trouble on.
    pub skip_trouble_map: bool,
}

impl Default for WatchPolicy {
    fn default() -> Self {
        Self {
            watchdog: true,
            start_timeout: Duration::from_secs(120),
            start_attempts: 3,
            unresponsive_after: Duration::from_secs(60),
            hang_restart_after: Some(Duration::from_secs(120)),
            cpu_runaway: Some(CpuRunaway {
                percent: 80.0,
                lasting: Duration::from_secs(40),
            }),
            window_hang_after: Some(Duration::from_secs(30)),
            backoff_initial: Duration::from_secs(10),
            backoff_max: Duration::from_secs(300),
            stable_after: Duration::from_secs(600),
            crash_loop: CrashLoopLimit {
                crashes: 5,
                within: Duration::from_secs(900),
            },
            stop_grace: Duration::from_secs(10),
            query_every: Duration::from_secs(2),
            players_every: Duration::from_secs(2),
            sample_every: Duration::from_secs(5),
            window_check_every: Duration::from_secs(5),
            resume_rotation: true,
            skip_trouble_map: true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AnnounceMode {
    /// One message per interval, in turn (spectre).
    Rotate,
    /// Every message each interval (ServerManager).
    Burst,
}

/// The messages a server announces (the caller has already combined global and per-server lists).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Announcements {
    pub mode: AnnounceMode,
    #[serde(with = "seconds")]
    pub interval: Duration,
    pub messages: Vec<String>,
    pub skip_when_empty: bool,
    /// Said to each player once they are in the game, once a visit; empty for none. Placeholders as in
    /// the messages, and `{name}`.
    pub welcome: String,
}

impl Default for Announcements {
    fn default() -> Self {
        Self {
            mode: AnnounceMode::Rotate,
            interval: Duration::from_secs(300),
            messages: Vec::new(),
            skip_when_empty: true,
            welcome: String::new(),
        }
    }
}

/// `Duration` as whole seconds.
mod seconds {
    use std::time::Duration;

    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(duration: &Duration, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_u64(duration.as_secs())
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Duration, D::Error> {
        u64::deserialize(deserializer).map(Duration::from_secs)
    }
}

/// `Option<Duration>` as whole seconds or null.
mod optional_seconds {
    use std::time::Duration;

    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(
        duration: &Option<Duration>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match duration {
            Some(duration) => serializer.serialize_some(&duration.as_secs()),
            None => serializer.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<Duration>, D::Error> {
        Option::<u64>::deserialize(deserializer).map(|s| s.map(Duration::from_secs))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_json_uses_seconds_and_fills_defaults() {
        let json = serde_json::to_value(WatchPolicy::default()).unwrap();
        assert_eq!(json["start_timeout"], 120);
        assert_eq!(json["hang_restart_after"], 120);
        assert_eq!(json["cpu_runaway"]["lasting"], 40);
        let partial: WatchPolicy =
            serde_json::from_str(r#"{"watchdog": false, "window_hang_after": null}"#).unwrap();
        assert!(!partial.watchdog);
        assert_eq!(partial.window_hang_after, None);
        assert_eq!(partial.start_attempts, 3);
        let back: WatchPolicy = serde_json::from_value(json).unwrap();
        assert_eq!(back, WatchPolicy::default());
    }

    #[test]
    fn announcements_round_trip() {
        let a = Announcements {
            mode: AnnounceMode::Burst,
            interval: Duration::from_secs(90),
            messages: vec!["hi".into()],
            skip_when_empty: false,
            welcome: "Welcome {name}".into(),
        };
        let json = serde_json::to_string(&a).unwrap();
        assert!(json.contains(r#""interval":90"#));
        assert_eq!(serde_json::from_str::<Announcements>(&json).unwrap(), a);
    }
}
