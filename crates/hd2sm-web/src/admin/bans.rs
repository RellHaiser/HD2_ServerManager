//! Ban routes (`docs/02-plan.md` §7.3): global bans need `bans.global.manage`; a server's bans need
//! `bans.server.manage` on that server, or `bans.global.manage` (who may ban from every server may ban
//! from one). `bans.view` lists every ban; without it a user lists the bans of the servers they manage.
//! Banned IPs are shown only with `players.view_ip` for the ban's scope.
//!
//! Extending a ban, making it permanent and revoking it need the same rights as creating it in its
//! scope. `status=expiring` lists active bans ending within a day, soonest first.

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use hd2sm_core::bans::{Ban, BanScope};
use hd2sm_core::model::{BanId, ServerId};
use hd2sm_core::rbac::{On, Permission};
use hd2sm_store::bans::BAN_PAGE_MAX;
use hd2sm_store::{BanQuery, BanRecord, StoreError};
use jiff::SignedDuration;
use serde::Deserialize;
use serde_json::json;

use super::Admin;
use super::session::{CurrentUser, SignedIn};
use crate::ban_request::BanRequest;
use crate::control::{self, BanView};
use crate::error::{ApiError, ApiResult};

#[derive(Debug, Clone, Default, Deserialize)]
pub struct BansQuery {
    /// `active` (default), `expiring`, `expired`, `revoked` or `all`.
    pub status: Option<String>,
    pub search: Option<String>,
    /// A server's URL name: only its bans.
    pub server: Option<String>,
    pub limit: Option<usize>,
}

/// A ban as a user may see it.
pub(crate) struct VisibleBan {
    pub view: BanView,
    /// The ban has an IP the user may not see.
    pub ip_hidden: bool,
    /// The user may revoke it.
    pub manageable: bool,
}

/// Whether the user may create and revoke bans on this server.
pub(crate) fn manages(me: &SignedIn, server: ServerId) -> bool {
    me.can(Permission::BansServerManage, On::Server(server))
        || me.can(Permission::BansGlobalManage, On::Installation)
}

fn require_manages(me: &SignedIn, server: ServerId) -> ApiResult<()> {
    if manages(me, server) {
        Ok(())
    } else {
        me.require(Permission::BansServerManage, On::Server(server))
    }
}

fn visible_ban(me: &SignedIn, view: BanView) -> VisibleBan {
    let (on, manageable) = match view.ban.scope {
        BanScope::Global => (
            On::EveryServer,
            me.can(Permission::BansGlobalManage, On::Installation),
        ),
        BanScope::Server(id) => (On::Server(id), manages(me, id)),
    };
    VisibleBan {
        ip_hidden: view.ban.ip.is_some() && !me.can(Permission::PlayersViewIp, on),
        manageable,
        view,
    }
}

/// A ban as returned after a change: its address hidden, as in the list, from someone who may not see it
/// (security review A3).
fn ban_reply(me: &SignedIn, ban: Ban) -> Json<serde_json::Value> {
    let on = match ban.scope {
        BanScope::Global => On::EveryServer,
        BanScope::Server(id) => On::Server(id),
    };
    let hidden = ban.ip.is_some() && !me.can(Permission::PlayersViewIp, on);
    let mut value = serde_json::to_value(&ban).unwrap_or_default();
    if hidden && let Some(fields) = value.as_object_mut() {
        fields.insert("ip".into(), serde_json::Value::Null);
        fields.insert("ip_hidden".into(), true.into());
    }
    Json(value)
}

fn ban_json(ban: VisibleBan) -> serde_json::Value {
    let mut value = serde_json::to_value(&ban.view).unwrap_or_default();
    if ban.ip_hidden
        && let Some(fields) = value.as_object_mut()
    {
        fields.insert("ip".into(), serde_json::Value::Null);
        fields.insert("ip_hidden".into(), true.into());
    }
    value
}

pub async fn list(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Query(query): Query<BansQuery>,
) -> ApiResult<Json<Vec<serde_json::Value>>> {
    let bans = visible_bans(&admin, &me, &query).await?;
    Ok(Json(bans.into_iter().map(ban_json).collect()))
}

/// The bans the user may list, newest first.
pub(crate) async fn visible_bans(
    admin: &Admin,
    me: &SignedIn,
    query: &BansQuery,
) -> ApiResult<Vec<VisibleBan>> {
    let now = admin.now();
    let (status, ends_by) = control::ban_filter(query.status.as_deref(), now)?;
    let sees_all = me.can(Permission::BansView, On::Installation);
    let scopes: Vec<Option<BanScope>> = match &query.server {
        Some(slug) => {
            let server = control::server_by_slug(admin.backend(), slug).await?;
            if !me.visibility().includes(server.id) {
                return Err(control::no_server(slug));
            }
            if !sees_all {
                require_manages(me, server.id)?;
            }
            vec![Some(BanScope::Server(server.id))]
        }
        None if sees_all => vec![None],
        None => {
            let managed: Vec<Option<BanScope>> = admin
                .store()
                .servers()
                .await?
                .iter()
                .filter(|s| manages(me, s.id))
                .map(|s| Some(BanScope::Server(s.id)))
                .collect();
            if managed.is_empty() {
                me.require(Permission::BansView, On::Installation)?;
            }
            managed
        }
    };
    let limit = match query.limit.unwrap_or(0) {
        0 => 100,
        n => n.min(BAN_PAGE_MAX),
    };
    let mut records = Vec::new();
    for scope in scopes {
        let page = BanQuery {
            status,
            scope,
            search: query.search.clone(),
            ends_by,
            limit,
        };
        records.extend(admin.store().bans(page, now).await?);
    }
    if ends_by.is_some() {
        records.sort_by_key(|r| (r.ban.expires_at, r.ban.id));
    } else {
        records.sort_by_key(|r| std::cmp::Reverse(r.ban.id));
    }
    records.truncate(limit);
    Ok(records
        .into_iter()
        .map(|r| visible_ban(me, BanView::new(r, now)))
        .collect())
}

pub async fn create(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Json(request): Json<BanRequest>,
) -> ApiResult<(StatusCode, Json<Ban>)> {
    match &request.server {
        Some(slug) => {
            let server = control::server_by_slug(admin.backend(), slug).await?;
            if !me.visibility().includes(server.id) {
                return Err(control::no_server(slug));
            }
            require_manages(&me, server.id)?;
        }
        None => me.require(Permission::BansGlobalManage, On::Installation)?,
    }
    let draft = request
        .into_draft(admin.store())
        .await
        .map_err(ApiError::bad_request)?;
    let ban = control::create_ban(admin.backend(), draft, me.actor()).await?;
    admin
        .audit(
            me.audit(admin.now(), "ban.create")
                .on(format!("ban:{}", ban.id.0))
                .with(serde_json::to_value(&ban).unwrap_or_default()),
        )
        .await;
    Ok((StatusCode::CREATED, Json(ban)))
}

#[derive(Deserialize)]
pub struct RevokeBody {
    #[serde(default)]
    reason: String,
}

/// A ban the user may change: 404 for bans that do not exist or whose server the user cannot see, 403
/// without the right to manage bans in its scope.
async fn manageable_ban(admin: &Admin, me: &SignedIn, id: i64) -> ApiResult<BanRecord> {
    let no_ban = || ApiError::not_found(format!("no ban {id}"));
    let record = match admin.store().ban(BanId(id)).await {
        Ok(record) => record,
        Err(StoreError::NotFound(_)) => return Err(no_ban()),
        Err(error) => return Err(error.into()),
    };
    match record.ban.scope {
        BanScope::Global => me.require(Permission::BansGlobalManage, On::Installation)?,
        BanScope::Server(server) => {
            if !me.visibility().includes(server) {
                return Err(no_ban());
            }
            require_manages(me, server)?;
        }
    }
    Ok(record)
}

/// Longest extension at once: ten years.
const EXTEND_MAX_MINUTES: i64 = 10 * 365 * 24 * 60;

#[derive(Deserialize)]
pub struct ExtendBody {
    minutes: i64,
}

/// `POST /admin/api/bans/{id}/extend` `{minutes}`: the ban ends that much later (from now if it had
/// already expired).
pub async fn extend(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path(id): Path<i64>,
    Json(body): Json<ExtendBody>,
) -> ApiResult<Json<serde_json::Value>> {
    if !(1..=EXTEND_MAX_MINUTES).contains(&body.minutes) {
        return Err(ApiError::bad_request(format!(
            "minutes must be between 1 and {EXTEND_MAX_MINUTES}"
        )));
    }
    let record = manageable_ban(&admin, &me, id).await?;
    let from = record.ban.expires_at;
    let ban = control::extend_ban(
        admin.backend(),
        record.ban,
        SignedDuration::from_mins(body.minutes),
    )
    .await?;
    admin
        .audit(
            me.audit(admin.now(), "ban.extend")
                .on(format!("ban:{id}"))
                .with(json!({ "from": from, "to": ban.expires_at })),
        )
        .await;
    Ok(ban_reply(&me, ban))
}

/// `POST /admin/api/bans/{id}/permanent`: a timed ban never ends.
pub async fn make_permanent(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path(id): Path<i64>,
) -> ApiResult<Json<serde_json::Value>> {
    let record = manageable_ban(&admin, &me, id).await?;
    let from = record.ban.expires_at;
    let ban = control::make_ban_permanent(admin.backend(), record.ban).await?;
    admin
        .audit(
            me.audit(admin.now(), "ban.permanent")
                .on(format!("ban:{id}"))
                .with(json!({ "from": from })),
        )
        .await;
    Ok(ban_reply(&me, ban))
}

pub async fn revoke(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path(id): Path<i64>,
    Json(body): Json<RevokeBody>,
) -> ApiResult<Json<serde_json::Value>> {
    let record = manageable_ban(&admin, &me, id).await?;
    let ban =
        control::revoke_ban(admin.backend(), record.ban, me.actor(), body.reason.clone()).await?;
    admin
        .audit(
            me.audit(admin.now(), "ban.revoke")
                .on(format!("ban:{id}"))
                .with(json!({ "reason": body.reason })),
        )
        .await;
    Ok(ban_reply(&me, ban))
}
