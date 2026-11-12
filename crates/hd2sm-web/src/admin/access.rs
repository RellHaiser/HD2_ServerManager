//! Whitelist routes (`docs/02-plan.md` §7, Phase 3c). A server's whitelist is part of its configuration:
//! reading and changing it need `server.config` on the server. Entry IPs are shown only with
//! `players.view_ip` there. Whether the whitelist is enforced, and clan mode, are profile settings
//! (`whitelist_only`, `clan`), changed through the profile routes.
//!
//! | Method & path | Who |
//! |---|---|
//! | `GET /admin/api/servers/{slug}/whitelist` | `server.config` |
//! | `POST /admin/api/servers/{slug}/whitelist` `{name?, contains?, ip?, note?}` | `server.config` |
//! | `DELETE /admin/api/servers/{slug}/whitelist/{id}` | `server.config` |

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use hd2sm_core::access::{WhitelistDraft, WhitelistEntry};
use hd2sm_core::bans::{IpRange, NameMatcher, NameMode};
use hd2sm_core::model::ServerId;
use hd2sm_core::rbac::{On, Permission};
use hd2sm_store::StoreError;
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::Admin;
use super::servers::server_for;
use super::session::{CurrentUser, SignedIn};
use crate::error::{ApiError, ApiResult};

/// An entry as the user may see it.
#[derive(Debug, Clone, Serialize)]
pub struct EntryView {
    #[serde(flatten)]
    pub entry: WhitelistEntry,
    /// The entry has an IP the user may not see.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub ip_hidden: bool,
}

pub(crate) fn entry_view(me: &SignedIn, server: ServerId, mut entry: WhitelistEntry) -> EntryView {
    let hidden = entry.ip.is_some() && !me.can(Permission::PlayersViewIp, On::Server(server));
    if hidden {
        entry.ip = None;
    }
    EntryView {
        entry,
        ip_hidden: hidden,
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EntryRequest {
    pub name: Option<String>,
    /// Match names containing `name` (a clan tag) instead of the whole name.
    #[serde(default)]
    pub contains: bool,
    /// An address, a CIDR range or a trailing wildcard.
    pub ip: Option<String>,
    #[serde(default)]
    pub note: String,
}

impl EntryRequest {
    fn into_draft(self) -> ApiResult<WhitelistDraft> {
        let mode = if self.contains {
            NameMode::Contains
        } else {
            NameMode::Exact
        };
        let name = self
            .name
            .filter(|n| !n.trim().is_empty())
            .map(|n| NameMatcher::new(mode, n))
            .transpose()
            .map_err(ApiError::bad_request)?;
        let ip = self
            .ip
            .filter(|ip| !ip.trim().is_empty())
            .map(|ip| ip.trim().parse::<IpRange>())
            .transpose()
            .map_err(|e| ApiError::bad_request(format!("invalid IP: {e}")))?;
        Ok(WhitelistDraft {
            name,
            ip,
            note: self.note,
        })
    }
}

async fn changed(admin: &Admin) -> ApiResult<()> {
    admin
        .backend()
        .servers_changed()
        .await
        .map_err(ApiError::internal)
}

pub async fn list(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path(slug): Path<String>,
) -> ApiResult<Json<Vec<EntryView>>> {
    let server = server_for(&admin, &me, &slug, Permission::ServerConfig).await?;
    let entries = admin.store().whitelist(server.id).await?;
    Ok(Json(
        entries
            .into_iter()
            .map(|e| entry_view(&me, server.id, e))
            .collect(),
    ))
}

pub async fn add(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path(slug): Path<String>,
    Json(request): Json<EntryRequest>,
) -> ApiResult<(StatusCode, Json<EntryView>)> {
    let server = server_for(&admin, &me, &slug, Permission::ServerConfig).await?;
    let draft = request.into_draft()?;
    let entry = admin
        .store()
        .add_whitelist_entry(server.id, draft, me.actor(), admin.now())
        .await?;
    changed(&admin).await?;
    admin
        .audit(
            me.audit(admin.now(), "whitelist.add")
                .on(format!("server:{slug}"))
                .with(serde_json::to_value(&entry).unwrap_or_default()),
        )
        .await;
    Ok((StatusCode::CREATED, Json(entry_view(&me, server.id, entry))))
}

pub async fn remove(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path((slug, id)): Path<(String, i64)>,
) -> ApiResult<Json<serde_json::Value>> {
    let server = server_for(&admin, &me, &slug, Permission::ServerConfig).await?;
    let entry = match admin.store().remove_whitelist_entry(server.id, id).await {
        Ok(entry) => entry,
        Err(StoreError::NotFound(_)) => {
            return Err(ApiError::not_found(format!("no whitelist entry {id}")));
        }
        Err(error) => return Err(error.into()),
    };
    changed(&admin).await?;
    admin
        .audit(
            me.audit(admin.now(), "whitelist.remove")
                .on(format!("server:{slug}"))
                .with(serde_json::to_value(&entry).unwrap_or_default()),
        )
        .await;
    Ok(Json(json!({ "removed": id })))
}
