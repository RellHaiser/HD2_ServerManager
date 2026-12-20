//! `hd2sm instance …`: servers' own game folders, built from a base install and mods (`docs/02-plan.md`
//! §8.2, Phases 4b and 4d). The building itself is `hd2sm_web::instances`, shared with the admin site.
//!
//! - `build <server> [--base <name>] [--copy]` (server stopped): builds from the server's plan (`--base`
//!   chooses or changes the base install), then the server runs from `<instances>\<server>\game`.
//! - `mods <server> MOD@VERSION … | none [--base <name>]` sets the mods, in order.
//! - `show <server>`, `verify <server>`, `list`.
//!
//! Builds and plan changes are written to the audit log as done at the host.

use anyhow::{Context, bail};
use hd2sm_core::instance::placement_text;
use hd2sm_core::model::{Actor, DesiredState};
use hd2sm_store::{InstancePlan, NewAudit, ServerRecord, Store, StoreError};
use hd2sm_web::instances::{Builder, read_manifest};
use jiff::Timestamp;

use crate::cli::InstanceCommand;
use crate::commands::local;
use crate::config::Settings;

pub async fn run(
    settings: &Settings,
    store: &Store,
    command: InstanceCommand,
) -> anyhow::Result<()> {
    let builder = Builder::new(settings.instances_dir.clone(), settings.mods_dir.clone());
    match command {
        InstanceCommand::Build { server, base, copy } => {
            build(&builder, store, &server, base, copy).await
        }
        InstanceCommand::Mods { server, mods, base } => set_mods(store, &server, mods, base).await,
        InstanceCommand::Show { server } => show(store, &server).await,
        InstanceCommand::Verify { server } => verify(&builder, store, &server).await,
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

/// Sets the plan's base (keeping its mods unless given), creating the plan if needed.
async fn choose_base(
    store: &Store,
    server: &ServerRecord,
    base: &str,
    mods: Option<Vec<i64>>,
) -> anyhow::Result<InstancePlan> {
    let base = store.base_install(base.to_owned()).await?;
    let mods = match mods {
        Some(mods) => mods,
        None => store
            .instance_plan(server.id)
            .await?
            .map(|plan| plan.mods.iter().map(|m| m.version_id).collect())
            .unwrap_or_default(),
    };
    match store
        .set_instance_plan(server.id, base.id, mods, Timestamp::now())
        .await
    {
        Ok(plan) => Ok(plan),
        Err(StoreError::Invalid(message)) => bail!("{message}"),
        Err(error) => Err(error.into()),
    }
}

async fn audit(
    store: &Store,
    action: &str,
    slug: &str,
    detail: serde_json::Value,
) -> anyhow::Result<()> {
    store
        .append_audit(
            NewAudit::new(Timestamp::now(), Actor::Host, action)
                .from("cli")
                .on(format!("server:{slug}"))
                .with(detail),
        )
        .await?;
    Ok(())
}

/// "Vanilla + cmp 2.4.8 + fix 1".
pub fn describe_plan(plan: &InstancePlan) -> String {
    let mods: Vec<String> = plan
        .mods
        .iter()
        .map(|m| format!("{} {}", m.slug, m.version))
        .collect();
    if mods.is_empty() {
        format!("{}, no mods", plan.base_name)
    } else {
        format!("{} + {}", plan.base_name, mods.join(" + "))
    }
}

async fn build(
    builder: &Builder,
    store: &Store,
    slug: &str,
    base: Option<String>,
    copy: bool,
) -> anyhow::Result<()> {
    let server = store.server_by_slug(slug.to_owned()).await?;
    ensure_stopped(store, &server).await?;
    if let Some(base) = base {
        choose_base(store, &server, &base, None).await?;
    }
    if let Some(plan) = store.instance_plan(server.id).await? {
        println!(
            "Building {slug} from {} into {} …",
            describe_plan(&plan),
            builder.instance_dir(slug).display()
        );
    }
    let report = builder
        .build(store, &server, copy, |done, total| {
            println!("  {done} of {total} files");
        })
        .await
        .context("the build failed; the server's folder is as it was")?;
    for note in &report.notes {
        println!("Note: {note}.");
    }
    let record = &report.record;
    audit(
        store,
        "instance.build",
        slug,
        serde_json::json!({
            "base": record.base_name,
            "mods": record.mods.iter().map(|m| format!("{} {}", m.slug, m.version)).collect::<Vec<_>>(),
            "path": record.path,
            "files": record.files,
            "linked": record.linked,
            "symlinked": record.symlinked,
            "conflicts": record.conflicts,
            "previous_game_dir": report.previous_game_dir,
        }),
    )
    .await?;
    println!(
        "{slug}: built in {:.0} s: {} files, {}.",
        report.seconds,
        record.files,
        placement_text(record.files, record.linked, record.symlinked)
    );
    if !record.mods.is_empty() {
        println!(
            "The mods replace {} of the base; {} from more than one mod (the later one wins: hd2sm instance show {slug}).",
            hd2sm_web::instances::files_phrase(record.replaced_base, false),
            hd2sm_web::instances::files_phrase(record.conflicts, true)
        );
    }
    for warning in &report.map_warnings {
        println!("Warning: {warning}.");
    }
    let game = record.path.join(hd2sm_core::instance::INSTANCE_GAME_DIR);
    if !hd2sm_web::instances::same_or_inside(&report.previous_game_dir, &game) {
        println!(
            "{slug} now runs from {} (before: {}, left as it is).",
            game.display(),
            report.previous_game_dir.display()
        );
    }
    Ok(())
}

async fn set_mods(
    store: &Store,
    slug: &str,
    wanted: Vec<String>,
    base: Option<String>,
) -> anyhow::Result<()> {
    let server = store.server_by_slug(slug.to_owned()).await?;
    let mut versions = Vec::new();
    if !(wanted.len() == 1 && wanted[0] == "none") {
        for item in &wanted {
            let Some((mod_slug, version)) = item.split_once('@') else {
                bail!("{item}: give mods as MOD@VERSION (hd2sm mod list), or none");
            };
            let record = store.mod_by_slug(mod_slug.to_owned()).await?;
            versions.push(store.mod_version(record.id, version.to_owned()).await?.id);
        }
    }
    let plan = match base {
        Some(base) => choose_base(store, &server, &base, Some(versions)).await?,
        None => {
            let Some(plan) = store.instance_plan(server.id).await? else {
                bail!("{slug} has no base install chosen yet: add --base <name>");
            };
            choose_base(store, &server, &plan.base_name, Some(versions)).await?
        }
    };
    audit(
        store,
        "instance.plan",
        slug,
        serde_json::json!({ "plan": describe_plan(&plan) }),
    )
    .await?;
    println!("{slug} will be built from {}.", describe_plan(&plan));
    println!(
        "Stop it and run hd2sm instance build {slug} to apply this (or rebuild it on the Instance tab)."
    );
    Ok(())
}

async fn show(store: &Store, slug: &str) -> anyhow::Result<()> {
    let server = store.server_by_slug(slug.to_owned()).await?;
    let plan = store.instance_plan(server.id).await?;
    let built = store.instance(server.id).await?;
    match &plan {
        Some(plan) => println!("Plan:  {}", describe_plan(plan)),
        None => println!("Plan:  none yet (hd2sm instance build {slug} --base <name>)"),
    }
    let Some(built) = built else {
        println!(
            "Built: not yet; {slug} runs from {}",
            server.settings.game_dir.display()
        );
        return Ok(());
    };
    let mods: Vec<String> = built
        .mods
        .iter()
        .map(|m| format!("{} {}", m.slug, m.version))
        .collect();
    println!(
        "Built: {}{} on {}: {} files, {}, in {}",
        built.base_name,
        if mods.is_empty() {
            String::new()
        } else {
            format!(" + {}", mods.join(" + "))
        },
        local(built.built_at),
        built.files,
        placement_text(built.files, built.linked, built.symlinked),
        built.path.display()
    );
    if plan.as_ref().is_some_and(|plan| !built.matches(plan)) {
        println!("The plan changed since: rebuild to apply it.");
    }
    if let Ok(manifest) = read_manifest(&built.path) {
        if !manifest.mods.is_empty() {
            println!("The mods replace {} base files.", manifest.replaced_base);
        }
        for conflict in manifest.conflicts.iter().take(100) {
            let overridden: Vec<String> = conflict
                .overridden
                .iter()
                .map(ToString::to_string)
                .collect();
            println!(
                "  {}: {} (over {})",
                conflict.path,
                conflict.winner,
                overridden.join(", ")
            );
        }
        if manifest.conflicts.len() > 100 {
            println!("  … and {} more", manifest.conflicts.len() - 100);
        }
    }
    Ok(())
}

async fn verify(builder: &Builder, store: &Store, slug: &str) -> anyhow::Result<()> {
    let server = store.server_by_slug(slug.to_owned()).await?;
    println!("Reading every file of {slug}'s instance …");
    let (manifest, drift) = builder.verify(store, &server).await?;
    if drift.is_empty() {
        println!(
            "{slug}: all {} files match the manifest (built from {} on {}).",
            manifest.files.len(),
            manifest.base.name,
            local(manifest.built_at)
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
        "{slug}: {} missing, {} changed, {} added. hd2sm instance build {slug} rebuilds it.",
        drift.missing.len(),
        drift.changed.len(),
        drift.added.len()
    );
    Ok(())
}

async fn list(store: &Store) -> anyhow::Result<()> {
    let servers = store.servers().await?;
    let instances = store.instances().await?;
    println!(
        "{:<16} {:<44} {:>7} {:>7}  {:<19} STATE",
        "SERVER", "BUILT FROM", "FILES", "LINKED", "BUILT"
    );
    for server in servers {
        let plan = store.instance_plan(server.id).await?;
        let built = instances.iter().find(|i| i.server == server.id);
        let (from, files, linked, when) = match built {
            Some(i) => {
                let mods: Vec<String> = i
                    .mods
                    .iter()
                    .map(|m| format!("{} {}", m.slug, m.version))
                    .collect();
                let from = if mods.is_empty() {
                    i.base_name.clone()
                } else {
                    format!("{} + {}", i.base_name, mods.join(" + "))
                };
                (
                    from,
                    i.files.to_string(),
                    // Hard and symbolic links.
                    (i.linked + i.symlinked).to_string(),
                    local(i.built_at),
                )
            }
            None => (
                "-".to_owned(),
                "-".to_owned(),
                "-".to_owned(),
                "-".to_owned(),
            ),
        };
        let state = match (&plan, built) {
            (None, None) => "no instance",
            (Some(_), None) => "planned, not built",
            (Some(plan), Some(i)) if !i.matches(plan) => "rebuild needed",
            _ => "up to date",
        };
        println!(
            "{:<16} {:<44} {:>7} {:>7}  {:<19} {state}",
            server.settings.slug, from, files, linked, when
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::sync::Arc;

    use hd2sm_core::secrets::PlainSealer;

    use hd2sm_core::console::{MapName, SessionName};
    use hd2sm_core::model::{GamePort, Profile, Style};
    use hd2sm_store::NewServer;
    use hd2sm_win::{files, instances};

    use super::*;
    use crate::cli::{BaseCommand, ModCommand};

    #[tokio::test]
    async fn build_with_mods_verify_rebuild_and_refusals() {
        let dir = hd2sm_win::testing::scratch();
        let base = dir.path().join("base");
        fs::create_dir_all(base.join("maps")).unwrap();
        fs::write(
            base.join(hd2sm_core::model::ExeKind::SabreSquadron.exe_file_name()),
            b"MZ fake",
        )
        .unwrap();
        fs::write(base.join("maps").join("Alps3.dta"), b"abc").unwrap();
        fs::write(
            base.join("mpmaplist.txt"),
            "<GAMESTYLE type=\"hd2multiplayer\"><MAP name=\"Alps3\"></MAP></GAMESTYLE>".as_bytes(),
        )
        .unwrap();
        fs::write(base.join("log.txt"), b"a log").unwrap();
        let settings = Settings::load(&dir.path().join("hd2sm.toml")).unwrap();
        let store = crate::app::open_store_with(&settings, Arc::new(PlainSealer))
            .await
            .unwrap();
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
        let profile = Profile::new(
            "Main",
            SessionName::new("Alpha").unwrap(),
            Style::Objectives,
            vec![
                MapName::new("Alps3").unwrap(),
                MapName::new("Brest").unwrap(),
            ],
        );
        store.create_profile(alpha.id, profile).await.unwrap();
        let builder = Builder::new(settings.instances_dir.clone(), settings.mods_dir.clone());
        let fresh = || async { store.server(alpha.id).await.unwrap() };

        let error = build(&builder, &store, "alpha", None, false)
            .await
            .unwrap_err();
        assert!(format!("{error:#}").contains("--base"), "{error:#}");
        build(&builder, &store, "alpha", Some("vanilla".into()), false)
            .await
            .unwrap();
        let game = settings.instances_dir.join("alpha").join("game");
        let instance = store.instance(alpha.id).await.unwrap().unwrap();
        assert_eq!(
            (instance.files, instance.linked),
            (3, 3),
            "log.txt is not taken"
        );
        assert!(
            builder
                .verify(&store, &fresh().await)
                .await
                .unwrap()
                .1
                .is_empty()
        );

        // A mod that adds a map and replaces the map list.
        let cmp = dir.path().join("cmp");
        fs::create_dir_all(cmp.join("maps")).unwrap();
        fs::write(cmp.join("maps").join("Brest.dta"), b"brest").unwrap();
        fs::write(cmp.join("mpmaplist.txt"), "<GAMESTYLE type=\"hd2multiplayer\"><MAP name=\"Alps3\"></MAP><MAP name=\"Brest\"></MAP></GAMESTYLE>".as_bytes()).unwrap();
        crate::mod_commands::run(
            &settings,
            &store,
            ModCommand::Add {
                slug: "cmp".into(),
                version: "1".into(),
                source: cmp.clone(),
                client: "server".into(),
                name: Some("CMP".into()),
                description: None,
                author: None,
                homepage: None,
                notes: String::new(),
            },
        )
        .await
        .unwrap();
        assert!(
            set_mods(&store, "alpha", vec!["cmp".into()], None)
                .await
                .is_err(),
            "MOD@VERSION"
        );
        set_mods(&store, "alpha", vec!["cmp@1".into()], None)
            .await
            .unwrap();
        let plan = store.instance_plan(alpha.id).await.unwrap().unwrap();
        assert!(
            !store
                .instance(alpha.id)
                .await
                .unwrap()
                .unwrap()
                .matches(&plan),
            "rebuild needed"
        );
        let report = builder
            .build(&store, &fresh().await, false, |_, _| {})
            .await
            .unwrap();
        assert_eq!(report.record.files, 4);
        assert_eq!(report.record.replaced_base, 1);
        assert!(
            report.map_warnings.is_empty(),
            "Brest is listed now: {:?}",
            report.map_warnings
        );
        assert_eq!(
            fs::read(game.join("mpmaplist.txt")).unwrap(),
            "<GAMESTYLE type=\"hd2multiplayer\"><MAP name=\"Alps3\"></MAP><MAP name=\"Brest\"></MAP></GAMESTYLE>".as_bytes()
        );
        let mod_file = settings
            .mods_dir
            .join("cmp")
            .join("1")
            .join("files")
            .join("maps")
            .join("Brest.dta");
        assert_eq!(
            instances::link_count(&mod_file).unwrap(),
            2,
            "mod files are linked too"
        );
        assert_eq!(
            fs::read(base.join("mpmaplist.txt")).unwrap(),
            "<GAMESTYLE type=\"hd2multiplayer\"><MAP name=\"Alps3\"></MAP></GAMESTYLE>".as_bytes(),
            "the base keeps its own map list"
        );
        show(&store, "alpha").await.unwrap();
        list(&store).await.unwrap();

        // In use: the mod cannot go, and nothing of it is deleted.
        let removed = crate::mod_commands::run(
            &settings,
            &store,
            ModCommand::Remove {
                slug: "cmp".into(),
                version: None,
            },
        )
        .await
        .unwrap_err();
        assert!(removed.to_string().contains("alpha"), "{removed:#}");
        assert!(mod_file.exists(), "nothing deleted");

        // Back to vanilla: the map list comes back, and Brest is missing from it again.
        set_mods(&store, "alpha", vec!["none".into()], None)
            .await
            .unwrap();
        let report = builder
            .build(&store, &fresh().await, false, |_, _| {})
            .await
            .unwrap();
        assert_eq!(report.record.files, 3);
        assert_eq!(
            fs::read(game.join("mpmaplist.txt")).unwrap(),
            "<GAMESTYLE type=\"hd2multiplayer\"><MAP name=\"Alps3\"></MAP></GAMESTYLE>".as_bytes()
        );
        assert!(!game.join("maps").join("Brest.dta").exists());
        assert_eq!(
            report.map_warnings,
            ["profile Main: Brest not in mpmaplist.txt"]
        );
        assert_eq!(
            instances::link_count(&mod_file).unwrap(),
            1,
            "its link went"
        );

        store
            .set_desired(alpha.id, DesiredState::Running)
            .await
            .unwrap();
        assert!(
            build(&builder, &store, "alpha", None, true)
                .await
                .unwrap_err()
                .to_string()
                .contains("stop it first")
        );

        instances::remove_tree(&settings.instances_dir).unwrap();
        let manifest = store.base_files(1).await.unwrap();
        files::deny_changes(&base, false).unwrap();
        files::set_read_only(&base, &manifest, false).unwrap();
        let _ = instances::remove_tree(&settings.mods_dir);
    }
}
