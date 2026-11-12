//! Base installs and file manifests (`docs/02-plan.md` §8, Phase 4).
//!
//! A **base install** is a pristine game folder registered with hd2sm. Its manifest lists every file
//! (path relative to the folder, size, SHA-256), so hd2sm can tell when it changed ([`drift`]) and, from
//! Phase 4b, build instances from it with hard links. Paths use `/` and compare without regard to case,
//! as Windows does.

use std::collections::BTreeMap;
use std::path::PathBuf;

use jiff::Timestamp;
use serde::{Deserialize, Serialize};

use crate::model::ExeKind;

/// Longest base install name.
pub const BASE_NAME_MAX: usize = 64;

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

/// Which dedicated server a file name is, when it is one (any case).
pub fn exe_kind_of(file_name: &str) -> Option<ExeKind> {
    match file_name.to_ascii_lowercase().as_str() {
        "hd2ds_sabresquadron.exe" => Some(ExeKind::SabreSquadron),
        "hd2ds.exe" => Some(ExeKind::Hd2),
        _ => None,
    }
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
    fn names_and_exe_files() {
        assert!(check_base_name("Vanilla 1.12").is_ok());
        assert!(check_base_name("   ").is_err());
        assert!(check_base_name(&"x".repeat(65)).is_err());
        assert!(check_base_name("tab\there").is_err());
        assert_eq!(
            exe_kind_of("HD2DS_SABRESQUADRON.EXE"),
            Some(ExeKind::SabreSquadron)
        );
        assert_eq!(exe_kind_of("hd2ds.exe"), Some(ExeKind::Hd2));
        assert_eq!(exe_kind_of("hd2.exe"), None);
    }
}
