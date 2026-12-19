//! The server actor against the mock host, on tokio's paused clock: hours of watchdog and schedule
//! behaviour run in milliseconds and deterministically. Test times are k + 0.5 s, between actor ticks.

use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use hd2sm_core::bans::{
    Ban, BanDraft, BanLength, BanScope, BanSource, Combine, IpRange, NameMatcher, NameMode,
};
use hd2sm_core::console::{MapName, SessionName};
use hd2sm_core::host::{DsHost, DsProcess, ExitInfo, LaunchRequest, PlayerTable, SlotPlayer};
use hd2sm_core::model::{
    Actor, BanId, DesiredState, ExeKind, GamePort, Profile, ProfileField, ServerId, Style,
};
use hd2sm_core::schedule::{RestartSchedule, ScheduleRule};
use hd2sm_core::script::START_SCRIPT_FILE;
use hd2sm_query::{QueryError, QueryPlayer, QueryResult, ServerStatus};
use hd2sm_supervisor::{
    AnnounceMode, Announcements, Clock, Command, CpuRunaway, EventKind, LegacyBackend,
    PlannedRestart, RestartReason, ServerHandle, ServerSpec, ServerState, StatusProbe, Supervisor,
    TokioClock, TroubleCause, WatchPolicy,
};
use hd2sm_win::mock::{MockHost, MockProcess};
use jiff::SignedDuration;
use jiff::tz::TimeZone;
use tokio::sync::broadcast;
use tokio::time::sleep;

const SERVER: ServerId = ServerId(1);

/// What the stand-in status query reports.
#[derive(Clone, Default)]
struct World(Arc<Mutex<WorldState>>);

#[derive(Default)]
struct WorldState {
    silent: bool,
    map: String,
    players: Vec<String>,
    /// The `hostport` the reply names (none: not sent).
    host_port: Option<u16>,
}

impl World {
    fn set(&self, change: impl FnOnce(&mut WorldState)) {
        change(&mut self.0.lock().unwrap());
    }
}

/// Answers like the server's query port: unreachable without a running process, silent when told.
struct TestProbe {
    host: MockHost,
    world: World,
}

impl StatusProbe for TestProbe {
    async fn query(&mut self, _port: GamePort) -> Result<QueryResult, QueryError> {
        let (silent, map, players, host_port) = {
            let world = self.world.0.lock().unwrap();
            (
                world.silent,
                world.map.clone(),
                world.players.clone(),
                world.host_port,
            )
        };
        if self.host.running().is_empty() {
            return Err(QueryError::Unreachable);
        }
        if silent {
            return Err(QueryError::Timeout(Duration::from_millis(1500)));
        }
        Ok(QueryResult {
            status: ServerStatus {
                hostname: "hd2sm test".into(),
                version: "1.1".into(),
                map,
                game_type: "objectives".into(),
                num_players: players.len() as u16,
                max_players: 32,
                players: players
                    .into_iter()
                    .map(|name| QueryPlayer {
                        name,
                        score: 0,
                        deaths: 0,
                        ping: 20,
                        team: 0,
                    })
                    .collect(),
                other: host_port
                    .map(|port| vec![("hostport".to_owned(), port.to_string())])
                    .unwrap_or_default(),
                ..ServerStatus::default()
            },
            rtt: Duration::from_millis(1),
        })
    }
}

struct Rig {
    host: MockHost,
    world: World,
    clock: Arc<TokioClock>,
    supervisor: Supervisor<MockHost>,
    events: broadcast::Receiver<hd2sm_supervisor::Event>,
    dir: tempfile::TempDir,
}

impl Rig {
    fn new() -> Self {
        let host = MockHost::new();
        let world = World::default();
        world.set(|w| w.map = "Alps3".into());
        let clock = Arc::new(TokioClock::starting_at(
            "2026-11-11T12:00:00Z".parse().unwrap(),
        ));
        let supervisor = Supervisor::new(Arc::new(host.clone()), clock.clone(), TimeZone::UTC);
        let events = supervisor.events();
        Self {
            host,
            world,
            clock,
            supervisor,
            events,
            dir: tempfile::tempdir().unwrap(),
        }
    }

    fn spec(&self) -> ServerSpec {
        ServerSpec {
            id: SERVER,
            name: "Test".into(),
            port: GamePort::new(11001).unwrap(),
            exe: ExeKind::SabreSquadron,
            game_dir: self.dir.path().to_path_buf(),
            profile: profile(),
            desired: DesiredState::Running,
            policy: WatchPolicy::default(),
            announcements: Announcements::default(),
            schedules: Vec::new(),
            appeal_hint: None,
            whitelist: Vec::new(),
            maintenance: Default::default(),
            rotation_resume: None,
        }
    }

    /// The legacy backend, with the stand-in status query.
    fn backend(&self) -> LegacyBackend<MockProcess, TestProbe> {
        LegacyBackend::new(TestProbe {
            host: self.host.clone(),
            world: self.world.clone(),
        })
    }

    async fn add(&mut self, spec: ServerSpec) {
        let backend = self.backend();
        self.supervisor.add(spec, backend, None).unwrap();
        settle().await;
    }

    fn handle(&self) -> &ServerHandle {
        self.supervisor.server(SERVER).unwrap()
    }

    fn state(&self) -> ServerState {
        self.handle().snapshot().state
    }

    fn send(&self, command: Command) {
        assert!(self.handle().send(command));
    }

    fn launches(&self) -> usize {
        self.host.pids().len()
    }

    fn last_pid(&self) -> u32 {
        *self.host.pids().last().expect("a launch")
    }

    fn typed(&self, pid: u32) -> Vec<String> {
        self.host.server(pid).unwrap().typed
    }

    fn crash(&self, code: u32) {
        self.host.update(self.last_pid(), |s| {
            s.exit = Some(ExitInfo { code: Some(code) })
        });
    }

    fn events(&mut self) -> Vec<EventKind> {
        let mut kinds = Vec::new();
        while let Ok(event) = self.events.try_recv() {
            kinds.push(event.kind);
        }
        kinds
    }

    fn script(&self) -> std::path::PathBuf {
        self.dir.path().join(START_SCRIPT_FILE)
    }

    fn ban(&self, draft: BanDraft, id: i64) -> Ban {
        draft
            .into_ban(BanId(id), Actor::System, self.clock.now())
            .unwrap()
    }
}

fn profile() -> Profile {
    Profile::new(
        "Main",
        SessionName::new("hd2sm test").unwrap(),
        Style::Objectives,
        vec![MapName::new("Alps3").unwrap()],
    )
}

/// Moves half a tick, so tests observe between actor ticks.
async fn settle() {
    sleep(Duration::from_millis(500)).await;
}

async fn run_for(seconds: u64) {
    sleep(Duration::from_secs(seconds)).await;
}

fn transitions(events: &[EventKind]) -> Vec<(ServerState, ServerState)> {
    events
        .iter()
        .filter_map(|e| match e {
            EventKind::StateChanged { from, to } => Some((*from, *to)),
            _ => None,
        })
        .collect()
}

fn slot(slot: u8, name: &str, ip: [u8; 4]) -> SlotPlayer {
    SlotPlayer {
        slot,
        name: name.into(),
        ip: Some(Ipv4Addr::from(ip)),
        in_game: true,
    }
}

fn draft() -> BanDraft {
    BanDraft {
        scope: BanScope::Global,
        name: None,
        ip: None,
        combine: Combine::Any,
        reason: "Griefing".into(),
        length: BanLength::Permanent,
        source: BanSource::Manual,
    }
}

#[tokio::test(start_paused = true)]
async fn starts_confirms_and_stops_gracefully() {
    let mut rig = Rig::new();
    rig.world.set(|w| w.silent = true);
    rig.add(rig.spec()).await;

    assert_eq!(rig.state(), ServerState::Starting { attempt: 1 });
    let script = std::fs::read_to_string(rig.script()).unwrap();
    assert!(
        script.starts_with(&format!(
            "sessionname \"hd2sm test\"{}",
            hd2sm_core::script::LINE_END
        )),
        "{script}"
    );
    let request = rig.host.server(rig.last_pid()).unwrap().request;
    assert_eq!(request.args, ["-cmd", "-exec", "hd2sm_start.txt"]);

    rig.world.set(|w| w.silent = false);
    run_for(2).await;
    let snapshot = rig.handle().snapshot();
    assert_eq!(snapshot.state, ServerState::Running);
    assert_eq!(snapshot.status.unwrap().map, "Alps3");
    assert!(
        !rig.script().exists(),
        "the start script holds passwords and is removed"
    );

    rig.send(Command::Stop);
    run_for(1).await;
    assert_eq!(rig.state(), ServerState::Stopped);
    assert_eq!(rig.typed(rig.last_pid()), ["quit"]);
    assert_eq!(rig.handle().snapshot().desired, DesiredState::Stopped);

    let events = rig.events();
    assert_eq!(
        transitions(&events),
        [
            (ServerState::Stopped, ServerState::Starting { attempt: 1 }),
            (ServerState::Starting { attempt: 1 }, ServerState::Running),
            (ServerState::Running, ServerState::Stopping),
            (ServerState::Stopping, ServerState::Stopped),
        ]
    );
    assert!(
        events
            .iter()
            .any(|e| matches!(e, EventKind::ProcessStarted { .. }))
    );
    assert!(events.contains(&EventKind::ProcessExited {
        code: Some(0),
        expected: true
    }));
}

#[tokio::test(start_paused = true)]
async fn a_lan_server_is_watched_through_its_port() {
    let mut rig = Rig::new();
    // A LAN server answers no status query.
    rig.world.set(|w| w.silent = true);
    let mut spec = rig.spec();
    spec.profile.domain = hd2sm_core::model::Domain::Local;
    rig.add(spec).await;
    run_for(3).await;
    assert_eq!(rig.state(), ServerState::Running, "its port is open");
    assert!(
        !rig.script().exists(),
        "the start script is removed once hosting"
    );

    // The port closes (the server stopped hosting): unresponsive after the usual time.
    rig.host.update(rig.last_pid(), |s| s.udp_ports.clear());
    run_for(65).await;
    assert_eq!(rig.state(), ServerState::Unresponsive);
    rig.host.update(rig.last_pid(), |s| {
        s.udp_ports = vec![hd2sm_core::host::LAN_PORT]
    });
    run_for(3).await;
    assert_eq!(rig.state(), ServerState::Running);
}

#[tokio::test(start_paused = true)]
async fn a_public_restart_never_undoes_a_stop() {
    let mut rig = Rig::new();
    rig.add(rig.spec()).await;
    assert_eq!(rig.state(), ServerState::Running);
    // The site's gate saw it running; the admin's stop arrives first.
    rig.send(Command::Stop);
    rig.send(Command::PublicRestart);
    run_for(2).await;
    assert_eq!(rig.state(), ServerState::Stopped);
    assert_eq!(rig.handle().snapshot().desired, DesiredState::Stopped);
    assert_eq!(rig.launches(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_profile_without_an_admin_password_gets_a_random_one() {
    let mut rig = Rig::new();
    rig.world.set(|w| w.silent = true);
    let mut spec = rig.spec();
    spec.profile.admin_pass = None;
    rig.add(spec).await;
    let script = std::fs::read_to_string(rig.script()).unwrap();
    let line = script
        .lines()
        .find(|l| l.starts_with("adminpass "))
        .expect("an admin password nobody knows");
    assert_eq!(line.len(), "adminpass \"\"".len() + 20, "{line}");
}

#[tokio::test(start_paused = true)]
async fn the_settings_file_a_crash_leaves_is_deleted() {
    let mut rig = Rig::new();
    rig.add(rig.spec()).await;
    assert_eq!(rig.state(), ServerState::Running);
    let leftover = rig.dir.path().join("XDServer_11001.txt");
    let other = rig.dir.path().join("XDServer_11101.txt");
    std::fs::write(&leftover, "password secret").unwrap();
    std::fs::write(&other, "another server's").unwrap();

    rig.crash(3);
    run_for(1).await;
    assert_eq!(rig.state(), ServerState::Crashed);
    assert!(!leftover.exists(), "it holds the join password");
    assert!(other.exists(), "only this server's file");
    assert!(
        !rig.events()
            .iter()
            .any(|e| matches!(e, EventKind::Warning { .. })),
        "deleting it is no warning"
    );
}

fn rotation_spec(rig: &Rig) -> ServerSpec {
    let mut spec = rig.spec();
    spec.profile.rotation = ["Alps3", "Brest", "Libya1"]
        .iter()
        .map(|m| MapName::new(*m).unwrap())
        .collect();
    spec
}

/// The maps the start script adds, in order.
fn scripted_maps(rig: &Rig) -> Vec<String> {
    std::fs::read_to_string(rig.script())
        .unwrap()
        .lines()
        .filter_map(|l| l.strip_prefix("mapname "))
        .map(str::to_owned)
        .collect()
}

fn map_events(events: &[EventKind]) -> Vec<String> {
    events
        .iter()
        .filter_map(|e| match e {
            EventKind::MapStarted { map, index } => Some(format!("started {map} {index:?}")),
            EventKind::MapTrouble {
                map, index, cause, ..
            } => Some(format!("trouble {map} {index:?} {cause:?}")),
            EventKind::RotationResumed {
                map,
                index,
                skipped,
            } => Some(format!("resumed {map} {index} skipped {skipped:?}")),
            _ => None,
        })
        .collect()
}

#[tokio::test(start_paused = true)]
async fn a_restart_resumes_the_rotation_where_it_was() {
    let mut rig = Rig::new();
    rig.add(rotation_spec(&rig)).await;
    assert_eq!(rig.state(), ServerState::Running);
    rig.world.set(|w| w.map = "Brest".into());
    run_for(3).await;

    // A restart someone asked for starts on the same map.
    rig.world.set(|w| w.silent = true);
    rig.send(Command::Restart);
    run_for(3).await;
    assert_eq!(rig.launches(), 2);
    assert_eq!(scripted_maps(&rig), ["Brest", "Libya1", "Alps3"]);
    rig.world.set(|w| w.silent = false);
    run_for(3).await;
    assert_eq!(rig.state(), ServerState::Running);
    assert_eq!(
        map_events(&rig.events()),
        [
            "started Alps3 Some(0)",
            "started Brest Some(1)",
            "resumed Brest 1 skipped None",
            "started Brest Some(1)",
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn a_crash_is_put_down_to_its_map_and_the_restart_skips_it() {
    let mut rig = Rig::new();
    rig.add(rotation_spec(&rig)).await;
    rig.world.set(|w| {
        w.map = "Brest".into();
        w.players = vec!["Someone".into()];
    });
    run_for(5).await;
    rig.world.set(|w| {
        w.silent = true;
        w.players.clear();
    });
    rig.crash(3);
    run_for(12).await;
    assert_eq!(rig.launches(), 2, "restarted after the backoff");
    assert_eq!(scripted_maps(&rig), ["Libya1", "Alps3", "Brest"]);
    let events = rig.events();
    let trouble = events.iter().find_map(|e| match e {
        EventKind::MapTrouble {
            map,
            index,
            cause,
            map_seconds,
            players,
        } => Some((map.clone(), *index, *cause, *map_seconds, *players)),
        _ => None,
    });
    let (map, index, cause, seconds, players) = trouble.expect("the crash is put down to its map");
    assert_eq!(
        (map.as_str(), index, cause, players),
        ("Brest", Some(1), TroubleCause::Crashed, Some(1))
    );
    assert!(seconds.is_some_and(|s| s >= 4), "{seconds:?}");
    assert!(map_events(&events).contains(&"resumed Libya1 2 skipped Some(\"Brest\")".to_owned()));
}

#[tokio::test(start_paused = true)]
async fn the_saved_position_is_used_and_resuming_can_be_off() {
    // Saved before hd2sm restarted: the first start begins there.
    let mut rig = Rig::new();
    let mut spec = rotation_spec(&rig);
    spec.rotation_resume = Some(hd2sm_core::rotation::RotationPosition {
        map: "Brest".into(),
        index: 1,
        trouble: false,
    });
    rig.world.set(|w| w.silent = true);
    rig.add(spec.clone()).await;
    assert_eq!(scripted_maps(&rig), ["Brest", "Libya1", "Alps3"]);

    let mut rig = Rig::new();
    spec.game_dir = rig.spec().game_dir;
    spec.policy.resume_rotation = false;
    rig.world.set(|w| w.silent = true);
    rig.add(spec).await;
    assert_eq!(scripted_maps(&rig), ["Alps3", "Brest", "Libya1"]);
}

#[tokio::test(start_paused = true)]
async fn a_server_that_fails_to_start_moves_on_to_the_next_map() {
    let mut rig = Rig::new();
    let mut spec = rotation_spec(&rig);
    spec.policy.start_timeout = Duration::from_secs(5);
    rig.world.set(|w| w.silent = true);
    rig.add(spec).await;
    assert_eq!(scripted_maps(&rig), ["Alps3", "Brest", "Libya1"]);
    run_for(6).await;
    assert_eq!(rig.launches(), 2, "the second attempt");
    assert_eq!(scripted_maps(&rig), ["Brest", "Libya1", "Alps3"]);
    assert!(map_events(&rig.events()).contains(&"trouble Alps3 Some(0) StartFailed".to_owned()));
}

#[tokio::test(start_paused = true)]
async fn crashes_restart_with_backoff_until_a_crash_loop() {
    let mut rig = Rig::new();
    rig.add(rig.spec()).await;
    assert_eq!(rig.state(), ServerState::Running);

    rig.crash(3);
    run_for(1).await;
    assert_eq!(rig.state(), ServerState::Crashed);
    run_for(9).await;
    assert_eq!(rig.launches(), 1, "waits 10 s");
    run_for(1).await;
    assert_eq!((rig.launches(), rig.state()), (2, ServerState::Running));

    // Each further crash doubles the wait: 20, 40, 80 s.
    for (wait, launches) in [(20, 3), (40, 4), (80, 5)] {
        rig.crash(3);
        run_for(wait).await;
        assert_eq!(rig.launches(), launches - 1, "still waiting after {wait} s");
        run_for(1).await;
        assert_eq!(rig.launches(), launches);
    }

    rig.crash(3);
    run_for(1).await;
    assert_eq!(rig.state(), ServerState::Failed, "5 crashes in 15 minutes");
    run_for(600).await;
    assert_eq!(rig.launches(), 5, "a failed server stays down");
    let events = rig.events();
    assert!(events.iter().any(|e| matches!(e, EventKind::GaveUp { .. })));
    let delays: Vec<u64> = events
        .iter()
        .filter_map(|e| match e {
            EventKind::Restarting {
                reason: RestartReason::Crashed,
                delay,
            } => Some(delay.as_secs()),
            _ => None,
        })
        .collect();
    assert_eq!(delays, [10, 20, 40, 80]);

    // A manual start clears the crash loop; it launches at once and confirms on the next tick.
    rig.send(Command::Start);
    run_for(1).await;
    assert_eq!((rig.launches(), rig.state()), (6, ServerState::Running));
}

#[tokio::test(start_paused = true)]
async fn start_attempts_time_out_then_give_up() {
    let mut rig = Rig::new();
    rig.world.set(|w| w.silent = true);
    let mut spec = rig.spec();
    spec.policy.start_timeout = Duration::from_secs(30);
    rig.add(spec).await;

    run_for(100).await;
    assert_eq!(rig.state(), ServerState::Failed);
    assert_eq!(rig.launches(), 3);
    for pid in rig.host.pids() {
        assert!(
            rig.host.server(pid).unwrap().terminated,
            "attempt {pid} was ended"
        );
    }
    let events = rig.events();
    let gave_up = events.iter().find_map(|e| match e {
        EventKind::GaveUp { reason } => Some(reason.clone()),
        _ => None,
    });
    assert!(gave_up.unwrap().starts_with("3 start attempts failed"));

    // A profile change lifts the failure (ServerManager's rule).
    rig.world.set(|w| w.silent = false);
    let mut changed = profile();
    changed.max_clients = 16;
    rig.send(Command::ApplyProfile(Box::new(changed)));
    run_for(1).await;
    assert_eq!((rig.launches(), rig.state()), (4, ServerState::Running));
}

#[tokio::test(start_paused = true)]
async fn unresponsive_servers_are_restarted() {
    let mut rig = Rig::new();
    rig.add(rig.spec()).await;
    rig.world.set(|w| w.silent = true);

    run_for(61).await;
    assert_eq!(rig.state(), ServerState::Unresponsive);
    let first = rig.last_pid();

    run_for(60).await;
    assert!(rig.host.server(first).unwrap().terminated);
    assert_eq!(rig.state(), ServerState::Crashed);

    rig.world.set(|w| w.silent = false);
    run_for(10).await;
    assert_eq!((rig.launches(), rig.state()), (2, ServerState::Running));
    assert!(rig.events().iter().any(|e| matches!(
        e,
        EventKind::Restarting {
            reason: RestartReason::Unresponsive,
            ..
        }
    )));
}

#[tokio::test(start_paused = true)]
async fn runaway_cpu_is_restarted() {
    let mut rig = Rig::new();
    let mut spec = rig.spec();
    spec.policy.cpu_runaway = Some(CpuRunaway {
        percent: 80.0,
        lasting: Duration::from_secs(40),
    });
    rig.add(spec).await;
    let first = rig.last_pid();
    for _ in 0..70 {
        rig.host
            .update(first, |s| s.sample.cpu_time += Duration::from_millis(900));
        run_for(1).await;
    }
    assert!(rig.host.server(first).unwrap().terminated);
    assert!(rig.events().iter().any(|e| matches!(
        e,
        EventKind::Restarting {
            reason: RestartReason::CpuRunaway,
            ..
        }
    )));
    assert_eq!(rig.launches(), 2);
}

#[tokio::test(start_paused = true)]
async fn profile_changes_apply_live_or_wait_for_a_restart() {
    let mut rig = Rig::new();
    rig.add(rig.spec()).await;
    let first = rig.last_pid();

    let mut changed = profile();
    changed.max_clients = 16;
    changed.session_name = SessionName::new("Renamed").unwrap();
    rig.send(Command::ApplyProfile(Box::new(changed)));
    run_for(1).await;
    assert_eq!(rig.typed(first), ["maxclients 16"]);
    assert_eq!(
        rig.handle().snapshot().restart_required,
        [ProfileField::SessionName]
    );
    assert!(rig.events().contains(&EventKind::ProfileApplied {
        hot: vec![ProfileField::MaxClients],
        restart_required: vec![ProfileField::SessionName],
    }));

    rig.send(Command::Restart);
    run_for(2).await;
    assert_eq!(rig.typed(first), ["maxclients 16", "quit"]);
    assert_eq!((rig.launches(), rig.state()), (2, ServerState::Running));
    assert!(rig.handle().snapshot().restart_required.is_empty());
    let started_again = rig
        .events()
        .iter()
        .any(|e| matches!(e, EventKind::ProcessStarted { .. }));
    assert!(started_again, "the restart launched a new process");
}

/// Found on the real server: the old process's script deletion ran in the background and could remove the
/// new start script before the restarted server read it.
#[tokio::test(start_paused = true)]
async fn every_launch_finds_its_start_script() {
    let mut rig = Rig::new();
    rig.add(rig.spec()).await;
    for _ in 0..5 {
        rig.send(Command::Restart);
        run_for(2).await;
        assert_eq!(rig.state(), ServerState::Running);
    }
    rig.crash(3);
    run_for(60).await;
    assert_eq!(rig.state(), ServerState::Running);
    let pids = rig.host.pids();
    assert_eq!(pids.len(), 7);
    for pid in pids {
        let script = rig.host.server(pid).unwrap().script_at_launch;
        assert!(
            script.as_deref().is_some_and(|s| s.contains("sessionname")),
            "launch {pid} found no start script"
        );
    }
    assert!(
        !rig.dir.path().join(START_SCRIPT_FILE).exists(),
        "removed once hosting (it holds the passwords)"
    );
}

/// Found on the real server (spike S5): a server whose ports are taken moves its query port, so the reply on
/// port + 3 can come from another server. Its `hostport` gives it away.
#[tokio::test(start_paused = true)]
async fn replies_from_another_server_do_not_count() {
    let mut rig = Rig::new();
    rig.world.set(|w| w.host_port = Some(11005));
    rig.add(rig.spec()).await;
    run_for(20).await;
    assert!(
        matches!(rig.state(), ServerState::Starting { .. }),
        "{:?}",
        rig.state()
    );
    let warnings: Vec<String> = rig
        .events()
        .into_iter()
        .filter_map(|e| match e {
            EventKind::Warning { message } => Some(message),
            _ => None,
        })
        .collect();
    assert_eq!(warnings.len(), 1, "reported once: {warnings:?}");
    assert!(
        warnings[0].contains("game port 11005, not 11001"),
        "{warnings:?}"
    );

    // Its own reply (or one without `hostport`) is accepted.
    rig.world.set(|w| w.host_port = Some(11001));
    run_for(3).await;
    assert_eq!(rig.state(), ServerState::Running);
}

/// Found on the real server: a kick sent while the player is still loading does nothing, and the client
/// hung and crashed.
#[tokio::test(start_paused = true)]
async fn banned_players_still_loading_are_kicked_once_in_the_game() {
    let mut rig = Rig::new();
    rig.add(rig.spec()).await;
    let pid = rig.last_pid();
    let mut griefer = slot(3, "Griefer", [198, 51, 100, 9]);
    griefer.in_game = false;
    let loading = griefer.clone();
    rig.host
        .update(pid, |s| s.players = PlayerTable::Slots(vec![loading]));
    let ban = rig.ban(
        BanDraft {
            ip: Some("198.51.100.0/24".parse::<IpRange>().unwrap()),
            ..draft()
        },
        1,
    );
    rig.supervisor.set_bans(vec![ban]);
    run_for(10).await;
    assert!(rig.typed(pid).is_empty(), "{:?}", rig.typed(pid));
    assert!(
        rig.events()
            .iter()
            .any(|e| matches!(e, EventKind::KickDeferred { name, .. } if name == "Griefer"))
    );

    // An admin kick by slot waits for the same reason.
    rig.send(Command::Kick(3));
    settle().await;
    assert!(
        rig.events().iter().any(
            |e| matches!(e, EventKind::Warning { message } if message.contains("still loading"))
        )
    );
    assert!(rig.typed(pid).is_empty());

    griefer.in_game = true;
    rig.host
        .update(pid, |s| s.players = PlayerTable::Slots(vec![griefer]));
    run_for(3).await;
    let typed = rig.typed(pid);
    assert_eq!(typed[0], "asay Griefer banned: Griefing", "{typed:?}");
    assert_eq!(typed.last().unwrap(), "kickplayer 3");
}

#[tokio::test(start_paused = true)]
async fn banned_players_are_kicked_until_the_ban_ends() {
    let mut rig = Rig::new();
    rig.host.on_line(|server, line| {
        if let Some(slot) = line
            .strip_prefix("kickplayer ")
            .and_then(|s| s.parse::<u8>().ok())
            && let PlayerTable::Slots(slots) = &mut server.players
        {
            slots.retain(|p| p.slot != slot);
        }
    });
    rig.add(rig.spec()).await;
    let pid = rig.last_pid();
    let griefer = slot(3, "Griefer", [198, 51, 100, 9]);
    rig.host.update(pid, |s| {
        s.players = PlayerTable::Slots(vec![slot(0, "Alpha", [192, 0, 2, 10]), griefer.clone()])
    });
    let ban = rig.ban(
        BanDraft {
            ip: Some("198.51.100.0/24".parse::<IpRange>().unwrap()),
            length: BanLength::For(SignedDuration::from_mins(2)),
            ..draft()
        },
        1,
    );
    rig.supervisor.set_bans(vec![ban]);
    run_for(3).await;

    let typed = rig.typed(pid);
    assert_eq!(typed[0], "asay Griefer banned: Griefing");
    assert!(typed[1].starts_with("asay Ban ends in "), "{typed:?}");
    assert_eq!(typed[2], "kickplayer 3");
    let events = rig.events();
    assert!(events.contains(&EventKind::PlayerKicked {
        name: "Griefer".into(),
        ip: Some(Ipv4Addr::new(198, 51, 100, 9)),
        rule: hd2sm_core::access::KickRule::Ban,
        ban: Some(BanId(1)),
        attempt: 1,
    }));
    assert!(
        events
            .iter()
            .any(|e| matches!(e, EventKind::PlayerJoined { name, .. } if name == "Alpha"))
    );

    // Two minutes later the ban has lifted itself.
    run_for(180).await;
    rig.host.update(pid, |s| {
        if let PlayerTable::Slots(slots) = &mut s.players {
            slots.push(griefer.clone());
        }
    });
    run_for(3).await;
    assert_eq!(
        rig.typed(pid)
            .iter()
            .filter(|l| l.starts_with("kickplayer"))
            .count(),
        1
    );

    // Without a readable player table, name bans still work through the status query.
    rig.host.update(pid, |s| {
        s.players = PlayerTable::Unavailable("unrecognised server build".into())
    });
    rig.world.set(|w| w.players = vec!["Bravo Two".into()]);
    let name_ban = rig.ban(
        BanDraft {
            name: Some(NameMatcher::new(NameMode::Exact, "bravo two").unwrap()),
            ..draft()
        },
        2,
    );
    rig.supervisor.set_bans(vec![name_ban]);
    run_for(3).await;
    assert_eq!(rig.typed(pid).last().unwrap(), "kickplayer \"Bravo Two\"");
    assert_eq!(
        rig.handle().snapshot().slots_unavailable.as_deref(),
        Some("unrecognised server build")
    );
}

#[tokio::test(start_paused = true)]
async fn announcements_rotate_while_players_are_on() {
    let mut rig = Rig::new();
    rig.world.set(|w| w.players = vec!["Alpha".into()]);
    let mut spec = rig.spec();
    spec.announcements = Announcements {
        mode: AnnounceMode::Rotate,
        interval: Duration::from_secs(60),
        messages: vec!["Welcome to the test server".into(), "Be nice".into()],
        skip_when_empty: true,
        welcome: String::new(),
    };
    rig.add(spec).await;
    let pid = rig.last_pid();
    run_for(60).await;
    assert_eq!(rig.typed(pid), ["asay Welcome to the test server"]);
    run_for(60).await;
    assert_eq!(
        rig.typed(pid),
        ["asay Welcome to the test server", "asay Be nice"]
    );

    rig.world.set(|w| w.players.clear());
    run_for(60).await;
    assert_eq!(rig.typed(pid).len(), 2, "nobody to read it");
}

#[tokio::test(start_paused = true)]
async fn scheduled_restarts_count_down_then_restart() {
    let mut rig = Rig::new();
    rig.world
        .set(|w| w.players = vec!["Alpha".into(), "Bravo".into()]);
    let mut spec = rig.spec();
    spec.schedules = vec![RestartSchedule {
        rule: ScheduleRule::Every { hours: 1 },
        wait_for_empty_minutes: None,
        announce: true,
    }];
    rig.add(spec).await;
    let first = rig.last_pid();
    assert_eq!(
        rig.handle().snapshot().next_restart,
        Some("2026-11-11T13:00:00Z".parse().unwrap())
    );

    run_for(3605).await;
    assert_eq!(
        rig.typed(first),
        [
            "asay Server restart in 5 minutes.",
            "asay Server restart in 1 minute.",
            "asay Server restart in 10 seconds.",
            "asay Restarting now.",
            "quit"
        ]
    );
    assert_eq!((rig.launches(), rig.state()), (2, ServerState::Running));
    assert_eq!(
        rig.handle().snapshot().next_restart,
        Some("2026-11-11T14:00:01Z".parse().unwrap())
    );
}

#[tokio::test(start_paused = true)]
async fn adopts_a_server_started_before_a_restart() {
    let mut rig = Rig::new();
    let request = LaunchRequest::with_start_script(
        rig.dir.path().to_path_buf(),
        ExeKind::SabreSquadron,
        "Test",
    );
    let record = rig.host.launch(&request).unwrap().record().clone();
    let backend = rig.backend();
    rig.supervisor
        .add(rig.spec(), backend, Some(record.clone()))
        .unwrap();
    settle().await;
    assert_eq!(rig.launches(), 1, "no second process");
    let snapshot = rig.handle().snapshot();
    assert_eq!(
        (snapshot.state, snapshot.pid),
        (ServerState::Running, Some(record.pid))
    );
    assert!(
        rig.events()
            .iter()
            .any(|e| matches!(e, EventKind::Warning { message } if message.contains("took over")))
    );
}

#[tokio::test(start_paused = true)]
async fn co_op_for_more_than_six_lifts_the_limit_at_launch() {
    let mut rig = Rig::new();
    let mut spec = rig.spec();
    spec.profile.style = Style::Cooperative;
    spec.profile.max_clients = 32;
    rig.add(spec.clone()).await;
    assert_eq!(rig.state(), ServerState::Running);
    assert!(
        rig.host
            .server(rig.last_pid())
            .unwrap()
            .request
            .lift_coop_limit
    );
    assert!(
        rig.events()
            .contains(&EventKind::CoopLimitLifted { players: 32 })
    );

    // Six or fewer: the server's own limit is left alone.
    let mut rig = Rig::new();
    let mut small = rig.spec();
    small.profile.style = Style::Cooperative;
    small.profile.max_clients = 6;
    rig.add(small.clone()).await;
    assert!(
        !rig.host
            .server(rig.last_pid())
            .unwrap()
            .request
            .lift_coop_limit
    );

    // Raised live above six on a process without the lift: waits for a restart.
    let mut raised = small.clone();
    raised.profile.max_clients = 24;
    rig.send(Command::UpdateSpec(Box::new(raised)));
    run_for(1).await;
    assert!(
        rig.handle()
            .snapshot()
            .restart_required
            .contains(&ProfileField::MaxClients)
    );

    // A build without the patch: started anyway, with a warning.
    let mut rig = Rig::new();
    rig.host.refuse_coop_lift("unrecognised server build");
    rig.add(spec).await;
    assert_eq!(rig.state(), ServerState::Running);
    assert!(rig.events().iter().any(|e| matches!(e,
        EventKind::Warning { message } if message.contains("co-op stays limited to 6 players: unrecognised"))));
}

#[tokio::test(start_paused = true)]
async fn skip_cdkey_check_patches_the_server_at_launch() {
    let mut rig = Rig::new();
    let mut spec = rig.spec();
    spec.profile.skip_cdkey_check = true;
    rig.add(spec.clone()).await;
    assert_eq!(rig.state(), ServerState::Running);
    assert!(
        rig.host
            .server(rig.last_pid())
            .unwrap()
            .request
            .skip_cdkey_check
    );
    assert!(rig.events().contains(&EventKind::CdKeyCheckSkipped));

    // Off: the server keeps checking keys, and the launch does not ask for the patch.
    let mut rig = Rig::new();
    rig.add(rig.spec()).await;
    assert!(
        !rig.host
            .server(rig.last_pid())
            .unwrap()
            .request
            .skip_cdkey_check
    );
    assert!(!rig.events().contains(&EventKind::CdKeyCheckSkipped));

    // Turned on live on a running process without the patch: waits for a restart.
    let mut on = rig.spec();
    on.profile.skip_cdkey_check = true;
    rig.send(Command::UpdateSpec(Box::new(on)));
    run_for(1).await;
    assert!(
        rig.handle()
            .snapshot()
            .restart_required
            .contains(&ProfileField::SkipCdKeyCheck)
    );

    // A build without the patch: started anyway, with a warning.
    let mut rig = Rig::new();
    rig.host.refuse_cdkey_skip("unrecognised server build");
    rig.add(spec).await;
    assert_eq!(rig.state(), ServerState::Running);
    assert!(rig.events().iter().any(|e| matches!(e,
        EventKind::Warning { message } if message.contains("the CD-key check stays in force: unrecognised"))));
}

#[tokio::test(start_paused = true)]
async fn a_server_set_to_stop_is_stopped_when_taken_over() {
    let mut rig = Rig::new();
    let request = LaunchRequest::with_start_script(
        rig.dir.path().to_path_buf(),
        ExeKind::SabreSquadron,
        "Test",
    );
    let record = rig.host.launch(&request).unwrap().record().clone();
    let mut spec = rig.spec();
    spec.desired = DesiredState::Stopped;
    let backend = rig.backend();
    rig.supervisor
        .add(spec, backend, Some(record.clone()))
        .unwrap();
    run_for(2).await;
    assert_eq!(rig.state(), ServerState::Stopped);
    assert_eq!(rig.typed(record.pid), ["quit"], "stopped gracefully");
    assert_eq!(rig.launches(), 1, "not started again");
}

#[tokio::test(start_paused = true)]
async fn stored_configuration_changes_are_applied() {
    let mut rig = Rig::new();
    let mut spec = rig.spec();
    spec.desired = DesiredState::Stopped;
    rig.add(spec.clone()).await;
    assert_eq!((rig.launches(), rig.state()), (0, ServerState::Stopped));

    // Desired state from the store starts the server.
    spec.desired = DesiredState::Running;
    rig.send(Command::UpdateSpec(Box::new(spec.clone())));
    run_for(1).await;
    assert_eq!((rig.launches(), rig.state()), (1, ServerState::Running));
    let pid = rig.last_pid();

    // A profile edit is applied live; a port change waits for the next start.
    spec.profile.max_clients = 12;
    spec.port = GamePort::new(12001).unwrap();
    spec.name = "Renamed".into();
    rig.send(Command::UpdateSpec(Box::new(spec.clone())));
    run_for(1).await;
    assert_eq!(rig.typed(pid), ["maxclients 12"]);
    let snapshot = rig.handle().snapshot();
    assert!(snapshot.settings_need_restart);
    assert_eq!(snapshot.name, "Renamed");

    spec.desired = DesiredState::Stopped;
    rig.send(Command::UpdateSpec(Box::new(spec.clone())));
    run_for(1).await;
    assert_eq!(rig.state(), ServerState::Stopped);
    assert_eq!(rig.typed(pid).last().unwrap(), "quit");

    spec.desired = DesiredState::Running;
    rig.send(Command::UpdateSpec(Box::new(spec)));
    run_for(1).await;
    assert_eq!((rig.launches(), rig.state()), (2, ServerState::Running));
    assert!(!rig.handle().snapshot().settings_need_restart);
}

#[tokio::test(start_paused = true)]
async fn kicks_by_slot_need_a_player_in_that_slot() {
    let mut rig = Rig::new();
    rig.add(rig.spec()).await;
    let pid = rig.last_pid();
    run_for(3).await;
    // The table is read but slot 9 is empty: the server would read past its records.
    rig.send(Command::Kick(9));
    settle().await;
    let refused = |rig: &mut Rig, text: &str| {
        rig.events()
            .iter()
            .any(|e| matches!(e, EventKind::Warning { message } if message.contains(text)))
    };
    assert!(refused(&mut rig, "no player in slot 9"));

    // Without a player table nothing says which slots exist.
    rig.host.update(pid, |s| {
        s.players = PlayerTable::Unavailable("unrecognised server build".into())
    });
    run_for(3).await;
    rig.send(Command::Kick(0));
    settle().await;
    assert!(refused(&mut rig, "needs the player table"));
    assert!(
        !rig.typed(pid).iter().any(|l| l.starts_with("kickplayer")),
        "{:?}",
        rig.typed(pid)
    );
}

#[tokio::test(start_paused = true)]
async fn admin_commands_reach_the_console() {
    let mut rig = Rig::new();
    rig.add(rig.spec()).await;
    let pid = rig.last_pid();
    rig.host.update(pid, |s| {
        s.players = PlayerTable::Slots(vec![slot(4, "Delta", [192, 0, 2, 4])])
    });
    run_for(3).await;
    rig.send(Command::NextMap);
    rig.send(Command::Kick(4));
    rig.send(Command::Chat("Hello from the admins".into()));
    rig.send(Command::Console(
        hd2sm_core::console::vet_admin_line("maxping 300", |k| k.allowed_in_admin_console())
            .unwrap(),
    ));
    run_for(1).await;
    assert_eq!(
        rig.typed(pid),
        [
            "nextmap",
            "kickplayer 4",
            "asay Hello from the admins",
            "maxping 300"
        ]
    );

    rig.send(Command::Stop);
    run_for(1).await;
    rig.send(Command::NextMap);
    settle().await;
    assert!(
        rig.events().iter().any(
            |e| matches!(e, EventKind::Warning { message } if message.contains("not running"))
        )
    );
}

#[tokio::test(start_paused = true)]
async fn a_status_asked_now_comes_from_the_server() {
    let mut rig = Rig::new();
    rig.add(rig.spec()).await;
    run_for(3).await;
    rig.world.set(|w| {
        w.map = "Brest".into();
        w.players = vec!["Alpha".into(), "Bravo".into()];
    });
    let (reply, answer) = hd2sm_supervisor::Reply::new();
    rig.send(Command::QueryStatus(reply));
    let status = answer
        .await
        .unwrap()
        .expect("a running server answers")
        .status;
    assert_eq!((status.map.as_str(), status.num_players), ("Brest", 2));

    rig.send(Command::Stop);
    run_for(30).await;
    let (reply, answer) = hd2sm_supervisor::Reply::new();
    rig.send(Command::QueryStatus(reply));
    assert!(
        answer.await.unwrap().is_none(),
        "a stopped server answers nothing"
    );
}

fn when_empty(rig: &Rig, wait_minutes: u64) -> Command {
    Command::PlanRestart(PlannedRestart {
        at: rig.clock.now(),
        wait_for_empty: Some(Duration::from_secs(wait_minutes * 60)),
        announce: true,
        reason: RestartReason::Requested,
    })
}

#[tokio::test(start_paused = true)]
async fn a_restart_when_empty_waits_for_the_players_to_leave() {
    let mut rig = Rig::new();
    rig.world.set(|w| w.players = vec!["Alpha".into()]);
    rig.add(rig.spec()).await;
    let first = rig.last_pid();
    let asked = rig.clock.now();
    rig.send(when_empty(&rig, 10));
    run_for(4).await;
    let pending = rig.handle().snapshot().pending_restart.expect("pending");
    assert_eq!(pending.at, asked);
    assert_eq!(pending.deadline, asked + SignedDuration::from_mins(10));
    assert!(!pending.scheduled && !pending.announced);
    let events = rig.events();
    assert!(events.iter().any(|e| matches!(
        e,
        EventKind::RestartPlanned {
            reason: RestartReason::Requested,
            ..
        }
    )));
    assert!(
        events
            .iter()
            .any(|e| matches!(e, EventKind::RestartWaiting { players: 1, .. })),
        "{events:?}"
    );
    run_for(120).await;
    assert_eq!(rig.launches(), 1, "still playing");
    rig.world.set(|w| w.players.clear());
    run_for(6).await;
    assert_eq!(rig.typed(first), ["quit"], "no warning was due yet");
    run_for(10).await;
    assert_eq!((rig.launches(), rig.state()), (2, ServerState::Running));
    assert_eq!(rig.handle().snapshot().pending_restart, None);
    assert!(rig.events().iter().any(|e| matches!(
        e,
        EventKind::Restarting {
            reason: RestartReason::Requested,
            ..
        }
    )));
}

#[tokio::test(start_paused = true)]
async fn a_restart_when_empty_counts_down_to_its_limit() {
    let mut rig = Rig::new();
    rig.world.set(|w| w.players = vec!["Alpha".into()]);
    rig.add(rig.spec()).await;
    let first = rig.last_pid();
    rig.send(when_empty(&rig, 6));
    run_for(6 * 60 + 5).await;
    assert_eq!(
        rig.typed(first),
        [
            "asay Server restart in 5 minutes.",
            "asay Server restart in 1 minute.",
            "asay Server restart in 10 seconds.",
            "asay Restarting now.",
            "quit"
        ]
    );
    run_for(10).await;
    assert_eq!((rig.launches(), rig.state()), (2, ServerState::Running));
}

#[tokio::test(start_paused = true)]
async fn a_pending_restart_can_be_called_off() {
    let mut rig = Rig::new();
    rig.world.set(|w| w.players = vec!["Alpha".into()]);
    rig.add(rig.spec()).await;
    let first = rig.last_pid();
    rig.send(when_empty(&rig, 5));
    run_for(4).await;
    assert_eq!(rig.typed(first), ["asay Server restart in 5 minutes."]);
    assert!(rig.handle().snapshot().pending_restart.unwrap().announced);
    rig.events();
    rig.send(Command::CancelRestart);
    settle().await;
    assert_eq!(
        rig.typed(first),
        [
            "asay Server restart in 5 minutes.",
            "asay Restart cancelled."
        ]
    );
    assert_eq!(rig.handle().snapshot().pending_restart, None);
    assert!(rig.events().iter().any(|e| matches!(
        e,
        EventKind::RestartCancelled {
            reason: RestartReason::Requested,
            ..
        }
    )));
    run_for(600).await;
    assert_eq!(rig.launches(), 1, "not restarted");

    // Nothing left to call off.
    rig.send(Command::CancelRestart);
    settle().await;
    assert!(rig.events().iter().any(
        |e| matches!(e, EventKind::Warning { message } if message == "no restart is pending")
    ));
}

#[tokio::test(start_paused = true)]
async fn calling_off_a_scheduled_restart_skips_that_one() {
    let mut rig = Rig::new();
    let mut spec = rig.spec();
    spec.schedules = vec![RestartSchedule {
        rule: ScheduleRule::Daily {
            at: jiff::civil::time(13, 0, 0, 0),
            days: hd2sm_core::schedule::Weekdays::EVERY_DAY,
        },
        wait_for_empty_minutes: None,
        announce: true,
    }];
    rig.add(spec).await;
    assert_eq!(
        rig.handle().snapshot().next_restart,
        Some("2026-11-11T13:00:00Z".parse().unwrap())
    );
    rig.send(Command::CancelRestart);
    settle().await;
    assert_eq!(
        rig.handle().snapshot().next_restart,
        Some("2026-11-12T13:00:00Z".parse().unwrap()),
        "the next day's"
    );
    run_for(3700).await;
    assert_eq!(rig.launches(), 1);

    // A restart asked for is not dropped when the schedules change.
    rig.world.set(|w| w.players = vec!["Alpha".into()]);
    run_for(4).await;
    rig.send(when_empty(&rig, 30));
    settle().await;
    rig.send(Command::SetSchedules(Vec::new()));
    settle().await;
    assert!(rig.handle().snapshot().pending_restart.is_some());
}

#[tokio::test(start_paused = true)]
async fn a_restart_for_later_waits_for_its_time() {
    let mut rig = Rig::new();
    rig.add(rig.spec()).await;
    rig.send(Command::PlanRestart(PlannedRestart {
        at: rig.clock.now() + SignedDuration::from_secs(30),
        wait_for_empty: None,
        announce: true,
        reason: RestartReason::Scheduled,
    }));
    run_for(20).await;
    assert_eq!(
        rig.launches(),
        1,
        "not before its time, even with nobody on"
    );
    run_for(15).await;
    assert_eq!(rig.launches(), 2);

    // Only for a server running a game.
    rig.send(Command::Stop);
    run_for(10).await;
    rig.events();
    rig.send(when_empty(&rig, 5));
    settle().await;
    assert_eq!(rig.handle().snapshot().pending_restart, None);
    assert!(
        rig.events()
            .iter()
            .any(|e| matches!(e, EventKind::Warning { .. }))
    );
}

fn maintenance_for(rig: &Rig, minutes: i64) -> hd2sm_core::schedule::Maintenance {
    hd2sm_core::schedule::Maintenance {
        windows: Vec::new(),
        until: Some(rig.clock.now() + SignedDuration::from_mins(minutes)),
    }
}

#[tokio::test(start_paused = true)]
async fn a_crash_during_maintenance_waits_for_its_end() {
    let mut rig = Rig::new();
    let mut spec = rig.spec();
    let until = rig.clock.now() + SignedDuration::from_mins(10);
    spec.maintenance = maintenance_for(&rig, 10);
    rig.add(spec).await;
    run_for(5).await;
    assert_eq!(rig.handle().snapshot().maintenance_until, Some(until));
    assert!(
        rig.events()
            .iter()
            .any(|e| matches!(e, EventKind::MaintenanceStarted { until: u } if *u == until))
    );
    rig.crash(3);
    run_for(120).await;
    assert_eq!(
        (rig.launches(), rig.state()),
        (1, ServerState::Crashed),
        "not restarted during maintenance"
    );
    run_for(8 * 60).await;
    let events = rig.events();
    assert!(events.contains(&EventKind::MaintenanceEnded), "{events:?}");
    assert_eq!((rig.launches(), rig.state()), (2, ServerState::Running));
    assert_eq!(rig.handle().snapshot().maintenance_until, None);

    // With the watchdog off, a crash stays a crash, maintenance or not.
    let mut rig = Rig::new();
    let mut spec = rig.spec();
    spec.policy.watchdog = false;
    spec.maintenance = maintenance_for(&rig, 2);
    rig.add(spec).await;
    run_for(5).await;
    rig.crash(3);
    run_for(300).await;
    assert_eq!((rig.launches(), rig.state()), (1, ServerState::Crashed));
}

#[tokio::test(start_paused = true)]
async fn a_hung_server_is_left_alone_until_maintenance_ends() {
    let mut rig = Rig::new();
    let mut spec = rig.spec();
    spec.maintenance = maintenance_for(&rig, 10);
    rig.add(spec).await;
    rig.world.set(|w| w.silent = true);
    run_for(300).await;
    assert_eq!(
        rig.state(),
        ServerState::Unresponsive,
        "seen, but not ended"
    );
    assert_eq!(rig.launches(), 1);
    let first = rig.last_pid();
    assert!(!rig.host.server(first).unwrap().terminated);
    run_for(310).await;
    assert!(
        rig.host.server(first).unwrap().terminated,
        "ended once the maintenance was over"
    );
    rig.world.set(|w| w.silent = false);
    run_for(20).await;
    assert_eq!((rig.launches(), rig.state()), (2, ServerState::Running));
}

#[tokio::test(start_paused = true)]
async fn scheduled_restarts_wait_for_the_end_of_maintenance() {
    let mut rig = Rig::new();
    let mut spec = rig.spec();
    spec.schedules = vec![RestartSchedule {
        rule: ScheduleRule::Daily {
            at: jiff::civil::time(12, 30, 0, 0),
            days: hd2sm_core::schedule::Weekdays::EVERY_DAY,
        },
        wait_for_empty_minutes: None,
        announce: true,
    }];
    // A weekly window: Wednesdays 12:20–12:45 (the clock starts on Wednesday 11 November, 12:00 UTC).
    spec.maintenance = hd2sm_core::schedule::Maintenance {
        windows: vec![hd2sm_core::schedule::MaintenanceWindow {
            days: hd2sm_core::schedule::Weekdays::of(&[jiff::civil::Weekday::Wednesday]),
            start: jiff::civil::time(12, 20, 0, 0),
            minutes: 25,
        }],
        until: None,
    };
    rig.add(spec).await;
    run_for(35 * 60).await;
    assert_eq!(rig.launches(), 1, "12:35: still waiting");
    assert!(rig.handle().snapshot().maintenance_until.is_some());
    run_for(12 * 60).await;
    assert_eq!(
        (rig.launches(), rig.state()),
        (2, ServerState::Running),
        "restarted after 12:45"
    );

    // One an admin asks for goes ahead, maintenance or not.
    let mut rig = Rig::new();
    let mut spec = rig.spec();
    spec.maintenance = maintenance_for(&rig, 30);
    rig.add(spec).await;
    rig.send(when_empty(&rig, 5));
    run_for(10).await;
    assert_eq!(rig.launches(), 2);
}

#[tokio::test(start_paused = true)]
async fn announcements_fill_in_the_placeholders() {
    let mut rig = Rig::new();
    rig.world.set(|w| w.players = vec!["Alpha".into()]);
    let mut spec = rig.spec();
    spec.profile.rotation = ["Alps3", "Africa1"]
        .iter()
        .map(|m| MapName::new(*m).unwrap())
        .collect();
    spec.announcements = Announcements {
        mode: AnnounceMode::Rotate,
        interval: Duration::from_secs(60),
        messages: vec!["{server}: {map}, then {next_map}. {players}/{max_players} {mpa}".into()],
        skip_when_empty: true,
        welcome: String::new(),
    };
    rig.add(spec).await;
    let pid = rig.last_pid();
    run_for(60).await;
    assert_eq!(
        rig.typed(pid),
        ["asay hd2sm test: Alps3, then Africa1. 1/32 {mpa}"],
        "filled (43 characters: one line); an unknown placeholder stays as written"
    );
    assert!(rig.events().iter().any(|e| matches!(
        e,
        EventKind::Announced { text } if text.starts_with("hd2sm test: Alps3")
    )));
}

#[tokio::test(start_paused = true)]
async fn joining_players_are_welcomed_once_in_the_game() {
    let mut rig = Rig::new();
    let mut spec = rig.spec();
    spec.announcements.welcome = "Welcome {name} to {server}!".into();
    rig.add(spec).await;
    let pid = rig.last_pid();
    let mut player = slot(2, "Bob \"The\" Builder", [198, 51, 100, 20]);
    player.in_game = false;
    let loading = player.clone();
    rig.host
        .update(pid, |s| s.players = PlayerTable::Slots(vec![loading]));
    run_for(10).await;
    assert!(rig.typed(pid).is_empty(), "not while loading");
    player.in_game = true;
    let in_game = player.clone();
    rig.host
        .update(pid, |s| s.players = PlayerTable::Slots(vec![in_game]));
    run_for(4).await;
    assert_eq!(
        rig.typed(pid),
        ["asay Welcome Bob \"The\" Builder to hd2sm test!"]
    );
    run_for(30).await;
    assert_eq!(rig.typed(pid).len(), 1, "once a visit");

    // No welcome message: nothing said.
    let mut rig = Rig::new();
    rig.add(rig.spec()).await;
    let pid = rig.last_pid();
    rig.host.update(pid, |s| {
        s.players = PlayerTable::Slots(vec![slot(2, "Ann", [198, 51, 100, 21])])
    });
    run_for(10).await;
    assert!(rig.typed(pid).is_empty());
}
