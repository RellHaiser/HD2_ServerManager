//! Player history (`docs/02-plan.md` §4.2, §7.2): one row per visit of a player to a server, with the name
//! and IP seen, the slot, when they joined and left, and how the visit ended. It answers "who was on, when"
//! and "which names has this IP used" (aliases). The caller purges old rows by age.
//!
//! Names are matched like bans match them: whitespace collapsed, case ignored.
//!
//! A kick does not end a visit: the player is marked as kicked by the ban, and the visit ends when they are
//! gone (a kick can fail and be retried). Visits still open when a server stops, or when hd2sm starts, are
//! closed then.

use std::collections::BTreeSet;
use std::net::Ipv4Addr;

use hd2sm_core::access::KickRule;
use hd2sm_core::bans::normalize_name;
use hd2sm_core::model::{BanId, ServerId};
use jiff::Timestamp;
use rusqlite::{OptionalExtension, Row, params};
use serde::Serialize;

use crate::{Store, StoreError, enum_from, enum_text, millis, timestamp};

/// At most this many rows per page.
pub const PLAYER_PAGE_MAX: usize = 500;

/// How a visit ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VisitEnd {
    Left,
    /// Kicked for a ban (the row's `kicked_ban`).
    Kicked,
    /// The server stopped or crashed with the player on it.
    ServerStopped,
    /// hd2sm restarted; whether the player was still there is unknown.
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PlayerSession {
    pub id: i64,
    pub server: ServerId,
    pub name: String,
    pub ip: Option<Ipv4Addr>,
    pub slot: Option<u8>,
    pub joined_at: Timestamp,
    pub left_at: Option<Timestamp>,
    pub ended: Option<VisitEnd>,
    /// Why the player was kicked during the visit (the first kick).
    pub kick_rule: Option<KickRule>,
    pub kicked_ban: Option<BanId>,
}

/// Newest first; page backwards with `before_id`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PlayerQuery {
    /// Part of a name, or an exact IP address.
    pub search: Option<String>,
    /// Only these servers (`None`: all).
    pub servers: Option<Vec<ServerId>>,
    pub before_id: Option<i64>,
    /// 0 means 100; at most [`PLAYER_PAGE_MAX`].
    pub limit: usize,
}

/// A name and IP seen together, with how often and when last.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Alias {
    pub name: String,
    pub ip: Ipv4Addr,
    pub visits: u32,
    pub last_seen: Timestamp,
}

const COLUMNS: &str =
    "id, server_id, name, ip, slot, joined_at, left_at, ended, kicked_ban, kick_rule";

/// The latest open visit of a player: `?1` server, `?2` name key, `?3` IP or NULL (an unknown IP on either
/// side matches).
const OPEN_VISIT: &str = "SELECT id FROM player_sessions
     WHERE server_id = ?1 AND name_key = ?2 AND (?3 IS NULL OR ip IS NULL OR ip = ?3) AND left_at IS NULL
     ORDER BY id DESC LIMIT 1";

fn session_from_row(row: &Row<'_>) -> Result<PlayerSession, StoreError> {
    Ok(PlayerSession {
        id: row.get(0)?,
        server: ServerId(row.get(1)?),
        name: row.get(2)?,
        ip: row
            .get::<_, Option<String>>(3)?
            .and_then(|ip| ip.parse().ok()),
        slot: row
            .get::<_, Option<i64>>(4)?
            .and_then(|s| u8::try_from(s).ok()),
        joined_at: timestamp(row.get(5)?)?,
        left_at: row.get::<_, Option<i64>>(6)?.map(timestamp).transpose()?,
        ended: row
            .get::<_, Option<String>>(7)?
            .map(enum_from)
            .transpose()?,
        kicked_ban: row.get::<_, Option<i64>>(8)?.map(BanId),
        kick_rule: row
            .get::<_, Option<String>>(9)?
            .map(enum_from)
            .transpose()?,
    })
}

/// A list of ids for `IN (…)` (ids are integers, so formatting is safe).
fn id_list(servers: &[ServerId]) -> String {
    servers
        .iter()
        .map(|s| s.0.to_string())
        .collect::<Vec<_>>()
        .join(",")
}

impl Store {
    /// A player joined. If the same player already has an open visit on the server (a repeated join
    /// report), that visit is kept and its id returned.
    pub async fn player_joined(
        &self,
        server: ServerId,
        name: String,
        ip: Option<Ipv4Addr>,
        slot: Option<u8>,
        at: Timestamp,
    ) -> Result<i64, StoreError> {
        self.run(move |c, _| {
            let key = normalize_name(&name);
            let ip = ip.map(|ip| ip.to_string());
            let open: Option<i64> = c
                .query_row(
                    "SELECT id FROM player_sessions
                     WHERE server_id = ?1 AND name_key = ?2 AND IFNULL(ip, '') = IFNULL(?3, '') AND left_at IS NULL
                     ORDER BY id DESC LIMIT 1",
                    params![server.0, key, ip],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(id) = open {
                return Ok(id);
            }
            c.execute(
                "INSERT INTO player_sessions (server_id, name, name_key, ip, slot, joined_at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![server.0, name, key, ip, slot.map(i64::from), millis(at)],
            )?;
            Ok(c.last_insert_rowid())
        })
        .await
    }

    /// The player's open visit on the server ends (the latest one, matched by name and, when known, IP):
    /// as [`VisitEnd::Kicked`] if they were kicked during it, else [`VisitEnd::Left`].
    pub async fn player_left(
        &self,
        server: ServerId,
        name: String,
        ip: Option<Ipv4Addr>,
        at: Timestamp,
    ) -> Result<bool, StoreError> {
        self.run(move |c, _| {
            let key = normalize_name(&name);
            let ip = ip.map(|ip| ip.to_string());
            let changed = c.execute(
                &format!(
                    "UPDATE player_sessions
                     SET left_at = ?4, ended = CASE WHEN kick_rule IS NULL THEN ?5 ELSE ?6 END
                     WHERE id = ({OPEN_VISIT})"
                ),
                params![
                    server.0,
                    key,
                    ip,
                    millis(at),
                    enum_text(&VisitEnd::Left)?,
                    enum_text(&VisitEnd::Kicked)?
                ],
            )?;
            Ok(changed > 0)
        })
        .await
    }

    /// A player was kicked: their open visit is marked with why, and the ban for a ban (the first kick's
    /// reason stays).
    pub async fn player_kicked(
        &self,
        server: ServerId,
        name: String,
        ip: Option<Ipv4Addr>,
        rule: KickRule,
        ban: Option<BanId>,
    ) -> Result<bool, StoreError> {
        self.run(move |c, _| {
            let key = normalize_name(&name);
            let ip = ip.map(|ip| ip.to_string());
            let changed = c.execute(
                &format!(
                    "UPDATE player_sessions
                     SET kicked_ban = CASE WHEN kick_rule IS NULL THEN ?4 ELSE kicked_ban END,
                         kick_rule = IFNULL(kick_rule, ?5)
                     WHERE id = ({OPEN_VISIT})"
                ),
                params![server.0, key, ip, ban.map(|b| b.0), enum_text(&rule)?],
            )?;
            Ok(changed > 0)
        })
        .await
    }

    /// Ends every open visit on a server (it stopped), or on every server (`None`: hd2sm restarted).
    pub async fn close_visits(
        &self,
        server: Option<ServerId>,
        at: Timestamp,
        ended: VisitEnd,
    ) -> Result<usize, StoreError> {
        self.run(move |c, _| {
            Ok(c.execute(
                "UPDATE player_sessions SET left_at = ?2, ended = ?3
                 WHERE left_at IS NULL AND (?1 IS NULL OR server_id = ?1)",
                params![server.map(|s| s.0), millis(at), enum_text(&ended)?],
            )?)
        })
        .await
    }

    /// Visits, newest first.
    pub async fn player_sessions(
        &self,
        query: PlayerQuery,
    ) -> Result<Vec<PlayerSession>, StoreError> {
        self.run(move |c, _| {
            let limit = match query.limit {
                0 => 100,
                n => n.min(PLAYER_PAGE_MAX),
            };
            let mut sql = format!("SELECT {COLUMNS} FROM player_sessions WHERE 1 = 1");
            if let Some(servers) = &query.servers {
                if servers.is_empty() {
                    return Ok(Vec::new());
                }
                sql.push_str(&format!(" AND server_id IN ({})", id_list(servers)));
            }
            sql.push_str(" AND (?1 IS NULL OR id < ?1)");
            sql.push_str(" AND (?2 IS NULL OR name_key LIKE ?3 ESCAPE '\\' OR ip = ?2)");
            sql.push_str(" ORDER BY id DESC LIMIT ?4");
            let search = query
                .search
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            let pattern = search.as_deref().map(|s| {
                let escaped = normalize_name(s)
                    .replace('\\', "\\\\")
                    .replace('%', "\\%")
                    .replace('_', "\\_");
                format!("%{escaped}%")
            });
            let mut statement = c.prepare(&sql)?;
            let mut rows = statement.query(params![
                query.before_id,
                search,
                pattern,
                i64::try_from(limit).unwrap_or(100)
            ])?;
            let mut sessions = Vec::new();
            while let Some(row) = rows.next()? {
                sessions.push(session_from_row(row)?);
            }
            Ok(sessions)
        })
        .await
    }

    /// Other names seen from the IPs a name used, and other IPs of those names: the pairs linked to
    /// `name` (one step each way), most recent first. Only among `servers` when given.
    pub async fn player_aliases(
        &self,
        name: String,
        servers: Option<Vec<ServerId>>,
    ) -> Result<Vec<Alias>, StoreError> {
        self.run(move |c, _| {
            let scope = match &servers {
                Some(servers) if servers.is_empty() => return Ok(Vec::new()),
                Some(servers) => format!(" AND server_id IN ({})", id_list(servers)),
                None => String::new(),
            };
            let key = normalize_name(&name);
            let mut ips = BTreeSet::new();
            {
                let mut statement = c.prepare(&format!(
                    "SELECT DISTINCT ip FROM player_sessions WHERE name_key = ?1 AND ip IS NOT NULL{scope}"
                ))?;
                let found = statement.query_map([&key], |row| row.get::<_, String>(0))?;
                for ip in found {
                    ips.insert(ip?);
                }
            }
            if ips.is_empty() {
                return Ok(Vec::new());
            }
            let list = ips
                .iter()
                .filter(|ip| ip.parse::<Ipv4Addr>().is_ok())
                .map(|ip| format!("'{ip}'"))
                .collect::<Vec<_>>()
                .join(",");
            let mut statement = c.prepare(&format!(
                "SELECT name, ip, COUNT(*), MAX(joined_at) FROM player_sessions
                 WHERE ip IN ({list}){scope}
                 GROUP BY name_key, ip ORDER BY MAX(joined_at) DESC LIMIT 200"
            ))?;
            let rows = statement.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                ))
            })?;
            let mut aliases = Vec::new();
            for row in rows {
                let (name, ip, visits, last) = row?;
                if let Ok(ip) = ip.parse() {
                    aliases.push(Alias {
                        name,
                        ip,
                        visits: u32::try_from(visits).unwrap_or(u32::MAX),
                        last_seen: timestamp(last)?,
                    });
                }
            }
            Ok(aliases)
        })
        .await
    }

    /// Deletes visits that ended before `before`.
    pub async fn purge_player_sessions(&self, before: Timestamp) -> Result<usize, StoreError> {
        self.run(move |c, _| {
            Ok(c.execute(
                "DELETE FROM player_sessions WHERE left_at IS NOT NULL AND left_at < ?1",
                [millis(before)],
            )?)
        })
        .await
    }
}
