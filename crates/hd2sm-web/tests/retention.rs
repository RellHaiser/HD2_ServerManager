//! The retention settings and the purge by them (Phase 6f), and forgetting a player: what goes, what
//! stays, who may, and what the audit log keeps.

mod common;

use common::{PLAYER_IP, Rig};
use hd2sm_core::model::Actor;
use hd2sm_core::public::PublicAction;
use hd2sm_core::rbac::{Assignment, Role, Scope};
use hd2sm_core::retention::Retention;
use hd2sm_store::{NewAudit, NewEvent, Outcome, PlayerQuery};
use jiff::SignedDuration;
use serde_json::json;

async fn admin(rig: &Rig) -> common::Session {
    let id = rig
        .user("admin", vec![Assignment::installation_admin()])
        .await;
    rig.session(id, false).await
}

#[tokio::test(flavor = "multi_thread")]
async fn settings_are_checked_and_shown() {
    let rig = Rig::relaxed().await;
    let admin = admin(&rig).await;
    let reply = rig
        .call("GET", "/admin/api/settings/retention", Some(&admin), None)
        .await;
    assert_eq!(reply.json["visits_days"], 90);
    assert_eq!(reply.json["ips_days"], serde_json::Value::Null);
    for bad in [
        json!({ "visits_days": 0 }),
        json!({ "public_actions_days": 400 }),
        json!({ "metrics_minute_days": 30, "metrics_quarter_days": 20 }),
    ] {
        let reply = rig
            .call(
                "PUT",
                "/admin/api/settings/retention",
                Some(&admin),
                Some(bad.clone()),
            )
            .await;
        assert_eq!(reply.status, 400, "{bad}");
    }
    let reply = rig
        .call(
            "PUT",
            "/admin/api/settings/retention",
            Some(&admin),
            Some(json!({ "visits_days": 30, "ips_days": 7, "audit_days": 400 })),
        )
        .await;
    assert_eq!(reply.status, 200, "{}", reply.json);
    let stored = hd2sm_web::retention::settings(rig.store()).await.unwrap();
    assert_eq!(
        stored,
        Retention {
            visits_days: 30,
            ips_days: Some(7),
            audit_days: 400,
            ..Retention::default()
        }
    );
    let page = rig.raw("GET", "/admin/settings", Some(&admin)).await.1;
    assert!(page.contains("How long hd2sm keeps things"));
    assert!(page.contains(r#"name="ips_days" type="number" min="1" max="3650" value="7""#));
    assert!(page.contains("Forget a player"));
    let players = rig.raw("GET", "/admin/players", Some(&admin)).await.1;
    assert!(
        players.contains("30 days"),
        "the players page says how long"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn the_purge_follows_the_settings() {
    let rig = Rig::relaxed().await;
    let store = rig.store();
    let now = rig.now();
    let ago = |days: i64| now - SignedDuration::from_hours(days * 24);
    // A visit and events 20 days old, an audit entry and a public action 50 days old.
    store
        .player_joined(rig.alpha, "Old".into(), Some(PLAYER_IP), Some(1), ago(20))
        .await
        .unwrap();
    store
        .player_left(rig.alpha, "Old".into(), Some(PLAYER_IP), ago(20))
        .await
        .unwrap();
    store
        .append_events(vec![NewEvent {
            server: Some(rig.alpha),
            at: ago(20),
            kind: "player_joined".into(),
            data: json!({ "name": "Old", "ip": PLAYER_IP }),
        }])
        .await
        .unwrap();
    store
        .append_audit(NewAudit::new(ago(50), Actor::System, "old.entry"))
        .await
        .unwrap();
    store
        .record_public_action(
            rig.alpha,
            PublicAction::NextMap,
            "hash".into(),
            Outcome::Done,
            String::new(),
            ago(50),
        )
        .await
        .unwrap();

    // The defaults keep all of it.
    let purged = hd2sm_web::retention::purge(store, &Retention::default(), now)
        .await
        .unwrap();
    assert_eq!(purged.visits + purged.events + purged.audit, 0);
    assert_eq!(purged.public_actions, 1, "public actions: 30 days");

    // IPs after 10 days: the visit and event stay without them.
    let ips = Retention {
        ips_days: Some(10),
        ..Retention::default()
    };
    let purged = hd2sm_web::retention::purge(store, &ips, now).await.unwrap();
    assert_eq!((purged.ips_in_visits, purged.ips_in_events), (1, 1));
    let visits = store.player_sessions(PlayerQuery::default()).await.unwrap();
    assert_eq!(visits.len(), 1);
    assert_eq!(visits[0].ip, None);

    // Shorter keeping: they go.
    let short = Retention {
        visits_days: 10,
        events_days: 10,
        audit_days: 30,
        ..Retention::default()
    };
    let purged = hd2sm_web::retention::purge(store, &short, now)
        .await
        .unwrap();
    assert_eq!((purged.visits, purged.events, purged.audit), (1, 1, 1));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_player_can_be_forgotten_by_those_who_see_ips_everywhere() {
    let rig = Rig::relaxed().await;
    let admin = admin(&rig).await;
    rig.store()
        .player_joined(
            rig.alpha,
            "Player1".into(),
            Some(PLAYER_IP),
            Some(3),
            rig.now(),
        )
        .await
        .unwrap();
    rig.player_event(rig.alpha).await;
    for bad in [
        json!({}),
        json!({ "name": "  " }),
        json!({ "ip": "not an address" }),
    ] {
        let reply = rig
            .call(
                "POST",
                "/admin/api/players/forget",
                Some(&admin),
                Some(bad.clone()),
            )
            .await;
        assert_eq!(reply.status, 400, "{bad}");
    }
    // A server admin sees IPs on one server only: not enough.
    let server_admin = rig
        .user(
            "sadmin",
            vec![Assignment::new(Role::ServerAdmin, Scope::Server(rig.alpha)).unwrap()],
        )
        .await;
    let server_admin = rig.session(server_admin, false).await;
    let reply = rig
        .call(
            "POST",
            "/admin/api/players/forget",
            Some(&server_admin),
            Some(json!({ "ip": PLAYER_IP.to_string() })),
        )
        .await;
    assert_eq!(reply.status, 403);

    let reply = rig
        .call(
            "POST",
            "/admin/api/players/forget",
            Some(&admin),
            Some(json!({ "ip": PLAYER_IP.to_string() })),
        )
        .await;
    assert_eq!(reply.status, 200, "{}", reply.json);
    assert_eq!(reply.json["visits"], 1);
    assert_eq!(reply.json["events"], 1);
    assert!(
        rig.store()
            .player_sessions(PlayerQuery::default())
            .await
            .unwrap()
            .is_empty()
    );
    let audit = rig
        .store()
        .audit(hd2sm_store::AuditQuery {
            limit: 10,
            ..Default::default()
        })
        .await
        .unwrap();
    let entry = audit.iter().find(|a| a.action == "players.forget").unwrap();
    assert_eq!(entry.detail["by_ip"], true);
    assert!(
        !entry.detail.to_string().contains(&PLAYER_IP.to_string()),
        "no address in the audit log"
    );
}
