//! Server and ban actions shared by the admin API and the loopback control API. Who may do them, and the
//! audit entries, are the caller's business.

use hd2sm_core::bans::{Ban, BanDraft, BanError, BanStatus};
use hd2sm_core::console::{ConsoleLine, Keyword, vet_admin_line};
use hd2sm_core::model::{Actor, DesiredState, ServerId};
use hd2sm_store::{BanRecord, EventQuery, ServerRecord, StoreError};
use hd2sm_supervisor::{Command, ServerState};
use jiff::Timestamp;
use serde::Serialize;

use crate::backend::Backend;
use crate::error::{ApiError, ApiResult};

pub async fn server_by_slug(backend: &dyn Backend, slug: &str) -> ApiResult<ServerRecord> {
    match backend.store().server_by_slug(slug.to_owned()).await {
        Ok(record) => Ok(record),
        Err(StoreError::NotFound(_)) => Err(no_server(slug)),
        Err(error) => Err(error.into()),
    }
}

/// The same answer whether the server does not exist or the user may not see it.
pub fn no_server(slug: &str) -> ApiError {
    ApiError::not_found(format!("no server {slug:?}"))
}

/// Stores the desired state and has the supervisor act on it now.
pub async fn set_desired(
    backend: &dyn Backend,
    id: ServerId,
    desired: DesiredState,
) -> ApiResult<()> {
    backend.store().set_desired(id, desired).await?;
    backend
        .servers_changed()
        .await
        .map_err(ApiError::internal)?;
    Ok(())
}

/// Sets the server to run and restarts it (or starts it, if it was stopped). A server that is not
/// supervised (no active profile) is refused before anything changes.
pub async fn restart(backend: &dyn Backend, id: ServerId) -> ApiResult<()> {
    if backend.snapshot(id).await.is_none() {
        return Err(ApiError::conflict(
            "the server is not supervised (does it have an active profile?)",
        ));
    }
    set_desired(backend, id, DesiredState::Running).await?;
    backend.send(id, Command::Restart).await?;
    Ok(())
}

/// Sends a command that is typed into the game. The actor drops these unless the server is up, so check
/// first and say so rather than accept a line that would go nowhere. (A server can still go down between
/// the check and the typing; the event log then shows the line as not sent.)
pub async fn send_to_game(
    backend: &dyn Backend,
    server: &ServerRecord,
    command: Command,
) -> ApiResult<()> {
    let state = backend.snapshot(server.id).await.map(|s| s.state);
    if !state.is_some_and(ServerState::is_up) {
        let state = state.map_or("not supervised", ServerState::name);
        return Err(ApiError::conflict(format!(
            "{} is not running ({state})",
            server.settings.slug
        )));
    }
    backend.send(server.id, command).await?;
    Ok(())
}

pub fn chat_text(text: &str) -> ApiResult<String> {
    if text.trim().is_empty() {
        return Err(ApiError::bad_request("the message is empty"));
    }
    Ok(text.to_owned())
}

/// A raw console line, checked against the admin console's keyword allow-list.
pub fn console_line(line: &str) -> ApiResult<ConsoleLine> {
    vet_admin_line(line, Keyword::allowed_in_admin_console).map_err(ApiError::bad_request)
}

#[derive(Debug, Clone, Serialize)]
pub struct EventView {
    pub id: i64,
    pub server: Option<ServerId>,
    pub at: Timestamp,
    pub kind: String,
    pub data: serde_json::Value,
}

pub async fn events(backend: &dyn Backend, query: EventQuery) -> ApiResult<Vec<EventView>> {
    Ok(backend
        .store()
        .events(query)
        .await?
        .into_iter()
        .map(|e| EventView {
            id: e.id,
            server: e.server,
            at: e.at,
            kind: e.kind,
            data: e.data,
        })
        .collect())
}

/// How soon an active ban must end to count as "expiring".
pub const EXPIRING_WITHIN: jiff::SignedDuration = jiff::SignedDuration::from_hours(24);

/// A ban list filter: the status, and for `expiring` (active and ending within [`EXPIRING_WITHIN`]) the
/// time by which the ban must end.
pub fn ban_filter(
    text: Option<&str>,
    now: Timestamp,
) -> ApiResult<(Option<BanStatus>, Option<Timestamp>)> {
    match text {
        Some("expiring") => Ok((
            Some(BanStatus::Active),
            Some(
                now.checked_add(EXPIRING_WITHIN)
                    .map_err(ApiError::internal)?,
            ),
        )),
        other => Ok((ban_status(other)?, None)),
    }
}

/// `active` (the default), `expired`, `revoked` or `all`.
pub fn ban_status(text: Option<&str>) -> ApiResult<Option<BanStatus>> {
    match text.unwrap_or("active") {
        "active" => Ok(Some(BanStatus::Active)),
        "expired" => Ok(Some(BanStatus::Expired)),
        "revoked" => Ok(Some(BanStatus::Revoked)),
        "all" => Ok(None),
        other => Err(ApiError::bad_request(format!("unknown status {other:?}"))),
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct BanView {
    #[serde(flatten)]
    pub ban: Ban,
    pub status: BanStatus,
    pub hits: u32,
    pub last_hit_at: Option<Timestamp>,
    pub last_hit_server: Option<ServerId>,
}

impl BanView {
    pub fn new(record: BanRecord, now: Timestamp) -> Self {
        Self {
            status: record.ban.status(now),
            last_hit_at: record.last_hit.map(|(at, _)| at),
            last_hit_server: record.last_hit.map(|(_, server)| server),
            hits: record.hits,
            ban: record.ban,
        }
    }
}

pub async fn create_ban(backend: &dyn Backend, draft: BanDraft, actor: Actor) -> ApiResult<Ban> {
    let ban = backend
        .store()
        .create_ban(draft, actor, backend.now())
        .await?;
    bans_changed(backend).await?;
    Ok(ban)
}

pub async fn revoke_ban(
    backend: &dyn Backend,
    mut ban: Ban,
    actor: Actor,
    reason: String,
) -> ApiResult<Ban> {
    ban.revoke(actor, backend.now(), reason)
        .map_err(|e| ApiError::conflict(e.to_string()))?;
    backend.store().save_ban(ban.clone()).await?;
    bans_changed(backend).await?;
    Ok(ban)
}

/// A refused ban change: a bad length is the request's fault, the rest conflict with the ban's state.
fn ban_change_error(error: BanError) -> ApiError {
    match error {
        BanError::NotPositive | BanError::NotInFuture => ApiError::bad_request(error),
        other => ApiError::conflict(other.to_string()),
    }
}

/// Moves a timed ban's end `by` later (from now if it has expired, which makes it active again).
pub async fn extend_ban(
    backend: &dyn Backend,
    mut ban: Ban,
    by: jiff::SignedDuration,
) -> ApiResult<Ban> {
    ban.extend(by, backend.now()).map_err(ban_change_error)?;
    backend.store().save_ban(ban.clone()).await?;
    bans_changed(backend).await?;
    Ok(ban)
}

pub async fn make_ban_permanent(backend: &dyn Backend, mut ban: Ban) -> ApiResult<Ban> {
    ban.make_permanent().map_err(ban_change_error)?;
    backend.store().save_ban(ban.clone()).await?;
    bans_changed(backend).await?;
    Ok(ban)
}

async fn bans_changed(backend: &dyn Backend) -> ApiResult<()> {
    backend.bans_changed().await.map_err(ApiError::internal)
}
