//! Building and checking server instances (`docs/02-plan.md` §8.2, Phases 4b and 4d), shared by
//! `hd2sm instance …` at the host and the admin site's Instance tab.
//!
//! A build follows the server's plan: the base install's files, then each mod version's in order, a
//! later mod replacing an earlier file of the same path ([`plan_files`]). Files are hard links where the
//! volumes allow (base installs and mod files are read-only, so a server cannot change them through a
//! link), copies elsewhere. The new folder is checked file by file against what was recorded, swapped in
//! for the old one, described in `instance.json`, and the server is moved to it. Afterwards every profile's
//! rotation is checked against the new `mpmaplist.txt`.
//!
//! Callers make sure the server is stopped: the CLI refuses otherwise, the admin site's rebuild job stops
//! it first and starts it again afterwards.

use std::path::{Path, PathBuf};

use hd2sm_core::instance::{
    BaseInstall, Drift, FileEntry, FileSource, INSTANCE_GAME_DIR, INSTANCE_NEW_DIR, InstanceFile,
    MANIFEST_FILE, MANIFEST_FORMAT, Manifest, ManifestBase, ModRef, plan_files, total_bytes,
};
use hd2sm_core::maplist::parse_mpmaplist;
use hd2sm_core::maplist_check::MAP_LIST_FILE;
use hd2sm_core::model::ExeKind;
use hd2sm_core::mods::MOD_FILES_DIR;
use hd2sm_core::text::{decode_cp1252, encode_cp1252};
use hd2sm_store::{InstanceRecord, NewInstance, ServerRecord, Store, StoreError};
use hd2sm_win::exe_profile::to_hex;
use hd2sm_win::instances::{self as builder, BuildError, Placement, Source, join};
use jiff::Timestamp;
use sha2::{Digest, Sha256};

#[derive(Debug, thiserror::Error)]
pub enum InstanceError {
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    Store(#[from] StoreError),
    #[error("{0}")]
    Build(#[from] BuildError),
    #[error("{path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
}

fn at(path: &Path) -> impl FnOnce(std::io::Error) -> InstanceError + '_ {
    move |source| InstanceError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// "1 file" or "N files", with "comes"/"come" when `verb` is asked for.
pub fn files_phrase(count: u64, verb: bool) -> String {
    match (count, verb) {
        (1, false) => "1 file".into(),
        (1, true) => "1 file comes".into(),
        (n, false) => format!("{n} files"),
        (n, true) => format!("{n} files come"),
    }
}

/// What a build did.
#[derive(Debug, Clone)]
pub struct BuildReport {
    pub record: InstanceRecord,
    pub manifest: Manifest,
    /// How files were placed when not all as links ("copying: …").
    pub notes: Vec<String>,
    /// Profile rotations with maps the new `mpmaplist.txt` does not list.
    pub map_warnings: Vec<String>,
    /// The game folder the server ran from before.
    pub previous_game_dir: PathBuf,
    pub seconds: f64,
}

/// `inner` is `outer` or inside it (case-insensitive, as on Windows).
pub fn same_or_inside(inner: &Path, outer: &Path) -> bool {
    let norm = |p: &Path| {
        std::path::absolute(p)
            .unwrap_or_else(|_| p.to_path_buf())
            .to_string_lossy()
            .replace('/', "\\")
            .trim_end_matches('\\')
            .to_lowercase()
    };
    let (inner, outer) = (norm(inner), norm(outer));
    inner == outer || inner.starts_with(&format!("{outer}\\"))
}

/// Where instances are built, and where mod files come from.
#[derive(Debug, Clone)]
pub struct Builder {
    instances_dir: PathBuf,
    mods_dir: PathBuf,
}

impl Builder {
    pub fn new(instances_dir: PathBuf, mods_dir: PathBuf) -> Self {
        Self {
            instances_dir,
            mods_dir,
        }
    }

    pub fn instances_dir(&self) -> &Path {
        &self.instances_dir
    }

    pub fn instance_dir(&self, slug: &str) -> PathBuf {
        self.instances_dir.join(slug)
    }

    /// Builds the server's instance from its plan (see the module notes). The server must be stopped.
    pub async fn build(
        &self,
        store: &Store,
        server: &ServerRecord,
        copy: bool,
        progress: impl FnMut(usize, usize) + Send + 'static,
    ) -> Result<BuildReport, InstanceError> {
        let started = std::time::Instant::now();
        let slug = server.settings.slug.clone();
        let plan = store.instance_plan(server.id).await?.ok_or_else(|| {
            InstanceError::Invalid(format!(
                "{slug} has no base install chosen yet (hd2sm instance build {slug} --base <name>, or the Instance tab)"
            ))
        })?;
        let base = store.base_install(plan.base_name.clone()).await?;
        let exe = server.settings.exe;
        if !base.exes.iter().any(|found| found.kind == exe) {
            return Err(InstanceError::Invalid(format!(
                "{} has no {}, which {slug} runs",
                base.name,
                exe.exe_file_name()
            )));
        }
        let root = std::path::absolute(&self.instances_dir).map_err(at(&self.instances_dir))?;
        for other in store.base_installs().await? {
            if same_or_inside(&root, &other.path) || same_or_inside(&other.path, &root) {
                return Err(InstanceError::Invalid(format!(
                    "the instances folder {} overlaps the base install {} ({}); set paths.instances in hd2sm.toml",
                    root.display(),
                    other.name,
                    other.path.display()
                )));
            }
        }
        std::fs::create_dir_all(&root).map_err(at(&root))?;
        let mut notes = Vec::new();
        let placement = self.placement(&base, &root, copy, !plan.mods.is_empty(), &mut notes)?;

        let base_files = store.base_files(base.id).await?;
        let mut mods = Vec::new();
        for used in &plan.mods {
            mods.push((
                ModRef {
                    slug: used.slug.clone(),
                    version: used.version.clone(),
                },
                store.mod_files(used.version_id).await?,
            ));
        }
        let mut files = plan_files(&base_files, &mods);
        let own_list = store.map_list(server.id).await?;
        if own_list.is_some() {
            files.leave_out(MAP_LIST_FILE);
            notes.push(format!(
                "{MAP_LIST_FILE} is the server's own (its Map list tab)"
            ));
        }
        let sources: Vec<Source> = files
            .files
            .iter()
            .map(|planned| Source {
                from: match &planned.source {
                    FileSource::Base => join(&base.path, &planned.file.path),
                    FileSource::Mod(m) => join(
                        &self
                            .mods_dir
                            .join(&m.slug)
                            .join(&m.version)
                            .join(MOD_FILES_DIR),
                        &planned.file.path,
                    ),
                    // plan_files takes nothing from the server itself.
                    FileSource::Server => PathBuf::new(),
                },
                own_file: own_file(&planned.file.path),
                file: planned.file.clone(),
                label: planned.source.label(),
            })
            .collect();
        let dir = root.join(&slug);
        let placed = {
            let dir = dir.clone();
            tokio::task::spawn_blocking(move || builder::build(&sources, &dir, placement, progress))
                .await
                .map_err(|e| InstanceError::Invalid(format!("the build stopped: {e}")))??
        };
        let now = Timestamp::now();
        let mut manifest = Manifest {
            format: MANIFEST_FORMAT,
            server: slug.clone(),
            base: ManifestBase {
                id: base.id,
                name: base.name.clone(),
                path: base.path.clone(),
                scanned_at: base.scanned_at,
            },
            mods: mods.iter().map(|(m, _)| m.clone()).collect(),
            conflicts: files.conflicts.clone(),
            replaced_base: files.replaced_base,
            built_at: now,
            files: placed
                .into_iter()
                .zip(files.files)
                .map(|(placed, planned)| InstanceFile {
                    file: placed.file,
                    source: planned.source,
                    linked: placed.linked,
                    symlinked: placed.symlinked,
                })
                .collect(),
        };
        if let Some(own) = own_list {
            let bytes = encode_cp1252(&own.text);
            let path = dir.join(INSTANCE_NEW_DIR).join(MAP_LIST_FILE);
            std::fs::write(&path, &bytes).map_err(at(&path))?;
            manifest.set_file(list_entry(&bytes, FileSource::Server));
        }
        {
            let (target, manifest) = (dir.clone(), manifest.clone());
            tokio::task::spawn_blocking(move || -> std::io::Result<()> {
                builder::swap(&target)?;
                write_manifest(&target, &manifest)?;
                builder::finish(&target)
            })
            .await
            .map_err(|e| InstanceError::Invalid(format!("stopped: {e}")))?
            .map_err(|source| {
                InstanceError::Invalid(format!(
                    "cannot put the new game folder in place in {}: {source}. The server's folder is as it was. Something has a file or the folder open: try again in a minute (a program started from the folder, such as DirectPlay's dpnsvr.exe, keeps it open while it runs)",
                    dir.display()
                ))
            })?;
        }
        let game_dir = dir.join(INSTANCE_GAME_DIR);
        let entries = manifest.entries();
        let record = store
            .save_instance(
                server.id,
                NewInstance {
                    base_id: base.id,
                    mods: plan.mods.iter().map(|m| m.version_id).collect(),
                    path: dir.clone(),
                    game_dir: game_dir.clone(),
                    files: entries.len() as u64,
                    bytes: total_bytes(&entries),
                    linked: manifest.linked() as u64,
                    symlinked: manifest.symlinked() as u64,
                    conflicts: manifest.conflicts.len() as u64,
                    replaced_base: manifest.replaced_base as u64,
                },
                now,
            )
            .await?;
        let map_warnings = map_warnings(store, server, &game_dir).await?;
        Ok(BuildReport {
            record,
            manifest,
            notes,
            map_warnings,
            previous_game_dir: server.settings.game_dir.clone(),
            seconds: started.elapsed().as_secs_f64(),
        })
    }

    /// Links when the base and the instances folder share a volume that can link (off Windows, always:
    /// symbolic links where hard links cannot be made).
    fn placement(
        &self,
        base: &BaseInstall,
        root: &Path,
        copy: bool,
        with_mods: bool,
        notes: &mut Vec<String>,
    ) -> Result<Placement, InstanceError> {
        if copy {
            notes.push("copying every file, as asked".into());
            return Ok(Placement::Copy);
        }
        let from = builder::volume(&base.path).map_err(at(&base.path))?;
        let to = builder::volume(root).map_err(at(root))?;
        // Off Windows a file that cannot be hard-linked gets a symbolic link instead (builder::place).
        if !cfg!(windows) {
            if from.id != to.id {
                notes.push(format!(
                    "{} and {} are on different volumes: read-only files get symbolic links instead of hard links",
                    base.path.display(),
                    root.display()
                ));
            }
            return Ok(Placement::Link);
        }
        if with_mods
            && builder::volume(&self.mods_dir)
                .map(|mods| mods.id != to.id)
                .unwrap_or(false)
        {
            notes.push(format!(
                "mod files are copied: the mod library {} is on another volume than {} (set paths.mods in hd2sm.toml to link them)",
                self.mods_dir.display(),
                root.display()
            ));
        }
        if from.id != to.id {
            notes.push(format!(
                "copying every file: {} and {} are on different volumes (set paths.instances in hd2sm.toml to a folder on the base's volume to link instead)",
                base.path.display(),
                root.display()
            ));
            Ok(Placement::Copy)
        } else if !from.hard_links {
            notes.push(format!(
                "copying every file: the volume of {} cannot hard-link ({})",
                base.path.display(),
                from.file_system.as_deref().unwrap_or("unknown file system")
            ));
            Ok(Placement::Copy)
        } else {
            Ok(Placement::Link)
        }
    }

    /// The map list the server's instance has without one of its own: the last mod's that provides one,
    /// else the base install's. `None` when none does.
    pub async fn inherited_map_list(
        &self,
        store: &Store,
        instance: &InstanceRecord,
    ) -> Result<Option<InheritedList>, InstanceError> {
        let base = store.base_install(instance.base_name.clone()).await?;
        let mut places: Vec<(PathBuf, FileSource)> = instance
            .mods
            .iter()
            .rev()
            .map(|m| {
                (
                    self.mods_dir
                        .join(&m.slug)
                        .join(&m.version)
                        .join(MOD_FILES_DIR),
                    FileSource::Mod(ModRef {
                        slug: m.slug.clone(),
                        version: m.version.clone(),
                    }),
                )
            })
            .collect();
        places.push((base.path, FileSource::Base));
        tokio::task::spawn_blocking(move || {
            for (folder, source) in places {
                let path = folder.join(MAP_LIST_FILE);
                match std::fs::read(&path) {
                    Ok(bytes) => {
                        return Ok(Some(InheritedList {
                            sha256: to_hex(&Sha256::digest(&bytes).into()),
                            bytes,
                            source,
                        }));
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                    Err(error) => return Err(at(&path)(error)),
                }
            }
            Ok(None)
        })
        .await
        .map_err(|e| InstanceError::Invalid(format!("stopped: {e}")))?
    }

    /// Puts a map list into the server's built game folder as a file of its own and records that in
    /// `instance.json`. The server may run: it reads the list only when it starts.
    pub async fn place_map_list(
        &self,
        store: &Store,
        instance: &InstanceRecord,
        bytes: Vec<u8>,
        source: FileSource,
    ) -> Result<(), InstanceError> {
        let folder = instance.path.clone();
        let manifest = tokio::task::spawn_blocking(move || -> Result<Manifest, InstanceError> {
            let mut manifest = read_manifest(&folder)?;
            let game = folder.join(INSTANCE_GAME_DIR);
            builder::replace_file(&folder, &game, MAP_LIST_FILE, &bytes)
                .map_err(at(&game.join(MAP_LIST_FILE)))?;
            manifest.set_file(list_entry(&bytes, source));
            write_manifest(&folder, &manifest).map_err(at(&folder.join(MANIFEST_FILE)))?;
            Ok(manifest)
        })
        .await
        .map_err(|e| InstanceError::Invalid(format!("stopped: {e}")))??;
        let entries = manifest.entries();
        store
            .set_instance_counts(
                instance.server,
                entries.len() as u64,
                total_bytes(&entries),
                manifest.linked() as u64,
                manifest.symlinked() as u64,
            )
            .await?;
        Ok(())
    }

    /// Re-reads every file of the server's instance and compares it with `instance.json`.
    pub async fn verify(
        &self,
        store: &Store,
        server: &ServerRecord,
    ) -> Result<(Manifest, Drift), InstanceError> {
        let slug = &server.settings.slug;
        let instance = store.instance(server.id).await?.ok_or_else(|| {
            InstanceError::Invalid(format!("{slug} has no instance yet: build it first"))
        })?;
        let manifest = read_manifest(&instance.path)?;
        let game = instance.path.join(INSTANCE_GAME_DIR);
        let scan = {
            let folder = game.clone();
            // The build's symbolic links are followed; any other link is reported.
            let links: std::collections::HashSet<String> = manifest
                .files
                .iter()
                .filter(|f| f.symlinked)
                .map(|f| f.file.path.clone())
                .collect();
            tokio::task::spawn_blocking(move || {
                hd2sm_win::files::scan_following(&folder, |path| links.contains(path), |_| {})
            })
            .await
            .map_err(|e| InstanceError::Invalid(format!("stopped: {e}")))?
            .map_err(at(&game))?
        };
        if !scan.skipped.is_empty() {
            return Err(InstanceError::Invalid(format!(
                "{} has links or special files: {}",
                game.display(),
                scan.skipped.join(", ")
            )));
        }
        let drift = manifest.drift(&scan.files);
        Ok((manifest, drift))
    }
}

/// Whether a file must be the instance's own, never a symbolic link (see `Source::own_file`): the
/// server's executable, and the libraries beside it, which find their own folder (and the settings
/// there) through the file they were loaded from.
fn own_file(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    !path.contains('/')
        && ([ExeKind::SabreSquadron, ExeKind::Hd2]
            .iter()
            .any(|kind| lower == kind.exe_file_name().to_ascii_lowercase())
            || lower.ends_with(".so")
            || lower.contains(".so."))
}

/// The map list an instance gets from its mods or base install.
#[derive(Debug, Clone)]
pub struct InheritedList {
    pub bytes: Vec<u8>,
    pub sha256: String,
    pub source: FileSource,
}

/// The manifest's entry for a map list written as a file of its own.
fn list_entry(bytes: &[u8], source: FileSource) -> InstanceFile {
    InstanceFile {
        file: FileEntry {
            path: MAP_LIST_FILE.to_owned(),
            size: bytes.len() as u64,
            sha256: to_hex(&Sha256::digest(bytes).into()),
        },
        source,
        linked: false,
        symlinked: false,
    }
}

/// An instance's `instance.json`.
pub fn read_manifest(instance_dir: &Path) -> Result<Manifest, InstanceError> {
    let path = instance_dir.join(MANIFEST_FILE);
    let bytes = std::fs::read(&path).map_err(at(&path))?;
    serde_json::from_slice(&bytes).map_err(|e| {
        InstanceError::Invalid(format!("{} is not a valid manifest: {e}", path.display()))
    })
}

fn write_manifest(dir: &Path, manifest: &Manifest) -> std::io::Result<()> {
    let temporary = dir.join(format!("{MANIFEST_FILE}.tmp"));
    std::fs::write(&temporary, serde_json::to_vec_pretty(manifest)?)?;
    std::fs::rename(&temporary, dir.join(MANIFEST_FILE))
}

/// Each profile of the server whose rotation has maps the game folder's `mpmaplist.txt` does not list.
pub async fn map_warnings(
    store: &Store,
    server: &ServerRecord,
    game_dir: &Path,
) -> Result<Vec<String>, StoreError> {
    let path = game_dir.join("mpmaplist.txt");
    let Some(catalog) = tokio::task::spawn_blocking(move || std::fs::read(path).ok())
        .await
        .ok()
        .flatten()
        .map(|bytes| parse_mpmaplist(&decode_cp1252(&bytes)))
    else {
        return Ok(vec![
            "the game folder has no mpmaplist.txt: rotations cannot be checked".into(),
        ]);
    };
    let mut warnings = Vec::new();
    for record in store.profiles(server.id).await? {
        let profile = &record.profile;
        let missing: Vec<&str> = catalog
            .missing(profile.style, &profile.rotation)
            .into_iter()
            .map(|m| m.as_str())
            .collect();
        if !missing.is_empty() {
            warnings.push(format!(
                "profile {}: {} not in mpmaplist.txt",
                profile.name,
                missing.join(", ")
            ));
        }
    }
    Ok(warnings)
}

#[cfg(test)]
mod tests {
    use super::own_file;

    #[test]
    fn the_server_and_its_libraries_are_never_symbolic_links() {
        let server = hd2sm_core::model::ExeKind::SabreSquadron.exe_file_name();
        for path in [server, "hd2ds.exe", "libls3drf.so", "librw_data.so.1"] {
            assert!(own_file(path), "{path}");
        }
        for path in [
            "Maps.dta",
            "maps/HD2DS_Port",
            "mpmaplist.txt",
            "sounds.something",
        ] {
            assert!(!own_file(path), "{path}");
        }
    }
}
