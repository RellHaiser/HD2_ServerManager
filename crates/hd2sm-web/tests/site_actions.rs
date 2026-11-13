//! Self-service on the public site (Phase 5d): the gates are checked when the request comes in, the
//! token and the same-site check, cooldowns and the per-address limit, what is stored and audited, and
//! that no address is kept.

mod common;

use std::net::SocketAddr;
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode, header};
use common::Rig;
use hd2sm_core::host::SlotPlayer;
use hd2sm_core::model::DesiredState;
use hd2sm_core::public::{Listing, PublicSettings, SelfService};
use hd2sm_query::ServerStatus;
use hd2sm_supervisor::ServerState;
use hd2sm_web::site::{self, Public, PublicConfig};
use jiff::SignedDuration;
use tower::ServiceExt;

/// Documentation addresses (RFC 5737).
const VISITOR: [u8; 4] = [203, 0, 113, 20];
const OTHER: [u8; 4] = [203, 0, 113, 21];

struct Site {
    rig: Rig,
    router: Router,
}

struct Answer {
    status: StatusCode,
    location: String,
    body: String,
}

impl Site {
    async fn new(service: SelfService) -> Self {
        let rig = Rig::relaxed().await;
        for id in [rig.alpha, rig.bravo] {
            rig.add_profile(id, "Main").await;
            rig.store()
                .set_desired(id, DesiredState::Running)
                .await
                .unwrap();
            rig.store()
                .set_public_settings(
                    id,
                    PublicSettings {
                        listing: Listing::Listed,
                        self_service: service.clone(),
                        ..PublicSettings::default()
                    },
                    rig.now(),
                )
                .await
                .unwrap();
            let now = rig.now();
            rig.fake.with_snapshot(id, |snapshot| {
                snapshot.state = ServerState::Running;
                snapshot.status = Some(ServerStatus {
                    map: "alps3".into(),
                    game_type: "Objectives".into(),
                    max_players: 16,
                    ..ServerStatus::default()
                });
                snapshot.status_at = Some(now);
                snapshot.map_since = Some(now - SignedDuration::from_mins(10));
                snapshot.slots = Some(Vec::new());
            });
        }
        let router = site::router(Public::new(
            rig.fake.clone(),
            PublicConfig {
                action_wait: Duration::from_millis(600),
                ..PublicConfig::default()
            },
        ));
        Self { rig, router }
    }

    async fn send(&self, request: Request<Body>, from: [u8; 4]) -> Answer {
        let mut request = request;
        request
            .extensions_mut()
            .insert(ConnectInfo(SocketAddr::from((from, 40_000))));
        let response = self.router.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let location = response
            .headers()
            .get(header::LOCATION)
            .map(|v| v.to_str().unwrap().to_owned())
            .unwrap_or_default();
        let body = axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap();
        Answer {
            status,
            location,
            body: String::from_utf8_lossy(&body).into_owned(),
        }
    }

    async fn get(&self, path: &str) -> Answer {
        self.send(
            Request::builder().uri(path).body(Body::empty()).unwrap(),
            VISITOR,
        )
        .await
    }

    /// The token of an action's form on the server's page.
    async fn token(&self, slug: &str, path: &str) -> String {
        let page = self.get(&format!("/s/{slug}")).await.body;
        let form = page
            .find(&format!("/actions/{path}\""))
            .unwrap_or_else(|| panic!("no {path} form on {slug}'s page"));
        let rest = &page[form..];
        let start = rest.find("name=\"token\" value=\"").unwrap() + "name=\"token\" value=\"".len();
        rest[start..start + rest[start..].find('"').unwrap()].to_owned()
    }

    async fn post_with(
        &self,
        slug: &str,
        path: &str,
        token: &str,
        headers: &[(&str, &str)],
        from: [u8; 4],
    ) -> Answer {
        let mut request = Request::builder()
            .method("POST")
            .uri(format!("/s/{slug}/actions/{path}"))
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        self.send(
            request.body(Body::from(format!("token={token}"))).unwrap(),
            from,
        )
        .await
    }

    /// A browser's post with the page's current token.
    async fn post(&self, slug: &str, path: &str, from: [u8; 4]) -> Answer {
        let token = self.token(slug, path).await;
        self.post_with(
            slug,
            path,
            &token,
            &[("sec-fetch-site", "same-origin")],
            from,
        )
        .await
    }

    fn sent(&self) -> Vec<String> {
        self.rig
            .fake
            .sent
            .lock()
            .unwrap()
            .iter()
            .map(|(_, c)| c.clone())
            .collect()
    }
}

fn both() -> SelfService {
    SelfService {
        restart: true,
        next_map: true,
        ..SelfService::default()
    }
}

#[tokio::test]
async fn next_map_on_an_empty_server_then_cooldown() {
    let site = Site::new(both()).await;
    let page = site.get("/s/alpha").await;
    assert!(page.body.contains("What you can do"));
    assert!(
        page.body
            .contains("The server is answering, so it does not need a restart."),
        "restart is offered but not available: {}",
        page.body
    );
    let answer = site.post("alpha", "next-map", VISITOR).await;
    assert_eq!(answer.status, StatusCode::SEE_OTHER);
    assert_eq!(answer.location, "/s/alpha?result=map_asked#actions");
    assert_eq!(site.sent(), ["NextMap"]);
    let audit = site.rig.audit_actions().await;
    assert_eq!(audit.last().map(String::as_str), Some("public.next_map"));

    // The server's cooldown, whoever asks.
    let answer = site.post("alpha", "next-map", OTHER).await;
    assert_eq!(answer.location, "/s/alpha?result=cooldown&n=120#actions");
    assert_eq!(site.sent().len(), 1, "nothing sent when refused");
    let page = site.get("/s/alpha?result=cooldown&n=120").await;
    assert!(
        page.body
            .contains("Not done. This was done recently: try again in 2 minutes."),
        "{}",
        page.body
    );

    // Two minutes later, and the map changes while the request waits.
    site.rig.advance(SignedDuration::from_mins(2));
    let fake = site.rig.fake.clone();
    let alpha = site.rig.alpha;
    let change = tokio::spawn(async move {
        // Once the command is in, as a server would.
        while fake.sent.lock().unwrap().len() < 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        fake.with_snapshot(alpha, |s| {
            if let Some(status) = s.status.as_mut() {
                status.map = "africa1".into();
            }
        });
    });
    let answer = site.post("alpha", "next-map", OTHER).await;
    change.await.unwrap();
    assert_eq!(answer.location, "/s/alpha?result=map_loaded#actions");
    assert_eq!(site.sent().len(), 2);

    let rows = site
        .rig
        .store()
        .public_actions(site.rig.alpha, 10)
        .await
        .unwrap();
    let outcomes: Vec<&str> = rows.iter().map(|r| r.outcome.as_str()).collect();
    assert_eq!(outcomes, ["done", "refused:cooldown", "done"]);
    assert_eq!(rows[0].detail, "from alps3");
    for row in &rows {
        assert_eq!(row.ip_hash.len(), 32);
        assert!(!row.ip_hash.contains("203.0.113"));
    }
    assert_ne!(rows[0].ip_hash, rows[2].ip_hash, "two visitors, two hashes");
}

#[tokio::test]
async fn next_map_is_refused_while_anyone_plays_or_the_map_is_new() {
    let site = Site::new(both()).await;
    let alpha = site.rig.alpha;
    site.rig.fake.with_snapshot(alpha, |s| {
        s.status.as_mut().unwrap().num_players = 1;
    });
    let answer = site.post("alpha", "next-map", VISITOR).await;
    assert_eq!(answer.location, "/s/alpha?result=players&n=1#actions");

    // Nobody in the query, but someone in the player table (still loading, say).
    site.rig.fake.with_snapshot(alpha, |s| {
        s.status.as_mut().unwrap().num_players = 0;
        s.slots = Some(vec![SlotPlayer {
            slot: 2,
            name: "Loading".into(),
            ip: None,
            in_game: false,
        }]);
    });
    let answer = site.post("alpha", "next-map", VISITOR).await;
    assert_eq!(answer.location, "/s/alpha?result=players&n=1#actions");

    let now = site.rig.now();
    site.rig.fake.with_snapshot(alpha, |s| {
        s.slots = Some(Vec::new());
        s.map_since = Some(now - SignedDuration::from_secs(45));
    });
    let answer = site.post("alpha", "next-map", VISITOR).await;
    assert_eq!(
        answer.location,
        "/s/alpha?result=map_just_started&n=15#actions"
    );

    site.rig
        .fake
        .with_snapshot(alpha, |s| s.state = ServerState::Unresponsive);
    let answer = site.post("alpha", "next-map", VISITOR).await;
    assert_eq!(answer.location, "/s/alpha?result=not_running#actions");
    assert!(site.sent().is_empty());
}

#[tokio::test]
async fn restart_only_a_hung_server_meant_to_run() {
    let site = Site::new(both()).await;
    let alpha = site.rig.alpha;
    let answer = site.post("alpha", "restart", VISITOR).await;
    assert_eq!(answer.location, "/s/alpha?result=answering#actions");

    let now = site.rig.now();
    site.rig.fake.with_snapshot(alpha, |s| {
        s.state = ServerState::Unresponsive;
        s.status_at = Some(now - SignedDuration::from_secs(40));
    });
    let answer = site.post("alpha", "restart", VISITOR).await;
    assert_eq!(
        answer.location,
        "/s/alpha?result=not_long_enough&n=20#actions"
    );

    site.rig.advance(SignedDuration::from_secs(20));
    let answer = site.post("alpha", "restart", VISITOR).await;
    assert_eq!(answer.location, "/s/alpha?result=restarting#actions");
    assert_eq!(site.sent(), ["PublicRestart"]);
    let page = site.get("/s/alpha?result=restarting").await;
    assert!(page.body.contains("The server is restarting"));

    // Crashed again at once: the restart cooldown holds.
    site.rig
        .fake
        .with_snapshot(alpha, |s| s.state = ServerState::Crashed);
    let answer = site.post("alpha", "restart", OTHER).await;
    assert_eq!(answer.location, "/s/alpha?result=cooldown&n=900#actions");

    // Never for a server an admin stopped.
    site.rig.advance(SignedDuration::from_mins(20));
    site.rig
        .fake
        .with_snapshot(alpha, |s| s.desired = DesiredState::Stopped);
    let answer = site.post("alpha", "restart", OTHER).await;
    assert_eq!(answer.location, "/s/alpha?result=stopped_by_admin#actions");
    site.rig
        .fake
        .with_snapshot(alpha, |s| s.desired = DesiredState::Running);
    site.rig
        .store()
        .set_desired(alpha, DesiredState::Stopped)
        .await
        .unwrap();
    let answer = site.post("alpha", "restart", OTHER).await;
    assert_eq!(answer.location, "/s/alpha?result=stopped_by_admin#actions");
    assert_eq!(site.sent().len(), 1);
}

#[tokio::test]
async fn tokens_and_other_sites_are_checked() {
    let site = Site::new(both()).await;
    let same = [("sec-fetch-site", "same-origin")];
    let answer = site
        .post_with("alpha", "next-map", "", &same, VISITOR)
        .await;
    assert_eq!(answer.location, "/s/alpha?result=expired#actions");
    let token = site.token("alpha", "next-map").await;
    // The last hex digit changed (to another digit, whatever it was).
    let last = if token.ends_with('0') { '1' } else { '0' };
    let forged = format!("{}{last}", &token[..token.len() - 1]);
    let answer = site
        .post_with("alpha", "next-map", &forged, &same, VISITOR)
        .await;
    assert_eq!(answer.location, "/s/alpha?result=expired#actions");
    // A token is for its server and action.
    let restart = site.token("alpha", "restart").await;
    let answer = site
        .post_with("alpha", "next-map", &restart, &same, VISITOR)
        .await;
    assert_eq!(answer.location, "/s/alpha?result=expired#actions");
    let bravo = site.token("bravo", "next-map").await;
    let answer = site
        .post_with("alpha", "next-map", &bravo, &same, VISITOR)
        .await;
    assert_eq!(answer.location, "/s/alpha?result=expired#actions");

    // Another site's form.
    let answer = site
        .post_with(
            "alpha",
            "next-map",
            &token,
            &[("sec-fetch-site", "cross-site")],
            VISITOR,
        )
        .await;
    assert_eq!(answer.status, StatusCode::FORBIDDEN);
    let answer = site
        .post_with(
            "alpha",
            "next-map",
            &token,
            &[("origin", "null"), ("host", "hd2.example.org")],
            VISITOR,
        )
        .await;
    assert_eq!(answer.status, StatusCode::FORBIDDEN);

    // Ten minutes is the most a page may be open.
    site.rig.advance(SignedDuration::from_secs(601));
    let answer = site
        .post_with("alpha", "next-map", &token, &same, VISITOR)
        .await;
    assert_eq!(answer.location, "/s/alpha?result=expired#actions");
    assert!(site.sent().is_empty());
    assert!(
        site.rig
            .store()
            .public_actions(site.rig.alpha, 10)
            .await
            .unwrap()
            .is_empty(),
        "bad tokens are not stored"
    );
}

#[tokio::test]
async fn each_address_has_a_limit_across_servers() {
    let site = Site::new(SelfService {
        per_ip_per_hour: 1,
        ..both()
    })
    .await;
    let answer = site.post("alpha", "next-map", VISITOR).await;
    assert_eq!(answer.location, "/s/alpha?result=map_asked#actions");
    let answer = site.post("bravo", "next-map", VISITOR).await;
    assert_eq!(answer.location, "/s/bravo?result=limit&n=3600#actions");
    let answer = site.post("bravo", "next-map", OTHER).await;
    assert_eq!(answer.location, "/s/bravo?result=map_asked#actions");
    site.rig.advance(SignedDuration::from_mins(61));
    let answer = site.post("bravo", "next-map", VISITOR).await;
    assert_eq!(answer.location, "/s/bravo?result=map_asked#actions");
}

#[tokio::test]
async fn addresses_are_hashed_with_a_daily_key() {
    let site = Site::new(both()).await;
    site.post("alpha", "next-map", VISITOR).await;
    site.rig.advance(SignedDuration::from_hours(24));
    site.post("alpha", "next-map", VISITOR).await;
    let rows = site
        .rig
        .store()
        .public_actions(site.rig.alpha, 10)
        .await
        .unwrap();
    assert_eq!(rows.len(), 2);
    assert_ne!(rows[0].ip_hash, rows[1].ip_hash, "a new key each day");
    let audit = site
        .rig
        .store()
        .audit(hd2sm_store::AuditQuery {
            limit: 10,
            ..Default::default()
        })
        .await
        .unwrap();
    let text = serde_json::to_string(&audit).unwrap();
    assert!(text.contains("public.next_map"));
    assert!(!text.contains("203.0.113"), "no address in the audit log");
}

#[tokio::test]
async fn off_hidden_and_unknown() {
    let site = Site::new(SelfService::default()).await;
    let page = site.get("/s/alpha").await;
    assert!(!page.body.contains("What you can do"), "nothing offered");
    assert!(!page.body.contains("name=\"token\""));
    // A token from when it was on still meets the switch.
    site.rig
        .store()
        .set_public_settings(
            site.rig.alpha,
            PublicSettings {
                listing: Listing::Listed,
                self_service: both(),
                ..PublicSettings::default()
            },
            site.rig.now(),
        )
        .await
        .unwrap();
    // (The page is cached for a few seconds.)
    tokio::time::sleep(site::CACHE_FOR + Duration::from_millis(100)).await;
    let token = site.token("alpha", "next-map").await;
    site.rig
        .store()
        .set_public_settings(
            site.rig.alpha,
            PublicSettings {
                listing: Listing::Listed,
                ..PublicSettings::default()
            },
            site.rig.now(),
        )
        .await
        .unwrap();
    let answer = site
        .post_with(
            "alpha",
            "next-map",
            &token,
            &[("sec-fetch-site", "same-origin")],
            VISITOR,
        )
        .await;
    assert_eq!(answer.location, "/s/alpha?result=off#actions");

    site.rig
        .store()
        .set_public_settings(site.rig.alpha, PublicSettings::default(), site.rig.now())
        .await
        .unwrap();
    let answer = site
        .post_with(
            "alpha",
            "next-map",
            &token,
            &[("sec-fetch-site", "same-origin")],
            VISITOR,
        )
        .await;
    assert_eq!(answer.status, StatusCode::NOT_FOUND, "hidden");
    let answer = site.post_with("nope", "next-map", "", &[], VISITOR).await;
    assert_eq!(answer.status, StatusCode::NOT_FOUND);
    let answer = site.post_with("bravo", "explode", "", &[], VISITOR).await;
    assert_eq!(answer.status, StatusCode::NOT_FOUND);
    assert!(site.sent().is_empty());
}

#[tokio::test]
async fn the_page_and_json_show_what_is_offered() {
    let site = Site::new(both()).await;
    let page = site.get("/s/alpha").await;
    assert!(page.body.contains("action=\"/s/alpha/actions/next-map\""));
    assert!(
        page.body
            .contains("<button type=\"submit\" disabled>Restart server</button>")
    );
    assert!(
        page.body
            .contains("<button type=\"submit\">Load next map</button>")
    );
    let json = site.get("/api/public/servers/alpha").await.body;
    let value: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(value["actions"][1]["action"], "next_map");
    assert_eq!(value["actions"][1]["available"], true);
    assert_eq!(value["actions"][0]["available"], false);
    assert!(!json.contains("token"), "no tokens in the JSON");
    // Result links only ever show fixed text.
    let page = site.get("/s/alpha?result=%3Cscript%3E&n=5").await;
    assert!(!page.body.contains("Not done"));
    assert!(!page.body.contains("<script>"));
}

#[tokio::test]
async fn nothing_during_maintenance_and_the_page_says_so() {
    let site = Site::new(both()).await;
    let until = site.rig.now() + SignedDuration::from_mins(40);
    site.rig
        .fake
        .with_snapshot(site.rig.alpha, |s| s.maintenance_until = Some(until));
    let answer = site.post("alpha", "next-map", VISITOR).await;
    assert_eq!(
        answer.location,
        "/s/alpha?result=maintenance&n=2400#actions"
    );
    let page = site.get("/s/alpha?result=maintenance&n=2400").await.body;
    assert!(
        page.contains("Not done. The server is under maintenance: try again in 40 minutes."),
        "{page}"
    );
    assert!(page.contains(
        "Under maintenance: the admins are working on this server, about 40 minutes left."
    ));
    let overview = site.get("/").await.body;
    assert!(overview.contains("badge maintenance"));
    let json = site.get("/api/public/servers/alpha").await.body;
    assert!(
        json.contains("\"maintenance_until\":\"2026-11-11T12:40:00Z\""),
        "{json}"
    );
    assert!(site.sent().is_empty());
}
