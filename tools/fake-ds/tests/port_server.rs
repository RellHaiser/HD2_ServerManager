//! The native backend against a real server that speaks the management protocol: the port's dedicated
//! server. Not run by default: it needs a prepared game folder.
//!
//! ```text
//! set HD2SM_PORT_GAME_DIR=<a game folder with the port's server in it as HD2DS_SabreSquadron.exe>
//! cargo test -p fake-ds --test port_server -- --ignored --nocapture
//! ```
//!
//! The folder holds the game's `.dta` archives as real files, `mpmaplist.txt`, and the port's
//! `HD2DS_Port.exe` (under the official server's name, which is the one hd2sm starts) with its
//! `LS3DRF.dll` and `rw_data.dll`. The test writes hd2sm's start script and token file into it. The
//! server is local (`domain local`), so nothing is announced to a master server.

#![cfg(windows)]

mod common;

use std::io::{BufRead, BufReader, Write};
use std::net::{Ipv4Addr, TcpStream};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use common::Watch;
use hd2sm_core::console::{MapName, SessionName};
use hd2sm_core::management::{TOKEN_FILE, error_code};
use hd2sm_core::model::{DesiredState, Domain, ExeKind, GamePort, Profile, ServerId, Style};
use hd2sm_core::script::{START_SCRIPT_FILE, build_start_script};
use hd2sm_supervisor::{
    Announcements, AutoBackend, Command, EventKind, LegacyBackend, NativeBackend, NativeConfig,
    ServerSnapshot, ServerSpec, ServerState, Supervisor, SystemClock, UdpProbe, WatchPolicy,
};
use hd2sm_win::{ExeProfiles, WinHost};
use jiff::tz::TimeZone;
use tokio::sync::watch::Receiver;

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

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "needs HD2SM_PORT_GAME_DIR: a game folder with the port's server"]
async fn manages_the_port_over_the_management_protocol() {
    let dir = PathBuf::from(
        std::env::var_os("HD2SM_PORT_GAME_DIR").expect("HD2SM_PORT_GAME_DIR is not set"),
    );
    assert!(
        dir.join(ExeKind::SabreSquadron.exe_file_name()).is_file(),
        "no server in {}",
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
    let script = build_start_script(game_port, &profile).unwrap();
    std::fs::write(dir.join(START_SCRIPT_FILE), script.file_contents()).unwrap();
    let _ = std::fs::remove_file(dir.join(TOKEN_FILE));

    let mut supervisor = Supervisor::new(
        Arc::new(WinHost::new(ExeProfiles::builtin())),
        Arc::new(SystemClock),
        TimeZone::UTC,
    );
    let mut watch = Watch::new(supervisor.events());
    let spec = ServerSpec {
        id: SERVER,
        name: "Port".into(),
        port: game_port,
        exe: ExeKind::SabreSquadron,
        game_dir: dir.clone(),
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
    };
    // As `hd2sm run` chooses: the port is no build hd2sm knows, so it is tried as a native server.
    let known = ExeProfiles::builtin();
    let backend = AutoBackend::new(
        LegacyBackend::new(UdpProbe::default()),
        NativeBackend::new(NativeConfig::local()),
        Arc::new(move |exe| known.build_of(exe)),
    );
    supervisor.add(spec, backend, None).unwrap();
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
        .seen
        .iter()
        .filter(|e| matches!(e, EventKind::Warning { .. }))
        .collect();
    assert!(warnings.is_empty(), "{warnings:?}");
}
