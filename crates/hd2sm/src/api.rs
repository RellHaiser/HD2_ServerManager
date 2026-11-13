//! The Phase 1 control API: JSON over HTTP on a loopback address only, for scripts on the host
//! (`docs/02-plan.md` §13, §17). It has no accounts: two checks keep other software on the machine's
//! browser from using it. The `Host` header must name the loopback listener (stops DNS rebinding), and
//! every POST must carry an `X-Hd2sm-Request` header (a web page cannot add one without a CORS preflight,
//! which this API never approves). The admin API (`/admin/api`, with accounts) has its own HTTPS listener
//! (`[admin]` in `hd2sm.toml`).
//!
//! | Method & path | |
//! |---|---|
//! | `GET /api/servers`, `GET /api/servers/{slug}` | snapshots |
//! | `POST /api/servers/{slug}/start` · `stop` · `restart` | desired state (stored) |
//! | `POST /api/servers/{slug}/restart-when-empty` `{"max_wait_minutes": 30}` · `cancel-restart` | a restart once nobody plays (only while it runs a game); calling off the pending one or skipping the next scheduled one |
//! | `POST /api/restart-all` `{"when_empty_minutes": 30}` (optional) | every server running a game, 30 s apart |
//! | `POST /api/servers/{slug}/next-map` · `restart-round` | typed into the game: 409 unless it is up |
//! | `POST /api/servers/{slug}/kick` `{"slot": 3}` · `chat` `{"text": …}` · `console` `{"line": …}` | the same |
//! | `GET /api/events?server=&before=&limit=` | event log, newest first |
//! | `GET /api/bans?status=&search=&server=` · `POST /api/bans` · `POST /api/bans/{id}/revoke` | |
//! | `POST /api/shutdown` | stops `hd2sm run` as Ctrl+C does (`hd2sm stop`); the game servers keep running |
//! | `GET /metrics` | Prometheus text format (`hd2sm_web::prometheus` lists the metrics); no names or addresses |

use std::sync::Arc;

use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, Method, StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use hd2sm_core::bans::{Ban, BanScope};
use hd2sm_core::model::{Actor, BanId, DesiredState};
use hd2sm_store::{BanQuery, EventQuery};
use hd2sm_supervisor::{Command, ServerSnapshot};
use hd2sm_web::ban_request::BanRequest;
use hd2sm_web::control::{self, BanView, EventView};
use hd2sm_web::prometheus::Exporter;
use hd2sm_web::{ApiError, ApiResult, Backend};
use serde::Deserialize;

pub const REQUEST_HEADER: &str = "x-hd2sm-request";

type Shared = State<Arc<dyn Backend>>;

pub fn router(
    backend: Arc<dyn Backend>,
    port: u16,
    shutdown: Arc<tokio::sync::Notify>,
    exporter: Arc<Exporter>,
) -> Router {
    let shutdown = Router::new()
        .route("/api/shutdown", post(shut_down))
        .with_state(shutdown);
    let metrics = Router::new()
        .route("/metrics", get(metrics))
        .with_state(exporter);
    Router::new()
        .route("/api/servers", get(servers))
        .route("/api/servers/{slug}", get(server))
        .route("/api/servers/{slug}/start", post(start))
        .route("/api/servers/{slug}/stop", post(stop))
        .route("/api/servers/{slug}/restart", post(restart))
        .route(
            "/api/servers/{slug}/restart-when-empty",
            post(restart_when_empty),
        )
        .route("/api/servers/{slug}/cancel-restart", post(cancel_restart))
        .route("/api/restart-all", post(restart_all))
        .route("/api/servers/{slug}/next-map", post(next_map))
        .route("/api/servers/{slug}/restart-round", post(restart_round))
        .route("/api/servers/{slug}/kick", post(kick))
        .route("/api/servers/{slug}/chat", post(chat))
        .route("/api/servers/{slug}/console", post(console))
        .route("/api/events", get(events))
        .route("/api/bans", get(bans).post(create_ban))
        .route("/api/bans/{id}/revoke", post(revoke_ban))
        .with_state(backend)
        .merge(shutdown)
        .merge(metrics)
        .layer(middleware::from_fn_with_state(port, guard))
}

async fn metrics(State(exporter): State<Arc<Exporter>>) -> Response {
    match exporter.text().await {
        Ok(text) => (
            [(header::CONTENT_TYPE, hd2sm_web::prometheus::CONTENT_TYPE)],
            text,
        )
            .into_response(),
        Err(error) => {
            tracing::error!("the metrics endpoint failed: {error}");
            StatusCode::SERVICE_UNAVAILABLE.into_response()
        }
    }
}

async fn shut_down(State(shutdown): State<Arc<tokio::sync::Notify>>) -> StatusCode {
    tracing::info!("asked to stop through the control API (hd2sm stop)");
    shutdown.notify_one();
    StatusCode::ACCEPTED
}

fn host_allowed(headers: &HeaderMap, port: u16) -> bool {
    let Some(host) = headers.get(header::HOST).and_then(|h| h.to_str().ok()) else {
        return false;
    };
    ["127.0.0.1", "localhost", "[::1]"]
        .iter()
        .any(|name| host.eq_ignore_ascii_case(&format!("{name}:{port}")))
}

async fn guard(State(port): State<u16>, request: Request, next: Next) -> Response {
    if !host_allowed(request.headers(), port) {
        return ApiError::forbidden(format!("requests must be addressed to 127.0.0.1:{port}"))
            .into_response();
    }
    if request.method() != Method::GET && !request.headers().contains_key(REQUEST_HEADER) {
        return ApiError::forbidden(format!("POST requests need the {REQUEST_HEADER} header"))
            .into_response();
    }
    next.run(request).await
}

async fn servers(State(backend): Shared) -> Json<Vec<ServerSnapshot>> {
    Json(backend.snapshots().await)
}

async fn server(
    State(backend): Shared,
    Path(slug): Path<String>,
) -> ApiResult<Json<ServerSnapshot>> {
    let id = control::server_by_slug(&*backend, &slug).await?.id;
    backend.snapshot(id).await.map(Json).ok_or_else(|| {
        ApiError::conflict(format!(
            "{slug} is not supervised (does it have an active profile?)"
        ))
    })
}

async fn set_desired(
    backend: &dyn Backend,
    slug: &str,
    desired: DesiredState,
) -> ApiResult<(StatusCode, Json<serde_json::Value>)> {
    let id = control::server_by_slug(backend, slug).await?.id;
    control::set_desired(backend, id, desired).await?;
    Ok((
        StatusCode::ACCEPTED,
        Json(serde_json::json!({ "desired": desired })),
    ))
}

async fn start(State(backend): Shared, Path(slug): Path<String>) -> ApiResult<impl IntoResponse> {
    set_desired(&*backend, &slug, DesiredState::Running).await
}

async fn stop(State(backend): Shared, Path(slug): Path<String>) -> ApiResult<impl IntoResponse> {
    set_desired(&*backend, &slug, DesiredState::Stopped).await
}

async fn restart(State(backend): Shared, Path(slug): Path<String>) -> ApiResult<StatusCode> {
    let id = control::server_by_slug(&*backend, &slug).await?.id;
    control::restart(&*backend, id).await?;
    Ok(StatusCode::ACCEPTED)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WhenEmpty {
    max_wait_minutes: u32,
}

fn wait(minutes: u32) -> ApiResult<std::time::Duration> {
    if !(1..=240).contains(&minutes) {
        return Err(ApiError::bad_request(
            "wait 1–240 minutes for the server to empty",
        ));
    }
    Ok(std::time::Duration::from_secs(u64::from(minutes) * 60))
}

async fn restart_when_empty(
    State(backend): Shared,
    Path(slug): Path<String>,
    Json(body): Json<WhenEmpty>,
) -> ApiResult<StatusCode> {
    let server = control::server_by_slug(&*backend, &slug).await?;
    control::restart_when_empty(&*backend, &server, wait(body.max_wait_minutes)?).await?;
    Ok(StatusCode::ACCEPTED)
}

async fn cancel_restart(State(backend): Shared, Path(slug): Path<String>) -> ApiResult<StatusCode> {
    let server = control::server_by_slug(&*backend, &slug).await?;
    control::cancel_restart(&*backend, &server).await?;
    Ok(StatusCode::ACCEPTED)
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct RestartAll {
    when_empty_minutes: Option<u32>,
}

async fn restart_all(
    State(backend): Shared,
    body: Option<Json<RestartAll>>,
) -> ApiResult<Json<serde_json::Value>> {
    let wait = body
        .and_then(|Json(body)| body.when_empty_minutes)
        .map(wait)
        .transpose()?;
    let ids = control::restart_all(
        &*backend,
        backend.now(),
        wait,
        true,
        hd2sm_supervisor::RestartReason::Requested,
        &|_| false,
    )
    .await;
    let servers = backend.store().servers().await.unwrap_or_default();
    let slugs: Vec<&str> = ids
        .iter()
        .filter_map(|id| servers.iter().find(|s| s.id == *id))
        .map(|s| s.settings.slug.as_str())
        .collect();
    Ok(Json(serde_json::json!({ "servers": slugs })))
}

async fn to_game(backend: &dyn Backend, slug: &str, command: Command) -> ApiResult<StatusCode> {
    let server = control::server_by_slug(backend, slug).await?;
    control::send_to_game(backend, &server, command).await?;
    Ok(StatusCode::ACCEPTED)
}

async fn next_map(State(backend): Shared, Path(slug): Path<String>) -> ApiResult<StatusCode> {
    to_game(&*backend, &slug, Command::NextMap).await
}

async fn restart_round(State(backend): Shared, Path(slug): Path<String>) -> ApiResult<StatusCode> {
    to_game(&*backend, &slug, Command::RestartRound).await
}

#[derive(Deserialize)]
struct KickBody {
    slot: u8,
}

async fn kick(
    State(backend): Shared,
    Path(slug): Path<String>,
    Json(body): Json<KickBody>,
) -> ApiResult<StatusCode> {
    to_game(&*backend, &slug, Command::Kick(body.slot)).await
}

#[derive(Deserialize)]
struct ChatBody {
    text: String,
}

async fn chat(
    State(backend): Shared,
    Path(slug): Path<String>,
    Json(body): Json<ChatBody>,
) -> ApiResult<StatusCode> {
    let text = control::chat_text(&body.text)?;
    to_game(&*backend, &slug, Command::Chat(text)).await
}

#[derive(Deserialize)]
struct ConsoleBody {
    line: String,
}

async fn console(
    State(backend): Shared,
    Path(slug): Path<String>,
    Json(body): Json<ConsoleBody>,
) -> ApiResult<StatusCode> {
    let line = control::console_line(&body.line)?;
    to_game(&*backend, &slug, Command::Console(line)).await
}

#[derive(Deserialize)]
struct EventsQuery {
    server: Option<String>,
    before: Option<i64>,
    limit: Option<usize>,
}

async fn events(
    State(backend): Shared,
    Query(query): Query<EventsQuery>,
) -> ApiResult<Json<Vec<EventView>>> {
    let server = match query.server {
        Some(slug) => Some(control::server_by_slug(&*backend, &slug).await?.id),
        None => None,
    };
    let query = EventQuery {
        server,
        before_id: query.before,
        limit: query.limit.unwrap_or(0),
    };
    Ok(Json(control::events(&*backend, query).await?))
}

#[derive(Deserialize)]
struct BansQuery {
    /// `active` (default), `expiring`, `expired`, `revoked` or `all`.
    status: Option<String>,
    search: Option<String>,
    server: Option<String>,
    limit: Option<usize>,
}

async fn bans(
    State(backend): Shared,
    Query(query): Query<BansQuery>,
) -> ApiResult<Json<Vec<BanView>>> {
    let (status, ends_by) = control::ban_filter(query.status.as_deref(), backend.now())?;
    let scope = match query.server {
        Some(slug) => Some(BanScope::Server(
            control::server_by_slug(&*backend, &slug).await?.id,
        )),
        None => None,
    };
    let now = backend.now();
    let records = backend
        .store()
        .bans(
            BanQuery {
                status,
                scope,
                search: query.search,
                ends_by,
                limit: query.limit.unwrap_or(0),
            },
            now,
        )
        .await?;
    Ok(Json(
        records.into_iter().map(|r| BanView::new(r, now)).collect(),
    ))
}

async fn create_ban(
    State(backend): Shared,
    Json(request): Json<BanRequest>,
) -> ApiResult<(StatusCode, Json<Ban>)> {
    let draft = request
        .into_draft(backend.store())
        .await
        .map_err(ApiError::bad_request)?;
    let ban = control::create_ban(&*backend, draft, Actor::System).await?;
    Ok((StatusCode::CREATED, Json(ban)))
}

#[derive(Deserialize)]
struct RevokeBody {
    #[serde(default)]
    reason: String,
}

async fn revoke_ban(
    State(backend): Shared,
    Path(id): Path<i64>,
    Json(body): Json<RevokeBody>,
) -> ApiResult<Json<Ban>> {
    let ban = backend.store().ban(BanId(id)).await?.ban;
    Ok(Json(
        control::revoke_ban(&*backend, ban, Actor::System, body.reason).await?,
    ))
}
