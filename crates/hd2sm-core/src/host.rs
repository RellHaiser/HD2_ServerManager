//! The interface between the supervisor and the machine the servers run on (`docs/02-plan.md` §3.1, §5).
//!
//! `hd2sm-win` implements it for Windows, plus a mock for tests on any OS, so the supervisor never touches
//! Win32 itself. Calls may block (typing into a window, reading process memory); the supervisor runs them
//! off its async tasks. This is a first version: it will be refined while `hd2sm-win` and the
//! supervisor are written.

use std::net::Ipv4Addr;
use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::console::ConsoleLine;
use crate::model::ExeKind;
use crate::script::LAUNCH_ARGS;

/// The co-op player limit the server keeps on its own: `maxclients` above it is cut to it in a
/// cooperative game.
pub const COOP_PLAYERS: u16 = 6;

/// What hd2sm lifts the co-op limit to, on server builds whose code for it is known: the player table
/// has 32 records (spike S4), so more would overrun it.
pub const COOP_PLAYERS_LIFTED: u16 = 32;

/// Whether a profile needs the co-op limit lifted: a cooperative game for more than [`COOP_PLAYERS`].
pub fn wants_coop_lifted(profile: &crate::model::Profile) -> bool {
    profile.style.is_cooperative() && profile.max_clients > COOP_PLAYERS
}

/// Whether a profile asks for the server's CD-key check to be patched out at launch.
pub fn wants_cdkey_skipped(profile: &crate::model::Profile) -> bool {
    profile.skip_cdkey_check
}

/// Whether a profile asks for the server's connect gate to be opened at launch, so clients coming through a
/// LAN relay (which join as LAN games and run no key exchange) are accepted. Driven by the LAN-relay setting.
pub fn wants_connect_gate_opened(profile: &crate::model::Profile) -> bool {
    profile.lan_relay
}

/// Starting a dedicated server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchRequest {
    /// The instance's game folder: working directory, and where the exe and start script are.
    pub game_dir: PathBuf,
    pub exe: ExeKind,
    pub args: Vec<String>,
    /// Title given to the console window, so operators can tell servers apart.
    pub window_title: String,
    /// Lift the co-op player limit to [`COOP_PLAYERS_LIFTED`] before the server runs (only on builds whose
    /// code for it is known; [`DsProcess::coop_limit_lifted`] says whether it worked).
    pub lift_coop_limit: bool,
    /// Patch out the server's CD-key check before it runs, so clients join without a valid CD key (only on
    /// builds whose code for it is known; [`DsProcess::cdkey_check_skipped`] says whether it worked).
    pub skip_cdkey_check: bool,
    /// Open the server's connect gate before it runs, so LAN-relay clients are accepted without a key check
    /// (only on builds whose code for it is known; [`DsProcess::connect_gate_opened`] says whether it worked).
    pub open_connect_gate: bool,
}

impl LaunchRequest {
    /// A launch that runs the start script written by [`crate::script`].
    pub fn with_start_script(game_dir: PathBuf, exe: ExeKind, server_name: &str) -> Self {
        Self {
            game_dir,
            exe,
            args: LAUNCH_ARGS.iter().map(|arg| (*arg).to_owned()).collect(),
            window_title: format!("hd2sm - {server_name}"),
            lift_coop_limit: false,
            skip_cdkey_check: false,
            open_connect_gate: false,
        }
    }

    pub fn exe_path(&self) -> PathBuf {
        self.game_dir.join(self.exe.exe_file_name())
    }
}

/// What hd2sm persists to find a running server again after it restarts itself. A process is only
/// adopted if all three still match, so a reused process id is never mistaken for the server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessRecord {
    pub pid: u32,
    /// The OS's process creation time, as reported (Windows: a `FILETIME` value).
    pub creation_time: u64,
    pub exe_path: PathBuf,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExitInfo {
    pub code: Option<u32>,
}

/// One occupied slot of the server's player table.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct SlotPlayer {
    /// The index `kickplayer` takes.
    pub slot: u8,
    pub name: String,
    /// `None` when the table shows `0.0.0.0`.
    pub ip: Option<Ipv4Addr>,
    /// `false` while the player is still loading. A kick sent then does nothing and crashed the client in
    /// the live check (`docs/04-live-check.md`). `true` when the layout cannot tell.
    pub in_game: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlayerTable {
    /// Occupied slots only.
    Slots(Vec<SlotPlayer>),
    /// Not readable for this server, with the reason (for example an unrecognised exe build).
    Unavailable(String),
}

fn serialize_millis<S: serde::Serializer>(
    duration: &Duration,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.serialize_u64(u64::try_from(duration.as_millis()).unwrap_or(u64::MAX))
}

/// Whether a table read looks like player data rather than unrelated memory: no control characters in
/// names and slots in increasing order without repeats. The supervisor stops trusting a server's table
/// when reads fail this.
pub fn is_plausible(players: &[SlotPlayer]) -> bool {
    let names_ok = players
        .iter()
        .all(|p| !p.name.chars().any(char::is_control));
    let slots_unique = players.windows(2).all(|pair| pair[0].slot < pair[1].slot);
    names_ok && slots_unique
}

/// Whether a table whose names fail [`is_plausible`] is still player data: the same players, by name, as
/// the status query reports (memory that is not the player table would not match). A player who puts
/// control characters in their name must not switch off IP checks for the whole server (security review
/// D4).
pub fn matches_query(players: &[SlotPlayer], query_names: &[&str]) -> bool {
    let slots_unique = players.windows(2).all(|pair| pair[0].slot < pair[1].slot);
    slots_unique
        && !players.is_empty()
        && players.len() == query_names.len()
        && players
            .iter()
            .all(|p| query_names.contains(&p.name.as_str()))
}

/// Counters for one process at one moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize)]
pub struct ProcessSample {
    /// Kernel + user CPU time used since the process started.
    #[serde(rename = "cpu_time_ms", serialize_with = "serialize_millis")]
    pub cpu_time: Duration,
    pub working_set_bytes: u64,
    pub private_bytes: u64,
    pub handles: u32,
    pub threads: u32,
    pub io_read_bytes: u64,
    pub io_write_bytes: u64,
}

/// CPU use between two samples taken `wall` apart, in percent of one core (ServerManager's runaway rule
/// is "over 80 % of one core for 40 s"). Divide by the core count for percent of the machine.
pub fn cpu_percent_of_one_core(
    earlier: &ProcessSample,
    later: &ProcessSample,
    wall: Duration,
) -> f64 {
    if wall.is_zero() {
        return 0.0;
    }
    let used = later.cpu_time.saturating_sub(earlier.cpu_time);
    used.as_secs_f64() / wall.as_secs_f64() * 100.0
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum HostError {
    #[error("not found: {0}")]
    NotFound(String),
    #[error("the server's console window was not found")]
    NoWindow,
    #[error("the process has exited")]
    Exited,
    #[error("{operation} failed: {message}")]
    Os {
        operation: &'static str,
        message: String,
    },
}

/// The UDP port a LAN (`domain local`) server hosts on, whatever its `port` setting; it also opens the next
/// one. A LAN server answers no status query on any of them (live check), so hd2sm sees it hosting from its
/// process having this port open. Only one LAN server can run on a computer.
pub const LAN_PORT: u16 = 31567;

/// Starts and finds dedicated server processes.
pub trait DsHost: Send + Sync + 'static {
    type Process: DsProcess;

    fn launch(&self, request: &LaunchRequest) -> Result<Self::Process, HostError>;

    /// Re-attaches to a server started before hd2sm restarted. `Ok(None)` when it is gone or the
    /// record no longer matches.
    fn adopt(&self, record: &ProcessRecord) -> Result<Option<Self::Process>, HostError>;
}

/// One running dedicated server.
pub trait DsProcess: Send + 'static {
    /// Types lines into the console window; moved to the server's console writer thread.
    type Console: ConsoleSink;

    fn record(&self) -> &ProcessRecord;

    /// Finds the console window. Called once the process is up; may need retries while it starts.
    fn console(&mut self) -> Result<Self::Console, HostError>;

    /// Non-blocking: `Some` once the process has exited.
    fn poll_exit(&mut self) -> Option<ExitInfo>;

    fn players(&mut self) -> Result<PlayerTable, HostError>;

    fn sample(&mut self) -> Result<ProcessSample, HostError>;

    /// Whether the console window answers messages; `None` when that cannot be told.
    fn window_responding(&mut self) -> Option<bool>;

    /// The UDP ports the process has open (how a LAN server is seen hosting).
    fn udp_ports(&mut self) -> Result<Vec<u16>, HostError>;

    /// Whether the co-op limit is lifted in this process (`Ok(false)`: the server's own limit), or why
    /// that cannot be told or done (an unknown build, or the change failed at launch).
    fn coop_limit_lifted(&mut self) -> Result<bool, String>;

    /// Whether the CD-key check is patched out in this process (`Ok(false)`: the server checks keys), or
    /// why that cannot be told or done (an unknown build, or the change failed at launch).
    fn cdkey_check_skipped(&mut self) -> Result<bool, String>;

    /// Whether the connect gate is open in this process (`Ok(false)`: the server still refuses keyless
    /// joins), or why that cannot be told or done (an unknown build, or the change failed at launch).
    fn connect_gate_opened(&mut self) -> Result<bool, String>;

    fn terminate(&mut self) -> Result<(), HostError>;
}

/// Types one line at a time, in order.
pub trait ConsoleSink: Send + 'static {
    fn type_line(&mut self, line: &ConsoleLine) -> Result<(), HostError>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::console::ConsoleCmd;

    #[test]
    fn launch_request_runs_the_start_script() {
        let request = LaunchRequest::with_start_script(
            PathBuf::from("instances/coop/game"),
            ExeKind::SabreSquadron,
            "Coop #1",
        );
        assert_eq!(request.args, ["-cmd", "-exec", "hd2sm_start.txt"]);
        assert_eq!(request.window_title, "hd2sm - Coop #1");
        assert_eq!(
            request.exe_path(),
            PathBuf::from("instances/coop/game").join("HD2DS_SabreSquadron.exe")
        );
    }

    #[test]
    fn cpu_percent() {
        let at = |ms: u64| ProcessSample {
            cpu_time: Duration::from_millis(ms),
            ..ProcessSample::default()
        };
        let one_second = Duration::from_secs(1);
        let close = |a: f64, b: f64| (a - b).abs() < 1e-9;
        assert!(close(
            cpu_percent_of_one_core(&at(1000), &at(1800), one_second),
            80.0
        ));
        assert!(close(
            cpu_percent_of_one_core(&at(0), &at(2000), one_second),
            200.0
        ));
        assert!(close(
            cpu_percent_of_one_core(&at(500), &at(100), one_second),
            0.0
        ));
        assert!(close(
            cpu_percent_of_one_core(&at(0), &at(100), Duration::ZERO),
            0.0
        ));
    }

    /// The traits can be implemented outside Win32 (what `hd2sm-win`'s mock will do).
    struct Recorder(Vec<String>);

    impl ConsoleSink for Recorder {
        fn type_line(&mut self, line: &ConsoleLine) -> Result<(), HostError> {
            self.0.push(line.as_str().to_owned());
            Ok(())
        }
    }

    #[test]
    fn console_sinks_take_built_lines() {
        let mut sink = Recorder(Vec::new());
        sink.type_line(&ConsoleCmd::NextMap.to_line()).unwrap();
        assert_eq!(sink.0, ["nextmap"]);
    }

    #[test]
    fn odd_names_still_count_when_the_query_agrees() {
        let player = |slot, name: &str| SlotPlayer {
            slot,
            name: name.to_owned(),
            ip: Some(std::net::Ipv4Addr::new(192, 0, 2, slot)),
            in_game: true,
        };
        let table = vec![player(0, "alpha"), player(3, "b\u{1}ad")];
        assert!(!is_plausible(&table));
        assert!(matches_query(&table, &["b\u{1}ad", "alpha"]));
        assert!(!matches_query(&table, &["alpha"]), "another count");
        assert!(!matches_query(&table, &["alpha", "other"]), "other names");
        let garbage = vec![player(5, "\u{2}x"), player(2, "\u{3}y")];
        assert!(
            !matches_query(&garbage, &["\u{2}x", "\u{3}y"]),
            "slots out of order"
        );
        assert!(!matches_query(&[], &[]));
    }
}
