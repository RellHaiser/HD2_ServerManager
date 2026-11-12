//! The whitelist and clan mode through the admin API and pages: entries per server, who may change them,
//! and the profile's "who may play" settings sent the way the profile form sends them.

mod common;

use std::sync::atomic::Ordering;

use common::{Rig, Session};
use hd2sm_core::access::Side;
use hd2sm_core::rbac::{Assignment, Role, Scope};
use serde_json::json;

fn assign(role: Role, scope: Scope) -> Assignment {
    Assignment::new(role, scope).unwrap()
}

async fn as_user(rig: &Rig, name: &str, roles: Vec<Assignment>) -> Session {
    let id = rig.user(name, roles).await;
    rig.session(id, true).await
}

#[tokio::test(flavor = "multi_thread")]
async fn whitelist_entries_are_server_configuration() {
    let rig = Rig::relaxed().await;
    let admin = as_user(&rig, "admin", vec![Assignment::installation_admin()]).await;
    let server_admin = as_user(
        &rig,
        "sadmin",
        vec![assign(Role::ServerAdmin, Scope::Server(rig.alpha))],
    )
    .await;
    let operator = as_user(
        &rig,
        "operator",
        vec![assign(Role::ServerOperator, Scope::Server(rig.alpha))],
    )
    .await;

    let changes_before = rig.fake.servers_changed.load(Ordering::SeqCst);
    let tag = rig
        .call(
            "POST",
            "/admin/api/servers/alpha/whitelist",
            Some(&server_admin),
            Some(json!({ "name": "[TAG]", "contains": true, "note": "the clan" })),
        )
        .await;
    assert_eq!(tag.status, 201, "{}", tag.json);
    assert_eq!(tag.json["name"]["mode"], "contains");
    let by_ip = rig
        .call(
            "POST",
            "/admin/api/servers/alpha/whitelist",
            Some(&admin),
            Some(json!({ "ip": "198.51.100.0/24", "name": "" })),
        )
        .await;
    assert_eq!(by_ip.status, 201, "{}", by_ip.json);
    assert!(rig.fake.servers_changed.load(Ordering::SeqCst) > changes_before);
    for bad in [
        json!({ "note": "nothing to match" }),
        json!({ "ip": "not an ip" }),
        json!({ "name": "ab", "contains": true }),
    ] {
        let refused = rig
            .call(
                "POST",
                "/admin/api/servers/alpha/whitelist",
                Some(&admin),
                Some(bad.clone()),
            )
            .await;
        assert_eq!(refused.status, 400, "{bad}");
    }

    let list = rig
        .call(
            "GET",
            "/admin/api/servers/alpha/whitelist",
            Some(&server_admin),
            None,
        )
        .await;
    assert_eq!(list.json.as_array().unwrap().len(), 2);
    assert_eq!(list.json[1]["ip"], "198.51.100.0/24");
    let none = rig
        .call(
            "GET",
            "/admin/api/servers/bravo/whitelist",
            Some(&admin),
            None,
        )
        .await;
    assert!(none.json.as_array().unwrap().is_empty(), "per server");

    // Without server.config: refused; another server: hidden.
    let refused = rig
        .call(
            "GET",
            "/admin/api/servers/alpha/whitelist",
            Some(&operator),
            None,
        )
        .await;
    assert_eq!(refused.status, 403);
    let hidden = rig
        .call(
            "GET",
            "/admin/api/servers/bravo/whitelist",
            Some(&server_admin),
            None,
        )
        .await;
    assert_eq!(hidden.status, 404);

    let id = tag.json["id"].as_i64().unwrap();
    let wrong_server = rig
        .call(
            "DELETE",
            &format!("/admin/api/servers/bravo/whitelist/{id}"),
            Some(&admin),
            None,
        )
        .await;
    assert_eq!(wrong_server.status, 404);
    let removed = rig
        .call(
            "DELETE",
            &format!("/admin/api/servers/alpha/whitelist/{id}"),
            Some(&admin),
            None,
        )
        .await;
    assert_eq!(removed.status, 200);
    let again = rig
        .call(
            "DELETE",
            &format!("/admin/api/servers/alpha/whitelist/{id}"),
            Some(&admin),
            None,
        )
        .await;
    assert_eq!(again.status, 404);
    let actions = rig.audit_actions().await;
    assert!(actions.contains(&"whitelist.add".to_owned()));
    assert!(actions.contains(&"whitelist.remove".to_owned()));

    // The Settings tab shows the list and the form.
    let (status, html) = rig
        .raw("GET", "/admin/servers/alpha/settings", Some(&admin))
        .await;
    assert_eq!(status, 200);
    assert!(html.contains("id=\"whitelist\""));
    assert!(html.contains(">198.51.100.0/24<"));
    assert!(html.contains("hx-post=\"/admin/api/servers/alpha/whitelist\""));
}

#[tokio::test(flavor = "multi_thread")]
async fn profiles_carry_the_whitelist_switch_and_clan_mode() {
    let rig = Rig::relaxed().await;
    let admin = as_user(&rig, "admin", vec![Assignment::installation_admin()]).await;
    let id = rig.add_profile(rig.alpha, "Main").await;
    let path = format!("/admin/api/servers/alpha/profiles/{id}");

    // As the form sends it: flat clan fields.
    let saved = rig
        .call(
            "PUT",
            &path,
            Some(&admin),
            Some(json!({
                "whitelist_only": true,
                "clan_enabled": true,
                "clan_tag": "=XX=",
                "clan_side": "allied",
                "clan_grace_seconds": 45
            })),
        )
        .await;
    assert_eq!(saved.status, 200, "{}", saved.json);
    let stored = rig
        .store()
        .profile(hd2sm_core::model::ProfileId(id))
        .await
        .unwrap()
        .profile;
    assert!(stored.whitelist_only);
    let clan = stored.clan.unwrap();
    assert_eq!(
        (clan.tag.as_str(), clan.side, clan.grace_seconds),
        ("=XX=", Side::Allied, 45)
    );

    let shown = rig.call("GET", &path, Some(&admin), None).await;
    assert_eq!(shown.json["clan"]["tag"], "=XX=");
    let (_, html) = rig
        .raw(
            "GET",
            &format!("/admin/servers/alpha/profiles/{id}"),
            Some(&admin),
        )
        .await;
    assert!(html.contains("name=\"whitelist_only\" data-bool checked"));
    assert!(html.contains("name=\"clan_enabled\" data-bool checked"));
    assert!(html.contains("value=\"=XX=\""));
    assert!(html.contains("<option value=\"allied\" selected>"));

    let bad = rig
        .call(
            "PUT",
            &path,
            Some(&admin),
            Some(json!({ "clan_enabled": true, "clan_tag": "x", "clan_side": "axis" })),
        )
        .await;
    assert_eq!(bad.status, 400);
    assert!(
        bad.json["error"].as_str().unwrap_or("").contains("clan"),
        "{}",
        bad.json
    );

    let off = rig
        .call(
            "PUT",
            &path,
            Some(&admin),
            Some(json!({ "clan_enabled": false, "clan_tag": "" })),
        )
        .await;
    assert_eq!(off.status, 200, "{}", off.json);
    let stored = rig
        .store()
        .profile(hd2sm_core::model::ProfileId(id))
        .await
        .unwrap()
        .profile;
    assert_eq!(stored.clan, None);
    assert!(
        !off.json["effect"].is_null(),
        "the effect on the server: {}",
        off.json
    );
}
