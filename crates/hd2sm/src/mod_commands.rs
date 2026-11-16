//! `hd2sm mod …`: the mod library from the host's command line (`docs/02-plan.md` §8.3, Phase 4c).
//!
//! The same library as the admin site's uploads (`hd2sm_web::mods`), with one difference: versions added
//! here may contain programs and libraries. They are listed when added, in the version and in the audit
//! log, because such files run on the host once a server uses the mod.

use std::path::PathBuf;

use anyhow::bail;
use hd2sm_core::model::Actor;
use hd2sm_core::mods::{ClientPackage, ModInfo};
use hd2sm_store::{NewAudit, Store, StoreError};
use hd2sm_web::mods::{AddVersion, ClientChoice, Library, Source};
use jiff::Timestamp;

use crate::cli::ModCommand;
use crate::commands::local;
use crate::config::Settings;

fn client_choice(text: &str) -> anyhow::Result<ClientChoice> {
    Ok(match text {
        "none" => ClientChoice::None,
        "server" => ClientChoice::Server,
        url if url.starts_with("https://") => ClientChoice::Url(url.to_owned()),
        url if url.starts_with("http://") => bail!("links must use https://"),
        path => {
            let path = PathBuf::from(path);
            if !path.is_file() {
                bail!(
                    "--client: {} is not a file; give none, server, a .zip or an https:// link",
                    path.display()
                );
            }
            ClientChoice::Zip(path)
        }
    })
}

fn mib(bytes: u64) -> String {
    format!("{:.1} MB", bytes as f64 / 1024.0 / 1024.0)
}

pub async fn run(settings: &Settings, store: &Store, command: ModCommand) -> anyhow::Result<()> {
    let library = Library::new(settings.mods_dir.clone());
    let now = Timestamp::now();
    match command {
        ModCommand::Add {
            slug,
            version,
            source,
            client,
            name,
            description,
            author,
            homepage,
            notes,
        } => {
            let is_dta = source
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("dta"));
            let source = if source.is_dir() {
                Source::Folder(source)
            } else if source.is_file() && is_dta {
                let name = source
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                Source::Dta {
                    archive: source,
                    name,
                }
            } else if source.is_file() {
                Source::Zip(source)
            } else {
                bail!("{} is neither a folder nor a file", source.display());
            };
            let client = client_choice(&client)?;
            // Details given here are merged into the existing ones.
            let existing = match store.mod_by_slug(slug.clone()).await {
                Ok(record) => Some(record.info),
                Err(StoreError::NotFound(_)) => None,
                Err(error) => return Err(error.into()),
            };
            let changes =
                name.is_some() || description.is_some() || author.is_some() || homepage.is_some();
            let info = match (existing, changes) {
                (_, false) => None,
                (Some(old), true) => Some(ModInfo {
                    name: name.unwrap_or(old.name),
                    description: description.unwrap_or(old.description),
                    author: author.unwrap_or(old.author),
                    homepage: homepage.or(old.homepage),
                }),
                (None, true) if name.is_none() => {
                    bail!("{slug} is a new mod: give it a name with --name")
                }
                (None, true) => Some(ModInfo {
                    name: name.unwrap_or_default(),
                    description: description.unwrap_or_default(),
                    author: author.unwrap_or_default(),
                    homepage,
                }),
            };
            println!("Unpacking and checking {slug} {version} …");
            let (record, added) = library
                .add_version(
                    store,
                    AddVersion {
                        slug: slug.clone(),
                        version,
                        info,
                        notes,
                        source,
                        client,
                        allow_executables: true,
                        added_by: "host".into(),
                        uploads: false,
                    },
                    now,
                )
                .await?;
            store
                .append_audit(
                    NewAudit::new(now, Actor::Host, "mod.add")
                        .from("cli")
                        .on(format!("mod:{slug}"))
                        .with(serde_json::json!({
                            "version": added.version,
                            "files": added.files,
                            "bytes": added.bytes,
                            "client": added.client,
                            "executable": added.executable,
                        })),
                )
                .await?;
            println!(
                "{} {}: {} files, {}, in {}.",
                record.info.name,
                added.version,
                added.files,
                mib(added.bytes),
                library.version_dir(&record.slug, &added.version).display()
            );
            println!("Players need: {}.", added.client.label());
            if !added.executable.is_empty() {
                let mut shown = added.executable[..added.executable.len().min(10)].join(", ");
                if added.executable.len() > 10 {
                    shown.push_str(&format!(" … and {} more", added.executable.len() - 10));
                }
                println!(
                    "It contains {} file(s) that run code on this host once a server uses it: {shown}",
                    added.executable.len()
                );
            }
        }
        ModCommand::List => {
            let mods = store.mods().await?;
            if mods.is_empty() {
                println!(
                    "No mods yet (hd2sm mod add <slug> <version> <folder or zip> --client …)."
                );
            }
            for record in mods {
                let versions: Vec<String> = store
                    .mod_versions(record.id)
                    .await?
                    .into_iter()
                    .map(|v| v.version)
                    .collect();
                println!(
                    "{:<20} {:<32} {}",
                    record.slug,
                    record.info.name,
                    versions.join(", ")
                );
            }
        }
        ModCommand::Show { slug } => {
            let record = store.mod_by_slug(slug).await?;
            println!("{} ({})", record.info.name, record.slug);
            if !record.info.author.is_empty() {
                println!("  by {}", record.info.author);
            }
            if let Some(homepage) = &record.info.homepage {
                println!("  {homepage}");
            }
            if !record.info.description.is_empty() {
                println!("  {}", record.info.description.replace('\n', "\n  "));
            }
            for v in store.mod_versions(record.id).await? {
                println!(
                    "{}  {} files, {}, added {} by {}",
                    v.version,
                    v.files,
                    mib(v.bytes),
                    local(v.added_at),
                    v.added_by
                );
                let top: Vec<String> = v
                    .top_level
                    .iter()
                    .map(|(name, count)| format!("{name} ({count})"))
                    .collect();
                println!("    files: {}", top.join(", "));
                let client = match &v.client {
                    ClientPackage::Url { url } => format!("from {url}"),
                    other => other.label(),
                };
                println!("    players need: {client}");
                if !v.executable.is_empty() {
                    println!("    runs code: {}", v.executable.join(", "));
                }
                if !v.notes.is_empty() {
                    println!("    {}", v.notes);
                }
            }
        }
        ModCommand::Remove { slug, version } => {
            let (action, detail) = match version {
                Some(version) => {
                    let removed = library.remove_version(store, &slug, &version).await?;
                    println!("{slug} {} deleted with its files.", removed.version);
                    (
                        "mod.remove_version",
                        serde_json::json!({ "version": removed.version }),
                    )
                }
                None => {
                    let removed = library.remove_mod(store, &slug).await?;
                    println!(
                        "{} deleted with all its versions and files.",
                        removed.info.name
                    );
                    (
                        "mod.remove",
                        serde_json::json!({ "name": removed.info.name }),
                    )
                }
            };
            store
                .append_audit(
                    NewAudit::new(now, Actor::Host, action)
                        .from("cli")
                        .on(format!("mod:{slug}"))
                        .with(detail),
                )
                .await?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[tokio::test]
    async fn add_show_and_remove_at_the_host() {
        let dir = hd2sm_win::testing::scratch();
        let settings = Settings::load(&dir.path().join("hd2sm.toml")).unwrap();
        let store = crate::app::open_store(&settings).await.unwrap();
        let src = dir.path().join("cmp");
        fs::create_dir_all(src.join("maps")).unwrap();
        fs::write(src.join("maps").join("a.dta"), b"abc").unwrap();
        fs::write(src.join("d3d8.dll"), b"MZ library").unwrap();
        let add = |version: &str, client: &str, name: Option<&str>| ModCommand::Add {
            slug: "cmp".into(),
            version: version.into(),
            source: src.clone(),
            client: client.into(),
            name: name.map(str::to_owned),
            description: None,
            author: Some("Someone".into()),
            homepage: None,
            notes: String::new(),
        };
        let refused = run(&settings, &store, add("1.0", "server", None)).await;
        assert!(refused.unwrap_err().to_string().contains("give it a name"));
        run(
            &settings,
            &store,
            add("1.0", "server", Some("Combined Mod Pack")),
        )
        .await
        .unwrap();
        let record = store.mod_by_slug("cmp".into()).await.unwrap();
        let version = store.mod_version(record.id, "1.0".into()).await.unwrap();
        assert_eq!(
            version.executable,
            ["d3d8.dll"],
            "allowed at the host, and listed"
        );
        assert_eq!(version.added_by, "host");
        let folder = settings.mods_dir.join("cmp").join("1.0");
        assert!(
            folder.join("server.zip").is_file(),
            "written from the folder"
        );
        assert!(matches!(version.client, ClientPackage::Server { .. }));

        // A second version keeps the details not given again.
        run(
            &settings,
            &store,
            add("1.1", "https://example.org/cmp.zip", None),
        )
        .await
        .unwrap();
        assert_eq!(
            store.mod_by_slug("cmp".into()).await.unwrap().info.name,
            "Combined Mod Pack"
        );
        assert!(
            run(&settings, &store, add("1.2", "http://example.org/x", None))
                .await
                .is_err()
        );
        run(&settings, &store, ModCommand::Show { slug: "cmp".into() })
            .await
            .unwrap();
        run(
            &settings,
            &store,
            ModCommand::Remove {
                slug: "cmp".into(),
                version: Some("1.0".into()),
            },
        )
        .await
        .unwrap();
        assert!(!folder.exists());
        run(
            &settings,
            &store,
            ModCommand::Remove {
                slug: "cmp".into(),
                version: None,
            },
        )
        .await
        .unwrap();
        assert!(store.mods().await.unwrap().is_empty());
    }
}
