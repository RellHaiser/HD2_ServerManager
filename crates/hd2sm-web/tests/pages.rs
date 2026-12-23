//! The admin pages: who gets which page, which buttons and which data; that every page works under the
//! CSP (no inline script, style or event handlers); escaping; the sign-in, setup and account pages; and
//! the embedded assets.

mod common;

use common::{PLAYER_IP, Rig, Session};
use hd2sm_core::bans::BanScope;
use hd2sm_core::model::GamePort;
use hd2sm_core::rbac::{self, Assignment, On, Permission as P, Role, Scope};
use hd2sm_store::NewServer;
use hd2sm_web::admin::AdminConfig;
use hd2sm_web::admin::account::{issue_password_link, issue_setup_token};

fn assign(role: Role, scope: Scope) -> Assignment {
    Assignment::new(role, scope).unwrap()
}

fn location(reply: &common::Reply) -> &str {
    reply
        .headers
        .get("location")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
}

/// The HTML must work under `script-src 'self'; style-src 'self'` with htmx's eval off. Only tags are
/// checked: escaped text may contain anything.
fn assert_csp_clean(path: &str, html: &str) {
    let lower = html.to_lowercase();
    let handlers = [
        "onclick",
        "onload",
        "onerror",
        "onsubmit",
        "onchange",
        "oninput",
        "onmouseover",
    ];
    let mut rest = lower.as_str();
    while let Some(start) = rest.find('<') {
        let end = rest[start..].find('>').map_or(rest.len(), |e| start + e);
        let tag = &rest[start..end];
        // Attribute names only: quoted values are text (escaped by the templates).
        let mut names = String::new();
        let mut quote = None;
        for c in tag.chars() {
            match quote {
                Some(q) if c == q => quote = None,
                Some(_) => {}
                None if c == '"' || c == '\'' => quote = Some(c),
                None => names.push(c),
            }
        }
        if tag.starts_with("<script") {
            assert!(tag.contains(" src="), "{path}: inline script {tag}");
        }
        assert!(!tag.starts_with("<style"), "{path}: inline style element");
        assert!(
            !names.contains(" style="),
            "{path}: style attribute in {tag}"
        );
        assert!(
            !tag.contains("javascript:"),
            "{path}: javascript: URL in {tag}"
        );
        assert!(!names.contains("hx-on"), "{path}: hx-on needs eval: {tag}");
        for handler in handlers {
            assert!(
                !names.contains(&format!(" {handler}=")),
                "{path}: {handler} in {tag}"
            );
        }
        rest = &rest[end..];
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn pages_without_a_session_go_to_sign_in() {
    let rig = Rig::relaxed().await;
    for path in [
        "/admin/",
        "/admin/servers/alpha",
        "/admin/users",
        "/admin/account",
    ] {
        let reply = rig.call("GET", path, None, None).await;
        assert_eq!(reply.status, 303, "{path}");
        assert_eq!(location(&reply), "/admin/login", "{path}");
    }
    let fragment = rig
        .call_with(
            "GET",
            "/admin/f/servers",
            None,
            None,
            &[("hx-request", "true")],
        )
        .await;
    assert_eq!(fragment.status, 200);
    assert_eq!(fragment.headers["hx-redirect"], "/admin/login");
    let login = rig.call("GET", "/admin/login", None, None).await;
    assert_eq!(login.status, 200);
    assert_eq!(login.headers["content-type"], "text/html; charset=utf-8");
    assert_eq!(rig.call("GET", "/admin", None, None).await.status, 308);
}

#[tokio::test(flavor = "multi_thread")]
async fn pending_steps_come_first() {
    let rig = Rig::new(AdminConfig::default()).await;
    let admin = rig
        .user("root", vec![Assignment::installation_admin()])
        .await;
    let session = rig.session(admin, false).await;
    let reply = rig.call("GET", "/admin/", Some(&session), None).await;
    assert_eq!(
        location(&reply),
        "/admin/account/totp",
        "TOTP enrolment first"
    );
    let totp = rig
        .call("GET", "/admin/account/totp", Some(&session), None)
        .await;
    assert_eq!(totp.status, 200);
    let html = totp.json.as_str().map(str::to_owned).unwrap_or_default();
    assert!(html.is_empty(), "pages are not JSON");

    let enrol = page(&rig, "/admin/account/totp", &session).await;
    assert!(enrol.contains("<svg") && enrol.contains("name=\"secret\""));
    assert!(enrol.contains(&session.csrf), "the CSRF token for htmx");
    let account = page_text(&rig, "/admin/account", &session).await;
    assert!(account.contains("must use two-step sign-in"));

    let waiting = rig.waiting_session(admin).await;
    let reply = rig.call("GET", "/admin/", Some(&waiting), None).await;
    assert_eq!(location(&reply), "/admin/login/totp");
    let step = page(&rig, "/admin/login/totp", &waiting).await;
    assert!(
        step.contains(&waiting.csrf),
        "the TOTP step posts with the waiting session's token"
    );
}

/// The page's HTML (the rig parses JSON; pages come back as raw text through this helper).
async fn page(rig: &Rig, path: &str, session: &Session) -> String {
    let reply = rig.raw("GET", path, Some(session)).await;
    assert_eq!(reply.0, 200, "{path}");
    reply.1
}

async fn page_text(rig: &Rig, path: &str, session: &Session) -> String {
    page(rig, path, session).await
}

#[tokio::test(flavor = "multi_thread")]
async fn pages_follow_the_roles() {
    let rig = Rig::relaxed().await;
    rig.ban(BanScope::Global).await;
    rig.ban(BanScope::Server(rig.alpha)).await;
    rig.player_event(rig.alpha).await;
    let main = rig.add_profile(rig.alpha, "Main").await;
    let alpha = Scope::Server(rig.alpha);
    let personas: Vec<(&str, Vec<Assignment>)> = vec![
        ("installation admin", vec![Assignment::installation_admin()]),
        (
            "server admin on alpha",
            vec![assign(Role::ServerAdmin, alpha)],
        ),
        (
            "operator on alpha",
            vec![assign(Role::ServerOperator, alpha)],
        ),
        (
            "moderator",
            vec![assign(Role::Moderator, Scope::AllServers)],
        ),
        ("viewer on alpha", vec![assign(Role::Viewer, alpha)]),
        (
            "viewer everywhere",
            vec![assign(Role::Viewer, Scope::AllServers)],
        ),
        ("no roles", vec![]),
    ];
    let ip = PLAYER_IP.to_string();
    for (i, (name, roles)) in personas.iter().enumerate() {
        let id = rig.user(&format!("p{i}"), roles.clone()).await;
        let session = rig.session(id, true).await;
        let allowed = |p, on| rbac::is_allowed(roles, p, on);
        let visible = rbac::visible_servers(roles);
        let manages_some_bans = allowed(P::BansView, On::Installation)
            || allowed(P::BansGlobalManage, On::Installation)
            || roles.iter().any(|a| a.role().has(P::BansServerManage));
        let pages = [
            ("/admin/", true, 200),
            ("/admin/account", true, 200),
            ("/admin/servers/alpha", visible.includes(rig.alpha), 404),
            ("/admin/servers/bravo", visible.includes(rig.bravo), 404),
            (
                "/admin/f/servers/alpha/live",
                visible.includes(rig.alpha),
                404,
            ),
            (
                "/admin/f/servers/alpha/events",
                allowed(P::ServerLogs, On::Server(rig.alpha)),
                if visible.includes(rig.alpha) {
                    403
                } else {
                    404
                },
            ),
            (
                "/admin/events",
                allowed(P::ServerLogs, On::EveryServer),
                403,
            ),
            ("/admin/bans", manages_some_bans, 403),
            ("/admin/players", true, 403),
            (
                "/admin/base-installs",
                allowed(P::InstallBaseInstalls, On::Installation),
                403,
            ),
            ("/admin/mods", allowed(P::ModsManage, On::Installation), 403),
            (
                "/admin/players?aliases=Player1",
                [rig.alpha, rig.bravo]
                    .into_iter()
                    .any(|s| visible.includes(s) && allowed(P::PlayersViewIp, On::Server(s))),
                403,
            ),
            (
                "/admin/users",
                allowed(P::InstallUsers, On::Installation),
                403,
            ),
            (
                "/admin/audit",
                allowed(P::InstallAudit, On::Installation),
                403,
            ),
        ];
        for (path, ok, refused) in pages {
            let (status, html) = rig.raw("GET", path, Some(&session)).await;
            let expected = if ok { 200 } else { refused };
            assert_eq!(status, expected, "{path} as {name}");
            assert_csp_clean(path, &html);
        }
        let configures = allowed(P::ServerConfig, On::Server(rig.alpha));
        let refused = if visible.includes(rig.alpha) {
            403
        } else {
            404
        };
        for path in [
            "/admin/servers/alpha/profiles".to_owned(),
            format!("/admin/servers/alpha/profiles/{main}"),
            "/admin/servers/alpha/profiles/new".to_owned(),
            "/admin/servers/alpha/settings".to_owned(),
        ] {
            let (status, html) = rig.raw("GET", &path, Some(&session)).await;
            assert_eq!(
                status,
                if configures { 200 } else { refused },
                "{path} as {name}"
            );
            assert_csp_clean(&path, &html);
        }
        let (status, html) = rig
            .raw("GET", "/admin/servers/alpha/public", Some(&session))
            .await;
        assert_eq!(
            status,
            if allowed(P::ServerPublic, On::Server(rig.alpha)) {
                200
            } else {
                refused
            },
            "public settings page as {name}"
        );
        assert_csp_clean("/admin/servers/alpha/public", &html);
        let manages_instance = allowed(P::ServerInstance, On::Server(rig.alpha));
        let (status, html) = rig
            .raw("GET", "/admin/servers/alpha/instance", Some(&session))
            .await;
        assert_eq!(
            status,
            if manages_instance { 200 } else { refused },
            "instance page as {name}"
        );
        assert_csp_clean("/admin/servers/alpha/instance", &html);
        let (status, html) = rig
            .raw("GET", "/admin/f/servers/alpha/instance/job", Some(&session))
            .await;
        assert_eq!(
            status,
            if manages_instance { 200 } else { refused },
            "job fragment as {name}"
        );
        assert_csp_clean("/admin/f/servers/alpha/instance/job", &html);

        let dashboard = page(&rig, "/admin/", &session).await;
        assert_eq!(
            dashboard.contains("Bravo"),
            visible.includes(rig.bravo),
            "dashboard as {name}"
        );
        assert_eq!(
            dashboard.contains("/admin/api/servers/alpha/restart"),
            allowed(P::ServerControl, On::Server(rig.alpha)),
            "control buttons as {name}"
        );
        for (link, permission, on) in [
            ("href=\"/admin/users\"", P::InstallUsers, On::Installation),
            ("href=\"/admin/audit\"", P::InstallAudit, On::Installation),
            ("href=\"/admin/events\"", P::ServerLogs, On::EveryServer),
            (
                "href=\"/admin/base-installs\"",
                P::InstallBaseInstalls,
                On::Installation,
            ),
            ("href=\"/admin/mods\"", P::ModsManage, On::Installation),
        ] {
            assert_eq!(
                dashboard.contains(link),
                allowed(permission, on),
                "{link} as {name}"
            );
        }
        assert_eq!(
            dashboard.contains("href=\"/admin/bans\""),
            manages_some_bans,
            "bans link as {name}"
        );
        assert_eq!(
            dashboard.contains("href=\"/admin/players\""),
            visible.includes(rig.alpha) || visible.includes(rig.bravo),
            "players link as {name}"
        );
        assert_eq!(
            dashboard.contains("data-host-tiles"),
            allowed(P::ServerMetrics, On::EveryServer),
            "host tiles as {name}"
        );
        assert_eq!(
            dashboard.contains("uPlot-1.6.32.iife.min.js"),
            allowed(P::ServerMetrics, On::EveryServer),
            "chart script only where there are charts, as {name}"
        );
        assert_eq!(
            dashboard.contains("href=\"/admin/doctor\""),
            allowed(P::InstallSettings, On::Installation),
            "doctor link as {name}"
        );
        let (doctor, _) = rig.raw("GET", "/admin/doctor", Some(&session)).await;
        assert_eq!(
            doctor,
            if allowed(P::InstallSettings, On::Installation) {
                200
            } else {
                403
            },
            "doctor page as {name}"
        );

        if visible.includes(rig.alpha) {
            let on = On::Server(rig.alpha);
            let server = page(&rig, "/admin/servers/alpha", &session).await;
            assert_eq!(
                server.contains("href=\"/admin/servers/alpha/settings\""),
                configures,
                "configuration tabs as {name}"
            );
            assert_eq!(
                server.contains("data-chart-url=\"/admin/api/servers/alpha/metrics\""),
                allowed(P::ServerMetrics, On::Server(rig.alpha)),
                "charts as {name}"
            );
            assert!(server.contains("Player1"), "players as {name}");
            assert_eq!(
                server.contains(&ip),
                allowed(P::PlayersViewIp, on),
                "IPs as {name}"
            );
            assert_eq!(
                server.contains("/players/3/kick"),
                allowed(P::PlayersKick, on),
                "kick as {name}"
            );
            assert_eq!(
                server.contains("/alpha/console"),
                allowed(P::ServerConsole, on),
                "console as {name}"
            );
            assert_eq!(
                server.contains("/alpha/chat"),
                allowed(P::ServerChat, on),
                "chat as {name}"
            );
            assert_eq!(
                server.contains("id=\"events\""),
                allowed(P::ServerLogs, on),
                "events as {name}"
            );
        }
        if manages_some_bans {
            let bans = page(&rig, "/admin/bans", &session).await;
            let sees_ip = bans.contains("203.0.113.0/24");
            assert!(sees_ip || bans.contains(">hidden<"), "ban IPs as {name}");
            assert_eq!(
                bans.contains("hx-post=\"/admin/api/bans\""),
                allowed(P::BansGlobalManage, On::Installation)
                    || allowed(P::BansServerManage, On::Server(rig.alpha)),
                "ban form as {name}"
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn names_are_escaped() {
    let rig = Rig::relaxed().await;
    let hostile = NewServer::new(
        "hostile",
        "<img src=x onerror=alert(1)>",
        GamePort::new(11021).unwrap(),
        "C:/game".into(),
    );
    rig.store().create_server(hostile).await.unwrap();
    let admin = rig
        .user("root", vec![Assignment::installation_admin()])
        .await;
    let session = rig.session(admin, true).await;
    for path in [
        "/admin/",
        "/admin/servers/hostile",
        "/admin/users",
        "/admin/bans",
    ] {
        let html = page(&rig, path, &session).await;
        assert!(!html.contains("<img src=x"), "{path}");
        assert!(
            html.contains("&#60;img src=x") || html.contains("&lt;img src=x"),
            "{path}"
        );
        assert_csp_clean(path, &html);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn user_management_shows_sudo_first() {
    let rig = Rig::relaxed().await;
    let admin = rig
        .user("root", vec![Assignment::installation_admin()])
        .await;
    rig.user(
        "op",
        vec![assign(Role::ServerOperator, Scope::Server(rig.alpha))],
    )
    .await;
    let plain = rig.session(admin, false).await;
    let html = page(&rig, "/admin/users", &plain).await;
    assert!(html.contains("hx-post=\"/admin/api/sudo\""));
    assert!(!html.contains("Save roles") && !html.contains("New user"));
    let sudo = rig.session(admin, true).await;
    let html = page(&rig, "/admin/users", &sudo).await;
    assert!(!html.contains("hx-post=\"/admin/api/sudo\""));
    assert!(html.contains("Save roles") && html.contains("New user"));
    assert!(
        html.contains("value=\"server_operator@alpha\" data-array aria-label=\"server_operator@alpha\" checked"),
        "the operator's role is ticked"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn setup_and_link_pages() {
    let rig = Rig::relaxed().await;
    let token = issue_setup_token(rig.store(), rig.now())
        .await
        .unwrap()
        .unwrap();
    let (status, html) = rig
        .raw("GET", &format!("/admin/setup?token={token}"), None)
        .await;
    assert_eq!(status, 200);
    assert!(html.contains(&format!("name=\"token\" value=\"{token}\"")));
    assert_csp_clean("setup", &html);
    let (_, html) = rig.raw("GET", "/admin/setup", None).await;
    assert!(
        html.contains("name=\"token\" class=\"mono\""),
        "asks for the token"
    );

    let bob = rig.user("bob", vec![]).await;
    let link = issue_password_link(rig.store(), bob, rig.now())
        .await
        .unwrap();
    let (_, html) = rig
        .raw("GET", &format!("/admin/set-password?token={link}"), None)
        .await;
    assert!(html.contains("<strong>bob</strong>"));
    let (_, html) = rig
        .raw(
            "GET",
            &format!("/admin/set-password?token={}", "0".repeat(64)),
            None,
        )
        .await;
    assert!(html.contains("wrong, used or expired"));
    let (_, html) = rig.raw("GET", "/admin/setup", None).await;
    assert!(html.contains("Setup is done"), "accounts exist now");
}

#[tokio::test(flavor = "multi_thread")]
async fn assets_are_embedded_and_cacheable() {
    let rig = Rig::relaxed().await;
    for (name, kind) in [
        ("htmx-2.0.11.min.js", "text/javascript; charset=utf-8"),
        ("admin.js", "text/javascript; charset=utf-8"),
        ("admin.css", "text/css; charset=utf-8"),
        ("uPlot-1.6.32.iife.min.js", "text/javascript; charset=utf-8"),
        ("uPlot-1.6.32.min.css", "text/css; charset=utf-8"),
        ("licenses.txt", "text/plain; charset=utf-8"),
    ] {
        let path = format!("/admin/assets/{name}");
        let reply = rig.call("GET", &path, None, None).await;
        assert_eq!(reply.status, 200, "{name}");
        assert_eq!(reply.headers["content-type"], kind);
        assert_eq!(reply.headers["x-content-type-options"], "nosniff");
        assert_eq!(reply.headers["cache-control"], "no-cache");
        let tag = reply.headers["etag"].to_str().unwrap().to_owned();
        let again = rig
            .call_with("GET", &path, None, None, &[("if-none-match", &tag)])
            .await;
        assert_eq!(again.status, 304, "{name}");
    }
    let (_, licenses) = rig.raw("GET", "/admin/assets/licenses.txt", None).await;
    assert!(licenses.contains("Zero-Clause BSD") && licenses.contains("The MIT License"));
    assert_eq!(
        rig.call("GET", "/admin/assets/../Cargo.toml", None, None)
            .await
            .status,
        404
    );
    assert_eq!(
        rig.call("GET", "/admin/assets/nothing.js", None, None)
            .await
            .status,
        404
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn configuration_pages_show_the_stored_settings() {
    let rig = Rig::relaxed().await;
    let admin = rig
        .user("root", vec![Assignment::installation_admin()])
        .await;
    let session = rig.session(admin, false).await;
    let main = rig.add_profile(rig.alpha, "Main").await;
    rig.add_schedule(rig.alpha).await;
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("mpmaplist.txt"),
        "<GAMESTYLE type=\"HD2Multiplayer\"><MAP name=\"Alps3\" dir=\"a\"/><MAP name=\"Hanger\" dir=\"h\"/></GAMESTYLE>",
    )
    .unwrap();
    let mut alpha = rig.store().server(rig.alpha).await.unwrap();
    alpha.settings.game_dir = dir.path().to_path_buf();
    rig.store()
        .update_server(rig.alpha, alpha.settings)
        .await
        .unwrap();
    let mut record = rig
        .store()
        .profile(hd2sm_core::model::ProfileId(main))
        .await
        .unwrap();
    record.profile.password = Some(hd2sm_core::console::Password::new("letmein1").unwrap());
    rig.store()
        .update_profile(record.id, record.profile)
        .await
        .unwrap();

    let list = page(&rig, "/admin/servers/alpha/profiles", &session).await;
    assert!(list.contains("Main") && list.contains("active"));
    let edit = page(
        &rig,
        &format!("/admin/servers/alpha/profiles/{main}"),
        &session,
    )
    .await;
    assert!(!edit.contains("letmein1"), "passwords are never shown");
    assert!(
        edit.contains("placeholder=\"unchanged\"") && edit.contains("name=\"remove_password\"")
    );
    assert!(edit.contains("name=\"rotation\" value=\"Alps3\" data-array"));
    assert!(
        edit.contains("data-rot=\"add\" data-map=\"Hanger\""),
        "the catalogue"
    );
    assert!(edit.contains(&format!(
        "hx-put=\"/admin/api/servers/alpha/profiles/{main}\""
    )));
    let new = page(&rig, "/admin/servers/alpha/profiles/new", &session).await;
    assert!(new.contains("hx-post=\"/admin/api/servers/alpha/profiles\""));
    assert!(
        new.contains("value=\"Alpha\""),
        "the session name starts as the server name"
    );
    let missing = rig
        .raw("GET", "/admin/servers/alpha/profiles/999", Some(&session))
        .await;
    assert_eq!(missing.0, 404);

    let settings = page(&rig, "/admin/servers/alpha/settings", &session).await;
    assert!(settings.contains("Every 6 h after the last start; warns the players"));
    assert!(
        settings
            .contains("name=\"start_attempts\" type=\"number\" min=\"1\" max=\"10\" value=\"3\"")
    );
    assert!(settings.contains("hx-delete=\"/admin/api/servers/alpha/schedules/0\""));
}

#[tokio::test(flavor = "multi_thread")]
async fn the_server_page_lists_the_maps_it_had_trouble_on() {
    let rig = Rig::relaxed().await;
    let admin = rig
        .user("admin", vec![Assignment::installation_admin()])
        .await;
    let session = rig.session(admin, true).await;
    let (_, html) = rig.raw("GET", "/admin/servers/alpha", Some(&session)).await;
    assert!(!html.contains("Map trouble"), "nothing to show yet");

    let at = rig.now();
    rig.store()
        .append_events(vec![
            hd2sm_store::NewEvent {
                server: Some(rig.alpha),
                at,
                kind: "map_trouble".into(),
                data: serde_json::json!({ "map": "Castle", "index": 2, "cause": "crashed", "map_seconds": 754, "players": 3 }),
            },
            hd2sm_store::NewEvent {
                server: Some(rig.alpha),
                at,
                kind: "map_trouble".into(),
                data: serde_json::json!({ "map": "Castle", "index": 2, "cause": "unresponsive", "map_seconds": 60, "players": 0 }),
            },
        ])
        .await
        .unwrap();
    let (status, html) = rig.raw("GET", "/admin/servers/alpha", Some(&session)).await;
    assert_eq!(status, 200);
    assert!(html.contains("<h2>Map trouble</h2>"), "{html}");
    assert!(html.contains("<td>Castle</td><td>2</td>"));
    assert!(html.contains("crashed × 1, unresponsive × 1"));
    assert!(
        html.contains("<td>1 min</td>"),
        "the last time it had run a minute"
    );
}

/// When htmx has not loaded, the browser submits a form itself, by GET unless the form says otherwise:
/// the password would end up in the URL, the browser's history and a proxy's log.
#[test]
fn secret_forms_never_submit_by_get() {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("templates");
    let mut checked = 0;
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|ext| ext != "html") {
            continue;
        }
        let html = std::fs::read_to_string(&path).unwrap();
        for form in html.split("<form").skip(1) {
            let form = form.split("</form>").next().unwrap_or_default();
            if form.contains("type=\"password\"") || form.contains("one-time-code") {
                assert!(
                    form.contains(" method=\"post\""),
                    "{}: a form with a password or code needs method=\"post\":\n<form{form}",
                    path.display()
                );
                checked += 1;
            }
        }
    }
    assert!(checked >= 10, "only {checked} forms found");
}
