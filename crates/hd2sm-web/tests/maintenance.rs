//! Maintenance through the admin API (Phase 6c): by hand and weekly, per server and for every server, what
//! reaches the store and the supervisor, the pages, and the public site standing down.

mod common;

use std::sync::atomic::Ordering;

use common::Rig;
use hd2sm_core::rbac::Assignment;
use serde_json::json;

async fn admin(rig: &Rig) -> common::Session {
    let id = rig
        .user("admin", vec![Assignment::installation_admin()])
        .await;
    rig.session(id, false).await
}

#[tokio::test(flavor = "multi_thread")]
async fn maintenance_by_hand_and_every_week() {
    let rig = Rig::relaxed().await;
    let admin = admin(&rig).await;
    for minutes in [0, 1441] {
        let reply = rig
            .call(
                "POST",
                "/admin/api/servers/alpha/maintenance",
                Some(&admin),
                Some(json!({ "minutes": minutes })),
            )
            .await;
        assert_eq!(reply.status, 400, "{minutes}");
    }
    let changes = rig.fake.servers_changed.load(Ordering::SeqCst);
    let reply = rig
        .call(
            "POST",
            "/admin/api/servers/alpha/maintenance",
            Some(&admin),
            Some(json!({ "minutes": 90 })),
        )
        .await;
    assert_eq!(reply.status, 200, "{}", reply.json);
    assert_eq!(reply.json["until"], "2026-11-11T13:30:00Z");
    assert_eq!(
        reply.json["under_maintenance_until"],
        "2026-11-11T13:30:00Z"
    );
    assert_eq!(
        rig.fake.servers_changed.load(Ordering::SeqCst),
        changes + 1,
        "the supervisor is told at once"
    );
    assert!(
        rig.audit_actions()
            .await
            .contains(&"server.maintenance_start".to_owned())
    );
    assert_eq!(
        rig.store()
            .server_maintenance(rig.alpha)
            .await
            .unwrap()
            .until,
        Some("2026-11-11T13:30:00Z".parse().unwrap())
    );

    // Weekly windows: checked, listed in words, removed by index.
    for body in [
        json!({ "days": ["someday"], "start": "02:00", "minutes": 60 }),
        json!({ "days": ["sunday"], "start": "25:00", "minutes": 60 }),
        json!({ "days": ["sunday"], "start": "02:00", "minutes": 0 }),
        json!({ "days": [], "start": "02:00", "minutes": 60 }),
    ] {
        let reply = rig
            .call(
                "POST",
                "/admin/api/servers/alpha/maintenance/windows",
                Some(&admin),
                Some(body.clone()),
            )
            .await;
        assert_eq!(reply.status, 400, "{body}: {}", reply.json);
    }
    let reply = rig
        .call(
            "POST",
            "/admin/api/servers/alpha/maintenance/windows",
            Some(&admin),
            Some(json!({ "days": ["sunday"], "start": "23:00", "minutes": 120 })),
        )
        .await;
    assert_eq!(reply.status, 201, "{}", reply.json);
    assert_eq!(reply.json["windows"][0]["text"], "Sun at 23:00 for 2 h");
    let page = rig
        .raw("GET", "/admin/servers/alpha/settings", Some(&admin))
        .await
        .1;
    assert!(page.contains("Maintenance windows"));
    assert!(page.contains("Sun at 23:00 for 2 h"));
    let reply = rig
        .call(
            "DELETE",
            "/admin/api/servers/alpha/maintenance/windows/3",
            Some(&admin),
            None,
        )
        .await;
    assert_eq!(reply.status, 404);

    // Ending the one set by hand keeps the windows.
    let reply = rig
        .call(
            "DELETE",
            "/admin/api/servers/alpha/maintenance",
            Some(&admin),
            None,
        )
        .await;
    assert_eq!(reply.status, 200);
    assert_eq!(reply.json["until"], serde_json::Value::Null);
    assert_eq!(reply.json["windows"].as_array().unwrap().len(), 1);

    // Every server: on top of each one's own, in its spec.
    let reply = rig
        .call(
            "POST",
            "/admin/api/maintenance",
            Some(&admin),
            Some(json!({ "minutes": 30 })),
        )
        .await;
    assert_eq!(reply.status, 200, "{}", reply.json);
    let bravo = rig
        .call(
            "GET",
            "/admin/api/servers/bravo/maintenance",
            Some(&admin),
            None,
        )
        .await;
    assert_eq!(bravo.json["until"], serde_json::Value::Null, "not its own");
    assert_eq!(
        bravo.json["under_maintenance_until"], "2026-11-11T12:30:00Z",
        "but every server's"
    );
    let page = rig.raw("GET", "/admin/", Some(&admin)).await.1;
    assert!(page.contains("Maintenance on every server"));
    assert!(page.contains("End maintenance"));
    let reply = rig
        .call(
            "POST",
            "/admin/api/maintenance/windows",
            Some(&admin),
            Some(json!({ "days": ["monday", "friday"], "start": "04:30", "minutes": 45 })),
        )
        .await;
    assert_eq!(
        reply.json["windows"][0]["text"],
        "Mon, Fri at 04:30 for 45 min"
    );
    let reply = rig
        .call("DELETE", "/admin/api/maintenance", Some(&admin), None)
        .await;
    assert_eq!(reply.json["until"], serde_json::Value::Null);
    assert!(
        rig.audit_actions()
            .await
            .contains(&"maintenance.window_add".to_owned())
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_server_page_says_so_and_offers_to_end_it() {
    let rig = Rig::relaxed().await;
    let admin = admin(&rig).await;
    let page = rig.raw("GET", "/admin/f/servers", Some(&admin)).await.1;
    assert!(page.contains("Start maintenance"));
    assert!(!page.contains("Under maintenance until"));
    let until = rig.now() + jiff::SignedDuration::from_mins(45);
    rig.fake
        .with_snapshot(rig.alpha, |s| s.maintenance_until = Some(until));
    let page = rig.raw("GET", "/admin/f/servers", Some(&admin)).await.1;
    assert!(page.contains("Under maintenance until"), "{page}");
    assert!(page.contains("End maintenance"));
}
