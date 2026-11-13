//! Each server's public page settings (`docs/02-plan.md` §11, Phase 5a). A server without a row has the
//! defaults: hidden, no description, self-service off.

use hd2sm_core::model::ServerId;
use hd2sm_core::public::{PublicAction, PublicSettings};
use jiff::Timestamp;
use rusqlite::{OptionalExtension, params};

use crate::{Store, StoreError, from_json, millis, timestamp, to_json};

/// What became of a visitor's request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Done,
    /// Refused, with the refusal's code.
    Refused(&'static str),
}

impl Outcome {
    fn text(self) -> String {
        match self {
            Self::Done => "done".into(),
            Self::Refused(code) => format!("refused:{code}"),
        }
    }
}

/// One stored public action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicActionRecord {
    pub server: ServerId,
    pub action: PublicAction,
    pub ip_hash: String,
    pub outcome: String,
    pub detail: String,
    pub at: Timestamp,
}

impl Store {
    /// Public actions since `since`, counted by server, action and outcome (`done`, `refused:<code>`).
    pub async fn public_action_counts(
        &self,
        since: Timestamp,
    ) -> Result<Vec<(ServerId, String, String, u64)>, StoreError> {
        self.run(move |c, _| {
            let mut statement = c.prepare(
                "SELECT server_id, action, outcome, COUNT(*) FROM public_actions WHERE at >= ?1
                 GROUP BY server_id, action, outcome ORDER BY server_id, action, outcome",
            )?;
            let rows = statement.query_map([millis(since)], |row| {
                Ok((
                    ServerId(row.get(0)?),
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    u64::try_from(row.get::<_, i64>(3)?).unwrap_or(0),
                ))
            })?;
            Ok(rows.collect::<Result<Vec<_>, _>>()?)
        })
        .await
    }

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

    /// Records a visitor's action (done or refused); `hd2sm run` purges old ones by the retention
    /// settings.
    pub async fn record_public_action(
        &self,
        server: ServerId,
        action: PublicAction,
        ip_hash: String,
        outcome: Outcome,
        detail: String,
        at: Timestamp,
    ) -> Result<(), StoreError> {
        self.run(move |c, _| {
            c.execute(
                "INSERT INTO public_actions (server_id, action, ip_hash, outcome, detail, at)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    server.0,
                    action.keyword(),
                    ip_hash,
                    outcome.text(),
                    detail,
                    millis(at)
                ],
            )?;
            Ok(())
        })
        .await
    }

    /// When visitors last took this action on the server (successfully).
    pub async fn last_public_action(
        &self,
        server: ServerId,
        action: PublicAction,
    ) -> Result<Option<Timestamp>, StoreError> {
        self.run(move |c, _| {
            let at: Option<i64> = c.query_row(
                "SELECT MAX(at) FROM public_actions WHERE server_id = ?1 AND action = ?2 AND outcome = 'done'",
                params![server.0, action.keyword()],
                |row| row.get(0),
            )?;
            at.map(timestamp).transpose()
        })
        .await
    }

    /// When the visitor behind this hash took actions (successfully) since `since`, oldest first.
    pub async fn public_actions_by(
        &self,
        ip_hash: String,
        since: Timestamp,
    ) -> Result<Vec<Timestamp>, StoreError> {
        self.run(move |c, _| {
            let mut statement = c.prepare(
                "SELECT at FROM public_actions WHERE ip_hash = ?1 AND at >= ?2 AND outcome = 'done'
                 ORDER BY at",
            )?;
            let rows =
                statement.query_map(params![ip_hash, millis(since)], |row| row.get::<_, i64>(0))?;
            rows.map(|at| timestamp(at?)).collect()
        })
        .await
    }

    /// The latest public actions of a server (admins' review), newest first.
    pub async fn public_actions(
        &self,
        server: ServerId,
        limit: usize,
    ) -> Result<Vec<PublicActionRecord>, StoreError> {
        self.run(move |c, _| {
            let mut statement = c.prepare(
                "SELECT action, ip_hash, outcome, detail, at FROM public_actions
                 WHERE server_id = ?1 ORDER BY at DESC, id DESC LIMIT ?2",
            )?;
            let mut rows = statement.query(params![server.0, limit as i64])?;
            let mut out = Vec::new();
            while let Some(row) = rows.next()? {
                let action: String = row.get(0)?;
                out.push(PublicActionRecord {
                    server,
                    action: PublicAction::from_keyword(&action)
                        .ok_or_else(|| StoreError::Corrupt(format!("public action {action}")))?,
                    ip_hash: row.get(1)?,
                    outcome: row.get(2)?,
                    detail: row.get(3)?,
                    at: timestamp(row.get(4)?)?,
                });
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
