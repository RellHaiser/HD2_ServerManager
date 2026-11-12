//! The audit log (`docs/02-plan.md` §4.2, §12): who did what, from where, to what. Append-only: there is no
//! update or delete here (retention, when it comes, is a separate purge by age).

use hd2sm_core::model::{Actor, UserId};
use jiff::Timestamp;
use rusqlite::params;
use serde::Serialize;

use crate::{Store, StoreError, from_json, millis, timestamp, to_json};

#[derive(Debug, Clone, PartialEq)]
pub struct NewAudit {
    pub at: Timestamp,
    pub actor: Actor,
    /// The username at the time (users can be renamed or deleted later).
    pub actor_name: Option<String>,
    /// Where it came from: an IP address, or `cli` for the host's command line.
    pub source: Option<String>,
    /// Dotted name, for example `user.create`, `server.stop`, `login.failed`.
    pub action: String,
    /// What it acted on, for example `server:3` or `user:alice`.
    pub target: Option<String>,
    /// Anything else worth keeping, never passwords or tokens.
    pub detail: serde_json::Value,
}

impl NewAudit {
    pub fn new(at: Timestamp, actor: Actor, action: &str) -> Self {
        Self {
            at,
            actor,
            actor_name: None,
            source: None,
            action: action.to_owned(),
            target: None,
            detail: serde_json::Value::Null,
        }
    }

    pub fn by(mut self, name: &str) -> Self {
        self.actor_name = Some(name.to_owned());
        self
    }

    pub fn from(mut self, source: &str) -> Self {
        self.source = Some(source.to_owned());
        self
    }

    pub fn on(mut self, target: String) -> Self {
        self.target = Some(target);
        self
    }

    pub fn with(mut self, detail: serde_json::Value) -> Self {
        self.detail = detail;
        self
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct AuditRecord {
    pub id: i64,
    pub at: Timestamp,
    pub actor: Actor,
    pub actor_name: Option<String>,
    pub source: Option<String>,
    pub action: String,
    pub target: Option<String>,
    pub detail: serde_json::Value,
}

#[derive(Debug, Clone, Default)]
pub struct AuditQuery {
    /// Entries before this id (paging backwards).
    pub before_id: Option<i64>,
    /// Actions starting with this (`login.`, `server.`).
    pub action_prefix: Option<String>,
    pub user: Option<UserId>,
    /// 0 means 100; at most [`AUDIT_PAGE_MAX`].
    pub limit: usize,
}

pub const AUDIT_PAGE_MAX: usize = 1000;

impl Store {
    pub async fn append_audit(&self, entry: NewAudit) -> Result<i64, StoreError> {
        self.run(move |c, _| {
            c.execute(
                "INSERT INTO audit_log (at, actor, actor_name, source, action, target, detail)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
                params![
                    millis(entry.at),
                    to_json(&entry.actor)?,
                    entry.actor_name,
                    entry.source,
                    entry.action,
                    entry.target,
                    to_json(&entry.detail)?,
                ],
            )?;
            Ok(c.last_insert_rowid())
        })
        .await
    }

    /// Newest first.
    pub async fn audit(&self, query: AuditQuery) -> Result<Vec<AuditRecord>, StoreError> {
        self.run(move |c, _| {
            let limit = match query.limit {
                0 => 100,
                n => n.min(AUDIT_PAGE_MAX),
            };
            let limit = i64::try_from(limit).unwrap_or(100);
            let user_actor = query.user.map(|u| to_json(&Actor::User(u))).transpose()?;
            let prefix = query.action_prefix.map(|p| format!("{}%", p.replace('%', "")));
            let mut statement = c.prepare(
                "SELECT id, at, actor, actor_name, source, action, target, detail FROM audit_log
                 WHERE (?1 IS NULL OR id < ?1) AND (?2 IS NULL OR action LIKE ?2) AND (?3 IS NULL OR actor = ?3)
                 ORDER BY id DESC LIMIT ?4",
            )?;
            let rows = statement.query_map(params![query.before_id, prefix, user_actor, limit], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, i64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, String>(5)?,
                    row.get::<_, Option<String>>(6)?,
                    row.get::<_, String>(7)?,
                ))
            })?;
            let mut records = Vec::new();
            for row in rows {
                let (id, at, actor, actor_name, source, action, target, detail) = row?;
                records.push(AuditRecord {
                    id,
                    at: timestamp(at)?,
                    actor: from_json(&actor)?,
                    actor_name,
                    source,
                    action,
                    target,
                    detail: from_json(&detail)?,
                });
            }
            Ok(records)
        })
        .await
    }
}
