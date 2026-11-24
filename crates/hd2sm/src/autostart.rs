//! `hd2sm autostart status|install|remove|start` (`docs/02-plan.md` §14, step 6i): the Scheduled Task that
//! starts `hd2sm run` when the account logs on ([`hd2sm_win::autostart`]). `hd2sm stop` ends a running
//! one cleanly. Under WINE, systemd user units instead ([`wine`], step 7e).

mod wine;

use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use hd2sm_core::doctor::{Check, Status};
use hd2sm_core::model::Actor;
use hd2sm_core::setup::SetupHost;
use hd2sm_store::NewAudit;
use hd2sm_win::autostart::{self, LAUNCHER, TASK_NAME, TaskSpec, TaskStatus};
use hd2sm_win::setup::WinSetupHost;
use jiff::Timestamp;
use serde_json::json;

use crate::cli::AutostartCommand;
use crate::config::Settings;

/// `hd2smw.exe` next to this `hd2sm.exe`.
fn launcher() -> anyhow::Result<PathBuf> {
    let exe = std::env::current_exe().context("cannot find hd2sm.exe itself")?;
    Ok(exe.with_file_name(LAUNCHER))
}

/// The config file as the task names it.
fn config_file(settings: &Settings) -> PathBuf {
    std::path::absolute(&settings.config_file).unwrap_or_else(|_| settings.config_file.clone())
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> anyhow::Result<T> {
    tokio::task::spawn_blocking(f)
        .await?
        .map_err(anyhow::Error::msg)
}

pub async fn run(settings: &Settings, command: AutostartCommand) -> anyhow::Result<()> {
    if hd2sm_win::probes::platform().is_wine() {
        return wine::run(settings, command).await;
    }
    match command {
        AutostartCommand::Status => status(settings).await,
        AutostartCommand::Install {
            user,
            dry_run,
            xvfb,
        } => {
            if xvfb {
                bail!(
                    "--xvfb is for WINE on Linux: on Windows the servers use the account's desktop"
                );
            }
            install(settings, user, dry_run).await
        }
        AutostartCommand::Remove => remove(settings).await,
        AutostartCommand::Start => {
            if blocking(autostart::status).await?.is_none() {
                bail!("there is no {TASK_NAME} task: hd2sm autostart install");
            }
            blocking(autostart::start).await?;
            println!(
                "Started the {TASK_NAME} task; `hd2sm autostart status` shows whether hd2sm answers."
            );
            Ok(())
        }
    }
}

async fn status(settings: &Settings) -> anyhow::Result<()> {
    let task = blocking(autostart::status).await?;
    let answers = crate::stop::api_answers(settings.api_bind).await;
    let running = if answers {
        format!("answering on {}", settings.api_bind)
    } else {
        format!("not answering on {}", settings.api_bind)
    };
    let Some(task) = task else {
        println!(
            "Task:      none (hd2sm does not start at logon; `hd2sm autostart install` sets it up)"
        );
        println!("hd2sm run: {running}");
        return Ok(());
    };
    println!("Task:      \\{TASK_NAME}, {}", task.state);
    println!("Runs:      {} {}", task.execute, task.arguments);
    println!("When:      {} logs on ({})", task.user, task.logon_type);
    println!(
        "Last run:  {} (result {})",
        task.last_run.as_deref().unwrap_or("never"),
        task.last_result_text()
    );
    println!("hd2sm run: {running}");
    if !task.runs(&launcher()?, &config_file(settings)) {
        println!(
            "\nThe task runs another install or config file than this one ({} with {}): \
             `hd2sm autostart install` here replaces it.",
            launcher()?.display(),
            config_file(settings).display()
        );
    } else if task.state == "Running" && !answers {
        println!(
            "\nThe task runs but hd2sm does not answer: run `hd2sm run` in a terminal to see why, or look \
             in {}.",
            settings.data_dir.join("logs").display()
        );
    }
    Ok(())
}

async fn install(settings: &Settings, user: Option<String>, dry_run: bool) -> anyhow::Result<()> {
    let launcher = launcher()?;
    if !launcher.is_file() {
        bail!(
            "{} is missing: it comes with hd2sm.exe and runs it without a console window",
            launcher.display()
        );
    }
    let account = blocking(move || WinSetupHost.account(user.as_deref())).await?;
    let working_dir = launcher.parent().map(Path::to_path_buf).unwrap_or_default();
    let spec = TaskSpec {
        user: account.name.clone(),
        launcher,
        config: config_file(settings),
        working_dir,
    };
    let xml = autostart::task_xml(&spec);
    if dry_run {
        print!("{xml}");
        let checked = xml.clone();
        match blocking(move || autostart::validate(&checked)).await {
            Ok(()) => {
                println!("\nTask Scheduler accepts this definition (nothing was registered).")
            }
            Err(error) => println!("\nTask Scheduler does not accept this definition: {error}"),
        }
        return Ok(());
    }
    blocking(move || autostart::install(&xml)).await.context(
        "registering the task failed (for another account, run this from an elevated prompt)",
    )?;
    audit(
        settings,
        "host.autostart_install",
        json!({ "user": spec.user, "command": spec.launcher, "config": spec.config }),
    )
    .await;
    println!(
        "Installed: when {} logs on, Task Scheduler starts {} {} (no console window; started again \
         after an error).",
        spec.user,
        spec.launcher.display(),
        autostart::arguments(&spec.config)
    );
    println!(
        "For a server, let that account log on by itself (for example with Sysinternals Autologon) and \
         lock the session; the game servers need its desktop. `hd2sm autostart start` starts it now; \
         `hd2sm stop` stops hd2sm."
    );
    Ok(())
}

async fn remove(settings: &Settings) -> anyhow::Result<()> {
    if blocking(autostart::remove).await? {
        audit(settings, "host.autostart_remove", json!({})).await;
        println!(
            "Removed the {TASK_NAME} task. A running hd2sm keeps running: `hd2sm stop` stops it."
        );
    } else {
        println!("There was no {TASK_NAME} task.");
    }
    Ok(())
}

async fn audit(settings: &Settings, action: &str, detail: serde_json::Value) {
    let result = async {
        let store = crate::app::open_store(settings).await?;
        store
            .append_audit(
                NewAudit::new(Timestamp::now(), Actor::Host, action)
                    .from("cli")
                    .with(detail),
            )
            .await?;
        anyhow::Ok(())
    }
    .await;
    if let Err(error) = result {
        eprintln!("warning: the audit log entry was not written: {error:#}");
    }
}

/// The doctor check: whether this install starts at logon.
pub async fn check(settings: &Settings) -> Check {
    if hd2sm_win::probes::platform().is_wine() {
        return wine::check(settings).await;
    }
    let name = "Start at logon";
    let task = blocking(autostart::status).await;
    let here = launcher().map(|launcher| (launcher, config_file(settings)));
    match (task, here) {
        (Err(error), _) => Check::new("hd2sm", name, Status::Unknown, format!("{error:#}")),
        (_, Err(error)) => Check::new("hd2sm", name, Status::Unknown, format!("{error:#}")),
        (Ok(None), _) => Check::new(
            "hd2sm",
            name,
            Status::Warning,
            "no task: hd2sm does not start again after Windows restarts",
        )
        .fix("hd2sm autostart install"),
        (Ok(Some(task)), Ok((launcher, config))) => task_check(name, &task, &launcher, &config),
    }
}

fn task_check(name: &str, task: &TaskStatus, launcher: &Path, config: &Path) -> Check {
    if !task.runs(launcher, config) {
        Check::new(
            "hd2sm",
            name,
            Status::Warning,
            format!(
                "the {TASK_NAME} task runs {} {}, not this install",
                task.execute, task.arguments
            ),
        )
        .fix("hd2sm autostart install (replaces it)")
    } else if task.state == "Disabled" {
        Check::new(
            "hd2sm",
            name,
            Status::Warning,
            "the task is turned off in Task Scheduler",
        )
        .fix("turn it on in Task Scheduler, or hd2sm autostart install")
    } else {
        Check::new(
            "hd2sm",
            name,
            Status::Ok,
            format!("when {} logs on ({})", task.user, task.state),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn task_checks() {
        let launcher = Path::new(r"C:\hd2sm\hd2smw.exe");
        let config = Path::new(r"C:\hd2sm\hd2sm.toml");
        let mut task = TaskStatus {
            state: "Ready".to_owned(),
            user: r"HOST\hd2sm".to_owned(),
            execute: launcher.display().to_string(),
            arguments: autostart::arguments(config),
            ..TaskStatus::default()
        };
        let check = task_check("Start at logon", &task, launcher, config);
        assert_eq!(
            (check.status, check.detail.as_str()),
            (Status::Ok, r"when HOST\hd2sm logs on (Ready)")
        );
        task.state = "Disabled".to_owned();
        assert_eq!(
            task_check("x", &task, launcher, config).status,
            Status::Warning
        );
        task.state = "Ready".to_owned();
        let elsewhere = task_check("x", &task, Path::new(r"D:\old\hd2smw.exe"), config);
        assert_eq!(elsewhere.status, Status::Warning);
        assert!(elsewhere.detail.contains("not this install"));
    }
}
