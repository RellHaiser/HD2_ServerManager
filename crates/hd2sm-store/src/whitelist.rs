//! Each server's whitelist (`docs/02-plan.md` §4.2, §7): entries stored whole as JSON, enforced when the
//! server's active profile allows only whitelisted players (`hd2sm-core::access`).

use hd2sm_core::access::{WhitelistDraft, WhitelistEntry};
use hd2sm_core::model::{Actor, ServerId};
use jiff::Timestamp;
use rusqlite::{Connection, params};

use crate::{Store, StoreError, from_json, millis, to_json};

/// Most entries a server's whitelist may hold.
pub const WHITELIST_MAX: usize = 1000;

/// A server's entries, oldest first.
pub(crate) fn load_whitelist(
    c: &Connection,
    server: ServerId,
) -> Result<Vec<WhitelistEntry>, StoreError> {
    let mut statement =
        c.prepare("SELECT id, data FROM whitelist WHERE server_id = ?1 ORDER BY id")?;
    let mut rows = statement.query([server.0])?;
    let mut entries = Vec::new();
    while let Some(row) = rows.next()? {
        let mut entry: WhitelistEntry = from_json(&row.get::<_, String>(1)?)?;
        entry.id = row.get(0)?;
        entries.push(entry);
    }
    Ok(entries)
}

impl Store {
    pub async fn whitelist(&self, server: ServerId) -> Result<Vec<WhitelistEntry>, StoreError> {
        self.run(move |c, _| load_whitelist(c, server)).await
    }

    /// Validates the draft and adds it to the server's whitelist.
    pub async fn add_whitelist_entry(
        &self,
        server: ServerId,
        draft: WhitelistDraft,
        added_by: Actor,
        now: Timestamp,
    ) -> Result<WhitelistEntry, StoreError> {
        let mut entry = draft
            .into_entry(0, added_by, now)
            .map_err(|e| StoreError::Invalid(e.to_string()))?;
        self.run(move |c, _| {
            let transaction = c.transaction()?;
            let count: i64 = transaction.query_row(
                "SELECT COUNT(*) FROM whitelist WHERE server_id = ?1",
                [server.0],
                |row| row.get(0),
            )?;
            if usize::try_from(count).unwrap_or(usize::MAX) >= WHITELIST_MAX {
                return Err(StoreError::Conflict(format!(
                    "a whitelist holds at most {WHITELIST_MAX} entries"
                )));
            }
            transaction.execute(
                "INSERT INTO whitelist (server_id, data, added_at) VALUES (?1, '{}', ?2)",
                params![server.0, millis(now)],
            )?;
            entry.id = transaction.last_insert_rowid();
            transaction.execute(
                "UPDATE whitelist SET data = ?1 WHERE id = ?2",
                params![to_json(&entry)?, entry.id],
            )?;
            transaction.commit()?;
            Ok(entry)
        })
        .await
    }

    /// Removes an entry of the server's whitelist and returns it.
    pub async fn remove_whitelist_entry(
        &self,
        server: ServerId,
        id: i64,
    ) -> Result<WhitelistEntry, StoreError> {
        self.run(move |c, _| {
            let entry = load_whitelist(c, server)?
                .into_iter()
                .find(|e| e.id == id)
                .ok_or_else(|| StoreError::NotFound(format!("whitelist entry {id}")))?;
            c.execute(
                "DELETE FROM whitelist WHERE id = ?1 AND server_id = ?2",
                params![id, server.0],
            )?;
            Ok(entry)
        })
        .await
    }
}
