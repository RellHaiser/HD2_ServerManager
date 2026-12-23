//! `hd2sm import servermanager|spectre <file> [--dry-run]` (`docs/02-plan.md` §14, Phase 3d).
//!
//! Reads the old configuration, prints what hd2sm would create (servers with their profiles,
//! announcements, bans and whitelists, global bans, accounts) and every note, and writes it unless
//! `--dry-run` is given. Servers hd2sm already has are never changed: a clashing name gets another URL
//! name and a clashing port block leaves that server out. Accounts that already exist are left alone.
//! New accounts have no password; each gets a one-time link, as with `hd2sm user create`. The import is
//! written to the audit log as done at the host.

use std::collections::{BTreeSet, HashMap};
use std::path::Path;

use anyhow::Context;
use hd2sm_core::bans::BanScope;
use hd2sm_core::legacy::{self, ImportPlan, LegacyConfig, NoteLevel, Source};
use hd2sm_core::model::{Actor, DesiredState, ExeKind, ServerId};
use hd2sm_core::rbac::{Assignment, Scope};
use hd2sm_core::text::decode_cp1252;
use hd2sm_store::{NewAudit, NewServer, Store};
use hd2sm_web::admin::account::{LINK_VALID, issue_password_link, password_link_path};
use jiff::Timestamp;

use crate::cli::ImportCommand;

pub async fn run(store: &Store, command: ImportCommand) -> anyhow::Result<()> {
    let (source, path, dry_run) = match command {
        ImportCommand::ServerManager { path, dry_run } => (Source::ServerManager, path, dry_run),
        ImportCommand::Spectre { path, dry_run } => (Source::Spectre, path, dry_run),
    };
    let config = read(source, &path)?;
    let existing = store.servers().await?;
    let slugs: BTreeSet<String> = existing.iter().map(|s| s.settings.slug.clone()).collect();
    let ports: Vec<(u16, u16)> = existing
        .iter()
        .map(|s| {
            let port = s.settings.port.get();
            (port, port.saturating_add(3))
        })
        .collect();
    let file = path
        .file_name()
        .map(|f| f.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string());
    let plan = legacy::plan(&config, &file, &slugs, &ports);
    print!("{}", report(&plan, &file));
    if dry_run {
        println!("\nDry run: nothing was written.");
        return Ok(());
    }
    apply(store, &plan, &file).await
}

/// Reads and parses the file (ServerManager's is Windows-1252 text, spectre's UTF-8 JSON).
pub fn read(source: Source, path: &Path) -> anyhow::Result<LegacyConfig> {
    let bytes = std::fs::read(path).with_context(|| format!("cannot read {}", path.display()))?;
    match source {
        Source::ServerManager => Ok(legacy::servermanager::parse(&decode_cp1252(&bytes))?),
        Source::Spectre => {
            let text = String::from_utf8(bytes)
                .with_context(|| format!("{} is not UTF-8 text", path.display()))?;
            Ok(legacy::spectre::parse(&text)?)
        }
    }
}

/// The plan as text.
pub fn report(plan: &ImportPlan, file: &str) -> String {
    let mut out = format!("{} import from {file}\n", plan.source.label());
    out.push_str(&format!("\nServers ({}):\n", plan.servers.len()));
    for server in &plan.servers {
        let profiles: Vec<String> = server
            .profiles
            .iter()
            .enumerate()
            .map(|(i, p)| {
                if Some(i) == server.active {
                    format!("{} (active)", p.name)
                } else {
                    p.name.clone()
                }
            })
            .collect();
        out.push_str(&format!(
            "  {:<20} {:?}, ports {}-{}, {} in {}{}\n",
            server.slug,
            server.name,
            server.port.get(),
            server.port.get().saturating_add(3),
            match server.exe {
                ExeKind::SabreSquadron => "Sabre Squadron",
                ExeKind::OpenHd2 => "OpenHD2",
                ExeKind::Hd2 => "HD2DS",
            },
            server.game_dir.display(),
            if server.desired == DesiredState::Running {
                ", set to run"
            } else {
                ""
            }
        ));
        out.push_str(&format!(
            "      profiles: {}\n      announcements: {} · bans: {} · whitelist: {}\n",
            if profiles.is_empty() {
                "none".to_owned()
            } else {
                profiles.join(", ")
            },
            server.announcements.messages.len(),
            server.bans.len(),
            server.whitelist.len()
        ));
    }
    out.push_str(&format!("\nGlobal bans: {}\n", plan.global_bans.len()));
    out.push_str(&format!("\nAccounts ({}):\n", plan.users.len()));
    for user in &plan.users {
        let roles: Vec<String> = user
            .roles
            .iter()
            .map(|(role, server)| {
                let slug = plan.servers.get(*server).map_or("?", |s| s.slug.as_str());
                format!("{}@{slug}", hd2sm_web::roles::role_name(*role))
            })
            .collect();
        out.push_str(&format!(
            "  {:<20} {}\n",
            user.username,
            if roles.is_empty() {
                "no roles".to_owned()
            } else {
                roles.join(", ")
            }
        ));
    }
    if !plan.notes.is_empty() {
        out.push_str("\nNotes:\n");
        let mut notes: Vec<_> = plan.notes.iter().collect();
        notes.sort_by_key(|n| std::cmp::Reverse(n.level));
        for note in notes {
            let level = match note.level {
                NoteLevel::Skipped => "skipped",
                NoteLevel::Warning => "check",
                NoteLevel::Info => "note",
            };
            out.push_str(&format!("  [{level}] {}: {}\n", note.place, note.text));
        }
    }
    out
}

/// What the import wrote, for the summary and the audit log.
#[derive(Debug, Default, serde::Serialize)]
pub struct Written {
    pub servers: usize,
    pub profiles: usize,
    pub bans: usize,
    pub whitelist: usize,
    pub accounts: usize,
    pub failures: Vec<String>,
}

/// Writes the plan. A failure on one item is reported and the rest goes on.
pub async fn apply(store: &Store, plan: &ImportPlan, file: &str) -> anyhow::Result<()> {
    let now = Timestamp::now();
    let written = write(store, plan, now).await;
    store
        .append_audit(
            NewAudit::new(
                now,
                Actor::Host,
                match plan.source {
                    Source::ServerManager => "import.servermanager",
                    Source::Spectre => "import.spectre",
                },
            )
            .from("cli")
            .on(format!("file:{file}"))
            .with(serde_json::to_value(&written.0).unwrap_or_default()),
        )
        .await?;
    println!(
        "\nWritten: {} servers, {} profiles, {} bans, {} whitelist entries, {} accounts.",
        written.0.servers,
        written.0.profiles,
        written.0.bans,
        written.0.whitelist,
        written.0.accounts
    );
    for (username, token) in &written.1 {
        println!(
            "one-time link to set {username}'s password (valid {} hours, works once):\n  {}",
            LINK_VALID.as_hours(),
            password_link_path(token)
        );
    }
    if !written.0.failures.is_empty() {
        println!("\nNot written:");
        for failure in &written.0.failures {
            println!("  {failure}");
        }
    }
    println!("A running hd2sm picks the new servers up within seconds.");
    Ok(())
}

/// Writes the plan; returns the counts and the set-password tokens of new accounts.
pub async fn write(
    store: &Store,
    plan: &ImportPlan,
    now: Timestamp,
) -> (Written, Vec<(String, String)>) {
    let mut written = Written::default();
    let mut ids: HashMap<usize, ServerId> = HashMap::new();
    for (index, server) in plan.servers.iter().enumerate() {
        let mut new = NewServer::new(
            &server.slug,
            &server.name,
            server.port,
            server.game_dir.clone(),
        );
        new.exe = server.exe;
        new.policy.watchdog = server.watchdog;
        new.announcements = server.announcements.clone();
        let record = match store.create_server(new).await {
            Ok(record) => record,
            Err(error) => {
                written
                    .failures
                    .push(format!("server {}: {error}", server.name));
                continue;
            }
        };
        written.servers += 1;
        ids.insert(index, record.id);
        let mut profile_ids = Vec::new();
        for profile in &server.profiles {
            match store.create_profile(record.id, profile.clone()).await {
                Ok(created) => {
                    written.profiles += 1;
                    profile_ids.push(Some(created.id));
                }
                Err(error) => {
                    profile_ids.push(None);
                    written.failures.push(format!(
                        "server {}, profile {}: {error}",
                        server.name, profile.name
                    ));
                }
            }
        }
        if let Some(Some(active)) = server.active.and_then(|i| profile_ids.get(i).copied()) {
            if let Err(error) = store.set_active_profile(record.id, active).await {
                written
                    .failures
                    .push(format!("server {}: active profile: {error}", server.name));
            } else if server.desired == DesiredState::Running
                && let Err(error) = store.set_desired(record.id, DesiredState::Running).await
            {
                written
                    .failures
                    .push(format!("server {}: set to run: {error}", server.name));
            }
        }
        for entry in &server.whitelist {
            match store
                .add_whitelist_entry(record.id, entry.clone(), Actor::Host, now)
                .await
            {
                Ok(_) => written.whitelist += 1,
                Err(error) => written
                    .failures
                    .push(format!("server {}, whitelist: {error}", server.name)),
            }
        }
        for ban in &server.bans {
            let mut ban = ban.clone();
            ban.scope = BanScope::Server(record.id);
            match store.create_ban(ban, Actor::Host, now).await {
                Ok(_) => written.bans += 1,
                Err(error) => written
                    .failures
                    .push(format!("server {}, ban: {error}", server.name)),
            }
        }
    }
    for ban in &plan.global_bans {
        match store.create_ban(ban.clone(), Actor::Host, now).await {
            Ok(_) => written.bans += 1,
            Err(error) => written.failures.push(format!("global ban: {error}")),
        }
    }
    let mut links = Vec::new();
    for user in &plan.users {
        match store.user_by_name(user.username.clone()).await {
            Ok(Some(_)) => {
                written.failures.push(format!(
                    "account {}: already exists; left as it is",
                    user.username
                ));
                continue;
            }
            Ok(None) => {}
            Err(error) => {
                written
                    .failures
                    .push(format!("account {}: {error}", user.username));
                continue;
            }
        }
        let assignments: Vec<Assignment> = user
            .roles
            .iter()
            .filter_map(|(role, index)| ids.get(index).map(|id| (*role, *id)))
            .filter_map(|(role, id)| Assignment::new(role, Scope::Server(id)).ok())
            .collect();
        match store
            .create_user(user.username.clone(), assignments, now)
            .await
        {
            Ok(created) => {
                written.accounts += 1;
                match issue_password_link(store, created.id, now).await {
                    Ok(token) => links.push((created.username, token)),
                    Err(error) => written
                        .failures
                        .push(format!("account {}: link: {error}", created.username)),
                }
            }
            Err(error) => written
                .failures
                .push(format!("account {}: {error}", user.username)),
        }
    }
    (written, links)
}
