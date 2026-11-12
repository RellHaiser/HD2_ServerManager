//! Accounts (`docs/02-plan.md` §4.2, §9, §12.2): users with their role assignments, login sessions, and
//! one-time tokens (first-run setup, set-password links).
//!
//! The store keeps what the web layer decides: password hashes arrive already hashed (Argon2id PHC
//! strings), session ids and tokens arrive as SHA-256 hashes (the raw values only ever live in the user's
//! cookie or link), and TOTP secrets are sealed with the store's [`Sealer`](hd2sm_core::secrets::Sealer).
//!
//! One rule is enforced here because it must hold whatever the caller: **the last enabled installation
//! admin** cannot be disabled, deleted, or have that role taken away (§9.2). It does not apply while no
//! installation admin exists yet (first run).

use hd2sm_core::model::{ServerId, UserId};
use hd2sm_core::rbac::{Assignment, Role, Scope};
use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde::{Deserialize, Serialize};

use crate::{Store, StoreError, enum_from, enum_text, millis, timestamp};

pub const USERNAME_MAX: usize = 32;

/// A SHA-256 hash, as stored for session ids and tokens.
pub type Hash = [u8; 32];

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UserRecord {
    pub id: UserId,
    pub username: String,
    /// Argon2id PHC string; `None` until the user sets a password through a link.
    #[serde(skip)]
    pub password_hash: Option<String>,
    pub totp_enabled: bool,
    pub disabled: bool,
    pub must_change_password: bool,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    pub assignments: Vec<Assignment>,
}

impl UserRecord {
    pub fn has_password(&self) -> bool {
        self.password_hash.is_some()
    }
}

/// Usernames: 1–32 characters, ASCII letters, digits, `.`, `_` and `-`; unique ignoring case.
pub fn check_username(username: &str) -> Result<(), StoreError> {
    let ok = !username.is_empty()
        && username.len() <= USERNAME_MAX
        && username
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if ok {
        Ok(())
    } else {
        Err(StoreError::Invalid(format!(
            "a username is 1–{USERNAME_MAX} letters, digits, '.', '_' or '-'"
        )))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionStage {
    /// The password was right; the TOTP code is still due.
    AwaitingTotp,
    Full,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewSession {
    pub id_hash: Hash,
    pub user: UserId,
    pub stage: SessionStage,
    pub csrf_token: String,
    pub created_at: Timestamp,
    /// Absolute end of the session, whatever the activity.
    pub expires_at: Timestamp,
    pub ip: Option<String>,
    pub user_agent: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionRecord {
    pub id_hash: Hash,
    pub user: UserId,
    pub stage: SessionStage,
    pub csrf_token: String,
    pub created_at: Timestamp,
    pub last_seen_at: Timestamp,
    pub expires_at: Timestamp,
    /// Recent re-authentication, for sensitive actions.
    pub sudo_until: Option<Timestamp>,
    pub ip: Option<String>,
    pub user_agent: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TokenPurpose {
    /// First run: create the first installation admin.
    Setup,
    /// Set (or reset) one user's password.
    SetPassword,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TokenRecord {
    pub purpose: TokenPurpose,
    pub user: Option<UserId>,
    pub created_at: Timestamp,
    pub expires_at: Timestamp,
}

fn load_assignments(c: &Connection, user: UserId) -> Result<Vec<Assignment>, StoreError> {
    let mut statement = c.prepare(
        "SELECT role, scope, server_id FROM role_assignments WHERE user_id = ?1 ORDER BY id",
    )?;
    let rows = statement.query_map([user.0], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, Option<i64>>(2)?,
        ))
    })?;
    let mut assignments = Vec::new();
    for row in rows {
        let (role, scope, server) = row?;
        let role: Role = enum_from(role)?;
        let scope = match (scope.as_str(), server) {
            ("installation", None) => Scope::Installation,
            ("all_servers", None) => Scope::AllServers,
            ("server", Some(id)) => Scope::Server(ServerId(id)),
            _ => return Err(StoreError::Corrupt(format!("role scope {scope}"))),
        };
        assignments
            .push(Assignment::new(role, scope).map_err(|e| StoreError::Corrupt(e.to_string()))?);
    }
    Ok(assignments)
}

fn save_assignments(
    c: &Connection,
    user: UserId,
    assignments: &[Assignment],
) -> Result<(), StoreError> {
    c.execute("DELETE FROM role_assignments WHERE user_id = ?1", [user.0])?;
    for assignment in assignments {
        let (scope, server) = match assignment.scope() {
            Scope::Installation => ("installation", None),
            Scope::AllServers => ("all_servers", None),
            Scope::Server(id) => ("server", Some(id.0)),
        };
        c.execute(
            "INSERT OR IGNORE INTO role_assignments (user_id, role, scope, server_id) VALUES (?1, ?2, ?3, ?4)",
            params![user.0, enum_text(&assignment.role())?, scope, server],
        )?;
    }
    Ok(())
}

fn user_from_row(c: &Connection, row: &Row<'_>) -> Result<UserRecord, StoreError> {
    let id = UserId(row.get(0)?);
    Ok(UserRecord {
        id,
        username: row.get(1)?,
        password_hash: row.get(2)?,
        totp_enabled: row.get::<_, Option<Vec<u8>>>(3)?.is_some(),
        disabled: row.get(4)?,
        must_change_password: row.get(5)?,
        created_at: timestamp(row.get(6)?)?,
        updated_at: timestamp(row.get(7)?)?,
        assignments: load_assignments(c, id)?,
    })
}

const USER_COLUMNS: &str = "id, username, password_hash, totp_secret, disabled, must_change_password, \
                            created_at, updated_at";

fn load_user(c: &Connection, id: UserId) -> Result<UserRecord, StoreError> {
    let sql = format!("SELECT {USER_COLUMNS} FROM users WHERE id = ?1");
    let mut statement = c.prepare(&sql)?;
    let mut rows = statement.query([id.0])?;
    match rows.next()? {
        Some(row) => user_from_row(c, row),
        None => Err(StoreError::NotFound(format!("user {}", id.0))),
    }
}

/// Enabled users holding the installation admin role.
fn enabled_admins(c: &Connection) -> Result<Vec<UserId>, StoreError> {
    let mut statement = c.prepare(
        "SELECT DISTINCT u.id FROM users u JOIN role_assignments r ON r.user_id = u.id
         WHERE u.disabled = 0 AND r.role = 'installation_admin' AND r.scope = 'installation'",
    )?;
    let ids = statement.query_map([], |row| row.get(0))?;
    ids.map(|id| id.map(UserId).map_err(StoreError::from))
        .collect()
}

/// Refuses a change after which no enabled installation admin would remain, if one exists now.
fn guard_last_admin(c: &Connection, before: &[UserId]) -> Result<(), StoreError> {
    if !before.is_empty() && enabled_admins(c)?.is_empty() {
        return Err(StoreError::Conflict(
            "this is the last enabled installation admin: add another one first".into(),
        ));
    }
    Ok(())
}

fn session_from_row(row: &Row<'_>) -> Result<SessionRecord, StoreError> {
    let hash: Vec<u8> = row.get(0)?;
    Ok(SessionRecord {
        id_hash: hash
            .try_into()
            .map_err(|_| StoreError::Corrupt("session id hash".into()))?,
        user: UserId(row.get(1)?),
        stage: enum_from(row.get(2)?)?,
        csrf_token: row.get(3)?,
        created_at: timestamp(row.get(4)?)?,
        last_seen_at: timestamp(row.get(5)?)?,
        expires_at: timestamp(row.get(6)?)?,
        sudo_until: row.get::<_, Option<i64>>(7)?.map(timestamp).transpose()?,
        ip: row.get(8)?,
        user_agent: row.get(9)?,
    })
}

const SESSION_COLUMNS: &str = "id_hash, user_id, stage, csrf_token, created_at, last_seen_at, expires_at, sudo_until, ip, user_agent";

fn insert_session(c: &Connection, session: &NewSession) -> Result<(), StoreError> {
    c.execute(
        &format!("INSERT INTO sessions ({SESSION_COLUMNS}) VALUES (?1, ?2, ?3, ?4, ?5, ?5, ?6, NULL, ?7, ?8)"),
        params![
            session.id_hash.as_slice(),
            session.user.0,
            enum_text(&session.stage)?,
            session.csrf_token,
            millis(session.created_at),
            millis(session.expires_at),
            session.ip,
            session.user_agent,
        ],
    )?;
    Ok(())
}

impl Store {
    pub async fn user_count(&self) -> Result<usize, StoreError> {
        self.run(|c, _| {
            let count: i64 = c.query_row("SELECT COUNT(*) FROM users", [], |row| row.get(0))?;
            Ok(usize::try_from(count).unwrap_or(0))
        })
        .await
    }

    /// Creates a user without a password (one is set through a link) and with these assignments.
    pub async fn create_user(
        &self,
        username: String,
        assignments: Vec<Assignment>,
        now: Timestamp,
    ) -> Result<UserRecord, StoreError> {
        check_username(&username)?;
        self.run(move |c, _| {
            let tx = c.transaction()?;
            tx.execute(
                "INSERT INTO users (username, created_at, updated_at) VALUES (?1, ?2, ?2)",
                params![username, millis(now)],
            )
            .map_err(|e| match StoreError::from(e) {
                StoreError::Conflict(_) => {
                    StoreError::Conflict(format!("the username {username:?} is taken"))
                }
                other => other,
            })?;
            let id = UserId(tx.last_insert_rowid());
            save_assignments(&tx, id, &assignments)?;
            let user = load_user(&tx, id)?;
            tx.commit()?;
            Ok(user)
        })
        .await
    }

    pub async fn user(&self, id: UserId) -> Result<UserRecord, StoreError> {
        self.run(move |c, _| load_user(c, id)).await
    }

    pub async fn user_by_name(&self, username: String) -> Result<Option<UserRecord>, StoreError> {
        self.run(move |c, _| {
            let id: Option<i64> = c
                .query_row(
                    "SELECT id FROM users WHERE username = ?1",
                    [username],
                    |row| row.get(0),
                )
                .optional()?;
            id.map(|id| load_user(c, UserId(id))).transpose()
        })
        .await
    }

    pub async fn users(&self) -> Result<Vec<UserRecord>, StoreError> {
        self.run(|c, _| {
            let sql = format!("SELECT {USER_COLUMNS} FROM users ORDER BY username");
            let mut statement = c.prepare(&sql)?;
            let mut rows = statement.query([])?;
            let mut users = Vec::new();
            while let Some(row) = rows.next()? {
                users.push(user_from_row(c, row)?);
            }
            Ok(users)
        })
        .await
    }

    /// Stores a new password hash (Argon2id PHC string) and ends the user's other sessions are the
    /// caller's job.
    pub async fn set_password_hash(
        &self,
        id: UserId,
        hash: String,
        must_change: bool,
        now: Timestamp,
    ) -> Result<(), StoreError> {
        self.run(move |c, _| {
            let changed = c.execute(
                "UPDATE users SET password_hash = ?2, must_change_password = ?3, updated_at = ?4 WHERE id = ?1",
                params![id.0, hash, must_change, millis(now)],
            )?;
            if changed == 0 {
                return Err(StoreError::NotFound(format!("user {}", id.0)));
            }
            Ok(())
        })
        .await
    }

    /// Stores (sealed) or clears a user's TOTP secret.
    pub async fn set_totp_secret(
        &self,
        id: UserId,
        secret: Option<Vec<u8>>,
        now: Timestamp,
    ) -> Result<(), StoreError> {
        self.run(move |c, sealer| {
            let sealed = secret.map(|s| sealer.seal(&s)).transpose()?;
            let scheme = sealed.as_ref().map(|_| sealer.scheme());
            let changed = c.execute(
                "UPDATE users SET totp_secret = ?2, totp_scheme = ?3, totp_last_step = NULL, updated_at = ?4
                 WHERE id = ?1",
                params![id.0, sealed, scheme, millis(now)],
            )?;
            if changed == 0 {
                return Err(StoreError::NotFound(format!("user {}", id.0)));
            }
            Ok(())
        })
        .await
    }

    pub async fn totp_secret(&self, id: UserId) -> Result<Option<Vec<u8>>, StoreError> {
        self.run(move |c, sealer| {
            let row: Option<(Option<Vec<u8>>, Option<String>)> = c
                .query_row(
                    "SELECT totp_secret, totp_scheme FROM users WHERE id = ?1",
                    [id.0],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            let Some((secret, scheme)) = row else {
                return Err(StoreError::NotFound(format!("user {}", id.0)));
            };
            match (secret, scheme) {
                (Some(secret), Some(scheme)) if scheme == sealer.scheme() => {
                    Ok(Some(sealer.open(&secret)?))
                }
                (Some(_), scheme) => Err(StoreError::Corrupt(format!(
                    "the TOTP secret is sealed with {scheme:?}, not {}",
                    sealer.scheme()
                ))),
                (None, _) => Ok(None),
            }
        })
        .await
    }

    /// Records a used TOTP time step; `false` if this step or a later one was used already (a replayed
    /// code).
    pub async fn use_totp_step(&self, id: UserId, step: i64) -> Result<bool, StoreError> {
        self.run(move |c, _| {
            let changed = c.execute(
                "UPDATE users SET totp_last_step = ?2
                 WHERE id = ?1 AND (totp_last_step IS NULL OR totp_last_step < ?2)",
                params![id.0, step],
            )?;
            Ok(changed == 1)
        })
        .await
    }

    pub async fn set_disabled(
        &self,
        id: UserId,
        disabled: bool,
        now: Timestamp,
    ) -> Result<(), StoreError> {
        self.run(move |c, _| {
            let tx = c.transaction()?;
            let before = enabled_admins(&tx)?;
            let changed = tx.execute(
                "UPDATE users SET disabled = ?2, updated_at = ?3 WHERE id = ?1",
                params![id.0, disabled, millis(now)],
            )?;
            if changed == 0 {
                return Err(StoreError::NotFound(format!("user {}", id.0)));
            }
            guard_last_admin(&tx, &before)?;
            if disabled {
                tx.execute("DELETE FROM sessions WHERE user_id = ?1", [id.0])?;
            }
            tx.commit()?;
            Ok(())
        })
        .await
    }

    /// Replaces a user's role assignments.
    pub async fn set_assignments(
        &self,
        id: UserId,
        assignments: Vec<Assignment>,
        now: Timestamp,
    ) -> Result<UserRecord, StoreError> {
        self.run(move |c, _| {
            let tx = c.transaction()?;
            let before = enabled_admins(&tx)?;
            load_user(&tx, id)?;
            save_assignments(&tx, id, &assignments)?;
            tx.execute(
                "UPDATE users SET updated_at = ?2 WHERE id = ?1",
                params![id.0, millis(now)],
            )?;
            guard_last_admin(&tx, &before)?;
            let user = load_user(&tx, id)?;
            tx.commit()?;
            Ok(user)
        })
        .await
    }

    pub async fn delete_user(&self, id: UserId) -> Result<(), StoreError> {
        self.run(move |c, _| {
            let tx = c.transaction()?;
            let before = enabled_admins(&tx)?;
            let changed = tx.execute("DELETE FROM users WHERE id = ?1", [id.0])?;
            if changed == 0 {
                return Err(StoreError::NotFound(format!("user {}", id.0)));
            }
            guard_last_admin(&tx, &before)?;
            tx.commit()?;
            Ok(())
        })
        .await
    }

    // Sessions.

    pub async fn create_session(&self, session: NewSession) -> Result<(), StoreError> {
        self.run(move |c, _| insert_session(c, &session)).await
    }

    pub async fn session(&self, id_hash: Hash) -> Result<Option<SessionRecord>, StoreError> {
        self.run(move |c, _| {
            let sql = format!("SELECT {SESSION_COLUMNS} FROM sessions WHERE id_hash = ?1");
            let mut statement = c.prepare(&sql)?;
            let mut rows = statement.query([id_hash.as_slice()])?;
            rows.next()?.map(session_from_row).transpose()
        })
        .await
    }

    pub async fn touch_session(&self, id_hash: Hash, now: Timestamp) -> Result<(), StoreError> {
        self.run(move |c, _| {
            c.execute(
                "UPDATE sessions SET last_seen_at = ?2 WHERE id_hash = ?1",
                params![id_hash.as_slice(), millis(now)],
            )?;
            Ok(())
        })
        .await
    }

    /// Replaces a session with a new one in one step (a new id on every privilege change: after the TOTP
    /// code, after re-authentication).
    pub async fn replace_session(&self, old: Hash, new: NewSession) -> Result<(), StoreError> {
        self.run(move |c, _| {
            let tx = c.transaction()?;
            tx.execute("DELETE FROM sessions WHERE id_hash = ?1", [old.as_slice()])?;
            insert_session(&tx, &new)?;
            tx.commit()?;
            Ok(())
        })
        .await
    }

    pub async fn set_session_sudo(
        &self,
        id_hash: Hash,
        until: Timestamp,
    ) -> Result<(), StoreError> {
        self.run(move |c, _| {
            c.execute(
                "UPDATE sessions SET sudo_until = ?2 WHERE id_hash = ?1",
                params![id_hash.as_slice(), millis(until)],
            )?;
            Ok(())
        })
        .await
    }

    pub async fn delete_session(&self, id_hash: Hash) -> Result<(), StoreError> {
        self.run(move |c, _| {
            c.execute(
                "DELETE FROM sessions WHERE id_hash = ?1",
                [id_hash.as_slice()],
            )?;
            Ok(())
        })
        .await
    }

    /// Ends all of a user's sessions except, optionally, one.
    pub async fn delete_sessions_of(
        &self,
        user: UserId,
        except: Option<Hash>,
    ) -> Result<usize, StoreError> {
        self.run(move |c, _| {
            let keep = except.map(|h| h.to_vec()).unwrap_or_default();
            Ok(c.execute(
                "DELETE FROM sessions WHERE user_id = ?1 AND id_hash != ?2",
                params![user.0, keep],
            )?)
        })
        .await
    }

    pub async fn sessions_of(&self, user: UserId) -> Result<Vec<SessionRecord>, StoreError> {
        self.run(move |c, _| {
            let sql = format!(
                "SELECT {SESSION_COLUMNS} FROM sessions WHERE user_id = ?1 ORDER BY last_seen_at DESC"
            );
            let mut statement = c.prepare(&sql)?;
            let mut rows = statement.query([user.0])?;
            let mut sessions = Vec::new();
            while let Some(row) = rows.next()? {
                sessions.push(session_from_row(row)?);
            }
            Ok(sessions)
        })
        .await
    }

    /// Deletes sessions past their absolute end or idle since `idle_before`.
    pub async fn purge_sessions(
        &self,
        now: Timestamp,
        idle_before: Timestamp,
    ) -> Result<usize, StoreError> {
        self.run(move |c, _| {
            Ok(c.execute(
                "DELETE FROM sessions WHERE expires_at <= ?1 OR last_seen_at < ?2",
                params![millis(now), millis(idle_before)],
            )?)
        })
        .await
    }

    // One-time tokens.

    pub async fn create_token(
        &self,
        token_hash: Hash,
        purpose: TokenPurpose,
        user: Option<UserId>,
        now: Timestamp,
        expires_at: Timestamp,
    ) -> Result<(), StoreError> {
        self.run(move |c, _| {
            c.execute(
                "INSERT INTO user_tokens (token_hash, purpose, user_id, created_at, expires_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    token_hash.as_slice(),
                    enum_text(&purpose)?,
                    user.map(|u| u.0),
                    millis(now),
                    millis(expires_at)
                ],
            )?;
            Ok(())
        })
        .await
    }

    /// The token if it exists, has this purpose, is unused and has not expired; `consume` also marks it
    /// used (atomically: a token works once).
    pub async fn check_token(
        &self,
        token_hash: Hash,
        purpose: TokenPurpose,
        now: Timestamp,
        consume: bool,
    ) -> Result<Option<TokenRecord>, StoreError> {
        self.run(move |c, _| {
            let tx = c.transaction()?;
            let row = tx
                .query_row(
                    "SELECT purpose, user_id, created_at, expires_at FROM user_tokens
                     WHERE token_hash = ?1 AND used_at IS NULL AND expires_at > ?2",
                    params![token_hash.as_slice(), millis(now)],
                    |row| {
                        Ok((
                            row.get::<_, String>(0)?,
                            row.get::<_, Option<i64>>(1)?,
                            row.get::<_, i64>(2)?,
                            row.get::<_, i64>(3)?,
                        ))
                    },
                )
                .optional()?;
            let Some((stored, user, created_at, expires_at)) = row else {
                return Ok(None);
            };
            let stored: TokenPurpose = enum_from(stored)?;
            if stored != purpose {
                return Ok(None);
            }
            if consume {
                tx.execute(
                    "UPDATE user_tokens SET used_at = ?2 WHERE token_hash = ?1",
                    params![token_hash.as_slice(), millis(now)],
                )?;
            }
            tx.commit()?;
            Ok(Some(TokenRecord {
                purpose: stored,
                user: user.map(UserId),
                created_at: timestamp(created_at)?,
                expires_at: timestamp(expires_at)?,
            }))
        })
        .await
    }

    /// Voids the unused tokens of a purpose (for one user, or the user-less setup tokens).
    pub async fn void_tokens(
        &self,
        purpose: TokenPurpose,
        user: Option<UserId>,
        now: Timestamp,
    ) -> Result<usize, StoreError> {
        self.run(move |c, _| {
            Ok(c.execute(
                "UPDATE user_tokens SET used_at = ?3
                 WHERE purpose = ?1 AND IFNULL(user_id, 0) = IFNULL(?2, 0) AND used_at IS NULL",
                params![enum_text(&purpose)?, user.map(|u| u.0), millis(now)],
            )?)
        })
        .await
    }
}
