//! Metrics, the event stream and the doctor through the admin API: history at each range, the stream
//! showing each user only what they may see and ending with the session, and the doctor's checks.

mod common;

use std::time::Duration;

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, header};
use common::{CLIENT, Rig, Session};
use hd2sm_core::doctor::{Check, Status};
use hd2sm_core::rbac::{Assignment, Role, Scope};
use hd2sm_supervisor::{Event, EventKind, ServerState};
use hd2sm_web::admin::session::COOKIE;
use jiff::SignedDuration;
use serde_json::{Value, json};
use tower::ServiceExt;

async fn admin(rig: &Rig) -> Session {
    let id = rig
        .user("root", vec![Assignment::installation_admin()])
        .await;
    rig.session(id, false).await
}

#[tokio::test(flavor = "multi_thread")]
async fn history_comes_from_memory_then_from_rollups() {
    let rig = Rig::relaxed().await;
    let me = admin(&rig).await;
    // Ten minutes of samples, one every 5 s.
    for i in 0..120 {
        rig.sample(&[("cpu", f64::from(i % 10)), ("memory_used_mb", 1000.0)])
            .await;
        rig.advance(SignedDuration::from_secs(5));
    }
    let hour = rig
        .call(
            "GET",
            "/admin/api/servers/alpha/metrics?range=1h",
            Some(&me),
            None,
        )
        .await;
    assert_eq!(hour.status, 200, "{}", hour.json);
    assert_eq!(hour.json["step_seconds"], 5);
    assert_eq!(hour.json["times"].as_array().unwrap().len(), 120);
    assert_eq!(hour.json["values"]["cpu"][0], 12.5);
    assert_eq!(hour.json["values"]["up"][119], 1.0);
    assert_eq!(hour.json["max"], Value::Null);

    let day = rig
        .call("GET", "/admin/api/host/metrics?range=24h", Some(&me), None)
        .await;
    assert_eq!(day.json["step_seconds"], 60);
    let minutes = day.json["times"].as_array().unwrap().len();
    assert!((9..=10).contains(&minutes), "finished minutes: {minutes}");
    // The second minute holds samples 12..24: values 2..=9, then 0..=3.
    let average = day.json["values"]["cpu"][1].as_f64().unwrap();
    assert!((average - 50.0 / 12.0).abs() < 1e-9, "{average}");
    assert_eq!(day.json["max"]["cpu"][1], 9.0);
    assert_eq!(day.json["values"]["memory_used_mb"][0], 1000.0);

    let bad = rig
        .call("GET", "/admin/api/host/metrics?range=1y", Some(&me), None)
        .await;
    assert_eq!(bad.status, 400);
    assert_eq!(
        rig.admin.live().latest("host").unwrap()["memory_used_mb"],
        1000.0
    );
}

/// The next server-sent event's name and data, if one comes within a second.
async fn next_event(body: &mut axum::body::BodyDataStream) -> Option<(String, Value)> {
    use futures_util::StreamExt;
    let mut text = String::new();
    loop {
        let chunk = tokio::time::timeout(Duration::from_secs(1), body.next())
            .await
            .ok()??
            .ok()?;
        text.push_str(&String::from_utf8_lossy(&chunk));
        if let Some(end) = text.find("\n\n") {
            let frame = &text[..end];
            let name = frame
                .lines()
                .find_map(|l| l.strip_prefix("event: "))
                .unwrap_or("message")
                .to_owned();
            let data = frame
                .lines()
                .find_map(|l| l.strip_prefix("data: "))
                .and_then(|d| serde_json::from_str(d).ok())
                .unwrap_or(Value::Null);
            return Some((name, data));
        }
    }
}

async fn open_stream(rig: &Rig, session: &Session) -> axum::body::BodyDataStream {
    let mut request = Request::builder()
        .uri("/admin/api/stream")
        .header(header::HOST, "admin.test")
        .header(header::COOKIE, format!("{COOKIE}={}", session.token))
        .body(Body::empty())
        .unwrap();
    request
        .extensions_mut()
        .insert(ConnectInfo(std::net::SocketAddr::from((CLIENT, 50_000))));
    let response = rig.router.clone().oneshot(request).await.unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(response.headers()["content-type"], "text/event-stream");
    response.into_body().into_data_stream()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_stream_shows_only_what_the_user_may_see() {
    let rig = Rig::relaxed().await;
    let viewer_id = rig
        .user(
            "viewer",
            vec![Assignment::new(Role::Viewer, Scope::Server(rig.alpha)).unwrap()],
        )
        .await;
    let viewer = rig.session(viewer_id, false).await;
    let everything = admin(&rig).await;
    let mut narrow = open_stream(&rig, &viewer).await;
    let mut wide = open_stream(&rig, &everything).await;

    rig.sample(&[("cpu", 50.0)]).await;
    let (name, data) = next_event(&mut narrow).await.expect("a metrics event");
    assert_eq!(name, "metrics");
    let series: Vec<&String> = data["series"].as_object().unwrap().keys().collect();
    assert_eq!(
        series,
        [&format!("server:{}", rig.alpha.0)],
        "only alpha, no host"
    );
    let (_, data) = next_event(&mut wide).await.unwrap();
    assert_eq!(
        data["series"].as_object().unwrap().len(),
        3,
        "host, alpha, bravo"
    );
    assert_eq!(data["series"]["host"]["cpu"], 50.0);
    assert!(data["at"].is_i64(), "Unix seconds");

    let state = |server| Event {
        server,
        at: rig.now(),
        kind: EventKind::StateChanged {
            from: ServerState::Running,
            to: ServerState::Stopping,
        },
    };
    rig.admin.live().event(&state(rig.bravo));
    rig.admin.live().event(&state(rig.alpha));
    let (name, data) = next_event(&mut narrow).await.unwrap();
    assert_eq!(name, "event");
    assert_eq!(data["server"], rig.alpha.0, "bravo's event was not sent");
    assert_eq!(data["kind"], "state_changed");

    // Roles apply at the next sample; a deleted session ends the stream.
    rig.store()
        .set_assignments(viewer_id, vec![], rig.now())
        .await
        .unwrap();
    rig.sample(&[]).await;
    assert!(
        next_event(&mut narrow).await.is_none(),
        "no roles: nothing to see"
    );
    rig.store()
        .delete_sessions_of(viewer_id, None)
        .await
        .unwrap();
    rig.sample(&[]).await;
    let (name, _) = next_event(&mut narrow).await.unwrap();
    assert_eq!(name, "signed_out");
    assert!(next_event(&mut narrow).await.is_none(), "and it ends");
}

#[tokio::test(flavor = "multi_thread")]
async fn the_doctor_reports_the_host_checks() {
    let checks = vec![
        Check::new("host", "DirectPlay", Status::Ok, "installed"),
        Check::new(
            "alpha",
            "Ports",
            Status::Problem,
            "UDP 11001 in use by another program",
        )
        .fix("stop that program"),
    ];
    let rig = Rig::with_checks(checks).await;
    let me = admin(&rig).await;
    let reply = rig.call("GET", "/admin/api/doctor", Some(&me), None).await;
    assert_eq!(reply.status, 200);
    assert_eq!(reply.json["checks"][1]["status"], "problem");
    assert_eq!(reply.json["checks"][1]["fix"], "stop that program");
    let (status, page) = rig.raw("GET", "/admin/doctor", Some(&me)).await;
    assert_eq!(status, 200);
    assert!(page.contains("1 problem(s) and 0 warning(s)"));
    assert!(page.contains("Fix: stop that program"));

    let plain = Rig::relaxed().await;
    let me = admin(&plain).await;
    let none = plain
        .call("GET", "/admin/api/doctor", Some(&me), None)
        .await;
    assert_eq!(none.json, json!({ "checks": [] }));
}
