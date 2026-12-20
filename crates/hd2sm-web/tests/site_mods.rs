//! Mods on the public site (Phase 5c): what server pages say players need, and downloads: only for mods a
//! listed or unlisted server runs with, with ETag, Range, a redirect for packages hosted elsewhere, and a
//! per-address limit.

mod common;

use std::net::SocketAddr;
use std::path::Path;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, Request, StatusCode, header};
use common::Rig;
use hd2sm_core::model::ServerId;
use hd2sm_core::mods::ModInfo;
use hd2sm_core::public::{Listing, PublicSettings};
use hd2sm_store::NewInstance;
use hd2sm_web::mods::{AddVersion, ClientChoice, Library, Source};
use hd2sm_web::site::{self, Public, PublicConfig};
use tower::ServiceExt;

async fn get(
    router: &Router,
    path: &str,
    from: [u8; 4],
    headers: &[(header::HeaderName, &str)],
) -> (StatusCode, HeaderMap, Vec<u8>) {
    let mut request = Request::builder().uri(path).body(Body::empty()).unwrap();
    for (name, value) in headers {
        request
            .headers_mut()
            .insert(name.clone(), value.parse().unwrap());
    }
    request
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::from((from, 40_000))));
    let response = router.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, headers, body.to_vec())
}

async fn add(rig: &Rig, library: &Library, dir: &Path, slug: &str, client: ClientChoice) -> i64 {
    let source = dir.join(format!("src-{slug}"));
    std::fs::create_dir_all(source.join("maps")).unwrap();
    std::fs::write(
        source.join("maps").join(format!("{slug}.dta")),
        slug.repeat(50),
    )
    .unwrap();
    let (_, version) = library
        .add_version(
            rig.store(),
            AddVersion {
                slug: slug.into(),
                version: "1".into(),
                info: Some(ModInfo {
                    name: format!("Mod {slug}"),
                    description: String::new(),
                    author: String::new(),
                    homepage: Some(format!("https://example.org/{slug}")),
                }),
                notes: "Install over a clean game.".into(),
                source: Source::Folder(source),
                client,
                allow_executables: false,
                added_by: "test".into(),
                uploads: false,
            },
            rig.now(),
        )
        .await
        .unwrap();
    version.id
}

async fn built_with(rig: &Rig, server: ServerId, base: i64, mods: Vec<i64>) {
    rig.store()
        .save_instance(
            server,
            NewInstance {
                base_id: base,
                mods,
                path: "D:/instances/x".into(),
                game_dir: "D:/instances/x/game".into(),
                files: 1,
                bytes: 1,
                linked: 1,
                symlinked: 0,
                conflicts: 0,
                replaced_base: 0,
            },
            rig.now(),
        )
        .await
        .unwrap();
}

async fn setup(dir: &Path) -> (Rig, Router, Vec<u8>) {
    let rig = Rig::relaxed().await;
    let library = Library::new(dir.join("mods"));
    let cmp = add(&rig, &library, dir, "cmp", ClientChoice::Server).await;
    let link = add(
        &rig,
        &library,
        dir,
        "linked",
        ClientChoice::Url("https://example.org/linked.zip".into()),
    )
    .await;
    let server_only = add(&rig, &library, dir, "serveronly", ClientChoice::None).await;
    let secret = add(&rig, &library, dir, "secret", ClientChoice::Server).await;
    add(&rig, &library, dir, "unused", ClientChoice::Server).await;
    let base = rig
        .store()
        .add_base_install(
            "Vanilla".into(),
            dir.join("base"),
            vec![],
            vec![],
            false,
            rig.now(),
        )
        .await
        .unwrap();
    built_with(&rig, rig.alpha, base.id, vec![cmp, link, server_only]).await;
    built_with(&rig, rig.bravo, base.id, vec![secret]).await;
    rig.store()
        .set_public_settings(
            rig.alpha,
            PublicSettings {
                listing: Listing::Listed,
                ..PublicSettings::default()
            },
            rig.now(),
        )
        .await
        .unwrap();
    let zip = std::fs::read(dir.join("mods").join("cmp").join("1").join("server.zip")).unwrap();
    let router = site::router(Public::new(
        rig.fake.clone(),
        PublicConfig {
            mods_dir: Some(dir.join("mods")),
            downloads_per_hour: 3,
            ..PublicConfig::default()
        },
    ));
    (rig, router, zip)
}

#[tokio::test(flavor = "multi_thread")]
async fn server_pages_say_what_players_need() {
    let dir = hd2sm_win::testing::scratch();
    let (_rig, router, _) = setup(dir.path()).await;
    let (status, _, page) = get(&router, "/s/alpha", [203, 0, 113, 1], &[]).await;
    assert_eq!(status, 200);
    let page = String::from_utf8(page).unwrap();
    for needle in [
        "<h2>Mods</h2>",
        "<a href=\"/mods/cmp/1/download\" download>Download</a>",
        "<a href=\"https://example.org/linked.zip\" rel=\"nofollow noopener noreferrer\">Get it here</a>",
        "nothing (server only)",
        "Install over a clean game.",
        "SHA-256 ",
    ] {
        assert!(page.contains(needle), "{needle} missing");
    }
    assert!(!page.contains("secret") && !page.contains("unused"));
    let (_, _, json) = get(&router, "/api/public/servers/alpha", [203, 0, 113, 1], &[]).await;
    let json: serde_json::Value = serde_json::from_slice(&json).unwrap();
    let mods = json["mods"].as_array().unwrap();
    assert_eq!(
        mods.iter()
            .map(|m| m["players_need"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["download", "link", "none"],
        "in load order"
    );
    assert_eq!(mods[0]["get"], "/mods/cmp/1/download");
    assert_eq!(mods[0]["sha256"].as_str().unwrap().len(), 64);
}

#[tokio::test(flavor = "multi_thread")]
async fn downloads_stream_resume_and_stay_limited() {
    let dir = hd2sm_win::testing::scratch();
    let (_rig, router, zip) = setup(dir.path()).await;
    let from = [203, 0, 113, 5];

    let (status, headers, body) = get(&router, "/mods/cmp/1/download", from, &[]).await;
    assert_eq!(status, 200);
    assert_eq!(body, zip);
    assert_eq!(headers[header::CONTENT_TYPE], "application/zip");
    assert_eq!(
        headers[header::CONTENT_DISPOSITION],
        "attachment; filename=\"cmp-1.zip\""
    );
    assert_eq!(headers[header::ACCEPT_RANGES], "bytes");
    assert_eq!(
        headers[header::CONTENT_LENGTH],
        zip.len().to_string().as_str()
    );
    let etag = headers[header::ETAG].to_str().unwrap().to_owned();
    assert_eq!(etag.len(), 66);

    let (status, headers, body) = get(
        &router,
        "/mods/cmp/1/download",
        from,
        &[(header::RANGE, "bytes=0-9")],
    )
    .await;
    assert_eq!(status, 206);
    assert_eq!(body, zip[..10]);
    assert_eq!(
        headers[header::CONTENT_RANGE],
        format!("bytes 0-9/{}", zip.len()).as_str()
    );
    let (status, _, _) = get(
        &router,
        "/mods/cmp/1/download",
        from,
        &[(header::RANGE, "bytes=999999-")],
    )
    .await;
    assert_eq!(status, 416);
    let (status, _, body) = get(
        &router,
        "/mods/cmp/1/download",
        [203, 0, 113, 6],
        &[(header::IF_NONE_MATCH, etag.as_str())],
    )
    .await;
    assert_eq!((status, body.len()), (StatusCode::NOT_MODIFIED, 0));

    let (status, headers, _) = get(&router, "/mods/linked/1/download", from, &[]).await;
    assert_eq!(status, 302);
    assert_eq!(headers[header::LOCATION], "https://example.org/linked.zip");
    for path in [
        "/mods/serveronly/1/download",
        "/mods/secret/1/download",
        "/mods/unused/1/download",
        "/mods/cmp/2/download",
        "/mods/nothing/1/download",
    ] {
        let (status, _, _) = get(&router, path, [203, 0, 113, 7], &[]).await;
        assert_eq!(status, 404, "{path}");
    }

    // Three an hour: the third request from that address (the 416 counted) was the last.
    let (status, headers, _) = get(&router, "/mods/cmp/1/download", from, &[]).await;
    assert_eq!(status, 429);
    assert_eq!(headers[header::RETRY_AFTER], "1200");
    let (status, _, _) = get(&router, "/mods/cmp/1/download", [203, 0, 113, 8], &[]).await;
    assert_eq!(status, 200, "another address is not affected");
}
