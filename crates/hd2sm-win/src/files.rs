//! Game folders on disk (`docs/02-plan.md` §8, portable): listing every file with its size and SHA-256,
//! and setting or clearing the read-only attribute that protects a base install's files once instances
//! share them through hard links.
//!
//! Symbolic links and other reparse points are not followed (a base install is plain files); they are
//! reported so the caller can refuse the folder.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use hd2sm_core::instance::FileEntry;

use crate::exe_profile::{sha256_file, to_hex};

/// What a scan found.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Scan {
    /// Every file, sorted by path (case-insensitively).
    pub files: Vec<FileEntry>,
    /// Links and other entries that are not plain files or folders (relative paths).
    pub skipped: Vec<String>,
}

fn relative(root: &Path, path: &Path) -> String {
    path.strip_prefix(root)
        .unwrap_or(path)
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

/// Lists and hashes every file under `root`. `progress` is called with the number of files hashed so
/// far, every 500 files.
pub fn scan(root: &Path, mut progress: impl FnMut(usize)) -> io::Result<Scan> {
    let mut scan = Scan::default();
    let mut pending: Vec<PathBuf> = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            let kind = entry.file_type()?;
            if kind.is_symlink() {
                scan.skipped.push(relative(root, &path));
            } else if kind.is_dir() {
                pending.push(path);
            } else if kind.is_file() {
                let size = entry.metadata()?.len();
                let hash = sha256_file(&path)?;
                scan.files.push(FileEntry {
                    path: relative(root, &path),
                    size,
                    sha256: to_hex(&hash),
                });
                if scan.files.len() % 500 == 0 {
                    progress(scan.files.len());
                }
            } else {
                scan.skipped.push(relative(root, &path));
            }
        }
    }
    scan.files.sort_by_key(|f| f.path.to_lowercase());
    scan.skipped.sort();
    Ok(scan)
}

/// Sets (or clears) the read-only attribute of the listed files under `root`. Returns how many files
/// changed; files already as asked, or gone, are left alone.
pub fn set_read_only(root: &Path, files: &[FileEntry], read_only: bool) -> io::Result<usize> {
    let mut changed = 0;
    for file in files {
        let path = root.join(file.path.replace('/', std::path::MAIN_SEPARATOR_STR));
        let metadata = match fs::metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        let mut permissions = metadata.permissions();
        if permissions.readonly() == read_only {
            continue;
        }
        #[allow(clippy::permissions_set_readonly_false)]
        permissions.set_readonly(read_only);
        fs::set_permissions(&path, permissions)?;
        changed += 1;
    }
    Ok(changed)
}

/// Whether every listed file is read-only (missing files count as not).
pub fn all_read_only(root: &Path, files: &[FileEntry]) -> bool {
    files.iter().all(|file| {
        fs::metadata(root.join(file.path.replace('/', std::path::MAIN_SEPARATOR_STR)))
            .map(|m| m.permissions().readonly())
            .unwrap_or(false)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scans_hash_files_and_protect_them() {
        let dir = std::env::temp_dir().join(format!("hd2sm-files-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("maps").join("deep")).unwrap();
        fs::write(dir.join("HD2DS_SabreSquadron.exe"), b"MZ fake").unwrap();
        fs::write(dir.join("maps").join("deep").join("Alps3.dta"), b"abc").unwrap();
        fs::write(dir.join("empty.txt"), b"").unwrap();

        let mut calls = 0;
        let found = scan(&dir, |_| calls += 1).unwrap();
        let paths: Vec<&str> = found.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(
            paths,
            [
                "empty.txt",
                "HD2DS_SabreSquadron.exe",
                "maps/deep/Alps3.dta"
            ]
        );
        assert_eq!(calls, 0, "fewer than 500 files");
        let abc = &found.files[2];
        assert_eq!(abc.size, 3);
        assert_eq!(
            abc.sha256,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert!(found.skipped.is_empty());

        assert!(!all_read_only(&dir, &found.files));
        assert_eq!(set_read_only(&dir, &found.files, true).unwrap(), 3);
        assert!(all_read_only(&dir, &found.files));
        assert_eq!(
            set_read_only(&dir, &found.files, true).unwrap(),
            0,
            "already"
        );
        assert!(
            fs::write(dir.join("empty.txt"), b"x").is_err(),
            "read-only now"
        );
        assert_eq!(set_read_only(&dir, &found.files, false).unwrap(), 3);
        fs::remove_dir_all(&dir).unwrap();
    }
}
