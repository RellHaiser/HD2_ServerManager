//! Game folders on disk (`docs/02-plan.md` §8, portable): listing every file with its size and SHA-256,
//! and protecting a base install's files once instances share them through hard links.
//!
//! Protection is two things. The read-only attribute marks the files (instances link only read-only
//! files), but anyone may clear it. What stops changes is a permission entry on the base folder,
//! inherited by everything in it ([`deny_changes`]): Everyone is denied writing, appending and deleting
//! files, and deleting what is inside a folder. A file's permissions are shared by all its hard links,
//! so an instance's links are covered too; reading, hashing and making new links still work, and an
//! instance's own folder still lets its links be deleted.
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
/// far, every 500 files. Links are listed as skipped, never followed.
pub fn scan(root: &Path, progress: impl FnMut(usize)) -> io::Result<Scan> {
    scan_following(root, |_| false, progress)
}

/// [`scan`], following the symbolic links at the paths (`/`-separated, relative to `root`) that `follow`
/// accepts when they lead to a file: an instance's links to its base install's files. Any other link
/// is skipped.
pub fn scan_following(
    root: &Path,
    follow: impl Fn(&str) -> bool,
    mut progress: impl FnMut(usize),
) -> io::Result<Scan> {
    let mut scan = Scan::default();
    let mut pending: Vec<PathBuf> = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            let kind = entry.file_type()?;
            let followed = kind.is_symlink()
                && follow(&relative(root, &path))
                && fs::metadata(&path).is_ok_and(|target| target.is_file());
            if kind.is_symlink() && !followed {
                scan.skipped.push(relative(root, &path));
            } else if kind.is_dir() {
                pending.push(path);
            } else if kind.is_file() || followed {
                let size = fs::metadata(&path)?.len();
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

/// The permission entry that keeps a base install unchanged, in `icacls` form: Everyone (`S-1-1-0`) denied
/// write data, append data, delete and delete child, inherited by folders and files.
pub const DENY_CHANGES: &str = "*S-1-1-0:(OI)(CI)(WD,AD,DE,DC)";

/// Adds (or removes) [`DENY_CHANGES`] on `root`; Windows carries it to everything inside. Removing takes
/// away every deny entry for Everyone on the folder. A no-op off Windows.
pub fn deny_changes(root: &Path, deny: bool) -> io::Result<()> {
    #[cfg(windows)]
    {
        let icacls = crate::shell::system32()
            .map_err(io::Error::other)?
            .join("icacls.exe");
        let mut command = std::process::Command::new(&icacls);
        command.arg(root);
        if deny {
            command.args(["/deny", DENY_CHANGES]);
        } else {
            command.args(["/remove:d", "*S-1-1-0"]);
        }
        let output = command.arg("/Q").output()?;
        if !output.status.success() {
            let mut said = crate::shell::tail(&output.stdout);
            if said.is_empty() {
                said = crate::shell::tail(&output.stderr);
            }
            return Err(io::Error::other(format!("icacls: {said}")));
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = (root, deny);
        Ok(())
    }
}

/// Whether `root` carries an inherited deny entry for Everyone (its DACL read as SDDL); `None` when the
/// permissions cannot be read (or off Windows).
pub fn changes_denied(root: &Path) -> Option<bool> {
    use hd2sm_core::setup::SetupHost;
    let security = crate::setup::WinSetupHost.security(root).ok()?;
    Some(has_everyone_deny(&security.dacl))
}

/// A `D` (deny) entry for `WD` (Everyone) inherited by folders and files (`OI`, `CI`), not itself
/// inherited from above.
fn has_everyone_deny(sddl: &str) -> bool {
    sddl.split('(').skip(1).any(|ace| {
        let parts: Vec<&str> = ace.trim_end_matches(')').split(';').collect();
        parts.len() >= 6
            && parts[0] == "D"
            && parts[1].contains("OI")
            && parts[1].contains("CI")
            && !parts[1].contains("ID")
            && parts[5] == "WD"
    })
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

    #[test]
    fn the_deny_entry_reads_from_sddl() {
        assert!(has_everyone_deny(
            "D:AI(D;OICI;CCDCLCSD;;;WD)(A;OICIID;FA;;;SY)"
        ));
        assert!(
            !has_everyone_deny("D:AI(D;OICIID;CCDCLCSD;;;WD)(A;OICIID;FA;;;SY)"),
            "inherited"
        );
        assert!(!has_everyone_deny("D:AI(D;CI;CCDC;;;WD)"), "folders only");
        assert!(!has_everyone_deny("D:AI(A;OICI;FA;;;WD)"), "an allow");
        assert!(
            !has_everyone_deny("D:AI(D;OICI;CCDC;;;BU)"),
            "another group"
        );
    }

    /// The entry on a scratch folder: an instance's link cannot be written, the base cannot be changed,
    /// the link can still be made and deleted, and removing the entry gives everything back.
    #[cfg(windows)]
    #[test]
    fn the_deny_entry_protects_base_and_links() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("base");
        let inst = dir.path().join("instance");
        fs::create_dir_all(base.join("maps")).unwrap();
        fs::create_dir_all(&inst).unwrap();
        fs::write(base.join("maps").join("Alps3.dta"), b"abc").unwrap();
        assert_eq!(changes_denied(&base), Some(false));

        deny_changes(&base, true).unwrap();
        assert_eq!(changes_denied(&base), Some(true));
        let file = base.join("maps").join("Alps3.dta");
        let link = inst.join("Alps3.dta");
        fs::hard_link(&file, &link).expect("links can still be made");
        assert_eq!(fs::read(&link).unwrap(), b"abc");
        assert!(fs::write(&link, b"changed").is_err(), "not through a link");
        assert!(
            fs::OpenOptions::new().append(true).open(&link).is_err(),
            "nor appended"
        );
        assert!(fs::write(&file, b"changed").is_err());
        assert!(fs::write(base.join("maps").join("new.dta"), b"x").is_err());
        assert!(fs::remove_file(&file).is_err());
        assert!(fs::rename(&file, base.join("maps").join("moved.dta")).is_err());
        crate::instances::remove_file(&link).expect("an instance's link can be deleted");
        assert_eq!(fs::read(&file).unwrap(), b"abc", "the base is unchanged");

        deny_changes(&base, false).unwrap();
        assert_eq!(changes_denied(&base), Some(false));
        fs::write(&file, b"writable again").unwrap();
    }
}
