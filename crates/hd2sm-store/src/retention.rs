//! Keeping records only as long as the installation's retention settings say (Phase 6f): purges by age,
//! removing IP addresses from old visits and events, and forgetting one player.

use std::net::Ipv4Addr;

use hd2sm_core::bans::normalize_name;
use jiff::Timestamp;
use rusqlite::params;

use crate::{Store, StoreError, millis};

/// Event kinds that name a player.
const PLAYER_EVENTS: [&str; 6] = [
    "player_joined",
    "player_left",
    "kick_deferred",
    "player_kicked",
    "kick_failed",
    "clan_warned",
];

/// What forgetting a player removed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Forgotten {
    pub visits: usize,
    pub events: usize,
}

impl Store {
    /// Removes the IP addresses of visits that began, and of events that happened, before `before`; the
    /// rest stays. Returns how many visits and events lost one.
    pub async fn forget_ips_before(&self, before: Timestamp) -> Result<(usize, usize), StoreError> {
        self.run(move |c, _| {
            let visits = c.execute(
                "UPDATE player_sessions SET ip = NULL WHERE joined_at < ?1 AND ip IS NOT NULL",
                [millis(before)],
            )?;
            let events = c.execute(
                "UPDATE events SET data = json_remove(data, '$.ip')
                 WHERE at < ?1 AND json_extract(data, '$.ip') IS NOT NULL",
                [millis(before)],
            )?;
            Ok((visits, events))
        })
        .await
    }

    /// Deletes audit entries older than `before`.
    pub async fn purge_audit_before(&self, before: Timestamp) -> Result<usize, StoreError> {
        self.run(
            move |c, _| Ok(c.execute("DELETE FROM audit_log WHERE at < ?1", [millis(before)])?),
        )
        .await
    }

    /// Deletes public actions older than `before`.
    pub async fn purge_public_actions_before(
        &self,
        before: Timestamp,
    ) -> Result<usize, StoreError> {
        self.run(move |c, _| {
            Ok(c.execute("DELETE FROM public_actions WHERE at < ?1", [millis(before)])?)
        })
        .await
    }

    /// Deletes every visit of a player, by name (as names are matched: case and extra spaces aside)
    /// and/or by IP address, and the events that name them. Bans stay: they are decisions, not history.
    pub async fn forget_player(
        &self,
        name: Option<String>,
        ip: Option<Ipv4Addr>,
    ) -> Result<Forgotten, StoreError> {
        if name.as_deref().is_none_or(|n| n.trim().is_empty()) && ip.is_none() {
            return Err(StoreError::Invalid("give a name or an IP address".into()));
        }
        let key = name
            .as_deref()
            .map(normalize_name)
            .filter(|key| !key.is_empty());
        let ip = ip.map(|ip| ip.to_string());
        self.run(move |c, _| {
            let transaction = c.transaction()?;
            let visits = transaction.execute(
                "DELETE FROM player_sessions
                 WHERE (?1 IS NOT NULL AND name_key = ?1) OR (?2 IS NOT NULL AND ip = ?2)",
                params![key, ip],
            )?;
            let mut doomed = Vec::new();
            {
                let mut statement = transaction.prepare(&format!(
                    "SELECT id, json_extract(data, '$.name'), json_extract(data, '$.ip') FROM events
                     WHERE kind IN ({})",
                    PLAYER_EVENTS
                        .iter()
                        .map(|k| format!("'{k}'"))
                        .collect::<Vec<_>>()
                        .join(", ")
                ))?;
                let mut rows = statement.query([])?;
                while let Some(row) = rows.next()? {
                    let event_name: Option<String> = row.get(1)?;
                    let event_ip: Option<String> = row.get(2)?;
                    let by_name = key.as_ref().is_some_and(|key| {
                        event_name
                            .as_deref()
                            .is_some_and(|n| &normalize_name(n) == key)
                    });
                    let by_ip = ip.is_some() && event_ip == ip;
                    if by_name || by_ip {
                        doomed.push(row.get::<_, i64>(0)?);
                    }
                }
            }
            for id in &doomed {
                transaction.execute("DELETE FROM events WHERE id = ?1", [id])?;
            }
            transaction.commit()?;
            Ok(Forgotten {
                visits,
                events: doomed.len(),
            })
        })
        .await
    }
}
