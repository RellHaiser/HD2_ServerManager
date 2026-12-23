//! `hd2sm base …`: base installs from the host's command line (`docs/02-plan.md` §8, Phase 4a).
//!
//! - `add <name> <folder>` scans the folder (every file's size and SHA-256), finds the dedicated server
//!   exes and the builds they are, and registers it. It is protected (`--no-protect` leaves it as it is),
//!   because instances will share its files through hard links (Phase 4b): the files are set read-only,
//!   and the folder gets a permission entry denying Everyone changes, inherited by every file
//!   (`hd2sm_win::files::deny_changes`). The attribute alone could be cleared by anyone.
//! - `list`, `verify <name>` (compares the folder with its manifest; changes nothing),
//!   `rescan <name>` (records the folder as it is now, and protects a protected base again, adding the
//!   entry to bases registered before it existed), `remove <name>` (forgets it; `--unprotect` takes
//!   the protection off).
//!
//! Every change is written to the audit log as done at the host.

use std::path::Path;

use anyhow::{Context, bail};
use hd2sm_core::instance::{BaseInstall, ExeFound, FileEntry, drift, exe_kind_of};
use hd2sm_core::model::{Actor, ExeKind};
use hd2sm_store::{NewAudit, Store};
use hd2sm_win::ExeProfiles;
use hd2sm_win::exe_profile::parse_hex;
use hd2sm_win::files;
use jiff::Timestamp;

use crate::cli::BaseCommand;
use crate::config::Settings;

pub async fn run(settings: &Settings, store: &Store, command: BaseCommand) -> anyhow::Result<()> {
    let now = Timestamp::now();
    match command {
        BaseCommand::Add {
            name,
            folder,
            no_protect,
        } => {
            let folder = std::path::absolute(&folder)
                .with_context(|| format!("cannot use {}", folder.display()))?;
            check_folder(settings, store, &folder).await?;
            let scan = scan(&folder).await?;
            let exes = exes(settings, &scan.files)?;
            if exes.is_empty() {
                bail!("{} has {NO_SERVER}", folder.display());
            }
            let protected = if no_protect {
                false
            } else {
                protect(&folder, &scan.files, true).await?;
                true
            };
            let base = store
                .add_base_install(name, folder, exes, scan.files, protected, now)
                .await?;
            audit(store, now, "base.add", &base).await?;
            print!("{}", describe(&base));
            if protected {
                println!(
                    "Its files are now read-only, and its folder denies everyone changes (a permission \
                     entry, inherited by every file and by the instances' links to them); `hd2sm base \
                     remove {} --unprotect` takes both off.",
                    base.name
                );
            }
        }
        BaseCommand::List => {
            let bases = store.base_installs().await?;
            if bases.is_empty() {
                println!("No base installs yet (`hd2sm base add <name> <folder>`).");
            }
            for base in bases {
                print!("{}", describe(&base));
            }
        }
        BaseCommand::Verify { name } => {
            let base = store.base_install(name).await?;
            let manifest = store.base_files(base.id).await?;
            let scan = scan(&base.path).await?;
            let drift = drift(&manifest, &scan.files);
            if drift.is_empty() {
                println!(
                    "{}: all {} files match the manifest.",
                    base.name,
                    manifest.len()
                );
            } else {
                for (label, list) in [
                    ("missing", &drift.missing),
                    ("changed", &drift.changed),
                    ("added", &drift.added),
                ] {
                    for path in list.iter().take(50) {
                        println!("  {label:<8} {path}");
                    }
                    if list.len() > 50 {
                        println!("  … and {} more {label}", list.len() - 50);
                    }
                }
                println!(
                    "{}: {} missing, {} changed, {} added. `hd2sm base rescan {}` records the folder as it is now.",
                    base.name,
                    drift.missing.len(),
                    drift.changed.len(),
                    drift.added.len(),
                    base.name
                );
            }
        }
        BaseCommand::Rescan { name } => {
            let base = store.base_install(name).await?;
            let scan = scan(&base.path).await?;
            let exes = exes(settings, &scan.files)?;
            if base.protected {
                protect(&base.path, &scan.files, true).await?;
            }
            let base = store
                .rescan_base_install(base.id, exes, scan.files, base.protected, now)
                .await?;
            audit(store, now, "base.rescan", &base).await?;
            print!("{}", describe(&base));
        }
        BaseCommand::Remove { name, unprotect } => {
            let base = store.base_install(name).await?;
            let servers = store.servers().await?;
            let users: Vec<String> = servers
                .iter()
                .filter(|s| same_or_inside(&s.settings.game_dir, &base.path))
                .map(|s| s.settings.slug.clone())
                .collect();
            if !users.is_empty() {
                bail!(
                    "servers run from this folder: {}; move them first",
                    users.join(", ")
                );
            }
            // Checked before anything changes: clearing read-only on the base would clear it on every
            // instance's links too.
            let built: Vec<String> = store
                .instances()
                .await?
                .into_iter()
                .filter(|i| i.base_id == base.id)
                .map(|i| {
                    servers.iter().find(|s| s.id == i.server).map_or_else(
                        || format!("server {}", i.server.0),
                        |s| s.settings.slug.clone(),
                    )
                })
                .collect();
            if !built.is_empty() {
                bail!(
                    "the instances of {} are built from it; rebuild them from another base install first (hd2sm instance build <server> --base <name>)",
                    built.join(", ")
                );
            }
            if unprotect {
                let manifest = store.base_files(base.id).await?;
                let cleared = protect(&base.path, &manifest, false).await?;
                println!("The deny entry is off and {cleared} files are writable again.");
            }
            store.delete_base_install(base.id).await?;
            audit(store, now, "base.remove", &base).await?;
            println!(
                "{} forgotten; its folder {} is left as it is.",
                base.name,
                base.path.display()
            );
        }
    }
    Ok(())
}

/// What a base install without a server hd2sm can run here lacks.
const NO_SERVER: &str = if cfg!(windows) {
    "no HD2DS_SabreSquadron.exe, OpenHD2DS.exe or HD2DS.exe at its top level"
} else {
    "no OpenHD2DS at its top level (copy OpenHD2's server package into it, then add it or `hd2sm base rescan` it: \
     the Windows servers do not run here, and HD2DS_Port is the old name of OpenHD2's)"
};

/// One base install as text.
pub fn describe(base: &BaseInstall) -> String {
    let mut out = format!(
        "{}  {}\n  {} files, {:.1} MB{}, scanned {}\n",
        base.name,
        base.path.display(),
        base.files,
        base.bytes as f64 / 1024.0 / 1024.0,
        if base.protected { ", protected" } else { "" },
        crate::commands::local(base.scanned_at)
    );
    // An official build hd2sm has no profile for, or a server that speaks the management protocol
    // (OpenHD2's, perhaps under an official name).
    let unknown_build = |kind: ExeKind| {
        if kind.is_openhd2() {
            "the OpenHD2 server, managed over its management protocol"
        } else {
            "build not recognised (player IPs need an exe profile, unless it is the OpenHD2 server)"
        }
    };
    if base.exes.is_empty() {
        out.push_str(&format!("  {NO_SERVER}\n"));
    }
    for exe in &base.exes {
        out.push_str(&format!(
            "  {}: {}\n",
            exe.file,
            exe.build
                .as_deref()
                .map_or(unknown_build(exe.kind).to_owned(), |b| {
                    format!("build {b}")
                })
        ));
    }
    out
}

/// `inner` is `outer` or inside it (case-insensitive, as on Windows).
pub(crate) fn same_or_inside(inner: &Path, outer: &Path) -> bool {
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

/// A base install must be a folder that is not inside hd2sm's data folder or another base install.
async fn check_folder(settings: &Settings, store: &Store, folder: &Path) -> anyhow::Result<()> {
    if !folder.is_dir() {
        bail!("{} is not a folder", folder.display());
    }
    if same_or_inside(folder, &settings.data_dir) || same_or_inside(&settings.data_dir, folder) {
        bail!("a base install cannot be inside hd2sm's data folder or contain it");
    }
    for base in store.base_installs().await? {
        if same_or_inside(folder, &base.path) || same_or_inside(&base.path, folder) {
            bail!(
                "{} overlaps the base install {} ({})",
                folder.display(),
                base.name,
                base.path.display()
            );
        }
    }
    Ok(())
}

pub(crate) async fn scan(folder: &Path) -> anyhow::Result<files::Scan> {
    let root = folder.to_path_buf();
    println!("Reading {} …", root.display());
    let scan = tokio::task::spawn_blocking(move || {
        files::scan(&root, |count| {
            println!("  {count} files hashed");
        })
    })
    .await
    .context("the scan stopped")?
    .with_context(|| format!("cannot read {}", folder.display()))?;
    if !scan.skipped.is_empty() {
        bail!(
            "{} has links or special files hd2sm will not copy: {}",
            folder.display(),
            scan.skipped.join(", ")
        );
    }
    Ok(scan)
}

/// Protects (or unprotects) a base install: the read-only attribute on its files, and the entry denying
/// Everyone changes on its folder (`files::deny_changes`), which is what actually stops a server writing
/// through an instance's links. Returns how many files' attribute changed.
async fn protect(folder: &Path, list: &[FileEntry], protect: bool) -> anyhow::Result<usize> {
    let root = folder.to_path_buf();
    let list = list.to_vec();
    tokio::task::spawn_blocking(move || -> anyhow::Result<usize> {
        if protect {
            let changed = files::set_read_only(&root, &list, true)
                .with_context(|| format!("cannot set {} read-only", root.display()))?;
            if files::changes_denied(&root) != Some(true) {
                files::deny_changes(&root, true).with_context(|| {
                    format!(
                        "cannot deny changes to {} (its permissions)",
                        root.display()
                    )
                })?;
            }
            Ok(changed)
        } else {
            files::deny_changes(&root, false).with_context(|| {
                format!(
                    "cannot take the deny entry off {} (its permissions)",
                    root.display()
                )
            })?;
            files::set_read_only(&root, &list, false)
                .with_context(|| format!("cannot clear read-only in {}", root.display()))
        }
    })
    .await
    .context("stopped")?
}

/// The dedicated server exes at the top of the folder and the builds they are.
fn exes(settings: &Settings, list: &[FileEntry]) -> anyhow::Result<Vec<ExeFound>> {
    let profiles: ExeProfiles = crate::app::exe_profiles(settings)?;
    Ok(list
        .iter()
        .filter(|f| !f.path.contains('/'))
        .filter_map(|f| {
            let kind = exe_kind_of(&f.path)?;
            let build = parse_hex(&f.sha256)
                .and_then(|hash| profiles.identify(&hash).map(|p| p.name.clone()));
            Some(ExeFound {
                kind,
                file: f.path.clone(),
                sha256: f.sha256.clone(),
                build,
            })
        })
        .collect())
}

async fn audit(
    store: &Store,
    now: Timestamp,
    action: &str,
    base: &BaseInstall,
) -> anyhow::Result<()> {
    store
        .append_audit(
            NewAudit::new(now, Actor::Host, action)
                .from("cli")
                .on(format!("base:{}", base.name))
                .with(serde_json::json!({
                    "path": base.path,
                    "files": base.files,
                    "protected": base.protected,
                })),
        )
        .await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    #[test]
    fn folders_nest_without_regard_to_case() {
        let p = PathBuf::from;
        assert!(same_or_inside(&p("D:/HD2/Base/"), &p("d:\\hd2\\base")));
        assert!(same_or_inside(&p("D:/HD2/Base/maps"), &p("D:/HD2/Base")));
        assert!(!same_or_inside(&p("D:/HD2/BaseTwo"), &p("D:/HD2/Base")));
        assert!(!same_or_inside(&p("D:/HD2"), &p("D:/HD2/Base")));
    }
}
