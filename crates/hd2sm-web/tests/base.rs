//! Base installs as the admin site shows them (registering them is `hd2sm base` on the host).

mod common;

use std::path::PathBuf;

use common::Rig;
use hd2sm_core::instance::{ExeFound, FileEntry};
use hd2sm_core::model::ExeKind;
use hd2sm_core::rbac::{Assignment, Role, Scope};

#[tokio::test(flavor = "multi_thread")]
async fn base_installs_are_listed_for_installation_admins() {
    let rig = Rig::relaxed().await;
    rig.store()
        .add_base_install(
            "Vanilla".into(),
            PathBuf::from("D:/HD2/Vanilla"),
            vec![ExeFound {
                kind: ExeKind::SabreSquadron,
                file: ExeKind::SabreSquadron.exe_file_name().into(),
                sha256: "ab".repeat(32),
                build: None,
            }],
            vec![FileEntry {
                path: "HD2DS_SabreSquadron.exe".into(),
                size: 2048,
                sha256: "ab".repeat(32),
            }],
            true,
            rig.now(),
        )
        .await
        .unwrap();
    let admin = rig
        .user("admin", vec![Assignment::installation_admin()])
        .await;
    let admin = rig.session(admin, true).await;
    let listed = rig
        .call("GET", "/admin/api/base-installs", Some(&admin), None)
        .await;
    assert_eq!(listed.status, 200);
    assert_eq!(listed.json[0]["name"], "Vanilla");
    assert_eq!(listed.json[0]["protected"], true);
    let (status, html) = rig.raw("GET", "/admin/base-installs", Some(&admin)).await;
    assert_eq!(status, 200);
    assert!(html.contains("D:/HD2/Vanilla"));
    assert!(html.contains(if cfg!(windows) {
        "build not recognised"
    } else {
        "the OpenHD2 server"
    }));

    let server_admin = rig
        .user(
            "sadmin",
            vec![Assignment::new(Role::ServerAdmin, Scope::Server(rig.alpha)).unwrap()],
        )
        .await;
    let server_admin = rig.session(server_admin, true).await;
    let refused = rig
        .call("GET", "/admin/api/base-installs", Some(&server_admin), None)
        .await;
    assert_eq!(refused.status, 403);
}
