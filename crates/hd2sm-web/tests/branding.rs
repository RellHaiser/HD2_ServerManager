//! The public site's own look: images uploaded and checked, the site's and a server's settings through the
//! admin API (with their permissions), and what the public site then serves.

mod common;

use std::net::SocketAddr;

use axum::Router;
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Request, StatusCode, header};
use common::Rig;
use hd2sm_core::public::{Listing, PublicSettings};
use hd2sm_core::rbac::{Assignment, Role, Scope};
use hd2sm_web::admin::AdminConfig;
use hd2sm_web::site::{self, Public, PublicConfig};
use serde_json::{Value, json};
use tower::ServiceExt;

fn png(width: u32, height: u32) -> Vec<u8> {
    let mut b = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    b.extend(width.to_be_bytes());
    b.extend(height.to_be_bytes());
    b.extend([8, 6, 0, 0, 0, 0, 0, 0, 0]);
    b
}

async fn get(router: &Router, path: &str) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let mut request = Request::builder().uri(path).body(Body::empty()).unwrap();
    request
        .extensions_mut()
        .insert(ConnectInfo(SocketAddr::from(([192, 0, 2, 9], 40_000))));
    let response = router.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let body = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    (status, headers, body.to_vec())
}

fn text(body: &[u8]) -> String {
    String::from_utf8_lossy(body).into_owned()
}

#[tokio::test(flavor = "multi_thread")]
async fn the_site_and_a_server_get_their_own_look() {
    let dir = tempfile::tempdir().unwrap();
    let rig = Rig::new(AdminConfig {
        require_totp_for_admins: false,
        branding_dir: Some(dir.path().to_path_buf()),
        ..AdminConfig::default()
    })
    .await;
    rig.add_profile(rig.alpha, "Main").await;
    let admin_id = rig
        .user("admin", vec![Assignment::installation_admin()])
        .await;
    let admin = rig.session(admin_id, true).await;
    let operator_id = rig
        .user(
            "operator",
            vec![Assignment::new(Role::ServerAdmin, Scope::Server(rig.alpha)).unwrap()],
        )
        .await;
    let operator = rig.session(operator_id, true).await;

    // Images: checked from their bytes.
    let refused = rig
        .call_raw("/admin/api/branding/images", &admin, b"<svg/>".to_vec())
        .await;
    assert_eq!(refused.status, 400, "{}", refused.json);
    let logo = rig
        .call_raw("/admin/api/branding/images", &admin, png(120, 40))
        .await;
    assert_eq!(logo.status, 201, "{}", logo.json);
    let logo_name = logo.json["upload"].as_str().unwrap().to_owned();
    assert_eq!(
        (logo.json["width"].clone(), logo.json["height"].clone()),
        (json!(120), json!(40))
    );
    assert!(dir.path().join(&logo_name).is_file());

    // The site's look, for installation admins only.
    let form = |extra: Value| {
        let mut body = json!({
            "logo": logo_name, "tagline": "  Clan  servers  ", "footer": "Example clan",
            "link_1_label": "Discord", "link_1_url": "https://example.org/discord",
            "accent": "#CC0000", "background": "#101010", "panel": "#1a1a1a", "text": "#f0f0f0", "muted": "",
        });
        if let (Some(body), Value::Object(extra)) = (body.as_object_mut(), extra) {
            body.extend(extra);
        }
        Some(body)
    };
    let denied = rig
        .call(
            "PUT",
            "/admin/api/settings/branding",
            Some(&operator),
            form(json!({})),
        )
        .await;
    assert_eq!(denied.status, 403);
    for (bad, why) in [
        (json!({ "text": "#151515" }), "contrast"),
        (json!({ "link_1_url": "javascript:alert(1)" }), "link"),
        (json!({ "accent": "red" }), "colour"),
        (
            json!({ "logo": format!("{}.png", "0".repeat(64)) }),
            "not uploaded",
        ),
    ] {
        let reply = rig
            .call(
                "PUT",
                "/admin/api/settings/branding",
                Some(&admin),
                form(bad),
            )
            .await;
        assert_eq!(reply.status, 400, "{why}: {}", reply.json);
    }
    let saved = rig
        .call(
            "PUT",
            "/admin/api/settings/branding",
            Some(&admin),
            form(json!({})),
        )
        .await;
    assert_eq!(saved.status, 200, "{}", saved.json);
    assert_eq!(saved.json["saved"]["tagline"], "Clan servers");
    assert_eq!(saved.json["saved"]["theme"]["accent"], "#cc0000");

    // A server's banner and accent: its own admins may set them.
    let banner = rig
        .call_raw("/admin/api/branding/images", &operator, png(1200, 200))
        .await;
    assert_eq!(banner.status, 201, "{}", banner.json);
    let banner_name = banner.json["upload"].as_str().unwrap().to_owned();
    let public = rig
        .call(
            "PUT",
            "/admin/api/servers/alpha/public",
            Some(&operator),
            Some(json!({ "listing": "listed", "banner": banner_name, "accent": "#33CC77" })),
        )
        .await;
    assert_eq!(public.status, 200, "{}", public.json);
    assert_eq!(public.json["branding"]["accent"], "#33cc77");
    let unreadable = rig
        .call(
            "PUT",
            "/admin/api/servers/alpha/public",
            Some(&operator),
            Some(json!({ "accent": "#121212" })),
        )
        .await;
    assert_eq!(unreadable.status, 400, "on the site's dark background");

    // The admin pages show the fields and previews.
    let (status, html) = rig.raw("GET", "/admin/settings", Some(&admin)).await;
    assert_eq!(status, 200);
    assert!(html.contains("The public site's look"));
    assert!(html.contains(&format!("src=\"/admin/branding/{logo_name}\"")));
    assert!(html.contains("value=\"#cc0000\""));
    let (status, html) = rig
        .raw("GET", "/admin/servers/alpha/public", Some(&operator))
        .await;
    assert_eq!(status, 200);
    assert!(html.contains(&format!("src=\"/admin/branding/{banner_name}\"")));
    assert!(html.contains("value=\"#33cc77\""));
    let (status, _) = rig
        .raw("GET", &format!("/admin/branding/{banner_name}"), None)
        .await;
    assert_eq!(status, 200);

    // What the public site shows.
    let router = site::router(Public::new(
        rig.fake.clone(),
        PublicConfig {
            branding_dir: Some(dir.path().to_path_buf()),
            ..PublicConfig::default()
        },
    ));
    let (status, _, body) = get(&router, "/").await;
    assert_eq!(status, StatusCode::OK);
    let page = text(&body);
    assert!(
        page.contains(&format!(
            "<img class=\"logo\" src=\"/branding/{logo_name}\""
        )),
        "{page}"
    );
    assert!(page.contains(&format!(
        "<link rel=\"icon\" href=\"/branding/{logo_name}\">"
    )));
    assert!(page.contains("<span class=\"tagline\">Clan servers</span>"));
    assert!(page.contains("Example clan Player addresses are never shown here."));
    assert!(!page.contains("Run with hd2sm."));
    assert!(page.contains(
        "<a href=\"https://example.org/discord\" rel=\"nofollow noopener noreferrer\">Discord</a>"
    ));
    assert!(page.contains("<link rel=\"stylesheet\" href=\"/assets/theme.css\">"));

    let (status, headers, body) = get(&router, "/assets/theme.css").await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        headers[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("text/css")
    );
    let css = text(&body);
    assert!(
        css.contains("--accent: #cc0000;") && css.contains("color-scheme: dark;"),
        "{css}"
    );
    assert!(
        !css.contains("33cc77") && !css.contains("alpha"),
        "names no server"
    );

    let (_, _, body) = get(&router, "/s/alpha").await;
    let page = text(&body);
    assert!(
        page.contains(&format!(
            "<img class=\"banner\" src=\"/branding/{banner_name}\""
        )),
        "{page}"
    );
    assert!(page.contains("href=\"/s/alpha/theme.css\""));
    let (status, _, body) = get(&router, "/s/alpha/theme.css").await;
    assert_eq!(status, StatusCode::OK);
    assert!(text(&body).contains("--accent: #33cc77;"));
    let (status, _, _) = get(&router, "/s/bravo/theme.css").await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "a hidden server has no stylesheet"
    );

    let (status, headers, body) = get(&router, &format!("/branding/{logo_name}")).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers[header::CONTENT_TYPE], "image/png");
    assert!(
        headers[header::CACHE_CONTROL]
            .to_str()
            .unwrap()
            .contains("immutable")
    );
    assert_eq!(body, png(120, 40));
    for bad in [
        "/branding/../hd2sm.sqlite",
        "/branding/x.png",
        "/branding/%2e%2e%5cx",
    ] {
        let (status, _, _) = get(&router, bad).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{bad}");
    }
    let (status, _, _) = get(&router, &format!("/branding/{}.png", "f".repeat(64))).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Without settings, hd2sm's own look: the stylesheet sets nothing.
    rig.store()
        .set_setting(hd2sm_web::branding::SETTING, &json!({}))
        .await
        .unwrap();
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
    tokio::time::sleep(site::CACHE_FOR + std::time::Duration::from_millis(100)).await;
    let (_, _, body) = get(&router, "/assets/theme.css").await;
    assert!(!text(&body).contains(":root"));
    let (_, _, body) = get(&router, "/").await;
    assert!(text(&body).contains("Run with hd2sm. Player addresses are never shown here."));

    // Images nothing uses go after an hour; one in use stays.
    let unused = dir.path().join(&banner_name);
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(7200);
    std::fs::File::options()
        .append(true)
        .open(&unused)
        .unwrap()
        .set_modified(old)
        .unwrap();
    let deleted = hd2sm_web::branding::sweep(rig.store(), dir.path())
        .await
        .unwrap();
    assert_eq!(deleted, 1, "the banner: unused and old");
    assert!(!unused.exists());
    assert!(
        dir.path().join(&logo_name).exists(),
        "unused too, but written within the hour"
    );
}
