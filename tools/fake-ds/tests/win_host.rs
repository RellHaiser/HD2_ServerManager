//! Drives fake-ds through hd2sm's real Windows host layer: start with the start script, find and type
//! into the console window, read the player table from process memory, query status, sample counters,
//! adopt, detect hangs, crashes and exits.

#![cfg(windows)]

mod common;

use std::net::Ipv4Addr;

use common::{Game, Running, TIMEOUT, slots, wait_for};
use hd2sm_core::console::{ConsoleCmd, split_asay};
use hd2sm_core::host::{
    ConsoleSink, DsHost, DsProcess, ExitInfo, HostError, PlayerTable, SlotPlayer,
};
use hd2sm_core::model::ExeKind;
use hd2sm_query::ServerStatus;
use hd2sm_win::{ExeProfiles, WinHost};

#[test]
fn drives_a_server_through_the_host_interface() {
    let game = Game::new();
    let host = WinHost::new(game.profiles());
    let mut server = Running(host.launch(&game.request()).unwrap());

    let status = wait_for("the server to host", TIMEOUT, || {
        game.query().filter(ServerStatus::is_hosting)
    });
    assert_eq!(status.hostname, "Fake server");
    assert_eq!(status.map, "Alps3");
    assert_eq!(status.game_type, "objectives");
    assert!(
        game.log().contains("LINE: sessionname \"Fake server\""),
        "the start script ran"
    );

    // Hosting, nobody joined yet: the array exists with no records (as on the real server).
    assert_eq!(slots(server.players().unwrap()), []);

    let mut console = wait_for("the console window", TIMEOUT, || server.console().ok());
    console.type_raw("fake_join Alpha 192.0.2.10").unwrap();
    console.type_raw("fake_connect Bravo 198.51.100.7").unwrap();
    let players = wait_for("two players", TIMEOUT, || {
        let players = slots(server.players().unwrap());
        (players.len() == 2).then_some(players)
    });
    assert_eq!(
        players,
        [
            SlotPlayer {
                slot: 0,
                name: "Alpha".into(),
                ip: Some(Ipv4Addr::new(192, 0, 2, 10)),
                in_game: true,
            },
            SlotPlayer {
                slot: 1,
                name: "Bravo".into(),
                ip: Some(Ipv4Addr::new(198, 51, 100, 7)),
                in_game: false,
            },
        ]
    );
    assert_eq!(game.query().unwrap().num_players, 2);

    console
        .type_line(&ConsoleCmd::KickSlot(0).to_line())
        .unwrap();
    wait_for("the kick", TIMEOUT, || {
        let players = slots(server.players().unwrap());
        (players.len() == 1 && players[0].name == "Bravo").then_some(())
    });
    // Like the server, the freed record is reused and the slot numbers of the others stay put.
    console.type_raw("fake_join Charlie 192.0.2.30").unwrap();
    let players = wait_for("the rejoin", TIMEOUT, || {
        let players = slots(server.players().unwrap());
        (players.len() == 2).then_some(players)
    });
    assert_eq!(
        players
            .iter()
            .map(|p| (p.slot, p.name.as_str()))
            .collect::<Vec<_>>(),
        [(0, "Charlie"), (1, "Bravo")]
    );
    console.type_raw("fake_leave Charlie").unwrap();
    wait_for("the leave", TIMEOUT, || {
        (slots(server.players().unwrap()).len() == 1).then_some(())
    });

    let hello = split_asay("hello all").remove(0);
    console
        .type_line(&ConsoleCmd::Asay(hello).to_line())
        .unwrap();
    wait_for("the admin message", TIMEOUT, || {
        game.log().contains("ADMIN: hello all").then_some(())
    });

    console.type_line(&ConsoleCmd::NextMap.to_line()).unwrap();
    wait_for("the next map", TIMEOUT, || {
        game.query().filter(|s| s.map == "Africa1").map(|_| ())
    });

    let sample = server.sample().unwrap();
    assert!(sample.working_set_bytes > 0);
    assert!(sample.handles > 0);
    assert!(sample.threads >= 2, "window thread and query thread");
    assert_eq!(server.window_responding(), Some(true));

    let record = server.record().clone();
    assert!(
        record
            .exe_path
            .ends_with(ExeKind::SabreSquadron.exe_file_name())
    );
    let other_host = WinHost::new(game.profiles());
    let mut adopted = other_host.adopt(&record).unwrap().expect("adopted");
    assert_eq!(slots(adopted.players().unwrap()).len(), 1);
    let mut stale = record.clone();
    stale.creation_time += 1;
    assert!(
        other_host.adopt(&stale).unwrap().is_none(),
        "a reused pid is not adopted"
    );

    console.type_line(&ConsoleCmd::Quit.to_line()).unwrap();
    let exit = wait_for("the server to quit", TIMEOUT, || server.poll_exit());
    assert_eq!(exit, ExitInfo { code: Some(0) });
    assert_eq!(adopted.poll_exit(), Some(exit));
    assert!(
        other_host.adopt(&record).unwrap().is_none(),
        "exited servers are not adopted"
    );
}

#[test]
fn hangs_crashes_and_unknown_builds() {
    let game = Game::new();
    let host = WinHost::new(ExeProfiles::builtin());

    let mut missing = game.request();
    missing.exe = ExeKind::Hd2;
    assert!(matches!(host.launch(&missing), Err(HostError::NotFound(_))));

    let mut server = Running(host.launch(&game.request()).unwrap());
    wait_for("the server to host", TIMEOUT, || {
        game.query().filter(ServerStatus::is_hosting)
    });
    match server.players().unwrap() {
        PlayerTable::Unavailable(reason) => {
            assert!(reason.contains("unrecognised server build"), "{reason}")
        }
        PlayerTable::Slots(_) => panic!("an unknown build's memory must not be read"),
    }
    let mut console = wait_for("the console window", TIMEOUT, || server.console().ok());
    console.type_raw("fake_hang").unwrap();
    wait_for("the window to stop responding", TIMEOUT, || {
        (server.window_responding() == Some(false)).then_some(())
    });
    assert!(
        game.query().is_none(),
        "a hung server does not answer queries"
    );
    server.terminate().unwrap();
    let exit = wait_for("the hung server to end", TIMEOUT, || server.poll_exit());
    assert_eq!(exit.code, Some(1));
    assert_eq!(server.window_responding(), None);

    let mut server = Running(host.launch(&game.request()).unwrap());
    wait_for("the second server to host", TIMEOUT, || {
        game.query().filter(ServerStatus::is_hosting)
    });
    let mut console = wait_for("the console window", TIMEOUT, || server.console().ok());
    console.type_raw("fake_crash").unwrap();
    let exit = wait_for("the crash", TIMEOUT, || server.poll_exit());
    assert_eq!(exit.code, Some(3));
    assert!(matches!(server.console(), Err(HostError::Exited)));
}
