//! What a server is doing (published as snapshots) and what happened to it (published as events). Both
//! serialise to JSON for the API and the event log; durations are given in milliseconds (`_ms`) or
//! seconds (`_s`).

use hd2sm_core::access::{KickRule, Side};
use std::net::Ipv4Addr;
use std::time::Duration;

use hd2sm_core::host::{ProcessRecord, ProcessSample, SlotPlayer};
use hd2sm_core::model::{BanId, DesiredState, ProfileField, ServerId};
use hd2sm_query::ServerStatus;
use jiff::Timestamp;
use serde::{Serialize, Serializer};

/// `docs/02-plan.md` §6.1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ServerState {
    Stopped,
    /// Launched, waiting for the first status reply that shows it hosting.
    Starting {
        attempt: u32,
    },
    Running,
    /// Alive but not answering status queries.
    Unresponsive,
    /// `quit` sent; terminated if it does not exit in time.
    Stopping,
    /// Exited or was killed unexpectedly; the watchdog may restart it.
    Crashed,
    /// Gave up (start attempts used up, crash loop, unusable profile) until an admin acts or the profile
    /// changes.
    Failed,
}

impl ServerState {
    pub fn is_up(self) -> bool {
        matches!(self, Self::Running | Self::Unresponsive)
    }

    /// The serialized `state` tag.
    pub fn name(self) -> &'static str {
        match self {
            Self::Stopped => "stopped",
            Self::Starting { .. } => "starting",
            Self::Running => "running",
            Self::Unresponsive => "unresponsive",
            Self::Stopping => "stopping",
            Self::Crashed => "crashed",
            Self::Failed => "failed",
        }
    }
}

/// What happened on a map that may have caused it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TroubleCause {
    Crashed,
    Unresponsive,
    CpuRunaway,
    WindowHung,
    /// It exited, or did not host in time, while starting on the map.
    StartFailed,
}

impl TroubleCause {
    pub fn label(self) -> &'static str {
        match self {
            Self::Crashed => "crashed",
            Self::Unresponsive => "stopped answering",
            Self::CpuRunaway => "runaway CPU",
            Self::WindowHung => "window hung",
            Self::StartFailed => "failed to start",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RestartReason {
    Crashed,
    Unresponsive,
    CpuRunaway,
    WindowHung,
    Scheduled,
    Requested,
    /// A visitor of the public site (self-service, Phase 5d).
    Public,
}

fn millis<S: Serializer>(duration: &Option<Duration>, serializer: S) -> Result<S::Ok, S::Error> {
    match duration {
        Some(d) => serializer.serialize_some(&u64::try_from(d.as_millis()).unwrap_or(u64::MAX)),
        None => serializer.serialize_none(),
    }
}

fn seconds<S: Serializer>(duration: &Duration, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_u64(duration.as_secs())
}

/// A restart that waits for its time or for the server to empty (`docs/02-plan.md` §6.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct PendingRestartView {
    pub reason: RestartReason,
    /// From this time on, the restart happens as soon as nobody is playing.
    pub at: Timestamp,
    /// It happens by this time in any case.
    pub deadline: Timestamp,
    /// From a schedule (else asked for).
    pub scheduled: bool,
    /// Players have been warned.
    pub announced: bool,
}

/// A server as last seen. Readers (web pages, APIs) only ever see this, never the process.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ServerSnapshot {
    pub id: ServerId,
    pub name: String,
    pub state: ServerState,
    pub desired: DesiredState,
    pub pid: Option<u32>,
    pub process_started_at: Option<Timestamp>,
    /// Since when it has been hosting (Running).
    pub hosting_since: Option<Timestamp>,
    pub status: Option<ServerStatus>,
    pub status_at: Option<Timestamp>,
    /// Since when the current map has been running, as far as hd2sm saw (the first status reply, or the
    /// reply that showed a new map).
    pub map_since: Option<Timestamp>,
    #[serde(rename = "rtt_ms", serialize_with = "millis")]
    pub rtt: Option<Duration>,
    /// The player table with slots and IPs, when readable.
    pub slots: Option<Vec<SlotPlayer>>,
    /// Why the player table is not used, when it is not.
    pub slots_unavailable: Option<String>,
    pub cpu_percent: Option<f64>,
    pub process: Option<ProcessSample>,
    /// Profile changes the running server only picks up after a restart.
    pub restart_required: Vec<ProfileField>,
    /// Port, exe or game folder changed while running; used from the next start.
    pub settings_need_restart: bool,
    pub next_restart: Option<Timestamp>,
    /// A restart waiting for its time or for the server to empty.
    pub pending_restart: Option<PendingRestartView>,
    /// Under maintenance until then: the watchdog and scheduled restarts wait (`None`: not).
    pub maintenance_until: Option<Timestamp>,
    pub next_start: Option<Timestamp>,
    pub crashes_recent: u32,
    pub last_error: Option<String>,
    /// What its backend can do: `structured_commands` for a server managed over the management
    /// protocol (the port's), `player_slots` for kicks by slot, `chat_events` for chat in the event log.
    pub capabilities: crate::backend::Capabilities,
}

impl ServerSnapshot {
    pub fn new(id: ServerId, name: String, desired: DesiredState) -> Self {
        Self {
            id,
            name,
            state: ServerState::Stopped,
            desired,
            pid: None,
            process_started_at: None,
            hosting_since: None,
            status: None,
            status_at: None,
            map_since: None,
            rtt: None,
            slots: None,
            slots_unavailable: None,
            cpu_percent: None,
            process: None,
            restart_required: Vec::new(),
            settings_need_restart: false,
            next_restart: None,
            pending_restart: None,
            maintenance_until: None,
            next_start: None,
            crashes_recent: 0,
            last_error: None,
            capabilities: crate::backend::Capabilities::default(),
        }
    }

    /// Players on the server: the larger of the status count and the player table.
    pub fn player_count(&self) -> u32 {
        let from_status = self.status.as_ref().map_or(0, |s| {
            u32::from(s.num_players).max(u32::try_from(s.players.len()).unwrap_or(u32::MAX))
        });
        let from_slots = self
            .slots
            .as_ref()
            .map_or(0, |s| u32::try_from(s.len()).unwrap_or(u32::MAX));
        from_status.max(from_slots)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum EventKind {
    StateChanged {
        from: ServerState,
        to: ServerState,
    },
    /// Persist this to adopt the process after hd2sm restarts.
    ProcessStarted {
        record: ProcessRecord,
    },
    ProcessExited {
        code: Option<u32>,
        expected: bool,
    },
    Restarting {
        reason: RestartReason,
        #[serde(rename = "delay_s", serialize_with = "seconds")]
        delay: Duration,
    },
    GaveUp {
        reason: String,
    },
    PlayerJoined {
        slot: Option<u8>,
        name: String,
        ip: Option<Ipv4Addr>,
    },
    PlayerLeft {
        name: String,
        ip: Option<Ipv4Addr>,
    },
    /// A player to be kicked is still loading; they are messaged and kicked once in the game.
    KickDeferred {
        name: String,
        ip: Option<Ipv4Addr>,
        rule: KickRule,
        /// The ban, for [`KickRule::Ban`].
        ban: Option<BanId>,
    },
    PlayerKicked {
        name: String,
        ip: Option<Ipv4Addr>,
        rule: KickRule,
        /// The ban, for [`KickRule::Ban`].
        ban: Option<BanId>,
        attempt: u32,
    },
    /// Kicked three times and still there.
    KickFailed {
        name: String,
        rule: KickRule,
        ban: Option<BanId>,
    },
    /// A player on the clan's side without the clan tag was told to switch sides.
    ClanWarned {
        name: String,
        side: Side,
    },
    MapChanged {
        from: String,
        to: String,
    },
    /// A player said something (servers that tell: the port's, over the management protocol).
    Chat {
        name: String,
        text: String,
        team_only: bool,
    },
    /// A round ended, with the team scores (servers that tell).
    RoundEnded {
        teams: Vec<hd2sm_core::management::Team>,
    },
    /// A map began: the first after the server started hosting, or the next one. `index` is its place in
    /// the rotation (`None` for a map the rotation does not hold).
    MapStarted {
        map: String,
        index: Option<usize>,
    },
    /// The server crashed, hung or failed to start while on this map: a map that may have caused it.
    MapTrouble {
        map: String,
        index: Option<usize>,
        cause: TroubleCause,
        /// How long the map had run, when known.
        map_seconds: Option<u64>,
        players: Option<u32>,
    },
    /// A restarted server starts on this map: where it left off, or the next one after trouble.
    RotationResumed {
        map: String,
        index: usize,
        skipped: Option<String>,
    },
    Announced {
        text: String,
    },
    /// A line an admin sent (passwords redacted).
    ConsoleSent {
        line: String,
    },
    ProfileApplied {
        hot: Vec<ProfileField>,
        restart_required: Vec<ProfileField>,
    },
    Warning {
        message: String,
    },
    /// A restart was asked for: from `at` on as soon as the server is empty, by `deadline` at the latest.
    RestartPlanned {
        reason: RestartReason,
        at: Timestamp,
        deadline: Timestamp,
    },
    /// A pending restart's time has come but players are on: it waits for them, up to the deadline.
    RestartWaiting {
        reason: RestartReason,
        players: u32,
        deadline: Timestamp,
    },
    /// A pending (or the next scheduled) restart was called off.
    RestartCancelled {
        reason: RestartReason,
        at: Timestamp,
    },
    /// Maintenance began: the watchdog and scheduled restarts wait until `until`.
    MaintenanceStarted {
        until: Timestamp,
    },
    MaintenanceEnded,
    /// The co-op player limit was lifted in this process before it ran.
    CoopLimitLifted {
        players: u16,
    },
    /// The server's CD-key check was patched out in this process before it ran.
    CdKeyCheckSkipped,
}

impl EventKind {
    /// The `kind` name used in JSON and the event log.
    pub fn name(&self) -> &'static str {
        match self {
            Self::StateChanged { .. } => "state_changed",
            Self::ProcessStarted { .. } => "process_started",
            Self::ProcessExited { .. } => "process_exited",
            Self::Restarting { .. } => "restarting",
            Self::GaveUp { .. } => "gave_up",
            Self::PlayerJoined { .. } => "player_joined",
            Self::PlayerLeft { .. } => "player_left",
            Self::KickDeferred { .. } => "kick_deferred",
            Self::PlayerKicked { .. } => "player_kicked",
            Self::KickFailed { .. } => "kick_failed",
            Self::ClanWarned { .. } => "clan_warned",
            Self::MapChanged { .. } => "map_changed",
            Self::Chat { .. } => "chat",
            Self::RoundEnded { .. } => "round_ended",
            Self::MapStarted { .. } => "map_started",
            Self::MapTrouble { .. } => "map_trouble",
            Self::RotationResumed { .. } => "rotation_resumed",
            Self::Announced { .. } => "announced",
            Self::ConsoleSent { .. } => "console_sent",
            Self::ProfileApplied { .. } => "profile_applied",
            Self::Warning { .. } => "warning",
            Self::RestartPlanned { .. } => "restart_planned",
            Self::RestartWaiting { .. } => "restart_waiting",
            Self::RestartCancelled { .. } => "restart_cancelled",
            Self::MaintenanceStarted { .. } => "maintenance_started",
            Self::MaintenanceEnded => "maintenance_ended",
            Self::CoopLimitLifted { .. } => "coop_limit_lifted",
            Self::CdKeyCheckSkipped => "cdkey_check_skipped",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Event {
    pub server: ServerId,
    pub at: Timestamp,
    pub kind: EventKind,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_serialise_with_their_kind() {
        let kinds = [
            EventKind::StateChanged {
                from: ServerState::Starting { attempt: 2 },
                to: ServerState::Running,
            },
            EventKind::Restarting {
                reason: RestartReason::CpuRunaway,
                delay: Duration::from_secs(20),
            },
            EventKind::Warning {
                message: "x".into(),
            },
        ];
        for kind in &kinds {
            let json = serde_json::to_value(kind).unwrap();
            assert_eq!(json["kind"], kind.name());
        }
        let json = serde_json::to_value(&kinds[0]).unwrap();
        assert_eq!(
            json["from"],
            serde_json::json!({"state": "starting", "attempt": 2})
        );
        assert_eq!(json["to"], serde_json::json!({"state": "running"}));
        assert_eq!(serde_json::to_value(&kinds[1]).unwrap()["delay_s"], 20);
    }

    #[test]
    fn snapshots_serialise() {
        let mut snapshot = ServerSnapshot::new(ServerId(3), "Test".into(), DesiredState::Running);
        snapshot.rtt = Some(Duration::from_millis(12));
        let json = serde_json::to_value(&snapshot).unwrap();
        assert_eq!(json["id"], 3);
        assert_eq!(json["state"]["state"], "stopped");
        assert_eq!(json["desired"], "running");
        assert_eq!(json["rtt_ms"], 12);
    }
}
