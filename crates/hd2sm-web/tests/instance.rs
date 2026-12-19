//! A server's instance through the admin API (Phase 4d): choosing what it is built from, a rebuild job
//! that stops the server, builds base + mod and starts it again, a check job, the Instance tab, and
//! starts being refused while a job runs.

mod common;

use std::path::Path;
use std::sync::atomic::Ordering;
use std::time::Duration;

use common::{Rig, Session};
use hd2sm_core::instance::ExeFound;
use hd2sm_core::model::{DesiredState, ExeKind};
use hd2sm_core::mods::ModInfo;
use hd2sm_core::rbac::{Assignment, Role, Scope};
use hd2sm_web::admin::AdminConfig;
use hd2sm_web::jobs::{Job, JobKind, JobState};
use hd2sm_web::mods::{AddVersion, ClientChoice, Source};
use serde_json::{Value, json};

const MAPLIST: &str = r#"<GAMESTYLE type="hd2multiplayer"><MAP name="Alps3"></MAP></GAMESTYLE>"#;

async fn setup(dir: &Path) -> (Rig, Session) {
    let rig = Rig::new(AdminConfig {
        require_totp_for_admins: false,
        mods_dir: Some(dir.join("mods")),
        instances_dir: Some(dir.join("instances")),
        ..AdminConfig::default()
    })
    .await;
    let base = dir.join("base");
    std::fs::create_dir_all(base.join("maps")).unwrap();
    std::fs::write(
        base.join(ExeKind::SabreSquadron.exe_file_name()),
        b"MZ fake",
    )
    .unwrap();
    std::fs::write(base.join("maps").join("Alps3.dta"), b"abc").unwrap();
    std::fs::write(base.join("mpmaplist.txt"), MAPLIST).unwrap();
    let files = hd2sm_win::files::scan(&base, |_| {}).unwrap().files;
    let exe = files
        .iter()
        .find(|f| f.path == ExeKind::SabreSquadron.exe_file_name())
        .unwrap()
        .clone();
    rig.store()
        .add_base_install(
            "Vanilla".into(),
            base,
            vec![ExeFound {
                kind: ExeKind::SabreSquadron,
                file: exe.path,
                sha256: exe.sha256,
                build: None,
            }],
            files,
            false,
            rig.now(),
        )
        .await
        .unwrap();
    let cmp = dir.join("cmp");
    std::fs::create_dir_all(cmp.join("maps")).unwrap();
    std::fs::write(cmp.join("maps").join("Brest.dta"), b"brest").unwrap();
    rig.admin
        .mod_library()
        .unwrap()
        .add_version(
            rig.store(),
            AddVersion {
                slug: "cmp".into(),
                version: "1".into(),
                info: Some(ModInfo {
                    name: "CMP".into(),
                    description: String::new(),
                    author: String::new(),
                    homepage: None,
                }),
                notes: String::new(),
                source: Source::Folder(cmp),
                client: ClientChoice::None,
                allow_executables: false,
                added_by: "test".into(),
                uploads: false,
            },
            rig.now(),
        )
        .await
        .unwrap();
    let admin = rig
        .user("admin", vec![Assignment::installation_admin()])
        .await;
    let session = rig.session(admin, false).await;
    (rig, session)
}

async fn until_done(rig: &Rig, session: &Session) -> Value {
    for _ in 0..200 {
        let reply = rig
            .call(
                "GET",
                "/admin/api/servers/alpha/instance",
                Some(session),
                None,
            )
            .await;
        let state = reply.json["job"]["state"].as_str().unwrap_or("").to_owned();
        if state == "done" || state == "failed" {
            return reply.json;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the job did not end");
}

#[tokio::test(flavor = "multi_thread")]
async fn rebuild_jobs_stop_build_and_start_again() {
    let dir = hd2sm_win::testing::scratch();
    let (rig, admin) = setup(dir.path()).await;
    let before = rig
        .call(
            "GET",
            "/admin/api/servers/alpha/instance",
            Some(&admin),
            None,
        )
        .await;
    assert_eq!(before.status, 200, "{}", before.json);
    assert_eq!(before.json["plan"], Value::Null);
    assert_eq!(before.json["base_choices"], json!(["Vanilla"]));
    assert_eq!(before.json["mod_choices"][0]["versions"], json!(["1"]));
    let reply = rig
        .call(
            "POST",
            "/admin/api/servers/alpha/instance/rebuild",
            Some(&admin),
            None,
        )
        .await;
    assert_eq!(reply.status, 400, "no plan yet: {}", reply.json);

    for (body, status) in [
        (json!({ "base": "Nope", "mods": [] }), 400),
        (json!({ "base": "Vanilla", "mods": ["cmp"] }), 400),
        (json!({ "base": "Vanilla", "mods": ["cmp@9"] }), 400),
        (
            json!({ "base": "Vanilla", "mods": ["cmp@1", "cmp 1"] }),
            400,
        ),
        (json!({ "base": "Vanilla", "mods": ["cmp@1"] }), 200),
    ] {
        let reply = rig
            .call(
                "PUT",
                "/admin/api/servers/alpha/instance/plan",
                Some(&admin),
                Some(body.clone()),
            )
            .await;
        assert_eq!(reply.status, status, "{body}: {}", reply.json);
    }

    // The server is meant to run: the job stops it, builds, and starts it again.
    let alpha = rig.alpha;
    rig.store()
        .set_desired(alpha, DesiredState::Running)
        .await
        .unwrap();
    let changes = rig.fake.servers_changed.load(Ordering::SeqCst);
    let reply = rig
        .call(
            "POST",
            "/admin/api/servers/alpha/instance/rebuild",
            Some(&admin),
            None,
        )
        .await;
    assert_eq!(reply.status, 202, "{}", reply.json);
    let done = until_done(&rig, &admin).await;
    assert_eq!(done["job"]["state"], "done", "{done}");
    assert_eq!(done["up_to_date"], true);
    assert_eq!(done["built"]["files"], 4);
    assert_eq!(done["built"]["mods"][0]["slug"], "cmp");
    assert_eq!(
        done["map_warnings"],
        json!([]),
        "Alps3 is listed in the instance's map list"
    );
    assert_eq!(
        rig.store().server(alpha).await.unwrap().settings.desired,
        DesiredState::Running,
        "started again"
    );
    assert!(
        rig.fake.servers_changed.load(Ordering::SeqCst) >= changes + 2,
        "stop and start"
    );
    let game = dir.path().join("instances").join("alpha").join("game");
    assert_eq!(
        std::fs::read(game.join("maps").join("Brest.dta")).unwrap(),
        b"brest"
    );
    assert_eq!(
        Path::new(&rig.store().server(alpha).await.unwrap().settings.game_dir),
        std::path::absolute(&game).unwrap()
    );

    // A check finds a stray file.
    std::fs::write(game.join("stray.txt"), b"x").unwrap();
    let reply = rig
        .call(
            "POST",
            "/admin/api/servers/alpha/instance/verify",
            Some(&admin),
            None,
        )
        .await;
    assert_eq!(reply.status, 202, "{}", reply.json);
    let checked = until_done(&rig, &admin).await;
    assert_eq!(checked["job"]["state"], "failed");
    assert_eq!(checked["job"]["details"], json!(["added: stray.txt"]));
    std::fs::remove_file(game.join("stray.txt")).unwrap();

    // The page, and the job box asking to reload once the job has ended.
    let (status, html) = rig
        .raw("GET", "/admin/servers/alpha/instance", Some(&admin))
        .await;
    assert_eq!(status, 200);
    for needle in [
        "Built from <strong>Vanilla + CMP 1</strong>",
        "cmp@1",
        "hx-post=\"/admin/api/servers/alpha/instance/rebuild\"",
        "href=\"/admin/servers/alpha/instance\" class=\"current\"",
    ] {
        assert!(html.contains(needle), "{needle} missing");
    }
    let reply = rig
        .call_with(
            "GET",
            "/admin/f/servers/alpha/instance/job?poll=true",
            Some(&admin),
            None,
            &[],
        )
        .await;
    assert_eq!(
        reply.headers.get("HX-Refresh").map(|v| v.to_str().unwrap()),
        Some("true")
    );

    // While a job runs, starts are refused and a second job too.
    rig.admin
        .jobs()
        .begin(
            alpha,
            Job::new(
                JobKind::Rebuild,
                JobState::Building,
                "someone".into(),
                rig.now(),
            ),
        )
        .unwrap();
    let reply = rig
        .call("POST", "/admin/api/servers/alpha/start", Some(&admin), None)
        .await;
    assert_eq!(reply.status, 409, "{}", reply.json);
    let reply = rig
        .call(
            "POST",
            "/admin/api/servers/alpha/instance/verify",
            Some(&admin),
            None,
        )
        .await;
    assert_eq!(reply.status, 409, "{}", reply.json);
    let actions = rig.audit_actions().await;
    for action in [
        "instance.plan",
        "instance.rebuild",
        "instance.rebuilt",
        "instance.verify",
    ] {
        assert!(actions.iter().any(|a| a == action), "{action}: {actions:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn only_instance_managers_see_and_change_it() {
    let dir = hd2sm_win::testing::scratch();
    let (rig, _) = setup(dir.path()).await;
    let operator = rig
        .user(
            "op",
            vec![Assignment::new(Role::ServerOperator, Scope::Server(rig.alpha)).unwrap()],
        )
        .await;
    let operator = rig.session(operator, false).await;
    for (method, path) in [
        ("GET", "/admin/api/servers/alpha/instance"),
        ("POST", "/admin/api/servers/alpha/instance/rebuild"),
        ("POST", "/admin/api/servers/alpha/instance/verify"),
    ] {
        let reply = rig.call(method, path, Some(&operator), None).await;
        assert_eq!(reply.status, 403, "{method} {path}: {}", reply.json);
    }
    let reply = rig
        .call(
            "GET",
            "/admin/api/servers/bravo/instance",
            Some(&operator),
            None,
        )
        .await;
    assert_eq!(reply.status, 404, "bravo is not visible to them");
    let (status, html) = rig
        .raw("GET", "/admin/servers/alpha", Some(&operator))
        .await;
    assert_eq!(status, 200);
    assert!(!html.contains("/instance\""), "no Instance tab for them");
}

async fn job_state(rig: &Rig, session: &Session, wanted: &str) -> Value {
    for _ in 0..200 {
        let reply = rig
            .call(
                "GET",
                "/admin/api/servers/alpha/instance",
                Some(session),
                None,
            )
            .await;
        if reply.json["job"]["state"] == wanted {
            return reply.json;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the job never got to {wanted}");
}

fn chats(rig: &Rig) -> Vec<String> {
    rig.fake
        .sent
        .lock()
        .unwrap()
        .iter()
        .filter(|(_, c)| c.starts_with("Chat("))
        .map(|(_, c)| c.clone())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_rebuild_can_wait_for_the_server_to_empty() {
    let dir = hd2sm_win::testing::scratch();
    let (rig, admin) = setup(dir.path()).await;
    let reply = rig
        .call(
            "PUT",
            "/admin/api/servers/alpha/instance/plan",
            Some(&admin),
            Some(json!({ "base": "Vanilla", "mods": [] })),
        )
        .await;
    assert_eq!(reply.status, 200, "{}", reply.json);
    rig.store()
        .set_desired(rig.alpha, DesiredState::Running)
        .await
        .unwrap();
    let changes = rig.fake.servers_changed.load(Ordering::SeqCst);
    for minutes in [0, 241] {
        let reply = rig
            .call(
                "POST",
                "/admin/api/servers/alpha/instance/rebuild",
                Some(&admin),
                Some(json!({ "when_empty_minutes": minutes })),
            )
            .await;
        assert_eq!(reply.status, 400, "{minutes}: {}", reply.json);
    }
    // Someone is playing (the rig's alpha has a player in slot 3).
    let reply = rig
        .call(
            "POST",
            "/admin/api/servers/alpha/instance/rebuild",
            Some(&admin),
            Some(json!({ "when_empty_minutes": 5 })),
        )
        .await;
    assert_eq!(reply.status, 202, "{}", reply.json);
    assert_eq!(reply.json["state"], "waiting");
    let waiting = job_state(&rig, &admin, "waiting").await;
    assert!(
        waiting["job"]["message"]
            .as_str()
            .unwrap()
            .starts_with("waiting for the server to empty"),
        "{waiting}"
    );
    for _ in 0..100 {
        if !chats(&rig).is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(chats(&rig), [r#"Chat("Server restart in 5 minutes.")"#]);
    let reply = rig
        .call("POST", "/admin/api/servers/alpha/start", Some(&admin), None)
        .await;
    assert_eq!(reply.status, 409, "nothing else while it waits");
    let reply = rig
        .call(
            "POST",
            "/admin/api/servers/alpha/instance/cancel",
            Some(&admin),
            None,
        )
        .await;
    assert_eq!(reply.status, 202, "{}", reply.json);
    let cancelled = job_state(&rig, &admin, "cancelled").await;
    assert_eq!(cancelled["built"], Value::Null, "nothing was built");
    assert_eq!(
        chats(&rig),
        [
            r#"Chat("Server restart in 5 minutes.")"#,
            r#"Chat("Restart cancelled.")"#
        ]
    );
    assert_eq!(
        rig.fake.servers_changed.load(Ordering::SeqCst),
        changes,
        "never stopped"
    );
    let reply = rig
        .call(
            "POST",
            "/admin/api/servers/alpha/instance/cancel",
            Some(&admin),
            None,
        )
        .await;
    assert_eq!(reply.status, 409, "nothing waiting now");
    assert!(
        rig.audit_actions()
            .await
            .contains(&"instance.rebuild_cancelled".to_owned())
    );

    // Empty: it goes ahead at once.
    rig.fake
        .with_snapshot(rig.alpha, |s| s.slots = Some(Vec::new()));
    let reply = rig
        .call(
            "POST",
            "/admin/api/servers/alpha/instance/rebuild",
            Some(&admin),
            Some(json!({ "when_empty_minutes": 5 })),
        )
        .await;
    assert_eq!(reply.status, 202, "{}", reply.json);
    let done = until_done(&rig, &admin).await;
    assert_eq!(done["job"]["state"], "done", "{done}");
    assert_eq!(done["built"]["files"], 3);

    // Others may not call it off.
    let viewer = rig
        .user(
            "viewer",
            vec![Assignment::new(Role::Viewer, Scope::Server(rig.alpha)).unwrap()],
        )
        .await;
    let viewer = rig.session(viewer, false).await;
    let reply = rig
        .call(
            "POST",
            "/admin/api/servers/alpha/instance/cancel",
            Some(&viewer),
            None,
        )
        .await;
    assert_eq!(reply.status, 403);
}

const OWN_LIST: &str = "<MAP_LIST>\n<GAMESTYLE type=\"hd2multiplayer\">\n<MAP name=\"Alps3\" dir=\"Alps3_mp\"></MAP>\n<MAP name=\"Brest\" dir=\"Brest_mp\"></MAP>\n</GAMESTYLE>\n</MAP_LIST>\n";

/// A server's admin (no installation rights) changes its map list: the base install's file stays as it
/// is although the instance hard-links it, the list survives a rebuild, and it can be dropped again.
#[tokio::test(flavor = "multi_thread")]
async fn a_server_admin_edits_its_own_map_list() {
    const PATH: &str = "/admin/api/servers/alpha/map-list";
    let dir = hd2sm_win::testing::scratch();
    let (rig, admin) = setup(dir.path()).await;
    let owner = rig
        .user(
            "owner",
            vec![Assignment::new(Role::ServerAdmin, Scope::Server(rig.alpha)).unwrap()],
        )
        .await;
    let owner = rig.session(owner, false).await;
    let body = || Some(json!({ "text": OWN_LIST }));

    // No instance yet: nothing hd2sm may write to.
    let reply = rig.call("PUT", PATH, Some(&owner), body()).await;
    assert_eq!(reply.status, 409, "{}", reply.json);
    let reply = rig.call("GET", PATH, Some(&owner), None).await;
    assert!(
        reply.json["locked"]
            .as_str()
            .unwrap()
            .contains("no instance"),
        "{}",
        reply.json
    );

    let base_list = dir.path().join("base").join("mpmaplist.txt");
    let read_only = |on: bool| {
        let mut permissions = std::fs::metadata(&base_list).unwrap().permissions();
        permissions.set_readonly(on);
        std::fs::set_permissions(&base_list, permissions).unwrap();
    };
    read_only(true);
    let rebuild = async || {
        let reply = rig
            .call(
                "POST",
                "/admin/api/servers/alpha/instance/rebuild",
                Some(&admin),
                None,
            )
            .await;
        assert_eq!(reply.status, 202, "{}", reply.json);
        let done = until_done(&rig, &admin).await;
        assert_eq!(done["job"]["state"], "done", "{done}");
        done
    };
    let check = async || {
        let reply = rig
            .call(
                "POST",
                "/admin/api/servers/alpha/instance/verify",
                Some(&admin),
                None,
            )
            .await;
        assert_eq!(reply.status, 202, "{}", reply.json);
        let done = until_done(&rig, &admin).await;
        assert_eq!(done["job"]["state"], "done", "{done}");
    };
    let reply = rig
        .call(
            "PUT",
            "/admin/api/servers/alpha/instance/plan",
            Some(&admin),
            Some(json!({ "base": "Vanilla", "mods": ["cmp@1"] })),
        )
        .await;
    assert_eq!(reply.status, 200, "{}", reply.json);
    let built = rebuild().await;
    let linked = built["built"]["linked"].as_u64().unwrap();
    assert_eq!(
        linked, 2,
        "the read-only list and the mod's file are hard links: {built}"
    );
    let placed = dir
        .path()
        .join("instances")
        .join("alpha")
        .join("game")
        .join("mpmaplist.txt");

    let before = rig.call("GET", PATH, Some(&owner), None).await.json;
    assert_eq!(before["own"], false);
    assert_eq!(before["text"], MAPLIST);
    assert_eq!(before["locked"], Value::Null);

    // What the game cannot read is refused, and nothing changes.
    let reply = rig
        .call(
            "PUT",
            PATH,
            Some(&owner),
            Some(json!({ "text": OWN_LIST.replace("hd2multiplayer", "Objectives") })),
        )
        .await;
    assert_eq!(reply.status, 400, "{}", reply.json);
    assert_eq!(reply.json["code"], "bad_map_list");
    assert!(reply.json["error"].as_str().unwrap().contains("line 2"));
    assert_eq!(std::fs::read_to_string(&placed).unwrap(), MAPLIST);

    // Refused while a job works in the folder.
    let job = Job::new(
        JobKind::Rebuild,
        JobState::Building,
        "someone".into(),
        rig.now(),
    );
    rig.admin.jobs().begin(rig.alpha, job).unwrap();
    let reply = rig.call("PUT", PATH, Some(&owner), body()).await;
    assert_eq!(reply.status, 409, "{}", reply.json);
    rig.admin
        .jobs()
        .finish(rig.alpha, true, String::new(), Vec::new(), rig.now());

    let reply = rig.call("PUT", PATH, Some(&owner), body()).await;
    assert_eq!(reply.status, 200, "{}", reply.json);
    assert_eq!(reply.json["maps"], 2);
    let windows_ends = OWN_LIST.replace('\n', "\r\n");
    assert_eq!(std::fs::read_to_string(&placed).unwrap(), windows_ends);
    assert_eq!(
        std::fs::read_to_string(&base_list).unwrap(),
        MAPLIST,
        "never written through the link"
    );
    assert!(
        std::fs::metadata(&base_list)
            .unwrap()
            .permissions()
            .readonly()
    );
    check().await;

    // It outlives a rebuild, which counts the same files.
    let rebuilt = rebuild().await;
    assert_eq!(rebuilt["built"]["files"], built["built"]["files"]);
    assert_eq!(rebuilt["built"]["linked"], 1);
    assert_eq!(std::fs::read_to_string(&placed).unwrap(), windows_ends);
    check().await;

    let own = rig.call("GET", PATH, Some(&owner), None).await.json;
    assert_eq!(own["own"], true);
    assert_eq!(own["updated_by"], "owner");
    assert_eq!(own["in_place"], true);
    assert_eq!(own["inherited_changed"], false);
    assert_eq!(own["changes"][0]["only_here"], json!(["Brest"]));

    // The base's list changes later: the page says so.
    read_only(false);
    std::fs::write(&base_list, MAPLIST.replace("Alps3", "Alps4")).unwrap();
    let own = rig.call("GET", PATH, Some(&owner), None).await.json;
    assert_eq!(own["inherited_changed"], true);
    let (status, html) = rig
        .raw("GET", "/admin/servers/alpha/map-list", Some(&owner))
        .await;
    assert_eq!(status, 200);
    for needle in [
        "This server has its own list",
        "is not the one this was made from",
        "Alps4",
        "class=\"current\" aria-current=\"page\">Map list</a>",
    ] {
        assert!(html.contains(needle), "{needle} missing");
    }
    std::fs::write(&base_list, MAPLIST).unwrap();

    // Back to the base's.
    let reply = rig.call("DELETE", PATH, Some(&owner), None).await;
    assert_eq!(reply.status, 200, "{}", reply.json);
    assert_eq!(reply.json["own"], false);
    assert_eq!(std::fs::read_to_string(&placed).unwrap(), MAPLIST);
    check().await;
    let reply = rig.call("DELETE", PATH, Some(&owner), None).await;
    assert_eq!(reply.status, 409, "nothing left to drop");
    let actions = rig.audit_actions().await;
    for action in ["server.map_list", "server.map_list_reset"] {
        assert!(actions.iter().any(|a| a == action), "{action}: {actions:?}");
    }

    // A list near the game's limit gets past the body limit.
    let big = OWN_LIST.replacen(
        "<GAMESTYLE",
        &format!("<!--{}-->\n<GAMESTYLE", "\n".repeat(400_000)),
        1,
    );
    let reply = rig
        .call("PUT", PATH, Some(&owner), Some(json!({ "text": big })))
        .await;
    assert_eq!(reply.status, 200, "{}", reply.json);

    // Other servers are not theirs.
    let reply = rig
        .call(
            "PUT",
            "/admin/api/servers/bravo/map-list",
            Some(&owner),
            body(),
        )
        .await;
    assert_eq!(reply.status, 404, "{}", reply.json);
}
