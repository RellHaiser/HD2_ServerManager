//! Restarting when empty, calling a restart off, and restarting every server (Phase 6b), through the admin
//! API against the stand-in backend: what reaches the supervisor, the refusals, the schedules, the pages.

mod common;

use common::Rig;
use hd2sm_core::rbac::{Assignment, Role, Scope};
use hd2sm_core::schedule::RestartAllTimer;
use hd2sm_supervisor::{PendingRestartView, RestartReason, ServerState};
use hd2sm_web::jobs::{Job, JobKind, JobState};
use jiff::tz::TimeZone;
use serde_json::json;

fn sent(rig: &Rig) -> Vec<String> {
    rig.fake
        .sent
        .lock()
        .unwrap()
        .iter()
        .map(|(_, c)| c.clone())
        .collect()
}

async fn admin(rig: &Rig) -> common::Session {
    let id = rig
        .user("admin", vec![Assignment::installation_admin()])
        .await;
    rig.session(id, false).await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_restart_can_wait_for_the_server_to_empty_and_be_called_off() {
    let rig = Rig::relaxed().await;
    let admin = admin(&rig).await;
    for minutes in [0, 241] {
        let reply = rig
            .call(
                "POST",
                "/admin/api/servers/alpha/restart-when-empty",
                Some(&admin),
                Some(json!({ "max_wait_minutes": minutes })),
            )
            .await;
        assert_eq!(reply.status, 400, "{minutes}");
    }
    let reply = rig
        .call(
            "POST",
            "/admin/api/servers/alpha/restart-when-empty",
            Some(&admin),
            Some(json!({ "max_wait_minutes": 30 })),
        )
        .await;
    assert_eq!(reply.status, 202, "{}", reply.json);
    assert_eq!(
        sent(&rig),
        [
            "PlanRestart(PlannedRestart { at: 2026-11-11T12:00:00Z, wait_for_empty: Some(1800s), \
          announce: true, reason: Requested })"
        ]
    );
    assert!(
        rig.audit_actions()
            .await
            .contains(&"server.restart_when_empty".to_owned())
    );

    // Only for a server running a game.
    rig.fake
        .with_snapshot(rig.bravo, |s| s.state = ServerState::Stopped);
    let reply = rig
        .call(
            "POST",
            "/admin/api/servers/bravo/restart-when-empty",
            Some(&admin),
            Some(json!({ "max_wait_minutes": 30 })),
        )
        .await;
    assert_eq!(reply.status, 409, "{}", reply.json);

    // Calling off: only when there is something to call off.
    let reply = rig
        .call(
            "POST",
            "/admin/api/servers/alpha/cancel-restart",
            Some(&admin),
            None,
        )
        .await;
    assert_eq!(reply.status, 409);
    let now = rig.now();
    rig.fake.with_snapshot(rig.alpha, |s| {
        s.pending_restart = Some(PendingRestartView {
            reason: RestartReason::Requested,
            at: now,
            deadline: now + jiff::SignedDuration::from_mins(30),
            scheduled: false,
            announced: false,
        });
    });
    let page = rig.raw("GET", "/admin/f/servers", Some(&admin)).await.1;
    assert!(
        page.contains("Restart as soon as nobody is playing, by"),
        "{page}"
    );
    assert!(page.contains("Call off the restart"));
    assert!(page.contains("Restart when empty"));
    let reply = rig
        .call(
            "POST",
            "/admin/api/servers/alpha/cancel-restart",
            Some(&admin),
            None,
        )
        .await;
    assert_eq!(reply.status, 202, "{}", reply.json);
    assert_eq!(sent(&rig).last().unwrap(), "CancelRestart");
    assert!(
        rig.audit_actions()
            .await
            .contains(&"server.restart_cancelled".to_owned())
    );

    // Not while a rebuild runs.
    rig.admin
        .jobs()
        .begin(
            rig.alpha,
            Job::new(JobKind::Rebuild, JobState::Waiting, "x".into(), now),
        )
        .unwrap();
    let reply = rig
        .call(
            "POST",
            "/admin/api/servers/alpha/restart-when-empty",
            Some(&admin),
            Some(json!({ "max_wait_minutes": 30 })),
        )
        .await;
    assert_eq!(reply.status, 409);
}

#[tokio::test(flavor = "multi_thread")]
async fn restart_all_goes_one_server_after_another() {
    let rig = Rig::relaxed().await;
    let admin = admin(&rig).await;
    let reply = rig
        .call(
            "POST",
            "/admin/api/restart-all",
            Some(&admin),
            Some(json!({})),
        )
        .await;
    assert_eq!(reply.status, 200, "{}", reply.json);
    assert_eq!(reply.json["servers"], json!(["alpha", "bravo"]));
    assert_eq!(
        sent(&rig),
        [
            "PlanRestart(PlannedRestart { at: 2026-11-11T12:00:00Z, wait_for_empty: None, announce: true, \
             reason: Requested })",
            "PlanRestart(PlannedRestart { at: 2026-11-11T12:00:30Z, wait_for_empty: None, announce: true, \
             reason: Requested })"
        ]
    );
    // Waiting for each to empty; a server being rebuilt and one not running are left out.
    rig.fake.sent.lock().unwrap().clear();
    rig.admin
        .jobs()
        .begin(
            rig.alpha,
            Job::new(JobKind::Rebuild, JobState::Waiting, "x".into(), rig.now()),
        )
        .unwrap();
    let reply = rig
        .call(
            "POST",
            "/admin/api/restart-all",
            Some(&admin),
            Some(json!({ "when_empty_minutes": 20 })),
        )
        .await;
    assert_eq!(reply.json["servers"], json!(["bravo"]));
    assert_eq!(
        sent(&rig),
        [
            "PlanRestart(PlannedRestart { at: 2026-11-11T12:00:00Z, wait_for_empty: Some(1200s), \
          announce: true, reason: Requested })"
        ]
    );
    rig.fake
        .with_snapshot(rig.bravo, |s| s.state = ServerState::Unresponsive);
    let reply = rig
        .call("POST", "/admin/api/restart-all", Some(&admin), None)
        .await;
    assert_eq!(reply.json["servers"], json!([]));

    // Only for those who control every server.
    let operator = rig
        .user(
            "operator",
            vec![Assignment::new(Role::ServerOperator, Scope::Server(rig.alpha)).unwrap()],
        )
        .await;
    let operator = rig.session(operator, false).await;
    let reply = rig
        .call("POST", "/admin/api/restart-all", Some(&operator), None)
        .await;
    assert_eq!(reply.status, 403);
    let page = rig.raw("GET", "/admin/", Some(&operator)).await.1;
    assert!(!page.contains("Restart every server"));
    let page = rig.raw("GET", "/admin/", Some(&admin)).await.1;
    assert!(page.contains("Restart every server"));
    assert!(page.contains("Restart all when empty"));
}

#[tokio::test(flavor = "multi_thread")]
async fn scheduled_restart_all_starts_once_ahead_of_its_time() {
    let rig = Rig::relaxed().await;
    let admin = admin(&rig).await;
    let reply = rig
        .call(
            "POST",
            "/admin/api/restart-all/schedules",
            Some(&admin),
            Some(json!({
                "kind": "daily", "at": "12:04",
                "days": ["monday", "tuesday", "wednesday", "thursday", "friday", "saturday", "sunday"],
                "wait_for_empty_minutes": 10, "announce": true
            })),
        )
        .await;
    assert_eq!(reply.status, 201, "{}", reply.json);
    let list = rig
        .call(
            "GET",
            "/admin/api/restart-all/schedules",
            Some(&admin),
            None,
        )
        .await;
    assert!(
        list.json["schedules"][0]["text"]
            .as_str()
            .unwrap()
            .starts_with("At 12:04 (every day)"),
        "{}",
        list.json
    );
    let page = rig.raw("GET", "/admin/", Some(&admin)).await.1;
    assert!(page.contains("At 12:04 (every day)"));

    // The clock says 12:00: within the five minutes before 12:04.
    let mut timer = RestartAllTimer::new(rig.now());
    let servers = rig.admin.restart_all_tick(&mut timer, &TimeZone::UTC).await;
    assert_eq!(servers, Some(vec!["alpha".to_owned(), "bravo".to_owned()]));
    assert_eq!(
        sent(&rig),
        [
            "PlanRestart(PlannedRestart { at: 2026-11-11T12:04:00Z, wait_for_empty: Some(600s), \
             announce: true, reason: Scheduled })",
            "PlanRestart(PlannedRestart { at: 2026-11-11T12:04:30Z, wait_for_empty: Some(600s), \
             announce: true, reason: Scheduled })"
        ]
    );
    assert_eq!(
        rig.admin.restart_all_tick(&mut timer, &TimeZone::UTC).await,
        None,
        "once"
    );
    assert!(
        rig.audit_actions()
            .await
            .contains(&"servers.restart_all".to_owned())
    );

    let reply = rig
        .call(
            "DELETE",
            "/admin/api/restart-all/schedules/0",
            Some(&admin),
            None,
        )
        .await;
    assert_eq!(reply.status, 200, "{}", reply.json);
    assert_eq!(reply.json["schedules"], json!([]));
    let reply = rig
        .call(
            "DELETE",
            "/admin/api/restart-all/schedules/0",
            Some(&admin),
            None,
        )
        .await;
    assert_eq!(reply.status, 404);
}
