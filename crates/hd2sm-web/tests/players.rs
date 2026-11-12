//! Player history through the admin API: visits only from servers the user can see, IPs only where the
//! user may see them, IP searches and aliases only there, paging, and the ban form filled in from a
//! player.

mod common;

use std::net::Ipv4Addr;

use common::{Rig, Session};
use hd2sm_core::model::ServerId;
use hd2sm_core::rbac::{Assignment, Role, Scope};
use serde_json::Value;

const IP_A: Ipv4Addr = Ipv4Addr::new(198, 51, 100, 7);
const IP_B: Ipv4Addr = Ipv4Addr::new(203, 0, 113, 20);

fn assign(role: Role, scope: Scope) -> Assignment {
    Assignment::new(role, scope).unwrap()
}

/// alpha: "Ace Pilot" from IP_A (left), "Rookie" from IP_B (still on).
/// bravo: "ace_alt" from IP_A (left), "Bravo Only" without an IP (still on).
async fn visits(rig: &Rig) {
    let store = rig.store();
    let at = rig.now();
    let visit = |server: ServerId, name: &str, ip: Option<Ipv4Addr>, leaves: bool| {
        let store = store.clone();
        let name = name.to_owned();
        async move {
            store
                .player_joined(server, name.clone(), ip, Some(1), at)
                .await
                .unwrap();
            if leaves {
                store.player_left(server, name, ip, at).await.unwrap();
            }
        }
    };
    visit(rig.alpha, "Ace Pilot", Some(IP_A), true).await;
    visit(rig.alpha, "Rookie", Some(IP_B), false).await;
    visit(rig.bravo, "ace_alt", Some(IP_A), true).await;
    visit(rig.bravo, "Bravo Only", None, false).await;
}

async fn as_user(rig: &Rig, name: &str, roles: Vec<Assignment>) -> Session {
    let id = rig.user(name, roles).await;
    rig.session(id, true).await
}

fn names(json: &Value) -> Vec<String> {
    json.as_array()
        .unwrap()
        .iter()
        .map(|v| v["name"].as_str().unwrap().to_owned())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn history_follows_visibility_and_ip_rights() {
    let rig = Rig::relaxed().await;
    visits(&rig).await;
    let admin = as_user(&rig, "admin", vec![Assignment::installation_admin()]).await;
    let viewer_alpha = as_user(
        &rig,
        "viewer",
        vec![assign(Role::Viewer, Scope::Server(rig.alpha))],
    )
    .await;
    let server_admin_alpha = as_user(
        &rig,
        "sadmin",
        vec![assign(Role::ServerAdmin, Scope::Server(rig.alpha))],
    )
    .await;
    let nobody = as_user(&rig, "nobody", vec![]).await;

    // Everything, newest first, with IPs, for the installation admin.
    let all = rig
        .call("GET", "/admin/api/players", Some(&admin), None)
        .await;
    assert_eq!(all.status, 200);
    assert_eq!(
        names(&all.json),
        ["Bravo Only", "ace_alt", "Rookie", "Ace Pilot"]
    );
    let ace = &all.json[3];
    assert_eq!(ace["server"], "alpha");
    assert_eq!(ace["server_name"], "Alpha");
    assert_eq!(ace["ip"], IP_A.to_string());
    assert_eq!(ace["ended"], "left");
    assert!(ace.get("ip_hidden").is_none());
    assert_eq!(all.json[2]["ended"], Value::Null, "still on");

    // A viewer on alpha: alpha's visits, without IPs; IP searches and aliases refused.
    let seen = rig
        .call("GET", "/admin/api/players", Some(&viewer_alpha), None)
        .await;
    assert_eq!(names(&seen.json), ["Rookie", "Ace Pilot"]);
    assert_eq!(seen.json[1]["ip"], Value::Null);
    assert_eq!(seen.json[1]["ip_hidden"], true);
    let by_ip = rig
        .call(
            "GET",
            "/admin/api/players?search=198.51.100.7",
            Some(&viewer_alpha),
            None,
        )
        .await;
    assert_eq!(by_ip.status, 403, "{}", by_ip.json);
    let aliases = rig
        .call(
            "GET",
            "/admin/api/players/aliases?name=Ace%20Pilot",
            Some(&viewer_alpha),
            None,
        )
        .await;
    assert_eq!(aliases.status, 403);
    let hidden = rig
        .call(
            "GET",
            "/admin/api/players?server=bravo",
            Some(&viewer_alpha),
            None,
        )
        .await;
    assert_eq!(hidden.status, 404, "bravo is hidden from them");

    // A server admin on alpha sees alpha's IPs; an IP search and aliases stay on alpha.
    let by_ip = rig
        .call(
            "GET",
            "/admin/api/players?search=198.51.100.7",
            Some(&server_admin_alpha),
            None,
        )
        .await;
    assert_eq!(names(&by_ip.json), ["Ace Pilot"]);
    let aliases = rig
        .call(
            "GET",
            "/admin/api/players/aliases?name=ace%20pilot",
            Some(&server_admin_alpha),
            None,
        )
        .await;
    assert_eq!(aliases.status, 200);
    assert_eq!(
        names(&aliases.json),
        ["Ace Pilot"],
        "bravo's alias is not theirs to see"
    );
    let aliases = rig
        .call(
            "GET",
            "/admin/api/players/aliases?name=ace%20pilot",
            Some(&admin),
            None,
        )
        .await;
    let mut linked = names(&aliases.json);
    linked.sort();
    assert_eq!(linked, ["Ace Pilot", "ace_alt"]);
    assert_eq!(aliases.json[0]["ip"], IP_A.to_string());

    // Name search ignores case and spaces; a server filter narrows it.
    let found = rig
        .call(
            "GET",
            "/admin/api/players?search=%20ACE%20",
            Some(&admin),
            None,
        )
        .await;
    assert_eq!(names(&found.json), ["ace_alt", "Ace Pilot"]);
    let found = rig
        .call(
            "GET",
            "/admin/api/players?search=ace&server=bravo",
            Some(&admin),
            None,
        )
        .await;
    assert_eq!(names(&found.json), ["ace_alt"]);

    // Paging backwards.
    let first = rig
        .call("GET", "/admin/api/players?limit=2", Some(&admin), None)
        .await;
    assert_eq!(names(&first.json), ["Bravo Only", "ace_alt"]);
    let before = first.json[1]["id"].as_i64().unwrap();
    let next = rig
        .call(
            "GET",
            &format!("/admin/api/players?limit=2&before={before}"),
            Some(&admin),
            None,
        )
        .await;
    assert_eq!(names(&next.json), ["Rookie", "Ace Pilot"]);

    // No roles: nothing to see.
    let none = rig
        .call("GET", "/admin/api/players", Some(&nobody), None)
        .await;
    assert_eq!(none.status, 200);
    assert!(none.json.as_array().unwrap().is_empty());
    let empty = rig
        .call(
            "GET",
            "/admin/api/players/aliases?name=%20",
            Some(&admin),
            None,
        )
        .await;
    assert_eq!(empty.status, 400);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_players_page_and_the_ban_form() {
    let rig = Rig::relaxed().await;
    visits(&rig).await;
    let admin = as_user(&rig, "admin", vec![Assignment::installation_admin()]).await;
    let operator = as_user(
        &rig,
        "operator",
        vec![assign(Role::ServerOperator, Scope::Server(rig.alpha))],
    )
    .await;

    let (status, html) = rig.raw("GET", "/admin/players", Some(&admin)).await;
    assert_eq!(status, 200);
    assert!(html.contains("href=\"/admin/players\""), "nav link");
    assert!(html.contains("Ace Pilot") && html.contains("Bravo Only"));
    assert!(html.contains(">198.51.100.7<"), "IPs for the admin");
    assert!(html.contains("on now"));
    assert!(
        html.contains(
            "href=\"/admin/bans?ban_name=Ace%20Pilot&#38;ban_ip=198.51.100.7&#38;ban_server=alpha\""
        ),
        "ban link"
    );
    assert!(html.contains("href=\"/admin/players?aliases=Ace%20Pilot\""));

    let (_, html) = rig
        .raw("GET", "/admin/players?aliases=Ace%20Pilot", Some(&admin))
        .await;
    assert!(html.contains("Names and IPs linked to Ace Pilot"));
    assert!(
        html.contains("href=\"/admin/bans?ban_name=ace_alt&#38;ban_ip=198.51.100.7\""),
        "an alias's ban link leaves the server to the user"
    );

    // An operator on alpha: alpha's visits, no IPs (not in links either), ban links for alpha.
    let (status, html) = rig.raw("GET", "/admin/players", Some(&operator)).await;
    assert_eq!(status, 200);
    assert!(html.contains("Ace Pilot") && !html.contains("Bravo Only"));
    assert!(!html.contains("198.51.100.7") && !html.contains("203.0.113.20"));
    assert!(html.contains("/admin/bans?ban_name=Rookie&#38;ban_server=alpha"));
    assert!(!html.contains("aliases="), "no alias links without IPs");
    let (status, _) = rig
        .raw("GET", "/admin/players?aliases=Rookie", Some(&operator))
        .await;
    assert_eq!(status, 403);
    let (status, _) = rig
        .raw("GET", "/admin/players?search=203.0.113.20", Some(&operator))
        .await;
    assert_eq!(status, 403);

    // The bans page fills its form in from the link.
    let (status, html) = rig
        .raw(
            "GET",
            "/admin/bans?ban_name=Ace%20Pilot&ban_ip=198.51.100.7&ban_server=alpha",
            Some(&admin),
        )
        .await;
    assert_eq!(status, 200);
    assert!(
        html.contains("name=\"name\" maxlength=\"64\" autocomplete=\"off\" value=\"Ace Pilot\"")
    );
    assert!(html.contains("value=\"198.51.100.7\""));
    assert!(html.contains("<option value=\"alpha\" selected>"));
    assert!(html.contains("required autocomplete=\"off\" autofocus"));
    let (_, plain) = rig.raw("GET", "/admin/bans", Some(&admin)).await;
    assert!(!plain.contains(" selected>Alpha") && !plain.contains("autofocus"));

    // The live player list links to the ban form.
    let (_, live) = rig.raw("GET", "/admin/servers/alpha", Some(&admin)).await;
    assert!(
        live.contains("/admin/bans?ban_name=Player1&#38;ban_ip=198.51.100.7&#38;ban_server=alpha")
    );
    let (_, live) = rig
        .raw("GET", "/admin/servers/alpha", Some(&operator))
        .await;
    assert!(
        live.contains("/admin/bans?ban_name=Player1&#38;ban_server=alpha"),
        "no IP in the link without players.view_ip"
    );
}
