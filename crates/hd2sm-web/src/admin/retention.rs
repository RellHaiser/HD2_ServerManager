//! The installation's retention settings and forgetting a player (`docs/02-plan.md` Phase 6f).
//!
//! | Method & path | Permission |
//! |---|---|
//! | `GET/PUT /admin/api/settings/retention` `{visits_days, ips_days, events_days, public_actions_days, audit_days, metrics_minute_days, metrics_quarter_days}` (left out: the default; `ips_days` null: IPs kept as long as the rest) | `install.settings` |
//! | `POST /admin/api/players/forget` `{name?, ip?}` → `{visits, events}`: every visit of that name and/or address and the events naming them; bans stay | `install.settings` + `players.view_ip` on every server |
//!
//! The purge itself runs hourly in `hd2sm run` (`crate::retention`). A forgotten player's address is not
//! written to the audit log.

use std::net::Ipv4Addr;
use std::sync::Arc;

use axum::Json;
use axum::extract::State;
use hd2sm_core::rbac::{On, Permission};
use hd2sm_core::retention::Retention;
use serde::Deserialize;
use serde_json::{Value, json};

use super::Admin;
use super::session::CurrentUser;
use crate::error::{ApiError, ApiResult};

pub async fn show(State(admin): State<Arc<Admin>>, me: CurrentUser) -> ApiResult<Json<Retention>> {
    me.require(Permission::InstallSettings, On::Installation)?;
    Ok(Json(crate::retention::settings(admin.store()).await?))
}

pub async fn set(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Json(retention): Json<Retention>,
) -> ApiResult<Json<Retention>> {
    me.require(Permission::InstallSettings, On::Installation)?;
    let retention = retention.checked().map_err(ApiError::bad_request)?;
    admin
        .store()
        .set_setting(crate::retention::SETTING, &retention)
        .await?;
    admin
        .audit(
            me.audit(admin.now(), "settings.retention")
                .with(serde_json::to_value(retention).unwrap_or_default()),
        )
        .await;
    Ok(Json(retention))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ForgetBody {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    ip: Option<String>,
}

pub async fn forget(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Json(body): Json<ForgetBody>,
) -> ApiResult<Json<Value>> {
    me.require(Permission::InstallSettings, On::Installation)?;
    me.require(Permission::PlayersViewIp, On::EveryServer)?;
    let name = body
        .name
        .map(|n| n.trim().to_owned())
        .filter(|n| !n.is_empty());
    let ip = match body
        .ip
        .as_deref()
        .map(str::trim)
        .filter(|ip| !ip.is_empty())
    {
        Some(ip) => Some(
            ip.parse::<Ipv4Addr>()
                .map_err(|_| ApiError::bad_request(format!("{ip:?} is not an IPv4 address")))?,
        ),
        None => None,
    };
    if name.is_none() && ip.is_none() {
        return Err(ApiError::bad_request("give a name, an IP address or both"));
    }
    let gone = admin.store().forget_player(name.clone(), ip).await?;
    admin
        .audit(me.audit(admin.now(), "players.forget").with(json!({
            "name": name,
            "by_ip": ip.is_some(),
            "visits": gone.visits,
            "events": gone.events,
        })))
        .await;
    Ok(Json(
        json!({ "visits": gone.visits, "events": gone.events }),
    ))
}
