//! Maintenance windows (`docs/02-plan.md` §6.3, Phase 6c): each server's in `server_maintenance` (none
//! without a row), the installation's in the settings table. The supervisor gets both together in the
//! server's spec.

use hd2sm_core::model::ServerId;
use hd2sm_core::schedule::Maintenance;
use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension, params};

use crate::{Store, StoreError, from_json, millis, to_json};

/// The settings key of the installation's maintenance.
pub const GLOBAL_MAINTENANCE: &str = "maintenance";

pub(crate) fn load_maintenance(
    c: &Connection,
    server: ServerId,
) -> Result<Maintenance, StoreError> {
    let data: Option<String> = c
        .query_row(
            "SELECT data FROM server_maintenance WHERE server_id = ?1",
            [server.0],
            |row| row.get(0),
        )
        .optional()?;
    data.map_or_else(|| Ok(Maintenance::default()), |data| from_json(&data))
}

pub(crate) fn load_global_maintenance(c: &Connection) -> Result<Maintenance, StoreError> {
    let data: Option<String> = c
        .query_row(
            "SELECT value FROM settings WHERE key = ?1",
            [GLOBAL_MAINTENANCE],
            |row| row.get(0),
        )
        .optional()?;
    data.map_or_else(|| Ok(Maintenance::default()), |data| from_json(&data))
}

impl Store {
    /// The server's own maintenance (without the installation's).
    pub async fn server_maintenance(&self, server: ServerId) -> Result<Maintenance, StoreError> {
        self.run(move |c, _| load_maintenance(c, server)).await
    }

    /// Replaces the server's maintenance (checked first).
    pub async fn set_server_maintenance(
        &self,
        server: ServerId,
        maintenance: Maintenance,
        now: Timestamp,
    ) -> Result<Maintenance, StoreError> {
        maintenance
            .validate()
            .map_err(|e| StoreError::Invalid(e.to_string()))?;
        self.run(move |c, _| {
            let exists: bool = c.query_row(
                "SELECT EXISTS (SELECT 1 FROM servers WHERE id = ?1)",
                [server.0],
                |row| row.get(0),
            )?;
            if !exists {
                return Err(StoreError::NotFound(format!("server {}", server.0)));
            }
            c.execute(
                "INSERT INTO server_maintenance (server_id, data, updated_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT (server_id) DO UPDATE SET data = excluded.data, updated_at = excluded.updated_at",
                params![server.0, to_json(&maintenance)?, millis(now)],
            )?;
            Ok(maintenance)
        })
        .await
    }

    /// The installation's maintenance, which every server has besides its own.
    pub async fn global_maintenance(&self) -> Result<Maintenance, StoreError> {
        self.run(|c, _| load_global_maintenance(c)).await
    }

    /// Replaces the installation's maintenance (checked first).
    pub async fn set_global_maintenance(
        &self,
        maintenance: Maintenance,
    ) -> Result<Maintenance, StoreError> {
        maintenance
            .validate()
            .map_err(|e| StoreError::Invalid(e.to_string()))?;
        self.set_setting(GLOBAL_MAINTENANCE, &maintenance).await?;
        Ok(maintenance)
    }
}
