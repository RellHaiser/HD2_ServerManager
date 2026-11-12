//! `hd2sm instance …`: servers' own game folders, built from base installs (`docs/02-plan.md` §8.2,
//! Phase 4b).
//!
//! - `build <server> [--base <name>] [--copy]` (server stopped): fills `<instances>\<server>\game.new`
//!   with hard links to the base's files (copies across volumes or with `--copy`), checks every file
//!   against the base's manifest, swaps it in for `game` (the old folder is kept as `game.old` until the
//!   new one is in place), writes `instance.json`, and moves the server to the instance's game folder.
//! - `verify <server>` re-reads the instance's files and compares them with `instance.json`.
//! - `list` shows each server's instance.
//!
//! Builds are written to the audit log as done at the host.

use std::fs;
use std::io;
use std::path::Path;
use std::time::Instant;

use anyhow::{Context, bail};
use hd2sm_core::instance::{
    BaseInstall, Drift, FileSource, INSTANCE_GAME_DIR, InstanceFile, MANIFEST_FILE,
    MANIFEST_FORMAT, Manifest, ManifestBase, total_bytes,
};
use hd2sm_core::model::{Actor, DesiredState};
use hd2sm_store::{NewAudit, NewInstance, ServerRecord, Store};
use hd2sm_win::instances::{self, Placement};
use jiff::Timestamp;

use crate::base_commands::{same_or_inside, scan};
use crate::cli::InstanceCommand;
use crate::config::Settings;

pub async fn run(
    settings: &Settings,
    store: &Store,
    command: InstanceCommand,
) -> anyhow::Result<()> {
    match command {
        InstanceCommand::Build { server, base, copy } => {
            build(settings, store, &server, base, copy).await
        }
        InstanceCommand::Verify { server } => verify(store, &server).await,
        InstanceCommand::List => list(store).await,
    }
}

/// Builds happen only while the server is stopped and no process of it is recorded.
async fn ensure_stopped(store: &Store, server: &ServerRecord) -> anyhow::Result<()> {
    let slug = &server.settings.slug;
    if server.settings.desired != DesiredState::Stopped {
        bail!(
            "stop it first: hd2sm server stop {slug} (an instance is built while its server is stopped)"
        );
    }
    if let Some(process) = store.process(server.id).await? {
        bail!(
            "{slug}'s server process (pid {}) is still recorded as running; wait until hd2sm run has stopped it",
            process.pid
        );
    }
    Ok(())
}

/// Links when the base and the instances folder share a volume that can link.
fn placement(base: &BaseInstall, root: &Path, copy: bool) -> anyhow::Result<Placement> {
    if copy {
        return Ok(Placement::Copy);
    }
    let from = instances::volume(&base.path)
        .with_context(|| format!("cannot read the volume of {}", base.path.display()))?;
    let to = instances::volume(root)
        .with_context(|| format!("cannot read the volume of {}", root.display()))?;
    if from.id != to.id {
        println!(
            "{} and {} are on different volumes: copying every file (set paths.instances in hd2sm.toml to a folder on the base's volume to link instead).",
            base.path.display(),
            root.display()
        );
        Ok(Placement::Copy)
    } else if !from.hard_links {
        println!(
            "The volume of {} cannot hard-link ({}): copying every file.",
            base.path.display(),
            from.file_system.as_deref().unwrap_or("unknown file system")
        );
        Ok(Placement::Copy)
    } else {
        Ok(Placement::Link)
    }
}

fn write_manifest(dir: &Path, manifest: &Manifest) -> io::Result<()> {
    let temporary = dir.join(format!("{MANIFEST_FILE}.tmp"));
    fs::write(&temporary, serde_json::to_vec_pretty(manifest)?)?;
    fs::rename(&temporary, dir.join(MANIFEST_FILE))
}

async fn build(
    settings: &Settings,
    store: &Store,
    slug: &str,
    base_name: Option<String>,
    copy: bool,
) -> anyhow::Result<()> {
    let server = store.server_by_slug(slug.to_owned()).await?;
    ensure_stopped(store, &server).await?;
    let base = match (base_name, store.instance(server.id).await?) {
        (Some(name), _) => store.base_install(name).await?,
        (None, Some(instance)) => store.base_install(instance.base_name).await?,
        (None, None) => bail!(
            "{slug} has no instance yet: name the base install to build from with --base (hd2sm base list)"
        ),
    };
    let exe = server.settings.exe;
    if !base.exes.iter().any(|found| found.kind == exe) {
        bail!(
            "{} has no {}, which {slug} runs",
            base.name,
            exe.exe_file_name()
        );
    }
    let root = std::path::absolute(&settings.instances_dir)?;
    for other in store.base_installs().await? {
        if same_or_inside(&root, &other.path) || same_or_inside(&other.path, &root) {
            bail!(
                "the instances folder {} overlaps the base install {} ({}); set paths.instances in hd2sm.toml",
                root.display(),
                other.name,
                other.path.display()
            );
        }
    }
    fs::create_dir_all(&root).with_context(|| format!("cannot create {}", root.display()))?;
    let placement = placement(&base, &root, copy)?;
    let dir = root.join(&server.settings.slug);
    let files = store.base_files(base.id).await?;
    println!(
        "Building {slug} from {} ({} files, {:.1} MB) into {} …",
        base.name,
        files.len(),
        total_bytes(&files) as f64 / 1024.0 / 1024.0,
        dir.display()
    );
    let started = Instant::now();
    let placed = {
        let (base_root, dir) = (base.path.clone(), dir.clone());
        tokio::task::spawn_blocking(move || {
            instances::build(&base_root, &files, &dir, placement, |done, total| {
                println!("  {done} of {total} files");
            })
        })
        .await
        .context("the build stopped")?
    };
    let placed = match placed {
        Ok(placed) => placed,
        Err(error @ instances::BuildError::BaseChanged(_)) => bail!(
            "{error}. Nothing changed. Check it with hd2sm base verify {0}; hd2sm base rescan {0} records it as it is now.",
            base.name
        ),
        Err(error) => return Err(error).context("the build failed; nothing changed"),
    };
    let now = Timestamp::now();
    let manifest = Manifest {
        format: MANIFEST_FORMAT,
        server: server.settings.slug.clone(),
        base: ManifestBase {
            id: base.id,
            name: base.name.clone(),
            path: base.path.clone(),
            scanned_at: base.scanned_at,
        },
        built_at: now,
        files: placed
            .into_iter()
            .map(|p| InstanceFile {
                file: p.file,
                source: FileSource::Base,
                linked: p.linked,
            })
            .collect(),
    };
    {
        let (target, manifest) = (dir.clone(), manifest.clone());
        tokio::task::spawn_blocking(move || -> io::Result<()> {
            instances::swap(&target)?;
            write_manifest(&target, &manifest)?;
            instances::finish(&target)
        })
        .await
        .context("stopped")?
        .with_context(|| {
            format!(
                "cannot put the new game folder in place in {}; the server's folder is as it was.                  Something has a file or the folder open: try again in a minute (a program started                  from the folder, such as DirectPlay's dpnsvr.exe, keeps it open while it runs)",
                dir.display()
            )
        })?;
    }
    let game_dir = dir.join(INSTANCE_GAME_DIR);
    let linked = manifest.linked() as u64;
    let entries = manifest.entries();
    let record = store
        .save_instance(
            server.id,
            NewInstance {
                base_id: base.id,
                path: dir.clone(),
                game_dir: game_dir.clone(),
                files: entries.len() as u64,
                bytes: total_bytes(&entries),
                linked,
            },
            now,
        )
        .await?;
    store
        .append_audit(
            NewAudit::new(now, Actor::Host, "instance.build")
                .from("cli")
                .on(format!("server:{slug}"))
                .with(serde_json::json!({
                    "base": base.name,
                    "path": dir,
                    "files": record.files,
                    "linked": record.linked,
                    "previous_game_dir": server.settings.game_dir,
                })),
        )
        .await?;
    println!(
        "{slug}: built from {} in {:.0} s: {} files, {} hard links, {} copies.",
        base.name,
        started.elapsed().as_secs_f64(),
        record.files,
        record.linked,
        record.files - record.linked
    );
    if !same_or_inside(&server.settings.game_dir, &game_dir) {
        println!(
            "{slug} now runs from {} (before: {}, left as it is).",
            game_dir.display(),
            server.settings.game_dir.display()
        );
    }
    Ok(())
}

/// The instance's manifest and how its game folder differs from it.
async fn check(store: &Store, slug: &str) -> anyhow::Result<(Manifest, Drift)> {
    let server = store.server_by_slug(slug.to_owned()).await?;
    let Some(instance) = store.instance(server.id).await? else {
        bail!("{slug} has no instance (hd2sm instance build {slug} --base <name>)");
    };
    let path = instance.path.join(MANIFEST_FILE);
    let manifest: Manifest = serde_json::from_slice(
        &fs::read(&path).with_context(|| format!("cannot read {}", path.display()))?,
    )
    .with_context(|| format!("{} is not a valid manifest", path.display()))?;
    let found = scan(&instance.path.join(INSTANCE_GAME_DIR)).await?;
    let drift = manifest.drift(&found.files);
    Ok((manifest, drift))
}

async fn verify(store: &Store, slug: &str) -> anyhow::Result<()> {
    let (manifest, drift) = check(store, slug).await?;
    if drift.is_empty() {
        println!(
            "{slug}: all {} files match the manifest (built from {} on {}).",
            manifest.files.len(),
            manifest.base.name,
            crate::commands::local(manifest.built_at)
        );
        return Ok(());
    }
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
        "{slug}: {} missing, {} changed, {} added. hd2sm instance build {slug} rebuilds it from {}.",
        drift.missing.len(),
        drift.changed.len(),
        drift.added.len(),
        manifest.base.name
    );
    Ok(())
}

async fn list(store: &Store) -> anyhow::Result<()> {
    let instances = store.instances().await?;
    if instances.is_empty() {
        println!("No instances yet (hd2sm instance build <server> --base <name>).");
        return Ok(());
    }
    let servers = store.servers().await?;
    println!(
        "{:<16} {:<20} {:>7} {:>7}  {:<19} FOLDER",
        "SERVER", "BASE", "FILES", "LINKED", "BUILT"
    );
    for instance in instances {
        let slug = servers
            .iter()
            .find(|s| s.id == instance.server)
            .map_or("?", |s| s.settings.slug.as_str());
        println!(
            "{:<16} {:<20} {:>7} {:>7}  {:<19} {}",
            slug,
            instance.base_name,
            instance.files,
            instance.linked,
            crate::commands::local(instance.built_at),
            instance.path.display()
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use hd2sm_core::model::GamePort;
    use hd2sm_store::NewServer;
    use hd2sm_win::files;

    use super::*;
    use crate::cli::BaseCommand;

    #[tokio::test]
    async fn build_verify_rebuild_and_refusals() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("base");
        fs::create_dir_all(base.join("maps")).unwrap();
        fs::write(base.join("HD2DS_SabreSquadron.exe"), b"MZ fake").unwrap();
        fs::write(base.join("maps").join("Alps3.dta"), b"abc").unwrap();
        fs::write(base.join("log.txt"), b"a log").unwrap();
        let settings = Settings::load(&dir.path().join("hd2sm.toml")).unwrap();
        let store = crate::app::open_store(&settings).await.unwrap();
        crate::base_commands::run(
            &settings,
            &store,
            BaseCommand::Add {
                name: "vanilla".into(),
                folder: base.clone(),
                no_protect: false,
            },
        )
        .await
        .unwrap();
        let alpha = store
            .create_server(NewServer::new(
                "alpha",
                "Alpha",
                GamePort::new(11001).unwrap(),
                base.clone(),
            ))
            .await
            .unwrap();

        assert!(
            build(&settings, &store, "alpha", None, false)
                .await
                .unwrap_err()
                .to_string()
                .contains("--base")
        );
        build(&settings, &store, "alpha", Some("vanilla".into()), false)
            .await
            .unwrap();
        let game = settings.instances_dir.join("alpha").join("game");
        assert_eq!(
            std::path::absolute(&store.server(alpha.id).await.unwrap().settings.game_dir).unwrap(),
            std::path::absolute(&game).unwrap()
        );
        let instance = store.instance(alpha.id).await.unwrap().unwrap();
        assert_eq!(
            (instance.files, instance.linked),
            (2, 2),
            "log.txt is not taken"
        );
        assert!(!game.join("log.txt").exists());
        let (manifest, drift) = check(&store, "alpha").await.unwrap();
        assert_eq!(
            (manifest.base.name.as_str(), manifest.linked()),
            ("vanilla", 2)
        );
        assert!(drift.is_empty());

        // The server writes its files; something else adds one: only that one counts.
        fs::write(game.join("log.txt"), b"server log").unwrap();
        fs::write(game.join("maps").join("Extra.dta"), b"x").unwrap();
        let (_, drift) = check(&store, "alpha").await.unwrap();
        assert_eq!(drift.added, ["maps/Extra.dta"]);

        // A rebuild (same base by default) puts the folder back as the base has it.
        build(&settings, &store, "alpha", None, false)
            .await
            .unwrap();
        assert!(!game.join("maps").join("Extra.dta").exists());
        assert!(check(&store, "alpha").await.unwrap().1.is_empty());
        assert_eq!(
            instances::link_count(&base.join("HD2DS_SabreSquadron.exe")).unwrap(),
            2,
            "the old instance's links are gone"
        );

        let remove = crate::base_commands::run(
            &settings,
            &store,
            BaseCommand::Remove {
                name: "vanilla".into(),
                unprotect: true,
            },
        )
        .await
        .unwrap_err();
        assert!(remove.to_string().contains("instance"), "{remove:#}");
        assert!(
            fs::metadata(base.join("maps").join("Alps3.dta"))
                .unwrap()
                .permissions()
                .readonly(),
            "a refused remove leaves the protection on"
        );
        store
            .set_desired(alpha.id, DesiredState::Running)
            .await
            .unwrap();
        assert!(
            build(&settings, &store, "alpha", None, true)
                .await
                .unwrap_err()
                .to_string()
                .contains("stop it first")
        );

        instances::remove_tree(&settings.instances_dir).unwrap();
        let manifest = store.base_files(1).await.unwrap();
        files::set_read_only(&base, &manifest, false).unwrap();
    }
}
