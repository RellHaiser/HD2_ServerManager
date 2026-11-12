//! Each server's public page settings (`docs/02-plan.md` §11, Phase 5a). A server without a row has the
//! defaults: hidden, no description, self-service off.

use hd2sm_core::model::ServerId;
use hd2sm_core::public::PublicSettings;
use jiff::Timestamp;
use rusqlite::{OptionalExtension, params};

use crate::{Store, StoreError, from_json, millis, to_json};

impl Store {
    /// The server's public settings (the defaults if never set).
    pub async fn public_settings(&self, server: ServerId) -> Result<PublicSettings, StoreError> {
        self.run(move |c, _| {
            let data: Option<String> = c
                .query_row(
                    "SELECT data FROM server_public WHERE server_id = ?1",
                    [server.0],
                    |row| row.get(0),
                )
                .optional()?;
            match data {
                Some(data) => from_json(&data),
                None => Ok(PublicSettings::default()),
            }
        })
        .await
    }

    /// Every server's public settings, with the defaults for servers never set.
    pub async fn all_public_settings(&self) -> Result<Vec<(ServerId, PublicSettings)>, StoreError> {
        self.run(|c, _| {
            let mut statement = c.prepare(
                "SELECT s.id, p.data FROM servers s LEFT JOIN server_public p ON p.server_id = s.id
                 ORDER BY s.id",
            )?;
            let mut rows = statement.query([])?;
            let mut out = Vec::new();
            while let Some(row) = rows.next()? {
                let data: Option<String> = row.get(1)?;
                out.push((
                    ServerId(row.get(0)?),
                    match data {
                        Some(data) => from_json(&data)?,
                        None => PublicSettings::default(),
                    },
                ));
            }
            Ok(out)
        })
        .await
    }

    /// Replaces the server's public settings (checked first).
    pub async fn set_public_settings(
        &self,
        server: ServerId,
        settings: PublicSettings,
        now: Timestamp,
    ) -> Result<PublicSettings, StoreError> {
        let settings = settings.checked().map_err(StoreError::Invalid)?;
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
                "INSERT INTO server_public (server_id, data, updated_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT (server_id) DO UPDATE SET data = excluded.data, updated_at = excluded.updated_at",
                params![server.0, to_json(&settings)?, millis(now)],
            )?;
            Ok(settings)
        })
        .await
    }
}
