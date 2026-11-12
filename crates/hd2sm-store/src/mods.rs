//! The mod library (`docs/02-plan.md` §8.3, Phase 4c): mods, their versions and every server file of each
//! version. The files themselves live under `<data>\mods\<mod>\<version>\` (written by
//! `hd2sm_web::mods`); `mod.json` there repeats what is stored here.

use hd2sm_core::instance::{FileEntry, total_bytes};
use hd2sm_core::mods::{ClientPackage, ModInfo, check_mod_slug, check_mod_version, top_level};
use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};

use crate::{Store, StoreError, from_json, millis, timestamp, to_json};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModRecord {
    pub id: i64,
    pub slug: String,
    pub info: ModInfo,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModVersionRecord {
    pub id: i64,
    pub mod_id: i64,
    pub version: String,
    pub files: u64,
    pub bytes: u64,
    /// Files that run code (only possible for versions added at the host).
    pub executable: Vec<String>,
    pub client: ClientPackage,
    pub notes: String,
    /// A user name, or "host".
    pub added_by: String,
    pub added_at: Timestamp,
    /// What the files are at a glance: each top-level name with the files under it.
    pub top_level: Vec<(String, usize)>,
}

/// A version to add, with its files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewModVersion {
    pub version: String,
    pub notes: String,
    pub executable: Vec<String>,
    pub client: ClientPackage,
    pub added_by: String,
    pub files: Vec<FileEntry>,
}

#[derive(Serialize, Deserialize)]
struct VersionData {
    files: u64,
    bytes: u64,
    executable: Vec<String>,
    client: ClientPackage,
    notes: String,
    added_by: String,
    #[serde(default)]
    top_level: Vec<(String, usize)>,
}

fn load_mods(
    c: &Connection,
    filter: &str,
    param: &dyn rusqlite::ToSql,
) -> Result<Vec<ModRecord>, StoreError> {
    let sql =
        format!("SELECT id, slug, data, created_at, updated_at FROM mods {filter} ORDER BY slug");
    let mut statement = c.prepare(&sql)?;
    let mut rows = if filter.is_empty() {
        statement.query([])?
    } else {
        statement.query([param])?
    };
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(ModRecord {
            id: row.get(0)?,
            slug: row.get(1)?,
            info: from_json(&row.get::<_, String>(2)?)?,
            created_at: timestamp(row.get(3)?)?,
            updated_at: timestamp(row.get(4)?)?,
        });
    }
    Ok(out)
}

fn load_versions(
    c: &Connection,
    filter: &str,
    params: &[&dyn rusqlite::ToSql],
) -> Result<Vec<ModVersionRecord>, StoreError> {
    let sql = format!(
        "SELECT id, mod_id, version, data, added_at FROM mod_versions {filter}
         ORDER BY added_at DESC, id DESC"
    );
    let mut statement = c.prepare(&sql)?;
    let mut rows = statement.query(params)?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let data: VersionData = from_json(&row.get::<_, String>(3)?)?;
        out.push(ModVersionRecord {
            id: row.get(0)?,
            mod_id: row.get(1)?,
            version: row.get(2)?,
            files: data.files,
            bytes: data.bytes,
            executable: data.executable,
            client: data.client,
            notes: data.notes,
            added_by: data.added_by,
            added_at: timestamp(row.get(4)?)?,
            top_level: data.top_level,
        });
    }
    Ok(out)
}

fn mod_by_slug(c: &Connection, slug: &str) -> Result<ModRecord, StoreError> {
    load_mods(c, "WHERE slug = ?1", &slug)?
        .pop()
        .ok_or_else(|| StoreError::NotFound(format!("mod {slug:?}")))
}

fn write_files(
    t: &Transaction<'_>,
    version_id: i64,
    files: &[FileEntry],
) -> Result<(), StoreError> {
    let mut insert = t.prepare(
        "INSERT INTO mod_files (version_id, path, size, sha256) VALUES (?1, ?2, ?3, ?4)",
    )?;
    for file in files {
        insert.execute(params![
            version_id,
            file.path,
            i64::try_from(file.size).unwrap_or(i64::MAX),
            file.sha256
        ])?;
    }
    Ok(())
}

impl Store {
    /// Adds a version, creating the mod on its first version (`info` is then required) or updating its
    /// details when `info` is given.
    pub async fn add_mod_version(
        &self,
        slug: String,
        info: Option<ModInfo>,
        version: NewModVersion,
        now: Timestamp,
    ) -> Result<(ModRecord, ModVersionRecord), StoreError> {
        check_mod_slug(&slug).map_err(StoreError::Invalid)?;
        check_mod_version(&version.version).map_err(StoreError::Invalid)?;
        let info = info
            .map(|i| i.checked().map_err(StoreError::Invalid))
            .transpose()?;
        self.run(move |c, _| {
            let transaction = c.transaction()?;
            let existing: Option<i64> = transaction
                .query_row("SELECT id FROM mods WHERE slug = ?1", [&slug], |row| row.get(0))
                .optional()?;
            let mod_id = match (existing, &info) {
                (Some(id), Some(info)) => {
                    transaction.execute(
                        "UPDATE mods SET data = ?1, updated_at = ?2 WHERE id = ?3",
                        params![to_json(info)?, millis(now), id],
                    )?;
                    id
                }
                (Some(id), None) => id,
                (None, Some(info)) => {
                    transaction.execute(
                        "INSERT INTO mods (slug, data, created_at, updated_at) VALUES (?1, ?2, ?3, ?3)",
                        params![slug, to_json(info)?, millis(now)],
                    )?;
                    transaction.last_insert_rowid()
                }
                (None, None) => {
                    return Err(StoreError::Invalid(format!(
                        "{slug} is a new mod: give it a name"
                    )));
                }
            };
            let data = VersionData {
                files: version.files.len() as u64,
                bytes: total_bytes(&version.files),
                executable: version.executable,
                client: version.client,
                notes: version.notes.trim().to_owned(),
                added_by: version.added_by,
                top_level: top_level(&version.files),
            };
            transaction.execute(
                "INSERT INTO mod_versions (mod_id, version, data, added_at) VALUES (?1, ?2, ?3, ?4)",
                params![mod_id, version.version, to_json(&data)?, millis(now)],
            )?;
            let version_id = transaction.last_insert_rowid();
            write_files(&transaction, version_id, &version.files)?;
            transaction.commit()?;
            let record = load_mods(c, "WHERE id = ?1", &mod_id)?
                .pop()
                .ok_or_else(|| StoreError::NotFound(format!("mod {mod_id}")))?;
            let added = load_versions(c, "WHERE id = ?1", &[&version_id])?
                .pop()
                .ok_or_else(|| StoreError::NotFound(format!("mod version {version_id}")))?;
            Ok((record, added))
        })
        .await
    }

    /// Every mod, by URL name.
    pub async fn mods(&self) -> Result<Vec<ModRecord>, StoreError> {
        self.run(|c, _| load_mods(c, "", &0)).await
    }

    pub async fn mod_by_slug(&self, slug: String) -> Result<ModRecord, StoreError> {
        self.run(move |c, _| mod_by_slug(c, &slug)).await
    }

    /// A mod's versions, newest first.
    pub async fn mod_versions(&self, mod_id: i64) -> Result<Vec<ModVersionRecord>, StoreError> {
        self.run(move |c, _| load_versions(c, "WHERE mod_id = ?1", &[&mod_id]))
            .await
    }

    /// One version of a mod (the version compares without case).
    pub async fn mod_version(
        &self,
        mod_id: i64,
        version: String,
    ) -> Result<ModVersionRecord, StoreError> {
        self.run(move |c, _| {
            load_versions(
                c,
                "WHERE mod_id = ?1 AND version = ?2",
                &[&mod_id, &version],
            )?
            .pop()
            .ok_or_else(|| StoreError::NotFound(format!("version {version:?}")))
        })
        .await
    }

    /// A version's server files, by path.
    pub async fn mod_files(&self, version_id: i64) -> Result<Vec<FileEntry>, StoreError> {
        self.run(move |c, _| {
            let mut statement = c.prepare(
                "SELECT path, size, sha256 FROM mod_files WHERE version_id = ?1 ORDER BY path COLLATE NOCASE",
            )?;
            let rows = statement.query_map([version_id], |row| {
                Ok(FileEntry {
                    path: row.get(0)?,
                    size: u64::try_from(row.get::<_, i64>(1)?).unwrap_or(0),
                    sha256: row.get(2)?,
                })
            })?;
            Ok(rows.collect::<Result<Vec<_>, _>>()?)
        })
        .await
    }

    /// Replaces a mod's details.
    pub async fn update_mod_info(
        &self,
        slug: String,
        info: ModInfo,
        now: Timestamp,
    ) -> Result<ModRecord, StoreError> {
        let info = info.checked().map_err(StoreError::Invalid)?;
        self.run(move |c, _| {
            let changed = c.execute(
                "UPDATE mods SET data = ?1, updated_at = ?2 WHERE slug = ?3",
                params![to_json(&info)?, millis(now), slug],
            )?;
            if changed == 0 {
                return Err(StoreError::NotFound(format!("mod {slug:?}")));
            }
            mod_by_slug(c, &slug)
        })
        .await
    }

    /// Forgets one version and its file list. Refused while a server's plan or instance uses it.
    pub async fn delete_mod_version(&self, version_id: i64) -> Result<(), StoreError> {
        self.run(move |c, _| {
            let users = crate::instances::version_users(c, &[version_id])?;
            if !users.is_empty() {
                return Err(StoreError::Conflict(format!(
                    "servers use it: {}; take it out of their mods and rebuild them first",
                    users.join(", ")
                )));
            }
            let changed = c.execute("DELETE FROM mod_versions WHERE id = ?1", [version_id])?;
            if changed == 0 {
                return Err(StoreError::NotFound(format!("mod version {version_id}")));
            }
            Ok(())
        })
        .await
    }

    /// Forgets a mod with all its versions. Refused while a server's plan or instance uses one of them.
    pub async fn delete_mod(&self, mod_id: i64) -> Result<(), StoreError> {
        self.run(move |c, _| {
            let versions: Vec<i64> = c
                .prepare("SELECT id FROM mod_versions WHERE mod_id = ?1")?
                .query_map([mod_id], |row| row.get(0))?
                .collect::<Result<_, _>>()?;
            let users = crate::instances::version_users(c, &versions)?;
            if !users.is_empty() {
                return Err(StoreError::Conflict(format!(
                    "servers use it: {}; take it out of their mods and rebuild them first",
                    users.join(", ")
                )));
            }
            let changed = c.execute("DELETE FROM mods WHERE id = ?1", [mod_id])?;
            if changed == 0 {
                return Err(StoreError::NotFound(format!("mod {mod_id}")));
            }
            Ok(())
        })
        .await
    }
}
