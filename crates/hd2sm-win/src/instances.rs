//! Building a server's instance folder from a base install and its mods (`docs/02-plan.md` §8.2,
//! Phases 4b and 4d).
//!
//! [`build`] fills `<instance>\game.new` with a hard link to every planned file, from the base or a mod
//! version's `files` folder (or a copy when the instance folder is on another volume, or when asked;
//! off Windows a symbolic link where a hard link cannot be made, see [`place`]),
//! re-reading each file to check it still matches what was recorded. [`swap`] then puts it in place of
//! `game`, keeping the old folder as `game.old` until the new one is there, and [`finish`] removes
//! `game.old`. Which source each path comes from is decided beforehand
//! ([`hd2sm_core::instance::plan_files`]), so every path is placed once and nothing is written through a
//! link.
//!
//! **Deleting links to read-only files.** A file's attributes belong to the file, not to a link: clearing
//! the read-only attribute through an instance's link would clear it for the base and every other
//! instance too. [`remove_tree`] therefore deletes each file with `FILE_DISPOSITION_FLAG_IGNORE_READONLY_ATTRIBUTE`
//! (Windows 10 1809 / Server 2019 and later), which leaves the attribute alone. Elsewhere a read-only file
//! can be unlinked as it is.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use hd2sm_core::instance::{FileEntry, INSTANCE_GAME_DIR, INSTANCE_NEW_DIR, INSTANCE_OLD_DIR};

use crate::exe_profile::{sha256_file, to_hex};

/// How files get into an instance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Placement {
    /// Hard links, falling back to a copy for a file that cannot be linked (another volume); off
    /// Windows to a symbolic link first.
    Link,
    /// Copies only.
    Copy,
}

/// One file put into `game.new`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placed {
    pub file: FileEntry,
    /// A hard link.
    pub linked: bool,
    /// A symbolic link (off Windows).
    pub symlinked: bool,
}

/// What [`place`] made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Made {
    HardLink,
    SymbolicLink,
    Copy,
}

/// One file to put into the instance: what it must be (path in the instance, size, hash), where it is
/// now, and which source it is (for messages).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    pub file: FileEntry,
    pub from: PathBuf,
    pub label: String,
    /// Must be a file of its own in the instance, never a symbolic link: the server's executable, which
    /// the port's server follows to its real folder and makes its working folder, and the libraries
    /// beside it, which read settings next to the file they were loaded from.
    pub own_file: bool,
}

/// The listed files of a folder as sources.
pub fn sources(root: &Path, files: &[FileEntry], label: &str) -> Vec<Source> {
    files
        .iter()
        .map(|file| Source {
            file: file.clone(),
            from: join(root, &file.path),
            label: label.to_owned(),
            own_file: false,
        })
        .collect()
}

/// Source files that no longer match what was recorded, found while building ("path (source)").
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Mismatch {
    pub missing: Vec<String>,
    pub changed: Vec<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum BuildError {
    #[error("{path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error(
        "files changed since they were recorded ({} missing, {} changed{})",
        .0.missing.len(),
        .0.changed.len(),
        first(.0)
    )]
    SourceChanged(Mismatch),
}

fn first(mismatch: &Mismatch) -> String {
    mismatch
        .missing
        .iter()
        .chain(&mismatch.changed)
        .next()
        .map(|p| format!(", first: {p}"))
        .unwrap_or_default()
}

fn at(path: &Path) -> impl FnOnce(io::Error) -> BuildError + '_ {
    move |source| BuildError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// `root` joined with a manifest path (`/`-separated).
pub fn join(root: &Path, relative: &str) -> PathBuf {
    let mut path = root.to_path_buf();
    path.extend(relative.split('/'));
    path
}

/// Fills `<instance>\game.new` with the sources (each path once). A `game.new` left by an earlier failed
/// build is removed first. `progress` is called with the number of files placed so far and the total,
/// every 500 files. On failure `game.new` is removed again.
pub fn build(
    sources: &[Source],
    instance: &Path,
    placement: Placement,
    mut progress: impl FnMut(usize, usize),
) -> Result<Vec<Placed>, BuildError> {
    let new = instance.join(INSTANCE_NEW_DIR);
    if new.exists() {
        remove_tree(&new).map_err(at(&new))?;
    }
    fs::create_dir_all(&new).map_err(at(&new))?;
    let result = fill(sources, &new, placement, &mut progress);
    if result.is_err() {
        let _ = remove_tree(&new);
    }
    result
}

fn fill(
    wanted: &[Source],
    new: &Path,
    placement: Placement,
    progress: &mut impl FnMut(usize, usize),
) -> Result<Vec<Placed>, BuildError> {
    let mut placed = Vec::with_capacity(wanted.len());
    let mut mismatch = Mismatch::default();
    for (index, item) in wanted.iter().enumerate() {
        let entry = &item.file;
        let source = &item.from;
        let target = join(new, &entry.path);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(at(parent))?;
        }
        let made = match place(source, &target, placement, !item.own_file) {
            Ok(made) => made,
            Err(error) if error.kind() == io::ErrorKind::NotFound && !source.exists() => {
                mismatch
                    .missing
                    .push(format!("{} ({})", entry.path, item.label));
                continue;
            }
            Err(error) => return Err(at(&target)(error)),
        };
        let size = fs::metadata(&target).map_err(at(&target))?.len();
        let sha256 = to_hex(&sha256_file(&target).map_err(at(&target))?);
        if size != entry.size || !sha256.eq_ignore_ascii_case(&entry.sha256) {
            mismatch
                .changed
                .push(format!("{} ({})", entry.path, item.label));
        }
        placed.push(Placed {
            file: FileEntry {
                path: entry.path.clone(),
                size,
                sha256,
            },
            linked: made == Made::HardLink,
            symlinked: made == Made::SymbolicLink,
        });
        if (index + 1) % 500 == 0 {
            progress(index + 1, wanted.len());
        }
    }
    if mismatch.missing.is_empty() && mismatch.changed.is_empty() {
        Ok(placed)
    } else {
        Err(BuildError::SourceChanged(mismatch))
    }
}

/// Links `target` to `source`, or copies it.
///
/// Only a read-only source is linked: a link to a writable file would let a server change the base
/// install (or the mod) and every other instance with it (security review C2). A copy never replaces a
/// file that is already there, so a name that Windows takes for an earlier one (an 8.3 short name, for
/// one) fails instead of writing through that file's link.
///
/// Off Windows, where a hard link cannot be made (another volume, or Linux's `fs.protected_hardlinks`
/// with a file hd2sm's account does not own), a read-only source gets a symbolic link to its absolute
/// path when `may_symlink`: the server can no more write through it than through a hard link, and one
/// owned by another account cannot even be made writable again.
fn place(
    source: &Path,
    target: &Path,
    placement: Placement,
    may_symlink: bool,
) -> io::Result<Made> {
    if placement == Placement::Link && fs::metadata(source)?.permissions().readonly() {
        match fs::hard_link(source, target) {
            Ok(()) => return Ok(Made::HardLink),
            Err(error) if cannot_link(&error) => {}
            Err(error) => return Err(error),
        }
        #[cfg(unix)]
        if may_symlink {
            std::os::unix::fs::symlink(std::path::absolute(source)?, target)?;
            return Ok(Made::SymbolicLink);
        }
    }
    let _ = may_symlink;
    let mut from = fs::File::open(source)?;
    let mut to = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(target)?;
    io::copy(&mut from, &mut to)?;
    // Off Windows a new file has no execute bits: the copy takes the source's mode (the port's server and
    // its libraries must stay runnable), writable for the owner like any copy.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = from.metadata()?.permissions().mode() & 0o777;
        to.set_permissions(fs::Permissions::from_mode(mode | 0o200))?;
    }
    Ok(Made::Copy)
}

/// Errors that mean "this volume cannot link here", for which a copy is the answer.
fn cannot_link(error: &io::Error) -> bool {
    // ERROR_INVALID_FUNCTION, ERROR_NOT_SAME_DEVICE, ERROR_NOT_SUPPORTED (Windows); EXDEV, EPERM (Unix).
    let os = error.raw_os_error();
    error.kind() == io::ErrorKind::CrossesDevices
        || error.kind() == io::ErrorKind::Unsupported
        || (cfg!(windows) && matches!(os, Some(1 | 17 | 50)))
        || (cfg!(unix) && matches!(os, Some(1 | 18)))
}

/// How long a folder rename keeps trying while something holds a file inside open.
pub const RENAME_PATIENCE: std::time::Duration = std::time::Duration::from_secs(5);

/// Renames a folder, trying again for up to [`RENAME_PATIENCE`] while Windows says a file inside is in
/// use or access is denied: a virus scanner or the search indexer often holds a file the server has just
/// written or run (seen on the real server in Phase 4b).
fn rename_patiently(from: &Path, to: &Path) -> io::Result<()> {
    let started = std::time::Instant::now();
    loop {
        match fs::rename(from, to) {
            Err(error)
                if cfg!(windows)
                    && matches!(error.raw_os_error(), Some(5 | 32))
                    && started.elapsed() < RENAME_PATIENCE =>
            {
                std::thread::sleep(std::time::Duration::from_millis(250));
            }
            other => return other,
        }
    }
}

/// Puts `game.new` in place of `game`: an existing `game` becomes `game.old` first (a stale `game.old`
/// is removed), and comes back if the new folder cannot be moved in. If the swap fails, `game.new` is
/// removed and `game` is as it was. Call [`finish`] once the manifest is written.
pub fn swap(instance: &Path) -> io::Result<()> {
    let game = instance.join(INSTANCE_GAME_DIR);
    let new = instance.join(INSTANCE_NEW_DIR);
    let old = instance.join(INSTANCE_OLD_DIR);
    let result = (|| {
        if old.exists() {
            remove_tree(&old)?;
        }
        let had_game = game.exists();
        if had_game {
            rename_patiently(&game, &old)?;
        }
        if let Err(error) = rename_patiently(&new, &game) {
            if had_game {
                let _ = rename_patiently(&old, &game);
            }
            return Err(error);
        }
        Ok(())
    })();
    if result.is_err() && new.exists() {
        let _ = remove_tree(&new);
    }
    result
}

/// Removes `game.old` after a [`swap`].
pub fn finish(instance: &Path) -> io::Result<()> {
    let old = instance.join(INSTANCE_OLD_DIR);
    if old.exists() {
        remove_tree(&old)?;
    }
    Ok(())
}

/// Deletes a folder and everything in it without clearing any read-only attribute (see the module
/// notes): a link to a protected base file goes, the base file stays protected. Links and other reparse
/// points inside are removed, never followed.
pub fn remove_tree(root: &Path) -> io::Result<()> {
    // The starting folder itself must not be a link either (security review C5): `read_dir` would list,
    // and this would empty, wherever it points.
    if fs::symlink_metadata(root)?.file_type().is_symlink() || is_reparse_point(root)? {
        return Err(io::Error::other(format!(
            "{} is a link or junction: not deleting through it",
            root.display()
        )));
    }
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let path = entry.path();
        let kind = entry.file_type()?;
        if kind.is_dir() && !kind.is_symlink() {
            remove_tree(&path)?;
        } else {
            remove_file(&path)?;
        }
    }
    fs::remove_dir(root)
}

#[cfg(windows)]
fn is_reparse_point(path: &Path) -> io::Result<bool> {
    use std::os::windows::fs::MetadataExt;
    // FILE_ATTRIBUTE_REPARSE_POINT: junctions as well as symbolic links.
    Ok(fs::symlink_metadata(path)?.file_attributes() & 0x400 != 0)
}

#[cfg(not(windows))]
fn is_reparse_point(_path: &Path) -> io::Result<bool> {
    Ok(false)
}

/// Puts `bytes` at `relative` in a game folder as a file of its own. A hard link there is taken away
/// first, never written through: the base install or mod it shares the file with stays as it is. The new
/// file is written beside `game` and moved in, so the server never sees half of it.
pub fn replace_file(instance: &Path, game: &Path, relative: &str, bytes: &[u8]) -> io::Result<()> {
    let target = join(game, relative);
    let temporary = instance.join("replacing.tmp");
    if temporary.exists() {
        remove_file(&temporary)?;
    }
    fs::write(&temporary, bytes)?;
    let placed = match fs::symlink_metadata(&target) {
        Ok(_) => remove_file(&target),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
    .and_then(|()| fs::rename(&temporary, &target));
    if placed.is_err() {
        let _ = remove_file(&temporary);
    }
    placed
}

/// Deletes one file (or link) without touching its attributes.
pub fn remove_file(path: &Path) -> io::Result<()> {
    os::remove_file(path)
}

/// How many names the file has (hard links), counting this one.
pub fn link_count(path: &Path) -> io::Result<u32> {
    os::link_count(path)
}

/// The volume a path is on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Volume {
    /// Equal for two paths on the same volume.
    pub id: String,
    /// Whether the file system can hard-link (NTFS can; FAT cannot).
    pub hard_links: bool,
    /// The file system's name where known ("NTFS").
    pub file_system: Option<String>,
}

/// The volume of `path`, or of its nearest existing parent folder.
pub fn volume(path: &Path) -> io::Result<Volume> {
    let path = std::path::absolute(path)?;
    let existing = path
        .ancestors()
        .find(|p| p.exists())
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no existing parent folder"))?;
    os::volume(existing)
}

#[cfg(windows)]
use crate::win::links as os;

#[cfg(not(windows))]
mod os {
    use std::io;
    use std::os::unix::fs::MetadataExt;
    use std::path::Path;

    use super::Volume;

    pub fn remove_file(path: &Path) -> io::Result<()> {
        std::fs::remove_file(path)
    }

    pub fn link_count(path: &Path) -> io::Result<u32> {
        Ok(u32::try_from(std::fs::symlink_metadata(path)?.nlink()).unwrap_or(u32::MAX))
    }

    pub fn volume(path: &Path) -> io::Result<Volume> {
        Ok(Volume {
            id: format!("dev {}", std::fs::metadata(path)?.dev()),
            hard_links: true,
            file_system: None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::files::{scan, set_read_only};

    fn base(dir: &Path) -> Vec<FileEntry> {
        fs::create_dir_all(dir.join("maps")).unwrap();
        fs::write(dir.join("HD2DS_SabreSquadron.exe"), b"MZ fake").unwrap();
        fs::write(dir.join("maps").join("Alps3.dta"), b"abc").unwrap();
        fs::write(dir.join("log.txt"), b"old log").unwrap();
        fs::write(dir.join("XDServer_11001.txt"), b"password").unwrap();
        let files = scan(dir, |_| {}).unwrap().files;
        set_read_only(dir, &files, true).unwrap();
        crate::files::deny_changes(dir, true).unwrap();
        files
    }

    fn base_sources(root: &Path, files: &[FileEntry]) -> Vec<Source> {
        sources(root, &hd2sm_core::instance::instance_files(files), "base")
    }

    fn paths(placed: &[Placed]) -> Vec<&str> {
        placed.iter().map(|p| p.file.path.as_str()).collect()
    }

    #[test]
    fn instances_link_rebuild_and_go_without_unprotecting_the_base() {
        let dir = tempfile::tempdir().unwrap();
        let base_root = dir.path().join("base");
        let files = base(&base_root);
        let instance = dir.path().join("instances").join("alpha");
        let exe = base_root.join("HD2DS_SabreSquadron.exe");

        let placed = build(
            &base_sources(&base_root, &files),
            &instance,
            Placement::Link,
            |_, _| {},
        )
        .unwrap();
        assert_eq!(
            paths(&placed),
            ["HD2DS_SabreSquadron.exe", "maps/Alps3.dta"],
            "runtime files are not taken"
        );
        assert!(placed.iter().all(|p| p.linked));
        for p in &placed {
            let recorded = files.iter().find(|f| f.path == p.file.path).unwrap();
            assert_eq!(&p.file, recorded, "re-read and matched");
        }
        assert_eq!(link_count(&exe).unwrap(), 2);
        swap(&instance).unwrap();
        finish(&instance).unwrap();
        let game = instance.join(INSTANCE_GAME_DIR);
        assert!(game.join("maps").join("Alps3.dta").is_file());
        assert!(!instance.join(INSTANCE_NEW_DIR).exists());
        assert!(
            fs::write(game.join("maps").join("Alps3.dta"), b"x").is_err(),
            "links share the read-only attribute"
        );
        fs::write(game.join("log.txt"), b"server log").unwrap();

        // A rebuild replaces the folder; the old links go, the base stays read-only.
        build(
            &base_sources(&base_root, &files),
            &instance,
            Placement::Link,
            |_, _| {},
        )
        .unwrap();
        assert_eq!(link_count(&exe).unwrap(), 3, "old and new instance");
        swap(&instance).unwrap();
        assert!(instance.join(INSTANCE_OLD_DIR).is_dir());
        finish(&instance).unwrap();
        assert!(!instance.join(INSTANCE_OLD_DIR).exists());
        assert!(
            !game.join("log.txt").exists(),
            "runtime files went with the old folder"
        );
        assert_eq!(link_count(&exe).unwrap(), 2);
        assert!(fs::metadata(&exe).unwrap().permissions().readonly());

        remove_tree(&instance).unwrap();
        assert!(!instance.exists());
        assert_eq!(link_count(&exe).unwrap(), 1);
        assert!(
            fs::metadata(&exe).unwrap().permissions().readonly(),
            "deleting links leaves the base protected"
        );
        assert_eq!(fs::read(&exe).unwrap(), b"MZ fake");
        crate::files::deny_changes(&base_root, false).unwrap();
        set_read_only(&base_root, &files, false).unwrap();
    }

    #[test]
    fn copies_and_a_changed_base_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let base_root = dir.path().join("base");
        let files = base(&base_root);
        let instance = dir.path().join("beta");

        let placed = build(
            &base_sources(&base_root, &files),
            &instance,
            Placement::Copy,
            |_, _| {},
        )
        .unwrap();
        assert!(placed.iter().all(|p| !p.linked));
        assert_eq!(
            link_count(&base_root.join("HD2DS_SabreSquadron.exe")).unwrap(),
            1
        );
        swap(&instance).unwrap();
        finish(&instance).unwrap();

        // The base changes behind hd2sm's back: the build stops and leaves the instance as it was.
        crate::files::deny_changes(&base_root, false).unwrap();
        set_read_only(&base_root, &files, false).unwrap();
        fs::write(base_root.join("maps").join("Alps3.dta"), b"abd").unwrap();
        fs::remove_file(base_root.join("HD2DS_SabreSquadron.exe")).unwrap();
        let error = build(
            &base_sources(&base_root, &files),
            &instance,
            Placement::Link,
            |_, _| {},
        )
        .unwrap_err();
        match &error {
            BuildError::SourceChanged(m) => {
                assert_eq!(m.missing, ["HD2DS_SabreSquadron.exe (base)"]);
                assert_eq!(m.changed, ["maps/Alps3.dta (base)"]);
            }
            other => panic!("{other}"),
        }
        assert!(
            error.to_string().contains("1 missing, 1 changed"),
            "{error}"
        );
        assert!(!instance.join(INSTANCE_NEW_DIR).exists(), "cleaned up");
        assert_eq!(
            fs::read(
                instance
                    .join(INSTANCE_GAME_DIR)
                    .join("maps")
                    .join("Alps3.dta")
            )
            .unwrap(),
            b"abc",
            "the copy kept the old content"
        );
        remove_tree(&instance).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn a_swap_waits_for_a_file_held_open_in_the_old_folder() {
        use std::os::windows::fs::OpenOptionsExt;

        let dir = tempfile::tempdir().unwrap();
        let base_root = dir.path().join("base");
        let files = base(&base_root);
        let instance = dir.path().join("gamma");
        build(
            &base_sources(&base_root, &files),
            &instance,
            Placement::Link,
            |_, _| {},
        )
        .unwrap();
        swap(&instance).unwrap();
        finish(&instance).unwrap();
        let log = instance.join(INSTANCE_GAME_DIR).join("log.txt");
        fs::write(&log, b"server log").unwrap();

        // Held without delete sharing, as a scanner might: the folder cannot be renamed meanwhile.
        let held = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&log)
            .unwrap();
        build(
            &base_sources(&base_root, &files),
            &instance,
            Placement::Link,
            |_, _| {},
        )
        .unwrap();
        let release = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(700));
            drop(held);
        });
        swap(&instance).unwrap();
        release.join().unwrap();
        finish(&instance).unwrap();
        assert!(!instance.join(INSTANCE_GAME_DIR).join("log.txt").exists());

        // Held for longer than the patience: the swap gives up, the old folder stays, game.new goes.
        let log = instance.join(INSTANCE_GAME_DIR).join("log.txt");
        fs::write(&log, b"server log").unwrap();
        let held = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&log)
            .unwrap();
        build(
            &base_sources(&base_root, &files),
            &instance,
            Placement::Link,
            |_, _| {},
        )
        .unwrap();
        assert!(swap(&instance).is_err());
        assert!(!instance.join(INSTANCE_NEW_DIR).exists());
        assert!(log.exists(), "the old folder is still in place");
        drop(held);
        remove_tree(&instance).unwrap();
        crate::files::deny_changes(&base_root, false).unwrap();
        set_read_only(&base_root, &files, false).unwrap();
    }

    #[test]
    fn volumes_and_joins() {
        let dir = tempfile::tempdir().unwrap();
        let a = volume(dir.path()).unwrap();
        let b = volume(&dir.path().join("not").join("there")).unwrap();
        assert_eq!(a, b, "a missing path is on its parent's volume");
        assert_eq!(
            join(Path::new("root"), "maps/Alps3.dta"),
            Path::new("root").join("maps").join("Alps3.dta")
        );
    }

    /// A copy (a writable source, or a volume without links) stays runnable: the port's server is a file
    /// with execute bits.
    #[cfg(unix)]
    #[test]
    fn copies_keep_the_execute_bits() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("HD2DS_Port");
        fs::write(&source, b"\x7fELF").unwrap();
        fs::set_permissions(&source, fs::Permissions::from_mode(0o750)).unwrap();
        let target = dir.path().join("copy");
        assert_eq!(
            place(&source, &target, Placement::Link, true).unwrap(),
            Made::Copy,
            "writable: copied"
        );
        let mode = fs::metadata(&target).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o750);
    }

    /// A folder on another file system than `near`, where hard links to it fail: tmpfs on Linux, another
    /// ZFS dataset on FreeBSD. `None` where there is none to write in.
    #[cfg(unix)]
    fn other_volume(near: &Path) -> Option<tempfile::TempDir> {
        use std::os::unix::fs::MetadataExt;
        let device = fs::metadata(near).ok()?.dev();
        ["/dev/shm", "/var/tmp", "/tmp"]
            .iter()
            .find_map(|candidate| {
                let dir = tempfile::tempdir_in(candidate).ok()?;
                (fs::metadata(dir.path()).ok()?.dev() != device).then_some(dir)
            })
    }

    #[cfg(unix)]
    #[test]
    fn files_that_cannot_be_hard_linked_get_symbolic_links_but_the_server_does_not() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let Some(other) = other_volume(dir.path()) else {
            eprintln!("skipped: no folder on another file system to build in");
            return;
        };
        let root = dir.path().join("base");
        fs::create_dir_all(root.join("maps")).unwrap();
        fs::write(root.join("HD2DS_Port"), b"\x7fELF").unwrap();
        fs::write(root.join("maps").join("Alps3.dta"), b"abc").unwrap();
        fs::write(root.join("writable.txt"), b"w").unwrap();
        let files = scan(&root, |_| {}).unwrap().files;
        for (name, mode) in [("HD2DS_Port", 0o555), ("maps/Alps3.dta", 0o444)] {
            fs::set_permissions(join(&root, name), fs::Permissions::from_mode(mode)).unwrap();
        }
        let mut wanted = sources(&root, &files, "base");
        for source in &mut wanted {
            source.own_file = source.file.path == "HD2DS_Port";
        }

        let instance = other.path().join("alpha");
        let placed = build(&wanted, &instance, Placement::Link, |_, _| {}).unwrap();
        let how = |path: &str| {
            let p = placed.iter().find(|p| p.file.path == path).unwrap();
            (p.linked, p.symlinked)
        };
        assert_eq!(
            how("maps/Alps3.dta"),
            (false, true),
            "another volume: a symbolic link"
        );
        assert_eq!(
            how("HD2DS_Port"),
            (false, false),
            "the server is a file of its own"
        );
        assert_eq!(how("writable.txt"), (false, false), "writable: copied");
        let new = instance.join(INSTANCE_NEW_DIR);
        let link = new.join("maps").join("Alps3.dta");
        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(
            fs::read_link(&link).unwrap(),
            std::path::absolute(join(&root, "maps/Alps3.dta")).unwrap()
        );
        let server = fs::symlink_metadata(new.join("HD2DS_Port")).unwrap();
        assert!(server.is_file());
        assert_eq!(server.permissions().mode() & 0o111, 0o111, "still runnable");

        // Only the links the build made are followed.
        let rogue = new.join("rogue");
        std::os::unix::fs::symlink(join(&root, "writable.txt"), &rogue).unwrap();
        let found = crate::files::scan_following(&new, |p| p == "maps/Alps3.dta", |_| {}).unwrap();
        assert_eq!(found.skipped, ["rogue"]);
        assert_eq!(
            found
                .files
                .iter()
                .map(|f| f.path.as_str())
                .collect::<Vec<_>>(),
            ["HD2DS_Port", "maps/Alps3.dta", "writable.txt"]
        );
        assert_eq!(found.files[1].size, 3, "the linked file's own size");

        // Removing the instance takes the links away, not the base install's files.
        swap(&instance).unwrap();
        remove_tree(&instance.join(INSTANCE_GAME_DIR)).unwrap();
        assert_eq!(fs::read(join(&root, "maps/Alps3.dta")).unwrap(), b"abc");
        for name in ["HD2DS_Port", "maps/Alps3.dta"] {
            fs::set_permissions(join(&root, name), fs::Permissions::from_mode(0o644)).unwrap();
        }
    }
}
