//! Server instances (`docs/02-plan.md` §8, Phase 4b): which base install a server's own game folder was
//! built from, and when. The full manifest (every file, its source and hash) is `instance.json` beside
//! the game folder; the database keeps the summary, and keeps a base install from being forgotten while
//! instances link to it.

use std::path::PathBuf;

use hd2sm_core::model::ServerId;
use jiff::Timestamp;
use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

use crate::{Store, StoreError, from_json, millis, timestamp, to_json};

/// A built instance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstanceRecord {
    pub server: ServerId,
    pub base_id: i64,
    pub base_name: String,
    /// The instance folder, holding `game` and `instance.json`.
    pub path: PathBuf,
    pub files: u64,
    pub bytes: u64,
    /// Files that are hard links to the base (the rest are copies).
    pub linked: u64,
    pub built_at: Timestamp,
}

/// What a build reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewInstance {
    pub base_id: i64,
    pub path: PathBuf,
    /// The game folder the server runs from now.
    pub game_dir: PathBuf,
    pub files: u64,
    pub bytes: u64,
    pub linked: u64,
}

#[derive(Serialize, Deserialize)]
struct Data {
    files: u64,
    bytes: u64,
    linked: u64,
}

fn load(
    c: &Connection,
    filter: &str,
    param: &dyn rusqlite::ToSql,
) -> Result<Vec<InstanceRecord>, StoreError> {
    let sql = format!(
        "SELECT i.server_id, i.base_id, b.name, i.path, i.data, i.built_at
         FROM instances i JOIN base_installs b ON b.id = i.base_id {filter} ORDER BY i.server_id"
    );
    let mut statement = c.prepare(&sql)?;
    let mut rows = if filter.is_empty() {
        statement.query([])?
    } else {
        statement.query([param])?
    };
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let data: Data = from_json(&row.get::<_, String>(4)?)?;
        out.push(InstanceRecord {
            server: ServerId(row.get(0)?),
            base_id: row.get(1)?,
            base_name: row.get(2)?,
            path: PathBuf::from(row.get::<_, String>(3)?),
            files: data.files,
            bytes: data.bytes,
            linked: data.linked,
            built_at: timestamp(row.get(5)?)?,
        });
    }
    Ok(out)
}

impl Store {
    /// Records a build (replacing the server's previous one) and moves the server to the instance's game
    /// folder, in one transaction.
    pub async fn save_instance(
        &self,
        server: ServerId,
        build: NewInstance,
        now: Timestamp,
    ) -> Result<InstanceRecord, StoreError> {
        self.run(move |c, _| {
            let transaction = c.transaction()?;
            let moved = transaction.execute(
                "UPDATE servers SET game_dir = ?1, updated_at = ?2 WHERE id = ?3",
                params![build.game_dir.to_string_lossy(), millis(now), server.0],
            )?;
            if moved == 0 {
                return Err(StoreError::NotFound(format!("server {}", server.0)));
            }
            transaction.execute(
                "INSERT INTO instances (server_id, base_id, path, data, built_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT (server_id) DO UPDATE SET
                     base_id = excluded.base_id, path = excluded.path, data = excluded.data,
                     built_at = excluded.built_at",
                params![
                    server.0,
                    build.base_id,
                    build.path.to_string_lossy(),
                    to_json(&Data {
                        files: build.files,
                        bytes: build.bytes,
                        linked: build.linked,
                    })?,
                    millis(now)
                ],
            )?;
            transaction.commit()?;
            load(c, "WHERE i.server_id = ?1", &server.0)?
                .pop()
                .ok_or_else(|| StoreError::NotFound(format!("instance of server {}", server.0)))
        })
        .await
    }

    /// The server's instance, if it has one.
    pub async fn instance(&self, server: ServerId) -> Result<Option<InstanceRecord>, StoreError> {
        self.run(move |c, _| Ok(load(c, "WHERE i.server_id = ?1", &server.0)?.pop()))
            .await
    }

    /// Every instance, by server id.
    pub async fn instances(&self) -> Result<Vec<InstanceRecord>, StoreError> {
        self.run(|c, _| load(c, "", &0)).await
    }
}
