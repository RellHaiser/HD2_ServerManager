//! Server instances (`docs/02-plan.md` §8, Phases 4b and 4d).
//!
//! - A **plan** is what a server's instance should be built from: a base install and mod versions in
//!   order (later mods replace earlier files).
//! - An **instance** is what was built last: the base, the mods in order, counts and the time. The full
//!   manifest (every file, its source and hash) is `instance.json` beside the game folder.
//!
//! Base installs and mod versions that a plan or an instance uses cannot be forgotten: instances link to
//! their files.

use std::path::PathBuf;

use hd2sm_core::model::ServerId;
use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};

use crate::{Store, StoreError, from_json, millis, timestamp, to_json};

/// A mod version in a plan or an instance, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsedMod {
    pub version_id: i64,
    pub mod_id: i64,
    pub slug: String,
    pub name: String,
    pub version: String,
}

/// What a server's instance should be built from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstancePlan {
    pub server: ServerId,
    pub base_id: i64,
    pub base_name: String,
    pub mods: Vec<UsedMod>,
    pub updated_at: Timestamp,
}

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
    /// Files that are hard links.
    pub linked: u64,
    /// Files that are symbolic links (off Windows); the rest are copies.
    pub symlinked: u64,
    /// Files more than one mod provides.
    pub conflicts: u64,
    /// Base files the mods replace.
    pub replaced_base: u64,
    pub mods: Vec<UsedMod>,
    pub built_at: Timestamp,
}

impl InstanceRecord {
    /// Whether the instance was built from what the plan asks for now.
    pub fn matches(&self, plan: &InstancePlan) -> bool {
        self.base_id == plan.base_id
            && self
                .mods
                .iter()
                .map(|m| m.version_id)
                .eq(plan.mods.iter().map(|m| m.version_id))
    }
}

/// What a build reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewInstance {
    pub base_id: i64,
    /// Mod versions applied, in order.
    pub mods: Vec<i64>,
    pub path: PathBuf,
    /// The game folder the server runs from now.
    pub game_dir: PathBuf,
    pub files: u64,
    pub bytes: u64,
    pub linked: u64,
    pub symlinked: u64,
    pub conflicts: u64,
    pub replaced_base: u64,
}

#[derive(Serialize, Deserialize)]
struct Data {
    files: u64,
    bytes: u64,
    linked: u64,
    #[serde(default)]
    symlinked: u64,
    #[serde(default)]
    conflicts: u64,
    #[serde(default)]
    replaced_base: u64,
}

/// The mods of a plan (`plan_mods`) or an instance (`instance_mods`), in order.
fn used_mods(c: &Connection, table: &str, server: i64) -> Result<Vec<UsedMod>, StoreError> {
    let sql = format!(
        "SELECT v.id, m.id, m.slug, m.data, v.version FROM {table} u
         JOIN mod_versions v ON v.id = u.version_id JOIN mods m ON m.id = v.mod_id
         WHERE u.server_id = ?1 ORDER BY u.position"
    );
    let mut statement = c.prepare(&sql)?;
    let mut rows = statement.query([server])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let info: hd2sm_core::mods::ModInfo = from_json(&row.get::<_, String>(3)?)?;
        out.push(UsedMod {
            version_id: row.get(0)?,
            mod_id: row.get(1)?,
            slug: row.get(2)?,
            name: info.name,
            version: row.get(4)?,
        });
    }
    Ok(out)
}

fn write_mods(
    t: &Transaction<'_>,
    table: &str,
    server: i64,
    versions: &[i64],
) -> Result<(), StoreError> {
    t.execute(
        &format!("DELETE FROM {table} WHERE server_id = ?1"),
        [server],
    )?;
    let mut insert = t.prepare(&format!(
        "INSERT INTO {table} (server_id, position, version_id) VALUES (?1, ?2, ?3)"
    ))?;
    for (position, version) in versions.iter().enumerate() {
        insert.execute(params![server, position as i64, version])?;
    }
    Ok(())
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
        let server: i64 = row.get(0)?;
        let data: Data = from_json(&row.get::<_, String>(4)?)?;
        out.push(InstanceRecord {
            server: ServerId(server),
            base_id: row.get(1)?,
            base_name: row.get(2)?,
            path: PathBuf::from(row.get::<_, String>(3)?),
            files: data.files,
            bytes: data.bytes,
            linked: data.linked,
            symlinked: data.symlinked,
            conflicts: data.conflicts,
            replaced_base: data.replaced_base,
            mods: used_mods(c, "instance_mods", server)?,
            built_at: timestamp(row.get(5)?)?,
        });
    }
    Ok(out)
}

fn load_plan(c: &Connection, server: i64) -> Result<Option<InstancePlan>, StoreError> {
    let found = c
        .query_row(
            "SELECT p.base_id, b.name, p.updated_at FROM instance_plans p
             JOIN base_installs b ON b.id = p.base_id WHERE p.server_id = ?1",
            [server],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                ))
            },
        )
        .optional()?;
    let Some((base_id, base_name, updated_at)) = found else {
        return Ok(None);
    };
    Ok(Some(InstancePlan {
        server: ServerId(server),
        base_id,
        base_name,
        mods: used_mods(c, "plan_mods", server)?,
        updated_at: timestamp(updated_at)?,
    }))
}

/// The servers whose plan or instance uses one of these mod versions, by URL name.
pub(crate) fn version_users(c: &Connection, versions: &[i64]) -> Result<Vec<String>, StoreError> {
    let mut users = Vec::new();
    let mut statement = c.prepare(
        "SELECT DISTINCT s.slug FROM servers s WHERE s.id IN (
             SELECT server_id FROM plan_mods WHERE version_id = ?1
             UNION SELECT server_id FROM instance_mods WHERE version_id = ?1)
         ORDER BY s.slug",
    )?;
    for version in versions {
        let rows = statement.query_map([version], |row| row.get::<_, String>(0))?;
        for slug in rows {
            let slug = slug?;
            if !users.contains(&slug) {
                users.push(slug);
            }
        }
    }
    Ok(users)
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
                        symlinked: build.symlinked,
                        conflicts: build.conflicts,
                        replaced_base: build.replaced_base,
                    })?,
                    millis(now)
                ],
            )?;
            write_mods(&transaction, "instance_mods", server.0, &build.mods)?;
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

    /// What the server's instance should be built from, if that was ever said.
    pub async fn instance_plan(
        &self,
        server: ServerId,
    ) -> Result<Option<InstancePlan>, StoreError> {
        self.run(move |c, _| load_plan(c, server.0)).await
    }

    /// Sets what the server's instance should be built from: a base install and mod versions in order
    /// (each mod at most once).
    pub async fn set_instance_plan(
        &self,
        server: ServerId,
        base_id: i64,
        versions: Vec<i64>,
        now: Timestamp,
    ) -> Result<InstancePlan, StoreError> {
        self.run(move |c, _| {
            let transaction = c.transaction()?;
            let mut seen = Vec::new();
            for version in &versions {
                let found: Option<(i64, String)> = transaction
                    .query_row(
                        "SELECT m.id, m.slug FROM mod_versions v JOIN mods m ON m.id = v.mod_id
                         WHERE v.id = ?1",
                        [version],
                        |row| Ok((row.get(0)?, row.get(1)?)),
                    )
                    .optional()?;
                let Some((mod_id, slug)) = found else {
                    return Err(StoreError::NotFound(format!("mod version {version}")));
                };
                if seen.contains(&mod_id) {
                    return Err(StoreError::Invalid(format!(
                        "{slug} is in the list twice: choose one version"
                    )));
                }
                seen.push(mod_id);
            }
            let exists: bool = transaction.query_row(
                "SELECT EXISTS (SELECT 1 FROM servers WHERE id = ?1)",
                [server.0],
                |row| row.get(0),
            )?;
            if !exists {
                return Err(StoreError::NotFound(format!("server {}", server.0)));
            }
            let base: bool = transaction.query_row(
                "SELECT EXISTS (SELECT 1 FROM base_installs WHERE id = ?1)",
                [base_id],
                |row| row.get(0),
            )?;
            if !base {
                return Err(StoreError::NotFound(format!("base install {base_id}")));
            }
            transaction.execute(
                "INSERT INTO instance_plans (server_id, base_id, updated_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT (server_id) DO UPDATE SET base_id = excluded.base_id,
                     updated_at = excluded.updated_at",
                params![server.0, base_id, millis(now)],
            )?;
            write_mods(&transaction, "plan_mods", server.0, &versions)?;
            transaction.commit()?;
            load_plan(c, server.0)?
                .ok_or_else(|| StoreError::NotFound(format!("plan of server {}", server.0)))
        })
        .await
    }

    /// The servers whose plan or instance uses this mod version.
    pub async fn mod_version_users(&self, version_id: i64) -> Result<Vec<String>, StoreError> {
        self.run(move |c, _| version_users(c, &[version_id])).await
    }
}
