//! A server's public page settings through the admin API and its *Public page* tab (Phase 5a).

mod common;

use common::Rig;
use hd2sm_core::rbac::{Assignment, Role, Scope};
use serde_json::json;

#[tokio::test(flavor = "multi_thread")]
async fn public_settings_start_hidden_and_change_field_by_field() {
    let rig = Rig::relaxed().await;
    let admin = rig
        .user(
            "sa",
            vec![Assignment::new(Role::ServerAdmin, Scope::Server(rig.alpha)).unwrap()],
        )
        .await;
    let admin = rig.session(admin, false).await;
    let reply = rig
        .call("GET", "/admin/api/servers/alpha/public", Some(&admin), None)
        .await;
    assert_eq!(reply.status, 200, "{}", reply.json);
    assert_eq!(reply.json["listing"], "hidden");
    assert_eq!(reply.json["self_service"]["restart"], false);
    assert_eq!(reply.json["self_service"]["per_ip_per_hour"], 3);

    let reply = rig
        .call(
            "PUT",
            "/admin/api/servers/alpha/public",
            Some(&admin),
            Some(json!({ "listing": "listed", "description": " Hello\n\nhttps://example.org ", "next_map": true })),
        )
        .await;
    assert_eq!(reply.status, 200, "{}", reply.json);
    assert_eq!(reply.json["listing"], "listed");
    assert_eq!(reply.json["description"], "Hello\n\nhttps://example.org");
    assert_eq!(reply.json["self_service"]["next_map"], true);
    let reply = rig
        .call(
            "PUT",
            "/admin/api/servers/alpha/public",
            Some(&admin),
            Some(json!({ "restart_cooldown_minutes": 30 })),
        )
        .await;
    assert_eq!(reply.json["self_service"]["restart_cooldown_minutes"], 30);
    assert_eq!(reply.json["listing"], "listed", "fields left out stay");
    for bad in [
        json!({ "per_ip_per_hour": 0 }),
        json!({ "listing": "secret" }),
        json!({ "colour": "red" }),
    ] {
        let reply = rig
            .call(
                "PUT",
                "/admin/api/servers/alpha/public",
                Some(&admin),
                Some(bad.clone()),
            )
            .await;
        assert!(reply.status.is_client_error(), "{bad}: {}", reply.status);
    }
    assert!(
        rig.audit_actions()
            .await
            .iter()
            .any(|a| a == "server.public")
    );

    let (status, html) = rig
        .raw("GET", "/admin/servers/alpha/public", Some(&admin))
        .await;
    assert_eq!(status, 200);
    for needle in [
        "<option value=\"listed\" selected>",
        "name=\"next_map\" data-bool checked",
        "value=\"30\"",
        "href=\"/admin/servers/alpha/public\" class=\"current\"",
    ] {
        assert!(html.contains(needle), "{needle} missing");
    }
    let reply = rig
        .call("GET", "/admin/api/servers/bravo/public", Some(&admin), None)
        .await;
    assert_eq!(reply.status, 404, "bravo is not theirs to see");
}
