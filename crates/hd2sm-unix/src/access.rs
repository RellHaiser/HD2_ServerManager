//! Whether hd2sm's own account can reach its files, for `hd2sm setup` and `hd2sm doctor` (which run as
//! root) and for refusing commands run as root in the account's data folder.
//!
//! A service account reaches a file only if it may search every folder above it. An install unpacked
//! in `/root` (mode 750 on FreeBSD, 700 on most Linux systems) or in a private home folder cannot be
//! started by the account at all, and a file root makes in the data folder (a database opened by a
//! command run as root) shuts the account out of it.

use std::fs::Metadata;
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;

/// An account, as the system knows it: its user id and every group it is in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    pub name: String,
    pub uid: u32,
    pub gids: Vec<u32>,
}

impl Account {
    /// The account with this name or user id, through `id(1)`, which also knows accounts from a
    /// directory service; `None` if there is no such account.
    pub fn lookup(name: &str) -> io::Result<Option<Self>> {
        let id = |args: &[&str]| -> io::Result<Option<String>> {
            let output = Command::new("id").args(args).arg(name).output()?;
            Ok(output
                .status
                .success()
                .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned()))
        };
        let number = |text: &str| {
            text.parse::<u32>()
                .map_err(|_| io::Error::other(format!("id printed {text:?}")))
        };
        let (Some(uid), Some(gids), Some(user)) = (id(&["-u"])?, id(&["-G"])?, id(&["-un"])?)
        else {
            return Ok(None);
        };
        Ok(Some(Self {
            name: user,
            uid: number(&uid)?,
            gids: gids
                .split_whitespace()
                .map(number)
                .collect::<io::Result<_>>()?,
        }))
    }
}

/// The user id this process runs with.
pub fn effective_uid() -> u32 {
    rustix::process::geteuid().as_raw()
}

/// What the account needs of a file. Folders above it always need search (`x`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Need {
    /// Read: a config file.
    Read,
    /// Read and run: hd2sm itself.
    Run,
    /// Write, and search for a folder: the data, instances and mods folders and what is in them.
    Write,
}

impl Need {
    fn bits(self, folder: bool) -> u32 {
        match self {
            Self::Read => 0o4,
            Self::Run => 0o5,
            Self::Write if folder => 0o3,
            Self::Write => 0o2,
        }
    }
}

/// Whether `account` (`None`: one that does not exist yet, with no groups) has `bits` (`r` 4, `w` 2,
/// `x` 1, as one octal digit) on a file with this mode and owner. Root has everything.
pub fn allowed(mode: u32, uid: u32, gid: u32, account: Option<&Account>, bits: u32) -> bool {
    let class = match account {
        Some(account) if account.uid == 0 => return true,
        Some(account) if account.uid == uid => mode >> 6,
        Some(account) if account.gids.contains(&gid) => mode >> 3,
        _ => mode,
    };
    class & bits == bits
}

/// Why the account cannot reach a file: the file, or the folder above it, that stops it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Blocked {
    pub path: PathBuf,
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    /// What it lacks there: "enter", "read", "run" or "write in".
    pub lacks: &'static str,
}

impl std::fmt::Display for Blocked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "it cannot {} {} (mode {:o}, owner {}, group {})",
            self.lacks,
            self.path.display(),
            self.mode,
            self.uid,
            self.gid
        )
    }
}

/// The first thing that stops `account` reaching `path` for `need`: a folder above it it may not
/// search, or the file itself. `None` if it can, or if `path` (or a folder above it) does not exist:
/// what is missing is made later, by hd2sm or by the setup steps.
pub fn blocked(path: &Path, account: Option<&Account>, need: Need) -> Option<Blocked> {
    let path = std::path::absolute(path).ok()?;
    let check = |at: &Path, metadata: &Metadata, bits: u32, lacks| {
        (!allowed(
            metadata.mode(),
            metadata.uid(),
            metadata.gid(),
            account,
            bits,
        ))
        .then(|| Blocked {
            path: at.to_owned(),
            mode: metadata.mode() & 0o7777,
            uid: metadata.uid(),
            gid: metadata.gid(),
            lacks,
        })
    };
    let mut above: Vec<&Path> = path.ancestors().skip(1).collect();
    above.reverse();
    for folder in above {
        let metadata = std::fs::metadata(folder).ok()?;
        if let Some(blocked) = check(folder, &metadata, 0o1, "enter") {
            return Some(blocked);
        }
    }
    let metadata = std::fs::metadata(&path).ok()?;
    let lacks = match need {
        Need::Read => "read",
        Need::Run => "run",
        Need::Write => "write in",
    };
    check(&path, &metadata, need.bits(metadata.is_dir()), lacks)
}

/// Files and folders in `folder` that `account` cannot write: made by another account, such as root
/// running an hd2sm command. Goes `depth` folders down (0: only what is directly in it), and leaves out
/// the folders named in `skip`; stops after `limit`.
pub fn not_writable(
    folder: &Path,
    account: &Account,
    depth: usize,
    skip: &[PathBuf],
    limit: usize,
) -> Vec<PathBuf> {
    let mut found = Vec::new();
    walk(folder, account, depth, skip, limit, &mut found);
    found
}

fn walk(
    folder: &Path,
    account: &Account,
    depth: usize,
    skip: &[PathBuf],
    limit: usize,
    found: &mut Vec<PathBuf>,
) {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return;
    };
    let mut entries: Vec<_> = entries.flatten().map(|entry| entry.path()).collect();
    entries.sort();
    for path in entries {
        if found.len() >= limit {
            return;
        }
        if skip.iter().any(|skipped| skipped == &path) {
            continue;
        }
        // Not followed: a link's target is checked where it lives.
        let Ok(metadata) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        if metadata.file_type().is_symlink() {
            continue;
        }
        let folder = metadata.is_dir();
        if !allowed(
            metadata.mode(),
            metadata.uid(),
            metadata.gid(),
            Some(account),
            Need::Write.bits(folder),
        ) {
            found.push(path);
        } else if folder && depth > 0 {
            walk(&path, account, depth - 1, skip, limit, found);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    fn account(uid: u32, gids: &[u32]) -> Account {
        Account {
            name: "hd2sm".into(),
            uid,
            gids: gids.to_vec(),
        }
    }

    #[test]
    fn the_owner_group_and_others_bits_apply_in_turn() {
        let hd2sm = account(1001, &[1001, 5]);
        // /root on FreeBSD: 750 root:wheel; hd2sm is not in wheel.
        assert!(!allowed(0o750, 0, 0, Some(&hd2sm), 0o1));
        // In the group: the group's bits, even when others have more.
        assert!(allowed(0o750, 0, 5, Some(&hd2sm), 0o1));
        assert!(!allowed(0o707, 0, 5, Some(&hd2sm), 0o1));
        // The owner: the owner's bits only.
        assert!(allowed(0o700, 1001, 0, Some(&hd2sm), 0o3));
        assert!(!allowed(0o077, 1001, 0, Some(&hd2sm), 0o1));
        // A database made by root with umask 022.
        assert!(!allowed(0o644, 0, 1001, Some(&hd2sm), 0o2));
        // An account not made yet: others' bits.
        assert!(allowed(0o755, 0, 0, None, 0o5));
        assert!(!allowed(0o750, 0, 0, None, 0o1));
        // Root has everything.
        assert!(allowed(0o000, 1001, 1001, Some(&account(0, &[0])), 0o7));
    }

    #[test]
    fn a_closed_folder_above_stops_the_account() {
        let dir = tempfile::tempdir().unwrap();
        // tempdir makes its folder for its own account alone.
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        let owner = std::fs::metadata(dir.path()).unwrap();
        let other = account(
            owner.uid().wrapping_add(4242),
            &[owner.gid().wrapping_add(4242)],
        );
        if let Some(closed) = blocked(dir.path(), Some(&other), Need::Read) {
            eprintln!("skipped: the temporary folder is closed to others: {closed}");
            return;
        }
        let home = dir.path().join("root");
        let install = home.join("hd2sm-0.3.1");
        std::fs::create_dir_all(&install).unwrap();
        let exe = install.join("hd2sm");
        std::fs::write(&exe, b"#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(&install, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o750)).unwrap();

        let found = blocked(&exe, Some(&other), Need::Run).unwrap();
        assert_eq!(found.path, home);
        assert_eq!(found.lacks, "enter");
        assert_eq!(found.mode, 0o750);
        assert!(found.to_string().contains("cannot enter"), "{found}");
        assert!(blocked(&exe, None, Need::Run).is_some());

        std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert_eq!(blocked(&exe, Some(&other), Need::Run), None);
        // The file itself: readable but not runnable.
        std::fs::set_permissions(&exe, std::fs::Permissions::from_mode(0o644)).unwrap();
        let found = blocked(&exe, Some(&other), Need::Run).unwrap();
        assert_eq!((found.path.as_path(), found.lacks), (exe.as_path(), "run"));
        assert_eq!(blocked(&exe, Some(&other), Need::Read), None);
        // What does not exist yet is made later.
        assert_eq!(
            blocked(&install.join("data"), Some(&other), Need::Write),
            None
        );
    }

    #[test]
    fn files_another_account_made_are_found() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        for name in ["hd2sm.sqlite", "hd2sm.key"] {
            std::fs::write(data.join(name), b"x").unwrap();
        }
        std::fs::create_dir_all(data.join("logs")).unwrap();
        std::fs::write(data.join("logs").join("hd2sm.log"), b"x").unwrap();
        std::fs::create_dir_all(data.join("setup")).unwrap();
        std::fs::write(data.join("setup").join("hd2sm"), b"x").unwrap();
        let mode = |path: PathBuf, mode| {
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode)).unwrap();
        };
        mode(data.join("hd2sm.sqlite"), 0o644);
        mode(data.join("hd2sm.key"), 0o600);
        mode(data.join("logs").join("hd2sm.log"), 0o644);
        mode(data.join("setup").join("hd2sm"), 0o644);
        let owner = std::fs::metadata(data).unwrap();
        let stranger = account(owner.uid().wrapping_add(4242), &[]);
        let skip = [data.join("setup")];

        let found = not_writable(data, &stranger, 1, &skip, 10);
        assert_eq!(
            found,
            [
                data.join("hd2sm.key"),
                data.join("hd2sm.sqlite"),
                data.join("logs"),
            ]
        );
        assert_eq!(not_writable(data, &stranger, 1, &skip, 2).len(), 2);
        let me = account(owner.uid(), &[owner.gid()]);
        assert!(not_writable(data, &me, 1, &skip, 10).is_empty());
    }
}
