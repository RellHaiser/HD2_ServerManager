//! Schema and migrations. Each entry of [`MIGRATIONS`] moves the database one version up
//! (`PRAGMA user_version`); entries are never edited once released, only added.

use rusqlite::Connection;

use crate::StoreError;

pub(crate) const MIGRATIONS: &[&str] = &[
    // 1: servers, profiles, process records, events, bans, settings.
    r#"
    CREATE TABLE settings (
        key   TEXT PRIMARY KEY,
        value TEXT NOT NULL
    ) STRICT;

    CREATE TABLE servers (
        id                INTEGER PRIMARY KEY,
        slug              TEXT NOT NULL UNIQUE,
        name              TEXT NOT NULL,
        port              INTEGER NOT NULL UNIQUE,
        exe               TEXT NOT NULL,
        game_dir          TEXT NOT NULL,
        desired           TEXT NOT NULL,
        active_profile_id INTEGER REFERENCES profiles (id) ON DELETE SET NULL,
        policy            TEXT NOT NULL,
        announcements     TEXT NOT NULL,
        schedules         TEXT NOT NULL,
        appeal_hint       TEXT,
        created_at        INTEGER NOT NULL,
        updated_at        INTEGER NOT NULL
    ) STRICT;

    CREATE TABLE profiles (
        id             INTEGER PRIMARY KEY,
        server_id      INTEGER NOT NULL REFERENCES servers (id) ON DELETE CASCADE,
        name           TEXT NOT NULL,
        rules          TEXT NOT NULL,
        secrets        BLOB,
        secrets_scheme TEXT,
        created_at     INTEGER NOT NULL,
        updated_at     INTEGER NOT NULL,
        UNIQUE (server_id, name)
    ) STRICT;

    CREATE TABLE process_records (
        server_id     INTEGER PRIMARY KEY REFERENCES servers (id) ON DELETE CASCADE,
        pid           INTEGER NOT NULL,
        creation_time INTEGER NOT NULL,
        exe_path      TEXT NOT NULL,
        recorded_at   INTEGER NOT NULL
    ) STRICT;

    CREATE TABLE events (
        id        INTEGER PRIMARY KEY,
        server_id INTEGER REFERENCES servers (id) ON DELETE CASCADE,
        at        INTEGER NOT NULL,
        kind      TEXT NOT NULL,
        data      TEXT NOT NULL
    ) STRICT;
    CREATE INDEX events_by_server ON events (server_id, id);
    CREATE INDEX events_by_time ON events (at);

    CREATE TABLE bans (
        id              INTEGER PRIMARY KEY,
        server_id       INTEGER REFERENCES servers (id) ON DELETE CASCADE,
        data            TEXT NOT NULL,
        reason          TEXT NOT NULL,
        name_value      TEXT,
        ip_value        TEXT,
        created_at      INTEGER NOT NULL,
        expires_at      INTEGER,
        revoked_at      INTEGER,
        hits            INTEGER NOT NULL DEFAULT 0,
        last_hit_at     INTEGER,
        last_hit_server INTEGER
    ) STRICT;
    CREATE INDEX bans_by_state ON bans (revoked_at, expires_at);
    "#,
    // 2: accounts (Phase 2): users, role assignments, sessions, one-time tokens, audit log.
    r#"
    CREATE TABLE users (
        id                   INTEGER PRIMARY KEY,
        username             TEXT NOT NULL UNIQUE COLLATE NOCASE,
        password_hash        TEXT,
        totp_secret          BLOB,
        totp_scheme          TEXT,
        totp_last_step       INTEGER,
        disabled             INTEGER NOT NULL DEFAULT 0,
        must_change_password INTEGER NOT NULL DEFAULT 0,
        created_at           INTEGER NOT NULL,
        updated_at           INTEGER NOT NULL
    ) STRICT;

    CREATE TABLE role_assignments (
        id        INTEGER PRIMARY KEY,
        user_id   INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
        role      TEXT NOT NULL,
        scope     TEXT NOT NULL,
        server_id INTEGER REFERENCES servers (id) ON DELETE CASCADE
    ) STRICT;
    CREATE UNIQUE INDEX role_assignments_unique
        ON role_assignments (user_id, role, scope, IFNULL(server_id, 0));

    CREATE TABLE sessions (
        id_hash      BLOB PRIMARY KEY,
        user_id      INTEGER NOT NULL REFERENCES users (id) ON DELETE CASCADE,
        stage        TEXT NOT NULL,
        csrf_token   TEXT NOT NULL,
        created_at   INTEGER NOT NULL,
        last_seen_at INTEGER NOT NULL,
        expires_at   INTEGER NOT NULL,
        sudo_until   INTEGER,
        ip           TEXT,
        user_agent   TEXT
    ) STRICT;
    CREATE INDEX sessions_by_user ON sessions (user_id);

    CREATE TABLE user_tokens (
        token_hash BLOB PRIMARY KEY,
        purpose    TEXT NOT NULL,
        user_id    INTEGER REFERENCES users (id) ON DELETE CASCADE,
        created_at INTEGER NOT NULL,
        expires_at INTEGER NOT NULL,
        used_at    INTEGER
    ) STRICT;

    CREATE TABLE audit_log (
        id         INTEGER PRIMARY KEY,
        at         INTEGER NOT NULL,
        actor      TEXT NOT NULL,
        actor_name TEXT,
        source     TEXT,
        action     TEXT NOT NULL,
        target     TEXT,
        detail     TEXT NOT NULL
    ) STRICT;
    CREATE INDEX audit_by_time ON audit_log (at);
    "#,
    // 3: metric rollups (Phase 2): one row per series and bucket, values as {"name": [avg, max]}.
    r#"
    CREATE TABLE metrics (
        resolution TEXT NOT NULL,
        series     TEXT NOT NULL,
        at         INTEGER NOT NULL,
        data       TEXT NOT NULL,
        PRIMARY KEY (resolution, series, at)
    ) STRICT, WITHOUT ROWID;
    CREATE INDEX metrics_by_age ON metrics (resolution, at);
    "#,
    // 4: player history (Phase 3): one row per visit of a player to a server.
    r#"
    CREATE TABLE player_sessions (
        id         INTEGER PRIMARY KEY,
        server_id  INTEGER NOT NULL REFERENCES servers (id) ON DELETE CASCADE,
        name       TEXT NOT NULL,
        name_key   TEXT NOT NULL,
        ip         TEXT,
        slot       INTEGER,
        joined_at  INTEGER NOT NULL,
        left_at    INTEGER,
        ended      TEXT,
        kicked_ban INTEGER
    ) STRICT;
    CREATE INDEX player_sessions_by_name ON player_sessions (name_key);
    CREATE INDEX player_sessions_by_ip ON player_sessions (ip);
    CREATE INDEX player_sessions_by_time ON player_sessions (joined_at);
    CREATE INDEX player_sessions_open ON player_sessions (server_id, left_at);
    "#,
    // 5: ban workflow (Phase 3b): when the end of a timed ban was noted (its `ban_expired` event). Bans
    // that had already ended when this ran count as noted, so upgrading does not announce old bans.
    r#"
    ALTER TABLE bans ADD COLUMN expiry_noted INTEGER;
    UPDATE bans SET expiry_noted = expires_at
        WHERE revoked_at IS NULL AND expires_at <= CAST(strftime('%s', 'now') AS INTEGER) * 1000;
    "#,
    // 6: whitelist and clan mode (Phase 3c): each server's whitelist entries, and why a visit's player was
    // kicked (`ban`, `whitelist`, `clan`).
    r#"
    CREATE TABLE whitelist (
        id        INTEGER PRIMARY KEY,
        server_id INTEGER NOT NULL REFERENCES servers (id) ON DELETE CASCADE,
        data      TEXT NOT NULL,
        added_at  INTEGER NOT NULL
    ) STRICT;
    CREATE INDEX whitelist_by_server ON whitelist (server_id);
    ALTER TABLE player_sessions ADD COLUMN kick_rule TEXT;
    UPDATE player_sessions SET kick_rule = 'ban' WHERE kicked_ban IS NOT NULL;
    "#,
    // 7: base installs (Phase 4a): registered pristine game folders and every file in them.
    r#"
    CREATE TABLE base_installs (
        id         INTEGER PRIMARY KEY,
        name       TEXT NOT NULL UNIQUE COLLATE NOCASE,
        path       TEXT NOT NULL UNIQUE COLLATE NOCASE,
        data       TEXT NOT NULL,
        scanned_at INTEGER NOT NULL,
        created_at INTEGER NOT NULL
    ) STRICT;
    CREATE TABLE base_files (
        base_id INTEGER NOT NULL REFERENCES base_installs (id) ON DELETE CASCADE,
        path    TEXT NOT NULL,
        size    INTEGER NOT NULL,
        sha256  TEXT NOT NULL,
        PRIMARY KEY (base_id, path)
    ) STRICT, WITHOUT ROWID;
    "#,
    // 8: instances (Phase 4b): the base install each server's own game folder was built from. A base
    // install cannot be forgotten while instances link to it.
    r#"
    CREATE TABLE instances (
        server_id INTEGER PRIMARY KEY REFERENCES servers (id) ON DELETE CASCADE,
        base_id   INTEGER NOT NULL REFERENCES base_installs (id) ON DELETE RESTRICT,
        path      TEXT NOT NULL,
        data      TEXT NOT NULL,
        built_at  INTEGER NOT NULL
    ) STRICT;
    CREATE INDEX instances_by_base ON instances (base_id);
    "#,
    // 9: the mod library (Phase 4c): mods, their versions and every server file of each version.
    r#"
    CREATE TABLE mods (
        id         INTEGER PRIMARY KEY,
        slug       TEXT NOT NULL UNIQUE COLLATE NOCASE,
        data       TEXT NOT NULL,
        created_at INTEGER NOT NULL,
        updated_at INTEGER NOT NULL
    ) STRICT;
    CREATE TABLE mod_versions (
        id       INTEGER PRIMARY KEY,
        mod_id   INTEGER NOT NULL REFERENCES mods (id) ON DELETE CASCADE,
        version  TEXT NOT NULL COLLATE NOCASE,
        data     TEXT NOT NULL,
        added_at INTEGER NOT NULL,
        UNIQUE (mod_id, version)
    ) STRICT;
    CREATE TABLE mod_files (
        version_id INTEGER NOT NULL REFERENCES mod_versions (id) ON DELETE CASCADE,
        path       TEXT NOT NULL COLLATE NOCASE,
        size       INTEGER NOT NULL,
        sha256     TEXT NOT NULL,
        PRIMARY KEY (version_id, path)
    ) STRICT, WITHOUT ROWID;
    "#,
    // 10: mods on servers (Phase 4d): what each server's instance should be built from (a base install
    // and mod versions in order), and the mods its instance was built with. Both keep the base install
    // and the mod versions they use from being deleted.
    r#"
    CREATE TABLE instance_plans (
        server_id  INTEGER PRIMARY KEY REFERENCES servers (id) ON DELETE CASCADE,
        base_id    INTEGER NOT NULL REFERENCES base_installs (id) ON DELETE RESTRICT,
        updated_at INTEGER NOT NULL
    ) STRICT;
    CREATE TABLE plan_mods (
        server_id  INTEGER NOT NULL REFERENCES instance_plans (server_id) ON DELETE CASCADE,
        position   INTEGER NOT NULL,
        version_id INTEGER NOT NULL REFERENCES mod_versions (id) ON DELETE RESTRICT,
        PRIMARY KEY (server_id, position)
    ) STRICT, WITHOUT ROWID;
    CREATE TABLE instance_mods (
        server_id  INTEGER NOT NULL REFERENCES instances (server_id) ON DELETE CASCADE,
        position   INTEGER NOT NULL,
        version_id INTEGER NOT NULL REFERENCES mod_versions (id) ON DELETE RESTRICT,
        PRIMARY KEY (server_id, position)
    ) STRICT, WITHOUT ROWID;
    CREATE INDEX plan_mods_by_version ON plan_mods (version_id);
    CREATE INDEX instance_mods_by_version ON instance_mods (version_id);
    INSERT INTO instance_plans (server_id, base_id, updated_at)
        SELECT server_id, base_id, built_at FROM instances;
    "#,
    // 11: public page settings (Phase 5a): listing, description, self-service switches and thresholds.
    // Servers without a row are hidden.
    r#"
    CREATE TABLE server_public (
        server_id  INTEGER PRIMARY KEY REFERENCES servers (id) ON DELETE CASCADE,
        data       TEXT NOT NULL,
        updated_at INTEGER NOT NULL
    ) STRICT;
    "#,
    // 12: public self-service actions (Phase 5d): what visitors did or were refused, for cooldowns,
    // per-address limits and abuse review. Addresses are only kept hashed with a salt that changes daily.
    r#"
    CREATE TABLE public_actions (
        id        INTEGER PRIMARY KEY,
        server_id INTEGER NOT NULL REFERENCES servers (id) ON DELETE CASCADE,
        action    TEXT NOT NULL,
        ip_hash   TEXT NOT NULL,
        outcome   TEXT NOT NULL,
        detail    TEXT NOT NULL,
        at        INTEGER NOT NULL
    ) STRICT;
    CREATE INDEX public_actions_by_server ON public_actions (server_id, action, at);
    CREATE INDEX public_actions_by_ip ON public_actions (ip_hash, at);
    "#,
    // 13: each server's maintenance windows and end set by hand (Phase 6c); the installation's are a
    // setting.
    r#"
    CREATE TABLE server_maintenance (
        server_id  INTEGER PRIMARY KEY REFERENCES servers (id) ON DELETE CASCADE,
        data       TEXT NOT NULL,
        updated_at INTEGER NOT NULL
    ) STRICT;
    "#,
    // 14: servers' own map lists (mpmaplist.txt), used instead of the base install's or a mod's.
    r#"
    CREATE TABLE server_map_lists (
        server_id  INTEGER PRIMARY KEY REFERENCES servers (id) ON DELETE CASCADE,
        text       TEXT NOT NULL,
        stands_for TEXT,
        updated_by TEXT NOT NULL,
        updated_at INTEGER NOT NULL
    ) STRICT;
    "#,
];

pub(crate) fn migrate(connection: &mut Connection) -> Result<(), StoreError> {
    migrate_to(connection, MIGRATIONS.len())
}

/// Brings the schema up to `target` (at most the newest).
pub(crate) fn migrate_to(connection: &mut Connection, target: usize) -> Result<(), StoreError> {
    let current: i64 = connection.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    let current = usize::try_from(current).unwrap_or(0);
    if current > MIGRATIONS.len() {
        return Err(StoreError::TooNew {
            found: current,
            known: MIGRATIONS.len(),
        });
    }
    for (index, sql) in MIGRATIONS
        .iter()
        .enumerate()
        .take(target.min(MIGRATIONS.len()))
        .skip(current)
    {
        let transaction = connection.transaction()?;
        transaction.execute_batch(sql)?;
        let version = i64::try_from(index + 1).unwrap_or(i64::MAX);
        transaction.pragma_update(None, "user_version", version)?;
        transaction.commit()?;
    }
    Ok(())
}
