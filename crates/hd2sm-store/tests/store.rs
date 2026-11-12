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
        assert_eq!(store.schema_version().await.unwrap(), 3);
        store.create_server(server("alpha", 11001)).await.unwrap();
    }
    let store = Store::open(&path, sealer()).await.unwrap();
    assert_eq!(store.schema_version().await.unwrap(), 3);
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
            known: 3
        })
    ));
}

#[tokio::test]
async fn servers_validate_names_and_port_ranges() {
    let store = memory().await;
    let alpha = store.create_server(server("alpha", 11001)).await.unwrap();
    assert_eq!(alpha.settings.desired, DesiredState::Stopped);

    assert!(matches!(
        store.create_server(server("alpha", 12001)).await,
        Err(StoreError::Conflict(_))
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
