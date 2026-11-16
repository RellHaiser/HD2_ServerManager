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
    BaseInstall, Drift, FileSource, INSTANCE_GAME_DIR, InstanceFile, MANIFEST_FILE,
    MANIFEST_FORMAT, Manifest, ManifestBase, ModRef, PlannedFile, plan_files, total_bytes,
};
use hd2sm_core::maplist::parse_mpmaplist;
use hd2sm_core::mods::{MOD_FILES_DIR, is_mod_archive};
use hd2sm_core::pe::{DTA_MODS_EXPORT, RW_DATA_DLL, exports};
use hd2sm_core::text::decode_cp1252;
use hd2sm_store::{InstanceRecord, NewInstance, ServerRecord, Store, StoreError};
use hd2sm_win::instances::{self as builder, BuildError, Placement, Source, join};
use jiff::Timestamp;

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
        let files = plan_files(&base_files, &mods);
        let sources: Vec<Source> = files
            .files
            .iter()
            .map(|planned| {
                Source::new(
                    planned.file.clone(),
                    match &planned.source {
                        FileSource::Base => join(&base.path, &planned.file.path),
                        FileSource::Mod(m) => join(
                            &self
                                .mods_dir
                                .join(&m.slug)
                                .join(&m.version)
                                .join(MOD_FILES_DIR),
                            &planned.file.path,
                        ),
                    },
                    planned.source.label(),
                )
            })
            .collect();
        check_mod_archives(&files.files, &sources).await?;
        let dir = root.join(&slug);
        let placed = {
            let dir = dir.clone();
            tokio::task::spawn_blocking(move || builder::build(&sources, &dir, placement, progress))
                .await
                .map_err(|e| InstanceError::Invalid(format!("the build stopped: {e}")))??
        };
        let now = Timestamp::now();
        let manifest = Manifest {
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
                })
                .collect(),
        };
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

    /// Links when the base and the instances folder share a volume that can link.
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
            tokio::task::spawn_blocking(move || hd2sm_win::files::scan(&folder, |_| {}))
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

/// Mod archives for the `Mods` folder (`.dta` mods) need an `rw_data.dll` that mounts them: refuses the
/// build when the instance's `rw_data.dll` (from the base, or a mod that replaces it) does not export
/// `dtaModsMounted`, as the server would run without the mods.
async fn check_mod_archives(
    planned: &[PlannedFile],
    sources: &[Source],
) -> Result<(), InstanceError> {
    let archives: Vec<String> = planned
        .iter()
        .filter(|p| is_mod_archive(&p.file.path) && p.source != FileSource::Base)
        .map(|p| format!("{} ({})", p.file.path, p.source.label()))
        .collect();
    if archives.is_empty() {
        return Ok(());
    }
    let refuse = |why: String| {
        InstanceError::Invalid(format!(
            "{} needs an rw_data.dll that mounts mod archives from the Mods folder (it exports {DTA_MODS_EXPORT}); {why}",
            archives.join(", ")
        ))
    };
    let Some(dll) = sources
        .iter()
        .find(|s| s.file.path.eq_ignore_ascii_case(RW_DATA_DLL))
    else {
        return Err(refuse("the game folder has no rw_data.dll".into()));
    };
    let (path, label) = (dll.from.clone(), dll.label.clone());
    let found = tokio::task::spawn_blocking(move || {
        std::fs::read(&path)
            .map_err(|e| format!("{}: {e}", path.display()))
            .and_then(|bytes| exports(&bytes, DTA_MODS_EXPORT))
    })
    .await
    .map_err(|e| InstanceError::Invalid(format!("stopped: {e}")))?;
    match found {
        Ok(true) => Ok(()),
        Ok(false) => Err(refuse(format!("the rw_data.dll from {label} does not"))),
        Err(error) => Err(refuse(format!(
            "the rw_data.dll from {label} cannot be read: {error}"
        ))),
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
