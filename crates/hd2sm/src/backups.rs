//! Backups (`docs/02-plan.md` §14, Phase 6a). A backup is a zip holding a consistent copy of the database,
//! `hd2sm.toml` and the exe profiles file (when there are), and `manifest.json`: what made it, when, the
//! schema, and each file's size and SHA-256. `hd2sm backup` writes one by hand, `hd2sm run` one a day,
//! and opening a database whose schema is about to be updated writes one first. `hd2sm backup list` and
//! `hd2sm restore` read them back.
//!
//! In the data folder's `backups`, named by the manager's local time:
//!
//! | Name | Made | Deleted by hd2sm |
//! |---|---|---|
//! | `daily-<time>.zip` | by `hd2sm run` at `[backup] daily_at` (and soon after a start when the newest is over a day old) | beyond the newest `[backup] keep` |
//! | `manual-<time>.zip` | `hd2sm backup` | never |
//! | `pre-schema-<n>-<time>.zip` | before the schema goes past `n` | never |
//! | `replaced-<time>.zip` | by `hd2sm restore`: what it replaced | never |
//!
//! Passwords, TOTP secrets and other sealed values are encrypted with the computer's DPAPI key on Windows,
//! and elsewhere with the key in the data folder's `hd2sm.key`, which backups do not hold: a backup
//! restored on another computer cannot read them, unless that key file is copied along (the manifest names
//! the computer it was made on).

use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, bail};
use hd2sm_store::Store;
use jiff::civil::Time;
use jiff::tz::TimeZone;
use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::config::Settings;

/// `manifest.json`'s `format`.
pub const FORMAT: &str = "hd2sm-backup";
const FORMAT_VERSION: u32 = 1;
const MANIFEST: &str = "manifest.json";
const DATABASE: &str = "hd2sm.sqlite";
const CONFIG: &str = "hd2sm.toml";
const EXE_PROFILES: &str = "exe_profiles.toml";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Daily,
    Manual,
    /// The database as it was before its schema was updated.
    PreMigration,
    /// What a restore replaced.
    Replaced,
}

impl Kind {
    fn prefix(self, schema: usize) -> String {
        match self {
            Self::Daily => "daily".into(),
            Self::Manual => "manual".into(),
            Self::PreMigration => format!("pre-schema-{schema}"),
            Self::Replaced => "replaced".into(),
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Daily => "daily",
            Self::Manual => "by hand",
            Self::PreMigration => "before a schema update",
            Self::Replaced => "replaced by a restore",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestFile {
    pub name: String,
    pub size: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub format: String,
    pub format_version: u32,
    pub kind: Kind,
    pub created_at: Timestamp,
    pub hd2sm_version: String,
    /// The database's schema version.
    pub schema: usize,
    /// The computer it was made on: sealed values only open there (or, off Windows, with its key file).
    pub computer: Option<String>,
    pub files: Vec<ManifestFile>,
}

impl Manifest {
    fn file(&self, name: &str) -> Option<&ManifestFile> {
        self.files.iter().find(|f| f.name == name)
    }
}

/// Where the database copy comes from.
pub enum Source<'a> {
    /// An open store (stays in use).
    Store(&'a Store),
    /// A database file, copied as it is (before its schema is updated, or before a restore).
    File(&'a Path),
}

fn computer() -> Option<String> {
    std::env::var("COMPUTERNAME")
        .ok()
        .filter(|name| !name.trim().is_empty())
}

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// `<prefix>-<local time>.zip` that does not exist yet.
fn free_name(dir: &Path, prefix: &str, at: Timestamp, tz: &TimeZone) -> PathBuf {
    let stamp = at
        .to_zoned(tz.clone())
        .strftime("%Y%m%d-%H%M%S")
        .to_string();
    let mut candidate = dir.join(format!("{prefix}-{stamp}.zip"));
    let mut n = 2;
    while candidate.exists() {
        candidate = dir.join(format!("{prefix}-{stamp}-{n}.zip"));
        n += 1;
    }
    candidate
}

/// Writes a backup; `out` names the file, else it goes to the backups folder. Returns the file.
pub async fn write(
    settings: &Settings,
    source: Source<'_>,
    kind: Kind,
    out: Option<PathBuf>,
) -> anyhow::Result<PathBuf> {
    let dir = settings.backups_dir();
    fs::create_dir_all(&dir).with_context(|| format!("cannot create {}", dir.display()))?;
    let now = Timestamp::now();
    let copy = dir.join(format!(
        ".copy-{}-{}.sqlite",
        std::process::id(),
        now.as_nanosecond()
    ));
    let copied = match source {
        Source::Store(store) => store.backup_to(copy.clone()).await,
        Source::File(path) => hd2sm_store::copy_database(path, &copy).await,
    };
    let result = async {
        copied.context("copying the database failed")?;
        let schema = hd2sm_store::schema_version_of(&copy).await?.unwrap_or(0);
        let target = match out {
            Some(out) => {
                if out.exists() {
                    bail!("{} already exists", out.display());
                }
                out
            }
            None => free_name(&dir, &kind.prefix(schema), now, &TimeZone::system()),
        };
        let mut files = vec![(DATABASE.to_owned(), copy.clone())];
        if settings.config_file.is_file() {
            files.push((CONFIG.to_owned(), settings.config_file.clone()));
        }
        if let Some(profiles) = settings.exe_profiles.as_ref().filter(|p| p.is_file()) {
            files.push((EXE_PROFILES.to_owned(), profiles.clone()));
        }
        let manifest = Manifest {
            format: FORMAT.into(),
            format_version: FORMAT_VERSION,
            kind,
            created_at: now,
            hd2sm_version: env!("CARGO_PKG_VERSION").into(),
            schema,
            computer: computer(),
            files: Vec::new(),
        };
        let written = target.clone();
        tokio::task::spawn_blocking(move || write_zip(&written, manifest, &files))
            .await
            .context("the backup task failed")??;
        Ok(target)
    }
    .await;
    let _ = fs::remove_file(&copy);
    result
}

fn write_zip(
    target: &Path,
    mut manifest: Manifest,
    files: &[(String, PathBuf)],
) -> anyhow::Result<()> {
    let partial = target.with_extension("zip.partial");
    let result = (|| {
        let file = fs::File::create(&partial)
            .with_context(|| format!("cannot create {}", partial.display()))?;
        let mut zip = zip::ZipWriter::new(std::io::BufWriter::new(file));
        for (name, path) in files {
            let mut input =
                fs::File::open(path).with_context(|| format!("cannot read {}", path.display()))?;
            let large = input.metadata()?.len() >= u64::from(u32::MAX);
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated)
                .large_file(large);
            zip.start_file(name.as_str(), options)?;
            let mut hasher = Sha256::new();
            let mut size = 0u64;
            let mut buffer = vec![0u8; 64 * 1024];
            loop {
                let read = input.read(&mut buffer)?;
                if read == 0 {
                    break;
                }
                hasher.update(&buffer[..read]);
                zip.write_all(&buffer[..read])?;
                size += read as u64;
            }
            manifest.files.push(ManifestFile {
                name: name.clone(),
                size,
                sha256: to_hex(&hasher.finalize()),
            });
        }
        zip.start_file(
            MANIFEST,
            zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated),
        )?;
        zip.write_all(&serde_json::to_vec_pretty(&manifest)?)?;
        let mut writer = zip.finish()?;
        writer.flush()?;
        writer
            .into_inner()
            .map_err(|e| e.into_error())?
            .sync_all()?;
        fs::rename(&partial, target)
            .with_context(|| format!("cannot write {}", target.display()))?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&partial);
    }
    result
}

type Archive = zip::ZipArchive<std::io::BufReader<fs::File>>;

fn open_archive(path: &Path) -> anyhow::Result<(Archive, Manifest)> {
    let file = fs::File::open(path).with_context(|| format!("cannot open {}", path.display()))?;
    let mut archive = zip::ZipArchive::new(std::io::BufReader::new(file))
        .with_context(|| format!("{} is not a zip file", path.display()))?;
    let manifest: Manifest = {
        let mut entry = archive.by_name(MANIFEST).map_err(|_| {
            anyhow::anyhow!("{} is not an hd2sm backup (no manifest)", path.display())
        })?;
        if entry.size() > 1024 * 1024 {
            bail!("{}: the manifest is too large", path.display());
        }
        let mut text = Vec::new();
        entry.read_to_end(&mut text)?;
        serde_json::from_slice(&text)
            .map_err(|_| anyhow::anyhow!("{} is not an hd2sm backup", path.display()))?
    };
    if manifest.format != FORMAT {
        bail!("{} is not an hd2sm backup", path.display());
    }
    if manifest.format_version > FORMAT_VERSION {
        bail!(
            "{} was written by a newer hd2sm ({}): this one cannot read it",
            path.display(),
            manifest.hd2sm_version
        );
    }
    Ok((archive, manifest))
}

/// The manifest of a backup file.
pub fn read_manifest(path: &Path) -> anyhow::Result<Manifest> {
    open_archive(path).map(|(_, manifest)| manifest)
}

/// Extracts one file of a backup to `to` (which must not exist), checking its size and SHA-256 against
/// the manifest.
fn extract(
    archive: &mut Archive,
    manifest: &Manifest,
    name: &str,
    to: &Path,
) -> anyhow::Result<()> {
    let expected = manifest
        .file(name)
        .with_context(|| format!("the backup has no {name}"))?;
    let mut entry = archive.by_name(name).with_context(|| {
        format!("the backup's manifest lists {name}, but the zip does not hold it")
    })?;
    let result = (|| {
        let mut output = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(to)
            .with_context(|| format!("cannot create {}", to.display()))?;
        let mut hasher = Sha256::new();
        let mut size = 0u64;
        let mut buffer = vec![0u8; 64 * 1024];
        loop {
            let read = entry.read(&mut buffer)?;
            if read == 0 {
                break;
            }
            size += read as u64;
            if size > expected.size {
                bail!("{name} in the backup is larger than its manifest says");
            }
            hasher.update(&buffer[..read]);
            output.write_all(&buffer[..read])?;
        }
        output.sync_all()?;
        if size != expected.size || to_hex(&hasher.finalize()) != expected.sha256 {
            bail!("{name} in the backup does not match its manifest: the file is damaged");
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(to);
    }
    result
}

/// A backup in the folder.
pub struct Listed {
    pub file: PathBuf,
    pub size: u64,
    /// The manifest, or why it could not be read.
    pub manifest: Result<Manifest, String>,
}

/// The `.zip` files in the backups folder, by name.
pub fn list(dir: &Path) -> anyhow::Result<Vec<Listed>> {
    let mut out = Vec::new();
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(out),
        Err(error) => return Err(error).with_context(|| format!("cannot read {}", dir.display())),
    };
    for entry in entries {
        let entry = entry?;
        let path = entry.path();
        if path
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("zip"))
        {
            out.push(Listed {
                size: entry.metadata().map(|m| m.len()).unwrap_or(0),
                manifest: read_manifest(&path).map_err(|e| format!("{e:#}")),
                file: path,
            });
        }
    }
    out.sort_by(|a, b| a.file.cmp(&b.file));
    Ok(out)
}

fn daily_files(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("daily-") && n.ends_with(".zip"))
        })
        .collect();
    files.sort();
    files
}

/// Deletes the oldest daily backups beyond `keep`; returns what it deleted.
pub fn prune_daily(dir: &Path, keep: usize) -> anyhow::Result<Vec<PathBuf>> {
    let files = daily_files(dir);
    let excess = files.len().saturating_sub(keep.max(1));
    let mut deleted = Vec::new();
    for file in files.into_iter().take(excess) {
        fs::remove_file(&file).with_context(|| format!("cannot delete {}", file.display()))?;
        deleted.push(file);
    }
    Ok(deleted)
}

/// The next time of day `at` after `now`, in `tz` (a time skipped by daylight saving moves to just after
/// the gap).
pub fn next_daily(now: Timestamp, at: Time, tz: &TimeZone) -> Timestamp {
    let local = now.to_zoned(tz.clone());
    let mut date = local.date();
    for _ in 0..3 {
        if let Ok(candidate) = date.to_datetime(at).to_zoned(tz.clone())
            && candidate.timestamp() > now
        {
            return candidate.timestamp();
        }
        match date.tomorrow() {
            Ok(next) => date = next,
            Err(_) => break,
        }
    }
    now.checked_add(SignedDuration::from_hours(24))
        .unwrap_or(now)
}

/// Takes the daily backup and prunes old ones; logs what happened.
async fn take_daily(settings: &Settings, store: &Store) {
    match write(settings, Source::Store(store), Kind::Daily, None).await {
        Ok(file) => {
            tracing::info!("daily backup written: {}", file.display());
            match prune_daily(&settings.backups_dir(), settings.backup.keep) {
                Ok(deleted) => {
                    for file in deleted {
                        tracing::info!("old daily backup deleted: {}", file.display());
                    }
                }
                Err(error) => tracing::error!("deleting old daily backups failed: {error:#}"),
            }
        }
        Err(error) => tracing::error!("the daily backup failed: {error:#}"),
    }
}

/// How long ago the newest daily backup was written, by its file time.
fn newest_daily_age(dir: &Path) -> Option<Duration> {
    daily_files(dir)
        .iter()
        .filter_map(|p| fs::metadata(p).ok()?.modified().ok())
        .max()
        .and_then(|newest| newest.elapsed().ok())
}

/// `hd2sm run`'s daily backups: one at `[backup] daily_at` each day, and one a minute after the start
/// when the newest is over a day old (the computer was off at that time).
pub async fn daily(settings: Settings, store: Store) {
    let Some(at) = settings.backup.daily_at else {
        tracing::info!("daily backups are off ([backup] daily_at = \"off\")");
        return;
    };
    let tz = TimeZone::system();
    let stale = newest_daily_age(&settings.backups_dir())
        .is_none_or(|age| age > Duration::from_secs(26 * 3600));
    if stale {
        tokio::time::sleep(Duration::from_secs(60)).await;
        take_daily(&settings, &store).await;
    }
    loop {
        let next = next_daily(Timestamp::now(), at, &tz);
        // In steps, so a computer that slept does not push the backup back by its sleep.
        loop {
            let left = next.duration_since(Timestamp::now());
            if left <= SignedDuration::ZERO {
                break;
            }
            let step = left.min(SignedDuration::from_mins(10));
            tokio::time::sleep(step.unsigned_abs()).await;
        }
        take_daily(&settings, &store).await;
    }
}

/// What a restore did.
pub struct Restored {
    pub manifest: Manifest,
    /// The backup of the database it replaced, if there was one.
    pub replaced: Option<PathBuf>,
    /// Files of the configuration it restored.
    pub config_restored: Vec<PathBuf>,
    /// The backup has configuration files that were not restored (no `--with-config`).
    pub config_left: bool,
}

/// Puts a backup's database (and with `with_config` its `hd2sm.toml` and exe profiles) in place. Only
/// with `hd2sm run` stopped: the caller checks.
pub async fn restore(
    settings: &Settings,
    file: &Path,
    with_config: bool,
) -> anyhow::Result<Restored> {
    let path = file.to_owned();
    let (mut archive, manifest) = tokio::task::spawn_blocking(move || open_archive(&path))
        .await
        .context("the restore task failed")??;
    if manifest.schema > hd2sm_store::SCHEMA_VERSION {
        bail!(
            "the backup's database has schema {} (hd2sm {}); this hd2sm knows up to {}: restore it with \
             that version or newer",
            manifest.schema,
            manifest.hd2sm_version,
            hd2sm_store::SCHEMA_VERSION
        );
    }
    let database = settings.database();
    fs::create_dir_all(&settings.data_dir)?;
    let incoming = settings.data_dir.join("hd2sm.sqlite.restoring");
    let _ = fs::remove_file(&incoming);
    let (archive_back, manifest_back) = {
        let incoming = incoming.clone();
        let manifest = manifest.clone();
        tokio::task::spawn_blocking(move || {
            extract(&mut archive, &manifest, DATABASE, &incoming).map(|()| (archive, manifest))
        })
        .await
        .context("the restore task failed")??
    };
    let (mut archive, manifest) = (archive_back, manifest_back);
    let found = hd2sm_store::schema_version_of(&incoming).await;
    if !matches!(found, Ok(Some(schema)) if schema == manifest.schema) {
        let _ = fs::remove_file(&incoming);
        bail!(
            "the backup's database is not what its manifest says (schema {:?})",
            found.ok().flatten()
        );
    }
    let replaced = if database.exists() {
        Some(
            write(settings, Source::File(&database), Kind::Replaced, None)
                .await
                .context("backing up the current database first failed; nothing was changed")?,
        )
    } else {
        None
    };
    for suffix in ["", "-wal", "-shm"] {
        let path = PathBuf::from(format!("{}{suffix}", database.display()));
        if path.exists() {
            fs::remove_file(&path).with_context(|| {
                format!(
                    "cannot delete {} (the current database is backed up in {})",
                    path.display(),
                    replaced
                        .as_ref()
                        .map_or_else(|| "no file".into(), |p| p.display().to_string())
                )
            })?;
        }
    }
    fs::rename(&incoming, &database).with_context(|| {
        format!(
            "cannot move the restored database to {}",
            database.display()
        )
    })?;

    let mut config_restored = Vec::new();
    let has_config = manifest.file(CONFIG).is_some() || manifest.file(EXE_PROFILES).is_some();
    if with_config {
        let targets = [
            (CONFIG, Some(settings.config_file.clone())),
            (EXE_PROFILES, settings.exe_profiles.clone()),
        ];
        for (name, target) in targets {
            let (Some(_), Some(target)) = (manifest.file(name), target) else {
                continue;
            };
            let staging = target.with_extension("restoring");
            let _ = fs::remove_file(&staging);
            extract(&mut archive, &manifest, name, &staging)?;
            fs::rename(&staging, &target)
                .with_context(|| format!("cannot replace {}", target.display()))?;
            config_restored.push(target);
        }
    }
    Ok(Restored {
        manifest,
        replaced,
        config_restored,
        config_left: has_config && !with_config,
    })
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use hd2sm_core::model::GamePort;
    use hd2sm_core::secrets::PlainSealer;
    use hd2sm_store::NewServer;

    use super::*;

    fn settings(dir: &Path, extra: &str) -> Settings {
        let config = dir.join("hd2sm.toml");
        let text = format!("[paths]\ndata = \"data\"\n{extra}");
        fs::write(&config, &text).unwrap();
        Settings::parse(&text, &config).unwrap()
    }

    async fn store(settings: &Settings) -> Store {
        fs::create_dir_all(&settings.data_dir).unwrap();
        Store::open(settings.database(), Arc::new(PlainSealer))
            .await
            .unwrap()
    }

    async fn add_server(store: &Store, slug: &str, port: u16) {
        store
            .create_server(NewServer::new(
                slug,
                slug,
                GamePort::new(port).unwrap(),
                PathBuf::from("C:/game"),
            ))
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_backup_holds_the_database_config_and_a_manifest() {
        let dir = tempfile::tempdir().unwrap();
        let settings = settings(dir.path(), "");
        let store = store(&settings).await;
        add_server(&store, "alpha", 11001).await;
        let file = write(&settings, Source::Store(&store), Kind::Manual, None)
            .await
            .unwrap();
        let name = file.file_name().unwrap().to_str().unwrap().to_owned();
        assert!(
            name.starts_with("manual-") && name.ends_with(".zip"),
            "{name}"
        );
        let manifest = read_manifest(&file).unwrap();
        assert_eq!(manifest.kind, Kind::Manual);
        assert_eq!(manifest.schema, hd2sm_store::SCHEMA_VERSION);
        let names: Vec<&str> = manifest.files.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(names, [DATABASE, CONFIG]);
        assert!(
            manifest
                .files
                .iter()
                .all(|f| f.sha256.len() == 64 && f.size > 0)
        );
        let listed = list(&settings.backups_dir()).unwrap();
        assert_eq!(listed.len(), 1);
        assert!(listed[0].manifest.is_ok());
        assert!(
            fs::read_dir(settings.backups_dir())
                .unwrap()
                .flatten()
                .all(|e| e.path().extension().is_some_and(|x| x == "zip")),
            "no temporary files left"
        );
        // Not over an existing file.
        assert!(
            write(&settings, Source::Store(&store), Kind::Manual, Some(file))
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn an_old_database_is_backed_up_before_its_schema_is_updated() {
        let dir = tempfile::tempdir().unwrap();
        let settings = settings(dir.path(), "");
        fs::create_dir_all(&settings.data_dir).unwrap();
        hd2sm_store::create_at_schema(settings.database(), 11)
            .await
            .unwrap();
        let store = crate::app::open_store_with(&settings, Arc::new(PlainSealer))
            .await
            .unwrap();
        assert_eq!(
            store.schema_version().await.unwrap(),
            hd2sm_store::SCHEMA_VERSION
        );
        let listed = list(&settings.backups_dir()).unwrap();
        assert_eq!(listed.len(), 1);
        let name = listed[0].file.file_name().unwrap().to_str().unwrap();
        assert!(name.starts_with("pre-schema-11-"), "{name}");
        let manifest = listed[0].manifest.as_ref().unwrap();
        assert_eq!((manifest.kind, manifest.schema), (Kind::PreMigration, 11));
        drop(store);
        // Up to date: no more copies.
        crate::app::open_store_with(&settings, Arc::new(PlainSealer))
            .await
            .unwrap();
        assert_eq!(list(&settings.backups_dir()).unwrap().len(), 1);
        // A restore of it brings schema 11 back, to be updated (and backed up) at the next open.
        let restored = restore(&settings, &listed[0].file, false).await.unwrap();
        assert_eq!(restored.manifest.schema, 11);
        assert_eq!(
            hd2sm_store::schema_version_of(settings.database())
                .await
                .unwrap(),
            Some(11)
        );
    }

    #[test]
    fn the_run_lock_is_exclusive() {
        let dir = tempfile::tempdir().unwrap();
        let settings = settings(dir.path(), "");
        fs::create_dir_all(&settings.data_dir).unwrap();
        assert!(!crate::app::RunLock::held(&settings));
        let lock = crate::app::RunLock::acquire(&settings).unwrap();
        if cfg!(windows) {
            assert!(crate::app::RunLock::held(&settings));
            assert!(crate::app::RunLock::acquire(&settings).is_err());
        }
        drop(lock);
        assert!(!crate::app::RunLock::held(&settings));
    }

    #[tokio::test]
    async fn daily_backups_beyond_keep_go_and_others_stay() {
        let dir = tempfile::tempdir().unwrap();
        let backups = dir.path().join("backups");
        fs::create_dir_all(&backups).unwrap();
        for name in [
            "daily-20261101-043000.zip",
            "daily-20261102-043000.zip",
            "daily-20261103-043000.zip",
            "daily-20261104-043000.zip",
            "manual-20261101-120000.zip",
            "pre-schema-11-20261101-120000.zip",
            "replaced-20261101-120000.zip",
        ] {
            fs::write(backups.join(name), b"x").unwrap();
        }
        let deleted = prune_daily(&backups, 2).unwrap();
        let deleted: Vec<_> = deleted
            .iter()
            .map(|p| p.file_name().unwrap().to_str().unwrap().to_owned())
            .collect();
        assert_eq!(
            deleted,
            ["daily-20261101-043000.zip", "daily-20261102-043000.zip"]
        );
        let mut left: Vec<_> = fs::read_dir(&backups)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().into_string().unwrap())
            .collect();
        left.sort();
        assert_eq!(
            left,
            [
                "daily-20261103-043000.zip",
                "daily-20261104-043000.zip",
                "manual-20261101-120000.zip",
                "pre-schema-11-20261101-120000.zip",
                "replaced-20261101-120000.zip"
            ]
        );
    }

    #[test]
    fn the_next_daily_time() {
        let tz = TimeZone::get("America/Winnipeg").unwrap();
        let at = Time::constant(4, 30, 0, 0);
        let local = |s: &str| {
            s.parse::<jiff::civil::DateTime>()
                .unwrap()
                .to_zoned(tz.clone())
                .unwrap()
                .timestamp()
        };
        assert_eq!(
            next_daily(local("2026-11-12T03:00"), at, &tz),
            local("2026-11-12T04:30")
        );
        assert_eq!(
            next_daily(local("2026-11-12T04:30"), at, &tz),
            local("2026-11-13T04:30"),
            "not the same moment again"
        );
        // Spring forward in Berlin (02:00 → 03:00 on 28 March 2027): 02:30 does not exist that day, so
        // it runs just after the gap.
        let berlin = TimeZone::get("Europe/Berlin").unwrap();
        let in_berlin = |s: &str| {
            s.parse::<jiff::civil::DateTime>()
                .unwrap()
                .to_zoned(berlin.clone())
                .unwrap()
                .timestamp()
        };
        let gap = next_daily(
            in_berlin("2027-03-28T01:00"),
            Time::constant(2, 30, 0, 0),
            &berlin,
        );
        assert_eq!(gap.to_string(), "2027-03-28T01:30:00Z", "03:30 CEST");
    }

    #[tokio::test]
    async fn a_restore_puts_the_backup_back_and_keeps_what_it_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let settings = settings(dir.path(), "");
        let store = store(&settings).await;
        add_server(&store, "alpha", 11001).await;
        let file = write(&settings, Source::Store(&store), Kind::Manual, None)
            .await
            .unwrap();
        add_server(&store, "bravo", 11011).await;
        drop(store);
        fs::write(
            &settings.config_file,
            "[paths]\ndata = \"data\"\n# changed\n",
        )
        .unwrap();

        let restored = restore(&settings, &file, false).await.unwrap();
        assert!(restored.config_left, "the config was not asked for");
        assert!(restored.config_restored.is_empty());
        let replaced = restored.replaced.unwrap();
        assert_eq!(read_manifest(&replaced).unwrap().kind, Kind::Replaced);
        let store = Store::open(settings.database(), Arc::new(PlainSealer))
            .await
            .unwrap();
        let slugs: Vec<String> = store
            .servers()
            .await
            .unwrap()
            .into_iter()
            .map(|s| s.settings.slug)
            .collect();
        assert_eq!(slugs, ["alpha"], "bravo came after the backup");
        drop(store);
        assert!(
            fs::read_to_string(&settings.config_file)
                .unwrap()
                .contains("# changed")
        );

        // With the config.
        let restored = restore(&settings, &file, true).await.unwrap();
        assert_eq!(
            restored.config_restored,
            std::slice::from_ref(&settings.config_file)
        );
        assert!(
            !fs::read_to_string(&settings.config_file)
                .unwrap()
                .contains("# changed")
        );
    }

    #[tokio::test]
    async fn restores_refuse_foreign_damaged_and_newer_backups() {
        let dir = tempfile::tempdir().unwrap();
        let settings = settings(dir.path(), "");
        let store = store(&settings).await;
        let good = write(&settings, Source::Store(&store), Kind::Manual, None)
            .await
            .unwrap();
        drop(store);

        let rewrite = |name: &str, change: &dyn Fn(&mut Manifest, &mut Vec<u8>)| {
            let (mut archive, mut manifest) = open_archive(&good).unwrap();
            let mut database = Vec::new();
            archive
                .by_name(DATABASE)
                .unwrap()
                .read_to_end(&mut database)
                .unwrap();
            change(&mut manifest, &mut database);
            let path = dir.path().join(name);
            let mut zip = zip::ZipWriter::new(fs::File::create(&path).unwrap());
            let options = zip::write::SimpleFileOptions::default();
            zip.start_file(DATABASE, options).unwrap();
            zip.write_all(&database).unwrap();
            zip.start_file(MANIFEST, options).unwrap();
            zip.write_all(&serde_json::to_vec(&manifest).unwrap())
                .unwrap();
            zip.finish().unwrap();
            path
        };
        let error = |path: &Path| {
            let settings = settings.clone();
            let path = path.to_owned();
            async move {
                format!(
                    "{:#}",
                    restore(&settings, &path, false).await.err().unwrap()
                )
            }
        };
        let newer = rewrite("newer.zip", &|m, _| {
            m.schema = hd2sm_store::SCHEMA_VERSION + 1
        });
        assert!(error(&newer).await.contains("this hd2sm knows up to"));
        let damaged = rewrite("damaged.zip", &|_, db| db[200] ^= 0xFF);
        assert!(error(&damaged).await.contains("damaged"));
        let foreign = rewrite("foreign.zip", &|m, _| m.format = "something-else".into());
        assert!(error(&foreign).await.contains("not an hd2sm backup"));
        let plain = dir.path().join("plain.zip");
        let mut zip = zip::ZipWriter::new(fs::File::create(&plain).unwrap());
        zip.start_file("readme.txt", zip::write::SimpleFileOptions::default())
            .unwrap();
        zip.finish().unwrap();
        assert!(error(&plain).await.contains("no manifest"));
        let text = dir.path().join("text.zip");
        fs::write(&text, "hello").unwrap();
        assert!(error(&text).await.contains("not a zip"));
        assert!(
            !settings.data_dir.join("hd2sm.sqlite.restoring").exists(),
            "nothing half-restored left"
        );
        assert_eq!(
            hd2sm_store::schema_version_of(settings.database())
                .await
                .unwrap(),
            Some(hd2sm_store::SCHEMA_VERSION),
            "the database is untouched"
        );
    }
}
