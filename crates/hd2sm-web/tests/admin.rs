//! The admin API's security behaviour, end to end through the router: signing in with TOTP, throttling,
//! session lifetimes, CSRF and `Origin`, security headers, first-run setup, set-password links,
//! re-authentication, and what a server-scoped admin can see.

mod common;

use common::{CLIENT, PASSWORD, PLAYER_IP, Rig, Session};
use hd2sm_core::bans::BanScope;
use hd2sm_core::model::UserId;
use hd2sm_core::rbac::{Assignment, Role, Scope};
use hd2sm_web::admin::AdminConfig;
use hd2sm_web::admin::account::issue_setup_token;
use jiff::SignedDuration;
use serde_json::json;

fn assign(role: Role, scope: Scope) -> Assignment {
    Assignment::new(role, scope).unwrap()
}

async fn admin_with_password(rig: &Rig, name: &str) -> UserId {
    let id = rig.user(name, vec![Assignment::installation_admin()]).await;
    rig.set_password(id).await;
    id
}

#[tokio::test(flavor = "multi_thread")]
async fn signing_in_takes_the_password_then_the_totp_code() {
    let rig = Rig::new(AdminConfig::default()).await;
    let alice = admin_with_password(&rig, "alice").await;
    let key = rig.set_totp(alice, "alice").await;

    let wrong = rig.login("alice", "wrong password, long").await;
    assert_eq!(wrong.status, 401);
    assert_eq!(wrong.code(), "wrong_credentials");
    assert!(wrong.session().is_none());

    let first = rig.login("Alice", PASSWORD).await;
    assert_eq!(first.status, 200, "{}", first.json);
    assert_eq!(first.json["stage"], "awaiting_totp");
    let halfway = first.session().expect("a session cookie");
    let me = rig.call("GET", "/admin/api/me", Some(&halfway), None).await;
    assert_eq!(
        (me.status.as_u16(), me.code()),
        (401, "totp_pending"),
        "the password alone is not enough"
    );

    let no_csrf = Session {
        csrf: String::new(),
        ..halfway.clone()
    };
    let code = key.code_at(rig.now());
    let refused = rig
        .call(
            "POST",
            "/admin/api/login/totp",
            Some(&no_csrf),
            Some(json!({ "code": code })),
        )
        .await;
    assert_eq!((refused.status.as_u16(), refused.code()), (403, "csrf"));
    let wrong_code = if code == "000000" { "111111" } else { "000000" };
    let refused = rig
        .call(
            "POST",
            "/admin/api/login/totp",
            Some(&halfway),
            Some(json!({ "code": wrong_code })),
        )
        .await;
    assert_eq!(
        (refused.status.as_u16(), refused.code()),
        (401, "wrong_code")
    );

    let done = rig
        .call(
            "POST",
            "/admin/api/login/totp",
            Some(&halfway),
            Some(json!({ "code": code })),
        )
        .await;
    assert_eq!(done.status, 200, "{}", done.json);
    assert_eq!(done.json["stage"], "full");
    assert_eq!(done.json["requires"], json!([]));
    let session = done.session().unwrap();
    assert_ne!(
        session.token, halfway.token,
        "a new session id after the code"
    );
    assert_eq!(
        rig.call("GET", "/admin/api/me", Some(&halfway), None)
            .await
            .status,
        401,
        "the first id is gone"
    );
    let me = rig.call("GET", "/admin/api/me", Some(&session), None).await;
    assert_eq!(me.status, 200);
    assert_eq!(me.json["user"]["username"], "alice");
    assert_eq!(me.json["csrf_token"], session.csrf.as_str());
    assert!(me.json["user"].get("password_hash").is_none());

    // The same code does not work twice.
    let again = rig.login("alice", PASSWORD).await.session().unwrap();
    let replay = rig
        .call(
            "POST",
            "/admin/api/login/totp",
            Some(&again),
            Some(json!({ "code": code })),
        )
        .await;
    assert_eq!(replay.status, 401);

    let out = rig
        .call("POST", "/admin/api/logout", Some(&session), None)
        .await;
    assert_eq!(out.status, 204);
    let cleared = out.headers["set-cookie"].to_str().unwrap();
    assert!(cleared.contains("Max-Age=0"), "{cleared}");
    assert_eq!(
        rig.call("GET", "/admin/api/me", Some(&session), None)
            .await
            .status,
        401
    );

    let actions = rig.audit_actions().await;
    assert_eq!(
        actions,
        [
            "login.failed",
            "login.failed",
            "login",
            "login.failed",
            "logout"
        ],
        "wrong password, wrong code, sign-in, replayed code, sign-out"
    );
    let entries = rig
        .store()
        .audit(hd2sm_store::AuditQuery::default())
        .await
        .unwrap();
    let text = serde_json::to_string(&entries).unwrap();
    assert!(!text.contains(PASSWORD) && !text.contains("wrong password, long"));
    assert!(text.contains("192.0.2.10"));
}

#[tokio::test(flavor = "multi_thread")]
async fn failed_sign_ins_look_alike_and_are_throttled() {
    let rig = Rig::relaxed().await;
    admin_with_password(&rig, "alice").await;
    let unknown = rig.login("mallory", PASSWORD).await;
    let wrong = rig.login("alice", "not the password").await;
    assert_eq!(unknown.status, 401);
    assert_eq!(unknown.json, wrong.json, "no hint which usernames exist");

    // Two failures so far from this address; four more use up the free attempts and start a lockout.
    for _ in 0..4 {
        assert_eq!(rig.login("alice", "not the password").await.status, 401);
    }
    let locked = rig.login("alice", PASSWORD).await;
    assert_eq!(locked.status, 429, "even the right password, while locked");
    let wait: u64 = locked.headers["retry-after"]
        .to_str()
        .unwrap()
        .parse()
        .unwrap();
    assert!((1..=60).contains(&wait), "{wait}");

    rig.advance(SignedDuration::from_secs(61));
    assert_eq!(rig.login("alice", PASSWORD).await.status, 200);
}

#[tokio::test(flavor = "multi_thread")]
async fn sessions_end_after_30_idle_minutes_or_12_hours() {
    let rig = Rig::relaxed().await;
    admin_with_password(&rig, "alice").await;
    let session = rig.login("alice", PASSWORD).await.session().unwrap();
    for _ in 0..3 {
        rig.advance(SignedDuration::from_mins(29));
        let me = rig.call("GET", "/admin/api/me", Some(&session), None).await;
        assert_eq!(me.status, 200, "activity keeps it going");
    }
    rig.advance(SignedDuration::from_mins(31));
    let me = rig.call("GET", "/admin/api/me", Some(&session), None).await;
    assert_eq!((me.status.as_u16(), me.code()), (401, "signed_out"));

    let session = rig.login("alice", PASSWORD).await.session().unwrap();
    let mut alive_minutes = 0;
    for _ in 0..40 {
        rig.advance(SignedDuration::from_mins(20));
        if rig
            .call("GET", "/admin/api/me", Some(&session), None)
            .await
            .status
            == 401
        {
            break;
        }
        alive_minutes += 20;
    }
    assert_eq!(alive_minutes, 700, "ends at 12 hours however active");
}

#[tokio::test(flavor = "multi_thread")]
async fn changes_need_the_csrf_token_and_the_sites_own_origin() {
    let rig = Rig::relaxed().await;
    let alice = admin_with_password(&rig, "alice").await;
    let session = rig.session(alice, false).await;
    let start = "/admin/api/servers/alpha/start";

    let missing = Session {
        csrf: String::new(),
        ..session.clone()
    };
    let wrong = Session {
        csrf: "0".repeat(64),
        ..session.clone()
    };
    for bad in [&missing, &wrong] {
        let reply = rig.call("POST", start, Some(bad), None).await;
        assert_eq!((reply.status.as_u16(), reply.code()), (403, "csrf"));
    }
    for headers in [
        [("origin", "https://evil.test")],
        [("origin", "null")],
        [("sec-fetch-site", "cross-site")],
    ] {
        let reply = rig
            .call_with("POST", start, Some(&session), None, &headers)
            .await;
        assert_eq!(
            (reply.status.as_u16(), reply.code()),
            (403, "cross_site"),
            "{headers:?}"
        );
        let login = rig
            .call_with(
                "POST",
                "/admin/api/login",
                None,
                Some(json!({ "username": "alice", "password": PASSWORD })),
                &headers,
            )
            .await;
        assert_eq!(login.status, 403, "no sign-in from another site");
    }
    assert_eq!(rig.fake.effects(), 0);
    let same_site = rig
        .call_with(
            "POST",
            start,
            Some(&session),
            None,
            &[
                ("origin", "https://admin.test"),
                ("sec-fetch-site", "same-origin"),
            ],
        )
        .await;
    assert_eq!(same_site.status, 202);
    let script = rig.call("POST", start, Some(&session), None).await;
    assert_eq!(script.status, 202, "no Origin: not a browser");
    let get = rig
        .call_with(
            "GET",
            "/admin/api/servers",
            Some(&session),
            None,
            &[("origin", "https://evil.test")],
        )
        .await;
    assert_eq!(get.status, 200, "reads are not CSRF-checked");
}

#[tokio::test(flavor = "multi_thread")]
async fn every_answer_carries_the_security_headers() {
    let rig = Rig::relaxed().await;
    let alice = admin_with_password(&rig, "alice").await;
    let session = rig.session(alice, false).await;
    let replies = [
        rig.call("GET", "/admin/api/me", None, None).await,
        rig.call("GET", "/admin/api/me", Some(&session), None).await,
        rig.call_with(
            "POST",
            "/admin/api/logout",
            Some(&session),
            None,
            &[("origin", "https://evil.test")],
        )
        .await,
        rig.call("GET", "/admin/api/servers/nowhere", Some(&session), None)
            .await,
    ];
    for reply in &replies {
        let h = &reply.headers;
        assert!(
            h["content-security-policy"]
                .to_str()
                .unwrap()
                .contains("frame-ancestors 'none'"),
            "{:?}",
            reply.status
        );
        assert_eq!(h["x-content-type-options"], "nosniff");
        assert_eq!(h["referrer-policy"], "same-origin");
        assert_eq!(h["x-frame-options"], "DENY");
        assert_eq!(h["cache-control"], "no-store");
        assert!(h.get("strict-transport-security").is_none());
    }
    let tls = Rig::new(AdminConfig {
        hsts: true,
        ..AdminConfig::default()
    })
    .await;
    let reply = tls.call("GET", "/admin/api/me", None, None).await;
    assert_eq!(
        reply.headers["strict-transport-security"],
        "max-age=31536000"
    );

    let cookie = rig.login("alice", PASSWORD).await;
    let cookie = cookie.headers["set-cookie"].to_str().unwrap();
    for part in [
        "__Host-hd2sm_session=",
        "Path=/",
        "Secure",
        "HttpOnly",
        "SameSite=Strict",
    ] {
        assert!(cookie.contains(part), "{cookie}");
    }
    assert!(!cookie.contains("Domain") && !cookie.contains("Expires"));
}

#[tokio::test(flavor = "multi_thread")]
async fn first_run_setup_creates_an_admin_who_must_set_up_totp() {
    let dir = tempfile::tempdir().unwrap();
    let token_file = dir.path().join("setup-token.txt");
    let rig = Rig::new(AdminConfig {
        setup_token_file: Some(token_file.clone()),
        ..AdminConfig::default()
    })
    .await;
    let token = issue_setup_token(rig.store(), rig.now())
        .await
        .unwrap()
        .unwrap();
    std::fs::write(&token_file, &token).unwrap();
    let state = rig.call("GET", "/admin/api/setup", None, None).await;
    assert_eq!(state.json["open"], true);

    let body = |token: &str, password: &str| {
        Some(json!({ "token": token, "username": "root", "password": password }))
    };
    let bad = rig
        .call(
            "POST",
            "/admin/api/setup",
            None,
            body(&"0".repeat(64), PASSWORD),
        )
        .await;
    assert_eq!((bad.status.as_u16(), bad.code()), (401, "bad_token"));
    let short = rig
        .call("POST", "/admin/api/setup", None, body(&token, "short"))
        .await;
    assert_eq!(short.status, 400, "{}", short.json);
    let made = rig
        .call("POST", "/admin/api/setup", None, body(&token, PASSWORD))
        .await;
    assert_eq!(made.status, 201, "{}", made.json);
    assert_eq!(made.json["username"], "root");
    assert!(!token_file.exists(), "the token file is deleted");
    let again = rig
        .call("POST", "/admin/api/setup", None, body(&token, PASSWORD))
        .await;
    assert_eq!((again.status.as_u16(), again.code()), (409, "setup_done"));
    assert_eq!(
        rig.call("GET", "/admin/api/setup", None, None).await.json["open"],
        false
    );
    assert_eq!(
        issue_setup_token(rig.store(), rig.now()).await.unwrap(),
        None
    );

    let signed_in = rig.login("root", PASSWORD).await;
    assert_eq!(signed_in.json["stage"], "full");
    assert_eq!(signed_in.json["requires"], json!(["totp_enrolment"]));
    let session = signed_in.session().unwrap();
    let blocked = rig
        .call("GET", "/admin/api/servers", Some(&session), None)
        .await;
    assert_eq!(
        (blocked.status.as_u16(), blocked.code()),
        (403, "totp_enrolment_required")
    );

    let new = rig
        .call("GET", "/admin/api/me/totp/new", Some(&session), None)
        .await;
    let secret = new.json["secret"].as_str().unwrap().to_owned();
    assert!(
        new.json["url"]
            .as_str()
            .unwrap()
            .starts_with("otpauth://totp/hd2sm:root")
    );
    let key = hd2sm_web::auth::TotpKey::new(
        hd2sm_web::auth::secret_from_base32(&secret).unwrap(),
        "root",
        "hd2sm",
    )
    .unwrap();
    let enable = |password: &str| {
        Some(json!({ "secret": secret, "code": key.code_at(rig.now()), "password": password }))
    };
    let wrong = rig
        .call(
            "POST",
            "/admin/api/me/totp",
            Some(&session),
            enable("not the password"),
        )
        .await;
    assert_eq!(
        (wrong.status.as_u16(), wrong.code()),
        (403, "wrong_password")
    );
    let enabled = rig
        .call(
            "POST",
            "/admin/api/me/totp",
            Some(&session),
            enable(PASSWORD),
        )
        .await;
    assert_eq!(enabled.status, 200, "{}", enabled.json);
    assert_eq!(enabled.json["requires"], json!([]));
    let session = enabled.session().unwrap();
    assert_eq!(
        rig.call("GET", "/admin/api/servers", Some(&session), None)
            .await
            .status,
        200
    );
    let keep = rig
        .call(
            "POST",
            "/admin/api/me/totp/disable",
            Some(&session),
            Some(json!({ "password": PASSWORD })),
        )
        .await;
    assert_eq!(keep.status, 409, "installation admins keep TOTP");
}

#[tokio::test(flavor = "multi_thread")]
async fn user_management_needs_sudo_and_links_work_once() {
    let rig = Rig::relaxed().await;
    let alice = admin_with_password(&rig, "alice").await;
    let session = rig.login("alice", PASSWORD).await.session().unwrap();
    let create = Some(json!({
        "username": "bob",
        "roles": [{ "role": "server_operator", "scope": { "kind": "server", "server": rig.alpha.0 } }],
    }));
    let refused = rig
        .call("POST", "/admin/api/users", Some(&session), create.clone())
        .await;
    assert_eq!(
        (refused.status.as_u16(), refused.code()),
        (403, "sudo_required")
    );

    let wrong = rig
        .call(
            "POST",
            "/admin/api/sudo",
            Some(&session),
            Some(json!({ "password": "not the password" })),
        )
        .await;
    assert_eq!(
        (wrong.status.as_u16(), wrong.code()),
        (403, "wrong_password")
    );
    let sudo = rig
        .call(
            "POST",
            "/admin/api/sudo",
            Some(&session),
            Some(json!({ "password": PASSWORD })),
        )
        .await;
    assert_eq!(sudo.status, 200, "{}", sudo.json);
    let session = sudo.session().unwrap();
    let created = rig
        .call("POST", "/admin/api/users", Some(&session), create)
        .await;
    assert_eq!(created.status, 201, "{}", created.json);
    let link = created.json["set_password_link"].as_str().unwrap();
    let token = link.split("token=").nth(1).unwrap().to_owned();
    let bob = UserId(created.json["user"]["id"].as_i64().unwrap());

    let check = rig
        .call(
            "GET",
            &format!("/admin/api/set-password?token={token}"),
            None,
            None,
        )
        .await;
    assert_eq!(check.json["username"], "bob");
    assert_eq!(
        rig.login("bob", PASSWORD).await.status,
        401,
        "no password yet"
    );
    let set = |password: &str| Some(json!({ "token": token, "password": password }));
    let short = rig
        .call("POST", "/admin/api/set-password", None, set("short"))
        .await;
    assert_eq!(short.status, 400);
    let done = rig
        .call("POST", "/admin/api/set-password", None, set(PASSWORD))
        .await;
    assert_eq!(done.status, 204, "{}", done.json);
    let reused = rig
        .call(
            "POST",
            "/admin/api/set-password",
            None,
            set("another password 1"),
        )
        .await;
    assert_eq!((reused.status.as_u16(), reused.code()), (404, "bad_token"));
    let bob_session = rig.login("bob", PASSWORD).await.session().unwrap();

    // Roles apply from the next request.
    let start = "/admin/api/servers/alpha/start";
    assert_eq!(
        rig.call("POST", start, Some(&bob_session), None)
            .await
            .status,
        202
    );
    let viewer = json!({ "roles": [{ "role": "viewer", "scope": { "kind": "server", "server": rig.alpha.0 } }] });
    let changed = rig
        .call(
            "PUT",
            &format!("/admin/api/users/{}/roles", bob.0),
            Some(&session),
            Some(viewer),
        )
        .await;
    assert_eq!(changed.status, 200, "{}", changed.json);
    assert_eq!(
        rig.call("POST", start, Some(&bob_session), None)
            .await
            .status,
        403
    );

    // A new link does not end bob's sessions; using it does.
    let link = rig
        .call(
            "POST",
            &format!("/admin/api/users/{}/link", bob.0),
            Some(&session),
            None,
        )
        .await;
    let token = link.json["set_password_link"]
        .as_str()
        .unwrap()
        .split("token=")
        .nth(1)
        .unwrap()
        .to_owned();
    let me = "/admin/api/me";
    assert_eq!(
        rig.call("GET", me, Some(&bob_session), None).await.status,
        200
    );
    let reset = Some(json!({ "token": token, "password": "a brand new password" }));
    assert_eq!(
        rig.call("POST", "/admin/api/set-password", None, reset)
            .await
            .status,
        204
    );
    assert_eq!(
        rig.call("GET", me, Some(&bob_session), None).await.status,
        401
    );

    // Guards: not on yourself, and never the last installation admin.
    for (method, path) in [
        ("POST", format!("/admin/api/users/{}/disable", alice.0)),
        ("DELETE", format!("/admin/api/users/{}", alice.0)),
    ] {
        let reply = rig.call(method, &path, Some(&session), None).await;
        assert_eq!(reply.status, 409, "{path}");
    }
    let demote = rig
        .call(
            "PUT",
            &format!("/admin/api/users/{}/roles", alice.0),
            Some(&session),
            Some(json!({ "roles": [] })),
        )
        .await;
    assert_eq!(demote.status, 409, "{}", demote.json);
    assert!(
        demote.json["error"]
            .as_str()
            .unwrap()
            .contains("last enabled installation admin")
    );

    // Sudo runs out after ten minutes.
    rig.advance(SignedDuration::from_mins(11));
    let late = rig
        .call(
            "POST",
            &format!("/admin/api/users/{}/disable", bob.0),
            Some(&session),
            None,
        )
        .await;
    assert_eq!(late.code(), "sudo_required");

    let actions = rig.audit_actions().await;
    for expected in [
        "account.sudo",
        "user.create",
        "account.password_set",
        "user.roles",
        "user.link",
    ] {
        assert!(
            actions.contains(&expected.to_owned()),
            "{expected} in {actions:?}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn a_server_scoped_admin_sees_only_their_server() {
    let rig = Rig::relaxed().await;
    let alpha = Scope::Server(rig.alpha);
    let admin_id = rig.user("sa", vec![assign(Role::ServerAdmin, alpha)]).await;
    let operator_id = rig
        .user("op", vec![assign(Role::ServerOperator, alpha)])
        .await;
    let admin = rig.session(admin_id, false).await;
    let operator = rig.session(operator_id, false).await;
    rig.ban(BanScope::Global).await;
    let alpha_ban = rig.ban(BanScope::Server(rig.alpha)).await;
    rig.ban(BanScope::Server(rig.bravo)).await;
    rig.player_event(rig.alpha).await;
    rig.player_event(rig.bravo).await;

    let list = rig
        .call("GET", "/admin/api/servers", Some(&admin), None)
        .await;
    let slugs: Vec<&str> = list
        .json
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["slug"].as_str().unwrap())
        .collect();
    assert_eq!(slugs, ["alpha"]);
    let hidden = rig
        .call("GET", "/admin/api/servers/bravo", Some(&admin), None)
        .await;
    let missing = rig
        .call("GET", "/admin/api/servers/charlie", Some(&admin), None)
        .await;
    assert_eq!(hidden.status, 404);
    assert_eq!(
        hidden.json["error"].as_str().unwrap().replace("bravo", "X"),
        missing.json["error"]
            .as_str()
            .unwrap()
            .replace("charlie", "X"),
        "a hidden server looks like a missing one"
    );
    let all_events = rig
        .call("GET", "/admin/api/events", Some(&admin), None)
        .await;
    assert_eq!(all_events.status, 403);
    let bans = rig.call("GET", "/admin/api/bans", Some(&admin), None).await;
    let ids: Vec<i64> = bans
        .json
        .as_array()
        .unwrap()
        .iter()
        .map(|b| b["id"].as_i64().unwrap())
        .collect();
    assert_eq!(ids, [alpha_ban.id.0], "only the bans of their server");
    assert_eq!(
        bans.json[0]["ip"], "203.0.113.0/24",
        "server admins see IPs"
    );

    // The operator has no players.view_ip: IPs are left out everywhere.
    let ip = PLAYER_IP.to_string();
    let server = rig
        .call("GET", "/admin/api/servers/alpha", Some(&operator), None)
        .await;
    assert_eq!(server.json["live"]["slots"][0]["name"], "Player1");
    assert!(server.json["live"]["slots"][0]["ip"].is_null());
    let players = rig
        .call(
            "GET",
            "/admin/api/servers/alpha/players",
            Some(&operator),
            None,
        )
        .await;
    assert!(!players.json.to_string().contains(&ip));
    let events = rig
        .call(
            "GET",
            "/admin/api/servers/alpha/events",
            Some(&operator),
            None,
        )
        .await;
    assert_eq!(events.json[0]["data"]["name"], "Player1");
    assert!(!events.json.to_string().contains(&ip));
    let bans = rig
        .call("GET", "/admin/api/bans", Some(&operator), None)
        .await;
    assert_eq!(bans.json[0]["ip_hidden"], true);
    assert!(bans.json[0]["ip"].is_null());
    let admin_events = rig
        .call("GET", "/admin/api/servers/alpha/events", Some(&admin), None)
        .await;
    assert!(
        admin_events.json.to_string().contains(&ip),
        "server admins see IPs"
    );

    // Kicks and chat land on alpha only and are audited with who and from where.
    let kick = rig
        .call(
            "POST",
            "/admin/api/servers/alpha/players/3/kick",
            Some(&operator),
            None,
        )
        .await;
    assert_eq!(kick.status, 202);
    assert_eq!(
        *rig.fake.sent.lock().unwrap(),
        [(rig.alpha, "Kick(3)".to_owned())]
    );
    let entry = rig
        .store()
        .audit(hd2sm_store::AuditQuery::default())
        .await
        .unwrap()
        .remove(0);
    assert_eq!(entry.action, "player.kick");
    assert_eq!(entry.actor_name.as_deref(), Some("op"));
    assert_eq!(
        entry.source,
        Some(std::net::Ipv4Addr::from(CLIENT).to_string())
    );
    assert_eq!(entry.target.as_deref(), Some("server:alpha"));
    assert_eq!(entry.detail["name"], "Player1");
}
