//! The public site's look in the admin API ([`crate::branding`]).
//!
//! | Method & path | Permission |
//! |---|---|
//! | `POST /admin/api/branding/images` (the image as the body) → `{upload, width, height}` | `install.settings`, or `server.public` on a server |
//! | `GET /admin/api/settings/branding` · `PUT …` (the Settings page's form) | `install.settings` |
//! | `GET /admin/branding/{name}` | an image, for the admin pages' previews |
//!
//! A server's banner and accent colour are part of its public settings (`PUT …/servers/{slug}/public`).

use std::sync::Arc;

use axum::Json;
use axum::body::Body;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::Response;
use hd2sm_core::branding::{Color, FooterLink, IMAGE_MAX_BYTES, LINKS_MAX, SiteBranding};
use hd2sm_core::rbac::{On, Permission};
use serde::Deserialize;
use serde_json::{Value, json};

use super::Admin;
use super::session::CurrentUser;
use crate::branding;
use crate::error::{ApiError, ApiResult};

fn folder(admin: &Admin) -> ApiResult<std::path::PathBuf> {
    admin
        .config()
        .branding_dir
        .clone()
        .ok_or_else(|| ApiError::conflict("images need a data folder (branding_dir)"))
}

pub async fn upload(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    body: Body,
) -> ApiResult<(StatusCode, Json<Value>)> {
    if !me.can(Permission::InstallSettings, On::Installation) {
        let servers = admin.store().servers().await?;
        if !servers
            .iter()
            .any(|s| me.can(Permission::ServerPublic, On::Server(s.id)))
        {
            return Err(ApiError::forbidden(
                "uploading images needs install.settings or server.public",
            ));
        }
    }
    let dir = folder(&admin)?;
    let bytes = axum::body::to_bytes(body, IMAGE_MAX_BYTES)
        .await
        .map_err(|_| {
            ApiError::new(
                StatusCode::PAYLOAD_TOO_LARGE,
                format!("an image is at most {} KB", IMAGE_MAX_BYTES / 1024),
            )
        })?;
    let info = hd2sm_core::branding::inspect_image(&bytes).map_err(ApiError::bad_request)?;
    let name = tokio::task::spawn_blocking(move || branding::store_image(&dir, &bytes))
        .await
        .map_err(ApiError::internal)?
        .map_err(ApiError::bad_request)?;
    Ok((
        StatusCode::CREATED,
        Json(json!({ "upload": name, "width": info.width, "height": info.height })),
    ))
}

pub async fn show(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
) -> ApiResult<Json<SiteBranding>> {
    me.require(Permission::InstallSettings, On::Installation)?;
    Ok(Json(branding::site(admin.store()).await?))
}

/// The Settings page's form: empty texts and colours mean none (hd2sm's own); an empty `logo` keeps the
/// current one.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SiteRequest {
    pub logo: String,
    pub remove_logo: bool,
    pub tagline: String,
    pub footer: String,
    pub link_1_label: String,
    pub link_1_url: String,
    pub link_2_label: String,
    pub link_2_url: String,
    pub link_3_label: String,
    pub link_3_url: String,
    pub link_4_label: String,
    pub link_4_url: String,
    pub accent: String,
    pub background: String,
    pub panel: String,
    pub text: String,
    pub muted: String,
}

/// A colour field: empty for hd2sm's own.
pub fn color(field: &str, value: &str) -> ApiResult<Option<Color>> {
    if value.trim().is_empty() {
        return Ok(None);
    }
    Color::parse(value)
        .map(Some)
        .map_err(|error| ApiError::bad_request(format!("{field}: {error}")))
}

/// A newly uploaded image's name, checked to be stored.
pub fn uploaded(admin: &Admin, name: &str) -> ApiResult<String> {
    let dir = folder(admin)?;
    if branding::has_image(&dir, name) {
        Ok(name.to_owned())
    } else {
        Err(ApiError::bad_request(
            "that image is not uploaded (or was removed): upload it again",
        ))
    }
}

pub async fn set(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Json(request): Json<SiteRequest>,
) -> ApiResult<Json<Value>> {
    me.require(Permission::InstallSettings, On::Installation)?;
    let current = branding::site(admin.store()).await?;
    let logo = if request.remove_logo {
        None
    } else if request.logo.trim().is_empty() {
        current.logo
    } else {
        Some(uploaded(&admin, request.logo.trim())?)
    };
    let pairs = [
        (request.link_1_label, request.link_1_url),
        (request.link_2_label, request.link_2_url),
        (request.link_3_label, request.link_3_url),
        (request.link_4_label, request.link_4_url),
    ];
    let links: Vec<FooterLink> = pairs
        .into_iter()
        .take(LINKS_MAX)
        .filter(|(label, url)| !(label.trim().is_empty() && url.trim().is_empty()))
        .map(|(label, url)| FooterLink { label, url })
        .collect();
    let site = SiteBranding {
        logo,
        tagline: request.tagline,
        footer: request.footer,
        links,
        theme: hd2sm_core::branding::Theme {
            accent: color("accent", &request.accent)?,
            background: color("background", &request.background)?,
            panel: color("panel", &request.panel)?,
            text: color("text", &request.text)?,
            muted: color("secondary text", &request.muted)?,
        },
    }
    .checked()
    .map_err(ApiError::bad_request)?;
    admin.store().set_setting(branding::SETTING, &site).await?;
    admin
        .audit(
            me.audit(admin.now(), "public.branding")
                .with(serde_json::to_value(&site).unwrap_or_default()),
        )
        .await;
    if let Some(dir) = &admin.config().branding_dir {
        let _ = branding::sweep(admin.store(), dir).await;
    }
    Ok(Json(json!({ "saved": site })))
}

/// An image for the admin pages (the public site serves the same files).
pub async fn image(State(admin): State<Arc<Admin>>, Path(name): Path<String>) -> Response {
    branding::image_response(admin.config().branding_dir.as_ref(), &name).await
}
