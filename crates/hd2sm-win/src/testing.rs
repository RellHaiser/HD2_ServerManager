//! Test support (feature `testing`): a scratch folder that can always be deleted.
//!
//! Base installs and mod versions get a permission entry denying Everyone changes
//! ([`crate::files::deny_changes`]), which also refuses deleting them. A test's temporary folder holding
//! one would be left behind on every run; [`Scratch`] lifts such entries before it deletes itself.

use std::path::Path;

/// A temporary folder, deleted (deny entries lifted first) when dropped.
#[derive(Debug)]
pub struct Scratch(tempfile::TempDir);

/// A new scratch folder.
pub fn scratch() -> Scratch {
    Scratch(tempfile::tempdir().expect("a temporary folder"))
}

impl Scratch {
    pub fn path(&self) -> &Path {
        self.0.path()
    }
}

impl AsRef<Path> for Scratch {
    fn as_ref(&self) -> &Path {
        self.path()
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        lift_denies(self.0.path());
    }
}

/// Takes the entries denying changes off every folder under `root` (links are not followed).
pub fn lift_denies(root: &Path) {
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        if crate::files::changes_denied(&dir) == Some(true) {
            let _ = crate::files::deny_changes(&dir, false);
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if entry
                .file_type()
                .is_ok_and(|t| t.is_dir() && !t.is_symlink())
            {
                pending.push(entry.path());
            }
        }
    }
}
