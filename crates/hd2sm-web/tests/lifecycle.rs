//! Adding, renumbering and deleting servers on the admin site (Phase 6e): the checks, the build job of a
//! new server, the instance folder going with a deleted one, permissions and the pages.

mod common;

use std::net::UdpSocket;
use std::path::Path;
use std::time::Duration;

use common::{Rig, Session};
use hd2sm_core::instance::ExeFound;
use hd2sm_core::model::{DesiredState, ExeKind};
use hd2sm_core::rbac::{Assignment, Role, Scope};
use hd2sm_web::admin::AdminConfig;
use serde_json::{Value, json};

const MAPLIST: &str = r#"<GAMESTYLE type="hd2multiplayer"><MAP name="Brest"></MAP></GAMESTYLE>"#;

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
    std::fs::write(base.join("maps").join("Brest.dta"), b"abc").unwrap();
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
    let admin = rig
        .user("admin", vec![Assignment::installation_admin()])
        .await;
    let session = rig.session(admin, true).await;
    (rig, session)
}

/// A free port block to create servers on (UDP, as the server uses them), from `from` on.
fn free_port_from(from: u16) -> u16 {
    for start in (from..60000).step_by(10) {
        if (start..start + 4).all(|p| UdpSocket::bind(("0.0.0.0", p)).is_ok()) {
            return start;
        }
    }
    panic!("no free port block");
}

fn free_port() -> u16 {
    free_port_from(29101)
}

async fn until_built(rig: &Rig, session: &Session, slug: &str) -> Value {
    for _ in 0..200 {
        let reply = rig
            .call(
                "GET",
                &format!("/admin/api/servers/{slug}/instance"),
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
    panic!("the build did not end");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_new_server_is_built_from_a_base_install() {
    let dir = hd2sm_win::testing::scratch();
    let (rig, admin) = setup(dir.path()).await;
    let port = free_port();
    let create = |body: Value| {
        let rig = &rig;
        let admin = &admin;
        async move {
            rig.call("POST", "/admin/api/servers", Some(admin), Some(body))
                .await
        }
    };
    let body = |slug: &str, port: u16, base: &str| json!({ "slug": slug, "name": "Charlie Ops", "port": port, "base": base });
    for (bad, status) in [
        (body("Charlie!", port, "Vanilla"), 400),
        (body("charlie", port, "Nope"), 400),
        (body("charlie", 11002, "Vanilla"), 409),
        (body("alpha", port, "Vanilla"), 409),
    ] {
        let reply = create(bad.clone()).await;
        assert_eq!(reply.status, status, "{bad}: {}", reply.json);
    }
    // A port another program holds.
    let held = UdpSocket::bind(("0.0.0.0", port + 1)).unwrap();
    let reply = create(body("charlie", port, "Vanilla")).await;
    assert_eq!(reply.status, 409, "{}", reply.json);
    assert!(
        reply.json["error"]
            .as_str()
            .unwrap()
            .contains("another program")
    );
    drop(held);
    assert_eq!(
        rig.store().servers().await.unwrap().len(),
        2,
        "nothing left behind by the refusals"
    );

    let reply = create(body("charlie", port, "Vanilla")).await;
    assert_eq!(reply.status, 201, "{}", reply.json);
    assert_eq!(reply.json["slug"], "charlie");
    assert_eq!(reply.json["notes"], json!([]));
    let charlie = rig.store().server_by_slug("charlie".into()).await.unwrap();
    assert_eq!(charlie.settings.desired, DesiredState::Stopped);
    let profile = rig
        .store()
        .profile(charlie.active_profile.unwrap())
        .await
        .unwrap()
        .profile;
    assert_eq!(profile.session_name.as_str(), "Charlie Ops");
    assert_eq!(profile.rotation[0].as_str(), "Brest");
    let built = until_built(&rig, &admin, "charlie").await;
    assert_eq!(built["job"]["state"], "done", "{built}");
    let instance = dir.path().join("instances").join("charlie");
    assert!(
        instance
            .join("game")
            .join(ExeKind::SabreSquadron.exe_file_name())
            .exists()
    );
    assert!(
        rig.audit_actions()
            .await
            .contains(&"server.create".to_owned())
    );

    // Its port changes only while it is stopped.
    let other = free_port_from(port + 10);
    rig.store()
        .set_desired(charlie.id, DesiredState::Running)
        .await
        .unwrap();
    let patch = |port: u16| {
        let rig = &rig;
        let admin = &admin;
        async move {
            rig.call(
                "PATCH",
                "/admin/api/servers/charlie",
                Some(admin),
                Some(json!({ "port": port })),
            )
            .await
        }
    };
    assert_eq!(patch(other).await.status, 409);
    rig.store()
        .set_desired(charlie.id, DesiredState::Stopped)
        .await
        .unwrap();
    assert_eq!(patch(11011).await.status, 409, "bravo's");
    let reply = patch(other).await;
    assert_eq!(reply.status, 200, "{}", reply.json);
    assert_eq!(
        rig.store()
            .server(charlie.id)
            .await
            .unwrap()
            .settings
            .port
            .get(),
        other
    );

    // Deleting: only with the name typed again, not while it is set to run; the folder goes too.
    let delete = |confirm: &str| {
        let rig = &rig;
        let admin = &admin;
        let path = format!("/admin/api/servers/charlie?confirm={confirm}");
        async move { rig.call("DELETE", &path, Some(admin), None).await }
    };
    assert_eq!(delete("alpha").await.status, 400);
    rig.store()
        .set_desired(charlie.id, DesiredState::Running)
        .await
        .unwrap();
    assert_eq!(delete("charlie").await.status, 409);
    rig.store()
        .set_desired(charlie.id, DesiredState::Stopped)
        .await
        .unwrap();
    let reply = delete("charlie").await;
    assert_eq!(reply.status, 200, "{}", reply.json);
    assert!(!instance.exists(), "the instance folder is gone");
    assert!(rig.store().server_by_slug("charlie".into()).await.is_err());
    assert!(
        rig.audit_actions()
            .await
            .contains(&"server.delete".to_owned())
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn deleting_needs_sudo_and_the_permission_and_a_stopped_server() {
    let dir = hd2sm_win::testing::scratch();
    let (rig, admin) = setup(dir.path()).await;
    // A server whose process runs (stored as stopped, say while it stops).
    let bravo = "/admin/api/servers/bravo?confirm=bravo";
    rig.fake.with_snapshot(rig.bravo, |s| s.pid = Some(4243));
    assert_eq!(
        rig.call("DELETE", bravo, Some(&admin), None).await.status,
        409
    );
    rig.fake.with_snapshot(rig.bravo, |s| s.pid = None);

    // Without sudo.
    let no_sudo = rig
        .user("admin2", vec![Assignment::installation_admin()])
        .await;
    let no_sudo = rig.session(no_sudo, false).await;
    let reply = rig.call("DELETE", bravo, Some(&no_sudo), None).await;
    assert_eq!(reply.status, 403);
    assert_eq!(reply.json["code"], "sudo_required");
    // Without the permission.
    let server_admin = rig
        .user(
            "badmin",
            vec![Assignment::new(Role::ServerAdmin, Scope::Server(rig.bravo)).unwrap()],
        )
        .await;
    let server_admin = rig.session(server_admin, true).await;
    assert_eq!(
        rig.call("DELETE", bravo, Some(&server_admin), None)
            .await
            .status,
        403
    );
    let reply = rig
        .call(
            "POST",
            "/admin/api/servers",
            Some(&server_admin),
            Some(
                json!({ "slug": "delta", "name": "Delta", "port": free_port_from(39101), "base": "Vanilla" }),
            ),
        )
        .await;
    assert_eq!(reply.status, 403);
    let settings = rig
        .raw("GET", "/admin/servers/bravo/settings", Some(&server_admin))
        .await
        .1;
    assert!(settings.contains("Game port"));
    assert!(!settings.contains("Delete this server"));
    let dashboard = rig.raw("GET", "/admin/", Some(&server_admin)).await.1;
    assert!(!dashboard.contains("Add a server"));

    // The admin sees both; bravo is never built, so only its records go.
    let settings = rig
        .raw("GET", "/admin/servers/bravo/settings", Some(&admin))
        .await
        .1;
    assert!(settings.contains("Delete this server"));
    let dashboard = rig.raw("GET", "/admin/", Some(&admin)).await.1;
    assert!(dashboard.contains("Add a server"));
    assert!(dashboard.contains("<option>Vanilla</option>"));
    let reply = rig.call("DELETE", bravo, Some(&admin), None).await;
    assert_eq!(reply.status, 200, "{}", reply.json);
    assert_eq!(reply.json["folder"], Value::Null);
}
