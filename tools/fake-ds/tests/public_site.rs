//! Phase 5 acceptance with the whole stack and no mocks: the public site → a backend over a real
//! supervisor and an in-memory store → the Windows host layer → fake-ds, with real status queries and the
//! player table read from process memory. A second window handle plays the players.
//!
//! The done-when list (`docs/02-plan.md`, Phase 5): a busy server refuses next map, a responsive server
//! refuses restart, an admin-stopped server cannot be started publicly, limits trip as configured, and no
//! public response contains an IP address.

#![cfg(windows)]

mod common;

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, header};
use common::{Game, Watch};
use hd2sm_core::host::{DsHost, DsProcess};
use hd2sm_core::model::{DesiredState, ServerId};
use hd2sm_core::public::{Listing, PublicSettings, SelfService};
use hd2sm_core::secrets::PlainSealer;
use hd2sm_store::{NewServer, Store};
use hd2sm_supervisor::{
    Announcements, Command, LegacyBackend, ServerSnapshot, ServerSpec, ServerState, StatusProbe,
    Supervisor, SupervisorError, SystemClock, UdpProbe, WatchPolicy,
};
use hd2sm_web::backend::{Backend, BoxFuture, FreshStatus};
use hd2sm_web::site::{self, Public, PublicConfig};
use hd2sm_win::{ExeProfiles, WinHost};
use jiff::Timestamp;
use jiff::tz::TimeZone;
use tower::ServiceExt;

/// What `hd2sm run` gives the web layer, cut down: the store and the supervisor.
struct Stack {
    store: Store,
    supervisor: Mutex<Option<Supervisor<WinHost>>>,
}

impl Stack {
    fn with<T>(&self, f: impl FnOnce(&Supervisor<WinHost>) -> T) -> T {
        f(self.supervisor.lock().unwrap().as_ref().expect("running"))
    }
}

impl Backend for Stack {
    fn store(&self) -> &Store {
        &self.store
    }

    fn now(&self) -> Timestamp {
        Timestamp::now()
    }

    fn snapshots(&self) -> BoxFuture<'_, Vec<ServerSnapshot>> {
        let snapshots = self.with(|s| s.snapshots());
        Box::pin(async move { snapshots })
    }

    fn snapshot(&self, id: ServerId) -> BoxFuture<'_, Option<ServerSnapshot>> {
        let snapshot = self.with(|s| s.server(id).map(|h| h.snapshot()));
        Box::pin(async move { snapshot })
    }

    fn send(&self, id: ServerId, command: Command) -> BoxFuture<'_, Result<(), SupervisorError>> {
        let sent = self.with(|s| s.send(id, command));
        Box::pin(async move { sent })
    }

    fn servers_changed(&self) -> BoxFuture<'_, anyhow::Result<()>> {
        Box::pin(async { Ok(()) })
    }

    fn bans_changed(&self) -> BoxFuture<'_, anyhow::Result<()>> {
        Box::pin(async { Ok(()) })
    }

    /// As the daemon does it: a status query of its own.
    fn query_now(&self, id: ServerId) -> BoxFuture<'_, Option<FreshStatus>> {
        Box::pin(async move {
            let port = self.store.server(id).await.ok()?.settings.port;
            let reply = UdpProbe::default().query(port).await.ok()?;
            Some(FreshStatus {
                players: u32::from(reply.status.num_players),
                map: reply.status.map,
            })
        })
    }
}

/// Documentation addresses (RFC 5737): visitors and players.
const VISITOR: [u8; 4] = [203, 0, 113, 30];
const OTHER: [u8; 4] = [203, 0, 113, 31];
const THIRD: [u8; 4] = [203, 0, 113, 32];
const PLAYER_IP: &str = "198.51.100.23";
const LOADING_IP: &str = "198.51.100.24";

async fn call(router: &Router, request: Request<Body>, from: [u8; 4]) -> (u16, String, String) {
    let mut request = request;
    request
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::from((from, 40_000))));
    let response = router.clone().oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let location = response
        .headers()
        .get(header::LOCATION)
        .map(|v| v.to_str().unwrap().to_owned())
        .unwrap_or_default();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (
        status,
        location,
        String::from_utf8_lossy(&body).into_owned(),
    )
}

async fn get(router: &Router, path: &str) -> String {
    let (status, _, body) = call(
        router,
        Request::builder().uri(path).body(Body::empty()).unwrap(),
        VISITOR,
    )
    .await;
    assert_eq!(status, 200, "{path}: {body}");
    body
}

/// Presses a button the way a browser does, with the token from a page loaded just now; the result
/// link it is sent back to.
async fn press(router: &Router, action: &str, from: [u8; 4]) -> String {
    let page = get(router, "/s/e2e").await;
    let form = page
        .find(&format!("/actions/{action}\""))
        .unwrap_or_else(|| panic!("no {action} button: {page}"));
    let rest = &page[form..];
    let start = rest.find("name=\"token\" value=\"").unwrap() + "name=\"token\" value=\"".len();
    let token = &rest[start..start + rest[start..].find('"').unwrap()];
    let request = Request::builder()
        .method("POST")
        .uri(format!("/s/e2e/actions/{action}"))
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .header("sec-fetch-site", "same-origin")
        .body(Body::from(format!("token={token}")))
        .unwrap();
    let (status, location, body) = call(router, request, from).await;
    assert_eq!(status, 303, "{body}");
    location
}

/// Any dotted IPv4 address in the text.
fn ipv4_in(text: &str) -> Option<&str> {
    let bytes = text.as_bytes();
    (0..bytes.len()).find_map(|start| {
        if !bytes[start].is_ascii_digit()
            || start > 0 && (bytes[start - 1].is_ascii_digit() || bytes[start - 1] == b'.')
        {
            return None;
        }
        let mut end = start;
        for part in 0..4 {
            let digits = bytes[end..]
                .iter()
                .take_while(|b| b.is_ascii_digit())
                .count();
            if digits == 0 || digits > 3 {
                return None;
            }
            end += digits;
            if part < 3 {
                if bytes.get(end) != Some(&b'.') {
                    return None;
                }
                end += 1;
            }
        }
        Some(&text[start..end])
    })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn public_self_service_against_fake_ds() {
    let game = Game::new();
    let store = Store::open_in_memory(Arc::new(PlainSealer)).await.unwrap();
    let record = store
        .create_server(NewServer::new(
            "e2e",
            "E2E",
            game.port,
            game.dir.path().to_path_buf(),
        ))
        .await
        .unwrap();
    let id = record.id;
    store.set_desired(id, DesiredState::Running).await.unwrap();
    let service = SelfService {
        restart: true,
        next_map: true,
        min_map_seconds: 0,
        per_ip_per_hour: 1,
        ..SelfService::default()
    };
    store
        .set_public_settings(
            id,
            PublicSettings {
                listing: Listing::Listed,
                self_service: service,
                ..PublicSettings::default()
            },
            Timestamp::now(),
        )
        .await
        .unwrap();

    let supervisor = Supervisor::new(
        Arc::new(WinHost::new(game.profiles())),
        Arc::new(SystemClock),
        TimeZone::UTC,
    );
    let mut watch = Watch::new(supervisor.events());
    let mut supervisor = supervisor;
    let policy = WatchPolicy {
        // A crash stays a crash long enough for a visitor to see it.
        backoff_initial: Duration::from_secs(120),
        start_timeout: Duration::from_secs(15),
        ..WatchPolicy::default()
    };
    supervisor
        .add(
            ServerSpec {
                id,
                name: "E2E".into(),
                port: game.port,
                exe: hd2sm_core::model::ExeKind::SabreSquadron,
                game_dir: game.dir.path().to_path_buf(),
                profile: game.profile(),
                desired: DesiredState::Running,
                policy,
                announcements: Announcements::default(),
                schedules: Vec::new(),
                appeal_hint: None,
                whitelist: Vec::new(),
                maintenance: Default::default(),
                rotation_resume: None,
            },
            LegacyBackend::new(UdpProbe::default()),
            None,
        )
        .unwrap();
    let snapshots = supervisor.server(id).unwrap().watch();
    let snapshot = || snapshots.borrow().clone();
    let stack = Arc::new(Stack {
        store: store.clone(),
        supervisor: Mutex::new(Some(supervisor)),
    });
    let router = site::router(Public::new(
        stack.clone(),
        PublicConfig {
            action_wait: Duration::from_secs(8),
            ..PublicConfig::default()
        },
    ));

    watch
        .until("the server to run", |_| {
            (snapshot().state == ServerState::Running).then_some(())
        })
        .await;
    let first = watch.until("the start record", |w| w.records().pop()).await;
    let host = WinHost::new(ExeProfiles::builtin());
    let mut side = host.adopt(&first).unwrap().expect("same process");
    let mut console = side.console().unwrap();

    // A responsive server refuses restart.
    assert_eq!(
        press(&router, "restart", VISITOR).await,
        "/s/e2e?result=answering#actions"
    );

    // A busy server refuses next map: someone in the game, then someone only in the player table.
    console
        .type_raw(&format!("fake_join Player1 {PLAYER_IP}"))
        .unwrap();
    watch
        .until("the player in the query and the table", |_| {
            let s = snapshot();
            (s.status.as_ref()?.num_players == 1 && s.slots.as_ref()?.len() == 1).then_some(())
        })
        .await;
    assert_eq!(
        press(&router, "next-map", VISITOR).await,
        "/s/e2e?result=players&n=1#actions"
    );
    // No address in anything public while a player with one is in the table.
    tokio::time::sleep(site::CACHE_FOR).await;
    for path in [
        "/",
        "/s/e2e",
        "/s/e2e?result=players&n=1",
        "/api/public/servers",
        "/api/public/servers/e2e",
    ] {
        let body = get(&router, path).await;
        assert_eq!(ipv4_in(&body), None, "{path}: {body}");
    }
    assert!(
        get(&router, "/s/e2e").await.contains("Player1"),
        "the player is shown"
    );
    console.type_raw("fake_leave Player1").unwrap();
    console
        .type_raw(&format!("fake_connect Loading1 {LOADING_IP}"))
        .unwrap();
    watch
        .until("only the loading player", |_| {
            let s = snapshot();
            (s.slots
                .as_ref()?
                .iter()
                .map(|p| p.name.as_str())
                .collect::<Vec<_>>()
                == ["Loading1"])
            .then_some(())
        })
        .await;
    assert_eq!(
        press(&router, "next-map", VISITOR).await,
        "/s/e2e?result=players&n=1#actions"
    );
    // (Leaving goes the way of a kick, which a loading player does not take.)
    console.type_raw("fake_spawn Loading1").unwrap();
    console.type_raw("fake_leave Loading1").unwrap();
    watch
        .until("an empty server", |_| {
            let s = snapshot();
            (s.status.as_ref()?.num_players == 0 && s.slots.as_ref()?.is_empty()).then_some(())
        })
        .await;

    // Empty: the next map loads, and the request saw it change.
    let before = snapshot().status.unwrap().map;
    assert_eq!(
        press(&router, "next-map", VISITOR).await,
        "/s/e2e?result=map_loaded#actions"
    );
    let after = snapshot().status.unwrap().map;
    assert_ne!(before, after);
    assert!(game.log().contains("LINE: nextmap"), "{}", game.log());

    // The limit (1 an hour here) trips: a crashed server may be restarted, but not by the same visitor.
    console.type_raw("fake_crash").unwrap();
    watch
        .until("the crash", |_| {
            (snapshot().state == ServerState::Crashed).then_some(())
        })
        .await;
    let limited = press(&router, "restart", VISITOR).await;
    let wait: u64 = limited
        .strip_prefix("/s/e2e?result=limit&n=")
        .and_then(|rest| rest.strip_suffix("#actions"))
        .and_then(|n| n.parse().ok())
        .unwrap_or_else(|| panic!("not the limit: {limited}"));
    assert!((3500..=3600).contains(&wait), "about an hour: {wait}");
    assert_eq!(snapshot().state, ServerState::Crashed, "nothing done");
    assert_eq!(
        press(&router, "restart", OTHER).await,
        "/s/e2e?result=restarting#actions"
    );
    watch
        .until("the server to run again", |w| {
            (w.records().len() == 2 && snapshot().state == ServerState::Running).then_some(())
        })
        .await;

    // An admin stops it: no visitor starts it again.
    store.set_desired(id, DesiredState::Stopped).await.unwrap();
    stack.with(|s| s.send(id, Command::Stop)).unwrap();
    watch
        .until("the server to stop", |_| {
            (snapshot().state == ServerState::Stopped).then_some(())
        })
        .await;
    assert_eq!(
        press(&router, "restart", THIRD).await,
        "/s/e2e?result=stopped_by_admin#actions"
    );
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(snapshot().state, ServerState::Stopped);
    assert_eq!(watch.records().len(), 2, "no new process");

    // What was kept: hashes, never addresses.
    let rows = store.public_actions(id, 50).await.unwrap();
    let outcomes: Vec<&str> = rows.iter().rev().map(|r| r.outcome.as_str()).collect();
    assert_eq!(
        outcomes,
        [
            "refused:answering",
            "refused:players",
            "refused:players",
            "done",
            "refused:limit",
            "done",
            "refused:stopped_by_admin",
        ]
    );
    let kept = format!(
        "{rows:?} {}",
        serde_json::to_string(
            &store
                .audit(hd2sm_store::AuditQuery {
                    limit: 50,
                    ..Default::default()
                })
                .await
                .unwrap()
        )
        .unwrap()
    );
    assert_eq!(ipv4_in(&kept), None, "{kept}");

    drop(router);
    let supervisor = stack.supervisor.lock().unwrap().take().unwrap();
    supervisor.detach_all().await;
}
