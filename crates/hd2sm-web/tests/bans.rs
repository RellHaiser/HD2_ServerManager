//! The ban workflow through the admin API and the bans page: extending, making permanent, the
//! "expiring" list, ends given as a date, the reason picker, and who may do what.

mod common;

use common::{Rig, Session};
use hd2sm_core::bans::BanScope;
use hd2sm_core::rbac::{Assignment, Role, Scope};
use jiff::{SignedDuration, Timestamp};
use serde_json::{Value, json};

fn assign(role: Role, scope: Scope) -> Assignment {
    Assignment::new(role, scope).unwrap()
}

async fn as_user(rig: &Rig, name: &str, roles: Vec<Assignment>) -> Session {
    let id = rig.user(name, roles).await;
    rig.session(id, true).await
}

fn ends(ban: &Value) -> Option<Timestamp> {
    ban["expires_at"].as_str().map(|t| t.parse().unwrap())
}

#[tokio::test(flavor = "multi_thread")]
async fn bans_are_extended_made_permanent_and_listed_as_expiring() {
    let rig = Rig::relaxed().await;
    let admin = as_user(&rig, "admin", vec![Assignment::installation_admin()]).await;
    let now = rig.now();
    let create = |body: Value| {
        let rig = &rig;
        let admin = admin.clone();
        async move {
            let reply = rig
                .call("POST", "/admin/api/bans", Some(&admin), Some(body))
                .await;
            assert_eq!(reply.status, 201, "{}", reply.json);
            reply.json
        }
    };
    let hour = create(json!({ "name": "Hour", "reason": "Testing", "minutes": 60 })).await;
    let week = create(json!({ "name": "Week", "reason": "Testing", "minutes": 10080 })).await;
    let forever = create(json!({ "name": "Forever", "reason": "Testing" })).await;
    let until = create(json!({
        "name": "Until", "reason": "Testing", "minutes": 60,
        "until": "2026-11-11T18:30:00Z"
    }))
    .await;
    assert_eq!(
        ends(&until),
        Some("2026-11-11T18:30:00Z".parse().unwrap()),
        "an end wins over a length"
    );
    let local =
        create(json!({ "name": "Local", "reason": "Testing", "until": "2026-11-12T09:15" })).await;
    let expected = "2026-11-12T09:15"
        .parse::<jiff::civil::DateTime>()
        .unwrap()
        .to_zoned(jiff::tz::TimeZone::system())
        .unwrap()
        .timestamp();
    assert_eq!(ends(&local), Some(expected), "a local date and time");
    let past = rig
        .call(
            "POST",
            "/admin/api/bans",
            Some(&admin),
            Some(json!({ "name": "Past", "reason": "Testing", "until": "2020-01-01T00:00:00Z" })),
        )
        .await;
    assert_eq!(past.status, 400);

    // Expiring: active timed bans ending within a day, soonest first.
    let expiring = rig
        .call("GET", "/admin/api/bans?status=expiring", Some(&admin), None)
        .await;
    let names: Vec<&str> = expiring
        .json
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["name"]["value"].as_str().unwrap())
        .collect();
    assert_eq!(
        names,
        ["Hour", "Until", "Local"]
            .iter()
            .copied()
            .filter(|n| {
                // The local one is within a day only if the host's zone puts it there.
                *n != "Local"
                    || expected <= now.checked_add(SignedDuration::from_hours(24)).unwrap()
            })
            .collect::<Vec<_>>()
    );

    // Extend: from the current end.
    let id = hour["id"].as_i64().unwrap();
    let extended = rig
        .call(
            "POST",
            &format!("/admin/api/bans/{id}/extend"),
            Some(&admin),
            Some(json!({ "minutes": 1440 })),
        )
        .await;
    assert_eq!(extended.status, 200, "{}", extended.json);
    assert_eq!(
        ends(&extended.json),
        ends(&hour).map(|t| t.checked_add(SignedDuration::from_hours(24)).unwrap())
    );
    for minutes in [0, -5] {
        let refused = rig
            .call(
                "POST",
                &format!("/admin/api/bans/{id}/extend"),
                Some(&admin),
                Some(json!({ "minutes": minutes })),
            )
            .await;
        assert_eq!(refused.status, 400);
    }

    // Permanent, then neither again nor extendable.
    let week_id = week["id"].as_i64().unwrap();
    let permanent = rig
        .call(
            "POST",
            &format!("/admin/api/bans/{week_id}/permanent"),
            Some(&admin),
            None,
        )
        .await;
    assert_eq!(permanent.status, 200);
    assert_eq!(permanent.json["expires_at"], Value::Null);
    for (path, body) in [
        (format!("/admin/api/bans/{week_id}/permanent"), None),
        (
            format!("/admin/api/bans/{}/extend", forever["id"]),
            Some(json!({ "minutes": 60 })),
        ),
    ] {
        let refused = rig.call("POST", &path, Some(&admin), body).await;
        assert_eq!(refused.status, 409, "{path}");
    }
    let missing = rig
        .call("POST", "/admin/api/bans/999/permanent", Some(&admin), None)
        .await;
    assert_eq!(missing.status, 404);

    let actions = rig.audit_actions().await;
    assert!(actions.contains(&"ban.extend".to_owned()));
    assert!(actions.contains(&"ban.permanent".to_owned()));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_bans_page_offers_the_workflow_to_who_may_use_it() {
    let rig = Rig::relaxed().await;
    let global = rig.ban(BanScope::Global).await;
    let admin = as_user(&rig, "admin", vec![Assignment::installation_admin()]).await;
    let operator = as_user(
        &rig,
        "operator",
        vec![assign(Role::ServerOperator, Scope::Server(rig.alpha))],
    )
    .await;
    let timed = rig
        .call(
            "POST",
            "/admin/api/bans",
            Some(&admin),
            Some(json!({ "name": "Alpha only", "reason": "Spawn killing", "minutes": 60, "server": "alpha" })),
        )
        .await;
    let timed = timed.json["id"].as_i64().unwrap();

    let (status, html) = rig.raw("GET", "/admin/bans", Some(&admin)).await;
    assert_eq!(status, 200);
    assert!(html.contains(&format!("/admin/api/bans/{timed}/extend")));
    assert!(html.contains(&format!("/admin/api/bans/{timed}/permanent")));
    assert!(
        !html.contains(&format!("/admin/api/bans/{}/extend", global.id.0)),
        "a permanent ban cannot be extended"
    );
    assert!(html.contains("<datalist id=\"ban-reasons\">"));
    assert!(html.contains("<option value=\"Cheating\">"));
    assert!(
        html.contains("<option value=\"Testing\">"),
        "reasons in use"
    );
    assert!(html.contains("name=\"until\""));
    assert!(html.contains("<option value=\"expiring\">ending within a day</option>"));

    // The operator manages alpha's bans only.
    let (_, html) = rig.raw("GET", "/admin/bans", Some(&operator)).await;
    assert!(html.contains(&format!("/admin/api/bans/{timed}/extend")));
    let refused = rig
        .call(
            "POST",
            &format!("/admin/api/bans/{}/extend", global.id.0),
            Some(&operator),
            Some(json!({ "minutes": 60 })),
        )
        .await;
    assert_eq!(refused.status, 403);
    assert!(
        !html.contains("<option value=\"Testing\">"),
        "reasons used on other servers are not shown to a server's operator"
    );

    // An operator who may not see addresses does not get one back from a change either.
    let by_ip = rig
        .call(
            "POST",
            "/admin/api/bans",
            Some(&admin),
            Some(json!({ "ip": "192.0.2.77", "reason": "Spawn killing", "minutes": 60, "server": "alpha" })),
        )
        .await;
    assert_eq!(by_ip.status, 201, "{}", by_ip.json);
    let by_ip = by_ip.json["id"].as_i64().unwrap();
    for (path, body) in [
        ("extend", Some(json!({ "minutes": 60 }))),
        ("permanent", None),
        ("revoke", Some(json!({ "reason": "appeal" }))),
    ] {
        let changed = rig
            .call(
                "POST",
                &format!("/admin/api/bans/{by_ip}/{path}"),
                Some(&operator),
                body,
            )
            .await;
        assert_eq!(changed.status, 200, "{path}: {}", changed.json);
        assert_eq!(changed.json["ip"], Value::Null, "{path}");
        assert_eq!(changed.json["ip_hidden"], json!(true), "{path}");
    }

    let (status, html) = rig
        .raw("GET", "/admin/bans?status=expiring", Some(&admin))
        .await;
    assert_eq!(status, 200);
    assert!(html.contains("Alpha only") && !html.contains(">Cheater<"));
}
