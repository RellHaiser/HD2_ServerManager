//! The event log: what happened to each server (state changes, crashes, joins, kicks …), kept for the
//! admin UI and trimmed by age.

use hd2sm_core::model::ServerId;
use jiff::Timestamp;
use rusqlite::params;

use crate::{Store, StoreError, millis, timestamp};

pub const EVENT_PAGE_MAX: usize = 1000;

#[derive(Debug, Clone, PartialEq)]
pub struct NewEvent {
    /// `None` for installation-wide events.
    pub server: Option<ServerId>,
    pub at: Timestamp,
    /// Short type name, e.g. `state_changed`.
    pub kind: String,
    pub data: serde_json::Value,
}

#[derive(Debug, Clone, PartialEq)]
pub struct EventRecord {
    pub id: i64,
    pub server: Option<ServerId>,
    pub at: Timestamp,
    pub kind: String,
    pub data: serde_json::Value,
}

/// Newest first; page backwards with `before_id`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct EventQuery {
    pub server: Option<ServerId>,
    pub before_id: Option<i64>,
    /// 0 means 100; at most [`EVENT_PAGE_MAX`].
    pub limit: usize,
}

impl Store {
    /// Appends events in one transaction.
    pub async fn append_events(&self, events: Vec<NewEvent>) -> Result<(), StoreError> {
        if events.is_empty() {
            return Ok(());
        }
        self.run(move |c, _| {
            let transaction = c.transaction()?;
            {
                let mut insert = transaction.prepare(
                    "INSERT INTO events (server_id, at, kind, data) VALUES (?1, ?2, ?3, ?4)",
                )?;
                for event in &events {
                    insert.execute(params![
                        event.server.map(|s| s.0),
                        millis(event.at),
                        event.kind,
                        event.data.to_string()
                    ])?;
                }
            }
            transaction.commit()?;
            Ok(())
        })
        .await
    }

    pub async fn events(&self, query: EventQuery) -> Result<Vec<EventRecord>, StoreError> {
        let limit = match query.limit {
            0 => 100,
            n => n.min(EVENT_PAGE_MAX),
        };
        self.run(move |c, _| {
            let mut statement = c.prepare(
                "SELECT id, server_id, at, kind, data FROM events \
                 WHERE (?1 IS NULL OR server_id = ?1) AND (?2 IS NULL OR id < ?2) \
                 ORDER BY id DESC LIMIT ?3",
            )?;
            let mut rows = statement.query(params![
                query.server.map(|s| s.0),
                query.before_id,
                i64::try_from(limit).unwrap_or(100)
            ])?;
            let mut events = Vec::new();
            while let Some(row) = rows.next()? {
                let data: String = row.get(4)?;
                events.push(EventRecord {
                    id: row.get(0)?,
                    server: row.get::<_, Option<i64>>(1)?.map(ServerId),
                    at: timestamp(row.get(2)?)?,
                    kind: row.get(3)?,
                    data: serde_json::from_str(&data)
                        .map_err(|e| StoreError::Corrupt(e.to_string()))?,
                });
            }
            Ok(events)
        })
        .await
    }

    /// Deletes events older than `cutoff`; returns how many.
    pub async fn purge_events_before(&self, cutoff: Timestamp) -> Result<usize, StoreError> {
        self.run(move |c, _| Ok(c.execute("DELETE FROM events WHERE at < ?1", [millis(cutoff)])?))
            .await
    }
}
