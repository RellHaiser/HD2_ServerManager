//! Where each server's map rotation stood when it last ran (kept in `settings`, one key per server),
//! and the maps it had trouble on (the `map_trouble` events of the event log).

use std::collections::BTreeMap;

use hd2sm_core::model::ServerId;
use hd2sm_core::rotation::RotationPosition;
use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;

use crate::{Store, StoreError, from_json, millis, timestamp};

/// The settings key of a server's rotation position.
pub(crate) fn key(server: ServerId) -> String {
    format!("rotation.server.{}", server.0)
}

pub(crate) fn load_position(
    c: &Connection,
    server: ServerId,
) -> Result<Option<RotationPosition>, StoreError> {
    c.query_row(
        "SELECT value FROM settings WHERE key = ?1",
        [key(server)],
        |row| row.get::<_, String>(0),
    )
    .optional()?
    .map(|text| from_json(&text))
    .transpose()
}

/// One map's trouble on a server: how often, how, and when last.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MapTrouble {
    pub map: String,
    pub count: u32,
    /// How often each cause came up (`crashed`, `unresponsive`, …).
    pub causes: BTreeMap<String, u32>,
    pub last_at: Timestamp,
    /// How long the map had run the last time, when known.
    pub last_map_seconds: Option<u64>,
}

impl Store {
    pub async fn rotation_position(
        &self,
        server: ServerId,
    ) -> Result<Option<RotationPosition>, StoreError> {
        self.run(move |c, _| load_position(c, server)).await
    }

    pub async fn set_rotation_position(
        &self,
        server: ServerId,
        position: RotationPosition,
    ) -> Result<(), StoreError> {
        self.set_setting(&key(server), &position).await
    }

    /// The maps a server had trouble on since `since`, most often first (then most recent).
    pub async fn map_trouble(
        &self,
        server: ServerId,
        since: Timestamp,
    ) -> Result<Vec<MapTrouble>, StoreError> {
        self.run(move |c, _| {
            let mut statement = c.prepare(
                "SELECT at, data FROM events WHERE server_id = ?1 AND kind = 'map_trouble' AND at >= ?2 \
                 ORDER BY at",
            )?;
            let rows = statement
                .query_map(params![server.0, millis(since)], |row| {
                    Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
                })?
                .collect::<Result<Vec<_>, _>>()?;
            let mut by_map: BTreeMap<String, MapTrouble> = BTreeMap::new();
            for (at, data) in rows {
                let data: serde_json::Value = from_json(&data)?;
                let Some(map) = data["map"].as_str().filter(|m| !m.is_empty()) else {
                    continue;
                };
                let cause = data["cause"].as_str().unwrap_or("unknown").to_owned();
                let at = timestamp(at)?;
                let entry = by_map
                    .entry(map.to_lowercase())
                    .or_insert_with(|| MapTrouble {
                        map: map.to_owned(),
                        count: 0,
                        causes: BTreeMap::new(),
                        last_at: at,
                        last_map_seconds: None,
                    });
                entry.count += 1;
                *entry.causes.entry(cause).or_insert(0) += 1;
                entry.last_at = at;
                entry.last_map_seconds = data["map_seconds"].as_u64();
            }
            let mut list: Vec<MapTrouble> = by_map.into_values().collect();
            list.sort_by(|a, b| b.count.cmp(&a.count).then(b.last_at.cmp(&a.last_at)));
            Ok(list)
        })
        .await
    }
}
