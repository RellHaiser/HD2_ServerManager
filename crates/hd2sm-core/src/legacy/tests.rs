//! The import plan from hand-built configurations, and both readers end to end on hand-written files
//! (`tests/fixtures/legacy`; every value invented, IPs from RFC 5737).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use super::*;
use crate::access::Side;

fn profile(name: &str) -> LegacyProfile {
    LegacyProfile {
        name: name.into(),
        domain: "Internet".into(),
        style: "Objectives".into(),
        session_name: "Test session".into(),
        max_clients: Some(24),
        maps: vec!["Alps3".into(), "Africa1".into()],
        ..LegacyProfile::default()
    }
}

fn server(name: &str, port: i64) -> LegacyServer {
    LegacyServer {
        name: name.into(),
        port: Some(port),
        profiles: vec![profile("Main")],
        current_name: "Main".into(),
        ..LegacyServer::default()
    }
}

fn config(source: Source, servers: Vec<LegacyServer>) -> LegacyConfig {
    let mut config = LegacyConfig::new(source);
    config.exe_path = Some(PathBuf::from("C:/Games/HD2/HD2DS_SabreSquadron.exe"));
    config.servers = servers;
    config
}

fn texts(plan: &ImportPlan, level: NoteLevel) -> Vec<String> {
    plan.notes
        .iter()
        .filter(|n| n.level == level)
        .map(|n| format!("{}: {}", n.place, n.text))
        .collect()
}

fn has(list: &[String], text: &str) -> bool {
    list.iter().any(|t| t.contains(text))
}

#[test]
fn slugs_are_url_names_and_unique() {
    let none = BTreeSet::new();
    assert_eq!(slug_for("Coop #1", &none), "coop-1");
    assert_eq!(slug_for("  [HD2] Objectives!! ", &none), "hd2-objectives");
    assert_eq!(slug_for("!!!", &none), "server");
    assert_eq!(slug_for(&"x".repeat(80), &none).len(), 34);
    let taken: BTreeSet<String> = ["coop-1".to_owned(), "coop-1-2".to_owned()].into();
    assert_eq!(slug_for("Coop #1", &taken), "coop-1-3");
}

#[test]
fn profiles_map_values_and_note_what_changed() {
    let mut main = profile("Main");
    main.domain = "Local".into();
    main.difficulty = "Very Hard".into();
    main.voice_chat = Some(3);
    main.coop_lives = Some(-1);
    main.friendly_fire = Some(false);
    main.password = "letmein1".into();
    main.maps.push("Bad map".into());
    main.maps.push("<teamplay>".into());
    main.auto_kick = true;
    main.clan_tag = "=XX=".into();
    main.clan_side = Side::Allied;
    let mut bad = profile("Broken");
    bad.session_name = "Quote \" inside".into();
    let mut odd = profile("Odd");
    odd.style = "Capture the flag".into();
    let mut alpha = server("Alpha", 11001);
    alpha.profiles = vec![bad, main, odd];

    let plan = plan(
        &config(Source::ServerManager, vec![alpha]),
        "config.txt",
        &BTreeSet::new(),
        &[],
    );
    let server = &plan.servers[0];
    assert_eq!(server.profiles.len(), 1);
    assert_eq!(
        server.active,
        Some(0),
        "the current profile, after the left-out one"
    );
    let p = &server.profiles[0];
    assert_eq!(p.domain, Domain::Local, "a LAN server stays one");
    assert_eq!(p.coop_difficulty, Difficulty::VeryHard);
    assert_eq!(p.voice_chat, VoiceCodec::Sc06);
    assert_eq!(p.coop_lives, -1, "no limit");
    assert!(!p.friendly_fire);
    assert_eq!(p.max_clients, 24);
    assert!(p.password.is_some());
    assert_eq!(
        p.rotation.iter().map(MapName::as_str).collect::<Vec<_>>(),
        ["Alps3", "Africa1"]
    );
    let clan = p.clan.as_ref().unwrap();
    assert_eq!((clan.tag.as_str(), clan.side), ("=XX=", Side::Allied));

    let skipped = texts(&plan, NoteLevel::Skipped);
    assert!(has(&skipped, "profile Broken: session name"), "{skipped:?}");
    assert!(has(&skipped, "profile Odd: unknown style"), "{skipped:?}");
    let warnings = texts(&plan, NoteLevel::Warning);
    for expected in [
        "domain local",
        "Bad map",
        "map list heading",
        "clan mode imported",
    ] {
        assert!(has(&warnings, expected), "{expected} in {warnings:?}");
    }
}

#[test]
fn servers_bans_announcements_and_accounts_from_servermanager() {
    let mut alpha = server("Coop #1", 11001);
    alpha.running = true;
    alpha.users = vec!["Alice".into()];
    alpha.profiles[0].ban_list = vec![
        "192.0.2.5:>Player1".into(),
        "192.0.2.5:>again".into(),
        "192.0.2.6".into(),
        "nonsense:>x".into(),
    ];
    alpha.profiles[0].messages = vec!["Map vote at 9".into()];
    let mut spare = profile("Spare");
    spare.ban_list = vec!["192.0.2.9:>Player4".into()];
    alpha.profiles.push(spare);
    let overlapping = server("Clash", 11003);
    let taken_port = server("Taken", 13002);
    let mut cfg = config(Source::ServerManager, vec![alpha, overlapping, taken_port]);
    cfg.ban_list = Switchable {
        enabled: false,
        items: vec!["203.0.113.1:>a".into(), "203.0.113.2:>b".into()],
    };
    cfg.messages = Switchable {
        enabled: true,
        items: vec!["Be nice".into()],
    };
    cfg.profile_messages = true;
    cfg.message_interval = Some(std::time::Duration::from_secs(180));
    cfg.users = vec![
        LegacyUser {
            name: "alice".into(),
            level: 2,
        },
        LegacyUser {
            name: "bob".into(),
            level: 1,
        },
    ];
    let existing: BTreeSet<String> = ["coop-1".to_owned()].into();
    let plan = plan(&cfg, "config.txt", &existing, &[(13001, 13004)]);

    assert_eq!(
        plan.servers
            .iter()
            .map(|s| s.slug.as_str())
            .collect::<Vec<_>>(),
        ["coop-1-2"]
    );
    let alpha = &plan.servers[0];
    assert_eq!(alpha.game_dir, PathBuf::from("C:/Games/HD2"));
    assert_eq!(alpha.exe, ExeKind::SabreSquadron);
    assert_eq!(alpha.desired, DesiredState::Running);
    assert_eq!(alpha.announcements.mode, AnnounceMode::Burst);
    assert_eq!(alpha.announcements.messages, ["Be nice", "Map vote at 9"]);
    assert_eq!(alpha.announcements.interval.as_secs(), 180);
    let banned: Vec<String> = alpha
        .bans
        .iter()
        .map(|b| b.ip.unwrap().to_string())
        .collect();
    assert_eq!(banned, ["192.0.2.5", "192.0.2.9"], "{banned:?}");
    assert_eq!(alpha.bans[0].reason, "Imported: Player1");
    assert!(plan.global_bans.is_empty(), "the global list was off");

    let skipped = texts(&plan, NoteLevel::Skipped);
    for expected in [
        "server Clash: ports 11003",
        "server Taken: ports 13002",
        "global ban list: 2 entries left out",
        "1 ban entries without",
        "ban entry \"nonsense:>x\"",
    ] {
        assert!(has(&skipped, expected), "{expected} in {skipped:?}");
    }
    assert!(has(
        &texts(&plan, NoteLevel::Info),
        "profile Spare: this profile's bans become the server's"
    ));

    assert_eq!(plan.users.len(), 2);
    assert_eq!(plan.users[0].roles, [(Role::ServerAdmin, 0)]);
    assert!(plan.users[1].roles.is_empty());
    assert!(has(
        &texts(&plan, NoteLevel::Info),
        "passwords are not imported"
    ));
}

#[test]
fn spectre_keeps_servers_stopped_and_leaves_out_what_it_never_used() {
    let mut alpha = server("Alpha", 11001);
    alpha.running = true;
    alpha.exe_path = Some(PathBuf::from("D:/HD2/HD2DS.exe"));
    alpha.profiles[0].ban_list = vec!["192.0.2.6".into()];
    alpha.profiles[0].whitelist = Switchable {
        enabled: true,
        items: vec!["198.51.100.4:>Friend".into(), "Player2".into()],
    };
    alpha.profiles[0].auto_kick = true;
    alpha.profiles[0].clan_tag = "=XX=".into();
    alpha.profiles[0].messages = vec!["never sent".into()];
    let mut cfg = config(Source::Spectre, vec![alpha]);
    cfg.exe_path = None;
    cfg.users = vec![LegacyUser {
        name: "Admin".into(),
        level: 2,
    }];
    let plan = plan(&cfg, "hd2_server_config.json", &BTreeSet::new(), &[]);
    let alpha = &plan.servers[0];
    assert_eq!(alpha.desired, DesiredState::Stopped);
    assert_eq!(alpha.exe, ExeKind::Hd2);
    assert_eq!(alpha.bans.len(), 1, "spectre enforced bare IPs");
    assert_eq!(alpha.whitelist.len(), 1);
    assert_eq!(alpha.whitelist[0].note, "Friend");
    assert!(alpha.profiles[0].whitelist_only);
    assert_eq!(alpha.profiles[0].clan, None);
    assert!(alpha.announcements.messages.is_empty());
    assert!(plan.users.is_empty());
    let info = texts(&plan, NoteLevel::Info);
    for expected in [
        "imported stopped",
        "accounts left out",
        "clan auto-kick settings left out",
        "profile messages left out",
    ] {
        assert!(has(&info, expected), "{expected} in {info:?}");
    }
    assert!(has(
        &texts(&plan, NoteLevel::Skipped),
        "whitelist entry \"Player2\""
    ));
}

#[test]
fn the_servermanager_fixture_reads_and_plans() {
    let text = include_str!("../../tests/fixtures/legacy/servermanager_config.txt");
    let config = servermanager::parse(text).unwrap();
    assert!(config.reader_notes.is_empty(), "{:?}", config.reader_notes);
    assert_eq!(config.users.len(), 2);
    assert_eq!(config.servers.len(), 2);
    let coop = &config.servers[0];
    assert_eq!(coop.profiles.len(), 2);
    assert_eq!(coop.current(), Some(0));
    assert_eq!(coop.profiles[1].clan_side, Side::Allied);

    let plan = plan(&config, "config.txt", &BTreeSet::new(), &[]);
    assert_eq!(plan.servers.len(), 2);
    let coop = &plan.servers[0];
    assert_eq!(coop.slug, "coop-1");
    assert_eq!(coop.exe, ExeKind::Hd2);
    assert_eq!(coop.game_dir, PathBuf::from("C:\\Games\\HD2"));
    assert_eq!(coop.desired, DesiredState::Running);
    assert_eq!(coop.profiles[0].style, Style::Cooperative);
    assert_eq!(coop.profiles[0].coop_lives, 3);
    assert_eq!(coop.profiles[1].voice_chat, VoiceCodec::Sc03);
    assert_eq!(coop.profiles[1].clan.as_ref().unwrap().tag, "[TAG]");
    assert_eq!(coop.bans.len(), 1);
    assert_eq!(
        coop.announcements.messages,
        [
            "Welcome to Coop #1",
            "Play fair",
            "Coop rules: stay together"
        ]
    );
    assert_eq!(plan.global_bans.len(), 2);
    assert_eq!(plan.servers[1].desired, DesiredState::Stopped);
    assert_eq!(
        plan.users[0].roles,
        [(Role::ServerAdmin, 0), (Role::ServerAdmin, 1)]
    );
    assert_eq!(plan.users[1].roles, [(Role::ServerOperator, 1)]);
}

#[test]
fn the_spectre_fixture_reads_and_plans() {
    let text = include_str!("../../tests/fixtures/legacy/spectre_config.json");
    let config = spectre::parse(text).unwrap();
    assert_eq!(config.servers.len(), 1);
    let plan = plan(&config, "hd2_server_config.json", &BTreeSet::new(), &[]);
    let coop = &plan.servers[0];
    assert_eq!(coop.slug, "coop-1");
    assert_eq!(coop.exe, ExeKind::SabreSquadron);
    assert_eq!(coop.game_dir, PathBuf::from("C:\\Games\\HD2"));
    assert_eq!(coop.desired, DesiredState::Stopped);
    assert_eq!(
        coop.profiles
            .iter()
            .map(|p| p.name.as_str())
            .collect::<Vec<_>>(),
        ["Coop hard", "Occupation night"]
    );
    assert_eq!(coop.active, Some(0));
    assert_eq!(coop.announcements.mode, AnnounceMode::Rotate);
    assert_eq!(
        coop.announcements.messages,
        ["Welcome to Coop #1", "Play fair"]
    );
    assert_eq!(coop.announcements.interval.as_secs(), 300);
    assert_eq!(coop.bans.len(), 1);
    assert_eq!(plan.global_bans.len(), 2, "both entries, the bare IP too");
    assert_eq!(coop.whitelist.len(), 1);
    assert!(plan.users.is_empty());
}

#[test]
fn exe_paths_are_windows_paths_on_every_system() {
    let split = |text: &str| folder_and_file(Path::new(text));
    let both = |folder: &str, file: &str| (Some(PathBuf::from(folder)), Some(file.to_owned()));
    assert_eq!(
        split(r"C:\Games\HD2\HD2DS.exe"),
        both(r"C:\Games\HD2", "HD2DS.exe")
    );
    assert_eq!(split("D:/HD2/HD2DS.exe"), both("D:/HD2", "HD2DS.exe"));
    assert_eq!(split(r"C:\HD2DS.exe"), both(r"C:\", "HD2DS.exe"));
    assert_eq!(split("HD2DS.exe"), both("", "HD2DS.exe"), "no folder");
    assert_eq!(split(""), (None, None));
}
