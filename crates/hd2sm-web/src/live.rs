//! Live data for the admin site (`docs/02-plan.md` §5.5, §13): metric series, and the updates the scoped
//! event stream (`GET /admin/api/stream`) sends.
//!
//! `hd2sm run` calls [`Live::record`] every [`SAMPLE_EVERY`] with the host's values and the supervisor's
//! snapshots, and passes supervisor events to [`Live::event`]. Each series (`host`, `server:<id>`) keeps an
//! hour of points for live charts; finished minute and quarter-hour buckets go to the store, which keeps
//! them [`KEEP_MINUTES`] and [`KEEP_QUARTERS`].

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use hd2sm_core::metrics::{Point, Resolution, Series, Values};
use hd2sm_core::model::ServerId;
use hd2sm_store::{MetricRow, Store, StoreError};
use hd2sm_supervisor::{Event, ServerSnapshot};
use jiff::{SignedDuration, Timestamp};
use tokio::sync::broadcast;

pub const SAMPLE_EVERY: Duration = Duration::from_secs(5);
/// Recent points kept in memory per series.
pub const KEEP_RECENT: SignedDuration = SignedDuration::from_hours(1);
pub const KEEP_MINUTES: SignedDuration = SignedDuration::from_hours(7 * 24);
pub const KEEP_QUARTERS: SignedDuration = SignedDuration::from_hours(90 * 24);

/// The host's series.
pub const HOST: &str = "host";

pub fn server_series(id: ServerId) -> String {
    format!("server:{}", id.0)
}

/// What the stream passes on.
#[derive(Debug, Clone)]
pub enum Update {
    /// One sample's points, by series.
    Sample {
        at: Timestamp,
        points: Vec<(String, Values)>,
    },
    /// Something happened on a server (a state change, a join, a kick …).
    Event {
        server: ServerId,
        at: Timestamp,
        kind: String,
    },
}

/// A server's values from its snapshot: `up` (1 or 0), and while up `players`, `max_players`,
/// `rtt_ms`; `cpu` (percent of one core) and `memory_mb` while its process runs.
pub fn server_values(snapshot: &ServerSnapshot) -> Values {
    let mut values = Values::new();
    let up = snapshot.state.is_up();
    values.insert("up".into(), if up { 1.0 } else { 0.0 });
    if up {
        if let Some(status) = &snapshot.status {
            values.insert("players".into(), f64::from(status.num_players));
            values.insert("max_players".into(), f64::from(status.max_players));
        }
        if let Some(rtt) = snapshot.rtt {
            values.insert("rtt_ms".into(), rtt.as_secs_f64() * 1000.0);
        }
    }
    if let Some(cpu) = snapshot.cpu_percent {
        values.insert("cpu".into(), cpu);
    }
    if let Some(process) = &snapshot.process {
        values.insert(
            "memory_mb".into(),
            process.working_set_bytes as f64 / 1024.0 / 1024.0,
        );
    }
    values
}

pub struct Live {
    series: Mutex<HashMap<String, Series>>,
    updates: broadcast::Sender<Arc<Update>>,
}

impl Default for Live {
    fn default() -> Self {
        Self::new()
    }
}

impl Live {
    pub fn new() -> Self {
        Self {
            series: Mutex::new(HashMap::new()),
            updates: broadcast::channel(256).0,
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Arc<Update>> {
        self.updates.subscribe()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Series>> {
        self.series.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Records one sample, stores the rollups it finished and tells the streams.
    pub async fn record(
        &self,
        store: &Store,
        at: Timestamp,
        host: Option<Values>,
        snapshots: &[ServerSnapshot],
    ) -> Result<(), StoreError> {
        let mut points: Vec<(String, Values)> = Vec::new();
        if let Some(host) = host {
            points.push((HOST.to_owned(), host));
        }
        for snapshot in snapshots {
            points.push((server_series(snapshot.id), server_values(snapshot)));
        }
        let rows: Vec<MetricRow> = {
            let mut series = self.lock();
            points
                .iter()
                .flat_map(|(name, values)| {
                    series
                        .entry(name.clone())
                        .or_insert_with(|| Series::new(KEEP_RECENT))
                        .push(Point {
                            at,
                            values: values.clone(),
                        })
                        .into_iter()
                        .map(|rollup| MetricRow {
                            series: name.clone(),
                            rollup,
                        })
                })
                .collect()
        };
        let _ = self.updates.send(Arc::new(Update::Sample { at, points }));
        store.append_metrics(rows).await
    }

    pub fn event(&self, event: &Event) {
        let _ = self.updates.send(Arc::new(Update::Event {
            server: event.server,
            at: event.at,
            kind: event.kind.name().to_owned(),
        }));
    }

    /// A series' points from `since` on.
    pub fn recent(&self, series: &str, since: Timestamp) -> Vec<Point> {
        self.lock()
            .get(series)
            .map(|s| s.since(since))
            .unwrap_or_default()
    }

    pub fn latest(&self, series: &str) -> Option<Values> {
        self.lock()
            .get(series)
            .and_then(|s| s.latest().map(|p| p.values.clone()))
    }

    /// Stores the buckets being filled (on shutdown).
    pub async fn flush(&self, store: &Store) -> Result<(), StoreError> {
        let rows: Vec<MetricRow> = self
            .lock()
            .iter_mut()
            .flat_map(|(name, series)| {
                series.flush().into_iter().map(|rollup| MetricRow {
                    series: name.clone(),
                    rollup,
                })
            })
            .collect();
        store.append_metrics(rows).await
    }
}

/// Deletes rollups past their keeping time (by default [`KEEP_MINUTES`] and [`KEEP_QUARTERS`]; the
/// retention settings say).
pub async fn purge(
    store: &Store,
    now: Timestamp,
    keep_minutes: SignedDuration,
    keep_quarters: SignedDuration,
) -> Result<usize, StoreError> {
    let mut deleted = 0;
    for (resolution, keep) in [
        (Resolution::Minute, keep_minutes),
        (Resolution::QuarterHour, keep_quarters),
    ] {
        if let Ok(before) = now.checked_sub(keep) {
            deleted += store.purge_metrics(resolution, before).await?;
        }
    }
    Ok(deleted)
}
