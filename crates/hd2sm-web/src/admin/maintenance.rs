//! Maintenance (`docs/02-plan.md` §6.3, Phase 6c): weekly windows and maintenance "for the next hour", per
//! server and for every server. While a server is under maintenance its watchdog only watches (a crash
//! or hang is recorded; a server meant to run is started again when the maintenance ends), its scheduled
//! restarts wait, and the public site's actions are refused with how long it lasts.
//!
//! | Method & path | Permission |
//! |---|---|
//! | `GET /admin/api/servers/{slug}/maintenance` | `server.config` |
//! | `POST …/maintenance` `{minutes}` (1–1440: from now) · `DELETE …/maintenance` (ends the one set by hand; windows stay) | `server.control` |
//! | `POST …/maintenance/windows` `{days, start: "HH:MM", minutes}` · `DELETE …/maintenance/windows/{index}` | `server.config` |
//! | `GET/POST/DELETE /admin/api/maintenance` · `POST /admin/api/maintenance/windows` · `DELETE …/windows/{index}` (every server) | `install.settings` |

use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use hd2sm_core::rbac::{On, Permission};
use hd2sm_core::schedule::{Maintenance, MaintenanceWindow, Weekdays};
use hd2sm_store::ServerRecord;
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::Admin;
use super::servers::server_for;
use super::session::{CurrentUser, SignedIn};
use crate::error::{ApiError, ApiResult};

/// The longest maintenance set by hand: a day.
pub const MAX_MINUTES: u32 = 24 * 60;

/// "Sun at 23:00 for 2 h", "every day at 04:00 for 30 min".
pub fn window_text(window: &MaintenanceWindow) -> String {
    let names: Vec<String> = Vec::<String>::from(window.days)
        .iter()
        .map(|d| {
            let mut chars = d.chars();
            chars
                .next()
                .map(|c| c.to_uppercase().chain(chars.take(2)).collect())
                .unwrap_or_default()
        })
        .collect();
    let days = if names.len() == 7 {
        "Every day".to_owned()
    } else {
        names.join(", ")
    };
    let length = if window.minutes.is_multiple_of(60) {
        format!("{} h", window.minutes / 60)
    } else {
        format!("{} min", window.minutes)
    };
    format!("{days} at {} for {length}", window.start.strftime("%H:%M"))
}

#[derive(Serialize)]
struct WindowView {
    index: usize,
    text: String,
    window: MaintenanceWindow,
}

/// What a maintenance view says: the windows, the end set by hand (while it is ahead), and whether it is
/// under maintenance now (with the windows that apply to every server, for a server).
fn view(own: &Maintenance, every: Option<&Maintenance>, now: Timestamp) -> Value {
    let windows: Vec<WindowView> = own
        .windows
        .iter()
        .enumerate()
        .map(|(index, window)| WindowView {
            index,
            text: window_text(window),
            window: window.clone(),
        })
        .collect();
    let combined = every.map_or_else(|| own.clone(), |every| own.with(every));
    json!({
        "windows": windows,
        "until": own.until.filter(|until| *until > now),
        "under_maintenance_until": combined.open_until(now, &TimeZone::system()),
    })
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StartBody {
    minutes: u32,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowInput {
    #[serde(default)]
    days: Vec<String>,
    /// `HH:MM`, the host's local time.
    start: String,
    minutes: u32,
}

impl WindowInput {
    fn into_window(self) -> ApiResult<MaintenanceWindow> {
        let window = MaintenanceWindow {
            days: Weekdays::try_from(self.days).map_err(ApiError::bad_request)?,
            start: self.start.trim().parse().map_err(|_| {
                ApiError::bad_request(format!("{:?} is not a time (HH:MM)", self.start))
            })?,
            minutes: self.minutes,
        };
        window.validate().map_err(ApiError::bad_request)?;
        Ok(window)
    }
}

fn until(now: Timestamp, minutes: u32) -> ApiResult<Timestamp> {
    if !(1..=MAX_MINUTES).contains(&minutes) {
        return Err(ApiError::bad_request(format!(
            "maintenance lasts 1–{MAX_MINUTES} minutes"
        )));
    }
    Ok(now
        .checked_add(SignedDuration::from_mins(i64::from(minutes)))
        .unwrap_or(now))
}

/// Stores a server's maintenance, has the supervisor pick it up now, audits it.
async fn save(
    admin: &Admin,
    me: &SignedIn,
    server: &ServerRecord,
    maintenance: Maintenance,
    action: &str,
    detail: Value,
) -> ApiResult<Json<Value>> {
    let now = admin.now();
    let saved = admin
        .store()
        .set_server_maintenance(server.id, maintenance, now)
        .await?;
    if let Err(error) = admin.backend().servers_changed().await {
        tracing::warn!("applying the maintenance now failed (it applies within seconds): {error}");
    }
    admin
        .audit(
            me.audit(now, action)
                .on(format!("server:{}", server.settings.slug))
                .with(detail),
        )
        .await;
    let every = admin.store().global_maintenance().await?;
    Ok(Json(view(&saved, Some(&every), now)))
}

pub async fn show(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path(slug): Path<String>,
) -> ApiResult<Json<Value>> {
    let server = server_for(&admin, &me, &slug, Permission::ServerConfig).await?;
    let own = admin.store().server_maintenance(server.id).await?;
    let every = admin.store().global_maintenance().await?;
    Ok(Json(view(&own, Some(&every), admin.now())))
}

pub async fn start(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path(slug): Path<String>,
    Json(body): Json<StartBody>,
) -> ApiResult<Json<Value>> {
    let server = server_for(&admin, &me, &slug, Permission::ServerControl).await?;
    let mut maintenance = admin.store().server_maintenance(server.id).await?;
    maintenance.until = Some(until(admin.now(), body.minutes)?);
    let detail = json!({ "minutes": body.minutes });
    save(
        &admin,
        &me,
        &server,
        maintenance,
        "server.maintenance_start",
        detail,
    )
    .await
}

pub async fn end(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path(slug): Path<String>,
) -> ApiResult<Json<Value>> {
    let server = server_for(&admin, &me, &slug, Permission::ServerControl).await?;
    let mut maintenance = admin.store().server_maintenance(server.id).await?;
    maintenance.until = None;
    save(
        &admin,
        &me,
        &server,
        maintenance,
        "server.maintenance_end",
        Value::Null,
    )
    .await
}

pub async fn add_window(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path(slug): Path<String>,
    Json(input): Json<WindowInput>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let server = server_for(&admin, &me, &slug, Permission::ServerConfig).await?;
    let window = input.into_window()?;
    let mut maintenance = admin.store().server_maintenance(server.id).await?;
    maintenance.windows.push(window.clone());
    maintenance
        .validate()
        .map_err(|e| ApiError::conflict(e.to_string()))?;
    let detail = serde_json::to_value(&window).unwrap_or_default();
    let reply = save(
        &admin,
        &me,
        &server,
        maintenance,
        "server.maintenance_window_add",
        detail,
    )
    .await?;
    Ok((StatusCode::CREATED, reply))
}

pub async fn remove_window(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path((slug, index)): Path<(String, usize)>,
) -> ApiResult<Json<Value>> {
    let server = server_for(&admin, &me, &slug, Permission::ServerConfig).await?;
    let mut maintenance = admin.store().server_maintenance(server.id).await?;
    if index >= maintenance.windows.len() {
        return Err(ApiError::not_found(format!("no window {index}")));
    }
    let removed = maintenance.windows.remove(index);
    let detail = serde_json::to_value(&removed).unwrap_or_default();
    save(
        &admin,
        &me,
        &server,
        maintenance,
        "server.maintenance_window_remove",
        detail,
    )
    .await
}

/// Stores the installation's maintenance, has every server pick it up now, audits it.
async fn save_every(
    admin: &Admin,
    me: &SignedIn,
    maintenance: Maintenance,
    action: &str,
    detail: Value,
) -> ApiResult<Json<Value>> {
    let saved = admin.store().set_global_maintenance(maintenance).await?;
    if let Err(error) = admin.backend().servers_changed().await {
        tracing::warn!("applying the maintenance now failed (it applies within seconds): {error}");
    }
    let now = admin.now();
    admin.audit(me.audit(now, action).with(detail)).await;
    Ok(Json(view(&saved, None, now)))
}

pub async fn show_every(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
) -> ApiResult<Json<Value>> {
    me.require(Permission::InstallSettings, On::Installation)?;
    let every = admin.store().global_maintenance().await?;
    Ok(Json(view(&every, None, admin.now())))
}

pub async fn start_every(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Json(body): Json<StartBody>,
) -> ApiResult<Json<Value>> {
    me.require(Permission::InstallSettings, On::Installation)?;
    let mut every = admin.store().global_maintenance().await?;
    every.until = Some(until(admin.now(), body.minutes)?);
    let detail = json!({ "minutes": body.minutes });
    save_every(&admin, &me, every, "maintenance.start", detail).await
}

pub async fn end_every(State(admin): State<Arc<Admin>>, me: CurrentUser) -> ApiResult<Json<Value>> {
    me.require(Permission::InstallSettings, On::Installation)?;
    let mut every = admin.store().global_maintenance().await?;
    every.until = None;
    save_every(&admin, &me, every, "maintenance.end", Value::Null).await
}

pub async fn add_window_every(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Json(input): Json<WindowInput>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    me.require(Permission::InstallSettings, On::Installation)?;
    let window = input.into_window()?;
    let mut every = admin.store().global_maintenance().await?;
    every.windows.push(window.clone());
    every
        .validate()
        .map_err(|e| ApiError::conflict(e.to_string()))?;
    let detail = serde_json::to_value(&window).unwrap_or_default();
    let reply = save_every(&admin, &me, every, "maintenance.window_add", detail).await?;
    Ok((StatusCode::CREATED, reply))
}

pub async fn remove_window_every(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path(index): Path<usize>,
) -> ApiResult<Json<Value>> {
    me.require(Permission::InstallSettings, On::Installation)?;
    let mut every = admin.store().global_maintenance().await?;
    if index >= every.windows.len() {
        return Err(ApiError::not_found(format!("no window {index}")));
    }
    let removed = every.windows.remove(index);
    let detail = serde_json::to_value(&removed).unwrap_or_default();
    save_every(&admin, &me, every, "maintenance.window_remove", detail).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_read_naturally() {
        let window = MaintenanceWindow {
            days: Weekdays::of(&[jiff::civil::Weekday::Sunday]),
            start: jiff::civil::time(23, 0, 0, 0),
            minutes: 120,
        };
        assert_eq!(window_text(&window), "Sun at 23:00 for 2 h");
        let daily = MaintenanceWindow {
            days: Weekdays::EVERY_DAY,
            minutes: 45,
            ..window
        };
        assert_eq!(window_text(&daily), "Every day at 23:00 for 45 min");
    }
}
