//! The native backend without mocks: supervisor → Windows host layer → fake-ds started with `-rpc`,
//! managed over the management protocol on a real TCP connection (`docs/10-management-protocol.md`).
//! The backend is chosen as `hd2sm run` chooses it: this copy of fake-ds is no build hd2sm knows, so it
//! is tried as a native server. Nothing is typed into the window by hd2sm here; a second window handle
//! plays a joining player.

#![cfg(windows)]

mod common;

use std::io::{BufRead, BufReader, Write};
use std::net::{Ipv4Addr, TcpStream};
use std::sync::Arc;
use std::time::Duration;

use common::{Game, Watch};
use hd2sm_core::bans::{BanDraft, BanLength, BanScope, BanSource, Combine, IpRange};
use hd2sm_core::host::{DsHost, DsProcess};
use hd2sm_core::management::{TOKEN_FILE, error_code};
use hd2sm_core::model::{Actor, BanId, DesiredState, ExeKind, ServerId};
use hd2sm_supervisor::{
    Announcements, AutoBackend, Command, EventKind, LegacyBackend, NativeBackend, NativeConfig,
    ServerSpec, ServerState, Supervisor, SystemClock, UdpProbe, WatchPolicy,
};
use hd2sm_win::{ExeProfiles, WinHost};
use jiff::Timestamp;
use jiff::tz::TimeZone;

const SERVER: ServerId = ServerId(1);

/// One request on a connection of the test's own, and the answer's line.
fn raw_request(port: u16, line: &str) -> serde_json::Value {
    let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    stream.write_all(line.as_bytes()).unwrap();
    stream.write_all(b"\n").unwrap();
    let mut answer = String::new();
    BufReader::new(stream).read_line(&mut answer).unwrap();
    serde_json::from_str(&answer).unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn manages_fake_ds_over_the_management_protocol() {
    let game = Game::new();
    let mut supervisor = Supervisor::new(
        Arc::new(WinHost::new(game.profiles())),
        Arc::new(SystemClock),
        TimeZone::UTC,
    );
    let mut watch = Watch::new(supervisor.events());
    let spec = ServerSpec {
        id: SERVER,
        name: "Native".into(),
        port: game.port,
        exe: ExeKind::SabreSquadron,
        game_dir: game.dir.path().to_path_buf(),
        profile: game.profile(),
        desired: DesiredState::Running,
        policy: WatchPolicy {
            start_timeout: Duration::from_secs(15),
            ..WatchPolicy::default()
        },
        announcements: Announcements::default(),
        schedules: Vec::new(),
        appeal_hint: None,
        whitelist: Vec::new(),
        maintenance: Default::default(),
        rotation_resume: None,
    };
    // Only the official builds are known: fake-ds is not one of them.
    let known = ExeProfiles::builtin();
    let backend = AutoBackend::new(
        LegacyBackend::new(UdpProbe::default()),
        NativeBackend::new(NativeConfig::local()),
        Arc::new(move |exe| known.build_of(exe)),
    );
    supervisor.add(spec, backend, None).unwrap();
    let snapshots = supervisor.server(SERVER).unwrap().watch();
    let snapshot = || snapshots.borrow().clone();

    // It hosts, as seen through `status.get`.
    let running = watch
        .until("the server to run", |_| {
            let s = snapshot();
            (s.state == ServerState::Running).then_some(s)
        })
        .await;
    let status = running.status.unwrap();
    assert_eq!(status.hostname, "Fake server");
    assert_eq!(status.map, "Alps3");
    let port = game.port.get();
    let log = game.log();
    assert!(
        log.contains(&format!("MANAGEMENT on 127.0.0.1:{port}")),
        "{log}"
    );
    assert!(log.contains("RPC: events.subscribe"), "{log}");

    // The token hd2sm made is in the folder, and nothing gets in without it.
    let token = std::fs::read_to_string(game.dir.path().join(TOKEN_FILE)).unwrap();
    assert_eq!(token.trim().len(), 64);
    let hello = |token: &str| {
        format!(
            r#"{{"jsonrpc":"2.0","id":1,"method":"hello","params":{{"protocol":1,"token":"{token}"}}}}"#
        )
    };
    let refused = raw_request(port, &hello("ffffffffffffffffffffffffffffffff"));
    assert_eq!(refused["error"]["code"], error_code::UNAUTHORIZED);
    let unasked = raw_request(port, r#"{"jsonrpc":"2.0","id":1,"method":"status.get"}"#);
    assert_eq!(unasked["error"]["code"], error_code::HELLO_REQUIRED);
    let welcomed = raw_request(port, &hello(token.trim()));
    assert_eq!(welcomed["result"]["server"], "fake-ds");
    let capabilities = snapshot().capabilities;
    assert!(
        capabilities.structured_commands && capabilities.chat_events && capabilities.player_slots,
        "{capabilities:?}"
    );

    // A player connects and is still loading: slot, address and state come from `players.list`.
    let first = watch.until("the start record", |w| w.records().pop()).await;
    let host = WinHost::new(ExeProfiles::builtin());
    let mut side = host.adopt(&first).unwrap().expect("same process");
    let mut console = side.console().unwrap();
    console
        .type_raw("fake_connect Griefer 198.51.100.9")
        .unwrap();
    let loading = watch
        .until("the loading player", |_| {
            let slots = snapshot().slots?;
            slots.into_iter().find(|p| p.name == "Griefer")
        })
        .await;
    assert!(!loading.in_game);
    assert_eq!(loading.ip, Some(Ipv4Addr::new(198, 51, 100, 9)));

    // A ban waits while they load, then says why and kicks, by requests.
    let ban = BanDraft {
        scope: BanScope::Global,
        name: None,
        ip: Some("198.51.100.0/24".parse::<IpRange>().unwrap()),
        combine: Combine::Any,
        reason: "Griefing".into(),
        length: BanLength::Permanent,
        source: BanSource::Manual,
    }
    .into_ban(BanId(9), Actor::System, Timestamp::now())
    .unwrap();
    supervisor.set_bans(vec![ban]);
    watch
        .until("the deferral", |w| {
            w.seen
                .iter()
                .any(|e| matches!(e, EventKind::KickDeferred { name, .. } if name == "Griefer"))
                .then_some(())
        })
        .await;
    assert!(!game.log().contains("RPC: players.kick"));
    console.type_raw("fake_spawn Griefer").unwrap();
    watch
        .until("the kick", |w| {
            let kicked = w
                .seen
                .iter()
                .any(|e| matches!(e, EventKind::PlayerKicked { name, .. } if name == "Griefer"));
            let gone = snapshot().slots.is_some_and(|s| s.is_empty());
            (kicked && gone).then_some(())
        })
        .await;
    let log = game.log();
    assert!(log.contains("RPC: chat.say"), "{log}");
    assert!(log.contains("ADMIN: Griefer banned: Griefing"), "{log}");
    assert!(log.contains("RPC: players.kick"), "{log}");
    assert!(log.contains("LINE: kickplayer 0"), "{log}");

    // An admin's "next map" is a request, and the new map shows in the status.
    supervisor.send(SERVER, Command::NextMap).unwrap();
    watch
        .until("the next map", |_| {
            (snapshot().status?.map == "Africa1").then_some(())
        })
        .await;
    assert!(game.log().contains("RPC: map.next"));
    assert!(watch.seen.contains(&EventKind::ConsoleSent {
        line: "nextmap".into()
    }));

    // What players say and how rounds end reach the event log, as the server tells them.
    console.type_raw("fake_chat Visitor good game all").unwrap();
    console.type_raw("fake_round_end").unwrap();
    watch
        .until("the chat line and the round's end", |w| {
            let chat = w.seen.contains(&EventKind::Chat {
                name: "Visitor".into(),
                text: "good game all".into(),
                team_only: false,
            });
            let round = w.seen.iter().any(
                |e| matches!(e, EventKind::RoundEnded { teams } if teams.len() == 2 && teams[0].score == 2),
            );
            (chat && round).then_some(())
        })
        .await;

    // Stopping asks the server to quit; it ends by itself.
    supervisor.send(SERVER, Command::Stop).unwrap();
    watch
        .until("the server to stop", |_| {
            (snapshot().state == ServerState::Stopped).then_some(())
        })
        .await;
    assert!(game.log().contains("RPC: server.quit"));
    assert!(watch.seen.contains(&EventKind::ProcessExited {
        code: Some(0),
        expected: true
    }));
    let warned = watch
        .seen
        .iter()
        .any(|e| matches!(e, EventKind::Warning { message } if message.contains("management")));
    assert!(
        !warned,
        "never taken for an official build: {:?}",
        watch.seen
    );
}
