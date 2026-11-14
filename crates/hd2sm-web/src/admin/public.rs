//! A server's public page settings in the admin API (`docs/02-plan.md` §11, Phase 5a), `server.public` on
//! the server: whether the public site lists it, its description, and which self-service actions
//! visitors may take and when.
//!
//! | Method & path | |
//! |---|---|
//! | `GET /admin/api/servers/{slug}/public` | the settings (the defaults if never set: hidden, self-service off) |
//! | `PUT /admin/api/servers/{slug}/public` `{listing?, description?, restart?, next_map?, unresponsive_seconds?, restart_cooldown_minutes?, next_map_cooldown_minutes?, min_map_seconds?, per_ip_per_hour?, banner?, remove_banner?, accent?}` | fields left out keep their value; `banner` is an uploaded image's name (`""` keeps it), `accent` a colour (`""` for the site's) |

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use hd2sm_core::public::{Listing, PublicSettings};
use hd2sm_core::rbac::Permission;
use serde::Deserialize;

use super::Admin;
use super::servers::server_for;
use super::session::CurrentUser;
use crate::error::ApiResult;

pub async fn show(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path(slug): Path<String>,
) -> ApiResult<Json<PublicSettings>> {
    let server = server_for(&admin, &me, &slug, Permission::ServerPublic).await?;
    Ok(Json(admin.store().public_settings(server.id).await?))
}

/// The form's flat fields; each one left out keeps its value.
#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PublicRequest {
    pub listing: Option<Listing>,
    pub description: Option<String>,
    pub restart: Option<bool>,
    pub next_map: Option<bool>,
    pub unresponsive_seconds: Option<u32>,
    pub restart_cooldown_minutes: Option<u32>,
    pub next_map_cooldown_minutes: Option<u32>,
    pub min_map_seconds: Option<u32>,
    pub per_ip_per_hour: Option<u32>,
    pub banner: Option<String>,
    pub remove_banner: Option<bool>,
    pub accent: Option<String>,
}

impl PublicRequest {
    fn apply(self, mut settings: PublicSettings) -> PublicSettings {
        let s = &mut settings.self_service;
        if let Some(v) = self.listing {
            settings.listing = v;
        }
        if let Some(v) = self.description {
            settings.description = v;
        }
        let s_values = [
            (self.unresponsive_seconds, &mut s.unresponsive_seconds),
            (
                self.restart_cooldown_minutes,
                &mut s.restart_cooldown_minutes,
            ),
            (
                self.next_map_cooldown_minutes,
                &mut s.next_map_cooldown_minutes,
            ),
            (self.min_map_seconds, &mut s.min_map_seconds),
            (self.per_ip_per_hour, &mut s.per_ip_per_hour),
        ];
        for (value, field) in s_values {
            if let Some(value) = value {
                *field = value;
            }
        }
        if let Some(v) = self.restart {
            s.restart = v;
        }
        if let Some(v) = self.next_map {
            s.next_map = v;
        }
        settings
    }
}

pub async fn update(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path(slug): Path<String>,
    Json(request): Json<PublicRequest>,
) -> ApiResult<Json<PublicSettings>> {
    let server = server_for(&admin, &me, &slug, Permission::ServerPublic).await?;
    let current = admin.store().public_settings(server.id).await?;
    let mut look = current.branding.clone();
    if request.remove_banner == Some(true) {
        look.banner = None;
    } else if let Some(banner) = request.banner.as_deref().map(str::trim)
        && !banner.is_empty()
    {
        look.banner = Some(super::branding::uploaded(&admin, banner)?);
    }
    if let Some(accent) = &request.accent {
        look.accent = super::branding::color("accent", accent)?;
    }
    let site = crate::branding::site(admin.store()).await?;
    let look = look
        .checked(&site.theme)
        .map_err(crate::error::ApiError::bad_request)?;
    let mut settings = request.apply(current);
    settings.branding = look;
    let saved = admin
        .store()
        .set_public_settings(server.id, settings, admin.now())
        .await?;
    if let Some(dir) = &admin.config().branding_dir {
        let _ = crate::branding::sweep(admin.store(), dir).await;
    }
    admin
        .audit(
            me.audit(admin.now(), "server.public")
                .on(format!("server:{slug}"))
                .with(serde_json::to_value(&saved).unwrap_or_default()),
        )
        .await;
    Ok(Json(saved))
}
