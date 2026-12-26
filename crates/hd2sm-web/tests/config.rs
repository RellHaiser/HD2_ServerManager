//! Server configuration through the API: what a profile change does to a running server, passwords never
//! coming back, refused profiles, the map catalogue, and validated settings.

mod common;

use common::{Rig, Session};
use hd2sm_core::rbac::Assignment;
use serde_json::{Value, json};

async fn admin(rig: &Rig) -> Session {
    let id = rig
        .user("root", vec![Assignment::installation_admin()])
        .await;
    rig.session(id, false).await
}

#[tokio::test(flavor = "multi_thread")]
async fn profile_changes_say_what_applies_live() {
    let rig = Rig::relaxed().await;
    let me = admin(&rig).await;
    let main = rig.add_profile(rig.alpha, "Main").await;
    let spare = rig.add_profile(rig.alpha, "Spare").await;
    let path = format!("/admin/api/servers/alpha/profiles/{main}");

    let hot = rig
        .call("PUT", &path, Some(&me), Some(json!({ "max_clients": 12 })))
        .await;
    assert_eq!(hot.status, 200, "{}", hot.json);
    assert_eq!(hot.json["effect"]["live"], json!(["max clients"]));
    assert_eq!(hot.json["effect"]["restart"], json!([]));
    assert_eq!(
        hot.json["effect"]["note"],
        "Applied to the running server: max clients."
    );
    assert_eq!(hot.json["profile"]["max_clients"], 12);

    let cold = rig
        .call(
            "PUT",
            &path,
            Some(&me),
            Some(json!({ "rotation": ["Alps3", "Hanger"] })),
        )
        .await;
    assert_eq!(cold.json["effect"]["restart"], json!(["rotation"]));
    assert!(
        cold.json["effect"]["note"]
            .as_str()
            .unwrap()
            .starts_with("Restart the server")
    );

    let other = rig
        .call(
            "PUT",
            &format!("/admin/api/servers/alpha/profiles/{spare}"),
            Some(&me),
            Some(json!({ "max_clients": 8 })),
        )
        .await;
    assert_eq!(other.json["effect"], Value::Null, "not the active profile");

    let switched = rig
        .call(
            "POST",
            &format!("/admin/api/servers/alpha/profiles/{spare}/activate"),
            Some(&me),
            None,
        )
        .await;
    assert_eq!(switched.status, 200, "{}", switched.json);
    assert!(
        switched.json["effect"]["restart"]
            .as_array()
            .unwrap()
            .iter()
            .any(|f| f == "rotation")
    );
    let list = rig
        .call("GET", "/admin/api/servers/alpha/profiles", Some(&me), None)
        .await;
    let active: Vec<&Value> = list
        .json
        .as_array()
        .unwrap()
        .iter()
        .filter(|p| p["active"] == true)
        .collect();
    assert_eq!(active.len(), 1);
    assert_eq!(active[0]["name"], "Spare");
    assert!(
        rig.fake
            .servers_changed
            .load(std::sync::atomic::Ordering::SeqCst)
            >= 4
    );
    let actions = rig.audit_actions().await;
    for expected in ["profile.update", "profile.activate"] {
        assert!(actions.contains(&expected.to_owned()), "{actions:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn coop_lives_can_be_unlimited_and_team_lives_sit_with_them() {
    let rig = Rig::relaxed().await;
    let me = admin(&rig).await;
    let main = rig.add_profile(rig.alpha, "Main").await;
    let path = format!("/admin/api/servers/alpha/profiles/{main}");
    let saved = rig
        .call("PUT", &path, Some(&me), Some(json!({ "coop_lives": -1 })))
        .await;
    assert_eq!(saved.status, 200, "{}", saved.json);
    assert_eq!(saved.json["profile"]["coop_lives"], -1);
    let refused = rig
        .call(
            "PUT",
            &path,
            Some(&me),
            Some(json!({ "coop_lives": -40000 })),
        )
        .await;
    assert_eq!(refused.status.as_u16() / 100, 4, "{}", refused.json);

    let (status, html) = rig
        .raw(
            "GET",
            &format!("/admin/servers/alpha/profiles/{main}"),
            Some(&me),
        )
        .await;
    assert_eq!(status, 200);
    assert!(html.contains(r#"name="coop_lives" type="number" min="-1""#));
    assert!(html.contains(r#"value="-1""#));
    let coop = html
        .find("<h2>Cooperative</h2>")
        .expect("the cooperative box");
    let team = html
        .find(r#"name="team_lives""#)
        .expect("the team lives box");
    let limits = html.find("<h2>Limits and voice</h2>").unwrap();
    assert!(
        coop < team && team < limits,
        "team lives in the cooperative box"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn openhd2s_settings_are_edited_where_its_server_runs() {
    let rig = Rig::relaxed().await;
    let me = admin(&rig).await;
    let main = rig.add_profile(rig.alpha, "Main").await;
    let path = format!("/admin/api/servers/alpha/profiles/{main}");
    let saved = rig
        .call(
            "PUT",
            &path,
            Some(&me),
            Some(json!({ "compass": "on", "carry_bodies": "off" })),
        )
        .await;
    assert_eq!(saved.status, 200, "{}", saved.json);
    let profile = &saved.json["profile"];
    assert_eq!(profile["compass"], "on");
    assert_eq!(profile["carry_bodies"], "off");
    assert_eq!(profile["knife_takedowns"], "on", "a new profile's default");
    assert_eq!(profile["simulation_fixes"], "on", "a new profile's default");
    assert_eq!(profile["climb_vehicles"], "on", "a new profile's default");
    assert_eq!(profile["check_tables"], "on", "a new profile's default");
    assert_eq!(profile["coop_disguise"], "server");
    let refused = rig
        .call("PUT", &path, Some(&me), Some(json!({ "compass": "maybe" })))
        .await;
    assert_eq!(refused.status.as_u16() / 100, 4, "{}", refused.json);

    let (status, html) = rig
        .raw(
            "GET",
            &format!("/admin/servers/alpha/profiles/{main}"),
            Some(&me),
        )
        .await;
    assert_eq!(status, 200);
    // The rig's server is Sabre Squadron's: the official one on Windows, OpenHD2's elsewhere.
    for key in [
        "compass",
        "knife_takedowns",
        "carry_bodies",
        "coop_disguise",
        "simulation_fixes",
        "climb_vehicles",
        "check_tables",
    ] {
        assert_eq!(
            html.contains(&format!(r#"<select name="{key}">"#)),
            !cfg!(windows),
            "{key}"
        );
    }
    if !cfg!(windows) {
        assert!(html.contains(r#"<option value="on" selected>On</option>"#));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn passwords_never_come_back() {
    let rig = Rig::relaxed().await;
    let me = admin(&rig).await;
    let main = rig.add_profile(rig.alpha, "Main").await;
    let path = format!("/admin/api/servers/alpha/profiles/{main}");
    let set = rig
        .call(
            "PUT",
            &path,
            Some(&me),
            Some(json!({ "password": "letmein1", "admin_pass": "boss1234" })),
        )
        .await;
    assert_eq!(set.status, 200, "{}", set.json);
    let shown = rig.call("GET", &path, Some(&me), None).await;
    assert_eq!(shown.json["has_password"], true);
    assert_eq!(shown.json["has_admin_pass"], true);
    let settings = rig
        .call("GET", "/admin/api/servers/alpha/settings", Some(&me), None)
        .await;
    let audit = rig.call("GET", "/admin/api/audit", Some(&me), None).await;
    for text in [&set.json, &shown.json, &settings.json, &audit.json].map(Value::to_string) {
        assert!(
            !text.contains("letmein1") && !text.contains("boss1234"),
            "{text}"
        );
    }
    let kept = rig
        .call(
            "PUT",
            &path,
            Some(&me),
            Some(json!({ "password": "", "max_clients": 10 })),
        )
        .await;
    assert_eq!(kept.json["profile"]["has_password"], true, "empty keeps it");
    let removed = rig
        .call(
            "PUT",
            &path,
            Some(&me),
            Some(json!({ "remove_password": true })),
        )
        .await;
    assert_eq!(removed.json["profile"]["has_password"], false);
    assert_eq!(removed.json["profile"]["has_admin_pass"], true);
}

#[tokio::test(flavor = "multi_thread")]
async fn bad_profiles_are_refused() {
    let rig = Rig::relaxed().await;
    let me = admin(&rig).await;
    let main = rig.add_profile(rig.alpha, "Main").await;
    let profiles = "/admin/api/servers/alpha/profiles";
    let empty = rig
        .call(
            "POST",
            profiles,
            Some(&me),
            Some(json!({ "name": "Empty" })),
        )
        .await;
    assert_eq!(
        (empty.status.as_u16(), empty.code()),
        (400, "invalid_profile")
    );
    assert!(empty.json["error"].as_str().unwrap().contains("rotation"));
    let quote = rig
        .call(
            "PUT",
            &format!("{profiles}/{main}"),
            Some(&me),
            Some(json!({ "session_name": "x\" quit \"" })),
        )
        .await;
    assert_eq!(quote.status, 400, "{}", quote.json);
    let local = rig
        .call(
            "PUT",
            &format!("{profiles}/{main}"),
            Some(&me),
            Some(json!({ "domain": "local" })),
        )
        .await;
    // A LAN server is allowed, with a warning; a second one is not (it hosts on a fixed port).
    assert_eq!(local.status, 200, "{}", local.json);
    assert!(
        local.json["issues"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["field"] == "domain" && i["severity"] == "warning"),
        "{}",
        local.json
    );
    let bravo_main = rig.add_profile(rig.bravo, "Bravo LAN").await;
    let second = rig
        .call(
            "PUT",
            &format!("/admin/api/servers/bravo/profiles/{bravo_main}"),
            Some(&me),
            Some(json!({ "domain": "local" })),
        )
        .await;
    // Bravo's first profile is its active one.
    assert_eq!(second.status, 409, "{}", second.json);
    assert!(
        second.json["error"]
            .as_str()
            .unwrap()
            .contains("one LAN server")
    );
    let active = rig
        .call("DELETE", &format!("{profiles}/{main}"), Some(&me), None)
        .await;
    assert_eq!(active.status, 409, "the active profile stays");
    let foreign = rig.add_profile(rig.bravo, "Bravo main").await;
    let other_server = rig
        .call("GET", &format!("{profiles}/{foreign}"), Some(&me), None)
        .await;
    assert_eq!(other_server.status, 404, "a profile of another server");
    let unchanged = rig
        .call("GET", &format!("{profiles}/{main}"), Some(&me), None)
        .await;
    assert_eq!(unchanged.json["session_name"], "Test server");
}

/// A taken name is said in plain words: SQLite's own message names tables and columns.
#[tokio::test(flavor = "multi_thread")]
async fn a_taken_profile_name_says_so_without_database_names() {
    let rig = Rig::relaxed().await;
    let me = admin(&rig).await;
    let main = rig.add_profile(rig.alpha, "Main").await;
    let other = rig.add_profile(rig.alpha, "Other").await;
    let profiles = "/admin/api/servers/alpha/profiles";
    let body = Some(json!({ "name": "Main", "rotation": ["Africa2"] }));
    for (method, path) in [
        ("POST", profiles.to_owned()),
        ("PUT", format!("{profiles}/{other}")),
        ("POST", format!("{profiles}/{main}/duplicate")),
    ] {
        let reply = rig.call(method, &path, Some(&me), body.clone()).await;
        assert_eq!(reply.status, 409, "{method} {path}: {}", reply.json);
        assert_eq!(
            reply.json["error"], "a profile with this name already exists on this server",
            "{method} {path}"
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn maps_come_from_mpmaplist() {
    let rig = Rig::relaxed().await;
    let me = admin(&rig).await;
    let main = rig.add_profile(rig.alpha, "Main").await;
    let none = rig
        .call("GET", "/admin/api/servers/alpha/maps", Some(&me), None)
        .await;
    assert_eq!(none.json["found"], false);

    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("mpmaplist.txt"),
        "<GAMESTYLE type=\"HD2Multiplayer\">\n<MAP name=\"Alps3\" dir=\"a\"/>\n<MAP name=\"Hanger\" dir=\"h\"/>\n</GAMESTYLE>\n<GAMESTYLE type=\"Cooperative\">\n<MAP name=\"Coop1\" dir=\"c\"/>\n</GAMESTYLE>\n",
    )
    .unwrap();
    let mut alpha = rig.store().server(rig.alpha).await.unwrap();
    alpha.settings.game_dir = dir.path().to_path_buf();
    rig.store()
        .update_server(rig.alpha, alpha.settings)
        .await
        .unwrap();

    let maps = rig
        .call("GET", "/admin/api/servers/alpha/maps", Some(&me), None)
        .await;
    assert_eq!(maps.json["found"], true);
    assert_eq!(
        maps.json["styles"]["objectives"],
        json!(["Alps3", "Hanger"])
    );
    assert_eq!(maps.json["styles"]["cooperative"], json!(["Coop1"]));
    let saved = rig
        .call(
            "PUT",
            &format!("/admin/api/servers/alpha/profiles/{main}"),
            Some(&me),
            Some(json!({ "rotation": ["Alps3", "Coop1"] })),
        )
        .await;
    assert_eq!(saved.status, 200, "unknown maps warn, they do not refuse");
    let issues = saved.json["issues"].to_string();
    assert!(
        issues.contains("Coop1 is not listed for Objectives"),
        "{issues}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn settings_are_validated() {
    let rig = Rig::relaxed().await;
    let me = admin(&rig).await;
    let server = "/admin/api/servers/alpha";
    let refused = [
        (
            "PUT",
            "announcements",
            json!({ "mode": "rotate", "interval_seconds": 5 }),
        ),
        (
            "PUT",
            "announcements",
            json!({ "mode": "rotate", "interval_seconds": 300, "messages": ["x".repeat(301)] }),
        ),
        (
            "PUT",
            "watchdog",
            json!({
                "watchdog": true, "start_attempts": 3, "start_timeout_seconds": 120,
                "unresponsive_after_seconds": 60, "cpu_runaway_percent": 80.0,
                "crash_loop_crashes": 5, "crash_loop_within_seconds": 900, "stop_grace_seconds": 10
            }),
        ),
        (
            "PUT",
            "watchdog",
            json!({
                "start_attempts": 0, "start_timeout_seconds": 120, "unresponsive_after_seconds": 60,
                "crash_loop_crashes": 5, "crash_loop_within_seconds": 900, "stop_grace_seconds": 10
            }),
        ),
        (
            "POST",
            "schedules",
            json!({ "kind": "daily", "at": "04:00", "days": [] }),
        ),
        (
            "POST",
            "schedules",
            json!({ "kind": "daily", "at": "25:00", "days": ["monday"] }),
        ),
        ("POST", "schedules", json!({ "kind": "every", "hours": 0 })),
        ("POST", "schedules", json!({ "kind": "hourly" })),
    ];
    for (method, section, body) in refused {
        let reply = rig
            .call(
                method,
                &format!("{server}/{section}"),
                Some(&me),
                Some(body.clone()),
            )
            .await;
        assert_eq!(reply.status, 400, "{section} {body}: {}", reply.json);
    }
    let hint = rig
        .call(
            "PATCH",
            server,
            Some(&me),
            Some(json!({ "appeal_hint": "x".repeat(44) })),
        )
        .await;
    assert_eq!(hint.status, 400);
    let nameless = rig
        .call("PATCH", server, Some(&me), Some(json!({ "name": "  " })))
        .await;
    assert_eq!(nameless.status, 400);

    let watchdog_off = json!({
        "start_attempts": 3, "start_timeout_seconds": 120, "unresponsive_after_seconds": 60,
        "crash_loop_crashes": 5, "crash_loop_within_seconds": 900, "stop_grace_seconds": 10
    });
    let ok = rig
        .call(
            "PUT",
            &format!("{server}/watchdog"),
            Some(&me),
            Some(watchdog_off),
        )
        .await;
    assert_eq!(ok.status, 200, "{}", ok.json);
    let settings = rig
        .call("GET", &format!("{server}/settings"), Some(&me), None)
        .await;
    assert_eq!(settings.json["policy"]["watchdog"], false);
    assert_eq!(settings.json["policy"]["cpu_runaway"], Value::Null);
    assert_eq!(
        settings.json["policy"]["query_every"], 2,
        "untouched fields stay"
    );
    assert_eq!(
        (
            &settings.json["policy"]["resume_rotation"],
            &settings.json["policy"]["skip_trouble_map"]
        ),
        (&json!(true), &json!(true)),
        "the rotation switches stay on when left out"
    );
    let rotation_off = json!({
        "start_attempts": 3, "start_timeout_seconds": 120, "unresponsive_after_seconds": 60,
        "crash_loop_crashes": 5, "crash_loop_within_seconds": 900, "stop_grace_seconds": 10,
        "resume_rotation": false, "skip_trouble_map": false
    });
    let ok = rig
        .call(
            "PUT",
            &format!("{server}/watchdog"),
            Some(&me),
            Some(rotation_off),
        )
        .await;
    assert_eq!(ok.status, 200, "{}", ok.json);
    let settings = rig
        .call("GET", &format!("{server}/settings"), Some(&me), None)
        .await;
    assert_eq!(settings.json["policy"]["resume_rotation"], false);
    assert_eq!(settings.json["policy"]["skip_trouble_map"], false);
    let (_, html) = rig
        .raw("GET", "/admin/servers/alpha/settings", Some(&me))
        .await;
    assert!(
        html.contains("name=\"resume_rotation\" data-bool>"),
        "unchecked"
    );

    for i in 0..10 {
        let added = rig
            .call(
                "POST",
                &format!("{server}/schedules"),
                Some(&me),
                Some(json!({ "kind": "every", "hours": i + 1, "wait_for_empty_minutes": 15, "announce": true })),
            )
            .await;
        assert_eq!(added.status, 201, "{}", added.json);
    }
    let eleventh = rig
        .call(
            "POST",
            &format!("{server}/schedules"),
            Some(&me),
            Some(json!({ "kind": "every", "hours": 12 })),
        )
        .await;
    assert_eq!(eleventh.status, 409);
    let gone = rig
        .call("DELETE", &format!("{server}/schedules/10"), Some(&me), None)
        .await;
    assert_eq!(gone.status, 404);
    let removed = rig
        .call("DELETE", &format!("{server}/schedules/0"), Some(&me), None)
        .await;
    assert_eq!(removed.status, 200);
    let settings = rig
        .call("GET", &format!("{server}/settings"), Some(&me), None)
        .await;
    assert_eq!(settings.json["schedules"].as_array().unwrap().len(), 9);
    assert_eq!(settings.json["schedules"][0]["rule"]["hours"], 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn announcements_take_placeholders_and_a_welcome_message() {
    let rig = Rig::relaxed().await;
    let me = admin(&rig).await;
    let put = |body: Value| {
        let rig = &rig;
        let me = &me;
        async move {
            rig.call(
                "PUT",
                "/admin/api/servers/alpha/announcements",
                Some(me),
                Some(body),
            )
            .await
        }
    };
    let base = || {
        json!({
            "mode": "rotate", "interval_seconds": 300, "skip_when_empty": true,
            "messages": ["Now on {map}, next {next_map} ({players}/{max_players})"]
        })
    };
    let mut typo = base();
    typo["messages"] = json!(["Now on {mpa}"]);
    let reply = put(typo).await;
    assert_eq!(reply.status, 400);
    assert!(
        reply.json["error"].as_str().unwrap().contains("{mpa}"),
        "{}",
        reply.json
    );
    let mut name_in_message = base();
    name_in_message["messages"] = json!(["Hi {name}"]);
    assert_eq!(
        put(name_in_message).await.status,
        400,
        "{{name}} is for the welcome"
    );
    let mut welcome = base();
    welcome["welcome"] = json!("  Welcome {name} to {server}!  ");
    let reply = put(welcome).await;
    assert_eq!(reply.status, 200, "{}", reply.json);
    let stored = rig.store().server(rig.alpha).await.unwrap();
    assert_eq!(
        stored.settings.announcements.welcome,
        "Welcome {name} to {server}!"
    );
    let page = rig
        .raw("GET", "/admin/servers/alpha/settings", Some(&me))
        .await
        .1;
    assert!(page.contains("Welcome message"));
    assert!(
        page.contains(r#"value="Welcome {name} to {server}!""#),
        "{page}"
    );
    // Leaving it out turns it off.
    assert_eq!(put(base()).await.status, 200);
    let stored = rig.store().server(rig.alpha).await.unwrap();
    assert_eq!(stored.settings.announcements.welcome, "");
}
