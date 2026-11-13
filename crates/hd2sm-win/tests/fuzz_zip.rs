//! Fuzz-style tests for unpacking mod zips (`docs/08-security-review.md`): mutated zips, hostile entry
//! names and a zip bomb. Unpacking must return, never panic, never write outside its folder, and stay
//! within its limits.

use std::io::Write;
use std::path::{Path, PathBuf};

use hd2sm_core::mods::PackageLimits;
use hd2sm_win::packages::{PackageError, unzip};
use zip::write::SimpleFileOptions;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n.max(1) as u64) as usize
    }
}

fn zip_of(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    for (name, data) in entries {
        writer
            .start_file(*name, SimpleFileOptions::default())
            .unwrap();
        writer.write_all(data).unwrap();
    }
    writer.finish().unwrap().into_inner()
}

/// Every file under `dir`, with its size.
fn files_under(dir: &Path) -> Vec<(PathBuf, u64)> {
    let mut out = Vec::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let meta = std::fs::symlink_metadata(entry.path()).unwrap();
        if meta.is_dir() {
            out.extend(files_under(&entry.path()));
        } else {
            out.push((entry.path(), meta.len()));
        }
    }
    out
}

const LIMITS: PackageLimits = PackageLimits {
    max_files: 20,
    max_bytes: 64 * 1024,
};

#[test]
fn mutated_zips() {
    let dir = tempfile::tempdir().unwrap();
    let seed = zip_of(&[
        ("data/a.txt", b"alpha".as_slice()),
        ("data/sub/b.pak", &[7u8; 300]),
        ("readme.txt", b"hello"),
    ]);
    let mut rng = Rng(0x5eed_0201);
    for round in 0..600 {
        let mut data = seed.clone();
        for _ in 0..=rng.below(6) {
            let at = rng.below(data.len());
            match rng.below(3) {
                0 => data[at] = rng.next() as u8,
                1 => data[at] ^= 1 << rng.below(8),
                _ => data.truncate(at.max(1)),
            }
        }
        let zip = dir.path().join(format!("{round}.zip"));
        std::fs::write(&zip, &data).unwrap();
        let dest = dir.path().join(format!("out{round}"));
        if let Ok(unpacked) = unzip(&zip, Some(&dest), LIMITS, false) {
            assert!(unpacked.files.len() <= LIMITS.max_files);
            let written = files_under(&dest);
            assert!(written.len() <= LIMITS.max_files);
            assert!(written.iter().map(|(_, n)| n).sum::<u64>() <= LIMITS.max_bytes);
        }
        // Nothing lands next to the output folder.
        let stray = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .filter(|e| {
                let name = e.file_name().to_string_lossy().into_owned();
                !name.ends_with(".zip") && !name.starts_with("out")
            })
            .count();
        assert_eq!(stray, 0, "round {round} wrote outside its folder");
    }
}

#[test]
fn hostile_entry_names_are_refused() {
    let dir = tempfile::tempdir().unwrap();
    for (n, name) in [
        "../evil.txt",
        "a/../../evil.txt",
        "a\\..\\..\\evil.txt",
        "/abs.txt",
        "\\abs.txt",
        "C:/evil.txt",
        "C:evil.txt",
        "file.txt:stream",
        "con.txt",
        "a/NUL",
        "lpt1",
        "a/./b.txt",
        "trailing.",
        "space ",
        "tab\there.txt",
    ]
    .into_iter()
    .enumerate()
    {
        let zip = dir.path().join(format!("{n}.zip"));
        std::fs::write(&zip, zip_of(&[("ok.txt", b"ok"), (name, b"evil")])).unwrap();
        let dest = dir.path().join("work").join(format!("out{n}"));
        let result = unzip(&zip, Some(&dest), LIMITS, false);
        assert!(
            matches!(result, Err(PackageError::BadPath { .. })),
            "{name:?}: {result:?}"
        );
    }
    let outside: Vec<_> = files_under(dir.path())
        .into_iter()
        .filter(|(p, _)| p.extension().is_none_or(|e| e != "zip"))
        .filter(|(p, _)| !p.starts_with(dir.path().join("work")))
        .collect();
    assert!(outside.is_empty(), "{outside:?}");

    let zip = dir.path().join("case.zip");
    std::fs::write(&zip, zip_of(&[("Data/A.txt", b"1"), ("data/a.TXT", b"2")])).unwrap();
    assert!(matches!(
        unzip(&zip, None, LIMITS, false),
        Err(PackageError::Collision(..))
    ));
    let zip = dir.path().join("exe.zip");
    std::fs::write(&zip, zip_of(&[("bin/x.txt", b"MZ\x90\x00")])).unwrap();
    assert!(matches!(
        unzip(&zip, None, LIMITS, false),
        Err(PackageError::Executable(..))
    ));
}

#[test]
fn a_zip_bomb_stops_at_the_limit() {
    let dir = tempfile::tempdir().unwrap();
    let zeros = vec![0u8; 4 * 1024 * 1024];
    let mut writer = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    writer
        .start_file(
            "bomb.bin",
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated),
        )
        .unwrap();
    writer.write_all(&zeros).unwrap();
    let data = writer.finish().unwrap().into_inner();
    assert!(data.len() < 64 * 1024, "compresses well");
    let zip = dir.path().join("bomb.zip");
    std::fs::write(&zip, data).unwrap();
    let dest = dir.path().join("out");
    let result = unzip(&zip, Some(&dest), LIMITS, false);
    assert!(
        matches!(result, Err(PackageError::TooLarge(_))),
        "{result:?}"
    );
    let written: u64 = files_under(&dest).iter().map(|(_, n)| n).sum();
    assert!(
        written <= LIMITS.max_bytes + 64 * 1024,
        "{written} bytes written"
    );
}
