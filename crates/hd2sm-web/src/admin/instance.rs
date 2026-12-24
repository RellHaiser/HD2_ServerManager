//! A server's instance in the admin API (`docs/02-plan.md` §8.2, Phase 4d), all `server.instance` on the
//! server: what it is built from (the plan), what was built, rebuilding and verifying it.
//!
//! | Method & path | |
//! |---|---|
//! | `GET /admin/api/servers/{slug}/instance` | plan, built instance, conflicts, map warnings, the running or last job, and the base installs and mod versions to choose from |
//! | `PUT …/instance/plan` `{base, mods: ["MOD@VERSION", …]}` | mods in order; takes effect at the next rebuild |
//! | `POST …/instance/rebuild` `{when_empty_minutes?}` → 202 | a job: stops the server if it runs (with `when_empty_minutes`, once nobody is playing, counting down to players still on and stopping at that limit in any case), builds, starts it again |
//! | `POST …/instance/cancel` | calls off a rebuild still waiting for the server to empty |
//! | `POST …/instance/verify` → 202 | a job: re-reads every file against `instance.json` |
//!
//! Starting or restarting the server is refused while a job runs.

use std::sync::Arc;
use std::time::Duration;

use axum::Json;
use axum::extract::{Path, State};
use axum::http::StatusCode;
use hd2sm_core::instance::Conflict;
use hd2sm_core::model::{DesiredState, ServerId};
use hd2sm_core::rbac::Permission;
use hd2sm_core::schedule::PendingRestart;
use hd2sm_store::{ServerRecord, StoreError, UsedMod};
use hd2sm_supervisor::{Command, ServerState};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::Admin;
use super::servers::server_for;
use super::session::{CurrentUser, SignedIn};
use crate::control;
use crate::error::{ApiError, ApiResult};
use crate::instances::{Builder, InstanceError, map_warnings, read_manifest};
use crate::jobs::{Job, JobKind, JobState};

/// How long a rebuild waits for the server to stop.
pub const STOP_WAIT: Duration = Duration::from_secs(120);

#[derive(Debug, Clone, Serialize)]
pub struct UsedModView {
    pub slug: String,
    pub name: String,
    pub version: String,
}

impl From<&UsedMod> for UsedModView {
    fn from(m: &UsedMod) -> Self {
        Self {
            slug: m.slug.clone(),
            name: m.name.clone(),
            version: m.version.clone(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct PlanView {
    pub base: String,
    pub mods: Vec<UsedModView>,
    pub updated_at: Timestamp,
}

#[derive(Debug, Clone, Serialize)]
pub struct BuiltView {
    pub base: String,
    pub mods: Vec<UsedModView>,
    pub files: u64,
    pub linked: u64,
    pub symlinked: u64,
    pub conflicts: u64,
    pub replaced_base: u64,
    pub built_at: Timestamp,
    pub path: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct ModChoice {
    pub slug: String,
    pub name: String,
    /// Newest first.
    pub versions: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct InstanceView {
    pub plan: Option<PlanView>,
    pub built: Option<BuiltView>,
    /// Built, and from what the plan asks for.
    pub up_to_date: bool,
    pub job: Option<Job>,
    /// The folder the server runs from.
    pub game_dir: String,
    /// Profile rotations with maps the game folder's `mpmaplist.txt` does not list.
    pub map_warnings: Vec<String>,
    /// Files more than one mod provides (at most 200).
    pub conflicts: Vec<Conflict>,
    pub base_choices: Vec<String>,
    pub mod_choices: Vec<ModChoice>,
    /// The installation can build instances.
    pub available: bool,
}

pub(crate) async fn instance_server(
    admin: &Admin,
    me: &SignedIn,
    slug: &str,
) -> ApiResult<ServerRecord> {
    server_for(admin, me, slug, Permission::ServerInstance).await
}

/// Everything the Instance tab shows.
pub(crate) async fn view(admin: &Admin, server: &ServerRecord) -> ApiResult<InstanceView> {
    let store = admin.store();
    // Before what the job changes: read after it, a job that ends in between would show as done beside the
    // folder it replaced.
    let job = admin.jobs().get(server.id);
    let plan = store.instance_plan(server.id).await?;
    let built = store.instance(server.id).await?;
    let conflicts = match &built {
        Some(built) => {
            let path = built.path.clone();
            tokio::task::spawn_blocking(move || read_manifest(&path))
                .await
                .ok()
                .and_then(Result::ok)
                .map(|m| m.conflicts.into_iter().take(200).collect())
                .unwrap_or_default()
        }
        None => Vec::new(),
    };
    let mut mod_choices = Vec::new();
    for record in store.mods().await? {
        let versions = store.mod_versions(record.id).await?;
        mod_choices.push(ModChoice {
            slug: record.slug,
            name: record.info.name,
            versions: versions.into_iter().map(|v| v.version).collect(),
        });
    }
    Ok(InstanceView {
        up_to_date: match (&plan, &built) {
            (Some(plan), Some(built)) => built.matches(plan),
            _ => false,
        },
        plan: plan.as_ref().map(|p| PlanView {
            base: p.base_name.clone(),
            mods: p.mods.iter().map(UsedModView::from).collect(),
            updated_at: p.updated_at,
        }),
        built: built.as_ref().map(|b| BuiltView {
            base: b.base_name.clone(),
            mods: b.mods.iter().map(UsedModView::from).collect(),
            files: b.files,
            linked: b.linked,
            symlinked: b.symlinked,
            conflicts: b.conflicts,
            replaced_base: b.replaced_base,
            built_at: b.built_at,
            path: b.path.display().to_string(),
        }),
        job,
        game_dir: server.settings.game_dir.display().to_string(),
        map_warnings: map_warnings(store, server, &server.settings.game_dir).await?,
        conflicts,
        base_choices: store
            .base_installs()
            .await?
            .into_iter()
            .map(|b| b.name)
            .collect(),
        mod_choices,
        available: admin.builder().is_some(),
    })
}

pub async fn show(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path(slug): Path<String>,
) -> ApiResult<Json<InstanceView>> {
    let server = instance_server(&admin, &me, &slug).await?;
    Ok(Json(view(&admin, &server).await?))
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanRequest {
    pub base: String,
    /// "MOD@VERSION" (or "MOD VERSION"), in order.
    #[serde(default)]
    pub mods: Vec<String>,
}

pub async fn set_plan(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path(slug): Path<String>,
    Json(request): Json<PlanRequest>,
) -> ApiResult<Json<InstanceView>> {
    let server = instance_server(&admin, &me, &slug).await?;
    let store = admin.store();
    let base = match store.base_install(request.base.trim().to_owned()).await {
        Ok(base) => base,
        Err(StoreError::NotFound(_)) => {
            return Err(ApiError::bad_request(format!(
                "no base install {:?}",
                request.base
            )));
        }
        Err(error) => return Err(error.into()),
    };
    let mut versions = Vec::new();
    let mut names = Vec::new();
    for item in request
        .mods
        .iter()
        .map(|m| m.trim())
        .filter(|m| !m.is_empty())
    {
        let (mod_slug, version) = item
            .split_once('@')
            .or_else(|| item.split_once(' '))
            .ok_or_else(|| ApiError::bad_request(format!("{item}: write mods as MOD@VERSION")))?;
        let (mod_slug, version) = (mod_slug.trim(), version.trim());
        let record = store
            .mod_by_slug(mod_slug.to_owned())
            .await
            .map_err(|_| ApiError::bad_request(format!("no mod {mod_slug:?}")))?;
        let found = store
            .mod_version(record.id, version.to_owned())
            .await
            .map_err(|_| ApiError::bad_request(format!("{mod_slug} has no version {version:?}")))?;
        versions.push(found.id);
        names.push(format!("{} {}", record.slug, found.version));
    }
    store
        .set_instance_plan(server.id, base.id, versions, admin.now())
        .await?;
    admin
        .audit(
            me.audit(admin.now(), "instance.plan")
                .on(format!("server:{slug}"))
                .with(json!({ "base": base.name, "mods": names })),
        )
        .await;
    Ok(Json(view(&admin, &server).await?))
}

fn builder(admin: &Admin) -> ApiResult<Builder> {
    admin.builder().cloned().ok_or_else(|| {
        ApiError::new(
            StatusCode::SERVICE_UNAVAILABLE,
            "this installation cannot build instances",
        )
    })
}

fn busy(job: &Job) -> ApiError {
    ApiError::conflict(format!(
        "a {} is already running for this server ({})",
        match job.kind {
            JobKind::Rebuild => "rebuild",
            JobKind::Verify => "check",
        },
        job.message
    ))
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct RebuildBody {
    /// Wait for the server to empty, up to this many minutes.
    pub when_empty_minutes: Option<u32>,
}

/// The longest a restart or rebuild may wait for a server to empty.
pub const MAX_WAIT_MINUTES: u32 = 240;

pub fn wait_minutes(minutes: u32) -> ApiResult<Duration> {
    if !(1..=MAX_WAIT_MINUTES).contains(&minutes) {
        return Err(ApiError::bad_request(format!(
            "wait 1–{MAX_WAIT_MINUTES} minutes for the server to empty"
        )));
    }
    Ok(Duration::from_secs(u64::from(minutes) * 60))
}

pub async fn rebuild(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path(slug): Path<String>,
    body: Option<Json<RebuildBody>>,
) -> ApiResult<(StatusCode, Json<Job>)> {
    let server = instance_server(&admin, &me, &slug).await?;
    let builder = builder(&admin)?;
    let plan = admin
        .store()
        .instance_plan(server.id)
        .await?
        .ok_or_else(|| ApiError::bad_request("choose a base install first (the plan above)"))?;
    let wait = body
        .and_then(|Json(body)| body.when_empty_minutes)
        .map(wait_minutes)
        .transpose()?;
    let running = admin
        .backend()
        .snapshot(server.id)
        .await
        .is_some_and(|s| s.state == ServerState::Running);
    let wait = wait.filter(|_| running);
    let mut job = Job::new(
        JobKind::Rebuild,
        if wait.is_some() {
            JobState::Waiting
        } else {
            JobState::Building
        },
        me.user.username.clone(),
        admin.now(),
    );
    if let Some(wait) = wait {
        job.message = waiting_message(admin.now(), wait);
    }
    admin
        .jobs()
        .begin(server.id, job.clone())
        .map_err(|j| busy(&j))?;
    admin
        .audit(
            me.audit(admin.now(), "instance.rebuild")
                .on(format!("server:{slug}"))
                .with(json!({
                    "base": plan.base_name,
                    "mods": plan.mods.iter().map(|m| format!("{} {}", m.slug, m.version)).collect::<Vec<_>>(),
                    "when_empty_minutes": wait.map(|w| w.as_secs() / 60),
                })),
        )
        .await;
    tokio::spawn(run_rebuild(admin.clone(), builder, server, wait));
    Ok((StatusCode::ACCEPTED, Json(job)))
}

/// Starts the job that builds a new server's instance (it is stopped: nothing to stop or start).
pub(crate) fn start_build(admin: &Arc<Admin>, server: ServerRecord, by: String) -> ApiResult<Job> {
    let builder = builder(admin)?;
    let job = Job::new(JobKind::Rebuild, JobState::Building, by, admin.now());
    admin
        .jobs()
        .begin(server.id, job.clone())
        .map_err(|j| busy(&j))?;
    tokio::spawn(run_rebuild(admin.clone(), builder, server, None));
    Ok(job)
}

fn waiting_message(now: Timestamp, wait: Duration) -> String {
    let deadline = jiff::SignedDuration::try_from(wait)
        .ok()
        .and_then(|w| now.checked_add(w).ok())
        .unwrap_or(now);
    format!(
        "waiting for the server to empty (it is stopped by {} at the latest)",
        crate::pages::format::when(deadline)
    )
}

pub async fn cancel(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path(slug): Path<String>,
) -> ApiResult<StatusCode> {
    let server = instance_server(&admin, &me, &slug).await?;
    if !admin.jobs().request_cancel(server.id) {
        return Err(ApiError::conflict(
            "no rebuild of this server is waiting for it to empty",
        ));
    }
    admin
        .audit(
            me.audit(admin.now(), "instance.rebuild_cancelled")
                .on(format!("server:{slug}")),
        )
        .await;
    Ok(StatusCode::ACCEPTED)
}

/// How often a waiting rebuild looks at the players.
const WAIT_TICK: Duration = Duration::from_secs(2);

/// Waits for the server to empty, counting down to players still on; `false` when called off.
async fn wait_for_empty(admin: &Admin, id: ServerId, wait: Duration) -> bool {
    let wait = jiff::SignedDuration::try_from(wait).unwrap_or(jiff::SignedDuration::MAX);
    let mut countdown = PendingRestart::new(admin.now(), Some(wait), true);
    loop {
        if admin.jobs().cancel_requested(id) {
            if countdown.announced() {
                let _ = admin
                    .backend()
                    .send(id, Command::Chat("Restart cancelled.".into()))
                    .await;
            }
            admin.jobs().cancelled(id, admin.now());
            return false;
        }
        let Some(snapshot) = admin
            .backend()
            .snapshot(id)
            .await
            .filter(|s| s.state == ServerState::Running)
        else {
            // Not running a game any more: nobody to wait for.
            return true;
        };
        let tick = countdown.tick(admin.now(), snapshot.player_count());
        if let Some(message) = tick.announce {
            let _ = admin
                .backend()
                .send(id, Command::Chat(message.into()))
                .await;
        }
        if tick.restart {
            return true;
        }
        tokio::time::sleep(WAIT_TICK).await;
    }
}

/// Stop (if running; first waiting for it to empty, when asked), build, start again (if it was meant to
/// run).
async fn run_rebuild(
    admin: Arc<Admin>,
    builder: Builder,
    server: ServerRecord,
    wait: Option<Duration>,
) {
    let id = server.id;
    if let Some(wait) = wait
        && !wait_for_empty(&admin, id, wait).await
    {
        return;
    }
    let restart = server.settings.desired == DesiredState::Running;
    let process = admin
        .backend()
        .snapshot(id)
        .await
        .is_some_and(|s| s.pid.is_some());
    let fail = |message: String| {
        admin
            .jobs()
            .finish(id, false, message, Vec::new(), admin.now());
    };
    if restart || process {
        admin.jobs().step(id, JobState::Stopping);
        if let Err(error) = control::set_desired(admin.backend(), id, DesiredState::Stopped).await {
            return fail(format!("could not stop the server: {}", error.message));
        }
        let deadline = std::time::Instant::now() + STOP_WAIT;
        while admin
            .backend()
            .snapshot(id)
            .await
            .is_some_and(|s| s.pid.is_some())
        {
            if std::time::Instant::now() > deadline {
                if restart {
                    let _ = control::set_desired(admin.backend(), id, DesiredState::Running).await;
                }
                return fail(format!(
                    "the server did not stop within {} s; nothing was rebuilt",
                    STOP_WAIT.as_secs()
                ));
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }
    admin.jobs().step(id, JobState::Building);
    let current = match admin.store().server(id).await {
        Ok(current) => current,
        Err(error) => return fail(error.to_string()),
    };
    let result = builder
        .build(admin.store(), &current, false, |_, _| {})
        .await;
    let (ok, message, details) = match result {
        Ok(report) => {
            let r = &report.record;
            let mut details = vec![format!(
                "{} files: {}; built in {:.0} s",
                r.files,
                hd2sm_core::instance::placement_text(r.files, r.linked, r.symlinked),
                report.seconds
            )];
            if !r.mods.is_empty() {
                details.push(format!(
                    "the mods replace {} of the base; {} from more than one mod",
                    crate::instances::files_phrase(r.replaced_base, false),
                    crate::instances::files_phrase(r.conflicts, true)
                ));
            }
            details.extend(report.notes);
            details.extend(
                report
                    .map_warnings
                    .into_iter()
                    .map(|w| format!("warning: {w}")),
            );
            (true, "rebuilt".to_owned(), details)
        }
        Err(error) => (
            false,
            match error {
                InstanceError::Build(e) => {
                    format!("the build failed, the old folder is in place: {e}")
                }
                other => format!("the build failed, the old folder is in place: {other}"),
            },
            Vec::new(),
        ),
    };
    if restart {
        admin.jobs().step(id, JobState::Starting);
        if let Err(error) = control::set_desired(admin.backend(), id, DesiredState::Running).await {
            return fail(format!(
                "{message}, but the server could not be started: {}",
                error.message
            ));
        }
    }
    let now = admin.now();
    admin
        .audit(
            hd2sm_store::NewAudit::new(
                now,
                hd2sm_core::model::Actor::System,
                if ok {
                    "instance.rebuilt"
                } else {
                    "instance.rebuild_failed"
                },
            )
            .on(format!("server:{}", server.settings.slug))
            .with(json!({ "message": message, "details": details })),
        )
        .await;
    admin.jobs().finish(id, ok, message, details, now);
}

pub async fn verify(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path(slug): Path<String>,
) -> ApiResult<(StatusCode, Json<Job>)> {
    let server = instance_server(&admin, &me, &slug).await?;
    let builder = builder(&admin)?;
    if admin.store().instance(server.id).await?.is_none() {
        return Err(ApiError::bad_request(
            "there is no instance to check yet: rebuild first",
        ));
    }
    let job = Job::new(
        JobKind::Verify,
        JobState::Verifying,
        me.user.username.clone(),
        admin.now(),
    );
    admin
        .jobs()
        .begin(server.id, job.clone())
        .map_err(|j| busy(&j))?;
    admin
        .audit(
            me.audit(admin.now(), "instance.verify")
                .on(format!("server:{slug}")),
        )
        .await;
    tokio::spawn(async move {
        let id = server.id;
        let (ok, message, details) = match builder.verify(admin.store(), &server).await {
            Ok((manifest, drift)) if drift.is_empty() => (
                true,
                format!("all {} files match", manifest.files.len()),
                Vec::new(),
            ),
            Ok((_, drift)) => {
                let mut details = Vec::new();
                for (label, list) in [
                    ("missing", &drift.missing),
                    ("changed", &drift.changed),
                    ("added", &drift.added),
                ] {
                    details.extend(list.iter().take(20).map(|p| format!("{label}: {p}")));
                }
                (
                    false,
                    format!(
                        "{} missing, {} changed, {} added: rebuild to put it right",
                        drift.missing.len(),
                        drift.changed.len(),
                        drift.added.len()
                    ),
                    details,
                )
            }
            Err(error) => (false, error.to_string(), Vec::new()),
        };
        admin.jobs().finish(id, ok, message, details, admin.now());
    });
    Ok((StatusCode::ACCEPTED, Json(job)))
}
