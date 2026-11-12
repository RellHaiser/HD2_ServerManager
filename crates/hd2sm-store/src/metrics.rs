//! Metric rollups (`docs/02-plan.md` §5.5): one row per series (`host`, `server:<id>`), resolution and
//! bucket, with each value's average and maximum. Minute rows are kept 7 days and quarter-hour rows 90
//! days by default; the caller purges.

use std::collections::BTreeMap;

use hd2sm_core::metrics::{Resolution, Rollup, Stat};
use jiff::Timestamp;
use rusqlite::params;

use crate::{Store, StoreError, enum_text, from_json, millis, timestamp, to_json};

/// At most this many rows per query.
pub const METRIC_ROWS_MAX: usize = 20_000;

/// A stored rollup of one series.
#[derive(Debug, Clone, PartialEq)]
pub struct MetricRow {
    pub series: String,
    pub rollup: Rollup,
}

impl Store {
    /// Stores rollups; a bucket stored again replaces the earlier row.
    pub async fn append_metrics(&self, rows: Vec<MetricRow>) -> Result<(), StoreError> {
        if rows.is_empty() {
            return Ok(());
        }
        self.run(move |c, _| {
            let transaction = c.transaction()?;
            {
                let mut insert = transaction.prepare(
                    "INSERT OR REPLACE INTO metrics (resolution, series, at, data) VALUES (?1, ?2, ?3, ?4)",
                )?;
                for row in &rows {
                    insert.execute(params![
                        enum_text(&row.rollup.resolution)?,
                        row.series,
                        millis(row.rollup.start),
                        to_json(&row.rollup.values)?,
                    ])?;
                }
            }
            transaction.commit()?;
            Ok(())
        })
        .await
    }

    /// A series' rollups from `from` (inclusive) to `to` (exclusive), oldest first.
    pub async fn metrics(
        &self,
        resolution: Resolution,
        series: String,
        from: Timestamp,
        to: Timestamp,
    ) -> Result<Vec<Rollup>, StoreError> {
        self.run(move |c, _| {
            let mut statement = c.prepare(
                "SELECT at, data FROM metrics WHERE resolution = ?1 AND series = ?2 AND at >= ?3 AND at < ?4
                 ORDER BY at LIMIT ?5",
            )?;
            let limit = i64::try_from(METRIC_ROWS_MAX).unwrap_or(i64::MAX);
            let rows = statement.query_map(
                params![enum_text(&resolution)?, series, millis(from), millis(to), limit],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?)),
            )?;
            let mut rollups = Vec::new();
            for row in rows {
                let (at, data) = row?;
                let values: BTreeMap<String, Stat> = from_json(&data)?;
                rollups.push(Rollup {
                    resolution,
                    start: timestamp(at)?,
                    values,
                });
            }
            Ok(rollups)
        })
        .await
    }

    /// Deletes rollups of a resolution older than `before`.
    pub async fn purge_metrics(
        &self,
        resolution: Resolution,
        before: Timestamp,
    ) -> Result<usize, StoreError> {
        self.run(move |c, _| {
            Ok(c.execute(
                "DELETE FROM metrics WHERE resolution = ?1 AND at < ?2",
                params![enum_text(&resolution)?, millis(before)],
            )?)
        })
        .await
    }
}
