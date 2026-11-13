//! The ban list (`docs/02-plan.md` §7). A ban is stored whole as JSON, with the columns that queries
//! filter on (scope, times, searchable text) kept beside it. Bans are revoked, not deleted; old ended bans
//! are purged by a retention setting.

use hd2sm_core::bans::{Ban, BanDraft, BanScope, BanStatus};
use hd2sm_core::model::{Actor, BanId, ServerId};
use jiff::Timestamp;
use rusqlite::{Connection, Row, params};

use crate::{Store, StoreError, from_json, millis, timestamp, to_json};

pub const BAN_PAGE_MAX: usize = 1000;

/// A stored ban with how often it has fired.
#[derive(Debug, Clone, PartialEq)]
pub struct BanRecord {
    pub ban: Ban,
    pub hits: u32,
    pub last_hit: Option<(Timestamp, ServerId)>,
}

/// Newest first.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BanQuery {
    pub status: Option<BanStatus>,
    pub scope: Option<BanScope>,
    /// Matched against the name, IP and reason, ignoring case.
    pub search: Option<String>,
    /// Only timed bans ending by then, soonest first ("expiring soon" with the active status).
    pub ends_by: Option<Timestamp>,
    /// 0 means 100; at most [`BAN_PAGE_MAX`].
    pub limit: usize,
}

const BAN_COLUMNS: &str = "id, data, hits, last_hit_at, last_hit_server";

fn ban_from_row(row: &Row<'_>) -> Result<BanRecord, StoreError> {
    let mut ban: Ban = from_json(&row.get::<_, String>(1)?)?;
    ban.id = BanId(row.get(0)?);
    let last_hit = match (row.get::<_, Option<i64>>(3)?, row.get::<_, Option<i64>>(4)?) {
        (Some(at), Some(server)) => Some((timestamp(at)?, ServerId(server))),
        _ => None,
    };
    Ok(BanRecord {
        ban,
        hits: u32::try_from(row.get::<_, i64>(2)?).unwrap_or(u32::MAX),
        last_hit,
    })
}

fn scope_server(scope: BanScope) -> Option<i64> {
    match scope {
        BanScope::Global => None,
        BanScope::Server(id) => Some(id.0),
    }
}

/// Writes a ban's JSON and its query columns.
fn write_ban(c: &Connection, ban: &Ban) -> Result<(), StoreError> {
    let changed = c.execute(
        "UPDATE bans SET server_id = ?1, data = ?2, reason = ?3, name_value = ?4, ip_value = ?5, \
         expiry_noted = CASE WHEN expires_at IS ?6 THEN expiry_noted ELSE NULL END, \
         expires_at = ?6, revoked_at = ?7 WHERE id = ?8",
        params![
            scope_server(ban.scope),
            to_json(ban)?,
            ban.reason,
            ban.name.as_ref().map(|n| n.value().to_owned()),
            ban.ip.map(|ip| ip.to_string()),
            ban.expires_at.map(millis),
            ban.revoked.as_ref().map(|r| millis(r.at)),
            ban.id.0
        ],
    )?;
    if changed == 0 {
        return Err(StoreError::NotFound(format!("ban {}", ban.id.0)));
    }
    Ok(())
}

/// `%text%` for LIKE, with the wildcards in `text` taken literally.
fn like_pattern(text: &str) -> String {
    let escaped = text
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_");
    format!("%{escaped}%")
}

impl Store {
    /// Bans in force at `now`, and the kicks all stored bans have caused.
    pub async fn ban_totals(&self, now: Timestamp) -> Result<(u64, u64), StoreError> {
        self.run(move |c, _| {
            let (active, hits): (i64, i64) = c.query_row(
                "SELECT
                     COUNT(*) FILTER (WHERE revoked_at IS NULL AND (expires_at IS NULL OR expires_at > ?1)),
                     IFNULL(SUM(hits), 0)
                 FROM bans",
                [millis(now)],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            Ok((
                u64::try_from(active).unwrap_or(0),
                u64::try_from(hits).unwrap_or(0),
            ))
        })
        .await
    }

    /// Validates the draft and stores it as a new ban.
    pub async fn create_ban(
        &self,
        draft: BanDraft,
        created_by: Actor,
        now: Timestamp,
    ) -> Result<Ban, StoreError> {
        let mut ban = draft.into_ban(BanId(0), created_by, now)?;
        self.run(move |c, _| {
            let transaction = c.transaction()?;
            transaction.execute(
                "INSERT INTO bans (server_id, data, reason, created_at) VALUES (?1, '{}', '', ?2)",
                params![scope_server(ban.scope), millis(ban.created_at)],
            )?;
            ban.id = BanId(transaction.last_insert_rowid());
            write_ban(&transaction, &ban)?;
            transaction.commit()?;
            Ok(ban)
        })
        .await
    }

    pub async fn ban(&self, id: BanId) -> Result<BanRecord, StoreError> {
        self.run(move |c, _| {
            let sql = format!("SELECT {BAN_COLUMNS} FROM bans WHERE id = ?1");
            let mut statement = c.prepare(&sql)?;
            let mut rows = statement.query([id.0])?;
            match rows.next()? {
                Some(row) => ban_from_row(row),
                None => Err(StoreError::NotFound(format!("ban {}", id.0))),
            }
        })
        .await
    }

    /// Saves a ban changed with `set_expiry` or `revoke`.
    pub async fn save_ban(&self, ban: Ban) -> Result<(), StoreError> {
        self.run(move |c, _| write_ban(c, &ban)).await
    }

    pub async fn bans(
        &self,
        query: BanQuery,
        now: Timestamp,
    ) -> Result<Vec<BanRecord>, StoreError> {
        let limit = match query.limit {
            0 => 100,
            n => n.min(BAN_PAGE_MAX),
        };
        let status = query.status.map(|s| match s {
            BanStatus::Active => "active",
            BanStatus::Expired => "expired",
            BanStatus::Revoked => "revoked",
        });
        let (scope_kind, scope_server) = match query.scope {
            None => (0, None),
            Some(BanScope::Global) => (1, None),
            Some(BanScope::Server(id)) => (2, Some(id.0)),
        };
        let search = query
            .search
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(like_pattern);
        self.run(move |c, _| {
            let sql = format!(
                "SELECT {BAN_COLUMNS} FROM bans WHERE \
                 (?1 IS NULL \
                   OR (?1 = 'active' AND revoked_at IS NULL AND (expires_at IS NULL OR expires_at > ?2)) \
                   OR (?1 = 'expired' AND revoked_at IS NULL AND expires_at <= ?2) \
                   OR (?1 = 'revoked' AND revoked_at IS NOT NULL)) \
                 AND (?3 = 0 OR (?3 = 1 AND server_id IS NULL) OR (?3 = 2 AND server_id = ?4)) \
                 AND (?5 IS NULL OR name_value LIKE ?5 ESCAPE '\\' OR ip_value LIKE ?5 ESCAPE '\\' \
                      OR reason LIKE ?5 ESCAPE '\\') \
                 AND (?7 IS NULL OR (expires_at IS NOT NULL AND expires_at <= ?7)) \
                 ORDER BY CASE WHEN ?7 IS NULL THEN 0 ELSE expires_at END, id DESC LIMIT ?6"
            );
            let mut statement = c.prepare(&sql)?;
            let mut rows = statement.query(params![
                status,
                millis(now),
                scope_kind,
                scope_server,
                search,
                i64::try_from(limit).unwrap_or(100),
                query.ends_by.map(millis)
            ])?;
            let mut bans = Vec::new();
            while let Some(row) = rows.next()? {
                bans.push(ban_from_row(row)?);
            }
            Ok(bans)
        })
        .await
    }

    /// Every ban in force at `now` (global and per server), for the supervisor's matcher.
    pub async fn bans_in_force(&self, now: Timestamp) -> Result<Vec<Ban>, StoreError> {
        self.run(move |c, _| {
            let sql = format!(
                "SELECT {BAN_COLUMNS} FROM bans \
                 WHERE revoked_at IS NULL AND (expires_at IS NULL OR expires_at > ?1) ORDER BY id"
            );
            let mut statement = c.prepare(&sql)?;
            let mut rows = statement.query([millis(now)])?;
            let mut bans = Vec::new();
            while let Some(row) = rows.next()? {
                bans.push(ban_from_row(row)?.ban);
            }
            Ok(bans)
        })
        .await
    }

    /// Timed bans that have ended by `now` and were not noted yet: marks them noted and returns them
    /// (each one once, for its `ban_expired` event). Extending a ban clears the mark.
    pub async fn note_expired_bans(&self, now: Timestamp) -> Result<Vec<Ban>, StoreError> {
        self.run(move |c, _| {
            let transaction = c.transaction()?;
            let mut bans = Vec::new();
            {
                let sql = format!(
                    "SELECT {BAN_COLUMNS} FROM bans WHERE revoked_at IS NULL AND expires_at <= ?1 \
                     AND expiry_noted IS NULL ORDER BY expires_at, id"
                );
                let mut statement = transaction.prepare(&sql)?;
                let mut rows = statement.query([millis(now)])?;
                while let Some(row) = rows.next()? {
                    bans.push(ban_from_row(row)?.ban);
                }
                let mut mark =
                    transaction.prepare("UPDATE bans SET expiry_noted = ?1 WHERE id = ?2")?;
                for ban in &bans {
                    mark.execute(params![millis(now), ban.id.0])?;
                }
            }
            transaction.commit()?;
            Ok(bans)
        })
        .await
    }

    /// The reasons given most often (imported ones left out), most used first.
    pub async fn ban_reasons(&self, limit: usize) -> Result<Vec<String>, StoreError> {
        self.run(move |c, _| {
            let mut statement = c.prepare(
                "SELECT reason FROM bans WHERE reason NOT LIKE 'Imported%' \
                 GROUP BY reason ORDER BY COUNT(*) DESC, MAX(id) DESC LIMIT ?1",
            )?;
            let reasons = statement
                .query_map([i64::try_from(limit).unwrap_or(20)], |row| row.get(0))?
                .collect::<Result<Vec<String>, _>>()?;
            Ok(reasons)
        })
        .await
    }

    pub async fn record_ban_hit(
        &self,
        id: BanId,
        server: ServerId,
        at: Timestamp,
    ) -> Result<(), StoreError> {
        self.run(move |c, _| {
            let changed = c.execute(
                "UPDATE bans SET hits = hits + 1, last_hit_at = ?1, last_hit_server = ?2 WHERE id = ?3",
                params![millis(at), server.0, id.0],
            )?;
            if changed == 0 {
                return Err(StoreError::NotFound(format!("ban {}", id.0)));
            }
            Ok(())
        })
        .await
    }

    /// Deletes bans that ended (expired or were revoked) before `cutoff`; returns how many.
    pub async fn purge_bans_ended_before(&self, cutoff: Timestamp) -> Result<usize, StoreError> {
        self.run(move |c, _| {
            Ok(c.execute(
                "DELETE FROM bans WHERE revoked_at < ?1 \
                 OR (revoked_at IS NULL AND expires_at < ?1)",
                [millis(cutoff)],
            )?)
        })
        .await
    }
}

#[cfg(test)]
mod tests {
    use super::like_pattern;

    #[test]
    fn like_patterns_escape_wildcards() {
        assert_eq!(like_pattern("tag"), "%tag%");
        assert_eq!(like_pattern("100%_x\\"), "%100\\%\\_x\\\\%");
    }
}
