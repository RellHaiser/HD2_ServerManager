//! The CLI commands. Store commands work whether or not `hd2sm run` is running: the daemon picks up
//! server and profile changes within seconds and ban changes within 30 seconds.

use std::collections::HashMap;
use std::path::PathBuf;

use anyhow::{Context, anyhow, bail};
use hd2sm_core::bans::{Ban, BanScope, BanStatus, Combine, NameMode};
use hd2sm_core::console::{MapName, SessionName};
use hd2sm_core::model::{Actor, BanId, DesiredState, ExeKind, GamePort, Profile, ServerId, Style};
use hd2sm_core::rules::{Severity, check_profile};
use hd2sm_store::{BanQuery, EventQuery, NewServer, Store};
use hd2sm_web::ban_request::BanRequest;
use jiff::Timestamp;
use jiff::tz::TimeZone;

use crate::app;
use crate::cli::{BackupCommand, BanCommand, Command, ExeArg, ProfileCommand, ServerCommand};
use crate::config::Settings;

pub async fn dispatch(settings: Settings, command: Command) -> anyhow::Result<()> {
    match command {
        Command::Run => crate::run::run(settings).await,
        Command::Server(command) => {
            server(&settings, &app::open_store(&settings).await?, command).await
        }
        Command::Profile(ProfileCommand::Template) => {
            print!("{}", profile_template()?);
            Ok(())
        }
        Command::Profile(command) => profile(&app::open_store(&settings).await?, command).await,
        Command::Ban(command) => ban(&app::open_store(&settings).await?, command).await,
        Command::Events { server, limit } => {
            events(&app::open_store(&settings).await?, server, limit).await
        }
        Command::Backup {
            command: Some(BackupCommand::List),
            ..
        } => backup_list(&settings),
        Command::Backup { command: None, out } => backup(&settings, out).await,
        Command::Restore { file, with_config } => restore(&settings, &file, with_config).await,
        Command::Stop => crate::stop::stop(&settings).await,
        Command::Doctor => crate::doctor::print(settings).await,
        Command::Setup { apply } => crate::setup::run(settings, apply).await,
        Command::Autostart(command) => crate::autostart::run(&settings, command).await,
        Command::User(command) => {
            crate::user_commands::run(&app::open_store(&settings).await?, command).await
        }
        Command::Import(command) => {
            crate::import::run(&app::open_store(&settings).await?, command).await
        }
        Command::Base(command) => {
            let store = app::open_store(&settings).await?;
            crate::base_commands::run(&settings, &store, command).await
        }
        Command::Instance(command) => {
            let store = app::open_store(&settings).await?;
            crate::instance_commands::run(&settings, &store, command).await
        }
        Command::Mod(command) => {
            let store = app::open_store(&settings).await?;
            crate::mod_commands::run(&settings, &store, command).await
        }
    }
}

fn desired_text(desired: DesiredState) -> &'static str {
    match desired {
        DesiredState::Running => "running",
        DesiredState::Stopped => "stopped",
    }
}

fn exe_kind(exe: ExeArg) -> ExeKind {
    match exe {
        ExeArg::Sabre => ExeKind::SabreSquadron,
        #[cfg(windows)]
        ExeArg::Openhd2 => ExeKind::OpenHd2,
        #[cfg(windows)]
        ExeArg::Hd2 => ExeKind::Hd2,
    }
}

async fn server(settings: &Settings, store: &Store, command: ServerCommand) -> anyhow::Result<()> {
    match command {
        ServerCommand::Add {
            slug,
            name,
            port,
            base: Some(base),
            exe,
            ..
        } => {
            let builder = hd2sm_web::instances::Builder::new(
                settings.instances_dir.clone(),
                settings.mods_dir.clone(),
            );
            let request = hd2sm_web::lifecycle::ServerRequest {
                slug: slug.clone(),
                name,
                port,
                base,
                exe: exe.map(exe_kind),
            };
            let (record, notes) =
                hd2sm_web::lifecycle::create_server(store, &builder, request, Timestamp::now())
                    .await?;
            for note in notes {
                println!("note: {note}");
            }
            println!(
                "added {slug} (id {}), stopped; building its instance…",
                record.id.0
            );
            let report = builder
                .build(store, &record, false, |_, _| {})
                .await
                .map_err(|e| {
                    anyhow!("{e} (the server is added: build it with hd2sm instance build {slug})")
                })?;
            println!(
                "built {} files in {:.0} s. Next: hd2sm server start {slug}",
                report.record.files, report.seconds
            );
        }
        ServerCommand::Add {
            slug,
            name,
            port,
            game_dir,
            exe,
            ..
        } => {
            let port = GamePort::new(port).map_err(|e| anyhow!("{e}"))?;
            let game_dir = game_dir.ok_or_else(|| anyhow!("give --base or --game-dir"))?;
            let mut new = NewServer::new(&slug, &name, port, game_dir);
            new.exe = exe.map_or_else(ExeKind::default, exe_kind);
            let record = store.create_server(new).await?;
            println!(
                "added {slug} (id {}), stopped. Next: hd2sm profile set {slug} <file.toml>, then \
                 hd2sm server start {slug}",
                record.id.0
            );
        }
        ServerCommand::List => {
            println!(
                "{:<16} {:<28} {:>11}  {:<8} PROFILE",
                "SERVER", "NAME", "PORTS", "WANTED"
            );
            for record in store.servers().await? {
                let profile = match record.active_profile {
                    Some(id) => store.profile(id).await.map(|p| p.profile.name)?,
                    None => "(none)".to_owned(),
                };
                let s = &record.settings;
                println!(
                    "{:<16} {:<28} {:>5}-{:<5}  {:<8} {profile}",
                    s.slug,
                    s.name,
                    s.port.get(),
                    s.port.query_port(),
                    desired_text(s.desired)
                );
            }
        }
        ServerCommand::Start { slug } => {
            let id = store.server_by_slug(slug.clone()).await?.id;
            store.set_desired(id, DesiredState::Running).await?;
            println!("{slug} set to run; a running hd2sm starts it within seconds");
        }
        ServerCommand::Stop { slug } => {
            let id = store.server_by_slug(slug.clone()).await?.id;
            store.set_desired(id, DesiredState::Stopped).await?;
            println!("{slug} set to stop; a running hd2sm stops it within seconds");
        }
        ServerCommand::Remove { slug } => {
            let record = store.server_by_slug(slug.clone()).await?;
            if record.settings.desired != DesiredState::Stopped {
                bail!("stop it first: hd2sm server stop {slug}");
            }
            let builder = hd2sm_web::instances::Builder::new(
                settings.instances_dir.clone(),
                settings.mods_dir.clone(),
            );
            let folder =
                hd2sm_web::lifecycle::delete_server(store, Some(&builder), &record).await?;
            println!("removed {slug} with its profiles, events and server bans");
            if let Some(folder) = folder {
                println!("deleted its instance folder {}", folder.display());
            }
        }
    }
    Ok(())
}

fn profile_template() -> anyhow::Result<String> {
    let profile = Profile::new(
        "Main",
        SessionName::new("My HD2 server").map_err(|e| anyhow!("{e}"))?,
        Style::Objectives,
        vec![MapName::new("Alps3").map_err(|e| anyhow!("{e}"))?],
    );
    let body = toml::to_string_pretty(&profile)?;
    Ok(format!(
        "# hd2sm profile. Edit, then: hd2sm profile set <server> <this file>\n\
         # Optional: password = \"...\" and admin_pass = \"...\" (stored sealed).\n\
         # style: deathmatch, occupation, objectives or cooperative; domain: local or internet;\n\
         # coop_difficulty: easy, normal, hard or very_hard; voice_chat: none, vr12, sc03, sc06,\n\
         # true_speech, gsm, adpcm or pcm. Map names come from the server's mpmaplist.txt.\n\n{body}"
    ))
}

async fn profile(store: &Store, command: ProfileCommand) -> anyhow::Result<()> {
    match command {
        ProfileCommand::Template => unreachable!("handled without a store"),
        ProfileCommand::Set {
            slug,
            file,
            activate,
        } => {
            let text = std::fs::read_to_string(&file)
                .with_context(|| format!("cannot read {}", file.display()))?;
            let profile: Profile =
                toml::from_str(&text).with_context(|| format!("invalid {}", file.display()))?;
            let issues = check_profile(&profile);
            for issue in &issues {
                let label = match issue.severity {
                    Severity::Error => "error",
                    Severity::Warning => "warning",
                };
                println!("{label}: {:?}: {}", issue.field, issue.message);
            }
            if issues.iter().any(|i| i.severity == Severity::Error) {
                bail!("the profile was not saved");
            }
            let server = store.server_by_slug(slug.clone()).await?;
            let existing = store
                .profiles(server.id)
                .await?
                .into_iter()
                .find(|p| p.profile.name == profile.name);
            let name = profile.name.clone();
            let record = match existing {
                Some(existing) => store.update_profile(existing.id, profile).await?,
                None => store.create_profile(server.id, profile).await?,
            };
            let activated = activate || server.active_profile.is_none();
            if activated {
                store.set_active_profile(server.id, record.id).await?;
            }
            println!(
                "saved profile {name:?} for {slug}{}",
                if activated { " (active)" } else { "" }
            );
        }
        ProfileCommand::List { slug } => {
            let server = store.server_by_slug(slug).await?;
            for record in store.profiles(server.id).await? {
                let marker = if Some(record.id) == server.active_profile {
                    "*"
                } else {
                    " "
                };
                let p = &record.profile;
                println!(
                    "{marker} {:<24} {:?}, {} map(s), {} players",
                    p.name,
                    p.style,
                    p.rotation.len(),
                    p.max_clients
                );
            }
        }
        ProfileCommand::Activate { slug, name } => {
            let server = store.server_by_slug(slug.clone()).await?;
            let record = store
                .profiles(server.id)
                .await?
                .into_iter()
                .find(|p| p.profile.name == name)
                .ok_or_else(|| anyhow!("{slug} has no profile {name:?}"))?;
            store.set_active_profile(server.id, record.id).await?;
            println!("{slug} now runs {name:?}");
        }
    }
    Ok(())
}

/// Host-local time to the second, for the operator at the console.
pub(crate) fn local(at: Timestamp) -> String {
    at.to_zoned(TimeZone::system())
        .strftime("%Y-%m-%d %H:%M:%S")
        .to_string()
}

/// Server URL names by id, for listings.
async fn slugs(store: &Store) -> anyhow::Result<HashMap<ServerId, String>> {
    Ok(store
        .servers()
        .await?
        .into_iter()
        .map(|r| (r.id, r.settings.slug))
        .collect())
}

fn slug(slugs: &HashMap<ServerId, String>, id: ServerId) -> String {
    slugs
        .get(&id)
        .cloned()
        .unwrap_or_else(|| format!("#{}", id.0))
}

fn ban_line(ban: &Ban, status: BanStatus, hits: u32, slugs: &HashMap<ServerId, String>) -> String {
    let name = ban.name.as_ref().map(|n| match n.mode() {
        NameMode::Exact => n.value().to_owned(),
        NameMode::Contains => format!("*{}*", n.value()),
    });
    let joiner = if ban.combine == Combine::All {
        " + "
    } else {
        " / "
    };
    let who = match (name, &ban.ip) {
        (Some(name), Some(ip)) => format!("{name}{joiner}{ip}"),
        (Some(name), None) => name,
        (None, Some(ip)) => ip.to_string(),
        (None, None) => "?".to_owned(),
    };
    let scope = match ban.scope {
        BanScope::Global => "global".to_owned(),
        BanScope::Server(id) => slug(slugs, id),
    };
    let until = ban
        .expires_at
        .map_or_else(|| "permanent".to_owned(), |t| format!("until {}", local(t)));
    format!(
        "{:>5}  {:<8} {:<16} {:<28} {:<26} {hits:>4} hits  {}",
        ban.id.0,
        format!("{status:?}").to_lowercase(),
        scope,
        who,
        until,
        ban.reason
    )
}

async fn ban(store: &Store, command: BanCommand) -> anyhow::Result<()> {
    let now = Timestamp::now();
    match command {
        BanCommand::Add {
            ip,
            name,
            contains,
            match_all,
            reason,
            server,
            minutes,
            hours,
            days,
            until,
        } => {
            let minutes = minutes
                .or(hours.map(|h| h * 60))
                .or(days.map(|d| d * 24 * 60));
            let request = BanRequest {
                ip,
                name,
                contains,
                match_all,
                reason,
                minutes,
                until,
                server,
            };
            let draft = request.into_draft(store).await?;
            let ban = store.create_ban(draft, Actor::System, now).await?;
            println!(
                "{}",
                ban_line(&ban, ban.status(now), 0, &slugs(store).await?)
            );
            println!("a running hd2sm applies it within 30 seconds");
        }
        BanCommand::Extend {
            id,
            minutes,
            hours,
            days,
        } => {
            let minutes = minutes
                .or(hours.map(|h| h * 60))
                .or(days.map(|d| d * 24 * 60))
                .context("give --minutes, --hours or --days")?;
            let mut ban = store.ban(BanId(id)).await?.ban;
            let end = ban.extend(jiff::SignedDuration::from_mins(minutes), now)?;
            store.save_ban(ban).await?;
            println!(
                "ban {id} now ends {}; a running hd2sm applies it within 30 seconds",
                end.to_zoned(TimeZone::system()).strftime("%Y-%m-%d %H:%M")
            );
        }
        BanCommand::Permanent { id } => {
            let mut ban = store.ban(BanId(id)).await?.ban;
            ban.make_permanent()?;
            store.save_ban(ban).await?;
            println!("ban {id} is now permanent");
        }
        BanCommand::List { status, search } => {
            let mut ends_by = None;
            let status = match status.as_str() {
                "active" => Some(BanStatus::Active),
                "expiring" => {
                    ends_by = Some(now.checked_add(hd2sm_web::control::EXPIRING_WITHIN)?);
                    Some(BanStatus::Active)
                }
                "expired" => Some(BanStatus::Expired),
                "revoked" => Some(BanStatus::Revoked),
                "all" => None,
                other => {
                    bail!("unknown status {other:?} (active, expiring, expired, revoked, all)")
                }
            };
            let query = BanQuery {
                status,
                scope: None,
                search,
                ends_by,
                limit: 1000,
            };
            let names = slugs(store).await?;
            for record in store.bans(query, now).await? {
                println!(
                    "{}",
                    ban_line(&record.ban, record.ban.status(now), record.hits, &names)
                );
            }
        }
        BanCommand::Revoke { id, reason } => {
            let mut ban = store.ban(BanId(id)).await?.ban;
            ban.revoke(Actor::System, now, reason)?;
            store.save_ban(ban).await?;
            println!("ban {id} revoked; a running hd2sm lifts it within 30 seconds");
        }
    }
    Ok(())
}

async fn events(store: &Store, server: Option<String>, limit: usize) -> anyhow::Result<()> {
    let server = match server {
        Some(slug) => Some(store.server_by_slug(slug).await?.id),
        None => None,
    };
    let mut events = store
        .events(EventQuery {
            server,
            before_id: None,
            limit,
        })
        .await?;
    events.reverse();
    let names = slugs(store).await?;
    for event in events {
        let server = event.server.map_or("-".to_owned(), |id| slug(&names, id));
        println!(
            "{}  {server:<16} {:<16} {}",
            local(event.at),
            event.kind,
            event.data
        );
    }
    Ok(())
}

async fn backup(settings: &Settings, out: Option<PathBuf>) -> anyhow::Result<()> {
    use crate::backups::{Kind, Source, write};
    let store = app::open_store(settings).await?;
    let path = write(settings, Source::Store(&store), Kind::Manual, out).await?;
    println!("backed up to {}", path.display());
    Ok(())
}

fn file_size(bytes: u64) -> String {
    if bytes < 1_048_576 {
        format!("{} KB", bytes.div_ceil(1024))
    } else {
        format!("{:.1} MB", bytes as f64 / 1_048_576.0)
    }
}

fn backup_list(settings: &Settings) -> anyhow::Result<()> {
    let dir = settings.backups_dir();
    let backups = crate::backups::list(&dir)?;
    if backups.is_empty() {
        println!("no backups in {}", dir.display());
        return Ok(());
    }
    let tz = TimeZone::system();
    println!("in {}:", dir.display());
    for backup in backups {
        let name = backup
            .file
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        match backup.manifest {
            Ok(m) => println!(
                "  {name}  {}  {}, schema {}, hd2sm {}{}  {}",
                m.created_at.to_zoned(tz.clone()).strftime("%Y-%m-%d %H:%M"),
                m.kind.label(),
                m.schema,
                m.hd2sm_version,
                m.computer
                    .map(|c| format!(", made on {c}"))
                    .unwrap_or_default(),
                file_size(backup.size)
            ),
            Err(error) => println!("  {name}  unreadable: {error}"),
        }
    }
    Ok(())
}

async fn restore(
    settings: &Settings,
    file: &std::path::Path,
    with_config: bool,
) -> anyhow::Result<()> {
    if app::RunLock::held(settings) || crate::stop::api_answers(settings.api_bind).await {
        bail!("hd2sm run is running: stop it first (`hd2sm stop`), then restore");
    }
    let restored = crate::backups::restore(settings, file, with_config).await?;
    let m = &restored.manifest;
    let tz = TimeZone::system();
    println!(
        "restored the database from {} ({}, {}, schema {})",
        file.display(),
        m.kind.label(),
        m.created_at.to_zoned(tz).strftime("%Y-%m-%d %H:%M"),
        m.schema
    );
    if let Some(replaced) = &restored.replaced {
        println!(
            "the database it replaced is backed up in {}",
            replaced.display()
        );
    }
    for path in &restored.config_restored {
        println!("restored {}", path.display());
    }
    if restored.config_left {
        println!(
            "the backup's hd2sm.toml and exe profiles were left out (add --with-config for them)"
        );
    }
    if m.schema < hd2sm_store::SCHEMA_VERSION {
        println!(
            "its schema ({}) is updated to {} when hd2sm next opens it (after another backup)",
            m.schema,
            hd2sm_store::SCHEMA_VERSION
        );
    }
    let here = std::env::var("COMPUTERNAME").ok();
    if let Some(made_on) = &m.computer
        && here
            .as_ref()
            .is_some_and(|here| !here.eq_ignore_ascii_case(made_on))
    {
        println!(
            "note: it was made on {made_on}; game passwords, TOTP secrets and other sealed values only \
             open on that computer, so set them again here"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_template_is_a_valid_profile() {
        let text = profile_template().unwrap();
        let profile: Profile = toml::from_str(&text).unwrap();
        assert_eq!(profile.name, "Main");
        assert!(
            check_profile(&profile)
                .iter()
                .all(|i| i.severity == Severity::Warning)
        );
    }
}
