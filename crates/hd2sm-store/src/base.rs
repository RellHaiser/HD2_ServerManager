//! Base installs (`docs/02-plan.md` §8, Phase 4a): registered pristine game folders with the manifest of
//! every file in them. The record is kept as JSON beside its name and folder; the files have their own
//! table (a modded install has tens of thousands).

use std::path::PathBuf;

use hd2sm_core::instance::{
    BaseInstall, ExeFound, FileEntry, check_base_name, exe_kind_of, total_bytes,
};
use jiff::Timestamp;
use rusqlite::{Connection, Transaction, params};
use serde::{Deserialize, Serialize};

use crate::{Store, StoreError, from_json, millis, timestamp, to_json};

/// What is stored as JSON beside a base install's name and folder.
#[derive(Serialize, Deserialize)]
struct Data {
    exes: Vec<ExeFound>,
    files: u64,
    bytes: u64,
    protected: bool,
}

fn load(
    c: &Connection,
    sql_filter: &str,
    param: &dyn rusqlite::ToSql,
) -> Result<Vec<BaseInstall>, StoreError> {
    let sql = format!(
        "SELECT id, name, path, data, scanned_at, created_at FROM base_installs {sql_filter} ORDER BY name"
    );
    let mut statement = c.prepare(&sql)?;
    let mut rows = if sql_filter.is_empty() {
        statement.query([])?
    } else {
        statement.query([param])?
    };
    let mut bases = Vec::new();
    while let Some(row) = rows.next()? {
        let data: Data = from_json(&row.get::<_, String>(3)?)?;
        bases.push(BaseInstall {
            id: row.get(0)?,
            name: row.get(1)?,
            path: PathBuf::from(row.get::<_, String>(2)?),
            // An older scan may have recorded ones that do not run here, or that were renamed since.
            exes: data
                .exes
                .into_iter()
                .filter(|exe| exe_kind_of(&exe.file) == Some(exe.kind))
                .collect(),
            files: data.files,
            bytes: data.bytes,
            protected: data.protected,
            scanned_at: timestamp(row.get(4)?)?,
            created_at: timestamp(row.get(5)?)?,
        });
    }
    Ok(bases)
}

fn write_files(t: &Transaction<'_>, id: i64, files: &[FileEntry]) -> Result<(), StoreError> {
    t.execute("DELETE FROM base_files WHERE base_id = ?1", [id])?;
    let mut insert =
        t.prepare("INSERT INTO base_files (base_id, path, size, sha256) VALUES (?1, ?2, ?3, ?4)")?;
    for file in files {
        insert.execute(params![
            id,
            file.path,
            i64::try_from(file.size).unwrap_or(i64::MAX),
            file.sha256
        ])?;
    }
    Ok(())
}

fn data(exes: Vec<ExeFound>, files: &[FileEntry], protected: bool) -> Result<String, StoreError> {
    to_json(&Data {
        exes,
        files: files.len() as u64,
        bytes: total_bytes(files),
        protected,
    })
}

impl Store {
    /// Registers a base install with its manifest.
    pub async fn add_base_install(
        &self,
        name: String,
        path: PathBuf,
        exes: Vec<ExeFound>,
        files: Vec<FileEntry>,
        protected: bool,
        now: Timestamp,
    ) -> Result<BaseInstall, StoreError> {
        check_base_name(&name).map_err(StoreError::Invalid)?;
        let name = name.trim().to_owned();
        self.run(move |c, _| {
            let transaction = c.transaction()?;
            transaction.execute(
                "INSERT INTO base_installs (name, path, data, scanned_at, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?4)",
                params![
                    name,
                    path.to_string_lossy(),
                    data(exes, &files, protected)?,
                    millis(now)
                ],
            )?;
            let id = transaction.last_insert_rowid();
            write_files(&transaction, id, &files)?;
            transaction.commit()?;
            load(c, "WHERE id = ?1", &id)?
                .pop()
                .ok_or_else(|| StoreError::NotFound(format!("base install {id}")))
        })
        .await
    }

    pub async fn base_installs(&self) -> Result<Vec<BaseInstall>, StoreError> {
        self.run(|c, _| load(c, "", &0)).await
    }

    /// By name, ignoring case.
    pub async fn base_install(&self, name: String) -> Result<BaseInstall, StoreError> {
        self.run(move |c, _| {
            load(c, "WHERE name = ?1", &name)?
                .pop()
                .ok_or_else(|| StoreError::NotFound(format!("base install {name:?}")))
        })
        .await
    }

    /// The manifest, sorted by path.
    pub async fn base_files(&self, id: i64) -> Result<Vec<FileEntry>, StoreError> {
        self.run(move |c, _| {
            let mut statement = c.prepare(
                "SELECT path, size, sha256 FROM base_files WHERE base_id = ?1 ORDER BY path COLLATE NOCASE",
            )?;
            let rows = statement.query_map([id], |row| {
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

    /// Replaces the manifest after a new scan.
    pub async fn rescan_base_install(
        &self,
        id: i64,
        exes: Vec<ExeFound>,
        files: Vec<FileEntry>,
        protected: bool,
        now: Timestamp,
    ) -> Result<BaseInstall, StoreError> {
        self.run(move |c, _| {
            let transaction = c.transaction()?;
            let changed = transaction.execute(
                "UPDATE base_installs SET data = ?1, scanned_at = ?2 WHERE id = ?3",
                params![data(exes, &files, protected)?, millis(now), id],
            )?;
            if changed == 0 {
                return Err(StoreError::NotFound(format!("base install {id}")));
            }
            write_files(&transaction, id, &files)?;
            transaction.commit()?;
            load(c, "WHERE id = ?1", &id)?
                .pop()
                .ok_or_else(|| StoreError::NotFound(format!("base install {id}")))
        })
        .await
    }

    /// Forgets a base install (its files on disk are not touched). Refused while instances are built from
    /// it: they link to its files.
    pub async fn delete_base_install(&self, id: i64) -> Result<(), StoreError> {
        self.run(move |c, _| {
            let instances: i64 = c.query_row(
                "SELECT COUNT(*) FROM (SELECT server_id FROM instances WHERE base_id = ?1
                     UNION SELECT server_id FROM instance_plans WHERE base_id = ?1)",
                [id],
                |row| row.get(0),
            )?;
            if instances > 0 {
                return Err(StoreError::Conflict(format!(
                    "{instances} server instance(s) are built from it or planned to be; rebuild them from another base install first"
                )));
            }
            let changed = c.execute("DELETE FROM base_installs WHERE id = ?1", [id])?;
            if changed == 0 {
                return Err(StoreError::NotFound(format!("base install {id}")));
            }
            Ok(())
        })
        .await
    }
}
