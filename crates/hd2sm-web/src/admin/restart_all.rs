//! Restarting every server (`docs/02-plan.md` §6.3, Phase 6b): at once from the dashboard, and on global
//! schedules that `hd2sm run` checks every few seconds. Every server running a game is restarted, one
//! after another, [`RESTART_ALL_STAGGER`](crate::control::RESTART_ALL_STAGGER) apart, each through its own
//! pending restart (so each waits for its players when asked to, counts down, and can be called off on
//! its own). Servers with a rebuild or check running are left out.
//!
//! | Method & path | Permission |
//! |---|---|
//! | `POST /admin/api/restart-all` `{when_empty_minutes?}` → `{servers}` | `server.control` on every server |
//! | `GET /admin/api/restart-all/schedules` | `install.settings` |
//! | `POST /admin/api/restart-all/schedules` (the body of a server's schedule) · `DELETE …/schedules/{index}` | `install.settings` |

use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use hd2sm_core::model::Actor;
use hd2sm_core::rbac::{On, Permission};
use hd2sm_core::schedule::{COUNTDOWN, RestartAllTimer, RestartSchedule};
use hd2sm_store::{NewAudit, Store, StoreError};
use hd2sm_supervisor::RestartReason;
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::Admin;
use super::config::ScheduleInput;
use super::session::CurrentUser;
use crate::control;
use crate::error::{ApiError, ApiResult};

/// The settings key.
const SETTING: &str = "restart_all";

/// At most this many global schedules.
pub const SCHEDULES_MAX: usize = 8;

/// How long before a scheduled "restart all" the servers are told: the whole countdown.
pub const LEAD: SignedDuration = SignedDuration::from_secs(COUNTDOWN[0].0);

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct RestartAllSettings {
    pub schedules: Vec<RestartSchedule>,
}

pub async fn settings(store: &Store) -> Result<RestartAllSettings, StoreError> {
    Ok(store.setting(SETTING).await?.unwrap_or_default())
}

impl Admin {
    /// Plans a restart of every server running a game (those with a job running are left out); the
    /// servers asked, by slug, in order.
    pub async fn restart_all(
        &self,
        start: Timestamp,
        wait: Option<Duration>,
        announce: bool,
        reason: RestartReason,
    ) -> Vec<String> {
        let jobs = self.jobs();
        let ids = control::restart_all(self.backend(), start, wait, announce, reason, &|id| {
            jobs.running(id)
        })
        .await;
        let servers = self.store().servers().await.unwrap_or_default();
        ids.iter()
            .filter_map(|id| {
                servers
                    .iter()
                    .find(|s| s.id == *id)
                    .map(|s| s.settings.slug.clone())
            })
            .collect()
    }

    /// Sets a scheduled "restart all" going once its time is within `LEAD` (five minutes; `hd2sm run` calls this every
    /// few seconds); the servers asked, when one was.
    pub async fn restart_all_tick(
        &self,
        timer: &mut RestartAllTimer,
        tz: &TimeZone,
    ) -> Option<Vec<String>> {
        let settings = match settings(self.store()).await {
            Ok(settings) => settings,
            Err(error) => {
                tracing::error!("reading the restart-all schedules failed: {error}");
                return None;
            }
        };
        let (at, index) = timer.due(&settings.schedules, self.now(), LEAD, tz)?;
        let schedule = &settings.schedules[index];
        let wait = schedule
            .wait_for_empty_minutes
            .map(|minutes| Duration::from_secs(u64::from(minutes) * 60));
        let servers = self
            .restart_all(at, wait, schedule.announce, RestartReason::Scheduled)
            .await;
        self.audit(
            NewAudit::new(self.now(), Actor::System, "servers.restart_all").with(json!({
                "schedule": crate::pages::config::schedule_text(schedule),
                "at": at,
                "servers": servers,
            })),
        )
        .await;
        Some(servers)
    }
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RestartAllBody {
    /// Each server waits for its players up to this many minutes.
    when_empty_minutes: Option<u32>,
}

pub async fn restart_all(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    body: Option<Json<RestartAllBody>>,
) -> ApiResult<Json<Value>> {
    me.require(Permission::ServerControl, On::EveryServer)?;
    let minutes = body.and_then(|Json(body)| body.when_empty_minutes);
    let wait = minutes.map(super::instance::wait_minutes).transpose()?;
    let servers = admin
        .restart_all(admin.now(), wait, true, RestartReason::Requested)
        .await;
    admin
        .audit(
            me.audit(admin.now(), "servers.restart_all")
                .with(json!({ "when_empty_minutes": minutes, "servers": servers })),
        )
        .await;
    Ok(Json(json!({ "servers": servers })))
}

#[derive(Serialize)]
struct ScheduleView {
    index: usize,
    text: String,
    schedule: RestartSchedule,
}

fn view(settings: &RestartAllSettings) -> Value {
    let schedules: Vec<ScheduleView> = settings
        .schedules
        .iter()
        .enumerate()
        .map(|(index, schedule)| ScheduleView {
            index,
            text: crate::pages::config::schedule_text(schedule),
            schedule: schedule.clone(),
        })
        .collect();
    json!({ "schedules": schedules })
}

pub async fn schedules(State(admin): State<Arc<Admin>>, me: CurrentUser) -> ApiResult<Json<Value>> {
    me.require(Permission::InstallSettings, On::Installation)?;
    Ok(Json(view(&settings(admin.store()).await?)))
}

pub async fn add_schedule(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Json(input): Json<ScheduleInput>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    me.require(Permission::InstallSettings, On::Installation)?;
    let mut settings = settings(admin.store()).await?;
    if settings.schedules.len() >= SCHEDULES_MAX {
        return Err(ApiError::conflict(format!(
            "at most {SCHEDULES_MAX} restart-all schedules"
        )));
    }
    let schedule = input.into_schedule()?;
    let detail = serde_json::to_value(&schedule).unwrap_or_default();
    settings.schedules.push(schedule);
    admin.store().set_setting(SETTING, &settings).await?;
    admin
        .audit(
            me.audit(admin.now(), "servers.restart_all_schedule_add")
                .with(detail),
        )
        .await;
    Ok((StatusCode::CREATED, Json(view(&settings))))
}

pub async fn remove_schedule(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path(index): Path<usize>,
) -> ApiResult<Json<Value>> {
    me.require(Permission::InstallSettings, On::Installation)?;
    let mut settings = settings(admin.store()).await?;
    if index >= settings.schedules.len() {
        return Err(ApiError::not_found(format!("no schedule {index}")));
    }
    let removed = settings.schedules.remove(index);
    admin.store().set_setting(SETTING, &settings).await?;
    admin
        .audit(
            me.audit(admin.now(), "servers.restart_all_schedule_remove")
                .with(serde_json::to_value(&removed).unwrap_or_default()),
        )
        .await;
    Ok(Json(view(&settings)))
}
