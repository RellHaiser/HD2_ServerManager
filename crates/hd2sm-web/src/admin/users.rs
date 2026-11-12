//! User management (`install.users`; every change also needs a recent re-authentication) and the audit
//! log (`install.audit`). Roles are given as JSON objects or as text (`server_admin@alpha`, `viewer@all`).
//! Nobody can give or take a role whose permissions they do not hold themselves (`rbac::can_grant`),
//! nobody can disable or delete their own account here, and the store keeps the last enabled
//! installation admin.

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use hd2sm_core::model::UserId;
use hd2sm_core::rbac::{self, Assignment, On, Permission};
use hd2sm_store::{AuditQuery, AuditRecord, UserRecord};
use serde::Deserialize;
use serde_json::json;

use super::Admin;
use super::account::{LINK_VALID, UserView, issue_password_link, password_link_path};
use super::session::{self, CurrentUser, SignedIn};
use crate::error::{ApiError, ApiResult};
use crate::roles::AssignmentSpec;

fn target(user: &UserRecord) -> String {
    format!("user:{}", user.username)
}

/// The account to change: needs `install.users` and sudo.
async fn managed(admin: &Admin, me: &SignedIn, id: i64) -> ApiResult<UserRecord> {
    me.require(Permission::InstallUsers, On::Installation)?;
    session::require_sudo(admin, me)?;
    Ok(admin.store().user(UserId(id)).await?)
}

fn not_self(me: &SignedIn, user: &UserRecord, what: &str) -> ApiResult<()> {
    if me.user.id == user.id {
        Err(ApiError::conflict(format!(
            "you cannot {what} your own account; another installation admin can"
        )))
    } else {
        Ok(())
    }
}

/// Every role added or removed must be one the user could grant.
fn check_grants(me: &SignedIn, before: &[Assignment], after: &[Assignment]) -> ApiResult<()> {
    let added = after.iter().filter(|a| !before.contains(a));
    let removed = before.iter().filter(|a| !after.contains(a));
    for assignment in added.chain(removed) {
        if !rbac::can_grant(me.assignments(), *assignment) {
            return Err(ApiError::forbidden(
                "you can only give or take roles whose permissions you hold yourself, at least as widely",
            )
            .with_code("forbidden"));
        }
    }
    Ok(())
}

/// The requested roles (JSON objects or `ROLE@SERVER` text), without repeats.
async fn resolve(admin: &Admin, roles: Vec<AssignmentSpec>) -> ApiResult<Vec<Assignment>> {
    let mut unique = Vec::new();
    for spec in roles {
        let role = spec
            .resolve(admin.store())
            .await
            .map_err(ApiError::bad_request)?;
        if !unique.contains(&role) {
            unique.push(role);
        }
    }
    Ok(unique)
}

pub async fn list(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
) -> ApiResult<Json<Vec<UserView>>> {
    me.require(Permission::InstallUsers, On::Installation)?;
    Ok(Json(
        admin
            .store()
            .users()
            .await?
            .iter()
            .map(UserView::from)
            .collect(),
    ))
}

pub async fn show(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path(id): Path<i64>,
) -> ApiResult<Json<UserView>> {
    me.require(Permission::InstallUsers, On::Installation)?;
    Ok(Json(UserView::from(&admin.store().user(UserId(id)).await?)))
}

#[derive(Deserialize)]
pub struct NewUserBody {
    username: String,
    #[serde(default)]
    roles: Vec<AssignmentSpec>,
}

/// Creates an account and returns a one-time link for its owner to set a password.
pub async fn create(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Json(body): Json<NewUserBody>,
) -> ApiResult<(StatusCode, Json<serde_json::Value>)> {
    me.require(Permission::InstallUsers, On::Installation)?;
    session::require_sudo(&admin, &me)?;
    let roles = resolve(&admin, body.roles).await?;
    check_grants(&me, &[], &roles)?;
    let now = admin.now();
    let user = admin.store().create_user(body.username, roles, now).await?;
    let token = issue_password_link(admin.store(), user.id, now).await?;
    admin
        .audit(
            me.audit(now, "user.create")
                .on(target(&user))
                .with(json!({ "roles": user.assignments })),
        )
        .await;
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "user": UserView::from(&user),
            "set_password_link": password_link_path(&token),
            "link_expires_at": session::later(now, LINK_VALID)?,
        })),
    ))
}

#[derive(Deserialize)]
pub struct RolesBody {
    roles: Vec<AssignmentSpec>,
}

/// Replaces the account's roles; they apply from its next request.
pub async fn set_roles(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path(id): Path<i64>,
    Json(body): Json<RolesBody>,
) -> ApiResult<Json<UserView>> {
    let user = managed(&admin, &me, id).await?;
    let roles = resolve(&admin, body.roles).await?;
    check_grants(&me, &user.assignments, &roles)?;
    let now = admin.now();
    let updated = admin.store().set_assignments(user.id, roles, now).await?;
    admin
        .audit(
            me.audit(now, "user.roles")
                .on(target(&user))
                .with(json!({ "before": user.assignments, "after": updated.assignments })),
        )
        .await;
    Ok(Json(UserView::from(&updated)))
}

async fn set_disabled(
    admin: &Admin,
    me: &SignedIn,
    id: i64,
    disabled: bool,
) -> ApiResult<Json<UserView>> {
    let user = managed(admin, me, id).await?;
    not_self(me, &user, if disabled { "disable" } else { "enable" })?;
    let now = admin.now();
    admin.store().set_disabled(user.id, disabled, now).await?;
    let action = if disabled {
        "user.disable"
    } else {
        "user.enable"
    };
    admin.audit(me.audit(now, action).on(target(&user))).await;
    Ok(Json(UserView::from(&admin.store().user(user.id).await?)))
}

/// Stops the account signing in and ends its sessions.
pub async fn disable(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path(id): Path<i64>,
) -> ApiResult<Json<UserView>> {
    set_disabled(&admin, &me, id, true).await
}

pub async fn enable(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path(id): Path<i64>,
) -> ApiResult<Json<UserView>> {
    set_disabled(&admin, &me, id, false).await
}

/// A new one-time set-password link (earlier ones stop working). The current password keeps working
/// until the link is used.
pub async fn link(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path(id): Path<i64>,
) -> ApiResult<Json<serde_json::Value>> {
    let user = managed(&admin, &me, id).await?;
    let now = admin.now();
    let token = issue_password_link(admin.store(), user.id, now).await?;
    admin
        .audit(me.audit(now, "user.link").on(target(&user)))
        .await;
    Ok(Json(json!({
        "set_password_link": password_link_path(&token),
        "link_expires_at": session::later(now, LINK_VALID)?,
    })))
}

/// Removes the account's TOTP (a lost device) and ends its sessions; it sets TOTP up again at its next
/// sign-in if its role requires it.
pub async fn reset_totp(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path(id): Path<i64>,
) -> ApiResult<Json<UserView>> {
    let user = managed(&admin, &me, id).await?;
    not_self(&me, &user, "reset TOTP on")?;
    let now = admin.now();
    admin.store().set_totp_secret(user.id, None, now).await?;
    admin.store().delete_sessions_of(user.id, None).await?;
    admin
        .audit(me.audit(now, "user.reset_totp").on(target(&user)))
        .await;
    Ok(Json(UserView::from(&admin.store().user(user.id).await?)))
}

/// Ends the account's sessions (not the caller's own current one).
pub async fn sign_out(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path(id): Path<i64>,
) -> ApiResult<Json<serde_json::Value>> {
    me.require(Permission::InstallUsers, On::Installation)?;
    let user = admin.store().user(UserId(id)).await?;
    let keep = (user.id == me.user.id).then_some(me.session.id_hash);
    let ended = admin.store().delete_sessions_of(user.id, keep).await?;
    admin
        .audit(
            me.audit(admin.now(), "user.sign_out")
                .on(target(&user))
                .with(json!({ "ended": ended })),
        )
        .await;
    Ok(Json(json!({ "ended": ended })))
}

pub async fn delete(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path(id): Path<i64>,
) -> ApiResult<StatusCode> {
    let user = managed(&admin, &me, id).await?;
    not_self(&me, &user, "delete")?;
    admin.store().delete_user(user.id).await?;
    admin
        .audit(me.audit(admin.now(), "user.delete").on(target(&user)))
        .await;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
pub struct AuditParams {
    before: Option<i64>,
    /// Actions starting with this (`login`, `server.`).
    action: Option<String>,
    user: Option<i64>,
    limit: Option<usize>,
}

pub async fn audit(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Query(params): Query<AuditParams>,
) -> ApiResult<Json<Vec<AuditRecord>>> {
    me.require(Permission::InstallAudit, On::Installation)?;
    Ok(Json(
        admin
            .store()
            .audit(AuditQuery {
                before_id: params.before,
                action_prefix: params.action,
                user: params.user.map(UserId),
                limit: params.limit.unwrap_or(0),
            })
            .await?,
    ))
}
