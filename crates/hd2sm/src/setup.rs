//! `hd2sm setup [--apply]` (`docs/02-plan.md` §14, step 6h): what this host still needs for the game
//! servers ([`hd2sm_core::setup`]); with `--apply`, from an elevated prompt, the changes made and each one
//! checked again. The admin site never makes these changes (§12.2); its Doctor page shows the same checks.

use std::path::PathBuf;

use anyhow::bail;
use hd2sm_core::model::{Actor, ExeKind};
use hd2sm_core::setup::{FirewallRule, Outcome, State, Step, Wanted, apply, plan};
use hd2sm_store::{NewAudit, ServerRecord};
use hd2sm_win::probes;
use hd2sm_win::setup::{WinSetupHost, is_elevated};
use jiff::Timestamp;
use serde_json::json;

use crate::base_commands::same_or_inside;
use crate::config::Settings;

/// What this host should have for these settings and servers. `now` names the copy of the `hosts` file.
pub fn wanted(settings: &Settings, servers: &[ServerRecord], now: Timestamp) -> Wanted {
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
        let program = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("hd2sm.exe"));
        let mut rules: Vec<FirewallRule> = servers
            .iter()
            .map(|s| {
                FirewallRule::server(
                    &s.settings.slug,
                    s.settings.port.get(),
                    s.settings.game_dir.join(s.settings.exe.exe_file_name()),
                )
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
    let wanted = wanted(&settings, &servers, Timestamp::now());
    let steps = steps(wanted.clone()).await?;
    for step in &steps {
        line(step.state.label(), &step.title, step.state.detail());
    }
    let needed = steps
        .iter()
        .filter(|s| matches!(s.state, State::Needed { .. }))
        .count();
    if needed == 0 {
        println!("\nNothing to change.");
        return Ok(());
    }
    if !make_changes {
        println!(
            "\n{needed} change(s). Run `hd2sm setup --apply` from an elevated prompt (Run as administrator) \
             to make them; each is checked again afterwards."
        );
        return Ok(());
    }
    if is_elevated() != Some(true) {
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
