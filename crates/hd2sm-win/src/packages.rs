//! Mod packages on disk (`docs/02-plan.md` §8.3, Phase 4c, portable): unpacking a zip, copying a folder
//! or taking a single `.dta` archive into a mod version's `files` folder, checking every entry on the
//! way, and writing a zip for players.
//!
//! Every path passes [`check_entry_path`] before anything is written, two paths that differ only in case
//! are refused, links and encrypted entries are refused, and the number of files and the bytes actually
//! written are capped by [`PackageLimits`] (a zip's own size fields are not trusted). Executable content
//! ([`is_executable`]) is listed, and refused unless the caller allows it (the host's CLI).

use std::fs::{self, File};
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};

use hd2sm_core::instance::FileEntry;
use hd2sm_core::mods::{
    PackageLimits, PathProblem, SeenPaths, check_entry_path, dta_mod_path, is_dta_archive,
    is_executable,
};
use sha2::{Digest, Sha256};
use zip::ZipArchive;
use zip::result::ZipError;
use zip::write::SimpleFileOptions;

use crate::exe_profile::to_hex;
use crate::instances::join;

/// What a package holds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Unpacked {
    /// Every file, sorted by path (case-insensitively).
    pub files: Vec<FileEntry>,
    /// The files [`is_executable`] flags.
    pub executable: Vec<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum PackageError {
    #[error("{path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("not a zip hd2sm can read: {0}")]
    Zip(String),
    #[error("{path:?} has {problem}")]
    BadPath { path: String, problem: PathProblem },
    #[error("{0:?} and {1:?} would be the same file on Windows (only the case differs)")]
    Collision(String, String),
    #[error("{0:?} is a link; packages hold plain files only")]
    Link(String),
    #[error("{0:?} is encrypted")]
    Encrypted(String),
    #[error("the package has more than {0} files")]
    TooManyFiles(usize),
    #[error("the package unpacks to more than {} MB", .0 / 1024 / 1024)]
    TooLarge(u64),
    #[error(
        "executable content can only be added at the host (hd2sm mod add), not uploaded: {}",
        listed(.0)
    )]
    Executable(Vec<String>),
    #[error("the package has no files")]
    Empty,
    #[error("not a .dta archive (it does not start with ISD0 or ISD1)")]
    NotDta,
    #[error("{0}")]
    DtaName(String),
}

fn listed(paths: &[String]) -> String {
    let mut text = paths.iter().take(5).cloned().collect::<Vec<_>>().join(", ");
    if paths.len() > 5 {
        text.push_str(&format!(" and {} more", paths.len() - 5));
    }
    text
}

fn at(path: &Path) -> impl FnOnce(io::Error) -> PackageError + '_ {
    move |source| PackageError::Io {
        path: path.to_path_buf(),
        source,
    }
}

fn zip_error(error: ZipError) -> PackageError {
    match error {
        ZipError::UnsupportedArchive(what) => PackageError::Zip(format!(
            "{what} (hd2sm reads stored, Deflate and Deflate64 entries: zip it again with those)"
        )),
        ZipError::Io(error) => PackageError::Zip(error.to_string()),
        other => PackageError::Zip(other.to_string()),
    }
}

/// Copies `from` into `to` (if any), hashing it, refusing to go past `allowed` bytes. Returns the size,
/// the SHA-256 and the first bytes.
fn copy_hashing(
    from: &mut impl Read,
    mut to: Option<&mut dyn Write>,
    allowed: u64,
) -> Result<(u64, String, Vec<u8>), io::Error> {
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 64 * 1024];
    let mut first = Vec::new();
    let mut size = 0u64;
    loop {
        let read = match from.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        size += read as u64;
        if size > allowed {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                "over the limit",
            ));
        }
        if first.len() < 2 {
            first.extend_from_slice(&buffer[..read.min(2 - first.len())]);
        }
        hasher.update(&buffer[..read]);
        if let Some(to) = to.as_deref_mut() {
            to.write_all(&buffer[..read])?;
        }
    }
    Ok((size, to_hex(&hasher.finalize().into()), first))
}

/// Collects the files of a package as they are read, enforcing the limits.
struct Collector {
    limits: PackageLimits,
    seen: SeenPaths,
    total: u64,
    out: Unpacked,
}

impl Collector {
    fn new(limits: PackageLimits) -> Self {
        Self {
            limits,
            seen: SeenPaths::default(),
            total: 0,
            out: Unpacked::default(),
        }
    }

    /// Checks a file's path before its content is read; returns it with `/` separators.
    fn path(&mut self, raw: &str) -> Result<String, PackageError> {
        let path = check_entry_path(raw).map_err(|problem| PackageError::BadPath {
            path: raw.to_owned(),
            problem,
        })?;
        self.seen
            .add(&path)
            .map_err(|earlier| PackageError::Collision(earlier, path.clone()))?;
        if self.out.files.len() >= self.limits.max_files {
            return Err(PackageError::TooManyFiles(self.limits.max_files));
        }
        Ok(path)
    }

    /// Copies one file's content (to `target` if given) and records it.
    fn file(
        &mut self,
        path: String,
        content: &mut impl Read,
        target: Option<&Path>,
    ) -> Result<(), PackageError> {
        let allowed = self.limits.max_bytes - self.total;
        let result = match target {
            Some(target) => {
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent).map_err(at(parent))?;
                }
                let file = File::create_new(target).map_err(at(target))?;
                let mut writer = BufWriter::new(file);
                let copied = copy_hashing(content, Some(&mut writer), allowed);
                copied.and_then(|c| writer.flush().map(|()| c))
            }
            None => copy_hashing(content, None, allowed),
        };
        let (size, sha256, first) = match result {
            Ok(done) => done,
            Err(error) if error.kind() == io::ErrorKind::FileTooLarge => {
                return Err(PackageError::TooLarge(self.limits.max_bytes));
            }
            Err(error) => {
                return Err(match target {
                    Some(target) => at(target)(error),
                    None => PackageError::Zip(format!("{path}: {error}")),
                });
            }
        };
        self.total += size;
        if is_executable(&path, &first) {
            self.out.executable.push(path.clone());
        }
        self.out.files.push(FileEntry { path, size, sha256 });
        Ok(())
    }

    fn finish(mut self, allow_executables: bool) -> Result<Unpacked, PackageError> {
        if self.out.files.is_empty() {
            return Err(PackageError::Empty);
        }
        if !self.out.executable.is_empty() && !allow_executables {
            return Err(PackageError::Executable(self.out.executable));
        }
        self.out.files.sort_by_key(|f| f.path.to_lowercase());
        self.out.executable.sort();
        Ok(self.out)
    }
}

/// Reads every entry of a zip, unpacking the files under `dest` when given (which must not hold them
/// yet). Folders in the zip are not created on their own: only files count.
pub fn unzip(
    zip: &Path,
    dest: Option<&Path>,
    limits: PackageLimits,
    allow_executables: bool,
) -> Result<Unpacked, PackageError> {
    let file = File::open(zip).map_err(at(zip))?;
    let mut archive = ZipArchive::new(BufReader::new(file)).map_err(zip_error)?;
    let mut collector = Collector::new(limits);
    for index in 0..archive.len() {
        let (raw_name, is_dir) = {
            let entry = archive.by_index_raw(index).map_err(zip_error)?;
            let name = entry.name().map_err(zip_error)?.into_owned();
            if entry.is_symlink() {
                return Err(PackageError::Link(name));
            }
            if entry.encrypted() {
                return Err(PackageError::Encrypted(name));
            }
            (name, entry.is_dir())
        };
        if is_dir {
            check_entry_path(&raw_name).map_err(|problem| PackageError::BadPath {
                path: raw_name.clone(),
                problem,
            })?;
            continue;
        }
        let path = collector.path(&raw_name)?;
        let mut entry = archive.by_index(index).map_err(zip_error)?;
        let target = dest.map(|dest| join(dest, &path));
        collector.file(path, &mut entry, target.as_deref())?;
    }
    collector.finish(allow_executables)
}

/// Copies every file under `src` into `dest` (which must not hold them yet), with the same checks as a
/// zip. Links and other special entries are refused.
pub fn copy_folder(
    src: &Path,
    dest: &Path,
    limits: PackageLimits,
    allow_executables: bool,
) -> Result<Unpacked, PackageError> {
    let mut collector = Collector::new(limits);
    let mut pending = vec![src.to_path_buf()];
    while let Some(dir) = pending.pop() {
        let mut entries = fs::read_dir(&dir)
            .map_err(at(&dir))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(at(&dir))?;
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            let path = entry.path();
            let kind = entry.file_type().map_err(at(&path))?;
            let relative = path
                .strip_prefix(src)
                .unwrap_or(&path)
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            if kind.is_symlink() {
                return Err(PackageError::Link(relative));
            } else if kind.is_dir() {
                pending.push(path);
            } else if kind.is_file() {
                let checked = collector.path(&relative)?;
                let mut content = File::open(&path).map_err(at(&path))?;
                let target = join(dest, &checked);
                collector.file(checked, &mut content, Some(&target))?;
            } else {
                return Err(PackageError::Link(relative));
            }
        }
    }
    collector.finish(allow_executables)
}

/// Takes one `.dta` archive as a package: copied to `Mods\<name>` under `dest` (which must not hold it
/// yet), where a `rw_data.dll` that mounts mods finds it. `name` is the archive's file name in the `Mods`
/// folder (it must end in `.dta`). The archive must start like one (`ISD0` / `ISD1`); its content is not
/// read further.
pub fn copy_dta(
    archive: &Path,
    name: &str,
    dest: &Path,
    limits: PackageLimits,
) -> Result<Unpacked, PackageError> {
    let mut first = [0u8; 4];
    let mut file = File::open(archive).map_err(at(archive))?;
    let read = read_up_to(&mut file, &mut first).map_err(at(archive))?;
    if !is_dta_archive(&first[..read]) {
        return Err(PackageError::NotDta);
    }
    drop(file);
    let path = dta_mod_path(name).map_err(PackageError::DtaName)?;
    let mut collector = Collector::new(limits);
    let path = collector.path(&path)?;
    let mut content = File::open(archive).map_err(at(archive))?;
    let target = join(dest, &path);
    collector.file(path, &mut content, Some(&target))?;
    collector.finish(false)
}

/// Reads until `buffer` is full or the file ends; returns how much was read.
fn read_up_to(from: &mut impl Read, buffer: &mut [u8]) -> io::Result<usize> {
    let mut filled = 0;
    while filled < buffer.len() {
        match from.read(&mut buffer[filled..]) {
            Ok(0) => break,
            Ok(read) => filled += read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(filled)
}

/// Writes the listed files under `root` into a new zip (Deflate). Returns its size and SHA-256.
pub fn write_zip(
    root: &Path,
    files: &[FileEntry],
    zip: &Path,
) -> Result<(u64, String), PackageError> {
    let out = File::create_new(zip).map_err(at(zip))?;
    let mut writer = zip::ZipWriter::new(BufWriter::new(out));
    for entry in files {
        let options = SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated)
            .large_file(entry.size >= u64::from(u32::MAX));
        writer
            .start_file(entry.path.as_str(), options)
            .map_err(zip_error)?;
        let source = join(root, &entry.path);
        let mut input = File::open(&source).map_err(at(&source))?;
        io::copy(&mut input, &mut writer).map_err(at(&source))?;
    }
    writer
        .finish()
        .map_err(zip_error)?
        .flush()
        .map_err(at(zip))?;
    hash_file(zip).map_err(at(zip))
}

/// A file's size and SHA-256.
pub fn hash_file(path: &Path) -> io::Result<(u64, String)> {
    let mut file = File::open(path)?;
    let (size, sha256, _) = copy_hashing(&mut file, None, u64::MAX)?;
    Ok((size, sha256))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_zip(path: &Path, entries: &[(&str, &[u8])]) {
        let mut writer = zip::ZipWriter::new(File::create(path).unwrap());
        for (name, content) in entries {
            if name.ends_with('/') {
                writer
                    .add_directory(*name, SimpleFileOptions::default())
                    .unwrap();
            } else {
                writer
                    .start_file(*name, SimpleFileOptions::default())
                    .unwrap();
                writer.write_all(content).unwrap();
            }
        }
        writer.finish().unwrap();
    }

    fn paths(unpacked: &Unpacked) -> Vec<&str> {
        unpacked.files.iter().map(|f| f.path.as_str()).collect()
    }

    #[test]
    fn unzips_checks_and_rezips() {
        let dir = tempfile::tempdir().unwrap();
        let zip = dir.path().join("mod.zip");
        make_zip(
            &zip,
            &[
                ("maps/", b""),
                ("maps/Alps3.dta", b"abc"),
                ("mpmaplist.txt", b"[objectives]"),
                ("Models\\gun.4ds", b"4ds"),
            ],
        );
        let checked = unzip(&zip, None, PackageLimits::default(), false).unwrap();
        assert_eq!(
            paths(&checked),
            ["maps/Alps3.dta", "Models/gun.4ds", "mpmaplist.txt"]
        );
        assert!(!dir.path().join("files").exists(), "a check writes nothing");

        let dest = dir.path().join("files");
        let unpacked = unzip(&zip, Some(&dest), PackageLimits::default(), false).unwrap();
        assert_eq!(unpacked, checked);
        assert_eq!(
            fs::read(dest.join("maps").join("Alps3.dta")).unwrap(),
            b"abc"
        );
        assert_eq!(
            unpacked.files[0].sha256,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );

        let again = dir.path().join("again.zip");
        let (size, sha256) = write_zip(&dest, &unpacked.files, &again).unwrap();
        assert_eq!((size, sha256), hash_file(&again).unwrap());
        assert_eq!(
            unzip(&again, None, PackageLimits::default(), false)
                .unwrap()
                .files,
            unpacked.files
        );
    }

    #[test]
    fn refuses_bad_packages() {
        let dir = tempfile::tempdir().unwrap();
        let check = |entries: &[(&str, &[u8])], limits: PackageLimits, allow: bool| {
            let zip = dir.path().join("t.zip");
            let _ = fs::remove_file(&zip);
            make_zip(&zip, entries);
            unzip(&zip, None, limits, allow)
        };
        let limits = PackageLimits::default();
        assert!(matches!(
            check(&[("../evil.txt", b"x")], limits, false),
            Err(PackageError::BadPath {
                problem: PathProblem::DotPart,
                ..
            })
        ));
        assert!(matches!(
            check(&[("a.txt:hidden", b"x")], limits, false),
            Err(PackageError::BadPath {
                problem: PathProblem::Colon,
                ..
            })
        ));
        assert!(matches!(
            check(&[("maps/a.dta", b"x"), ("MAPS/A.DTA", b"y")], limits, false),
            Err(PackageError::Collision(..))
        ));
        assert!(matches!(
            check(&[("maps/", b"")], limits, false),
            Err(PackageError::Empty)
        ));
        let exe = check(
            &[
                ("d3d8.dll", b"MZ"),
                ("maps/x.dta", b"MZ\x90"),
                ("ok.txt", b"hi"),
            ],
            limits,
            false,
        );
        match exe {
            Err(PackageError::Executable(found)) => assert_eq!(found, ["d3d8.dll", "maps/x.dta"]),
            other => panic!("{other:?}"),
        }
        let allowed = check(&[("d3d8.dll", b"MZ"), ("ok.txt", b"hi")], limits, true).unwrap();
        assert_eq!(allowed.executable, ["d3d8.dll"]);
        let small = PackageLimits {
            max_files: 2,
            max_bytes: 10,
        };
        assert!(matches!(
            check(&[("a", b"1"), ("b", b"2"), ("c", b"3")], small, false),
            Err(PackageError::TooManyFiles(2))
        ));
        // A highly compressible entry: refused by what it really unpacks to.
        let zeros = vec![0u8; 1000];
        assert!(matches!(
            check(&[("big.bin", &zeros)], small, false),
            Err(PackageError::TooLarge(10))
        ));
        fs::write(dir.path().join("not.zip"), b"hello").unwrap();
        assert!(matches!(
            unzip(&dir.path().join("not.zip"), None, limits, false),
            Err(PackageError::Zip(_))
        ));
    }

    #[test]
    fn takes_a_dta_archive() {
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("upload.bin");
        fs::write(&archive, b"ISD1 and the rest of an archive").unwrap();
        let dest = dir.path().join("files");
        let taken = copy_dta(&archive, "Big Guns.dta", &dest, PackageLimits::default()).unwrap();
        assert_eq!(paths(&taken), ["Mods/Big Guns.dta"]);
        assert_eq!(taken.files[0].size, 31);
        assert!(taken.executable.is_empty());
        assert_eq!(
            fs::read(dest.join("Mods").join("Big Guns.dta")).unwrap(),
            b"ISD1 and the rest of an archive"
        );

        let elsewhere = dir.path().join("refused");
        assert!(matches!(
            copy_dta(&archive, "guns.zip", &elsewhere, PackageLimits::default()),
            Err(PackageError::DtaName(_))
        ));
        let zip = dir.path().join("mod.zip");
        make_zip(&zip, &[("a.txt", b"x")]);
        assert!(matches!(
            copy_dta(&zip, "a.dta", &elsewhere, PackageLimits::default()),
            Err(PackageError::NotDta)
        ));
        fs::write(&archive, b"ISD").unwrap();
        assert!(matches!(
            copy_dta(&archive, "a.dta", &elsewhere, PackageLimits::default()),
            Err(PackageError::NotDta)
        ));
        let small = PackageLimits {
            max_files: 10,
            max_bytes: 10,
        };
        fs::write(&archive, b"ISD0 longer than ten bytes").unwrap();
        assert!(matches!(
            copy_dta(&archive, "a.dta", &elsewhere, small),
            Err(PackageError::TooLarge(10))
        ));
        assert!(!elsewhere.join("Mods").join("guns.zip").exists());
    }

    #[test]
    fn copies_folders() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src");
        fs::create_dir_all(src.join("maps").join("deep")).unwrap();
        fs::write(src.join("maps").join("deep").join("x.dta"), b"abc").unwrap();
        fs::write(src.join("setup.exe"), b"MZ").unwrap();
        let dest = dir.path().join("files");
        assert!(matches!(
            copy_folder(
                &src,
                &dir.path().join("refused"),
                PackageLimits::default(),
                false
            ),
            Err(PackageError::Executable(_))
        ));
        let copied = copy_folder(&src, &dest, PackageLimits::default(), true).unwrap();
        assert_eq!(paths(&copied), ["maps/deep/x.dta", "setup.exe"]);
        assert_eq!(copied.executable, ["setup.exe"]);
        assert_eq!(fs::read(dest.join("setup.exe")).unwrap(), b"MZ");
    }
}
