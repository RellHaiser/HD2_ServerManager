//! The daemon and the API against the mock host, on tokio's paused clock.

use std::net::Ipv4Addr;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use hd2sm_core::bans::{
    BanDraft, BanLength, BanScope, BanSource, Combine, IpRange, NameMatcher, NameMode,
};
use hd2sm_core::console::{MapName, SessionName};
use hd2sm_core::host::{PlayerTable, SlotPlayer};
use hd2sm_core::model::{Actor, DesiredState, GamePort, Profile, ServerId, Style};
use hd2sm_core::secrets::PlainSealer;
use hd2sm_query::{QueryError, QueryResult, ServerStatus};
use hd2sm_store::{EventQuery, NewServer, PlayerQuery, PlayerSession, Store, VisitEnd};
use hd2sm_supervisor::{LegacyBackend, ServerState, StatusProbe, TokioClock};
use hd2sm_win::mock::{MockHost, MockProcess};
use jiff::tz::TimeZone;
use tower::ServiceExt;

use crate::api::{self, REQUEST_HEADER};
use crate::daemon::Daemon;
use hd2sm_web::Backend;

/// Hosting whenever a mock process runs.
struct Probe(MockHost);

impl StatusProbe for Probe {
    async fn query(&mut self, _port: GamePort) -> Result<QueryResult, QueryError> {
        if self.0.running().is_empty() {
            return Err(QueryError::Unreachable);
        }
        Ok(QueryResult {
            status: ServerStatus {
                hostname: "Test".into(),
                version: "1.1".into(),
                map: "Alps3".into(),
                game_type: "objectives".into(),
                ..ServerStatus::default()
            },
            rtt: Duration::from_millis(1),
        })
    }
}

/// The daemon as the tests run it: the legacy backend over the mock host.
type TestDaemon = Daemon<MockHost, LegacyBackend<MockProcess, Probe>>;

struct Rig {
    host: MockHost,
    store: Store,
    clock: Arc<TokioClock>,
    _dir: tempfile::TempDir,
    server: ServerId,
}

impl Rig {
    async fn new() -> Self {
        let host = MockHost::new();
        let store = Store::open_in_memory(Arc::new(PlainSealer)).await.unwrap();
        let dir = tempfile::tempdir().unwrap();
        let mut alpha = NewServer::new(
            "alpha",
            "Alpha",
            GamePort::new(11001).unwrap(),
            dir.path().to_path_buf(),
        );
        alpha.desired = DesiredState::Running;
        let server = store.create_server(alpha).await.unwrap().id;
        let profile = store.create_profile(server, profile()).await.unwrap();
        store.set_active_profile(server, profile.id).await.unwrap();
        Self {
            host,
            store,
            clock: Arc::new(TokioClock::starting_at(
                "2026-11-11T12:00:00Z".parse().unwrap(),
            )),
            _dir: dir,
            server,
        }
    }

    async fn daemon(&self) -> Arc<TestDaemon> {
        let host = self.host.clone();
        Daemon::start(
            self.store.clone(),
            Arc::new(self.host.clone()),
            self.clock.clone(),
            TimeZone::UTC,
            move || LegacyBackend::new(Probe(host.clone())),
        )
        .await
        .unwrap()
    }

    fn typed(&self) -> Vec<String> {
        let pid = *self.host.pids().last().unwrap();
        self.host.server(pid).unwrap().typed
    }

    /// Player visits, oldest first.
    async fn visits(&self) -> Vec<PlayerSession> {
        let mut visits = self
            .store
            .player_sessions(PlayerQuery::default())
            .await
            .unwrap();
        visits.reverse();
        visits
    }

    fn set_players(&self, players: &[(u8, &str, [u8; 4])]) {
        let pid = *self.host.pids().last().unwrap();
        let players = players
            .iter()
            .map(|(slot, name, ip)| SlotPlayer {
                slot: *slot,
                name: (*name).into(),
                ip: Some(Ipv4Addr::from(*ip)),
                in_game: true,
            })
            .collect();
        self.host
            .update(pid, |s| s.players = PlayerTable::Slots(players));
    }

    async fn event_kinds(&self) -> Vec<String> {
        self.store
            .events(EventQuery {
                server: Some(self.server),
                ..EventQuery::default()
            })
            .await
            .unwrap()
            .into_iter()
            .map(|e| e.kind)
            .collect()
    }
}

fn profile() -> Profile {
    Profile::new(
        "Main",
        SessionName::new("Test").unwrap(),
        Style::Objectives,
        vec![MapName::new("Alps3").unwrap()],
    )
}

async fn wait(seconds: u64) {
    tokio::time::sleep(Duration::from_millis(seconds * 1000 + 500)).await;
}

async fn state(daemon: &TestDaemon, id: ServerId) -> Option<ServerState> {
    daemon.snapshot(id).await.map(|s| s.state)
}

#[tokio::test(start_paused = true)]
async fn the_store_drives_the_servers() {
    let rig = Rig::new().await;
    let daemon = rig.daemon().await;
    wait(1).await;
    assert_eq!(state(&daemon, rig.server).await, Some(ServerState::Running));
    let record = rig
        .store
        .process(rig.server)
        .await
        .unwrap()
        .expect("recorded");
    assert_eq!(Some(record.pid), rig.host.pids().last().copied());
    let kinds = rig.event_kinds().await;
    assert!(kinds.contains(&"process_started".to_owned()), "{kinds:?}");
    assert!(kinds.contains(&"state_changed".to_owned()));

    let mut edited = profile();
    edited.max_clients = 12;
    let active = rig
        .store
        .server(rig.server)
        .await
        .unwrap()
        .active_profile
        .unwrap();
    rig.store.update_profile(active, edited).await.unwrap();
    daemon.reconcile().await.unwrap();
    wait(1).await;
    assert_eq!(rig.typed(), ["maxclients 12"]);

    // As the CLI does: change the store only; the worker reconciles within five seconds.
    rig.store
        .set_desired(rig.server, DesiredState::Stopped)
        .await
        .unwrap();
    wait(5).await;
    assert_eq!(state(&daemon, rig.server).await, Some(ServerState::Stopped));
    assert_eq!(rig.typed().last().unwrap(), "quit");
    assert_eq!(
        rig.store.process(rig.server).await.unwrap(),
        None,
        "cleared on exit"
    );

    rig.store.delete_server(rig.server).await.unwrap();
    daemon.reconcile().await.unwrap();
    assert!(daemon.snapshots().await.is_empty());
    daemon.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn a_new_daemon_takes_over_running_servers() {
    let rig = Rig::new().await;
    let first = rig.daemon().await;
    wait(1).await;
    let pid = *rig.host.pids().last().unwrap();
    first.shutdown().await;
    assert_eq!(
        rig.host.running(),
        [pid],
        "shutting down leaves the server running"
    );

    let second = rig.daemon().await;
    wait(1).await;
    assert_eq!(rig.host.pids(), [pid], "no second process");
    let snapshot = second.snapshot(rig.server).await.unwrap();
    assert_eq!(
        (snapshot.state, snapshot.pid),
        (ServerState::Running, Some(pid))
    );
    second.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn stored_bans_kick_and_count_hits() {
    let rig = Rig::new().await;
    let daemon = rig.daemon().await;
    wait(1).await;
    let pid = *rig.host.pids().last().unwrap();
    rig.host.update(pid, |s| {
        s.players = PlayerTable::Slots(vec![SlotPlayer {
            slot: 3,
            name: "Griefer".into(),
            ip: Some(Ipv4Addr::new(198, 51, 100, 9)),
            in_game: true,
        }])
    });
    let ban = rig
        .store
        .create_ban(
            BanDraft {
                scope: BanScope::Global,
                name: None,
                ip: Some("198.51.100.0/24".parse::<IpRange>().unwrap()),
                combine: Combine::Any,
                reason: "Griefing".into(),
                length: BanLength::Permanent,
                source: BanSource::Manual,
            },
            Actor::System,
            daemon.now(),
        )
        .await
        .unwrap();
    // Stored from elsewhere (the CLI): picked up by the 30-second refresh.
    wait(25).await;
    assert!(!rig.typed().iter().any(|l| l.starts_with("kickplayer")));
    wait(8).await;
    assert!(
        rig.typed().contains(&"kickplayer 3".to_owned()),
        "{:?}",
        rig.typed()
    );
    assert_eq!(rig.store.ban(ban.id).await.unwrap().hits, 1);
    // The mock player stays, so the kick is retried; retries are not new hits.
    wait(40).await;
    let kicks = rig.typed().iter().filter(|l| *l == "kickplayer 3").count();
    assert_eq!(kicks, 3, "{:?}", rig.typed());
    assert_eq!(rig.store.ban(ban.id).await.unwrap().hits, 1);
    // The visit is marked by the kick and ends as kicked once the player is gone.
    let visits = rig.visits().await;
    assert_eq!(visits.len(), 1);
    assert_eq!(
        (visits[0].kicked_ban, visits[0].left_at),
        (Some(ban.id), None)
    );
    rig.set_players(&[]);
    wait(6).await;
    let visits = rig.visits().await;
    assert_eq!(visits[0].ended, Some(VisitEnd::Kicked));
    assert!(visits[0].left_at.is_some());
    daemon.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn the_whitelist_keeps_strangers_out() {
    use hd2sm_core::access::{KickRule, WhitelistDraft};

    let rig = Rig::new().await;
    let active = rig
        .store
        .server(rig.server)
        .await
        .unwrap()
        .active_profile
        .unwrap();
    let mut members_only = profile();
    members_only.whitelist_only = true;
    rig.store
        .update_profile(active, members_only)
        .await
        .unwrap();
    let entry = |mode, name: &str| WhitelistDraft {
        name: Some(NameMatcher::new(mode, name).unwrap()),
        ip: None,
        note: String::new(),
    };
    rig.store
        .add_whitelist_entry(
            rig.server,
            entry(NameMode::Contains, "[TAG]"),
            Actor::System,
            jiff::Timestamp::now(),
        )
        .await
        .unwrap();
    let daemon = rig.daemon().await;
    wait(1).await;
    rig.set_players(&[
        (0, "[TAG] Ace", [192, 0, 2, 1]),
        (1, "Stranger", [192, 0, 2, 2]),
    ]);
    wait(6).await;
    assert!(
        rig.typed().contains(&"kickplayer 1".to_owned()),
        "{:?}",
        rig.typed()
    );
    assert!(!rig.typed().contains(&"kickplayer 0".to_owned()));
    assert!(
        rig.typed()
            .contains(&"asay Stranger: whitelisted players only".to_owned()),
        "{:?}",
        rig.typed()
    );
    rig.set_players(&[(0, "[TAG] Ace", [192, 0, 2, 1])]);
    wait(6).await;
    let visits = rig.visits().await;
    let stranger = visits.iter().find(|v| v.name == "Stranger").unwrap();
    assert_eq!(
        (stranger.ended, stranger.kick_rule, stranger.kicked_ban),
        (Some(VisitEnd::Kicked), Some(KickRule::Whitelist), None)
    );

    // Added to the whitelist while the server runs: the reconciler passes it on.
    rig.store
        .add_whitelist_entry(
            rig.server,
            entry(NameMode::Exact, "Stranger"),
            Actor::System,
            jiff::Timestamp::now(),
        )
        .await
        .unwrap();
    daemon.reconcile().await.unwrap();
    let kicks = rig
        .typed()
        .iter()
        .filter(|l| l.starts_with("kickplayer"))
        .count();
    rig.set_players(&[
        (0, "[TAG] Ace", [192, 0, 2, 1]),
        (1, "Stranger", [192, 0, 2, 2]),
    ]);
    wait(20).await;
    assert_eq!(
        rig.typed()
            .iter()
            .filter(|l| l.starts_with("kickplayer"))
            .count(),
        kicks
    );
    daemon.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn a_two_minute_ban_lifts_on_its_own() {
    let rig = Rig::new().await;
    let daemon = rig.daemon().await;
    wait(1).await;
    let ban = rig
        .store
        .create_ban(
            BanDraft {
                scope: BanScope::Server(rig.server),
                name: Some(NameMatcher::new(NameMode::Exact, "Griefer").unwrap()),
                ip: None,
                combine: Combine::Any,
                reason: "Cooling off".into(),
                length: BanLength::For(jiff::SignedDuration::from_mins(2)),
                source: BanSource::Manual,
            },
            Actor::System,
            daemon.now(),
        )
        .await
        .unwrap();
    daemon.reload_bans().await.unwrap();
    rig.set_players(&[(2, "Griefer", [198, 51, 100, 9])]);
    wait(6).await;
    assert!(rig.typed().contains(&"kickplayer 2".to_owned()));
    rig.set_players(&[]);
    wait(6).await;
    assert!(!rig.event_kinds().await.contains(&"ban_expired".to_owned()));

    // Two minutes after it was made, the ban ends: an event, and the player may stay.
    wait(115).await;
    let expired = rig
        .store
        .events(EventQuery {
            server: Some(rig.server),
            ..EventQuery::default()
        })
        .await
        .unwrap()
        .into_iter()
        .filter(|e| e.kind == "ban_expired")
        .collect::<Vec<_>>();
    assert_eq!(expired.len(), 1, "written once");
    assert_eq!(expired[0].data["ban"], ban.id.0);
    assert_eq!(expired[0].data["name"], "Griefer");
    let kicks = rig
        .typed()
        .iter()
        .filter(|l| l.starts_with("kickplayer"))
        .count();
    rig.set_players(&[(2, "Griefer", [198, 51, 100, 9])]);
    wait(20).await;
    assert_eq!(
        rig.typed()
            .iter()
            .filter(|l| l.starts_with("kickplayer"))
            .count(),
        kicks,
        "not kicked after the ban ended"
    );
    daemon.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn player_history_follows_joins_leaves_stops_and_restarts() {
    let rig = Rig::new().await;
    let first = rig.daemon().await;
    wait(1).await;
    rig.set_players(&[
        (0, "Alpha One", [192, 0, 2, 1]),
        (1, "Bravo", [192, 0, 2, 2]),
    ]);
    wait(6).await;
    rig.set_players(&[(0, "Alpha One", [192, 0, 2, 1])]);
    wait(6).await;
    let visits = rig.visits().await;
    let summary: Vec<_> = visits
        .iter()
        .map(|v| (v.name.as_str(), v.slot, v.ended))
        .collect();
    assert_eq!(
        summary,
        [
            ("Alpha One", Some(0), None),
            ("Bravo", Some(1), Some(VisitEnd::Left))
        ]
    );
    assert_eq!(visits[0].ip, Some(Ipv4Addr::new(192, 0, 2, 1)));

    // hd2sm restarts while the server keeps running: the open visit is closed as unknown and a new one
    // opens when the player is seen again.
    first.shutdown().await;
    let second = rig.daemon().await;
    wait(6).await;
    let visits = rig.visits().await;
    assert_eq!(visits.len(), 3, "{visits:?}");
    assert_eq!(visits[0].ended, Some(VisitEnd::Unknown));
    assert_eq!(
        (visits[2].name.as_str(), visits[2].ended),
        ("Alpha One", None)
    );

    // The server stops with the player on it.
    rig.store
        .set_desired(rig.server, DesiredState::Stopped)
        .await
        .unwrap();
    wait(5).await;
    assert_eq!(state(&second, rig.server).await, Some(ServerState::Stopped));
    let visits = rig.visits().await;
    assert_eq!(visits[2].ended, Some(VisitEnd::ServerStopped));
    second.shutdown().await;
}

async fn call(
    router: &Router,
    method: &str,
    uri: &str,
    body: Option<serde_json::Value>,
    marked: bool,
    host: &str,
) -> (StatusCode, serde_json::Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .header(header::HOST, host)
        .header(header::CONTENT_TYPE, "application/json");
    if marked {
        request = request.header(REQUEST_HEADER, "1");
    }
    let body = body.map_or_else(Body::empty, |b| Body::from(b.to_string()));
    let response = router
        .clone()
        .oneshot(request.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let json = serde_json::from_slice(&bytes).unwrap_or(serde_json::Value::Null);
    (status, json)
}

const HOST: &str = "127.0.0.1:8730";

#[tokio::test(start_paused = true)]
async fn the_api_controls_servers_and_bans() {
    let rig = Rig::new().await;
    let daemon = rig.daemon().await;
    let shutdown = Arc::new(tokio::sync::Notify::new());
    let exporter = hd2sm_web::prometheus::Exporter::new(
        daemon.clone(),
        None,
        Arc::new(hd2sm_web::prometheus::Counters::default()),
    );
    let router = api::router(daemon.clone(), 8730, shutdown.clone(), exporter);
    wait(1).await;

    // The Prometheus text: loopback Host only, like the rest.
    let metrics = |host: &'static str| {
        let router = router.clone();
        async move {
            let response = router
                .oneshot(
                    Request::builder()
                        .uri("/metrics")
                        .header(header::HOST, host)
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            let status = response.status();
            let kind = response
                .headers()
                .get(header::CONTENT_TYPE)
                .map(|v| v.to_str().unwrap().to_owned());
            let body = axum::body::to_bytes(response.into_body(), usize::MAX)
                .await
                .unwrap();
            (status, kind, String::from_utf8_lossy(&body).into_owned())
        }
    };
    let (status, kind, text) = metrics(HOST).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(kind.as_deref(), Some(hd2sm_web::prometheus::CONTENT_TYPE));
    assert!(text.contains("# TYPE hd2sm_server_state gauge"), "{text}");
    assert_eq!(metrics("evil.example:8730").await.0, StatusCode::FORBIDDEN);

    // Stopping hd2sm: a marked POST only.
    let (status, _) = call(&router, "POST", "/api/shutdown", None, false, HOST).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = call(&router, "POST", "/api/shutdown", None, true, HOST).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    tokio::time::timeout(Duration::from_secs(1), shutdown.notified())
        .await
        .expect("the shutdown was signalled");

    // Guards: the Host header and the request header on POSTs.
    let (status, _) = call(
        &router,
        "GET",
        "/api/servers",
        None,
        false,
        "evil.example:8730",
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = call(
        &router,
        "POST",
        "/api/servers/alpha/stop",
        None,
        false,
        HOST,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (status, servers) = call(&router, "GET", "/api/servers", None, false, HOST).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(servers[0]["name"], "Alpha");
    assert_eq!(servers[0]["state"]["state"], "running");
    let (status, _) = call(
        &router,
        "GET",
        "/api/servers/nope",
        None,
        false,
        "localhost:8730",
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Console lines are vetted.
    let quit = serde_json::json!({ "line": "quit" });
    let (status, error) = call(
        &router,
        "POST",
        "/api/servers/alpha/console",
        Some(quit),
        true,
        HOST,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert!(error["error"].as_str().unwrap().contains("not allowed"));
    let raw_kick = serde_json::json!({ "line": "kickplayer 7" });
    let (status, error) = call(
        &router,
        "POST",
        "/api/servers/alpha/console",
        Some(raw_kick),
        true,
        HOST,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "slot kicks go through /kick"
    );
    assert!(error["error"].as_str().unwrap().contains("kick action"));
    let ping = serde_json::json!({ "line": "maxping 300" });
    let (status, _) = call(
        &router,
        "POST",
        "/api/servers/alpha/console",
        Some(ping),
        true,
        HOST,
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let chat = serde_json::json!({ "text": "Hello" });
    let (status, _) = call(
        &router,
        "POST",
        "/api/servers/alpha/chat",
        Some(chat),
        true,
        HOST,
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    wait(1).await;
    assert_eq!(rig.typed(), ["maxping 300", "asay Hello"]);

    // Bans: create, list, revoke.
    let request = serde_json::json!({
        "ip": "198.51.100.0/24", "reason": "Griefing", "minutes": 60, "server": "alpha"
    });
    let (status, ban) = call(&router, "POST", "/api/bans", Some(request), true, HOST).await;
    assert_eq!(status, StatusCode::CREATED, "{ban}");
    let id = ban["id"].as_i64().unwrap();
    let (_, active) = call(&router, "GET", "/api/bans", None, false, HOST).await;
    assert_eq!(active[0]["id"], id);
    assert_eq!(active[0]["status"], "active");
    assert_eq!(active[0]["ip"], "198.51.100.0/24");
    let bad = serde_json::json!({ "reason": "nothing to match" });
    let (status, _) = call(&router, "POST", "/api/bans", Some(bad), true, HOST).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let revoke = serde_json::json!({ "reason": "appeal" });
    let uri = format!("/api/bans/{id}/revoke");
    let (status, _) = call(&router, "POST", &uri, Some(revoke), true, HOST).await;
    assert_eq!(status, StatusCode::OK);
    let (_, active) = call(&router, "GET", "/api/bans", None, false, HOST).await;
    assert_eq!(active, serde_json::json!([]));
    let (_, revoked) = call(
        &router,
        "GET",
        "/api/bans?status=revoked",
        None,
        false,
        HOST,
    )
    .await;
    assert_eq!(revoked[0]["id"], id);

    // Stop through the API is stored, then applied.
    let (status, body) = call(&router, "POST", "/api/servers/alpha/stop", None, true, HOST).await;
    assert_eq!(
        (status, &body["desired"]),
        (StatusCode::ACCEPTED, &serde_json::json!("stopped"))
    );
    wait(1).await;
    assert_eq!(state(&daemon, rig.server).await, Some(ServerState::Stopped));
    assert_eq!(
        rig.store.server(rig.server).await.unwrap().settings.desired,
        DesiredState::Stopped
    );
    // Lines typed into the game are refused, not accepted and dropped, while it is down.
    let (status, error) = call(
        &router,
        "POST",
        "/api/servers/alpha/next-map",
        None,
        true,
        HOST,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(error["error"], "alpha is not running (stopped)");

    let (status, events) = call(
        &router,
        "GET",
        "/api/events?server=alpha&limit=5",
        None,
        false,
        HOST,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(events.as_array().unwrap().len(), 5);
    daemon.shutdown().await;
}

#[tokio::test]
async fn importing_a_servermanager_file_writes_servers_bans_and_accounts() {
    use hd2sm_core::legacy::{self, Source};

    let store = Store::open_in_memory(Arc::new(PlainSealer)).await.unwrap();
    // An existing server on the first imported server's slug: the import picks another URL name.
    store
        .create_server(NewServer::new(
            "coop-1",
            "Existing",
            GamePort::new(12001).unwrap(),
            std::path::PathBuf::from("C:/game"),
        ))
        .await
        .unwrap();
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../hd2sm-core/tests/fixtures/legacy/servermanager_config.txt");
    let config = crate::import::read(Source::ServerManager, &path).unwrap();
    let existing: std::collections::BTreeSet<String> = ["coop-1".to_owned()].into();
    let plan = legacy::plan(&config, "config.txt", &existing, &[(12001, 12004)]);
    let report = crate::import::report(&plan, "config.txt");
    assert!(
        report.contains("ServerManager import from config.txt"),
        "{report}"
    );
    assert!(report.contains("coop-1-2"), "{report}");
    assert!(report.contains("Global bans: 2"), "{report}");
    assert!(report.contains("[check]"), "{report}");

    let (written, links) = crate::import::write(&store, &plan, jiff::Timestamp::now()).await;
    assert!(written.failures.is_empty(), "{:?}", written.failures);
    assert_eq!(
        (
            written.servers,
            written.profiles,
            written.bans,
            written.accounts
        ),
        (2, 3, 3, 2)
    );
    assert_eq!(links.len(), 2);
    let coop = store.server_by_slug("coop-1-2".into()).await.unwrap();
    assert_eq!(coop.settings.desired, DesiredState::Running);
    let spec = store.server_spec(coop.id).await.unwrap();
    assert_eq!(spec.profile.name, "Coop hard");
    let server_bans = store
        .bans(
            hd2sm_store::BanQuery {
                scope: Some(BanScope::Server(coop.id)),
                ..hd2sm_store::BanQuery::default()
            },
            jiff::Timestamp::now(),
        )
        .await
        .unwrap();
    assert_eq!(server_bans.len(), 1);
    let admin = store.user_by_name("Admin".into()).await.unwrap().unwrap();
    assert_eq!(admin.assignments.len(), 2);
    assert!(
        admin.password_hash.is_none(),
        "no password: a set-password link instead"
    );

    // Importing again creates nothing twice: the ports are taken now.
    let servers: Vec<_> = store.servers().await.unwrap();
    let slugs = servers.iter().map(|s| s.settings.slug.clone()).collect();
    let ports: Vec<(u16, u16)> = servers
        .iter()
        .map(|s| (s.settings.port.get(), s.settings.port.get() + 3))
        .collect();
    let again = legacy::plan(&config, "config.txt", &slugs, &ports);
    assert!(again.servers.is_empty());
}
