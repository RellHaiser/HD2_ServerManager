//! The mod library on disk (`docs/02-plan.md` §8.3, Phase 4c), shared by the admin API (uploads) and
//! `hd2sm mod` at the host.
//!
//! Layout under the library folder (`[paths] mods`, default `<data>\mods`):
//!
//! ```text
//! <mod>\<version>\files\       the server files, unpacked and read-only (instances link to them, 4d)
//! <mod>\<version>\mod.json     what was added, by whom, every file, what players need
//! <mod>\<version>\server.zip   when players need the same files: the package they download
//! <mod>\<version>\client.zip   when players need a package of their own
//! .uploads\<id>.zip / .dta     web uploads waiting to be added (swept after a day)
//! .staging\<id>\               a version being unpacked; moved into place once complete
//! ```
//!
//! A version is unpacked and checked in `.staging`, moved into place, and only then recorded; if the
//! store refuses it the folder is removed again. Executable content is accepted only when the caller
//! allows it (the host's CLI), and the version then lists those files.

use std::path::{Path, PathBuf};
use std::time::Duration;

use hd2sm_core::mods::{
    CLIENT_ZIP, ClientPackage, MOD_FILES_DIR, MOD_MANIFEST_FILE, MOD_MANIFEST_FORMAT, ModInfo,
    ModManifest, PackageLimits, SERVER_ZIP, check_https_url, check_mod_slug, check_mod_version,
};
use hd2sm_store::{ModRecord, ModVersionRecord, NewModVersion, Store, StoreError};
use hd2sm_win::files::{changes_denied, deny_changes, set_read_only};
use hd2sm_win::instances::remove_tree;
use hd2sm_win::packages::{self, PackageError, Unpacked};
use jiff::Timestamp;

/// Where a version's server files come from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    Zip(PathBuf),
    Folder(PathBuf),
    /// One `.dta` archive, put in the game's `Mods` folder under `name`.
    Dta {
        archive: PathBuf,
        name: String,
    },
}

/// What players get.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientChoice {
    None,
    /// The same files as the server.
    Server,
    /// A zip of their own.
    Zip(PathBuf),
    Url(String),
}

#[derive(Debug, Clone)]
pub struct AddVersion {
    pub slug: String,
    pub version: String,
    /// Required for a new mod; replaces the details of an existing one when given.
    pub info: Option<ModInfo>,
    pub notes: String,
    pub source: Source,
    pub client: ClientChoice,
    /// Accept executable content (only at the host).
    pub allow_executables: bool,
    /// A user name, or "host".
    pub added_by: String,
    /// The source and client zips are uploads: move them instead of copying, delete them when done.
    pub uploads: bool,
}

#[derive(Debug, thiserror::Error)]
pub enum LibraryError {
    #[error("{0}")]
    Package(#[from] PackageError),
    #[error("{0}")]
    Store(#[from] StoreError),
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    Exists(String),
    #[error("{path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

fn at(path: &Path) -> impl FnOnce(std::io::Error) -> LibraryError + '_ {
    move |source| LibraryError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// How long an upload waits to be added before it is swept away.
pub const UPLOAD_KEEP: Duration = Duration::from_secs(24 * 60 * 60);

/// The mod library folder.
#[derive(Debug, Clone)]
pub struct Library {
    root: PathBuf,
    limits: PackageLimits,
    /// One version added at a time: two adds of the same version must not both pass the check and then
    /// replace each other's folder (security review C1).
    adding: std::sync::Arc<tokio::sync::Mutex<()>>,
}

impl Library {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            limits: PackageLimits::default(),
            adding: std::sync::Arc::new(tokio::sync::Mutex::new(())),
        }
    }

    pub fn with_limits(mut self, limits: PackageLimits) -> Self {
        self.limits = limits;
        self
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn version_dir(&self, slug: &str, version: &str) -> PathBuf {
        self.root.join(slug).join(version)
    }

    fn uploads_dir(&self) -> PathBuf {
        self.root.join(".uploads")
    }

    /// A new upload's id and the file to write it to.
    pub fn new_upload(&self) -> std::io::Result<(String, PathBuf)> {
        let dir = self.uploads_dir();
        std::fs::create_dir_all(&dir)?;
        let id = crate::auth::new_token()[..32].to_owned();
        let path = dir.join(format!("{id}.zip"));
        Ok((id, path))
    }

    /// The file of an upload, if the id is well-formed and the upload exists: a zip (`<id>.zip`), or a
    /// `.dta` archive (`<id>.dta`, renamed so by [`Library::mark_dta`]).
    pub fn upload(&self, id: &str) -> Result<PathBuf, LibraryError> {
        let well_formed = id.len() == 32 && id.chars().all(|c| c.is_ascii_hexdigit());
        let found = ["zip", "dta"]
            .iter()
            .map(|extension| self.uploads_dir().join(format!("{id}.{extension}")))
            .find(|path| path.is_file());
        match found {
            Some(path) if well_formed => Ok(path),
            _ => Err(LibraryError::Invalid(format!(
                "no upload {id:?} (uploads are kept for a day)"
            ))),
        }
    }

    /// Renames an upload written by [`Library::new_upload`] to `<id>.dta`: it is a `.dta` archive.
    pub fn mark_dta(&self, upload: &Path) -> std::io::Result<PathBuf> {
        let renamed = upload.with_extension("dta");
        std::fs::rename(upload, &renamed)?;
        Ok(renamed)
    }

    /// Deletes uploads and unfinished versions older than [`UPLOAD_KEEP`]. Returns how many went.
    pub fn sweep(&self, now: std::time::SystemTime) -> usize {
        let mut removed = 0;
        for dir in [self.uploads_dir(), self.root.join(".staging")] {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let old = entry
                    .metadata()
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|modified| now.duration_since(modified).ok())
                    .is_some_and(|age| age > UPLOAD_KEEP);
                if !old {
                    continue;
                }
                let path = entry.path();
                // A link is removed as a link, never followed (security review C5).
                let is_dir = std::fs::symlink_metadata(&path)
                    .map(|m| m.is_dir())
                    .unwrap_or(false);
                let done = if is_dir {
                    remove_tree(&path)
                } else {
                    std::fs::remove_file(&path)
                };
                removed += usize::from(done.is_ok());
            }
        }
        removed
    }

    /// Unpacks, checks and records a version (see the module notes).
    pub async fn add_version(
        &self,
        store: &Store,
        request: AddVersion,
        now: Timestamp,
    ) -> Result<(ModRecord, ModVersionRecord), LibraryError> {
        let _adding = self.adding.lock().await;
        check_mod_slug(&request.slug).map_err(LibraryError::Invalid)?;
        check_mod_version(&request.version).map_err(LibraryError::Invalid)?;
        let info = request
            .info
            .clone()
            .map(|info| info.checked().map_err(LibraryError::Invalid))
            .transpose()?;
        if let ClientChoice::Url(url) = &request.client {
            check_https_url(url).map_err(LibraryError::Invalid)?;
        }
        match store.mod_by_slug(request.slug.clone()).await {
            Ok(existing) => {
                if store
                    .mod_version(existing.id, request.version.clone())
                    .await
                    .is_ok()
                {
                    return Err(LibraryError::Exists(format!(
                        "{} already has a version {}",
                        request.slug, request.version
                    )));
                }
            }
            Err(StoreError::NotFound(_)) if info.is_none() => {
                return Err(LibraryError::Invalid(format!(
                    "{} is a new mod: give it a name",
                    request.slug
                )));
            }
            Err(StoreError::NotFound(_)) => {}
            Err(error) => return Err(error.into()),
        }

        let staging = self
            .root
            .join(".staging")
            .join(&crate::auth::new_token()[..16]);
        std::fs::create_dir_all(&staging).map_err(at(&staging))?;
        let prepared = {
            let (staging, request, limits) = (staging.clone(), request.clone(), self.limits);
            tokio::task::spawn_blocking(move || prepare(&staging, &request, limits, now))
                .await
                .map_err(|e| LibraryError::Invalid(format!("stopped: {e}")))?
        };
        let (unpacked, client) = match prepared {
            Ok(done) => done,
            Err(error) => {
                let _ = remove_tree(&staging);
                return Err(error);
            }
        };

        let target = self.version_dir(&request.slug, &request.version);
        let placed = (|| {
            if target.exists() {
                // Left by an earlier attempt that never got recorded (the store has no such version).
                remove_version_dir(&target)?;
            }
            if let Some(parent) = target.parent() {
                std::fs::create_dir_all(parent).map_err(at(parent))?;
            }
            std::fs::rename(&staging, &target).map_err(at(&target))?;
            // Instances link these files: nothing may change them through a link (see `protect`).
            deny_changes(&target, true).map_err(at(&target))
        })();
        if let Err(error) = placed {
            let _ = remove_tree(&staging);
            let _ = remove_version_dir(&target);
            return Err(error);
        }
        let recorded = store
            .add_mod_version(
                request.slug.clone(),
                info,
                NewModVersion {
                    version: request.version.clone(),
                    notes: request.notes.clone(),
                    executable: unpacked.executable,
                    client,
                    added_by: request.added_by.clone(),
                    files: unpacked.files,
                },
                now,
            )
            .await;
        match recorded {
            Ok(done) => {
                if request.uploads {
                    for path in uploaded_files(&request) {
                        let _ = std::fs::remove_file(path);
                    }
                }
                Ok(done)
            }
            Err(error) => {
                let _ = remove_version_dir(&target);
                Err(error.into())
            }
        }
    }

    /// Deletes a version's folder and forgets it.
    pub async fn remove_version(
        &self,
        store: &Store,
        slug: &str,
        version: &str,
    ) -> Result<ModVersionRecord, LibraryError> {
        let record = store.mod_by_slug(slug.to_owned()).await?;
        let found = store.mod_version(record.id, version.to_owned()).await?;
        in_use(store, &[found.id]).await?;
        let dir = self.version_dir(&record.slug, &found.version);
        if dir.exists() {
            remove_version_dir(&dir)?;
        }
        store.delete_mod_version(found.id).await?;
        Ok(found)
    }

    /// Deletes every version of a mod and forgets it.
    pub async fn remove_mod(&self, store: &Store, slug: &str) -> Result<ModRecord, LibraryError> {
        let record = store.mod_by_slug(slug.to_owned()).await?;
        let versions: Vec<i64> = store
            .mod_versions(record.id)
            .await?
            .into_iter()
            .map(|v| v.id)
            .collect();
        in_use(store, &versions).await?;
        let dir = self.root.join(&record.slug);
        if dir.exists() {
            for entry in std::fs::read_dir(&dir).map_err(at(&dir))?.flatten() {
                if entry.file_type().is_ok_and(|t| t.is_dir()) {
                    remove_version_dir(&entry.path())?;
                }
            }
            remove_tree(&dir).map_err(at(&dir))?;
        }
        store.delete_mod(record.id).await?;
        Ok(record)
    }
}

/// Deletes a version's folder: first the entry denying changes (`protect`), which would refuse it.
fn remove_version_dir(dir: &Path) -> Result<(), LibraryError> {
    if changes_denied(dir) == Some(true) {
        deny_changes(dir, false).map_err(at(dir))?;
    }
    remove_tree(dir).map_err(at(dir))
}

/// Gives every recorded version's folder the entry denying Everyone changes, as a base install has
/// (`hd2sm_win::files::deny_changes`): instances link their files, and the read-only attribute alone
/// can be cleared by anyone. Versions added before the entry existed get it here (`hd2sm run` calls
/// this at start). Returns how many folders got it.
pub async fn protect(root: &Path, store: &Store) -> Result<usize, LibraryError> {
    let mut dirs = Vec::new();
    for record in store.mods().await? {
        for version in store.mod_versions(record.id).await? {
            dirs.push(root.join(&record.slug).join(&version.version));
        }
    }
    tokio::task::spawn_blocking(move || {
        let mut done = 0;
        for dir in dirs {
            if dir.is_dir() && changes_denied(&dir) == Some(false) {
                deny_changes(&dir, true).map_err(at(&dir))?;
                done += 1;
            }
        }
        Ok(done)
    })
    .await
    .map_err(|e| LibraryError::Invalid(format!("stopped: {e}")))?
}

/// Refuses while servers use any of these versions (checked before files are deleted).
async fn in_use(store: &Store, versions: &[i64]) -> Result<(), LibraryError> {
    let mut users: Vec<String> = Vec::new();
    for version in versions {
        for slug in store.mod_version_users(*version).await? {
            if !users.contains(&slug) {
                users.push(slug);
            }
        }
    }
    if users.is_empty() {
        Ok(())
    } else {
        Err(LibraryError::Exists(format!(
            "servers use it: {}; take it out of their mods and rebuild them first",
            users.join(", ")
        )))
    }
}

fn uploaded_files(request: &AddVersion) -> Vec<&Path> {
    let mut files = Vec::new();
    match &request.source {
        Source::Zip(path) | Source::Dta { archive: path, .. } => files.push(path.as_path()),
        Source::Folder(_) => {}
    }
    if let ClientChoice::Zip(path) = &request.client {
        files.push(path.as_path());
    }
    files
}

/// Moves or copies `from` to `to`.
fn take(from: &Path, to: &Path, moving: bool) -> Result<(), LibraryError> {
    if moving && std::fs::rename(from, to).is_ok() {
        return Ok(());
    }
    std::fs::copy(from, to).map(|_| ()).map_err(at(to))
}

/// Unpacks the server files and puts the players' package beside them, all under `staging`.
fn prepare(
    staging: &Path,
    request: &AddVersion,
    limits: PackageLimits,
    now: Timestamp,
) -> Result<(Unpacked, ClientPackage), LibraryError> {
    let files_dir = staging.join(MOD_FILES_DIR);
    let unpacked = match &request.source {
        Source::Zip(zip) => {
            packages::unzip(zip, Some(&files_dir), limits, request.allow_executables)?
        }
        Source::Folder(folder) => {
            if !folder.is_dir() {
                return Err(LibraryError::Invalid(format!(
                    "{} is not a folder",
                    folder.display()
                )));
            }
            packages::copy_folder(folder, &files_dir, limits, request.allow_executables)?
        }
        Source::Dta { archive, name } => packages::copy_dta(archive, name, &files_dir, limits)?,
    };
    let client = match &request.client {
        ClientChoice::None => ClientPackage::None,
        ClientChoice::Url(url) => ClientPackage::Url { url: url.clone() },
        ClientChoice::Server => {
            let zip = staging.join(SERVER_ZIP);
            match &request.source {
                Source::Zip(source) => take(source, &zip, request.uploads)?,
                Source::Folder(_) | Source::Dta { .. } => {
                    packages::write_zip(&files_dir, &unpacked.files, &zip)?;
                }
            }
            let (size, sha256) = packages::hash_file(&zip).map_err(at(&zip))?;
            ClientPackage::Server { size, sha256 }
        }
        ClientChoice::Zip(source) => {
            packages::unzip(source, None, limits, request.allow_executables)?;
            let zip = staging.join(CLIENT_ZIP);
            take(source, &zip, request.uploads)?;
            let (size, sha256) = packages::hash_file(&zip).map_err(at(&zip))?;
            ClientPackage::Zip { size, sha256 }
        }
    };
    set_read_only(&files_dir, &unpacked.files, true).map_err(at(&files_dir))?;
    let manifest = ModManifest {
        format: MOD_MANIFEST_FORMAT,
        slug: request.slug.clone(),
        version: request.version.clone(),
        added_at: now,
        added_by: request.added_by.clone(),
        executable: unpacked.executable.clone(),
        client: client.clone(),
        files: unpacked.files.clone(),
    };
    let path = staging.join(MOD_MANIFEST_FILE);
    let json =
        serde_json::to_vec_pretty(&manifest).map_err(|e| LibraryError::Invalid(e.to_string()))?;
    std::fs::write(&path, json).map_err(at(&path))?;
    Ok((unpacked, client))
}
