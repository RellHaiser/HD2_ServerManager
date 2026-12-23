//! Base installs, instances and their file manifests (`docs/02-plan.md` §8, Phase 4).
//!
//! A **base install** is a pristine game folder registered with hd2sm. Its manifest lists every file
//! (path relative to the folder, size, SHA-256), so hd2sm can tell when it changed ([`drift`]).
//!
//! An **instance** is a server's own game folder, built from a base install: `<instances>\<server>\game`,
//! mostly hard links to the base's files, with `instance.json` beside it ([`Manifest`]: the base, and
//! every file with its source, hash and whether it is a link). Files the server writes while it runs
//! ([`is_runtime_file`]) are never taken from the base and are ignored when an instance is verified.
//!
//! Paths use `/` and compare without regard to case, as Windows does.

use std::collections::BTreeMap;
use std::path::PathBuf;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::model::ExeKind;

/// Longest base install name.
pub const BASE_NAME_MAX: usize = 64;

/// An instance's folder layout: `<instances>\<server>\` holds these.
pub const INSTANCE_GAME_DIR: &str = "game";
/// The folder a build fills before it replaces [`INSTANCE_GAME_DIR`].
pub const INSTANCE_NEW_DIR: &str = "game.new";
/// The previous game folder, kept until the new one is in place.
pub const INSTANCE_OLD_DIR: &str = "game.old";
/// The manifest beside the game folder.
pub const MANIFEST_FILE: &str = "instance.json";
/// The manifest's format version.
pub const MANIFEST_FORMAT: u32 = 1;

/// Files a server writes in its game folder while it runs (spike S2 and the live checks): its log, its
/// settings file (which holds the join password and is left behind when the server is killed), and
/// hd2sm's start script. Only top-level files count; the comparison ignores case.
pub fn is_runtime_file(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    if lower.contains('/') {
        return false;
    }
    lower == "log.txt"
        || lower == crate::script::START_SCRIPT_FILE
        || (lower.starts_with("xdserver_") && lower.ends_with(".txt"))
}

/// A mod version, by URL name and version.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ModRef {
    pub slug: String,
    pub version: String,
}

impl std::fmt::Display for ModRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} {}", self.slug, self.version)
    }
}

/// Where an instance file came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FileSource {
    /// The base install, same path.
    Base,
    /// A mod version's `files` folder, same path.
    Mod(ModRef),
    /// The server itself: its own map list, kept in hd2sm's database.
    Server,
}

impl FileSource {
    pub fn label(&self) -> String {
        match self {
            Self::Base => "the base install".into(),
            Self::Mod(m) => m.to_string(),
            Self::Server => "the server's own settings".into(),
        }
    }
}

/// A file two or more mods provide: the last in the server's order wins.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Conflict {
    pub path: String,
    pub winner: ModRef,
    /// The earlier mods whose file was replaced, in order.
    pub overridden: Vec<ModRef>,
}

/// One file an instance gets, and from where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlannedFile {
    pub file: FileEntry,
    pub source: FileSource,
}

/// The files of an instance: the base's, then each mod's in order, a later one replacing an earlier
/// one's file of the same path (case ignored).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FilePlan {
    /// Sorted by path, case ignored.
    pub files: Vec<PlannedFile>,
    /// Files more than one mod provides.
    pub conflicts: Vec<Conflict>,
    /// Base files a mod replaces (that is what mods are for; not a conflict).
    pub replaced_base: usize,
}

/// Works out which file of which source each path of the instance gets. Files a server writes while it
/// runs ([`is_runtime_file`]) are taken from no source. Every path is placed once, so nothing is ever
/// written through a link to an earlier source's file.
pub fn plan_files(base: &[FileEntry], mods: &[(ModRef, Vec<FileEntry>)]) -> FilePlan {
    let mut chosen: BTreeMap<String, (PlannedFile, Vec<FileSource>)> = BTreeMap::new();
    let sources = std::iter::once((FileSource::Base, base)).chain(
        mods.iter()
            .map(|(m, files)| (FileSource::Mod(m.clone()), files.as_slice())),
    );
    for (source, files) in sources {
        for file in files.iter().filter(|f| !is_runtime_file(&f.path)) {
            let planned = PlannedFile {
                file: file.clone(),
                source: source.clone(),
            };
            match chosen.entry(file.path.to_lowercase()) {
                std::collections::btree_map::Entry::Vacant(slot) => {
                    slot.insert((planned, Vec::new()));
                }
                std::collections::btree_map::Entry::Occupied(mut slot) => {
                    let (earlier, overridden) = slot.get_mut();
                    overridden.push(earlier.source.clone());
                    *earlier = planned;
                }
            }
        }
    }
    let mut plan = FilePlan::default();
    for (planned, overridden) in chosen.into_values() {
        if let FileSource::Mod(winner) = &planned.source {
            if overridden.contains(&FileSource::Base) {
                plan.replaced_base += 1;
            }
            let mods: Vec<ModRef> = overridden
                .iter()
                .filter_map(|s| match s {
                    FileSource::Mod(m) => Some(m.clone()),
                    FileSource::Base | FileSource::Server => None,
                })
                .collect();
            if !mods.is_empty() {
                plan.conflicts.push(Conflict {
                    path: planned.file.path.clone(),
                    winner: winner.clone(),
                    overridden: mods,
                });
            }
        }
        plan.files.push(planned);
    }
    plan
}

impl FilePlan {
    /// Takes a path out of the plan, because the server has its own file for it.
    pub fn leave_out(&mut self, path: &str) {
        self.files
            .retain(|f| !f.file.path.eq_ignore_ascii_case(path));
        self.conflicts
            .retain(|c| !c.path.eq_ignore_ascii_case(path));
    }
}

/// One file of an instance.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstanceFile {
    #[serde(flatten)]
    pub file: FileEntry,
    pub source: FileSource,
    /// A hard link to the source.
    pub linked: bool,
    /// A symbolic link to the source (off Windows, where a hard link cannot be made). Neither: a copy.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub symlinked: bool,
}

/// How an instance's files got there, for messages: "589 hard links", "2 hard links, 587 symbolic
/// links, 1 copy".
pub fn placement_text(files: u64, linked: u64, symlinked: u64) -> String {
    let copies = files.saturating_sub(linked + symlinked);
    let mut text = format!("{linked} hard links");
    if symlinked > 0 {
        text.push_str(&format!(", {symlinked} symbolic links"));
    }
    if copies > 0 {
        text.push_str(&format!(
            ", {copies} {}",
            if copies == 1 { "copy" } else { "copies" }
        ));
    }
    text
}

/// The base install an instance was built from, as it was then.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestBase {
    pub id: i64,
    pub name: String,
    pub path: PathBuf,
    pub scanned_at: Timestamp,
}

/// `instance.json`: what a build put into an instance's game folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub format: u32,
    /// The server's URL name at build time.
    pub server: String,
    pub base: ManifestBase,
    /// The mods applied over the base, in order.
    #[serde(default)]
    pub mods: Vec<ModRef>,
    /// Files more than one mod provides.
    #[serde(default)]
    pub conflicts: Vec<Conflict>,
    /// Base files the mods replace.
    #[serde(default)]
    pub replaced_base: usize,
    pub built_at: Timestamp,
    pub files: Vec<InstanceFile>,
}

impl Manifest {
    pub fn linked(&self) -> usize {
        self.files.iter().filter(|f| f.linked).count()
    }

    pub fn symlinked(&self) -> usize {
        self.files.iter().filter(|f| f.symlinked).count()
    }

    pub fn entries(&self) -> Vec<FileEntry> {
        self.files.iter().map(|f| f.file.clone()).collect()
    }

    /// Records a file put in place of (or beside) the built ones, keeping the order by path.
    pub fn set_file(&mut self, file: InstanceFile) {
        let key = file.file.path.to_lowercase();
        self.files.retain(|f| f.file.path.to_lowercase() != key);
        let at = self
            .files
            .partition_point(|f| f.file.path.to_lowercase() < key);
        self.files.insert(at, file);
    }

    /// How the game folder's files (as found) differ from the manifest, leaving out the files the server
    /// writes while it runs.
    pub fn drift(&self, found: &[FileEntry]) -> Drift {
        let found: Vec<FileEntry> = found
            .iter()
            .filter(|f| !is_runtime_file(&f.path))
            .cloned()
            .collect();
        drift(&self.entries(), &found)
    }
}

/// The base files an instance takes: all but the files a server writes while it runs.
pub fn instance_files(base_files: &[FileEntry]) -> Vec<FileEntry> {
    base_files
        .iter()
        .filter(|f| !is_runtime_file(&f.path))
        .cloned()
        .collect()
}

/// One file of a manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileEntry {
    /// Relative to the folder, `/`-separated.
    pub path: String,
    pub size: u64,
    /// Lower-case hex.
    pub sha256: String,
}

/// A dedicated server exe found in a base install, and the build it is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExeFound {
    pub kind: ExeKind,
    /// The file name as found.
    pub file: String,
    pub sha256: String,
    /// The exe profile that recognises this build, if any (player table and IPs need one).
    pub build: Option<String>,
}

/// A registered base install.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BaseInstall {
    pub id: i64,
    pub name: String,
    pub path: PathBuf,
    pub exes: Vec<ExeFound>,
    pub files: u64,
    pub bytes: u64,
    /// hd2sm set its files read-only, so a server running from a hard-linked instance cannot change them.
    pub protected: bool,
    pub scanned_at: Timestamp,
    pub created_at: Timestamp,
}

/// Checks a base install name: 1 to 64 printable characters, not only spaces.
pub fn check_base_name(name: &str) -> Result<(), String> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.chars().count() > BASE_NAME_MAX {
        return Err(format!("the name must be 1 to {BASE_NAME_MAX} characters"));
    }
    if trimmed.chars().any(char::is_control) {
        return Err("the name cannot contain control characters".into());
    }
    Ok(())
}

/// Which dedicated server a file name is, when it is one this computer can run (any case):
/// [`ExeKind::exe_file_name`], [`ExeKind::runs_here`].
pub fn exe_kind_of(file_name: &str) -> Option<ExeKind> {
    ExeKind::ALL
        .into_iter()
        .filter(|kind| kind.runs_here())
        .find(|kind| kind.exe_file_name().eq_ignore_ascii_case(file_name))
}

/// How a folder differs from its manifest.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Drift {
    /// In the manifest, gone from the folder.
    pub missing: Vec<String>,
    /// Present in both, with another size or hash.
    pub changed: Vec<String>,
    /// In the folder, not in the manifest.
    pub added: Vec<String>,
}

impl Drift {
    pub fn is_empty(&self) -> bool {
        self.missing.is_empty() && self.changed.is_empty() && self.added.is_empty()
    }
}

/// Compares a manifest with what was found; paths compare without regard to case. Each list is sorted.
pub fn drift(expected: &[FileEntry], found: &[FileEntry]) -> Drift {
    let index = |entries: &[FileEntry]| -> BTreeMap<String, (u64, String, String)> {
        entries
            .iter()
            .map(|e| {
                (
                    e.path.to_lowercase(),
                    (e.size, e.sha256.to_lowercase(), e.path.clone()),
                )
            })
            .collect()
    };
    let expected = index(expected);
    let found = index(found);
    let mut drift = Drift::default();
    for (key, (size, hash, path)) in &expected {
        match found.get(key) {
            None => drift.missing.push(path.clone()),
            Some((s, h, _)) if s != size || h != hash => drift.changed.push(path.clone()),
            Some(_) => {}
        }
    }
    for (key, (_, _, path)) in &found {
        if !expected.contains_key(key) {
            drift.added.push(path.clone());
        }
    }
    drift
}

/// Total size of a manifest.
pub fn total_bytes(files: &[FileEntry]) -> u64 {
    files.iter().map(|f| f.size).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(path: &str, size: u64, hash: &str) -> FileEntry {
        FileEntry {
            path: path.into(),
            size,
            sha256: hash.into(),
        }
    }

    #[test]
    fn drift_finds_missing_changed_and_added_files() {
        let manifest = [
            file("HD2DS_SabreSquadron.exe", 10, "aa"),
            file("maps/Alps3.dta", 20, "bb"),
            file("log.txt", 1, "cc"),
        ];
        let found = [
            file("hd2ds_sabresquadron.exe", 10, "AA"),
            file("maps/Alps3.dta", 20, "b0"),
            file("maps/New.dta", 5, "dd"),
        ];
        let d = drift(&manifest, &found);
        assert_eq!(d.missing, ["log.txt"]);
        assert_eq!(d.changed, ["maps/Alps3.dta"]);
        assert_eq!(d.added, ["maps/New.dta"]);
        assert!(!d.is_empty());
        assert!(drift(&manifest, &manifest).is_empty());
        assert_eq!(total_bytes(&manifest), 31);
    }

    #[test]
    fn runtime_files_stay_out_of_instances() {
        for path in [
            "log.txt",
            "LOG.TXT",
            "hd2sm_start.txt",
            "XDServer_11101.txt",
            "xdserver_.txt",
        ] {
            assert!(is_runtime_file(path), "{path}");
        }
        for path in [
            "maps/log.txt",
            "mpmaplist.txt",
            "XDServer_11101.cfg",
            "logs.txt",
        ] {
            assert!(!is_runtime_file(path), "{path}");
        }
        let base = [
            file("HD2DS_SabreSquadron.exe", 10, "aa"),
            file("log.txt", 1, "cc"),
            file("XDServer_11001.txt", 2, "dd"),
            file("maps/Alps3.dta", 20, "bb"),
        ];
        let taken: Vec<String> = instance_files(&base).into_iter().map(|f| f.path).collect();
        assert_eq!(taken, ["HD2DS_SabreSquadron.exe", "maps/Alps3.dta"]);
    }

    #[test]
    fn manifests_round_trip_and_ignore_runtime_files() {
        let manifest = Manifest {
            format: MANIFEST_FORMAT,
            server: "alpha".into(),
            mods: vec![],
            conflicts: vec![],
            replaced_base: 0,
            base: ManifestBase {
                id: 3,
                name: "Vanilla".into(),
                path: PathBuf::from(r"D:\HD2\Vanilla"),
                scanned_at: Timestamp::from_second(1_700_000_000).unwrap(),
            },
            built_at: Timestamp::from_second(1_700_000_100).unwrap(),
            files: vec![
                InstanceFile {
                    file: file("HD2DS_SabreSquadron.exe", 10, "aa"),
                    source: FileSource::Base,
                    linked: true,
                    symlinked: false,
                },
                InstanceFile {
                    file: file("maps/Alps3.dta", 20, "bb"),
                    source: FileSource::Base,
                    linked: false,
                    symlinked: false,
                },
                InstanceFile {
                    file: file("maps/Pacific1.dta", 30, "cc"),
                    source: FileSource::Base,
                    linked: false,
                    symlinked: true,
                },
            ],
        };
        let json = serde_json::to_string(&manifest).unwrap();
        assert!(
            json.contains(
                r#""path":"maps/Alps3.dta","size":20,"sha256":"bb","source":"base","linked":false"#
            ),
            "{json}"
        );
        assert!(
            json.contains(r#""linked":false,"symlinked":true"#),
            "{json}"
        );
        assert!(
            !json.contains(r#""linked":false,"symlinked":false"#),
            "left out when false"
        );
        let back: Manifest = serde_json::from_str(&json).unwrap();
        assert_eq!(back, manifest);
        assert_eq!((back.linked(), back.symlinked()), (1, 1));
        assert_eq!(
            placement_text(3, 1, 1),
            "1 hard links, 1 symbolic links, 1 copy"
        );
        assert_eq!(placement_text(589, 589, 0), "589 hard links");
        assert_eq!(
            placement_text(5, 0, 3),
            "0 hard links, 3 symbolic links, 2 copies"
        );

        let found = [
            file("hd2sm_start.txt", 5, "ee"),
            file("log.txt", 7, "ff"),
            file("HD2DS_SabreSquadron.exe", 10, "aa"),
            file("maps/Alps3.dta", 20, "b0"),
            file("maps/Extra.dta", 1, "11"),
            file("maps/Pacific1.dta", 30, "cc"),
        ];
        let d = manifest.drift(&found);
        assert!(d.missing.is_empty());
        assert_eq!(d.changed, ["maps/Alps3.dta"]);
        assert_eq!(d.added, ["maps/Extra.dta"], "runtime files are not extra");
    }

    #[test]
    fn plans_layer_mods_over_the_base() {
        let base = [
            file("HD2DS_SabreSquadron.exe", 10, "aa"),
            file("mpmaplist.txt", 5, "b1"),
            file("maps/Alps3.dta", 20, "b2"),
            file("log.txt", 1, "cc"),
        ];
        let cmp = ModRef {
            slug: "cmp".into(),
            version: "2.4.8".into(),
        };
        let fix = ModRef {
            slug: "fix".into(),
            version: "1".into(),
        };
        let plan = plan_files(
            &base,
            &[
                (
                    cmp.clone(),
                    vec![
                        file("MPMAPLIST.TXT", 6, "c1"),
                        file("maps/New.dta", 3, "c2"),
                        file("log.txt", 1, "c3"),
                    ],
                ),
                (
                    fix.clone(),
                    vec![file("maps/new.dta", 4, "f1"), file("readme.txt", 1, "f2")],
                ),
            ],
        );
        let shown: Vec<(&str, String)> = plan
            .files
            .iter()
            .map(|p| (p.file.path.as_str(), p.source.label()))
            .collect();
        assert_eq!(
            shown,
            [
                ("HD2DS_SabreSquadron.exe", "the base install".to_owned()),
                ("maps/Alps3.dta", "the base install".to_owned()),
                ("maps/new.dta", "fix 1".to_owned()),
                ("MPMAPLIST.TXT", "cmp 2.4.8".to_owned()),
                ("readme.txt", "fix 1".to_owned()),
            ],
            "runtime files from no source; the later mod wins"
        );
        assert_eq!(plan.replaced_base, 1);
        assert_eq!(
            plan.conflicts,
            [Conflict {
                path: "maps/new.dta".into(),
                winner: fix,
                overridden: vec![cmp],
            }]
        );
        let json = serde_json::to_string(&FileSource::Mod(ModRef {
            slug: "cmp".into(),
            version: "2".into(),
        }))
        .unwrap();
        assert_eq!(json, r#"{"mod":{"slug":"cmp","version":"2"}}"#);
        let vanilla = plan_files(&base, &[]);
        assert_eq!(vanilla.files.len(), 3);
        assert!(vanilla.conflicts.is_empty());
    }

    #[test]
    fn names_and_exe_files() {
        assert!(check_base_name("Vanilla 1.12").is_ok());
        assert!(check_base_name("   ").is_err());
        assert!(check_base_name(&"x".repeat(65)).is_err());
        assert!(check_base_name("tab\there").is_err());
        #[cfg(windows)]
        {
            assert_eq!(
                exe_kind_of("HD2DS_SABRESQUADRON.EXE"),
                Some(ExeKind::SabreSquadron)
            );
            assert_eq!(exe_kind_of("hd2ds.exe"), Some(ExeKind::Hd2));
            assert_eq!(exe_kind_of("OpenHD2DS.exe"), Some(ExeKind::OpenHd2));
            assert_eq!(exe_kind_of("OpenHD2.exe"), None, "the game");
        }
        #[cfg(not(windows))]
        {
            assert_eq!(exe_kind_of("OpenHD2DS"), Some(ExeKind::SabreSquadron));
            assert_eq!(exe_kind_of("HD2DS_Port"), None, "its name before OpenHD2");
            assert_eq!(exe_kind_of("HD2DS_SabreSquadron.exe"), None);
            assert_eq!(exe_kind_of("HD2DS.exe"), None);
        }
        assert_eq!(exe_kind_of("hd2.exe"), None);
        for kind in ExeKind::ALL {
            assert_eq!(serde_json::to_value(kind).unwrap(), kind.as_str());
        }
    }
}
