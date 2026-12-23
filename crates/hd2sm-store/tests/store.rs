use std::path::PathBuf;
use std::sync::Arc;

use hd2sm_core::bans::{
    BanDraft, BanLength, BanScope, BanSource, BanStatus, Combine, IpRange, NameMatcher, NameMode,
};
use hd2sm_core::console::{MapName, Password, SessionName};
use hd2sm_core::host::ProcessRecord;
use hd2sm_core::model::{Actor, BanId, DesiredState, GamePort, Profile, ServerId, Style, UserId};
use hd2sm_core::schedule::{RestartSchedule, ScheduleRule};
use hd2sm_core::secrets::{SealError, Sealer};
use hd2sm_store::{BanQuery, EventQuery, NewEvent, NewServer, Store, StoreError};
use jiff::{SignedDuration, Timestamp};

/// Scrambles bytes so tests can tell sealed data from clear text.
struct XorSealer(&'static str);

impl Sealer for XorSealer {
    fn scheme(&self) -> &'static str {
        self.0
    }
    fn seal(&self, plain: &[u8]) -> Result<Vec<u8>, SealError> {
        Ok(plain.iter().map(|b| b ^ 0x5A).collect())
    }
    fn open(&self, sealed: &[u8]) -> Result<Vec<u8>, SealError> {
        self.seal(sealed)
    }
}

fn sealer() -> Arc<dyn Sealer> {
    Arc::new(XorSealer("test-xor"))
}

async fn memory() -> Store {
    Store::open_in_memory(sealer()).await.unwrap()
}

fn server(slug: &str, port: u16) -> NewServer {
    NewServer::new(
        slug,
        &format!("Server {slug}"),
        GamePort::new(port).unwrap(),
        PathBuf::from(format!("C:/hd2sm/instances/{slug}/game")),
    )
}

fn profile(name: &str) -> Profile {
    Profile::new(
        name,
        SessionName::new("Test session").unwrap(),
        Style::Objectives,
        vec![MapName::new("Alps3").unwrap()],
    )
}

fn t(seconds: i64) -> Timestamp {
    "2026-11-11T12:00:00Z"
        .parse::<Timestamp>()
        .unwrap()
        .checked_add(SignedDuration::from_secs(seconds))
        .unwrap()
}

#[tokio::test]
async fn opens_migrates_and_reopens() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hd2sm.sqlite");
    {
        let store = Store::open(&path, sealer()).await.unwrap();
        assert_eq!(store.schema_version().await.unwrap(), 14);
        store.create_server(server("alpha", 11001)).await.unwrap();
    }
    let store = Store::open(&path, sealer()).await.unwrap();
    assert_eq!(store.schema_version().await.unwrap(), 14);
    assert_eq!(store.servers().await.unwrap().len(), 1);

    let future = dir.path().join("future.sqlite");
    {
        let connection = rusqlite::Connection::open(&future).unwrap();
        connection
            .pragma_update(None, "user_version", 99i64)
            .unwrap();
    }
    assert!(matches!(
        Store::open(&future, sealer()).await,
        Err(StoreError::TooNew {
            found: 99,
            known: 14
        })
    ));
}

#[tokio::test]
async fn a_database_opened_to_read_is_not_changed() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hd2sm.sqlite");
    assert!(matches!(
        Store::open_to_read(&path, sealer()).await,
        Err(StoreError::NotFound(_))
    ));
    assert!(!path.exists(), "never made");
    {
        let store = Store::open(&path, sealer()).await.unwrap();
        store.create_server(server("alpha", 11001)).await.unwrap();
    }
    let reader = Store::open_to_read(&path, sealer()).await.unwrap();
    assert_eq!(reader.servers().await.unwrap().len(), 1);
    assert!(
        reader.create_server(server("beta", 11005)).await.is_err(),
        "writes are refused"
    );
    drop(reader);
    let store = Store::open(&path, sealer()).await.unwrap();
    assert_eq!(store.servers().await.unwrap().len(), 1);

    let old = dir.path().join("old.sqlite");
    {
        let connection = rusqlite::Connection::open(&old).unwrap();
        connection
            .pragma_update(None, "user_version", 3i64)
            .unwrap();
    }
    assert!(matches!(
        Store::open_to_read(&old, sealer()).await,
        Err(StoreError::Invalid(message)) if message.contains("version 3")
    ));
}

#[tokio::test]
async fn servers_validate_names_and_port_ranges() {
    let store = memory().await;
    let alpha = store.create_server(server("alpha", 11001)).await.unwrap();
    assert_eq!(alpha.settings.desired, DesiredState::Stopped);

    assert!(matches!(
        store.create_server(server("alpha", 12001)).await,
        Err(StoreError::Conflict(m)) if m == "a server with this URL name already exists"
    ));
    match store.create_server(server("bravo", 11003)).await {
        Err(StoreError::Conflict(message)) => assert!(message.contains("overlap"), "{message}"),
        other => panic!("expected a port conflict, got {other:?}"),
    }
    assert!(matches!(
        store.create_server(server("Bad Slug", 13001)).await,
        Err(StoreError::Invalid(_))
    ));
    let mut bravo = server("bravo", 11005);
    bravo.name = "  A bravo server ".into();
    let bravo = store.create_server(bravo).await.unwrap();
    assert_eq!(bravo.settings.name, "A bravo server");

    let names: Vec<_> = store
        .servers()
        .await
        .unwrap()
        .into_iter()
        .map(|s| s.settings.slug)
        .collect();
    assert_eq!(names, ["bravo", "alpha"], "ordered by name");

    let mut moved = bravo.settings.clone();
    moved.port = GamePort::new(11002).unwrap();
    assert!(matches!(
        store.update_server(bravo.id, moved).await,
        Err(StoreError::Conflict(_))
    ));
    let mut renamed = alpha.settings.clone();
    renamed.name = "Alpha prime".into();
    renamed.schedules = vec![RestartSchedule {
        rule: ScheduleRule::Every { hours: 24 },
        wait_for_empty_minutes: Some(30),
        announce: true,
    }];
    renamed.policy.start_attempts = 5;
    let updated = store
        .update_server(alpha.id, renamed.clone())
        .await
        .unwrap();
    assert_eq!(updated.settings, renamed);

    store
        .set_desired(alpha.id, DesiredState::Running)
        .await
        .unwrap();
    let found = store.server_by_slug("alpha".into()).await.unwrap();
    assert_eq!(found.settings.desired, DesiredState::Running);
    assert!(matches!(
        store.server(ServerId(999)).await,
        Err(StoreError::NotFound(_))
    ));
}

#[tokio::test]
async fn passwords_are_sealed_at_rest() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hd2sm.sqlite");
    let store = Store::open(&path, sealer()).await.unwrap();
    let srv = store.create_server(server("alpha", 11001)).await.unwrap();
    let mut with_passwords = profile("Main");
    with_passwords.password = Some(Password::new("joinme").unwrap());
    with_passwords.admin_pass = Some(Password::new("bossman").unwrap());
    let record = store
        .create_profile(srv.id, with_passwords.clone())
        .await
        .unwrap();
    assert_eq!(record.profile, with_passwords);
    let open = store.create_profile(srv.id, profile("Open")).await.unwrap();

    let raw = rusqlite::Connection::open(&path).unwrap();
    let (rules, secrets, scheme): (String, Vec<u8>, String) = raw
        .query_row(
            "SELECT rules, secrets, secrets_scheme FROM profiles WHERE id = ?1",
            [record.id.0],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert!(
        !rules.contains("joinme") && !rules.contains("bossman"),
        "{rules}"
    );
    assert!(!secrets.windows(6).any(|w| w == b"joinme"));
    assert_eq!(scheme, "test-xor");
    let open_secrets: Option<Vec<u8>> = raw
        .query_row(
            "SELECT secrets FROM profiles WHERE id = ?1",
            [open.id.0],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(open_secrets, None, "nothing to seal");

    let other = Store::open(&path, Arc::new(XorSealer("other")))
        .await
        .unwrap();
    match other.profile(record.id).await {
        Err(StoreError::Corrupt(message)) => assert!(message.contains("test-xor"), "{message}"),
        other => panic!("expected a scheme mismatch, got {other:?}"),
    }
    assert_eq!(
        other.profile(open.id).await.unwrap().profile,
        profile("Open")
    );
}

#[tokio::test]
async fn the_active_profile_makes_the_server_spec() {
    let store = memory().await;
    let alpha = store.create_server(server("alpha", 11001)).await.unwrap();
    let bravo = store.create_server(server("bravo", 12001)).await.unwrap();
    assert!(matches!(
        store.server_spec(alpha.id).await,
        Err(StoreError::Invalid(_))
    ));

    let mut main = profile("Main");
    main.admin_pass = Some(Password::new("bossman").unwrap());
    let main = store.create_profile(alpha.id, main).await.unwrap();
    let coop = store
        .create_profile(alpha.id, profile("Coop"))
        .await
        .unwrap();
    let foreign = store
        .create_profile(bravo.id, profile("Main"))
        .await
        .unwrap();
    assert!(matches!(
        store.create_profile(alpha.id, profile("Main")).await,
        Err(StoreError::Conflict(_))
    ));

    store.set_active_profile(alpha.id, main.id).await.unwrap();
    assert!(matches!(
        store.set_active_profile(alpha.id, foreign.id).await,
        Err(StoreError::Invalid(_))
    ));
    let spec = store.server_spec(alpha.id).await.unwrap();
    assert_eq!(spec.id, alpha.id);
    assert_eq!(spec.port.get(), 11001);
    assert_eq!(spec.profile, main.profile, "passwords included");

    let mut changed = main.profile.clone();
    changed.rotation.push(MapName::new("Africa1").unwrap());
    store
        .update_profile(main.id, changed.clone())
        .await
        .unwrap();
    assert_eq!(store.server_spec(alpha.id).await.unwrap().profile, changed);

    assert!(matches!(
        store.delete_profile(main.id).await,
        Err(StoreError::Conflict(_))
    ));
    store.delete_profile(coop.id).await.unwrap();
    let names: Vec<_> = store
        .profiles(alpha.id)
        .await
        .unwrap()
        .into_iter()
        .map(|p| p.profile.name)
        .collect();
    assert_eq!(names, ["Main"]);
}

#[tokio::test]
async fn process_records_and_cascading_deletes() {
    let store = memory().await;
    let alpha = store.create_server(server("alpha", 11001)).await.unwrap();
    assert_eq!(store.process(alpha.id).await.unwrap(), None);
    let record = |pid| ProcessRecord {
        pid,
        creation_time: 134_074_000_000_000_000,
        exe_path: PathBuf::from("C:/hd2sm/instances/alpha/game/HD2DS_SabreSquadron.exe"),
    };
    store.save_process(alpha.id, record(100)).await.unwrap();
    store.save_process(alpha.id, record(200)).await.unwrap();
    assert_eq!(store.process(alpha.id).await.unwrap(), Some(record(200)));
    store.clear_process(alpha.id).await.unwrap();
    assert_eq!(store.process(alpha.id).await.unwrap(), None);

    store.save_process(alpha.id, record(300)).await.unwrap();
    store
        .create_profile(alpha.id, profile("Main"))
        .await
        .unwrap();
    store
        .append_events(vec![NewEvent {
            server: Some(alpha.id),
            at: t(0),
            kind: "state_changed".into(),
            data: serde_json::json!({"to": "running"}),
        }])
        .await
        .unwrap();
    store.delete_server(alpha.id).await.unwrap();
    assert_eq!(store.process(alpha.id).await.unwrap(), None);
    assert!(store.profiles(alpha.id).await.unwrap().is_empty());
    assert!(
        store
            .events(EventQuery::default())
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn events_page_newest_first_and_purge_by_age() {
    let store = memory().await;
    let alpha = store.create_server(server("alpha", 11001)).await.unwrap();
    let bravo = store.create_server(server("bravo", 12001)).await.unwrap();
    let event = |server: Option<ServerId>, second: i64| NewEvent {
        server,
        at: t(second),
        kind: "player_joined".into(),
        data: serde_json::json!({ "second": second }),
    };
    let mut events: Vec<_> = (0..5).map(|s| event(Some(alpha.id), s)).collect();
    events.extend([
        event(Some(bravo.id), 10),
        event(Some(bravo.id), 11),
        event(None, 20),
    ]);
    store.append_events(events).await.unwrap();

    let page = store
        .events(EventQuery {
            server: Some(alpha.id),
            limit: 3,
            ..EventQuery::default()
        })
        .await
        .unwrap();
    let seconds: Vec<_> = page
        .iter()
        .map(|e| e.data["second"].as_i64().unwrap())
        .collect();
    assert_eq!(seconds, [4, 3, 2]);
    assert!(
        page.iter()
            .all(|e| e.server == Some(alpha.id) && e.kind == "player_joined")
    );
    let next = store
        .events(EventQuery {
            server: Some(alpha.id),
            before_id: Some(page.last().unwrap().id),
            limit: 3,
        })
        .await
        .unwrap();
    let seconds: Vec<_> = next
        .iter()
        .map(|e| e.data["second"].as_i64().unwrap())
        .collect();
    assert_eq!(seconds, [1, 0]);

    let all = store.events(EventQuery::default()).await.unwrap();
    assert_eq!(all.len(), 8);
    assert_eq!(all[0].server, None);
    assert_eq!(all[0].at, t(20));

    assert_eq!(store.purge_events_before(t(3)).await.unwrap(), 3);
    assert_eq!(store.events(EventQuery::default()).await.unwrap().len(), 5);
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

#[tokio::test]
async fn bans_by_status_scope_and_search() {
    let store = memory().await;
    let alpha = store.create_server(server("alpha", 11001)).await.unwrap();
    let admin = Actor::User(UserId(1));

    let ip_ban = store
        .create_ban(
            BanDraft {
                ip: Some("198.51.100.0/24".parse::<IpRange>().unwrap()),
                ..draft()
            },
            admin,
            t(0),
        )
        .await
        .unwrap();
    let name_ban = store
        .create_ban(
            BanDraft {
                scope: BanScope::Server(alpha.id),
                name: Some(NameMatcher::new(NameMode::Exact, "Griefer").unwrap()),
                reason: "Team killing".into(),
                length: BanLength::For(SignedDuration::from_hours(1)),
                ..draft()
            },
            admin,
            t(0),
        )
        .await
        .unwrap();
    let short = store
        .create_ban(
            BanDraft {
                ip: Some("10.0.0.0/8".parse::<IpRange>().unwrap()),
                reason: "100% spam_bot".into(),
                length: BanLength::For(SignedDuration::from_mins(1)),
                ..draft()
            },
            admin,
            t(0),
        )
        .await
        .unwrap();
    let mut revoked = store
        .create_ban(
            BanDraft {
                name: Some(NameMatcher::new(NameMode::Exact, "Old").unwrap()),
                ..draft()
            },
            admin,
            t(0),
        )
        .await
        .unwrap();
    revoked.revoke(admin, t(5), "appeal accepted").unwrap();
    store.save_ban(revoked.clone()).await.unwrap();
    assert_eq!(
        [ip_ban.id, name_ban.id, short.id, revoked.id],
        [BanId(1), BanId(2), BanId(3), BanId(4)]
    );

    let ids =
        |bans: Vec<hd2sm_core::bans::Ban>| bans.into_iter().map(|b| b.id.0).collect::<Vec<_>>();
    assert_eq!(ids(store.bans_in_force(t(30)).await.unwrap()), [1, 2, 3]);
    assert_eq!(ids(store.bans_in_force(t(120)).await.unwrap()), [1, 2]);

    let query = |status, scope, search: Option<&str>| BanQuery {
        status,
        scope,
        search: search.map(str::to_owned),
        ends_by: None,
        limit: 0,
    };
    let found = |records: Vec<hd2sm_store::BanRecord>| {
        records.into_iter().map(|r| r.ban.id.0).collect::<Vec<_>>()
    };
    let now = t(120);
    assert_eq!(
        found(
            store
                .bans(query(Some(BanStatus::Active), None, None), now)
                .await
                .unwrap()
        ),
        [2, 1]
    );
    assert_eq!(
        found(
            store
                .bans(query(Some(BanStatus::Expired), None, None), now)
                .await
                .unwrap()
        ),
        [3]
    );
    assert_eq!(
        found(
            store
                .bans(query(Some(BanStatus::Revoked), None, None), now)
                .await
                .unwrap()
        ),
        [4]
    );
    assert_eq!(
        found(
            store
                .bans(query(None, Some(BanScope::Server(alpha.id)), None), now)
                .await
                .unwrap()
        ),
        [2]
    );
    assert_eq!(
        found(
            store
                .bans(query(None, Some(BanScope::Global), None), now)
                .await
                .unwrap()
        ),
        [4, 3, 1]
    );
    // Search covers the name, the IP and the reason ("Griefing" is the reason of 1 and 4).
    assert_eq!(
        found(
            store
                .bans(query(None, None, Some("GRIEFER")), now)
                .await
                .unwrap()
        ),
        [2]
    );
    assert_eq!(
        found(
            store
                .bans(query(None, None, Some("grief")), now)
                .await
                .unwrap()
        ),
        [4, 2, 1]
    );
    assert_eq!(
        found(
            store
                .bans(query(None, None, Some("team kill")), now)
                .await
                .unwrap()
        ),
        [2]
    );
    assert_eq!(
        found(
            store
                .bans(query(None, None, Some("198.51")), now)
                .await
                .unwrap()
        ),
        [1]
    );
    assert_eq!(
        found(
            store
                .bans(query(None, None, Some("100%")), now)
                .await
                .unwrap()
        ),
        [3]
    );
    assert_eq!(
        found(
            store
                .bans(query(None, None, Some("_bot")), now)
                .await
                .unwrap()
        ),
        [3]
    );
    assert!(
        store
            .bans(query(None, None, Some("%x%")), now)
            .await
            .unwrap()
            .is_empty()
    );

    store
        .record_ban_hit(ip_ban.id, alpha.id, t(40))
        .await
        .unwrap();
    store
        .record_ban_hit(ip_ban.id, alpha.id, t(50))
        .await
        .unwrap();
    let record = store.ban(ip_ban.id).await.unwrap();
    assert_eq!((record.hits, record.last_hit), (2, Some((t(50), alpha.id))));
    assert_eq!(record.ban, ip_ban);

    assert_eq!(store.purge_bans_ended_before(t(3600)).await.unwrap(), 2);
    assert_eq!(
        found(store.bans(BanQuery::default(), now).await.unwrap()),
        [2, 1]
    );

    assert!(matches!(
        store.create_ban(draft(), admin, t(0)).await,
        Err(StoreError::Ban(_))
    ));
    let unknown_server = BanDraft {
        scope: BanScope::Server(ServerId(999)),
        name: Some(NameMatcher::new(NameMode::Exact, "X").unwrap()),
        ..draft()
    };
    assert!(matches!(
        store.create_ban(unknown_server, admin, t(0)).await,
        Err(StoreError::Invalid(_))
    ));
}

#[tokio::test]
async fn settings_round_trip() {
    let store = memory().await;
    assert_eq!(
        store.setting::<u32>("event_retention_days").await.unwrap(),
        None
    );
    store
        .set_setting("event_retention_days", &30u32)
        .await
        .unwrap();
    store
        .set_setting("event_retention_days", &90u32)
        .await
        .unwrap();
    assert_eq!(
        store.setting::<u32>("event_retention_days").await.unwrap(),
        Some(90)
    );
    store
        .set_setting("appeal_hint", &"Appeal: example.org")
        .await
        .unwrap();
    assert_eq!(
        store
            .setting::<String>("appeal_hint")
            .await
            .unwrap()
            .as_deref(),
        Some("Appeal: example.org")
    );
}

#[tokio::test]
async fn backups_are_complete_copies() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path().join("hd2sm.sqlite"), sealer())
        .await
        .unwrap();
    let alpha = store.create_server(server("alpha", 11001)).await.unwrap();
    let mut main = profile("Main");
    main.password = Some(Password::new("joinme").unwrap());
    let main = store.create_profile(alpha.id, main).await.unwrap();

    let backup = dir.path().join("backup.sqlite");
    store.backup_to(backup.clone()).await.unwrap();
    assert!(matches!(
        store.backup_to(backup.clone()).await,
        Err(StoreError::Conflict(_))
    ));
    let copy = Store::open(&backup, sealer()).await.unwrap();
    assert_eq!(
        copy.server(alpha.id).await.unwrap().settings,
        alpha.settings
    );
    assert_eq!(copy.profile(main.id).await.unwrap().profile, main.profile);
}

#[tokio::test]
async fn metric_rollups_are_stored_queried_and_purged() {
    use std::collections::BTreeMap;

    use hd2sm_core::metrics::{Resolution, Rollup, Stat};
    use hd2sm_store::MetricRow;

    let store = memory().await;
    let row = |series: &str, resolution, start, cpu: f64| MetricRow {
        series: series.into(),
        rollup: Rollup {
            resolution,
            start,
            values: BTreeMap::from([(
                "cpu".to_owned(),
                Stat {
                    avg: cpu,
                    max: cpu * 2.0,
                },
            )]),
        },
    };
    store
        .append_metrics(vec![
            row("host", Resolution::Minute, t(0), 10.0),
            row("host", Resolution::Minute, t(60), 20.0),
            row("host", Resolution::QuarterHour, t(0), 15.0),
            row("server:1", Resolution::Minute, t(0), 99.0),
        ])
        .await
        .unwrap();
    store
        .append_metrics(vec![row("host", Resolution::Minute, t(60), 25.0)])
        .await
        .unwrap();
    let minutes = store
        .metrics(Resolution::Minute, "host".into(), t(0), t(120))
        .await
        .unwrap();
    let cpu: Vec<f64> = minutes.iter().map(|r| r.values["cpu"].avg).collect();
    assert_eq!(cpu, [10.0, 25.0], "a bucket stored again replaces the row");
    assert_eq!(minutes[1].values["cpu"].max, 50.0);
    assert_eq!(
        store
            .metrics(Resolution::Minute, "host".into(), t(60), t(61))
            .await
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        store
            .purge_metrics(Resolution::Minute, t(60))
            .await
            .unwrap(),
        2,
        "host and server:1 at 0"
    );
    let quarter = store
        .metrics(Resolution::QuarterHour, "host".into(), t(0), t(900))
        .await
        .unwrap();
    assert_eq!(quarter.len(), 1, "other resolutions are kept");
}

#[tokio::test]
async fn player_visits_open_close_and_search() {
    use hd2sm_core::access::KickRule;
    use hd2sm_store::{PlayerQuery, VisitEnd};
    use std::net::Ipv4Addr;

    let store = memory().await;
    let alpha = store
        .create_server(server("alpha", 11001))
        .await
        .unwrap()
        .id;
    let bravo = store
        .create_server(server("bravo", 12001))
        .await
        .unwrap()
        .id;
    let ip1 = Some(Ipv4Addr::new(192, 0, 2, 10));
    let ip2 = Some(Ipv4Addr::new(198, 51, 100, 7));

    let first = store
        .player_joined(alpha, "Ace  Pilot".into(), ip1, Some(0), t(0))
        .await
        .unwrap();
    let again = store
        .player_joined(alpha, "ace pilot".into(), ip1, Some(0), t(5))
        .await
        .unwrap();
    assert_eq!(first, again, "a repeated join keeps the open visit");
    store
        .player_joined(bravo, "Ace Pilot".into(), ip1, Some(3), t(10))
        .await
        .unwrap();
    store
        .player_joined(alpha, "Rook_1".into(), ip2, None, t(20))
        .await
        .unwrap();
    store
        .player_joined(alpha, "NoIp".into(), None, None, t(25))
        .await
        .unwrap();

    assert!(
        store
            .player_left(alpha, "ACE PILOT".into(), ip1, t(30))
            .await
            .unwrap()
    );
    assert!(
        !store
            .player_left(alpha, "Ace Pilot".into(), ip1, t(31))
            .await
            .unwrap(),
        "no open visit left"
    );
    // A kick marks the visit; leaving ends it as kicked.
    assert!(
        store
            .player_kicked(alpha, "Rook_1".into(), ip2, KickRule::Ban, Some(BanId(7)))
            .await
            .unwrap()
    );
    store
        .player_kicked(alpha, "Rook_1".into(), ip2, KickRule::Whitelist, None)
        .await
        .unwrap();
    store
        .player_left(alpha, "Rook_1".into(), ip2, t(40))
        .await
        .unwrap();
    // The server stops with players on it.
    assert_eq!(
        store
            .close_visits(Some(alpha), t(50), VisitEnd::ServerStopped)
            .await
            .unwrap(),
        1
    );

    let all = store.player_sessions(PlayerQuery::default()).await.unwrap();
    let summary: Vec<_> = all
        .iter()
        .map(|v| (v.name.as_str(), v.server, v.ended, v.kicked_ban))
        .collect();
    assert_eq!(
        summary,
        [
            ("NoIp", alpha, Some(VisitEnd::ServerStopped), None),
            ("Rook_1", alpha, Some(VisitEnd::Kicked), Some(BanId(7))),
            ("Ace Pilot", bravo, None, None),
            ("Ace  Pilot", alpha, Some(VisitEnd::Left), None),
        ]
    );
    assert_eq!(all[3].left_at, Some(t(30)));
    assert_eq!(all[3].slot, Some(0));

    let search = |text: &str, servers: Option<Vec<ServerId>>| {
        let store = store.clone();
        let text = text.to_owned();
        async move {
            store
                .player_sessions(PlayerQuery {
                    search: Some(text),
                    servers,
                    ..PlayerQuery::default()
                })
                .await
                .unwrap()
                .into_iter()
                .map(|v| v.name)
                .collect::<Vec<_>>()
        }
    };
    assert_eq!(search("  pilot ", None).await, ["Ace Pilot", "Ace  Pilot"]);
    assert_eq!(search("ace pilot", Some(vec![alpha])).await, ["Ace  Pilot"]);
    assert_eq!(search("rook_", None).await, ["Rook_1"]);
    assert!(search("_", None).await.contains(&"Rook_1".to_owned()));
    assert_eq!(
        search("%", None).await,
        Vec::<String>::new(),
        "LIKE wildcards are literal"
    );
    assert_eq!(search("198.51.100.7", None).await, ["Rook_1"]);
    assert_eq!(
        search("198.51.100", None).await,
        Vec::<String>::new(),
        "IPs match whole"
    );
    assert!(search("pilot", Some(vec![])).await.is_empty());

    let page = store
        .player_sessions(PlayerQuery {
            before_id: Some(all[1].id),
            limit: 1,
            ..PlayerQuery::default()
        })
        .await
        .unwrap();
    assert_eq!(page.len(), 1);
    assert_eq!(page[0].id, all[2].id);

    // hd2sm restarted: what is still open closes as unknown.
    assert_eq!(
        store
            .close_visits(None, t(60), VisitEnd::Unknown)
            .await
            .unwrap(),
        1
    );
    // Old visits go; deleting a server takes its visits with it.
    assert_eq!(store.purge_player_sessions(t(35)).await.unwrap(), 1);
    store.delete_server(bravo).await.unwrap();
    assert_eq!(
        store
            .player_sessions(PlayerQuery::default())
            .await
            .unwrap()
            .len(),
        2
    );
}

#[tokio::test]
async fn player_aliases_link_names_through_ips() {
    use std::net::Ipv4Addr;

    let store = memory().await;
    let alpha = store
        .create_server(server("alpha", 11001))
        .await
        .unwrap()
        .id;
    let bravo = store
        .create_server(server("bravo", 12001))
        .await
        .unwrap()
        .id;
    let ip1 = Some(Ipv4Addr::new(192, 0, 2, 10));
    let ip2 = Some(Ipv4Addr::new(192, 0, 2, 11));
    let ip3 = Some(Ipv4Addr::new(203, 0, 113, 5));
    let visit = |server, name: &str, ip, at| {
        let store = store.clone();
        let name = name.to_owned();
        async move {
            store
                .player_joined(server, name.clone(), ip, None, t(at))
                .await
                .unwrap();
            store
                .player_left(server, name, ip, t(at + 1))
                .await
                .unwrap();
        }
    };
    visit(alpha, "Ghost", ip1, 0).await;
    visit(alpha, "Ghost", ip1, 10).await;
    visit(alpha, "Spectre", ip1, 20).await;
    visit(bravo, "ghost", ip2, 30).await;
    visit(bravo, "Wraith", ip2, 40).await;
    visit(alpha, "Stranger", ip3, 50).await;
    visit(alpha, "NoIp", None, 60).await;

    let aliases = store.player_aliases("GHOST".into(), None).await.unwrap();
    let pairs: Vec<_> = aliases
        .iter()
        .map(|a| (a.name.as_str(), a.ip.to_string(), a.visits))
        .collect();
    assert_eq!(
        pairs,
        [
            ("Wraith", "192.0.2.11".to_owned(), 1),
            ("ghost", "192.0.2.11".to_owned(), 1),
            ("Spectre", "192.0.2.10".to_owned(), 1),
            ("Ghost", "192.0.2.10".to_owned(), 2),
        ]
    );
    assert_eq!(aliases[3].last_seen, t(10));

    let scoped = store
        .player_aliases("ghost".into(), Some(vec![alpha]))
        .await
        .unwrap();
    assert_eq!(scoped.len(), 2, "only what the given servers saw");
    assert!(
        store
            .player_aliases("NoIp".into(), None)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        store
            .player_aliases("ghost".into(), Some(vec![]))
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn ended_bans_are_noted_once_and_extending_resets_that() {
    let store = memory().await;
    let draft = || BanDraft {
        name: Some(NameMatcher::new(NameMode::Exact, "Someone").unwrap()),
        ..draft()
    };
    let timed = |minutes: i64, reason: &str| BanDraft {
        length: BanLength::For(SignedDuration::from_mins(minutes)),
        reason: reason.into(),
        ..draft()
    };
    let two = store
        .create_ban(timed(2, "Cheating"), Actor::System, t(0))
        .await
        .unwrap();
    let hour = store
        .create_ban(timed(60, "Cheating"), Actor::System, t(0))
        .await
        .unwrap();
    store
        .create_ban(
            BanDraft {
                reason: "Team killing".into(),
                ..draft()
            },
            Actor::System,
            t(0),
        )
        .await
        .unwrap();
    store
        .create_ban(
            BanDraft {
                reason: "Imported: old list".into(),
                ..draft()
            },
            Actor::System,
            t(0),
        )
        .await
        .unwrap();

    assert!(store.note_expired_bans(t(119)).await.unwrap().is_empty());
    let ended = store.note_expired_bans(t(120)).await.unwrap();
    assert_eq!(ended.iter().map(|b| b.id).collect::<Vec<_>>(), [two.id]);
    assert!(
        store.note_expired_bans(t(500)).await.unwrap().is_empty(),
        "noted once"
    );

    // Extending the ended ban makes it active again and lets its new end be noted.
    let mut again = store.ban(two.id).await.unwrap().ban;
    again.extend(SignedDuration::from_mins(10), t(600)).unwrap();
    store.save_ban(again).await.unwrap();
    assert!(store.note_expired_bans(t(1199)).await.unwrap().is_empty());
    assert_eq!(store.note_expired_bans(t(1200)).await.unwrap().len(), 1);

    // Expiring soon: active timed bans ending by then, soonest first.
    let mut later = store.ban(hour.id).await.unwrap().ban;
    later.set_expiry(Some(t(1100)), t(0)).unwrap();
    store.save_ban(later).await.unwrap();
    let expiring = store
        .bans(
            BanQuery {
                status: Some(BanStatus::Active),
                ends_by: Some(t(2000)),
                ..BanQuery::default()
            },
            t(1000),
        )
        .await
        .unwrap();
    assert_eq!(
        expiring.iter().map(|r| r.ban.id).collect::<Vec<_>>(),
        [hour.id, two.id],
        "permanent bans are never expiring"
    );

    assert_eq!(
        store.ban_reasons(10).await.unwrap(),
        ["Cheating", "Team killing"],
        "most used first, imported ones left out"
    );
}

#[tokio::test]
async fn whitelists_belong_to_their_server_and_reach_the_spec() {
    use hd2sm_core::access::WhitelistDraft;

    let store = memory().await;
    let alpha = store
        .create_server(server("alpha", 11001))
        .await
        .unwrap()
        .id;
    let bravo = store
        .create_server(server("bravo", 12001))
        .await
        .unwrap()
        .id;
    let draft = |name: &str| WhitelistDraft {
        name: Some(NameMatcher::new(NameMode::Contains, name).unwrap()),
        ip: None,
        note: "clan".into(),
    };
    let first = store
        .add_whitelist_entry(alpha, draft("[TAG]"), Actor::System, t(0))
        .await
        .unwrap();
    let second = store
        .add_whitelist_entry(alpha, draft("=XX="), Actor::System, t(1))
        .await
        .unwrap();
    assert!(second.id > first.id);
    let empty = WhitelistDraft {
        name: None,
        ip: None,
        note: String::new(),
    };
    assert!(matches!(
        store
            .add_whitelist_entry(alpha, empty, Actor::System, t(2))
            .await,
        Err(StoreError::Invalid(_))
    ));
    assert_eq!(
        store.whitelist(alpha).await.unwrap(),
        [first.clone(), second.clone()]
    );
    assert!(store.whitelist(bravo).await.unwrap().is_empty());
    assert!(
        matches!(
            store.remove_whitelist_entry(bravo, first.id).await,
            Err(StoreError::NotFound(_))
        ),
        "another server's entry"
    );

    let profile_id = store
        .create_profile(alpha, profile("Main"))
        .await
        .unwrap()
        .id;
    store.set_active_profile(alpha, profile_id).await.unwrap();
    let spec = store.server_spec(alpha).await.unwrap();
    assert_eq!(spec.whitelist.len(), 2);
    assert_eq!(
        spec.access().whitelist,
        None,
        "not enforced by this profile"
    );

    assert_eq!(
        store.remove_whitelist_entry(alpha, first.id).await.unwrap(),
        first
    );
    assert_eq!(store.whitelist(alpha).await.unwrap(), [second]);
    store.delete_server(alpha).await.unwrap();
    assert!(store.whitelist(alpha).await.unwrap().is_empty());
}

/// Older scans recorded `HD2DS.exe` off Windows too, where it cannot run, and `HD2DS_Port`, the name of
/// OpenHD2's server before.
#[tokio::test]
async fn base_installs_only_list_the_servers_this_computer_runs() {
    use hd2sm_core::instance::ExeFound;
    use hd2sm_core::model::ExeKind;

    let store = memory().await;
    let found = |kind: ExeKind| ExeFound {
        kind,
        file: kind.exe_file_name().into(),
        sha256: "ab".repeat(32),
        build: None,
    };
    let base = store
        .add_base_install(
            "Vanilla".into(),
            PathBuf::from("/srv/hd2"),
            vec![
                found(ExeKind::Hd2),
                ExeFound {
                    file: "HD2DS_Port".into(),
                    ..found(ExeKind::SabreSquadron)
                },
                found(ExeKind::SabreSquadron),
            ],
            Vec::new(),
            false,
            t(0),
        )
        .await
        .unwrap();
    let kinds: Vec<ExeKind> = base.exes.iter().map(|exe| exe.kind).collect();
    assert!(base.exes.iter().all(|exe| exe.file != "HD2DS_Port"));
    if cfg!(windows) {
        assert_eq!(kinds, [ExeKind::Hd2, ExeKind::SabreSquadron]);
    } else {
        assert_eq!(kinds, [ExeKind::SabreSquadron]);
    }
}

#[tokio::test]
async fn base_installs_keep_their_manifest() {
    use hd2sm_core::instance::{ExeFound, FileEntry};
    use hd2sm_core::model::ExeKind;

    let store = memory().await;
    let file = |path: &str, size: u64| FileEntry {
        path: path.into(),
        size,
        sha256: format!("{size:064x}"),
    };
    let exe = ExeFound {
        kind: ExeKind::SabreSquadron,
        file: ExeKind::SabreSquadron.exe_file_name().into(),
        sha256: "ab".repeat(32),
        build: Some("2004-10-18".into()),
    };
    let files = vec![
        file("HD2DS_SabreSquadron.exe", 100),
        file("maps/Alps3.dta", 50),
    ];
    let base = store
        .add_base_install(
            " Vanilla ".into(),
            PathBuf::from("D:/HD2/Vanilla"),
            vec![exe.clone()],
            files.clone(),
            true,
            t(0),
        )
        .await
        .unwrap();
    assert_eq!(base.name, "Vanilla");
    assert_eq!((base.files, base.bytes, base.protected), (2, 150, true));
    assert_eq!(store.base_files(base.id).await.unwrap(), files);
    assert_eq!(store.base_install("vanilla".into()).await.unwrap(), base);

    for (name, path, taken) in [
        (
            "VANILLA",
            "D:/HD2/Other",
            "a base install with this name already exists",
        ),
        (
            "Other",
            "d:/hd2/vanilla",
            "this folder is already registered as a base install",
        ),
    ] {
        assert!(
            matches!(
                store
                    .add_base_install(
                        name.into(),
                        PathBuf::from(path),
                        vec![],
                        vec![],
                        false,
                        t(1)
                    )
                    .await,
                Err(StoreError::Conflict(m)) if m == taken
            ),
            "{name} {path}"
        );
    }
    assert!(matches!(
        store
            .add_base_install(
                "  ".into(),
                PathBuf::from("E:/x"),
                vec![],
                vec![],
                false,
                t(1)
            )
            .await,
        Err(StoreError::Invalid(_))
    ));

    let rescanned = store
        .rescan_base_install(
            base.id,
            vec![exe],
            vec![file("HD2DS_SabreSquadron.exe", 100)],
            false,
            t(5),
        )
        .await
        .unwrap();
    assert_eq!((rescanned.files, rescanned.protected), (1, false));
    assert_eq!(rescanned.scanned_at, t(5));
    assert_eq!(rescanned.created_at, t(0));
    assert_eq!(store.base_installs().await.unwrap().len(), 1);
    store.delete_base_install(base.id).await.unwrap();
    assert!(store.base_files(base.id).await.unwrap().is_empty());
    assert!(matches!(
        store.delete_base_install(base.id).await,
        Err(StoreError::NotFound(_))
    ));
}

#[tokio::test]
async fn instances_move_their_server_and_hold_their_base() {
    use hd2sm_core::instance::FileEntry;
    use hd2sm_store::NewInstance;

    let store = memory().await;
    let alpha = store.create_server(server("alpha", 11001)).await.unwrap();
    let file = FileEntry {
        path: "HD2DS_SabreSquadron.exe".into(),
        size: 100,
        sha256: "ab".repeat(32),
    };
    let base = store
        .add_base_install(
            "Vanilla".into(),
            PathBuf::from("D:/HD2/Vanilla"),
            vec![],
            vec![file],
            true,
            t(0),
        )
        .await
        .unwrap();
    assert_eq!(store.instance(alpha.id).await.unwrap(), None);

    let build = |files: u64, linked: u64| NewInstance {
        base_id: base.id,
        mods: vec![],
        path: PathBuf::from("D:/hd2sm/instances/alpha"),
        game_dir: PathBuf::from("D:/hd2sm/instances/alpha/game"),
        files,
        bytes: 100,
        linked,
        symlinked: files - linked,
        conflicts: 0,
        replaced_base: 0,
    };
    let first = store
        .save_instance(alpha.id, build(1, 1), t(10))
        .await
        .unwrap();
    assert_eq!(first.base_name, "Vanilla");
    assert_eq!((first.files, first.linked, first.built_at), (1, 1, t(10)));
    assert_eq!(first.symlinked, 0);
    assert_eq!(
        store.server(alpha.id).await.unwrap().settings.game_dir,
        PathBuf::from("D:/hd2sm/instances/alpha/game"),
        "the server runs from its instance now"
    );

    let again = store
        .save_instance(alpha.id, build(1, 0), t(20))
        .await
        .unwrap();
    assert_eq!(
        (again.linked, again.symlinked, again.built_at),
        (0, 1, t(20)),
        "replaced"
    );
    assert_eq!(store.instances().await.unwrap(), vec![again.clone()]);
    assert_eq!(store.instance(alpha.id).await.unwrap(), Some(again));

    assert!(matches!(
        store.delete_base_install(base.id).await,
        Err(StoreError::Conflict(_))
    ));
    assert!(matches!(
        store.save_instance(ServerId(999), build(1, 1), t(30)).await,
        Err(StoreError::NotFound(_))
    ));

    store.delete_server(alpha.id).await.unwrap();
    assert!(store.instances().await.unwrap().is_empty());
    store.delete_base_install(base.id).await.unwrap();
}

#[tokio::test]
async fn mods_keep_versions_and_files() {
    use hd2sm_core::instance::FileEntry;
    use hd2sm_core::mods::{ClientPackage, ModInfo};
    use hd2sm_store::NewModVersion;

    let store = memory().await;
    let file = |path: &str, size: u64| FileEntry {
        path: path.into(),
        size,
        sha256: format!("{size:064x}"),
    };
    let info = ModInfo {
        name: " Combined Mod Pack ".into(),
        description: "Maps.".into(),
        author: "Someone".into(),
        homepage: Some("https://example.org/cmp".into()),
    };
    let version = |v: &str| NewModVersion {
        version: v.into(),
        notes: " first ".into(),
        executable: vec![],
        client: ClientPackage::Server {
            size: 10,
            sha256: "ab".repeat(32),
        },
        added_by: "admin".into(),
        files: vec![file("maps/a.dta", 7), file("mpmaplist.txt", 3)],
    };
    assert!(matches!(
        store
            .add_mod_version("cmp".into(), None, version("1.0"), t(0))
            .await,
        Err(StoreError::Invalid(_))
    ));
    let (cmp, first) = store
        .add_mod_version("cmp".into(), Some(info.clone()), version("1.0"), t(0))
        .await
        .unwrap();
    assert_eq!(cmp.info.name, "Combined Mod Pack");
    assert_eq!(
        (first.files, first.bytes, first.notes.as_str()),
        (2, 10, "first")
    );
    assert_eq!(
        store.mod_files(first.id).await.unwrap(),
        vec![file("maps/a.dta", 7), file("mpmaplist.txt", 3)]
    );
    assert!(matches!(
        store
            .add_mod_version("cmp".into(), None, version("1.0"), t(1))
            .await,
        Err(StoreError::Conflict(m)) if m == "this mod already has that version"
    ));
    for (slug, v) in [("CMP x", "2.0"), ("cmp", "2 0")] {
        assert!(matches!(
            store
                .add_mod_version(slug.into(), None, version(v), t(1))
                .await,
            Err(StoreError::Invalid(_))
        ));
    }
    let (_, second) = store
        .add_mod_version("cmp".into(), None, version("2.0"), t(5))
        .await
        .unwrap();
    let versions = store.mod_versions(cmp.id).await.unwrap();
    assert_eq!(
        versions
            .iter()
            .map(|v| v.version.as_str())
            .collect::<Vec<_>>(),
        ["2.0", "1.0"],
        "newest first"
    );
    assert_eq!(
        store.mod_version(cmp.id, "2.0".into()).await.unwrap(),
        second
    );

    let renamed = store
        .update_mod_info(
            "cmp".into(),
            ModInfo {
                name: "CMP".into(),
                ..info
            },
            t(9),
        )
        .await
        .unwrap();
    assert_eq!(
        (renamed.info.name.as_str(), renamed.updated_at),
        ("CMP", t(9))
    );
    assert_eq!(store.mods().await.unwrap(), vec![renamed.clone()]);

    store.delete_mod_version(first.id).await.unwrap();
    assert!(store.mod_files(first.id).await.unwrap().is_empty());
    assert_eq!(store.mod_versions(cmp.id).await.unwrap().len(), 1);
    store.delete_mod(cmp.id).await.unwrap();
    assert!(store.mods().await.unwrap().is_empty());
    assert!(store.mod_files(second.id).await.unwrap().is_empty());
    assert!(matches!(
        store.mod_by_slug("cmp".into()).await,
        Err(StoreError::NotFound(_))
    ));
}

#[tokio::test]
async fn plans_order_mods_and_keep_them_from_being_deleted() {
    use hd2sm_core::instance::FileEntry;
    use hd2sm_core::mods::{ClientPackage, ModInfo};
    use hd2sm_store::{NewInstance, NewModVersion};

    let store = memory().await;
    let alpha = store.create_server(server("alpha", 11001)).await.unwrap();
    let file = FileEntry {
        path: "maps/a.dta".into(),
        size: 1,
        sha256: "00".repeat(32),
    };
    let base = store
        .add_base_install(
            "Vanilla".into(),
            PathBuf::from("D:/HD2/V"),
            vec![],
            vec![file.clone()],
            true,
            t(0),
        )
        .await
        .unwrap();
    let mut versions = Vec::new();
    for (slug, version) in [("cmp", "1"), ("cmp", "2"), ("fix", "1")] {
        let (_, v) = store
            .add_mod_version(
                slug.into(),
                Some(ModInfo {
                    name: slug.to_uppercase(),
                    description: String::new(),
                    author: String::new(),
                    homepage: None,
                }),
                NewModVersion {
                    version: version.into(),
                    notes: String::new(),
                    executable: vec![],
                    client: ClientPackage::None,
                    added_by: "test".into(),
                    files: vec![file.clone()],
                },
                t(1),
            )
            .await
            .unwrap();
        versions.push(v.id);
    }
    assert_eq!(store.instance_plan(alpha.id).await.unwrap(), None);
    assert!(matches!(
        store
            .set_instance_plan(alpha.id, base.id, vec![versions[0], versions[1]], t(2))
            .await,
        Err(StoreError::Invalid(_))
    ));
    let plan = store
        .set_instance_plan(alpha.id, base.id, vec![versions[2], versions[1]], t(2))
        .await
        .unwrap();
    assert_eq!(
        plan.mods
            .iter()
            .map(|m| format!("{} {}", m.slug, m.version))
            .collect::<Vec<_>>(),
        ["fix 1", "cmp 2"],
        "in the order given"
    );
    assert_eq!(plan.base_name, "Vanilla");
    assert_eq!(
        store.mod_version_users(versions[1]).await.unwrap(),
        ["alpha"]
    );
    assert!(
        store
            .mod_version_users(versions[0])
            .await
            .unwrap()
            .is_empty()
    );
    assert!(matches!(
        store.delete_mod_version(versions[2]).await,
        Err(StoreError::Conflict(_))
    ));
    let cmp = store.mod_by_slug("cmp".into()).await.unwrap();
    assert!(matches!(
        store.delete_mod(cmp.id).await,
        Err(StoreError::Conflict(_))
    ));
    assert!(matches!(
        store.delete_base_install(base.id).await,
        Err(StoreError::Conflict(_))
    ));

    let built = store
        .save_instance(
            alpha.id,
            NewInstance {
                base_id: base.id,
                mods: vec![versions[2], versions[1]],
                path: PathBuf::from("D:/i/alpha"),
                game_dir: PathBuf::from("D:/i/alpha/game"),
                files: 1,
                bytes: 1,
                linked: 1,
                symlinked: 0,
                conflicts: 1,
                replaced_base: 1,
            },
            t(3),
        )
        .await
        .unwrap();
    assert!(built.matches(&plan));
    assert_eq!(built.conflicts, 1);
    // The plan moves on: the instance no longer matches, and still holds cmp 2.
    let plan = store
        .set_instance_plan(alpha.id, base.id, vec![versions[0]], t(4))
        .await
        .unwrap();
    assert!(!built.matches(&plan));
    assert_eq!(
        store.mod_version_users(versions[1]).await.unwrap(),
        ["alpha"]
    );
    store.delete_mod_version(versions[0]).await.unwrap_err();
    store
        .set_instance_plan(alpha.id, base.id, vec![], t(5))
        .await
        .unwrap();
    store.delete_server(alpha.id).await.unwrap();
    assert!(
        store
            .mod_version_users(versions[1])
            .await
            .unwrap()
            .is_empty()
    );
    store.delete_mod(cmp.id).await.unwrap();
}

#[tokio::test]
async fn public_settings_default_to_hidden() {
    use hd2sm_core::public::{Listing, PublicSettings};

    let store = memory().await;
    let alpha = store.create_server(server("alpha", 11001)).await.unwrap();
    let bravo = store.create_server(server("bravo", 11011)).await.unwrap();
    assert_eq!(
        store.public_settings(alpha.id).await.unwrap(),
        PublicSettings::default()
    );
    let mut settings = PublicSettings {
        listing: Listing::Listed,
        description: " Welcome ".into(),
        ..PublicSettings::default()
    };
    settings.self_service.next_map = true;
    let saved = store
        .set_public_settings(alpha.id, settings, t(1))
        .await
        .unwrap();
    assert_eq!(saved.description, "Welcome");
    assert_eq!(store.public_settings(alpha.id).await.unwrap(), saved);
    let all = store.all_public_settings().await.unwrap();
    assert_eq!(all.len(), 2);
    assert_eq!(all[1], (bravo.id, PublicSettings::default()));
    let mut bad = PublicSettings::default();
    bad.self_service.per_ip_per_hour = 0;
    assert!(matches!(
        store.set_public_settings(alpha.id, bad, t(2)).await,
        Err(StoreError::Invalid(_))
    ));
    assert!(matches!(
        store
            .set_public_settings(ServerId(99), PublicSettings::default(), t(2))
            .await,
        Err(StoreError::NotFound(_))
    ));
    store.delete_server(alpha.id).await.unwrap();
    assert_eq!(store.all_public_settings().await.unwrap().len(), 1);
}

#[tokio::test]
async fn public_actions_feed_cooldowns_and_limits() {
    use hd2sm_core::public::PublicAction;
    use hd2sm_store::Outcome;

    let store = memory().await;
    let alpha = store.create_server(server("alpha", 11001)).await.unwrap();
    let bravo = store.create_server(server("bravo", 11011)).await.unwrap();
    assert_eq!(
        store
            .last_public_action(alpha.id, PublicAction::NextMap)
            .await
            .unwrap(),
        None
    );
    for (server, action, ip, outcome, at) in [
        (alpha.id, PublicAction::NextMap, "aa", Outcome::Done, t(10)),
        (
            alpha.id,
            PublicAction::NextMap,
            "aa",
            Outcome::Refused("players"),
            t(20),
        ),
        (bravo.id, PublicAction::Restart, "aa", Outcome::Done, t(30)),
        (alpha.id, PublicAction::NextMap, "bb", Outcome::Done, t(40)),
    ] {
        store
            .record_public_action(server, action, ip.into(), outcome, String::new(), at)
            .await
            .unwrap();
    }
    assert_eq!(
        store
            .last_public_action(alpha.id, PublicAction::NextMap)
            .await
            .unwrap(),
        Some(t(40))
    );
    assert_eq!(
        store
            .last_public_action(alpha.id, PublicAction::Restart)
            .await
            .unwrap(),
        None,
        "per server and action"
    );
    assert_eq!(
        store.public_actions_by("aa".into(), t(0)).await.unwrap(),
        vec![t(10), t(30)],
        "only what was done counts, across servers"
    );
    let review = store.public_actions(alpha.id, 10).await.unwrap();
    assert_eq!(review.len(), 3);
    assert_eq!(review[1].outcome, "refused:players");
    let counts = store.public_action_counts(t(15)).await.unwrap();
    assert_eq!(
        counts,
        [
            (alpha.id, "next_map".to_owned(), "done".to_owned(), 1),
            (
                alpha.id,
                "next_map".to_owned(),
                "refused:players".to_owned(),
                1
            ),
            (bravo.id, "restart".to_owned(), "done".to_owned(), 1),
        ]
    );
    // Old rows go with the hourly purge.
    assert_eq!(store.purge_public_actions_before(t(25)).await.unwrap(), 2);
    assert_eq!(store.public_actions(alpha.id, 10).await.unwrap().len(), 1);
}

#[tokio::test]
async fn old_databases_are_read_and_copied_without_migrating() {
    let dir = tempfile::tempdir().unwrap();
    let old = dir.path().join("old.sqlite");
    assert_eq!(hd2sm_store::schema_version_of(&old).await.unwrap(), None);
    hd2sm_store::create_at_schema(&old, 11).await.unwrap();
    assert_eq!(
        hd2sm_store::schema_version_of(&old).await.unwrap(),
        Some(11)
    );
    let copy = dir.path().join("copy.sqlite");
    hd2sm_store::copy_database(&old, &copy).await.unwrap();
    assert_eq!(
        hd2sm_store::schema_version_of(&copy).await.unwrap(),
        Some(11)
    );
    assert!(
        hd2sm_store::copy_database(&old, &copy).await.is_err(),
        "never over an existing file"
    );
    assert!(
        hd2sm_store::copy_database(dir.path().join("none.sqlite"), dir.path().join("x.sqlite"))
            .await
            .is_err()
    );
    assert!(
        !dir.path().join("none.sqlite").exists(),
        "reading never creates a database"
    );
    // Opening it as a store migrates it.
    let store = Store::open(&old, sealer()).await.unwrap();
    assert_eq!(
        store.schema_version().await.unwrap(),
        hd2sm_store::SCHEMA_VERSION
    );
    let text = dir.path().join("text.sqlite");
    std::fs::write(&text, "not a database").unwrap();
    assert!(hd2sm_store::schema_version_of(&text).await.is_err());
}

#[tokio::test]
async fn maintenance_is_each_servers_with_the_installations() {
    use hd2sm_core::schedule::{Maintenance, MaintenanceWindow, Weekdays};

    let store = memory().await;
    let alpha = store.create_server(server("alpha", 11001)).await.unwrap();
    let bravo = store.create_server(server("bravo", 11011)).await.unwrap();
    assert_eq!(
        store.server_maintenance(alpha.id).await.unwrap(),
        Maintenance::default()
    );
    let window = MaintenanceWindow {
        days: Weekdays::EVERY_DAY,
        start: jiff::civil::time(4, 0, 0, 0),
        minutes: 60,
    };
    store
        .set_server_maintenance(
            alpha.id,
            Maintenance {
                windows: vec![window.clone()],
                until: None,
            },
            t(1),
        )
        .await
        .unwrap();
    store
        .set_global_maintenance(Maintenance {
            windows: Vec::new(),
            until: Some(t(5000)),
        })
        .await
        .unwrap();
    let bad = Maintenance {
        windows: vec![MaintenanceWindow {
            minutes: 0,
            ..window.clone()
        }],
        until: None,
    };
    assert!(
        store
            .set_server_maintenance(alpha.id, bad, t(2))
            .await
            .is_err()
    );
    assert!(
        store
            .set_server_maintenance(ServerId(99), Maintenance::default(), t(2))
            .await
            .is_err()
    );
    for (id, windows) in [(alpha.id, 1), (bravo.id, 0)] {
        let profile = store.create_profile(id, profile("Main")).await.unwrap().id;
        store.set_active_profile(id, profile).await.unwrap();
        let spec = store.server_spec(id).await.unwrap();
        assert_eq!(spec.maintenance.windows.len(), windows);
        assert_eq!(
            spec.maintenance.until,
            Some(t(5000)),
            "the installation's too"
        );
    }
}

#[tokio::test]
async fn old_ips_go_and_a_player_can_be_forgotten() {
    use hd2sm_store::{NewAudit, PlayerQuery};
    use std::net::Ipv4Addr;

    let store = memory().await;
    let alpha = store.create_server(server("alpha", 11001)).await.unwrap();
    let ann: Ipv4Addr = "198.51.100.10".parse().unwrap();
    let bob: Ipv4Addr = "198.51.100.11".parse().unwrap();
    let later: Ipv4Addr = "198.51.100.12".parse().unwrap();
    for (name, ip, at) in [
        ("Ann", ann, t(0)),
        ("Bob", bob, t(100)),
        ("ANN ", later, t(5000)),
    ] {
        store
            .player_joined(alpha.id, name.into(), Some(ip), Some(1), at)
            .await
            .unwrap();
        store
            .append_events(vec![NewEvent {
                server: Some(alpha.id),
                at,
                kind: "player_joined".into(),
                data: serde_json::json!({ "slot": 1, "name": name, "ip": ip }),
            }])
            .await
            .unwrap();
    }
    let visits = |store: &Store| {
        let store = store.clone();
        async move { store.player_sessions(PlayerQuery::default()).await.unwrap() }
    };

    // IPs older than t(1000) go; the visits and events stay.
    assert_eq!(store.forget_ips_before(t(1000)).await.unwrap(), (2, 2));
    let left = visits(&store).await;
    assert_eq!(left.len(), 3);
    assert_eq!(left.iter().filter(|v| v.ip.is_some()).count(), 1);
    let events = store
        .events(EventQuery {
            limit: 10,
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(
        events.iter().filter(|e| e.data.get("ip").is_some()).count(),
        1
    );
    assert!(events.iter().all(|e| e.data.get("name").is_some()));

    // Forgetting Ann by name (case and spaces aside): her visits and the events that name her.
    let gone = store.forget_player(Some("ann".into()), None).await.unwrap();
    assert_eq!((gone.visits, gone.events), (2, 2));
    let left = visits(&store).await;
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].name, "Bob");
    // By IP: nothing left for Bob's address (it went with the old IPs), so nothing changes.
    let gone = store.forget_player(None, Some(bob)).await.unwrap();
    assert_eq!((gone.visits, gone.events), (0, 0));
    assert!(store.forget_player(Some("  ".into()), None).await.is_err());

    // The audit log by age.
    for at in [t(0), t(10_000)] {
        store
            .append_audit(NewAudit::new(at, Actor::System, "test.entry"))
            .await
            .unwrap();
    }
    assert_eq!(store.purge_audit_before(t(5000)).await.unwrap(), 1);
}

#[tokio::test]
async fn only_one_server_runs_a_lan_profile() {
    let store = memory().await;
    let mut ids = Vec::new();
    for (slug, port) in [("one", 11001), ("two", 11011)] {
        ids.push(store.create_server(server(slug, port)).await.unwrap().id);
    }
    let mut lan = profile("LAN");
    lan.domain = hd2sm_core::model::Domain::Local;
    let first = store.create_profile(ids[0], lan.clone()).await.unwrap();
    store.set_active_profile(ids[0], first.id).await.unwrap();
    let second = store.create_profile(ids[1], lan.clone()).await.unwrap();
    let refused = store
        .set_active_profile(ids[1], second.id)
        .await
        .unwrap_err();
    assert!(refused.to_string().contains("one LAN server"), "{refused}");

    // An internet profile is fine, but it cannot be turned into a LAN one while it is active.
    let mut internet = lan.clone();
    internet.name = "Internet".into();
    internet.domain = hd2sm_core::model::Domain::Internet;
    let other = store
        .create_profile(ids[1], internet.clone())
        .await
        .unwrap();
    store.set_active_profile(ids[1], other.id).await.unwrap();
    let mut switched = internet.clone();
    switched.domain = hd2sm_core::model::Domain::Local;
    assert!(store.update_profile(other.id, switched).await.is_err());

    // Once the first server leaves LAN, the second may have it.
    let mut first_internet = lan.clone();
    first_internet.domain = hd2sm_core::model::Domain::Internet;
    store
        .update_profile(first.id, first_internet)
        .await
        .unwrap();
    store.set_active_profile(ids[1], second.id).await.unwrap();
}

#[tokio::test]
async fn rotation_positions_and_map_trouble() {
    use hd2sm_core::rotation::RotationPosition;

    let store = memory().await;
    let alpha = store.create_server(server("alpha", 11001)).await.unwrap();
    let main = store
        .create_profile(alpha.id, profile("Main"))
        .await
        .unwrap();
    store.set_active_profile(alpha.id, main.id).await.unwrap();
    assert_eq!(store.rotation_position(alpha.id).await.unwrap(), None);
    assert_eq!(
        store.server_spec(alpha.id).await.unwrap().rotation_resume,
        None
    );
    let position = RotationPosition {
        map: "Brest".into(),
        index: 1,
        trouble: true,
    };
    store
        .set_rotation_position(alpha.id, position.clone())
        .await
        .unwrap();
    assert_eq!(
        store.rotation_position(alpha.id).await.unwrap(),
        Some(position.clone())
    );
    assert_eq!(
        store.server_spec(alpha.id).await.unwrap().rotation_resume,
        Some(position)
    );

    let trouble = |at: i64, map: &str, cause: &str, seconds: Option<u64>| NewEvent {
        server: Some(alpha.id),
        at: t(at),
        kind: "map_trouble".into(),
        data: serde_json::json!({ "map": map, "index": 1, "cause": cause, "map_seconds": seconds, "players": 2 }),
    };
    store
        .append_events(vec![
            trouble(10, "Brest", "crashed", Some(300)),
            trouble(20, "Alps3", "unresponsive", None),
            trouble(30, "brest", "start_failed", Some(5)),
            trouble(40, "Brest", "crashed", Some(120)),
            NewEvent {
                server: Some(alpha.id),
                at: t(50),
                kind: "map_started".into(),
                data: serde_json::json!({ "map": "Brest", "index": 1 }),
            },
        ])
        .await
        .unwrap();
    let list = store.map_trouble(alpha.id, t(0)).await.unwrap();
    assert_eq!(list.len(), 2);
    assert_eq!((list[0].map.as_str(), list[0].count), ("Brest", 3));
    assert_eq!(list[0].causes["crashed"], 2);
    assert_eq!(list[0].causes["start_failed"], 1);
    assert_eq!(list[0].last_at, t(40));
    assert_eq!(list[0].last_map_seconds, Some(120));
    assert_eq!((list[1].map.as_str(), list[1].count), ("Alps3", 1));
    assert_eq!(
        store.map_trouble(alpha.id, t(25)).await.unwrap()[0].count,
        2
    );

    store.delete_server(alpha.id).await.unwrap();
    assert_eq!(store.rotation_position(alpha.id).await.unwrap(), None);
}

#[tokio::test]
async fn map_lists_are_kept_per_server() {
    let store = memory().await;
    let alpha = store.create_server(server("alpha", 11001)).await.unwrap();
    let list = |text: &str, at| hd2sm_store::ServerMapList {
        text: text.into(),
        stands_for: Some("abc".into()),
        updated_by: "op".into(),
        updated_at: t(at),
    };
    assert_eq!(store.map_list(alpha.id).await.unwrap(), None);
    for (text, at) in [("one", 1), ("two", 2)] {
        store
            .set_map_list(alpha.id, Some(list(text, at)))
            .await
            .unwrap();
        assert_eq!(
            store.map_list(alpha.id).await.unwrap(),
            Some(list(text, at))
        );
    }
    store.set_map_list(alpha.id, None).await.unwrap();
    assert_eq!(store.map_list(alpha.id).await.unwrap(), None);
    assert!(store.set_map_list(ServerId(99), None).await.is_err());
}
