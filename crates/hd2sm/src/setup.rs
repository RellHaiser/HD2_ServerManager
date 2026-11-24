//! `hd2sm setup [--apply]` (`docs/02-plan.md` §14, step 6h): what this host still needs for the game
//! servers ([`hd2sm_core::setup`]); with `--apply`, from an elevated prompt, the changes made and each one
//! checked again. The admin site never makes these changes (§12.2); its Doctor page shows the same checks.

use std::path::{Path, PathBuf};

use anyhow::bail;
use hd2sm_core::model::{Actor, ExeKind, ServerId};
use hd2sm_core::setup::{FirewallRule, Outcome, State, Step, Wanted, apply, plan};
use hd2sm_store::{NewAudit, ServerRecord};
use hd2sm_win::probes;
use hd2sm_win::setup::{WinSetupHost, is_elevated};
use jiff::Timestamp;
use serde_json::json;

use crate::base_commands::same_or_inside;
use crate::config::Settings;

/// What this host should have for these settings and servers. `now` names the copy of the `hosts` file.
pub fn wanted(
    settings: &Settings,
    servers: &[ServerRecord],
    lan: &[ServerId],
    now: Timestamp,
) -> Wanted {
    let mut exes: Vec<&'static str> = servers
        .iter()
        .map(|s| s.settings.exe.exe_file_name())
        .collect();
    if exes.is_empty() {
        exes.push(ExeKind::SabreSquadron.exe_file_name());
    }
    exes.sort_unstable();
    exes.dedup();
    let firewall = settings.setup.firewall.then(|| {
        let program =
            program_path(&std::env::current_exe().unwrap_or_else(|_| PathBuf::from("hd2sm.exe")));
        let mut rules: Vec<FirewallRule> = servers
            .iter()
            .map(|s| {
                let program =
                    program_path(&s.settings.game_dir.join(s.settings.exe.exe_file_name()));
                if lan.contains(&s.id) {
                    FirewallRule::lan_server(&s.settings.slug, program)
                } else {
                    FirewallRule::server(&s.settings.slug, s.settings.port.get(), program)
                }
            })
            .collect();
        if !settings.admin.bind.ip().is_loopback() {
            rules.push(FirewallRule::listener(
                "admin",
                settings.admin.bind.port(),
                program.clone(),
            ));
        }
        if let Some(public) = &settings.public
            && !public.bind.ip().is_loopback()
        {
            rules.push(FirewallRule::listener(
                "public",
                public.bind.port(),
                program,
            ));
        }
        rules
    });
    let mut folders = vec![settings.data_dir.clone()];
    for dir in [&settings.instances_dir, &settings.mods_dir] {
        if !folders.iter().any(|folder| same_or_inside(dir, folder)) {
            folders.push(dir.clone());
        }
    }
    let stamp = now.strftime("%Y%m%d-%H%M%S");
    Wanted {
        exes: exes.into_iter().map(str::to_owned).collect(),
        hosts_file: probes::hosts_file(),
        gamespy_host: settings.setup.gamespy_host,
        hosts_backup: settings
            .data_dir
            .join("setup")
            .join(format!("hosts-{stamp}Z.txt")),
        firewall,
        folders,
        account: settings.setup.account.clone(),
        database: settings.database(),
        wine: probes::platform().is_wine(),
    }
}

/// The path Windows Firewall gets for a program: the file's real full path (long names, `\` separators,
/// no `\\?\` prefix). The firewall refuses `/` separators, and a rule must name the program as the
/// running process's image path does, not by an 8.3 short name (found in the 6l acceptance). A path that
/// cannot be resolved (no file yet) keeps its text, with `\` separators.
pub fn program_path(path: &Path) -> PathBuf {
    match std::fs::canonicalize(path) {
        Ok(real) => {
            let text = real.to_string_lossy().into_owned();
            match text.strip_prefix(r"\\?\") {
                Some(rest) => match rest.strip_prefix(r"UNC\") {
                    Some(share) => PathBuf::from(format!(r"\\{share}")),
                    None => PathBuf::from(rest),
                },
                None => real,
            }
        }
        Err(_) => PathBuf::from(path.to_string_lossy().replace('/', "\\")),
    }
}

/// The plan for this host, read on the blocking pool.
pub async fn steps(wanted: Wanted) -> anyhow::Result<Vec<Step>> {
    Ok(tokio::task::spawn_blocking(move || plan(&WinSetupHost, &wanted)).await?)
}

fn line(label: &str, title: &str, detail: &str) {
    println!("{label:<8} {title}: {detail}");
}

fn outcome_detail(outcome: &Outcome) -> String {
    match (&outcome.result, &outcome.after) {
        (Err(error), _) => error.clone(),
        (Ok(note), None | Some(State::Done(_))) => note.clone(),
        (Ok(note), Some(after)) => format!("{note}; checked again: {}", after.detail()),
    }
}

/// `hd2sm setup [--apply]`.
pub async fn run(settings: Settings, make_changes: bool) -> anyhow::Result<()> {
    let store = crate::app::open_store(&settings).await?;
    let servers = store.servers().await?;
    let lan = store.lan_servers().await?;
    let wanted = wanted(&settings, &servers, &lan, Timestamp::now());
    let steps = steps(wanted.clone()).await?;
    for step in &steps {
        line(step.state.label(), &step.title, step.state.detail());
    }
    let needed = steps
        .iter()
        .filter(|s| matches!(s.state, State::Needed { .. }))
        .count();
    let by_hand = steps
        .iter()
        .filter(|s| matches!(s.state, State::ByHand(_) | State::Outside(_)))
        .count();
    if by_hand > 0 {
        println!(
            "\n{by_hand} thing(s) for you to do outside hd2sm (`by hand`, `outside` above); hd2sm cannot \
             make them from here."
        );
    }
    let wine = wanted.wine;
    if needed == 0 {
        println!("\nNothing for hd2sm to change.");
        return Ok(());
    }
    if !make_changes {
        if wine {
            println!(
                "\n{needed} change(s). Run `hd2sm setup --apply` to make them; each is checked again \
                 afterwards."
            );
        } else {
            println!(
                "\n{needed} change(s). Run `hd2sm setup --apply` from an elevated prompt (Run as \
                 administrator) to make them; each is checked again afterwards."
            );
        }
        return Ok(());
    }
    // WINE has no UAC: the prefix's registry is the user's.
    if !wine && is_elevated() != Some(true) {
        bail!(
            "hd2sm setup --apply changes system settings: run it from an elevated prompt (Run as administrator)"
        );
    }
    println!("\nMaking {needed} change(s):");
    let outcomes =
        tokio::task::spawn_blocking(move || apply(&WinSetupHost, &wanted, &steps)).await?;
    for outcome in &outcomes {
        let label = if outcome.succeeded() {
            "done"
        } else {
            "failed"
        };
        line(label, &outcome.title, &outcome_detail(outcome));
    }
    let changes: Vec<_> = outcomes
        .iter()
        .map(|o| {
            json!({
                "step": o.title,
                "succeeded": o.succeeded(),
                "result": outcome_detail(o),
            })
        })
        .collect();
    if let Err(error) = store
        .append_audit(
            NewAudit::new(Timestamp::now(), Actor::Host, "host.setup")
                .from("cli")
                .with(json!({ "changes": changes })),
        )
        .await
    {
        eprintln!("warning: the audit log entry was not written: {error}");
    }
    let failed = outcomes.iter().filter(|o| !o.succeeded()).count();
    if failed > 0 {
        bail!("{failed} change(s) did not take; see above");
    }
    println!("\nAll changes made and checked.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn firewall_programs_are_real_full_paths() {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("HD2DS_SabreSquadron.exe");
        std::fs::write(&exe, b"MZ").unwrap();
        let slashed = PathBuf::from(exe.to_string_lossy().replace('\\', "/"));
        let path = program_path(&slashed);
        let text = path.to_string_lossy();
        assert!(!text.contains('/'), "{text}");
        assert!(!text.starts_with(r"\\?\"), "{text}");
        assert!(path.is_file(), "{text}");
        if cfg!(windows) {
            assert!(!text.contains('~'), "long names, not 8.3: {text}");
        }
        let missing = program_path(Path::new("C:/nowhere/x.exe"));
        assert_eq!(missing, PathBuf::from(r"C:\nowhere\x.exe"));
    }
}
