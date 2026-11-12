//! Server routes: status, control, chat and console, players, events. A server the user may not see
//! answers 404 like one that does not exist; player IPs (in snapshots and events) are left out without
//! `players.view_ip` on that server.

use std::collections::HashMap;
use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use hd2sm_core::model::{DesiredState, ExeKind, ProfileId, ServerId};
use hd2sm_core::rbac::{On, Permission};
use hd2sm_store::{EventQuery, ServerRecord};
use hd2sm_supervisor::{Command, ServerSnapshot};
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::Admin;
use super::session::{CurrentUser, SignedIn};
use crate::control::{self, EventView};
use crate::error::{ApiError, ApiResult};

/// The server if the user may see it and holds `permission` on it.
pub(crate) async fn server_for(
    admin: &Admin,
    me: &SignedIn,
    slug: &str,
    permission: Permission,
) -> ApiResult<ServerRecord> {
    let record = control::server_by_slug(admin.backend(), slug).await?;
    if !me.visibility().includes(record.id) {
        return Err(control::no_server(slug));
    }
    me.require(permission, On::Server(record.id))?;
    Ok(record)
}

fn rebuilding() -> ApiError {
    ApiError::conflict(
        "its instance is being rebuilt or checked (Instance tab); the server is started again when that is done",
    )
}

fn target(server: &ServerRecord) -> String {
    format!("server:{}", server.settings.slug)
}

#[derive(Debug, Serialize)]
pub struct ServerView {
    pub id: ServerId,
    pub slug: String,
    pub name: String,
    pub port: u16,
    pub exe: ExeKind,
    pub desired: DesiredState,
    pub active_profile: Option<ProfileId>,
    /// `None` while the server is not supervised (no active profile).
    pub live: Option<ServerSnapshot>,
}

pub(crate) fn redact(me: &SignedIn, mut snapshot: ServerSnapshot) -> ServerSnapshot {
    if !me.can(Permission::PlayersViewIp, On::Server(snapshot.id))
        && let Some(slots) = &mut snapshot.slots
    {
        for slot in slots {
            slot.ip = None;
        }
    }
    snapshot
}

pub(crate) fn view(
    me: &SignedIn,
    record: &ServerRecord,
    snapshot: Option<ServerSnapshot>,
) -> ServerView {
    ServerView {
        id: record.id,
        slug: record.settings.slug.clone(),
        name: record.settings.name.clone(),
        port: record.settings.port.get(),
        exe: record.settings.exe,
        desired: record.settings.desired,
        active_profile: record.active_profile,
        live: snapshot.map(|s| redact(me, s)),
    }
}

pub async fn list(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
) -> ApiResult<Json<Vec<ServerView>>> {
    Ok(Json(visible_views(&admin, &me).await?))
}

/// Every server the user may see, with its live snapshot (IPs left out without `players.view_ip`).
pub(crate) async fn visible_views(admin: &Admin, me: &SignedIn) -> ApiResult<Vec<ServerView>> {
    let visibility = me.visibility();
    let mut snapshots: HashMap<ServerId, ServerSnapshot> = admin
        .backend()
        .snapshots()
        .await
        .into_iter()
        .map(|s| (s.id, s))
        .collect();
    Ok(admin
        .store()
        .servers()
        .await?
        .iter()
        .filter(|r| visibility.includes(r.id))
        .map(|r| view(me, r, snapshots.remove(&r.id)))
        .collect())
}

pub async fn show(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path(slug): Path<String>,
) -> ApiResult<Json<ServerView>> {
    let server = server_for(&admin, &me, &slug, Permission::ServerView).await?;
    let snapshot = admin.backend().snapshot(server.id).await;
    Ok(Json(view(&me, &server, snapshot)))
}

async fn set_desired(
    admin: &Admin,
    me: &SignedIn,
    slug: &str,
    desired: DesiredState,
    action: &str,
) -> ApiResult<(StatusCode, Json<serde_json::Value>)> {
    let server = server_for(admin, me, slug, Permission::ServerControl).await?;
    if desired == DesiredState::Running && admin.jobs().running(server.id) {
        return Err(rebuilding());
    }
    control::set_desired(admin.backend(), server.id, desired).await?;
    admin
        .audit(me.audit(admin.now(), action).on(target(&server)))
        .await;
    Ok((StatusCode::ACCEPTED, Json(json!({ "desired": desired }))))
}

pub async fn start(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path(slug): Path<String>,
) -> ApiResult<(StatusCode, Json<serde_json::Value>)> {
    set_desired(&admin, &me, &slug, DesiredState::Running, "server.start").await
}

pub async fn stop(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path(slug): Path<String>,
) -> ApiResult<(StatusCode, Json<serde_json::Value>)> {
    set_desired(&admin, &me, &slug, DesiredState::Stopped, "server.stop").await
}

pub async fn restart(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path(slug): Path<String>,
) -> ApiResult<StatusCode> {
    let server = server_for(&admin, &me, &slug, Permission::ServerControl).await?;
    if admin.jobs().running(server.id) {
        return Err(rebuilding());
    }
    control::restart(admin.backend(), server.id).await?;
    admin
        .audit(me.audit(admin.now(), "server.restart").on(target(&server)))
        .await;
    Ok(StatusCode::ACCEPTED)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WhenEmptyBody {
    max_wait_minutes: u32,
}

pub async fn restart_when_empty(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path(slug): Path<String>,
    Json(body): Json<WhenEmptyBody>,
) -> ApiResult<StatusCode> {
    let server = server_for(&admin, &me, &slug, Permission::ServerControl).await?;
    if admin.jobs().running(server.id) {
        return Err(rebuilding());
    }
    let wait = super::instance::wait_minutes(body.max_wait_minutes)?;
    control::restart_when_empty(admin.backend(), &server, wait).await?;
    admin
        .audit(
            me.audit(admin.now(), "server.restart_when_empty")
                .on(target(&server))
                .with(json!({ "max_wait_minutes": body.max_wait_minutes })),
        )
        .await;
    Ok(StatusCode::ACCEPTED)
}

pub async fn cancel_restart(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path(slug): Path<String>,
) -> ApiResult<StatusCode> {
    let server = server_for(&admin, &me, &slug, Permission::ServerControl).await?;
    control::cancel_restart(admin.backend(), &server).await?;
    admin
        .audit(
            me.audit(admin.now(), "server.restart_cancelled")
                .on(target(&server)),
        )
        .await;
    Ok(StatusCode::ACCEPTED)
}

/// Types a command into a running server and audits it.
async fn to_game(
    admin: &Admin,
    me: &SignedIn,
    server: &ServerRecord,
    command: Command,
    action: &str,
    detail: serde_json::Value,
) -> ApiResult<StatusCode> {
    control::send_to_game(admin.backend(), server, command).await?;
    admin
        .audit(
            me.audit(admin.now(), action)
                .on(target(server))
                .with(detail),
        )
        .await;
    Ok(StatusCode::ACCEPTED)
}

pub async fn next_map(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path(slug): Path<String>,
) -> ApiResult<StatusCode> {
    let server = server_for(&admin, &me, &slug, Permission::ServerControl).await?;
    let detail = serde_json::Value::Null;
    to_game(
        &admin,
        &me,
        &server,
        Command::NextMap,
        "server.next_map",
        detail,
    )
    .await
}

pub async fn restart_round(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path(slug): Path<String>,
) -> ApiResult<StatusCode> {
    let server = server_for(&admin, &me, &slug, Permission::ServerControl).await?;
    let detail = serde_json::Value::Null;
    let command = Command::RestartRound;
    to_game(
        &admin,
        &me,
        &server,
        command,
        "server.restart_round",
        detail,
    )
    .await
}

#[derive(Deserialize)]
pub struct ChatBody {
    text: String,
}

pub async fn chat(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path(slug): Path<String>,
    Json(body): Json<ChatBody>,
) -> ApiResult<StatusCode> {
    let server = server_for(&admin, &me, &slug, Permission::ServerChat).await?;
    let text = control::chat_text(&body.text)?;
    let detail = json!({ "text": text });
    to_game(
        &admin,
        &me,
        &server,
        Command::Chat(text),
        "server.chat",
        detail,
    )
    .await
}

#[derive(Deserialize)]
pub struct ConsoleBody {
    line: String,
}

pub async fn console(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path(slug): Path<String>,
    Json(body): Json<ConsoleBody>,
) -> ApiResult<StatusCode> {
    let server = server_for(&admin, &me, &slug, Permission::ServerConsole).await?;
    let line = control::console_line(&body.line)?;
    let detail = json!({ "line": body.line });
    let command = Command::Console(line);
    to_game(&admin, &me, &server, command, "server.console", detail).await
}

/// The player table (slots, IPs with permission) and the status query's player list.
pub async fn players(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path(slug): Path<String>,
) -> ApiResult<Json<serde_json::Value>> {
    let server = server_for(&admin, &me, &slug, Permission::ServerView).await?;
    let snapshot = admin
        .backend()
        .snapshot(server.id)
        .await
        .map(|s| redact(&me, s));
    Ok(Json(match snapshot {
        Some(s) => json!({
            "slots": s.slots,
            "slots_unavailable": s.slots_unavailable,
            "players": s.status.as_ref().map(|status| &status.players),
        }),
        None => json!({
            "slots": null,
            "slots_unavailable": "the server is not supervised",
            "players": null,
        }),
    }))
}

pub async fn kick(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path((slug, slot)): Path<(String, u8)>,
) -> ApiResult<StatusCode> {
    let server = server_for(&admin, &me, &slug, Permission::PlayersKick).await?;
    let name = admin
        .backend()
        .snapshot(server.id)
        .await
        .and_then(|s| s.slots)
        .and_then(|slots| slots.into_iter().find(|p| p.slot == slot))
        .map(|p| p.name);
    let detail = json!({ "slot": slot, "name": name });
    to_game(
        &admin,
        &me,
        &server,
        Command::Kick(slot),
        "player.kick",
        detail,
    )
    .await
}

#[derive(Deserialize)]
pub struct PageQuery {
    before: Option<i64>,
    limit: Option<usize>,
}

/// Drops `ip` from events of servers where the user may not see IPs.
pub(crate) fn redact_events(me: &SignedIn, events: Vec<EventView>) -> Vec<EventView> {
    events
        .into_iter()
        .map(|mut event| {
            let on = event.server.map_or(On::EveryServer, On::Server);
            if !me.can(Permission::PlayersViewIp, on)
                && let Some(fields) = event.data.as_object_mut()
            {
                fields.remove("ip");
            }
            event
        })
        .collect()
}

pub async fn events(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path(slug): Path<String>,
    Query(page): Query<PageQuery>,
) -> ApiResult<Json<Vec<EventView>>> {
    let server = server_for(&admin, &me, &slug, Permission::ServerLogs).await?;
    let query = EventQuery {
        server: Some(server.id),
        before_id: page.before,
        limit: page.limit.unwrap_or(0),
    };
    let events = control::events(admin.backend(), query).await?;
    Ok(Json(redact_events(&me, events)))
}

/// Every server's events (and installation-wide ones): needs `server.logs` on every server.
pub async fn all_events(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Query(page): Query<PageQuery>,
) -> ApiResult<Json<Vec<EventView>>> {
    me.require(Permission::ServerLogs, On::EveryServer)?;
    let query = EventQuery {
        server: None,
        before_id: page.before,
        limit: page.limit.unwrap_or(0),
    };
    let events = control::events(admin.backend(), query).await?;
    Ok(Json(redact_events(&me, events)))
}
