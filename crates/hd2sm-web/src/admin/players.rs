//! Player history routes (`docs/02-plan.md` §7.2): every visit of a player to a server, searchable by
//! name or IP, and the names and IPs linked to a name (to catch alias changes).
//!
//! | Method & path | Who |
//! |---|---|
//! | `GET /admin/api/players?search=&server=&before=&limit=` | visits on the servers the user can see (`server.view`) |
//! | `GET /admin/api/players/aliases?name=` | `players.view_ip`, on the servers where the user has it |
//!
//! IPs follow the live player list's rule: shown only on servers where the user has `players.view_ip`.
//! A search for an IP address looks only at those servers, so it cannot tell a user who may not see IPs
//! which names used an address.
//!
//! Visits are kept [`KEEP_VISITS`]; `hd2sm run` calls [`purge`] every hour.

use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::sync::Arc;

use axum::Json;
use axum::extract::{Query, State};
use hd2sm_core::access::KickRule;
use hd2sm_core::model::{BanId, ServerId};
use hd2sm_core::rbac::{On, Permission};
use hd2sm_store::{Alias, PlayerQuery, ServerRecord, Store, StoreError, VisitEnd};
use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};

use super::Admin;
use super::session::{CurrentUser, SignedIn};
use crate::control;
use crate::error::{ApiError, ApiResult};

/// How long ended visits are kept.
pub const KEEP_VISITS: SignedDuration = SignedDuration::from_hours(90 * 24);

/// Deletes visits that ended more than [`KEEP_VISITS`] ago.
pub async fn purge(store: &Store, now: Timestamp) -> Result<usize, StoreError> {
    match now.checked_sub(KEEP_VISITS) {
        Ok(before) => store.purge_player_sessions(before).await,
        Err(_) => Ok(0),
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct PlayersQuery {
    /// Part of a name (case and extra spaces ignored), or a whole IP address.
    pub search: Option<String>,
    /// A server's URL name: only its visits.
    pub server: Option<String>,
    /// Visits older than this id (the last id of the previous page).
    pub before: Option<i64>,
    /// 0 or none means 100; at most 500.
    pub limit: Option<usize>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct AliasesQuery {
    pub name: String,
}

/// A visit as the user may see it.
#[derive(Debug, Clone, Serialize)]
pub struct VisitView {
    pub id: i64,
    /// The server's URL name.
    pub server: String,
    pub server_name: String,
    pub name: String,
    pub ip: Option<Ipv4Addr>,
    /// The visit has an IP the user may not see.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub ip_hidden: bool,
    pub slot: Option<u8>,
    pub joined_at: Timestamp,
    /// `None` while the player is still on the server.
    pub left_at: Option<Timestamp>,
    pub ended: Option<VisitEnd>,
    /// Why the player was kicked during the visit.
    pub kick_rule: Option<KickRule>,
    /// The ban the player was kicked for during the visit.
    pub kicked_ban: Option<BanId>,
}

/// Whether the user may see IPs on that server.
fn sees_ips(me: &SignedIn, server: ServerId) -> bool {
    me.can(Permission::PlayersViewIp, On::Server(server))
}

/// The search text, trimmed; `None` when blank.
fn search_text(query: &PlayersQuery) -> Option<String> {
    query
        .search
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// The visits the user may see, newest first.
pub(crate) async fn visible_visits(
    admin: &Admin,
    me: &SignedIn,
    query: &PlayersQuery,
) -> ApiResult<Vec<VisitView>> {
    let visibility = me.visibility();
    let servers: HashMap<ServerId, ServerRecord> = admin
        .store()
        .servers()
        .await?
        .into_iter()
        .filter(|s| visibility.includes(s.id))
        .map(|s| (s.id, s))
        .collect();
    let mut selected: Vec<ServerId> = match query.server.as_deref().filter(|s| !s.is_empty()) {
        Some(slug) => {
            let server = control::server_by_slug(admin.backend(), slug).await?;
            if !servers.contains_key(&server.id) {
                return Err(control::no_server(slug));
            }
            vec![server.id]
        }
        None => servers.keys().copied().collect(),
    };
    let search = search_text(query);
    if search
        .as_deref()
        .is_some_and(|s| s.parse::<Ipv4Addr>().is_ok())
    {
        selected.retain(|id| sees_ips(me, *id));
        if selected.is_empty() {
            return Err(ApiError::forbidden(
                "searching by IP address needs the players.view_ip permission",
            )
            .with_code("forbidden"));
        }
    }
    let visits = admin
        .store()
        .player_sessions(PlayerQuery {
            search,
            servers: Some(selected),
            before_id: query.before,
            limit: query.limit.unwrap_or(0),
        })
        .await?;
    Ok(visits
        .into_iter()
        .filter_map(|visit| {
            let server = servers.get(&visit.server)?;
            let show_ip = sees_ips(me, visit.server);
            Some(VisitView {
                id: visit.id,
                server: server.settings.slug.clone(),
                server_name: server.settings.name.clone(),
                name: visit.name,
                ip: visit.ip.filter(|_| show_ip),
                ip_hidden: visit.ip.is_some() && !show_ip,
                slot: visit.slot,
                joined_at: visit.joined_at,
                left_at: visit.left_at,
                ended: visit.ended,
                kick_rule: visit.kick_rule,
                kicked_ban: visit.kicked_ban,
            })
        })
        .collect())
}

/// Names and IPs linked to `name` through the IPs it used, on the servers where the user sees IPs.
pub(crate) async fn visible_aliases(
    admin: &Admin,
    me: &SignedIn,
    name: &str,
) -> ApiResult<Vec<Alias>> {
    let name = name.trim();
    if name.is_empty() {
        return Err(ApiError::bad_request("give a player name"));
    }
    let visibility = me.visibility();
    let servers: Vec<ServerId> = admin
        .store()
        .servers()
        .await?
        .into_iter()
        .filter(|s| visibility.includes(s.id) && sees_ips(me, s.id))
        .map(|s| s.id)
        .collect();
    if servers.is_empty() {
        me.require(Permission::PlayersViewIp, On::EveryServer)?;
    }
    Ok(admin
        .store()
        .player_aliases(name.to_owned(), Some(servers))
        .await?)
}

pub async fn list(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Query(query): Query<PlayersQuery>,
) -> ApiResult<Json<Vec<VisitView>>> {
    Ok(Json(visible_visits(&admin, &me, &query).await?))
}

pub async fn aliases(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Query(query): Query<AliasesQuery>,
) -> ApiResult<Json<Vec<Alias>>> {
    Ok(Json(visible_aliases(&admin, &me, &query.name).await?))
}
