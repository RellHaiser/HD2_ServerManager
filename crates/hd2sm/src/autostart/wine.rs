//! `hd2sm autostart` under WINE (`docs/02-plan.md`, step 7e): systemd user units
//! ([`hd2sm_win::autostart::systemd_units`]) written to `~/.config/systemd/user`, and the `systemctl`
//! commands to run on Linux. Running Linux programs from inside WINE is not tried (7b), so hd2sm writes the
//! files and says what to type rather than calling `systemctl` itself.

use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use hd2sm_core::doctor::{Check, Status};
use hd2sm_win::autostart::{self, Screen, SystemdSpec, UNIT, XVFB_UNIT};
use hd2sm_win::probes;
use serde_json::json;

use crate::cli::AutostartCommand;
use crate::config::Settings;

/// The X display number of hd2sm's own Xvfb.
const XVFB_DISPLAY: u32 = 99;

fn unix(path: &Path) -> anyhow::Result<String> {
    probes::unix_path(path)
        .with_context(|| format!("WINE gives no Linux path for {}", path.display()))
}

/// What the units run, for this install.
fn spec(settings: &Settings, screen: Screen) -> anyhow::Result<SystemdSpec> {
    let launcher = super::launcher()?;
    let program = std::env::current_exe().context("cannot find hd2sm.exe itself")?;
    Ok(SystemdSpec {
        launcher: unix(&launcher)?,
        program: unix(&program)?,
        config: super::config_file(settings).display().to_string(),
        prefix: probes::wine_prefix(),
        screen,
    })
}

/// The user's systemd unit folder, as Linux and as WINE name it.
fn units_dir() -> anyhow::Result<(String, PathBuf)> {
    let home = probes::linux_home().context(
        "WINE passed on no $HOME from Linux: use `hd2sm autostart install --dry-run` and copy the units to \
         ~/.config/systemd/user yourself",
    )?;
    Ok(autostart::units_dir(&home))
}

/// The screen a unit written now uses: Xvfb when asked for, else this desktop session's display.
fn screen(xvfb: bool) -> anyhow::Result<Screen> {
    if xvfb {
        return Ok(Screen::Xvfb(XVFB_DISPLAY));
    }
    match std::env::var("DISPLAY").ok().filter(|d| !d.is_empty()) {
        Some(display) => Ok(Screen::Desktop(display)),
        None => bail!(
            "this session has no DISPLAY: for a server without a desktop, use `hd2sm autostart install --xvfb`"
        ),
    }
}

fn print_commands(intro: &str, commands: &[String]) {
    println!("{intro}");
    for command in commands {
        println!("  {command}");
    }
}

pub async fn run(settings: &Settings, command: AutostartCommand) -> anyhow::Result<()> {
    match command {
        AutostartCommand::Status => status(settings).await,
        AutostartCommand::Install {
            user,
            dry_run,
            xvfb,
        } => {
            if user.is_some() {
                bail!(
                    "--user is for Windows: under WINE the units run as the Linux user who installs them"
                );
            }
            install(settings, dry_run, xvfb).await
        }
        AutostartCommand::Remove => {
            let (folder, _) = units_dir()?;
            print_commands(
                "Run these on Linux, as this user (hd2sm cannot from inside WINE); `--now` stops hd2sm \
                 cleanly, and the game servers keep running:",
                &autostart::systemd_removal(&folder),
            );
            Ok(())
        }
        AutostartCommand::Start => {
            print_commands(
                "Run this on Linux, as this user:",
                &[format!("systemctl --user start {UNIT}")],
            );
            Ok(())
        }
    }
}

async fn install(settings: &Settings, dry_run: bool, xvfb: bool) -> anyhow::Result<()> {
    let launcher = super::launcher()?;
    if !launcher.is_file() {
        bail!(
            "{} is missing: it comes with hd2sm.exe and runs it without a console window",
            launcher.display()
        );
    }
    let screen = screen(xvfb)?;
    let units = autostart::systemd_units(&spec(settings, screen.clone())?);
    let next = autostart::systemd_next_steps(&screen);
    if dry_run {
        for (name, text) in &units {
            println!("# ~/.config/systemd/user/{name}\n{text}");
        }
        print_commands("Then, on Linux:", &next);
        return Ok(());
    }
    let (folder, dir) = units_dir()?;
    std::fs::create_dir_all(&dir).with_context(|| format!("cannot make {folder}"))?;
    for (name, text) in &units {
        std::fs::write(dir.join(name), text)
            .with_context(|| format!("cannot write {folder}/{name}"))?;
    }
    let names: Vec<&str> = units.iter().map(|(name, _)| *name).collect();
    super::audit(
        settings,
        "host.autostart_install",
        json!({ "units": names, "folder": folder, "xvfb": xvfb }),
    )
    .await;
    println!("Wrote {} to {folder}.", names.join(" and "));
    if !xvfb && dir.join(XVFB_UNIT).exists() {
        println!(
            "{XVFB_UNIT} from an earlier `--xvfb` install is still there and no longer used: \
             `systemctl --user disable --now {XVFB_UNIT}` and delete it."
        );
    }
    print_commands(
        "Run these on Linux, as this user (hd2sm cannot from inside WINE):",
        &next,
    );
    Ok(())
}

async fn status(settings: &Settings) -> anyhow::Result<()> {
    let answers = crate::stop::api_answers(settings.api_bind).await;
    let (folder, dir) = units_dir()?;
    match std::fs::read_to_string(dir.join(UNIT)) {
        Err(_) => println!(
            "Unit:      none in {folder} (hd2sm does not start with the machine; `hd2sm autostart install` \
             writes it)"
        ),
        Ok(text) => {
            println!("Unit:      {folder}/{UNIT}");
            let here = spec(settings, Screen::Xvfb(XVFB_DISPLAY))
                .map(|spec| autostart::unit_runs(&text, &spec))
                .unwrap_or(false);
            if !here {
                println!(
                    "           it runs another install or config file: `hd2sm autostart install` here \
                     replaces it"
                );
            }
            println!(
                "Enabled:   `systemctl --user status {UNIT}` says (hd2sm cannot ask systemd from inside WINE)"
            );
        }
    }
    if answers {
        println!("hd2sm run: answering on {}", settings.api_bind);
    } else {
        println!("hd2sm run: not answering on {}", settings.api_bind);
    }
    Ok(())
}

/// The doctor check under WINE: whether this install has its systemd unit.
pub async fn check(settings: &Settings) -> Check {
    let name = "Start with the machine";
    let (folder, dir) = match units_dir() {
        Ok(found) => found,
        Err(error) => return Check::new("hd2sm", name, Status::Unknown, format!("{error:#}")),
    };
    match std::fs::read_to_string(dir.join(UNIT)) {
        Err(_) => Check::new(
            "hd2sm",
            name,
            Status::Warning,
            "no systemd unit: hd2sm does not start with the machine",
        )
        .fix("hd2sm autostart install (with --xvfb without a desktop), then the systemctl commands it prints"),
        Ok(text) => {
            let here = spec(settings, Screen::Xvfb(XVFB_DISPLAY))
                .map(|spec| autostart::unit_runs(&text, &spec))
                .unwrap_or(false);
            if here {
                Check::new(
                    "hd2sm",
                    name,
                    Status::Ok,
                    format!(
                        "systemd unit {folder}/{UNIT} (whether it is enabled: `systemctl --user is-enabled {UNIT}`)"
                    ),
                )
            } else {
                Check::new(
                    "hd2sm",
                    name,
                    Status::Warning,
                    format!("{folder}/{UNIT} runs another install or config file"),
                )
                .fix("hd2sm autostart install (replaces it)")
            }
        }
    }
}
