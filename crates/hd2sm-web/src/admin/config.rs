//! Server configuration (`docs/02-plan.md` §6.2, §13): profiles, the map catalogue, the display name and
//! appeal hint, announcements, restart schedules and the watchdog. Everything here needs `server.config`
//! on the server; a server the user may not see answers 404.
//!
//! - Profiles are checked with `hd2sm-core::rules` (errors refuse the save, warnings come back with it)
//!   and against the server's `mpmaplist.txt` when it has one. Saving or activating the profile a running
//!   server uses tells which changes were typed in live and which wait for a restart.
//! - Game passwords are never shown: a profile says only whether it has them. In a request, an absent or
//!   empty password keeps the current one, a value replaces it, and `remove_password` /
//!   `remove_admin_pass` clears it.
//! - The port, exe and game folder stay with the CLI until instances (Phase 4): the web never takes a
//!   path or an exe.
//!
//! | Method & path | |
//! |---|---|
//! | `GET/POST /admin/api/servers/{slug}/profiles` | list, create |
//! | `GET/PUT/DELETE …/profiles/{id}` · `POST …/profiles/{id}/activate` · `…/duplicate` `{name}` | |
//! | `GET …/maps` | the map catalogue from `mpmaplist.txt`, by style |
//! | `GET …/settings` · `PATCH /admin/api/servers/{slug}` `{name, appeal_hint}` | |
//! | `PUT …/announcements` · `PUT …/watchdog` · `POST …/schedules` · `DELETE …/schedules/{index}` | |

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use hd2sm_core::config::{AnnounceMode, Announcements, CpuRunaway, CrashLoopLimit, WatchPolicy};
use hd2sm_core::console::SessionName;
use hd2sm_core::diff::diff_profiles;
use hd2sm_core::maplist::{MapCatalog, parse_mpmaplist};
use hd2sm_core::model::{Profile, ProfileField, ProfileId, Style};
use hd2sm_core::rbac::Permission;
use hd2sm_core::rules::{Issue, Severity, check_profile};
use hd2sm_core::schedule::{RestartSchedule, ScheduleRule, Weekdays};
use hd2sm_core::text::decode_cp1252;
use hd2sm_store::{ProfileRecord, ServerRecord, StoreError};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::Admin;
use super::servers::server_for;
use super::session::{CurrentUser, SignedIn};
use crate::error::{ApiError, ApiResult};

/// At most this many restart schedules per server.
pub const SCHEDULES_MAX: usize = 10;
/// At most this many announcement messages per server.
pub const MESSAGES_MAX: usize = 50;
/// Longest announcement message (it is split into 43-character lines in game).
pub const MESSAGE_MAX: usize = 300;

pub(crate) async fn configurable(
    admin: &Admin,
    me: &SignedIn,
    slug: &str,
) -> ApiResult<ServerRecord> {
    server_for(admin, me, slug, Permission::ServerConfig).await
}

fn target(server: &ServerRecord) -> String {
    format!("server:{}", server.settings.slug)
}

/// `max_clients` → "max clients".
pub fn field_name(field: ProfileField) -> String {
    serde_json::to_value(field)
        .ok()
        .and_then(|v| v.as_str().map(|s| s.replace('_', " ")))
        .unwrap_or_default()
}

/// A server's profile, or 404 if it belongs to another server.
async fn profile_of(admin: &Admin, server: &ServerRecord, id: i64) -> ApiResult<ProfileRecord> {
    let no_profile = || ApiError::not_found(format!("no profile {id}"));
    match admin.store().profile(ProfileId(id)).await {
        Ok(record) if record.server == server.id => Ok(record),
        Ok(_) | Err(StoreError::NotFound(_)) => Err(no_profile()),
        Err(error) => Err(error.into()),
    }
}

/// A profile as the API shows it: the passwords replaced by whether they are set.
pub fn profile_view(record: &ProfileRecord, active: Option<ProfileId>) -> Value {
    let mut value = serde_json::to_value(&record.profile).unwrap_or_default();
    if let Some(fields) = value.as_object_mut() {
        fields.remove("password");
        fields.remove("admin_pass");
        fields.insert("id".into(), record.id.0.into());
        fields.insert("active".into(), (Some(record.id) == active).into());
        fields.insert(
            "has_password".into(),
            record.profile.password.is_some().into(),
        );
        fields.insert(
            "has_admin_pass".into(),
            record.profile.admin_pass.is_some().into(),
        );
    }
    value
}

/// The profile a request describes: its fields replace those of `base` (see the module docs for
/// passwords).
pub fn merge_profile(base: &Profile, body: Value) -> ApiResult<Profile> {
    let Value::Object(mut changes) = body else {
        return Err(ApiError::bad_request("expected a JSON object"));
    };
    let mut merged = match serde_json::to_value(base) {
        Ok(Value::Object(fields)) => fields,
        _ => return Err(ApiError::internal("the profile could not be read")),
    };
    for (flag, key) in [
        ("remove_password", "password"),
        ("remove_admin_pass", "admin_pass"),
    ] {
        let remove = changes
            .remove(flag)
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        match changes.remove(key) {
            Some(Value::String(value)) if !value.is_empty() => {
                merged.insert(key.into(), Value::String(value));
            }
            _ if remove => {
                merged.insert(key.into(), Value::Null);
            }
            _ => {}
        }
    }
    for key in ["id", "active", "has_password", "has_admin_pass"] {
        changes.remove(key);
    }
    // The profile form sends clan mode as flat fields; API clients may send `clan` itself.
    let tag = changes.remove("clan_tag");
    let side = changes.remove("clan_side");
    let grace = changes.remove("clan_grace_seconds");
    if let Some(enabled) = changes.remove("clan_enabled") {
        let clan = if enabled.as_bool() == Some(true) {
            let mut clan = serde_json::Map::new();
            clan.insert(
                "tag".into(),
                tag.unwrap_or_else(|| Value::String(String::new())),
            );
            clan.insert(
                "side".into(),
                side.unwrap_or_else(|| Value::String("axis".into())),
            );
            if let Some(grace) = grace {
                clan.insert("grace_seconds".into(), grace);
            }
            Value::Object(clan)
        } else {
            Value::Null
        };
        changes.insert("clan".into(), clan);
    }
    merged.extend(changes);
    serde_json::from_value(Value::Object(merged))
        .map_err(|e| ApiError::bad_request(format!("invalid profile: {e}")))
}

/// The server's map catalogue, if its game folder has an `mpmaplist.txt`.
pub(crate) async fn catalog(server: &ServerRecord) -> Option<MapCatalog> {
    let path = server.settings.game_dir.join("mpmaplist.txt");
    tokio::task::spawn_blocking(move || std::fs::read(path).ok())
        .await
        .ok()
        .flatten()
        .map(|bytes| parse_mpmaplist(&decode_cp1252(&bytes)))
        .filter(|catalog| catalog.total_maps() > 0)
}

#[derive(Debug, Clone, Serialize)]
pub struct IssueView {
    pub field: String,
    pub severity: Severity,
    pub message: String,
}

/// The profile's problems; errors refuse the save.
pub(crate) fn check(profile: &Profile, catalog: Option<&MapCatalog>) -> ApiResult<Vec<IssueView>> {
    let mut issues = check_profile(profile);
    if let Some(catalog) = catalog {
        for map in catalog.missing(profile.style, &profile.rotation) {
            issues.push(Issue {
                field: ProfileField::Rotation,
                severity: Severity::Warning,
                message: format!(
                    "{} is not listed for {} in mpmaplist.txt",
                    map.as_str(),
                    profile.style.display_name()
                ),
            });
        }
    }
    let errors: Vec<String> = issues
        .iter()
        .filter(|i| i.severity == Severity::Error)
        .map(|i| format!("{}: {}", field_name(i.field), i.message))
        .collect();
    if !errors.is_empty() {
        return Err(
            ApiError::bad_request(format!("not saved: {}", errors.join("; ")))
                .with_code("invalid_profile"),
        );
    }
    Ok(issues
        .into_iter()
        .map(|i| IssueView {
            field: field_name(i.field),
            severity: i.severity,
            message: i.message,
        })
        .collect())
}

/// What a change to the profile a server uses does to it.
#[derive(Debug, Clone, Serialize)]
pub struct Effect {
    /// Typed into the running server now.
    pub live: Vec<String>,
    /// Waiting for a restart.
    pub restart: Vec<String>,
    pub note: String,
}

async fn effect(admin: &Admin, server: &ServerRecord, old: &Profile, new: &Profile) -> Effect {
    let up = admin
        .backend()
        .snapshot(server.id)
        .await
        .is_some_and(|s| s.state.is_up());
    if !up {
        return Effect {
            live: Vec::new(),
            restart: Vec::new(),
            note: "The server is not running: it uses this at its next start.".into(),
        };
    }
    let diff = diff_profiles(old, new);
    let mut live: Vec<String> = Vec::new();
    for (field, _) in &diff.hot {
        let name = field_name(*field);
        if !live.contains(&name) {
            live.push(name);
        }
    }
    let restart: Vec<String> = diff
        .restart_required
        .iter()
        .map(|f| field_name(*f))
        .collect();
    let note = match (live.is_empty(), restart.is_empty()) {
        (true, true) => "Nothing the game sees changed.".into(),
        (false, true) => format!("Applied to the running server: {}.", live.join(", ")),
        (true, false) => format!("Restart the server to apply: {}.", restart.join(", ")),
        (false, false) => format!(
            "Applied now: {}. Restart the server to apply: {}.",
            live.join(", "),
            restart.join(", ")
        ),
    };
    Effect {
        live,
        restart,
        note,
    }
}

/// Every field that differs, by name (for the audit log; no values, so no passwords).
fn changed_fields(old: &Profile, new: &Profile) -> Vec<String> {
    let diff = diff_profiles(old, new);
    let mut fields: Vec<String> = diff
        .hot
        .iter()
        .map(|(f, _)| *f)
        .chain(diff.restart_required.iter().copied())
        .chain(diff.manager_only.iter().copied())
        .map(field_name)
        .collect();
    fields.dedup();
    fields
}

pub async fn profiles(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path(slug): Path<String>,
) -> ApiResult<Json<Vec<Value>>> {
    let server = configurable(&admin, &me, &slug).await?;
    let records = admin.store().profiles(server.id).await?;
    Ok(Json(
        records
            .iter()
            .map(|r| profile_view(r, server.active_profile))
            .collect(),
    ))
}

pub async fn profile(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path((slug, id)): Path<(String, i64)>,
) -> ApiResult<Json<Value>> {
    let server = configurable(&admin, &me, &slug).await?;
    let record = profile_of(&admin, &server, id).await?;
    Ok(Json(profile_view(&record, server.active_profile)))
}

/// The defaults a new profile starts from (the editor shows the same).
pub(crate) fn new_profile(server: &ServerRecord) -> Profile {
    let session = SessionName::new(server.settings.name.clone())
        .or_else(|_| SessionName::new("hd2sm server"))
        .unwrap_or_else(|_| unreachable!("a fixed valid session name"));
    Profile::new("New profile", session, Style::Objectives, Vec::new())
}

pub async fn create_profile(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path(slug): Path<String>,
    Json(body): Json<Value>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let server = configurable(&admin, &me, &slug).await?;
    let profile = merge_profile(&new_profile(&server), body)?;
    let issues = check(&profile, catalog(&server).await.as_ref())?;
    let record = admin.store().create_profile(server.id, profile).await?;
    let server = admin.store().server(server.id).await?;
    admin
        .audit(
            me.audit(admin.now(), "profile.create")
                .on(target(&server))
                .with(json!({ "profile": record.profile.name })),
        )
        .await;
    changed(&admin).await?;
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "id": record.id.0,
            "profile": profile_view(&record, server.active_profile),
            "issues": issues,
        })),
    ))
}

pub async fn update_profile(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path((slug, id)): Path<(String, i64)>,
    Json(body): Json<Value>,
) -> ApiResult<Json<Value>> {
    let server = configurable(&admin, &me, &slug).await?;
    let old = profile_of(&admin, &server, id).await?;
    let profile = merge_profile(&old.profile, body)?;
    let issues = check(&profile, catalog(&server).await.as_ref())?;
    let record = admin.store().update_profile(old.id, profile).await?;
    let active = server.active_profile == Some(record.id);
    let effect = if active {
        Some(effect(&admin, &server, &old.profile, &record.profile).await)
    } else {
        None
    };
    admin
        .audit(
            me.audit(admin.now(), "profile.update")
                .on(target(&server))
                .with(json!({
                    "profile": record.profile.name,
                    "changed": changed_fields(&old.profile, &record.profile),
                })),
        )
        .await;
    changed(&admin).await?;
    Ok(Json(json!({
        "id": record.id.0,
        "profile": profile_view(&record, server.active_profile),
        "issues": issues,
        "effect": effect,
    })))
}

pub async fn activate_profile(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path((slug, id)): Path<(String, i64)>,
) -> ApiResult<Json<Value>> {
    let server = configurable(&admin, &me, &slug).await?;
    let record = profile_of(&admin, &server, id).await?;
    check(&record.profile, catalog(&server).await.as_ref())?;
    let previous = match server.active_profile {
        Some(previous) => Some(admin.store().profile(previous).await?.profile),
        None => None,
    };
    admin
        .store()
        .set_active_profile(server.id, record.id)
        .await?;
    let effect = match &previous {
        Some(old) => Some(effect(&admin, &server, old, &record.profile).await),
        None => None,
    };
    admin
        .audit(
            me.audit(admin.now(), "profile.activate")
                .on(target(&server))
                .with(json!({ "profile": record.profile.name })),
        )
        .await;
    changed(&admin).await?;
    Ok(Json(json!({ "id": record.id.0, "effect": effect })))
}

#[derive(Deserialize)]
pub struct DuplicateBody {
    #[serde(default)]
    name: Option<String>,
}

pub async fn duplicate_profile(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path((slug, id)): Path<(String, i64)>,
    Json(body): Json<DuplicateBody>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let server = configurable(&admin, &me, &slug).await?;
    let source = profile_of(&admin, &server, id).await?;
    let mut copy = source.profile.clone();
    copy.name = body
        .name
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| format!("{} (copy)", source.profile.name));
    let record = admin.store().create_profile(server.id, copy).await?;
    admin
        .audit(
            me.audit(admin.now(), "profile.duplicate")
                .on(target(&server))
                .with(json!({ "from": source.profile.name, "profile": record.profile.name })),
        )
        .await;
    Ok((
        StatusCode::CREATED,
        Json(json!({ "id": record.id.0, "profile": profile_view(&record, server.active_profile) })),
    ))
}

pub async fn delete_profile(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path((slug, id)): Path<(String, i64)>,
) -> ApiResult<StatusCode> {
    let server = configurable(&admin, &me, &slug).await?;
    let record = profile_of(&admin, &server, id).await?;
    admin.store().delete_profile(record.id).await?;
    admin
        .audit(
            me.audit(admin.now(), "profile.delete")
                .on(target(&server))
                .with(json!({ "profile": record.profile.name })),
        )
        .await;
    Ok(StatusCode::NO_CONTENT)
}

/// The map catalogue by style keyword (empty without an `mpmaplist.txt`).
pub async fn maps(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path(slug): Path<String>,
) -> ApiResult<Json<Value>> {
    let server = configurable(&admin, &me, &slug).await?;
    let catalog = catalog(&server).await;
    let styles: BTreeMap<&str, Vec<String>> = Style::ALL
        .iter()
        .map(|style| {
            let names = catalog
                .as_ref()
                .map(|c| c.maps(*style).iter().map(|m| m.name.clone()).collect())
                .unwrap_or_default();
            (style.keyword(), names)
        })
        .collect();
    Ok(Json(
        json!({ "found": catalog.is_some(), "styles": styles }),
    ))
}

pub async fn settings(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path(slug): Path<String>,
) -> ApiResult<Json<Value>> {
    let server = configurable(&admin, &me, &slug).await?;
    let s = &server.settings;
    Ok(Json(json!({
        "name": s.name,
        "appeal_hint": s.appeal_hint,
        "announcements": s.announcements,
        "schedules": s.schedules,
        "policy": s.policy,
    })))
}

/// Saves new settings and has the supervisor pick them up.
async fn save(
    admin: &Admin,
    me: &SignedIn,
    server: ServerRecord,
    action: &str,
    detail: Value,
) -> ApiResult<Json<Value>> {
    let record = admin
        .store()
        .update_server(server.id, server.settings)
        .await?;
    admin
        .audit(
            me.audit(admin.now(), action)
                .on(target(&record))
                .with(detail),
        )
        .await;
    changed(admin).await?;
    Ok(Json(json!({ "saved": true })))
}

async fn changed(admin: &Admin) -> ApiResult<()> {
    admin
        .backend()
        .servers_changed()
        .await
        .map_err(ApiError::internal)
}

#[derive(Deserialize)]
pub struct ServerPatch {
    name: Option<String>,
    /// Only while the server is stopped.
    port: Option<u16>,
    /// Shown after the ban reason in game; empty removes it.
    appeal_hint: Option<String>,
}

pub async fn update_server(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path(slug): Path<String>,
    Json(patch): Json<ServerPatch>,
) -> ApiResult<Json<Value>> {
    let mut server = configurable(&admin, &me, &slug).await?;
    if let Some(name) = patch.name {
        server.settings.name = name.trim().to_owned();
    }
    if let Some(port) = patch.port {
        let port = hd2sm_core::model::GamePort::new(port)
            .map_err(|e| ApiError::bad_request(e.to_string()))?;
        if port != server.settings.port {
            let running = admin
                .backend()
                .snapshot(server.id)
                .await
                .is_some_and(|s| s.pid.is_some());
            if running || server.settings.desired == hd2sm_core::model::DesiredState::Running {
                return Err(ApiError::conflict(
                    "the port changes only while the server is stopped: stop it first",
                ));
            }
            crate::lifecycle::check_host_ports(port).map_err(super::lifecycle::api_error)?;
            server.settings.port = port;
        }
    }
    if let Some(hint) = patch.appeal_hint {
        let hint = hint.trim();
        if hint.chars().count() > 43 {
            return Err(ApiError::bad_request(
                "the appeal hint is at most 43 characters (one line in game)",
            ));
        }
        server.settings.appeal_hint = (!hint.is_empty()).then(|| hint.to_owned());
    }
    let detail = json!({
        "name": server.settings.name,
        "port": server.settings.port.get(),
        "appeal_hint": server.settings.appeal_hint,
    });
    save(&admin, &me, server, "server.update", detail).await
}

#[derive(Deserialize)]
pub struct AnnouncementsInput {
    mode: AnnounceMode,
    interval_seconds: u64,
    #[serde(default)]
    messages: Vec<String>,
    #[serde(default)]
    skip_when_empty: bool,
    /// Said to each player once in the game; empty or left out for none.
    #[serde(default)]
    welcome: String,
}

/// Refuses placeholders a text may not use (a typo would show in game as written).
fn check_placeholders(text: &str, allowed: &[&str], what: &str) -> ApiResult<()> {
    let unknown = hd2sm_core::placeholders::unknown(text, allowed);
    if unknown.is_empty() {
        return Ok(());
    }
    let known: Vec<String> = allowed.iter().map(|p| format!("{{{p}}}")).collect();
    Err(ApiError::bad_request(format!(
        "{what} uses {}: the placeholders are {}",
        unknown.join(", "),
        known.join(", ")
    )))
}

pub async fn set_announcements(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path(slug): Path<String>,
    Json(input): Json<AnnouncementsInput>,
) -> ApiResult<Json<Value>> {
    let mut server = configurable(&admin, &me, &slug).await?;
    if !(30..=86_400).contains(&input.interval_seconds) {
        return Err(ApiError::bad_request(
            "the interval is between 30 seconds and a day",
        ));
    }
    let messages: Vec<String> = input
        .messages
        .iter()
        .map(|m| m.trim().to_owned())
        .filter(|m| !m.is_empty())
        .collect();
    if messages.len() > MESSAGES_MAX {
        return Err(ApiError::bad_request(format!(
            "at most {MESSAGES_MAX} messages"
        )));
    }
    if let Some(long) = messages.iter().find(|m| m.chars().count() > MESSAGE_MAX) {
        return Err(ApiError::bad_request(format!(
            "messages are at most {MESSAGE_MAX} characters: {:?}…",
            long.chars().take(20).collect::<String>()
        )));
    }
    for message in &messages {
        check_placeholders(
            message,
            &hd2sm_core::placeholders::ANNOUNCEMENT_PLACEHOLDERS,
            "a message",
        )?;
    }
    let welcome = input.welcome.trim().to_owned();
    if welcome.chars().count() > MESSAGE_MAX {
        return Err(ApiError::bad_request(format!(
            "the welcome message is at most {MESSAGE_MAX} characters"
        )));
    }
    check_placeholders(
        &welcome,
        &hd2sm_core::placeholders::WELCOME_PLACEHOLDERS,
        "the welcome message",
    )?;
    server.settings.announcements = Announcements {
        mode: input.mode,
        interval: Duration::from_secs(input.interval_seconds),
        messages,
        skip_when_empty: input.skip_when_empty,
        welcome,
    };
    let detail = serde_json::to_value(&server.settings.announcements).unwrap_or_default();
    save(&admin, &me, server, "server.announcements", detail).await
}

#[derive(Deserialize)]
pub struct WatchdogInput {
    #[serde(default)]
    watchdog: bool,
    start_attempts: u32,
    start_timeout_seconds: u64,
    unresponsive_after_seconds: u64,
    hang_restart_after_seconds: Option<u64>,
    cpu_runaway_percent: Option<f64>,
    cpu_runaway_seconds: Option<u64>,
    window_hang_after_seconds: Option<u64>,
    crash_loop_crashes: u32,
    crash_loop_within_seconds: u64,
    stop_grace_seconds: u64,
}

fn within<T: PartialOrd + std::fmt::Display>(
    name: &str,
    value: T,
    low: T,
    high: T,
) -> ApiResult<T> {
    if value < low || value > high {
        Err(ApiError::bad_request(format!(
            "{name} must be between {low} and {high}"
        )))
    } else {
        Ok(value)
    }
}

pub async fn set_watchdog(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path(slug): Path<String>,
    Json(input): Json<WatchdogInput>,
) -> ApiResult<Json<Value>> {
    let mut server = configurable(&admin, &me, &slug).await?;
    let secs = Duration::from_secs;
    let policy = &mut server.settings.policy;
    *policy = WatchPolicy {
        watchdog: input.watchdog,
        start_attempts: within("start attempts", input.start_attempts, 1, 10)?,
        start_timeout: secs(within(
            "the start timeout",
            input.start_timeout_seconds,
            10,
            600,
        )?),
        unresponsive_after: secs(within(
            "unresponsive after",
            input.unresponsive_after_seconds,
            10,
            600,
        )?),
        hang_restart_after: input
            .hang_restart_after_seconds
            .map(|s| within("restart when unresponsive for", s, 10, 3600).map(secs))
            .transpose()?,
        cpu_runaway: match (input.cpu_runaway_percent, input.cpu_runaway_seconds) {
            (Some(percent), Some(seconds)) => Some(CpuRunaway {
                percent: within("the CPU limit", percent, 10.0, 100.0)?,
                lasting: secs(within("the CPU limit's duration", seconds, 10, 600)?),
            }),
            (None, None) => None,
            _ => {
                return Err(ApiError::bad_request(
                    "the CPU limit needs both a percentage and a duration, or neither",
                ));
            }
        },
        window_hang_after: input
            .window_hang_after_seconds
            .map(|s| within("restart when the window hangs for", s, 10, 600).map(secs))
            .transpose()?,
        crash_loop: CrashLoopLimit {
            crashes: within("crashes", input.crash_loop_crashes, 2, 20)?,
            within: secs(within(
                "the crash window",
                input.crash_loop_within_seconds,
                60,
                86_400,
            )?),
        },
        stop_grace: secs(within("the stop grace", input.stop_grace_seconds, 1, 120)?),
        ..policy.clone()
    };
    let detail = serde_json::to_value(&server.settings.policy).unwrap_or_default();
    save(&admin, &me, server, "server.watchdog", detail).await
}

#[derive(Deserialize)]
pub struct ScheduleInput {
    /// `every` or `daily`.
    kind: String,
    hours: Option<u16>,
    /// `HH:MM`, the host's local time.
    at: Option<String>,
    #[serde(default)]
    days: Vec<String>,
    wait_for_empty_minutes: Option<u32>,
    #[serde(default)]
    announce: bool,
}

impl ScheduleInput {
    /// The schedule, checked.
    pub fn into_schedule(self) -> ApiResult<RestartSchedule> {
        let input = self;
        let rule = match input.kind.as_str() {
            "every" => ScheduleRule::Every {
                hours: within("the interval in hours", input.hours.unwrap_or(0), 1, 168)?,
            },
            "daily" => {
                let at = input.at.unwrap_or_default();
                ScheduleRule::Daily {
                    at: at.trim().parse().map_err(|_| {
                        ApiError::bad_request(format!("{at:?} is not a time (HH:MM)"))
                    })?,
                    days: Weekdays::try_from(input.days).map_err(ApiError::bad_request)?,
                }
            }
            other => {
                return Err(ApiError::bad_request(format!(
                    "unknown schedule kind {other:?}: every or daily"
                )));
            }
        };
        let schedule = RestartSchedule {
            rule,
            wait_for_empty_minutes: input
                .wait_for_empty_minutes
                .map(|m| within("waiting for the server to empty", m, 1, 240))
                .transpose()?,
            announce: input.announce,
        };
        schedule.validate().map_err(ApiError::bad_request)?;
        Ok(schedule)
    }
}

pub async fn add_schedule(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path(slug): Path<String>,
    Json(input): Json<ScheduleInput>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    let mut server = configurable(&admin, &me, &slug).await?;
    if server.settings.schedules.len() >= SCHEDULES_MAX {
        return Err(ApiError::conflict(format!(
            "a server has at most {SCHEDULES_MAX} restart schedules"
        )));
    }
    let schedule = input.into_schedule()?;
    let detail = serde_json::to_value(&schedule).unwrap_or_default();
    server.settings.schedules.push(schedule);
    let reply = save(&admin, &me, server, "server.schedule_add", detail).await?;
    Ok((StatusCode::CREATED, reply))
}

pub async fn remove_schedule(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path((slug, index)): Path<(String, usize)>,
) -> ApiResult<Json<Value>> {
    let mut server = configurable(&admin, &me, &slug).await?;
    if index >= server.settings.schedules.len() {
        return Err(ApiError::not_found(format!("no schedule {index}")));
    }
    let removed = server.settings.schedules.remove(index);
    let detail = serde_json::to_value(&removed).unwrap_or_default();
    save(&admin, &me, server, "server.schedule_remove", detail).await
}

#[cfg(test)]
mod tests {
    use hd2sm_core::console::{MapName, Password};

    use super::*;

    fn base() -> Profile {
        let mut profile = Profile::new(
            "Main",
            SessionName::new("Test").unwrap(),
            Style::Objectives,
            vec![MapName::new("Alps3").unwrap()],
        );
        profile.password = Some(Password::new("secret1").unwrap());
        profile
    }

    #[test]
    fn passwords_are_kept_replaced_or_removed() {
        let kept = merge_profile(&base(), json!({ "max_clients": 12, "password": "" })).unwrap();
        assert_eq!(kept.max_clients, 12);
        assert_eq!(kept.password, base().password);
        let replaced = merge_profile(&base(), json!({ "password": "other1" })).unwrap();
        assert_eq!(replaced.password.unwrap().as_str(), "other1");
        let removed = merge_profile(&base(), json!({ "remove_password": true })).unwrap();
        assert_eq!(removed.password, None);
        let view = profile_view(
            &ProfileRecord {
                id: ProfileId(1),
                server: hd2sm_core::model::ServerId(1),
                profile: base(),
                created_at: jiff::Timestamp::UNIX_EPOCH,
                updated_at: jiff::Timestamp::UNIX_EPOCH,
            },
            Some(ProfileId(1)),
        );
        assert!(view.get("password").is_none());
        assert_eq!(view["has_password"], true);
        assert_eq!(view["active"], true);
        assert!(!view.to_string().contains("secret1"));
        assert!(merge_profile(&base(), json!({ "session_name": "x\" quit" })).is_err());
        assert!(merge_profile(&base(), json!([])).is_err());
    }

    #[test]
    fn skip_cdkey_check_round_trips_through_the_form() {
        assert!(!base().skip_cdkey_check);
        let on = merge_profile(&base(), json!({ "skip_cdkey_check": true })).unwrap();
        assert!(on.skip_cdkey_check);
        // A later edit that leaves the box out keeps the stored value; the form always sends the flag.
        let off = merge_profile(&on, json!({ "skip_cdkey_check": false })).unwrap();
        assert!(!off.skip_cdkey_check);
        let kept = merge_profile(&on, json!({ "max_clients": 10 })).unwrap();
        assert!(kept.skip_cdkey_check);
    }

    #[test]
    fn lan_relay_round_trips_through_the_form() {
        assert!(!base().lan_relay);
        let on = merge_profile(&base(), json!({ "lan_relay": true })).unwrap();
        assert!(on.lan_relay);
        let off = merge_profile(&on, json!({ "lan_relay": false })).unwrap();
        assert!(!off.lan_relay);
        let kept = merge_profile(&on, json!({ "max_clients": 10 })).unwrap();
        assert!(kept.lan_relay);
    }

    #[test]
    fn errors_refuse_and_warnings_come_back() {
        let mut empty = base();
        empty.rotation.clear();
        let error = check(&empty, None).unwrap_err();
        assert_eq!(error.code, Some("invalid_profile"));
        assert!(error.message.contains("rotation"), "{}", error.message);
        let catalog = parse_mpmaplist(
            r#"<GAMESTYLE type="HD2Multiplayer"><MAP name="Alps3" dir="x"/></GAMESTYLE>"#,
        );
        let mut unknown = base();
        unknown.rotation.push(MapName::new("Nowhere").unwrap());
        let issues = check(&unknown, Some(&catalog)).unwrap();
        assert!(issues.iter().any(|i| i.message.contains("Nowhere")));
    }
}
