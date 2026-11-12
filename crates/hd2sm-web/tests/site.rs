//! The public site (Phase 5b): what is shown for listed, unlisted and hidden servers, the JSON, the
//! limits and headers, and that no response ever carries an IP address.

mod common;

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, Request, StatusCode, header};
use common::{PLAYER_IP, Rig};
use hd2sm_core::metrics::{Resolution, Rollup, Stat};
use hd2sm_core::public::{Listing, PublicSettings};
use hd2sm_query::{QueryPlayer, ServerStatus, TeamScore};
use hd2sm_store::MetricRow;
use hd2sm_supervisor::ServerState;
use hd2sm_web::site::{self, Public, PublicConfig};
use jiff::SignedDuration;
use tower::ServiceExt;

async fn get(router: &Router, path: &str, from: [u8; 4]) -> (StatusCode, HeaderMap, String) {
    let mut request = Request::builder().uri(path).body(Body::empty()).unwrap();
    request
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::from((from, 40_000))));
    let response = router.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, headers, String::from_utf8_lossy(&body).into_owned())
}

/// Any dotted IPv4 address in the text.
fn ipv4_in(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i].is_ascii_digit()
            && (i == 0 || !bytes[i - 1].is_ascii_digit() && bytes[i - 1] != b'.')
        {
            let start = i;
            let mut parts = 0;
            let mut j = i;
            loop {
                let digits = bytes[j..].iter().take_while(|b| b.is_ascii_digit()).count();
                if digits == 0 || digits > 3 {
                    break;
                }
                parts += 1;
                j += digits;
                if parts == 4 || j >= bytes.len() || bytes[j] != b'.' {
                    break;
                }
                j += 1;
            }
            if parts == 4 {
                return Some(text[start..j].to_owned());
            }
            i = j.max(i + 1);
        } else {
            i += 1;
        }
    }
    None
}

async fn setup(config: PublicConfig) -> (Rig, Router) {
    let rig = Rig::relaxed().await;
    rig.add_profile(rig.alpha, "Main").await;
    let store = rig.store();
    let listed = PublicSettings {
        listing: Listing::Listed,
        description:
            "Friendly games.\nRules: https://example.org/rules\n\nNo cheating, <b>please</b>."
                .into(),
        ..PublicSettings::default()
    };
    store
        .set_public_settings(rig.alpha, listed, rig.now())
        .await
        .unwrap();
    rig.fake.with_snapshot(rig.alpha, |snapshot| {
        snapshot.state = ServerState::Running;
        snapshot.hosting_since = Some(rig.now() - SignedDuration::from_mins(95));
        snapshot.status = Some(ServerStatus {
            hostname: "Alpha".into(),
            version: "1.12".into(),
            map: "alps3".into(),
            game_type: "Objectives".into(),
            num_players: 1,
            max_players: 16,
            password: true,
            players: vec![QueryPlayer {
                name: "Player1".into(),
                score: 4,
                deaths: 1,
                ping: 42,
                team: 1,
            }],
            teams: vec![
                TeamScore {
                    name: "axis".into(),
                    score: 2,
                },
                TeamScore {
                    name: "allied".into(),
                    score: 5,
                },
            ],
            ..ServerStatus::default()
        });
    });
    let rollup = Rollup {
        resolution: Resolution::QuarterHour,
        start: rig.now() - SignedDuration::from_hours(2),
        values: BTreeMap::from([("players".to_owned(), Stat { avg: 2.5, max: 3.0 })]),
    };
    store
        .append_metrics(vec![MetricRow {
            series: hd2sm_web::live::server_series(rig.alpha),
            rollup,
        }])
        .await
        .unwrap();
    let router = site::router(Public::new(rig.fake.clone(), config));
    (rig, router)
}

fn config() -> PublicConfig {
    PublicConfig {
        address: Some("hd2.example.org".into()),
        ..PublicConfig::default()
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn listed_servers_show_and_nothing_carries_an_ip() {
    let (rig, router) = setup(config()).await;
    let mut bodies = Vec::new();

    let (status, headers, overview) = get(&router, "/", [203, 0, 113, 1]).await;
    assert_eq!(status, 200);
    for needle in [
        "Test server",
        "alps3",
        "1/16",
        "hd2.example.org:11001",
        "password",
        "up 1 h 35 min",
        "http-equiv=\"refresh\" content=\"10\"",
    ] {
        assert!(
            overview.contains(needle),
            "{needle} missing from the overview"
        );
    }
    assert!(!overview.contains("Bravo"), "bravo is hidden");
    assert!(!overview.contains("<script"), "no scripts");
    assert!(
        headers[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .unwrap()
            .contains("default-src 'none'")
    );
    bodies.push(overview);

    let (status, _, page) = get(&router, "/s/alpha", [203, 0, 113, 1]).await;
    assert_eq!(status, 200);
    for needle in [
        "Player1",
        "allied",
        "<a href=\"https://example.org/rules\" rel=\"nofollow noopener noreferrer\">",
        "No cheating, &#60;b&#62;please&#60;/b&#62;.",
        "Alps3</li>"
            .replace("</li>", " <span class=\"muted\">now</span></li>")
            .as_str(),
        "<polyline",
        "At most 3 at once.",
        "axis 2 · allied 5",
        "Respawn",
    ] {
        assert!(
            page.contains(needle),
            "{needle} missing from the server page"
        );
    }
    bodies.push(page);

    let (status, headers, json) = get(&router, "/api/public/servers", [203, 0, 113, 1]).await;
    assert_eq!(status, 200);
    assert_eq!(headers[header::ACCESS_CONTROL_ALLOW_ORIGIN], "*");
    let value: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(value["servers"][0]["slug"], "alpha");
    assert_eq!(value["servers"][0]["status"], "online");
    assert_eq!(value["servers"].as_array().unwrap().len(), 1);
    bodies.push(json);
    let (status, _, json) = get(&router, "/api/public/servers/alpha", [203, 0, 113, 1]).await;
    assert_eq!(status, 200);
    let value: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(value["players_now"][0]["side"], "allied");
    assert!(value["players_now"][0].get("ip").is_none());
    bodies.push(json);

    for body in &bodies {
        assert!(
            !body.contains(&PLAYER_IP.to_string()),
            "a player's address leaked"
        );
        assert_eq!(
            ipv4_in(body),
            None,
            "an address-like string in a public response"
        );
    }

    // Hidden and unknown servers are not there; unlisted ones only by link.
    for path in [
        "/s/bravo",
        "/s/nope",
        "/api/public/servers/bravo",
        "/nothing",
    ] {
        let (status, _, _) = get(&router, path, [203, 0, 113, 2]).await;
        assert_eq!(status, 404, "{path}");
    }
    rig.store()
        .set_public_settings(
            rig.bravo,
            PublicSettings {
                listing: Listing::Unlisted,
                ..PublicSettings::default()
            },
            rig.now(),
        )
        .await
        .unwrap();
    let fresh = site::router(Public::new(rig.fake.clone(), config()));
    let (status, _, _) = get(&fresh, "/s/bravo", [203, 0, 113, 3]).await;
    assert_eq!(status, 200, "unlisted: by link");
    let (_, _, overview) = get(&fresh, "/", [203, 0, 113, 3]).await;
    assert!(!overview.contains("Bravo"), "unlisted: not on the overview");
    assert_eq!(ipv4_in("version 1.12, map Alps3"), None);
    assert_eq!(
        ipv4_in("at 198.51.100.7:11001"),
        Some("198.51.100.7".into())
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn each_address_is_limited() {
    let (_rig, router) = setup(PublicConfig {
        requests_per_minute: 5,
        ..config()
    })
    .await;
    for _ in 0..5 {
        let (status, _, _) = get(&router, "/api/public/servers", [203, 0, 113, 7]).await;
        assert_eq!(status, 200);
    }
    let (status, headers, _) = get(&router, "/", [203, 0, 113, 7]).await;
    assert_eq!(status, 429);
    assert_eq!(headers[header::RETRY_AFTER], "12");
    let (status, _, _) = get(&router, "/", [203, 0, 113, 8]).await;
    assert_eq!(status, 200, "another address is not affected");
    let (status, headers, css) = get(&router, "/assets/site.css", [203, 0, 113, 9]).await;
    assert_eq!(status, 200);
    assert!(css.contains("prefers-color-scheme"));
    assert!(headers.contains_key(header::ETAG));
    let _ = Arc::new(());
}
