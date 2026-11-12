//! Replies captured from the real 2004-10-18 Sabre Squadron dedicated server (spike S8,
//! `docs/05-spikes.md`, `tools/spikes/live/capture_reply.py`). Player names in captures with players are
//! replaced by same-length placeholders.

use hd2sm_query::ServerStatus;
use hd2sm_query::protocol::parse_reply;

fn status(file: &str) -> ServerStatus {
    let path = format!("{}/tests/fixtures/{file}", env!("CARGO_MANIFEST_DIR"));
    let data = std::fs::read(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
    ServerStatus::from_reply(&parse_reply(&data).unwrap_or_else(|e| panic!("{file}: {e}")))
}

fn other<'a>(status: &'a ServerStatus, key: &str) -> Option<&'a str> {
    status
        .other
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

#[test]
fn empty_objectives_server_with_a_password() {
    let s = status("real_objectives_empty_password.bin");
    assert!(s.is_hosting());
    assert_eq!(s.hostname, "hd2sm spike");
    assert_eq!(s.version, "1.12");
    assert_eq!(s.map, "Alps3");
    assert_eq!(s.game_type, "Objectives");
    assert_eq!((s.num_players, s.max_players), (0, 4));
    assert!(s.dedicated && s.password && s.expansion);
    assert!(s.players.is_empty());
    // The game port: lets a manager check the reply comes from the server it asked (spike S5).
    assert_eq!(other(&s, "hostport"), Some("11301"));
}

#[test]
fn objectives_server_with_one_player() {
    let s = status("real_objectives_one_player.bin");
    assert_eq!((s.num_players, s.max_players), (1, 4));
    assert_eq!(s.players.len(), 1);
    let player = &s.players[0];
    // The real name ("Test Player") is masked with a same-length placeholder.
    assert_eq!(player.name, "Player1____");
    assert_eq!((player.score, player.deaths, player.team), (0, 0, 1));
    assert_eq!(s.teams.len(), 2);
    assert_eq!((s.teams[0].name.as_str(), s.teams[0].score), ("axis", 16));
    assert_eq!((s.teams[1].name.as_str(), s.teams[1].score), ("allied", 0));
}

#[test]
fn empty_coop_server_without_a_password() {
    let s = status("real_coop_empty.bin");
    assert!(s.is_hosting());
    assert_eq!(s.game_type, "Cooperative");
    assert_eq!(s.map, "Libya1");
    assert!(!s.password);
    assert_eq!(other(&s, "hostport"), Some("11305"));
}
