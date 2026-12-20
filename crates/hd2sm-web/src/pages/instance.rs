//! A server's Instance tab (`server.instance`): what its game folder is built from, what was built, the
//! files more than one mod provides, rotation maps the map list lacks, and the rebuild and check jobs.
//! Changes go through the JSON API (`admin::instance`). While a job runs, its box asks for itself every
//! 2 s and reloads the page when the job ends.

use std::sync::Arc;

use askama::Template;
use axum::extract::{Path, Query, State};
use axum::http::HeaderValue;
use axum::response::Response;
use serde::Deserialize;

use super::format::when;
use super::{PageMeta, Viewer, error_page, render};
use crate::admin::Admin;
use crate::admin::instance::{InstanceView, UsedModView, instance_server, view};
use crate::jobs::{Job, JobKind, JobState};

pub(crate) struct JobRow {
    pub title: &'static str,
    pub message: String,
    pub details: Vec<String>,
    pub by: String,
    pub started: String,
    pub finished: String,
    pub running: bool,
    pub failed: bool,
    /// Waiting for the server to empty: it can be called off.
    pub waiting: bool,
}

fn job_row(job: Job) -> JobRow {
    JobRow {
        title: match job.kind {
            JobKind::Rebuild => "Rebuild",
            JobKind::Verify => "Check",
        },
        message: job.message,
        details: job.details,
        by: job.by,
        started: when(job.started_at),
        finished: job.finished_at.map(when).unwrap_or_default(),
        running: job.state.running(),
        failed: job.state == JobState::Failed,
        waiting: job.state == JobState::Waiting,
    }
}

pub(crate) struct BuiltRow {
    pub from: String,
    pub files: u64,
    /// "589 hard links", "3 hard links, 586 symbolic links".
    pub placed: String,
    pub conflicts: u64,
    pub replaced_base: u64,
    pub when: String,
    pub path: String,
}

fn mods_text(mods: &[UsedModView]) -> String {
    mods.iter()
        .map(|m| format!("{} {}", m.name, m.version))
        .collect::<Vec<_>>()
        .join(" + ")
}

#[derive(Template)]
#[template(path = "instance.html")]
struct InstancePage {
    page: PageMeta,
    slug: String,
    name: String,
    tabs: super::Tabs,
    available: bool,
    plan: String,
    plan_base: String,
    plan_lines: String,
    built: Option<BuiltRow>,
    up_to_date: bool,
    job: Option<JobRow>,
    game_dir: String,
    map_warnings: Vec<String>,
    conflicts: Vec<(String, String, String)>,
    more_conflicts: u64,
    base_choices: Vec<String>,
    mod_choices: Vec<(String, String, String)>,
}

#[derive(Template)]
#[template(path = "f_instance_job.html")]
struct JobFragment {
    slug: String,
    job: Option<JobRow>,
}

pub(crate) async fn instance_page(
    State(admin): State<Arc<Admin>>,
    me: Viewer,
    Path(slug): Path<String>,
) -> Response {
    let server = match instance_server(&admin, &me, &slug).await {
        Ok(server) => server,
        Err(error) => return error_page(Some(&me), error),
    };
    let v: InstanceView = match view(&admin, &server).await {
        Ok(v) => v,
        Err(error) => return error_page(Some(&me), error),
    };
    let shown = v.conflicts.len() as u64;
    render(&InstancePage {
        page: PageMeta::signed_in(&me, &server.settings.name, "/admin/"),
        slug: server.settings.slug.clone(),
        name: server.settings.name.clone(),
        tabs: super::Tabs::of(&me, server.id),
        available: v.available,
        plan: match &v.plan {
            Some(p) if p.mods.is_empty() => format!("{}, no mods", p.base),
            Some(p) => format!("{} + {}", p.base, mods_text(&p.mods)),
            None => String::new(),
        },
        plan_base: v.plan.as_ref().map(|p| p.base.clone()).unwrap_or_default(),
        plan_lines: v
            .plan
            .as_ref()
            .map(|p| {
                p.mods
                    .iter()
                    .map(|m| format!("{}@{}", m.slug, m.version))
                    .collect::<Vec<_>>()
                    .join("\n")
            })
            .unwrap_or_default(),
        built: v.built.as_ref().map(|b| BuiltRow {
            from: if b.mods.is_empty() {
                format!("{}, no mods", b.base)
            } else {
                format!("{} + {}", b.base, mods_text(&b.mods))
            },
            files: b.files,
            placed: hd2sm_core::instance::placement_text(b.files, b.linked, b.symlinked),
            conflicts: b.conflicts,
            replaced_base: b.replaced_base,
            when: when(b.built_at),
            path: b.path.clone(),
        }),
        up_to_date: v.up_to_date,
        job: v.job.map(job_row),
        game_dir: v.game_dir,
        map_warnings: v.map_warnings,
        more_conflicts: v
            .built
            .as_ref()
            .map(|b| b.conflicts.saturating_sub(shown))
            .unwrap_or(0),
        conflicts: v
            .conflicts
            .into_iter()
            .map(|c| {
                let overridden: Vec<String> =
                    c.overridden.iter().map(ToString::to_string).collect();
                (c.path, c.winner.to_string(), overridden.join(", "))
            })
            .collect(),
        base_choices: v.base_choices,
        mod_choices: v
            .mod_choices
            .into_iter()
            .map(|m| (m.slug, m.name, m.versions.join(", ")))
            .collect(),
    })
}

#[derive(Debug, Deserialize)]
pub(crate) struct Poll {
    #[serde(default)]
    poll: bool,
}

/// The job box. When it was polled and the job has ended, the page reloads to show the result.
pub(crate) async fn job_fragment(
    State(admin): State<Arc<Admin>>,
    me: Viewer,
    Path(slug): Path<String>,
    Query(poll): Query<Poll>,
) -> Response {
    let server = match instance_server(&admin, &me, &slug).await {
        Ok(server) => server,
        Err(error) => return error_page(Some(&me), error),
    };
    let job = admin.jobs().get(server.id);
    let ended = job.as_ref().is_some_and(|j| !j.state.running());
    let mut response = render(&JobFragment {
        slug: server.settings.slug.clone(),
        job: job.map(job_row),
    });
    if poll.poll && ended {
        response
            .headers_mut()
            .insert("HX-Refresh", HeaderValue::from_static("true"));
    }
    response
}
