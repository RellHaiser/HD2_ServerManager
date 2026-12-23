//! Creating, renumbering and deleting servers on the admin site (`docs/02-plan.md` Phase 6e); the work is
//! in [`crate::lifecycle`], shared with the CLI.
//!
//! | Method & path | Permission |
//! |---|---|
//! | `POST /admin/api/servers` `{slug, name, port, base, exe?}` → 201 `{slug, notes, job}` (stopped, its instance being built) | `servers.create` |
//! | `PATCH /admin/api/servers/{slug}` `{port}` (with `name` and `appeal_hint`, see `config`): only while it is stopped | `server.config` |
//! | `DELETE /admin/api/servers/{slug}?confirm=<slug>`: a stopped server, with its instance folder | `servers.delete` + sudo |

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use hd2sm_core::model::ExeKind;
use hd2sm_core::rbac::{On, Permission};
use serde::Deserialize;
use serde_json::{Value, json};

use super::Admin;
use super::servers::server_for;
use super::session::{CurrentUser, require_sudo};
use crate::error::{ApiError, ApiResult};
use crate::lifecycle::{self, LifecycleError, ServerRequest};

pub(crate) fn api_error(error: LifecycleError) -> ApiError {
    match error {
        LifecycleError::Invalid(text) | LifecycleError::NotFound(text) => {
            ApiError::bad_request(text)
        }
        LifecycleError::Conflict(text) => ApiError::conflict(text),
        LifecycleError::Store(error) => error.into(),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateBody {
    slug: String,
    name: String,
    port: u16,
    /// The base install it is built from.
    base: String,
    /// Which of the base's servers it runs (default: see [`ServerRequest::exe`]).
    #[serde(default)]
    exe: Option<ExeKind>,
}

pub async fn create(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Json(body): Json<CreateBody>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    me.require(Permission::ServersCreate, On::Installation)?;
    let builder = admin.builder().cloned().ok_or_else(|| {
        ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "this installation cannot build instances (paths.instances in hd2sm.toml)",
        )
    })?;
    let request = ServerRequest {
        slug: body.slug.trim().to_owned(),
        name: body.name,
        port: body.port,
        base: body.base.trim().to_owned(),
        exe: body.exe,
    };
    let (record, notes) = lifecycle::create_server(admin.store(), &builder, request, admin.now())
        .await
        .map_err(api_error)?;
    let s = &record.settings;
    admin
        .audit(
            me.audit(admin.now(), "server.create")
                .on(format!("server:{}", s.slug))
                .with(json!({
                    "name": s.name,
                    "port": s.port.get(),
                    "exe": s.exe,
                    "game_dir": s.game_dir,
                    "notes": notes,
                })),
        )
        .await;
    if let Err(error) = admin.backend().servers_changed().await {
        tracing::warn!(
            "supervising the new server now failed (it follows within seconds): {error}"
        );
    }
    let slug = s.slug.clone();
    let job = super::instance::start_build(&admin, record, me.user.username.clone())?;
    Ok((
        StatusCode::CREATED,
        Json(json!({ "slug": slug, "notes": notes, "job": job })),
    ))
}

#[derive(Deserialize)]
pub struct DeleteBody {
    /// The server's URL name again.
    confirm: String,
}

pub async fn delete(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path(slug): Path<String>,
    Query(body): Query<DeleteBody>,
) -> ApiResult<Json<Value>> {
    let server = server_for(&admin, &me, &slug, Permission::ServerView).await?;
    me.require(Permission::ServersDelete, On::Installation)?;
    require_sudo(&admin, &me)?;
    if body.confirm.trim() != server.settings.slug {
        return Err(ApiError::bad_request(format!(
            "type the server's URL name, {}, to confirm",
            server.settings.slug
        )));
    }
    if admin.jobs().running(server.id) {
        return Err(ApiError::conflict(
            "its instance is being rebuilt or checked: wait for that to end",
        ));
    }
    if admin
        .backend()
        .snapshot(server.id)
        .await
        .is_some_and(|s| s.pid.is_some())
    {
        return Err(ApiError::conflict(format!(
            "{slug} is running: stop it first"
        )));
    }
    let removed = lifecycle::delete_server(admin.store(), admin.builder(), &server)
        .await
        .map_err(api_error)?;
    if let Err(error) = admin.backend().servers_changed().await {
        tracing::warn!(
            "dropping the deleted server now failed (it follows within seconds): {error}"
        );
    }
    admin
        .audit(
            me.audit(admin.now(), "server.delete")
                .on(format!("server:{slug}"))
                .with(json!({
                    "name": server.settings.name,
                    "port": server.settings.port.get(),
                    "folder": removed,
                })),
        )
        .await;
    Ok(Json(json!({ "deleted": slug, "folder": removed })))
}
