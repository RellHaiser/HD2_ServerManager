//! Base install routes (`docs/02-plan.md` §8, Phase 4a): `GET /admin/api/base-installs` lists the
//! registered base installs (`install.base_installs`). Registering, verifying and removing them stays with
//! `hd2sm base` on the host for now: a scan reads every file of a folder on that machine.

use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use hd2sm_core::instance::BaseInstall;
use hd2sm_core::rbac::{On, Permission};

use super::Admin;
use super::session::CurrentUser;
use crate::error::ApiResult;

pub async fn list(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
) -> ApiResult<Json<Vec<BaseInstall>>> {
    me.require(Permission::InstallBaseInstalls, On::Installation)?;
    Ok(Json(admin.store().base_installs().await?))
}
