//! Servers' own map lists (`docs/02-plan.md` §8.5): the `mpmaplist.txt` a server's admins edited, which
//! takes the place of the base install's or a mod's in its instance. Servers without a row use those.

use hd2sm_core::model::ServerId;
use jiff::Timestamp;
use rusqlite::{OptionalExtension, params};

use crate::{Store, StoreError, millis, timestamp};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerMapList {
    pub text: String,
    /// SHA-256 of the list it stands in for (the base's or a mod's) when it was saved, to tell when that
    /// one has changed since.
    pub stands_for: Option<String>,
    /// Who saved it.
    pub updated_by: String,
    pub updated_at: Timestamp,
}

impl Store {
    /// The server's own map list, if it has one.
    pub async fn map_list(&self, server: ServerId) -> Result<Option<ServerMapList>, StoreError> {
        self.run(move |c, _| {
            let found: Option<(String, Option<String>, String, i64)> = c
                .query_row(
                    "SELECT text, stands_for, updated_by, updated_at FROM server_map_lists
                     WHERE server_id = ?1",
                    [server.0],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
                )
                .optional()?;
            found
                .map(|(text, stands_for, updated_by, at)| {
                    Ok(ServerMapList {
                        text,
                        stands_for,
                        updated_by,
                        updated_at: timestamp(at)?,
                    })
                })
                .transpose()
        })
        .await
    }

    /// Saves the server's own map list (already checked), or with `None` goes back to the base's or mod's.
    pub async fn set_map_list(
        &self,
        server: ServerId,
        list: Option<ServerMapList>,
    ) -> Result<(), StoreError> {
        self.run(move |c, _| {
            let exists: bool = c.query_row(
                "SELECT EXISTS (SELECT 1 FROM servers WHERE id = ?1)",
                [server.0],
                |row| row.get(0),
            )?;
            if !exists {
                return Err(StoreError::NotFound(format!("server {}", server.0)));
            }
            match list {
                Some(list) => c.execute(
                    "INSERT INTO server_map_lists (server_id, text, stands_for, updated_by, updated_at)
                     VALUES (?1, ?2, ?3, ?4, ?5)
                     ON CONFLICT (server_id) DO UPDATE SET text = excluded.text,
                         stands_for = excluded.stands_for, updated_by = excluded.updated_by,
                         updated_at = excluded.updated_at",
                    params![
                        server.0,
                        list.text,
                        list.stands_for,
                        list.updated_by,
                        millis(list.updated_at)
                    ],
                )?,
                None => c.execute("DELETE FROM server_map_lists WHERE server_id = ?1", [server.0])?,
            };
            Ok(())
        })
        .await
    }

    /// Corrects a built instance's counts after one of its files was replaced.
    pub async fn set_instance_counts(
        &self,
        server: ServerId,
        files: u64,
        bytes: u64,
        linked: u64,
        symlinked: u64,
    ) -> Result<(), StoreError> {
        self.run(move |c, _| {
            c.execute(
                "UPDATE instances SET data = json_set(data, '$.files', ?2, '$.bytes', ?3, '$.linked', ?4,
                     '$.symlinked', ?5)
                 WHERE server_id = ?1",
                params![
                    server.0,
                    i64::try_from(files).unwrap_or(i64::MAX),
                    i64::try_from(bytes).unwrap_or(i64::MAX),
                    i64::try_from(linked).unwrap_or(i64::MAX),
                    i64::try_from(symlinked).unwrap_or(i64::MAX)
                ],
            )?;
            Ok(())
        })
        .await
    }
}
