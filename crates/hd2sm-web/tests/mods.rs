//! The mod library through the admin API (Phase 4c): uploads, adding versions with the three kinds of
//! player package, the checks a package must pass, editing and removing.

mod common;

use std::io::Write;

use common::{Rig, Session};
use hd2sm_core::rbac::{Assignment, Role, Scope};
use hd2sm_web::admin::AdminConfig;
use serde_json::{Value, json};

fn zip_of(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, content) in entries {
        writer
            .start_file(*name, zip::write::SimpleFileOptions::default())
            .unwrap();
        writer.write_all(content).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

async fn rig(dir: &std::path::Path, max_upload_bytes: u64) -> Rig {
    Rig::new(AdminConfig {
        require_totp_for_admins: false,
        mods_dir: Some(dir.to_path_buf()),
        max_upload_bytes,
        ..AdminConfig::default()
    })
    .await
}

async fn upload(rig: &Rig, session: &Session, bytes: Vec<u8>) -> String {
    let reply = rig
        .call_raw("/admin/api/mods/uploads", session, bytes)
        .await;
    assert_eq!(reply.status, 201, "{}", reply.json);
    reply.json["upload"].as_str().unwrap().to_owned()
}

fn read_only(path: &std::path::Path) -> bool {
    std::fs::metadata(path).unwrap().permissions().readonly()
}

#[tokio::test(flavor = "multi_thread")]
async fn uploads_become_versions() {
    let dir = hd2sm_win::testing::scratch();
    let library = dir.path().join("mods");
    let rig = rig(&library, 1024 * 1024).await;
    let admin = rig
        .user("admin", vec![Assignment::installation_admin()])
        .await;
    let admin = rig.session(admin, false).await;
    let package = zip_of(&[("maps/a.dta", b"abc"), ("mpmaplist.txt", b"[objectives]")]);

    let first = upload(&rig, &admin, package.clone()).await;
    let add = |upload: &str, version: &str, extra: Value| {
        let mut body =
            json!({ "upload": upload, "slug": "cmp", "version": version, "client": "server" });
        body.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        body
    };
    let reply = rig
        .call(
            "POST",
            "/admin/api/mods",
            Some(&admin),
            Some(add(&first, "1.0", json!({}))),
        )
        .await;
    assert_eq!(reply.status, 400, "a new mod needs a name: {}", reply.json);
    let reply = rig
        .call(
            "POST",
            "/admin/api/mods",
            Some(&admin),
            Some(add(
                &first,
                "1.0",
                json!({ "name": "Combined Mod Pack", "author": "Someone", "notes": "First." }),
            )),
        )
        .await;
    assert_eq!(reply.status, 201, "{}", reply.json);
    let version = &reply.json["versions"][0];
    assert_eq!(version["files"], 2);
    assert_eq!(version["client"]["kind"], "server");
    assert_eq!(version["added_by"], "admin");
    assert_eq!(
        version["top_level"],
        json!([["maps/", 1], ["mpmaplist.txt", 1]])
    );
    let folder = library.join("cmp").join("1.0");
    let file = folder.join("files").join("maps").join("a.dta");
    assert_eq!(std::fs::read(&file).unwrap(), b"abc");
    assert!(read_only(&file), "instances will link to it");
    if cfg!(windows) {
        // The folder denies everyone changes; the attribute alone could be cleared.
        assert_eq!(hd2sm_win::files::changes_denied(&folder), Some(true));
        let mut writable = std::fs::metadata(&file).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        writable.set_readonly(false);
        std::fs::set_permissions(&file, writable).unwrap();
        assert!(std::fs::write(&file, b"changed").is_err(), "still refused");
        assert!(std::fs::remove_file(folder.join("server.zip")).is_err());
        // A version stored before the entry existed gets it when `hd2sm run` starts.
        hd2sm_win::files::deny_changes(&folder, false).unwrap();
        assert_eq!(
            hd2sm_web::mods::protect(&library, rig.store())
                .await
                .unwrap(),
            1
        );
        assert_eq!(hd2sm_win::files::changes_denied(&folder), Some(true));
        assert_eq!(
            hd2sm_web::mods::protect(&library, rig.store())
                .await
                .unwrap(),
            0,
            "once"
        );
    }
    assert_eq!(std::fs::read(folder.join("server.zip")).unwrap(), package);
    let manifest: Value =
        serde_json::from_slice(&std::fs::read(folder.join("mod.json")).unwrap()).unwrap();
    assert_eq!(manifest["files"].as_array().unwrap().len(), 2);
    assert!(
        std::fs::read_dir(library.join(".uploads"))
            .unwrap()
            .next()
            .is_none(),
        "the upload was used up"
    );

    // The same version again, a link for players, a zip of their own.
    let again = upload(&rig, &admin, package.clone()).await;
    let reply = rig
        .call(
            "POST",
            "/admin/api/mods",
            Some(&admin),
            Some(add(&again, "1.0", json!({}))),
        )
        .await;
    assert_eq!(reply.status, 409, "{}", reply.json);
    let reply = rig
        .call(
            "POST",
            "/admin/api/mods",
            Some(&admin),
            Some(add(
                &again,
                "2.0",
                json!({ "client": "url", "client_url": "https://example.org/cmp-2.0.zip" }),
            )),
        )
        .await;
    assert_eq!(reply.status, 201, "{}", reply.json);
    assert_eq!(
        reply.json["versions"][0]["client"]["url"],
        "https://example.org/cmp-2.0.zip"
    );
    let server = upload(&rig, &admin, package.clone()).await;
    let client = upload(&rig, &admin, zip_of(&[("readme.txt", b"for players")])).await;
    let reply = rig
        .call(
            "POST",
            "/admin/api/mods",
            Some(&admin),
            Some(add(
                &server,
                "3.0",
                json!({ "client": "zip", "client_upload": client }),
            )),
        )
        .await;
    assert_eq!(reply.status, 201, "{}", reply.json);
    assert!(library.join("cmp").join("3.0").join("client.zip").is_file());
    let listed = rig.call("GET", "/admin/api/mods", Some(&admin), None).await;
    assert_eq!(
        listed.json[0]["versions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v["version"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["3.0", "2.0", "1.0"]
    );

    // Details, then removal.
    let reply = rig
        .call(
            "PATCH",
            "/admin/api/mods/cmp",
            Some(&admin),
            Some(json!({ "name": "CMP", "homepage": "http://example.org" })),
        )
        .await;
    assert_eq!(reply.status, 400, "{}", reply.json);
    let reply = rig
        .call(
            "PATCH",
            "/admin/api/mods/cmp",
            Some(&admin),
            Some(json!({ "name": "CMP", "homepage": "https://example.org/cmp" })),
        )
        .await;
    assert_eq!(reply.json["name"], "CMP");
    let reply = rig
        .call(
            "DELETE",
            "/admin/api/mods/cmp/versions/1.0",
            Some(&admin),
            None,
        )
        .await;
    assert_eq!(reply.status, 200, "{}", reply.json);
    assert!(!folder.exists(), "read-only files and all");
    let reply = rig
        .call("DELETE", "/admin/api/mods/cmp", Some(&admin), None)
        .await;
    assert_eq!(reply.status, 200, "{}", reply.json);
    assert!(!library.join("cmp").exists());
    let actions = rig.audit_actions().await;
    for action in ["mod.add", "mod.update", "mod.remove_version", "mod.remove"] {
        assert!(actions.iter().any(|a| a == action), "{action}: {actions:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn bad_packages_and_bad_uploads_are_refused() {
    let dir = hd2sm_win::testing::scratch();
    let library = dir.path().join("mods");
    let rig = rig(&library, 64 * 1024).await;
    let admin = rig
        .user("admin", vec![Assignment::installation_admin()])
        .await;
    let admin = rig.session(admin, false).await;
    for (entries, needle) in [
        (
            zip_of(&[("d3d8.dll", b"MZ"), ("maps/a.dta", b"x")]),
            "hd2sm mod add",
        ),
        (zip_of(&[("../outside.txt", b"x")]), "'..'"),
        (
            zip_of(&[("maps/a.dta", b"x"), ("MAPS/A.dta", b"y")]),
            "case",
        ),
    ] {
        let id = upload(&rig, &admin, entries).await;
        let reply = rig
            .call(
                "POST",
                "/admin/api/mods",
                Some(&admin),
                Some(json!({ "upload": id, "slug": "bad", "version": "1", "name": "Bad", "client": "none" })),
            )
            .await;
        assert_eq!(reply.status, 400, "{}", reply.json);
        assert!(
            reply.json["error"].as_str().unwrap().contains(needle),
            "{}",
            reply.json
        );
    }
    assert!(!library.join("bad").exists(), "nothing was kept");
    assert!(
        std::fs::read_dir(library.join(".staging"))
            .unwrap()
            .next()
            .is_none(),
        "unpacking left nothing behind"
    );
    assert!(rig.store().mods().await.unwrap().is_empty());

    let not_zip = rig
        .call_raw("/admin/api/mods/uploads", &admin, b"hello".to_vec())
        .await;
    assert_eq!(not_zip.status, 400, "{}", not_zip.json);
    let not_dta = rig
        .call_raw("/admin/api/mods/uploads", &admin, b"ISD2 nearly".to_vec())
        .await;
    assert_eq!(not_dta.status, 400, "{}", not_dta.json);
    let big = rig
        .call_raw("/admin/api/mods/uploads", &admin, vec![b'P'; 65 * 1024])
        .await;
    assert_eq!(big.status, 413, "{}", big.json);
    let reply = rig
        .call(
            "POST",
            "/admin/api/mods",
            Some(&admin),
            Some(json!({ "upload": "../../etc", "slug": "x", "version": "1", "name": "X", "client": "none" })),
        )
        .await;
    assert_eq!(reply.status, 400, "{}", reply.json);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_dta_archive_becomes_a_version_in_the_mods_folder() {
    let dir = hd2sm_win::testing::scratch();
    let library = dir.path().join("mods");
    let rig = rig(&library, 1024 * 1024).await;
    let admin = rig
        .user("admin", vec![Assignment::installation_admin()])
        .await;
    let admin = rig.session(admin, false).await;
    let archive = b"ISD1 an archive".to_vec();

    let reply = rig
        .call_raw("/admin/api/mods/uploads", &admin, archive.clone())
        .await;
    assert_eq!(reply.status, 201, "{}", reply.json);
    assert_eq!(reply.json["kind"], "dta");
    let first = reply.json["upload"].as_str().unwrap().to_owned();
    let reply = rig
        .call(
            "POST",
            "/admin/api/mods",
            Some(&admin),
            Some(json!({
                "upload": first, "upload_name": "Big Guns.dta", "slug": "guns", "version": "1",
                "name": "Big guns", "client": "server"
            })),
        )
        .await;
    assert_eq!(reply.status, 201, "{}", reply.json);
    let version = &reply.json["versions"][0];
    assert_eq!(version["files"], 1);
    assert_eq!(version["top_level"], json!([["Mods/", 1]]));
    let folder = library.join("guns").join("1");
    let file = folder.join("files").join("Mods").join("Big Guns.dta");
    assert_eq!(std::fs::read(&file).unwrap(), archive);
    assert!(read_only(&file), "instances will link to it");
    // Players get a zip with the archive in its Mods folder.
    let zip = std::fs::read(folder.join("server.zip")).unwrap();
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(zip)).unwrap();
    assert_eq!(zip.len(), 1);
    assert_eq!(
        zip.by_index(0).unwrap().name().unwrap(),
        "Mods/Big Guns.dta"
    );
    assert!(
        std::fs::read_dir(library.join(".uploads"))
            .unwrap()
            .next()
            .is_none(),
        "the upload went"
    );

    // No name given: the mod's URL name.
    let second = upload(&rig, &admin, archive.clone()).await;
    let reply = rig
        .call(
            "POST",
            "/admin/api/mods",
            Some(&admin),
            Some(json!({ "upload": second, "slug": "guns", "version": "2", "client": "none" })),
        )
        .await;
    assert_eq!(reply.status, 201, "{}", reply.json);
    assert!(
        library
            .join("guns")
            .join("2")
            .join("files")
            .join("Mods")
            .join("guns.dta")
            .is_file()
    );

    // A bad name, and an archive offered as the players' zip, are refused.
    let third = upload(&rig, &admin, archive.clone()).await;
    for extra in [
        json!({ "upload_name": "guns.zip", "client": "none" }),
        json!({ "client": "zip", "client_upload": third }),
    ] {
        let mut body = json!({ "upload": third, "slug": "guns", "version": "3" });
        body.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let reply = rig
            .call("POST", "/admin/api/mods", Some(&admin), Some(body.clone()))
            .await;
        assert_eq!(reply.status, 400, "{body}: {}", reply.json);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn only_mod_managers_upload_and_a_library_is_needed() {
    let dir = hd2sm_win::testing::scratch();
    let rig = rig(&dir.path().join("mods"), 1024 * 1024).await;
    let server_admin = rig
        .user(
            "sa",
            vec![Assignment::new(Role::ServerAdmin, Scope::AllServers).unwrap()],
        )
        .await;
    let server_admin = rig.session(server_admin, false).await;
    let reply = rig
        .call_raw(
            "/admin/api/mods/uploads",
            &server_admin,
            zip_of(&[("a", b"x")]),
        )
        .await;
    assert_eq!(reply.status, 403, "{}", reply.json);
    let reply = rig
        .call(
            "POST",
            "/admin/api/mods",
            Some(&server_admin),
            Some(json!({ "upload": "00", "slug": "x", "version": "1", "client": "none" })),
        )
        .await;
    assert_eq!(reply.status, 403, "{}", reply.json);

    let without = Rig::relaxed().await;
    let admin = without
        .user("admin", vec![Assignment::installation_admin()])
        .await;
    let admin = without.session(admin, false).await;
    let reply = without
        .call_raw("/admin/api/mods/uploads", &admin, zip_of(&[("a", b"x")]))
        .await;
    assert_eq!(reply.status, 503, "{}", reply.json);
}

#[tokio::test(flavor = "multi_thread")]
async fn the_mods_page_shows_versions_and_the_upload_form() {
    let dir = hd2sm_win::testing::scratch();
    let rig = rig(&dir.path().join("mods"), 1024 * 1024).await;
    let admin = rig
        .user("admin", vec![Assignment::installation_admin()])
        .await;
    let admin = rig.session(admin, false).await;
    let id = upload(
        &rig,
        &admin,
        zip_of(&[("maps/a.dta", b"abc"), ("mpmaplist.txt", b"x")]),
    )
    .await;
    let reply = rig
        .call(
            "POST",
            "/admin/api/mods",
            Some(&admin),
            Some(json!({
                "upload": id, "slug": "cmp", "version": "2.4.8", "client": "url",
                "client_url": "https://example.org/cmp.zip", "name": "<b>CMP</b>",
                "notes": "Fixes."
            })),
        )
        .await;
    assert_eq!(reply.status, 201, "{}", reply.json);
    let (status, html) = rig.raw("GET", "/admin/mods", Some(&admin)).await;
    assert_eq!(status, 200);
    for needle in [
        "data-upload=\"/admin/api/mods/uploads\"",
        "&#60;b&#62;CMP&#60;/b&#62;",
        "2.4.8",
        "maps/ (1), mpmaplist.txt",
        "href=\"https://example.org/cmp.zip\"",
        "Fixes.",
        "hx-delete=\"/admin/api/mods/cmp/versions/2.4.8\"",
    ] {
        assert!(html.contains(needle), "{needle} missing");
    }
    assert!(!html.contains("<b>CMP</b>"));
}
