//! Live data and host checks: the scoped event stream, metric history, and `doctor`.
//!
//! - **Stream** (`GET /admin/api/stream`, server-sent events): `metrics` events with each sample's points
//!   for the series the user may see (`server.metrics` on a server; the host's needs it on every server),
//!   `event` events when something happens on a server they may read the logs of (times in Unix seconds),
//!   and `signed_out` when the session ends. The session and the user's roles are checked again at every
//!   sample, so a sign-out, a disabled account or a role change applies within seconds.
//! - **History** (`…/metrics?range=1h|24h|7d|90d`): the last hour from memory at 5 s, a day at 1 min, a
//!   week or 90 days at 15 min; as columns (`times` in Unix seconds, then one array per value, `null`
//!   where a point lacks it), with the bucket maxima beside the averages.

use std::collections::{BTreeMap, BTreeSet};
use std::convert::Infallible;
use std::sync::Arc;

use axum::Json;
use axum::extract::{Path, Query, State};
use axum::response::sse::{self, KeepAlive, Sse};
use futures_util::Stream;
use hd2sm_core::metrics::Resolution;
use hd2sm_core::model::ServerId;
use hd2sm_core::rbac::{self, On, Permission};
use hd2sm_store::UserRecord;
use hd2sm_store::users::Hash;
use jiff::SignedDuration;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::broadcast::{Receiver, error::RecvError};

use super::Admin;
use super::servers::server_for;
use super::session::{self, CurrentUser};
use crate::error::{ApiError, ApiResult};
use crate::live::{HOST, Update, server_series};

fn series_server(name: &str) -> Option<ServerId> {
    name.strip_prefix("server:")
        .and_then(|id| id.parse().ok())
        .map(ServerId)
}

/// The update as this user may see it, if at all.
fn scoped(update: &Update, user: &UserRecord) -> Option<sse::Event> {
    let can = |permission, on| rbac::is_allowed(&user.assignments, permission, on);
    match update {
        Update::Sample { at, points } => {
            let series: serde_json::Map<String, Value> = points
                .iter()
                .filter(|(name, _)| match series_server(name) {
                    Some(id) => can(Permission::ServerMetrics, On::Server(id)),
                    None => can(Permission::ServerMetrics, On::EveryServer),
                })
                .map(|(name, values)| (name.clone(), json!(values)))
                .collect();
            if series.is_empty() {
                return None;
            }
            sse::Event::default()
                .event("metrics")
                .json_data(json!({ "at": at.as_second(), "series": series }))
                .ok()
        }
        Update::Event { server, at, kind } => can(Permission::ServerLogs, On::Server(*server))
            .then(|| {
                sse::Event::default()
                    .event("event")
                    .json_data(json!({ "server": server.0, "at": at.as_second(), "kind": kind }))
                    .ok()
            })
            .flatten(),
    }
}

struct Listener {
    admin: Arc<Admin>,
    session: Hash,
    updates: Receiver<Arc<Update>>,
    user: UserRecord,
    ended: bool,
}

pub async fn stream(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
) -> Sse<impl Stream<Item = Result<sse::Event, Infallible>>> {
    let listener = Listener {
        updates: admin.live().subscribe(),
        admin,
        session: me.0.session.id_hash,
        user: me.0.user,
        ended: false,
    };
    let events = futures_util::stream::unfold(listener, |mut listener| async move {
        if listener.ended {
            return None;
        }
        loop {
            let update = match listener.updates.recv().await {
                Ok(update) => update,
                Err(RecvError::Lagged(_)) => continue,
                Err(RecvError::Closed) => return None,
            };
            if matches!(*update, Update::Sample { .. }) {
                match session::still_signed_in(&listener.admin, listener.session).await {
                    Ok(Some(user)) => listener.user = user,
                    _ => {
                        listener.ended = true;
                        let bye = sse::Event::default().event("signed_out").data("{}");
                        return Some((Ok(bye), listener));
                    }
                }
            }
            if let Some(event) = scoped(&update, &listener.user) {
                return Some((Ok(event), listener));
            }
        }
    });
    Sse::new(events).keep_alive(KeepAlive::default())
}

#[derive(Deserialize)]
pub struct RangeQuery {
    range: Option<String>,
}

/// The history of a series over `range`, as columns.
async fn history(admin: &Admin, series: String, range: Option<&str>) -> ApiResult<Value> {
    let range = range.unwrap_or("1h");
    let (span, resolution) = match range {
        "1h" => (SignedDuration::from_hours(1), None),
        "24h" => (SignedDuration::from_hours(24), Some(Resolution::Minute)),
        "7d" => (
            SignedDuration::from_hours(7 * 24),
            Some(Resolution::QuarterHour),
        ),
        "90d" => (
            SignedDuration::from_hours(90 * 24),
            Some(Resolution::QuarterHour),
        ),
        other => {
            return Err(ApiError::bad_request(format!(
                "unknown range {other:?}: 1h, 24h, 7d or 90d"
            )));
        }
    };
    let now = admin.now();
    let from = now.checked_sub(span).map_err(ApiError::internal)?;
    let rows: Vec<Row> = match resolution {
        None => admin
            .live()
            .recent(&series, from)
            .into_iter()
            .map(|p| Row {
                at: p.at.as_second(),
                avg: p.values,
                max: None,
            })
            .collect(),
        Some(resolution) => {
            let until = now
                .checked_add(SignedDuration::from_secs(1))
                .map_err(ApiError::internal)?;
            admin
                .store()
                .metrics(resolution, series.clone(), from, until)
                .await?
                .into_iter()
                .map(|r| Row {
                    at: r.start.as_second(),
                    avg: r.values.iter().map(|(k, s)| (k.clone(), s.avg)).collect(),
                    max: Some(r.values.iter().map(|(k, s)| (k.clone(), s.max)).collect()),
                })
                .collect()
        }
    };
    let keys: BTreeSet<&String> = rows.iter().flat_map(|row| row.avg.keys()).collect();
    Ok(json!({
        "series": series,
        "range": range,
        "step_seconds": resolution.map_or(5, Resolution::seconds),
        "times": rows.iter().map(|row| row.at).collect::<Vec<i64>>(),
        "values": columns(&rows, &keys, |row| Some(&row.avg)),
        "max": if resolution.is_some() {
            columns(&rows, &keys, |row| row.max.as_ref())
        } else {
            Value::Null
        },
    }))
}

/// One point of a history: its time (Unix seconds), averages, and maxima (for rollups).
struct Row {
    at: i64,
    avg: BTreeMap<String, f64>,
    max: Option<BTreeMap<String, f64>>,
}

/// `{name: [value or null per row]}` for each key.
fn columns(
    rows: &[Row],
    keys: &BTreeSet<&String>,
    pick: fn(&Row) -> Option<&BTreeMap<String, f64>>,
) -> Value {
    Value::Object(
        keys.iter()
            .map(|key| {
                let column: Vec<Option<f64>> = rows
                    .iter()
                    .map(|row| pick(row).and_then(|m| m.get(*key).copied()))
                    .collect();
                ((*key).clone(), json!(column))
            })
            .collect(),
    )
}

pub async fn server_metrics(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Path(slug): Path<String>,
    Query(query): Query<RangeQuery>,
) -> ApiResult<Json<Value>> {
    let server = server_for(&admin, &me, &slug, Permission::ServerMetrics).await?;
    let series = server_series(server.id);
    Ok(Json(history(&admin, series, query.range.as_deref()).await?))
}

pub async fn host_metrics(
    State(admin): State<Arc<Admin>>,
    me: CurrentUser,
    Query(query): Query<RangeQuery>,
) -> ApiResult<Json<Value>> {
    me.require(Permission::ServerMetrics, On::EveryServer)?;
    Ok(Json(
        history(&admin, HOST.to_owned(), query.range.as_deref()).await?,
    ))
}

pub async fn doctor(State(admin): State<Arc<Admin>>, me: CurrentUser) -> ApiResult<Json<Value>> {
    me.require(Permission::InstallSettings, On::Installation)?;
    let checks = match admin.doctor() {
        Some(doctor) => doctor.run().await,
        None => Vec::new(),
    };
    Ok(Json(json!({ "checks": checks })))
}
