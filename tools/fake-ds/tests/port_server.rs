//! The native backend against a real server that speaks the management protocol: the port's dedicated
//! server, with the host of the system the test runs on. Not run by default: it needs a prepared game
//! folder.
//!
//! ```text
//! HD2SM_PORT_GAME_DIR=<a game folder with the port's server in it> \
//!     cargo test -p fake-ds --test port_server -- --ignored --nocapture
//! ```
//!
//! The folder holds the game's `.dta` archives as real files (not symbolic links), `mpmaplist.txt`, and
//! the port's server under the name hd2sm starts ([`ExeKind::exe_file_name`]): on Windows its
//! `OpenHD2DS.exe`, with `LS3DRF.dll` and `rw_data.dll`; on Linux and
//! FreeBSD `OpenHD2DS` as it is packaged, with `libls3drf.so` and `librw_data.so`. The test writes
//! hd2sm's start script and token file into it. The server is local (`domain local`), so nothing is
//! announced to a master server.

#![cfg(any(windows, unix))]

use std::io::{BufRead, BufReader, Write};
use std::net::{Ipv4Addr, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use hd2sm_core::console::{MapName, SessionName};
use hd2sm_core::host::ProcessRecord;
use hd2sm_core::management::{TOKEN_FILE, error_code};
use hd2sm_core::model::{
    DesiredState, Domain, ExeKind, GamePort, HostOption, Profile, ServerId, Style,
};
use hd2sm_core::script::{START_SCRIPT_FILE, build_start_script};
use hd2sm_supervisor::{
    Announcements, AutoBackend, Command, Event, EventKind, LegacyBackend, NativeBackend,
    NativeConfig, ServerSnapshot, ServerSpec, ServerState, Supervisor, SystemClock, UdpProbe,
    WatchPolicy,
};
use hd2sm_win::ExeProfiles;
use jiff::tz::TimeZone;
use tokio::sync::broadcast;
use tokio::sync::watch::Receiver;

#[cfg(windows)]
fn host() -> Arc<hd2sm_win::WinHost> {
    Arc::new(hd2sm_win::WinHost::new(ExeProfiles::builtin()))
}

#[cfg(unix)]
fn host() -> Arc<hd2sm_unix::UnixHost> {
    Arc::new(hd2sm_unix::UnixHost::new())
}

/// Every event seen so far.
struct Watch {
    events: broadcast::Receiver<Event>,
    seen: Vec<EventKind>,
}

impl Watch {
    fn new(events: broadcast::Receiver<Event>) -> Self {
        Self {
            events,
            seen: Vec::new(),
        }
    }

    fn drain(&mut self) {
        while let Ok(event) = self.events.try_recv() {
            self.seen.push(event.kind);
        }
    }

    fn warnings(&self) -> Vec<&EventKind> {
        self.seen
            .iter()
            .filter(|e| matches!(e, EventKind::Warning { .. }))
            .collect()
    }
}

const SERVER: ServerId = ServerId(1);
const SESSION: &str = "hd2sm port test";
const FIRST_MAP: &str = "Africa1";
const SECOND_MAP: &str = "Africa3";

fn request(port: u16, line: &str) -> serde_json::Value {
    let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    stream.write_all(line.as_bytes()).unwrap();
    stream.write_all(b"\n").unwrap();
    let mut answer = String::new();
    BufReader::new(stream).read_line(&mut answer).unwrap();
    serde_json::from_str(&answer).unwrap()
}

/// The answer to `line` on a connection that has said `hello`.
fn after_hello(port: u16, hello: &str, line: &str) -> serde_json::Value {
    let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let mut answers = BufReader::new(stream.try_clone().unwrap());
    let mut answer = String::new();
    for line in [hello, line] {
        stream.write_all(format!("{line}\n").as_bytes()).unwrap();
        answer.clear();
        answers.read_line(&mut answer).unwrap();
    }
    serde_json::from_str(&answer).unwrap()
}

/// Waits (a real server loads maps: longer than the fake's waits) for the snapshot to show something.
async fn until<T>(
    what: &str,
    watch: &mut Watch,
    snapshots: &Receiver<ServerSnapshot>,
    mut probe: impl FnMut(&ServerSnapshot) -> Option<T>,
) -> T {
    let start = Instant::now();
    loop {
        watch.drain();
        let snapshot = snapshots.borrow().clone();
        if let Some(value) = probe(&snapshot) {
            println!("{what}: after {:.1} s", start.elapsed().as_secs_f32());
            return value;
        }
        assert!(
            start.elapsed() < Duration::from_secs(120),
            "timed out waiting for {what}; state {:?}, events {:?}",
            snapshot.state,
            watch.seen
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn spec(dir: &Path, game_port: GamePort, profile: Profile) -> ServerSpec {
    ServerSpec {
        id: SERVER,
        name: "Port".into(),
        port: game_port,
        exe: ExeKind::OpenHd2,
        game_dir: dir.to_path_buf(),
        profile,
        desired: DesiredState::Running,
        policy: WatchPolicy {
            start_timeout: Duration::from_secs(90),
            ..WatchPolicy::default()
        },
        announcements: Announcements::default(),
        schedules: Vec::new(),
        appeal_hint: None,
        whitelist: Vec::new(),
        maintenance: Default::default(),
        rotation_resume: None,
    }
}

/// As `hd2sm run` chooses: the port is no build hd2sm knows, so it is tried as a native server.
fn backend<P>() -> AutoBackend<P, UdpProbe> {
    let known = ExeProfiles::builtin();
    AutoBackend::new(
        LegacyBackend::new(UdpProbe::default()),
        NativeBackend::new(NativeConfig::local()),
        Arc::new(move |exe| known.build_of(exe)),
    )
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs HD2SM_PORT_GAME_DIR: a game folder with the port's server"]
async fn manages_the_port_over_the_management_protocol() {
    let dir = PathBuf::from(
        std::env::var_os("HD2SM_PORT_GAME_DIR").expect("HD2SM_PORT_GAME_DIR is not set"),
    );
    assert!(
        dir.join(ExeKind::OpenHd2.exe_file_name()).is_file(),
        "no {} in {}",
        ExeKind::OpenHd2.exe_file_name(),
        dir.display()
    );
    let socket = std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let game_port =
        GamePort::new(socket.local_addr().unwrap().port() - GamePort::QUERY_OFFSET).unwrap();
    drop(socket);
    let mut profile = Profile::new(
        "Port",
        SessionName::new(SESSION).unwrap(),
        Style::Objectives,
        vec![
            MapName::new(FIRST_MAP).unwrap(),
            MapName::new(SECOND_MAP).unwrap(),
        ],
    );
    profile.domain = Domain::Local;
    // (Not the server's own defaults.)
    profile.simulation_fixes = HostOption::Off;
    profile.climb_vehicles = HostOption::Off;
    profile.check_tables = HostOption::Off;
    let script = build_start_script(game_port, ExeKind::OpenHd2, &profile).unwrap();
    std::fs::write(dir.join(START_SCRIPT_FILE), script.file_contents()).unwrap();
    let _ = std::fs::remove_file(dir.join(TOKEN_FILE));

    let mut supervisor = Supervisor::new(host(), Arc::new(SystemClock), TimeZone::UTC);
    let mut watch = Watch::new(supervisor.events());
    supervisor
        .add(spec(&dir, game_port, profile.clone()), backend(), None)
        .unwrap();
    let snapshots = supervisor.server(SERVER).unwrap().watch();

    // It hosts, as told by `status.get`.
    let status = until("the server to run", &mut watch, &snapshots, |s| {
        (s.state == ServerState::Running)
            .then(|| s.status.clone())
            .flatten()
    })
    .await;
    println!("status: {status:?}");
    assert_eq!(status.hostname, SESSION);
    assert_eq!(status.map, FIRST_MAP);
    assert_eq!(status.game_type, "Objectives");
    assert_eq!(status.num_players, 0);

    // hd2sm's token lets a manager in, and nothing else does.
    let port = game_port.get();
    let token = std::fs::read_to_string(dir.join(TOKEN_FILE)).unwrap();
    let hello = |token: &str| {
        format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"hello","params":{{"protocol":1,"token":"{token}"}}}}"#
        )
    };
    let welcomed = request(port, &hello(token.trim()));
    println!("hello: {welcomed}");
    assert_eq!(welcomed["result"]["protocol"], 1);
    assert_eq!(welcomed["result"]["game_port"], port);
    let refused = request(port, &hello("ffffffffffffffffffffffffffffffff"));
    assert_eq!(refused["error"]["code"], error_code::UNAUTHORIZED);

    // It took the start script's simulation fixes, and no others while it hosts.
    let shown = |setting: &str| {
        let line = format!(
            r#"{{"jsonrpc":"2.0","id":2,"method":"console.exec","params":{{"line":"{setting}"}}}}"#
        );
        let answer = after_hello(port, &hello(token.trim()), &line);
        println!("{setting}: {answer}");
        answer.to_string()
    };
    let set = |setting: &str| {
        let line = format!(
            r#"{{"jsonrpc":"2.0","id":3,"method":"settings.set","params":{{"name":"{setting}","value":1}}}}"#
        );
        let answer = after_hello(port, &hello(token.trim()), &line);
        println!("{setting} set while hosting: {answer}");
        answer
    };
    assert!(shown("simulationfixes").contains("simulationfixes  0"));
    let refused = set("simulationfixes");
    assert_eq!(refused["error"]["code"], -32012, "{refused}");
    assert!(shown("simulationfixes").contains("simulationfixes  0"));

    // Climbing onto vehicles and the check of the players' tables it takes while it hosts, too.
    for setting in ["climbvehicles", "checktables"] {
        assert!(shown(setting).contains(&format!("{setting}  0")));
        let taken = set(setting);
        assert!(taken["error"].is_null(), "{taken}");
        assert!(shown(setting).contains(&format!("{setting}  1")));
    }

    // No one is on it, and that is read from `players.list` (an empty table, not an unknown one).
    let slots = until("the players", &mut watch, &snapshots, |s| s.slots.clone()).await;
    assert!(slots.is_empty(), "{slots:?}");

    // An admin's line is said, and "next map" changes the map.
    supervisor
        .send(SERVER, Command::Chat("hd2sm says hello".into()))
        .unwrap();
    supervisor.send(SERVER, Command::NextMap).unwrap();
    until("the next map", &mut watch, &snapshots, |s| {
        (s.status.as_ref()?.map == SECOND_MAP).then_some(())
    })
    .await;
    assert_eq!(snapshots.borrow().state, ServerState::Running);
    watch.drain();
    let warnings = watch.warnings();
    assert!(warnings.is_empty(), "{warnings:?}");

    // hd2sm stops and starts again: the server runs on, and the new hd2sm takes it over and reaches it
    // with the token it left in the server's folder.
    let record: ProcessRecord = watch
        .seen
        .iter()
        .find_map(|e| match e {
            EventKind::ProcessStarted { record } => Some(record.clone()),
            _ => None,
        })
        .expect("a start");
    supervisor.detach_all().await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let mut supervisor = Supervisor::new(host(), Arc::new(SystemClock), TimeZone::UTC);
    let mut watch = Watch::new(supervisor.events());
    supervisor
        .add(
            spec(&dir, game_port, profile),
            backend(),
            Some(record.clone()),
        )
        .unwrap();
    let snapshots = supervisor.server(SERVER).unwrap().watch();
    let status = until("the server to be taken over", &mut watch, &snapshots, |s| {
        (s.state == ServerState::Running)
            .then(|| s.status.clone())
            .flatten()
    })
    .await;
    assert_eq!(status.map, SECOND_MAP, "the same server, still on its map");
    assert_eq!(snapshots.borrow().pid, Some(record.pid));
    assert!(
        !watch
            .seen
            .iter()
            .any(|e| matches!(e, EventKind::ProcessStarted { .. })),
        "not started again: {:?}",
        watch.seen
    );

    // Stopping asks the server to quit, and it ends by itself.
    supervisor.send(SERVER, Command::Stop).unwrap();
    until("the server to stop", &mut watch, &snapshots, |s| {
        (s.state == ServerState::Stopped).then_some(())
    })
    .await;
    println!("events: {:#?}", watch.seen);
    let exit = watch
        .seen
        .iter()
        .find(|e| matches!(e, EventKind::ProcessExited { .. }));
    assert!(
        matches!(exit, Some(EventKind::ProcessExited { expected: true, .. })),
        "{exit:?}"
    );
    let warnings: Vec<_> = watch
        .warnings()
        .into_iter()
        .filter(|e| {
            !matches!(e, EventKind::Warning { message } if message.starts_with("took over the running server process"))
        })
        .collect();
    assert!(warnings.is_empty(), "{warnings:?}");
}
