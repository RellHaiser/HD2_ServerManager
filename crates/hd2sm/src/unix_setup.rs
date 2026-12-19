//! `hd2sm setup` on Linux and FreeBSD, after its directions: what is done and what is still needed, and
//! with `--apply` (as root) the changes themselves, each looked at again afterwards:
//!
//! 1. hd2sm's account (`useradd`, `pw useradd`);
//! 2. the GameSpy names in `/etc/hosts`, when `[setup] gamespy_host` is set (the old file kept in the data
//!    folder's `setup` folder);
//! 3. the firewall: `ufw allow` for what ufw does not let in yet; pf's rules and firewalld's zones are
//!    left to the administrator, with the rules to add;
//! 4. the data, instances and mods folders, made, closed to others (mode 700) and given to the account.
//!    Files with more than one link are left alone: they are base install and mod library files linked
//!    into instances, which must stay their owner's;
//! 5. the service: the systemd unit or rc.d script installed, enabled, and started (or restarted when it
//!    changed).
//!
//! An installation the account cannot reach (unpacked in `/root`, say) is not changed: it has to move.

use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::Path;
#[cfg(test)]
use std::path::PathBuf;
use std::process::{Command, Stdio};

use anyhow::bail;
use hd2sm_core::setup::hosts_with_gamespy;
use hd2sm_unix::access::{Account, effective_uid};

use crate::config::Settings;
use crate::unix_firewall::{Opening, covered, pf_rule, ufw_command};
use crate::unix_service::{Service, ServiceOs};

/// Where a step stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    Done(String),
    Needed(String),
    /// Left to the administrator, with why or what to do.
    Skipped(String),
    Unknown(String),
}

impl State {
    fn label(&self) -> &'static str {
        match self {
            Self::Done(_) => "ok",
            Self::Needed(_) => "change",
            Self::Skipped(_) => "skipped",
            Self::Unknown(_) => "unknown",
        }
    }

    fn detail(&self) -> &str {
        match self {
            Self::Done(text) | Self::Needed(text) | Self::Skipped(text) | Self::Unknown(text) => {
                text
            }
        }
    }
}

/// What a needed step would change.
#[derive(Debug, Clone)]
enum Change {
    MakeAccount,
    WriteHosts(Vec<u8>),
    Ufw(Vec<Opening>),
    OwnFolders,
    InstallService { text: String, changed: bool },
}

struct Step {
    title: &'static str,
    state: State,
    change: Option<Change>,
}

impl Step {
    fn new(title: &'static str, state: State) -> Self {
        Self {
            title,
            state,
            change: None,
        }
    }

    fn needed(title: &'static str, what: String, change: Change) -> Self {
        Self {
            title,
            state: State::Needed(what),
            change: Some(change),
        }
    }
}

/// What setup works with.
pub struct Setup<'a> {
    pub os: ServiceOs,
    pub settings: &'a Settings,
    pub service: &'a Service,
    /// What the firewall must let in (`crate::unix_firewall::wanted`).
    pub openings: Vec<Opening>,
}

impl Setup<'_> {
    fn plan(&self) -> Vec<Step> {
        let account = Account::lookup(&self.service.account).ok().flatten();
        let mut steps = vec![self.account_step(account.as_ref())];
        steps.push(self.hosts_step());
        steps.push(self.firewall_step());
        steps.push(self.folders_step(account.as_ref()));
        steps.push(self.service_step());
        steps
    }

    fn account_step(&self, account: Option<&Account>) -> Step {
        let name = &self.service.account;
        match account {
            Some(account) => Step::new(
                "Account",
                State::Done(format!("{name} (uid {})", account.uid)),
            ),
            None => Step::needed(
                "Account",
                format!("make {name}, with no shell and its home the data folder"),
                Change::MakeAccount,
            ),
        }
    }

    fn hosts_step(&self) -> Step {
        const TITLE: &str = "GameSpy names in /etc/hosts";
        let Some(address) = self.settings.setup.gamespy_host else {
            return Step::new(
                TITLE,
                State::Skipped(
                    "[setup] gamespy_host is not set, and hd2sm does not guess the master's address"
                        .into(),
                ),
            );
        };
        match std::fs::read(HOSTS) {
            Err(error) => Step::new(TITLE, State::Unknown(format!("{HOSTS}: {error}"))),
            Ok(bytes) => match hosts_with_gamespy(&bytes, address) {
                None => Step::new(TITLE, State::Done(format!("mapped to {address}"))),
                Some(edit) => {
                    let taken = match edit.taken_out {
                        0 => String::new(),
                        1 => "; 1 other entry for them taken out".to_owned(),
                        n => format!("; {n} other entries for them taken out"),
                    };
                    Step::needed(
                        TITLE,
                        format!(
                            "map them to {address}{taken} (the old file is kept in {})",
                            self.service.data.join("setup").display()
                        ),
                        Change::WriteHosts(edit.bytes),
                    )
                }
            },
        }
    }

    fn firewall_step(&self) -> Step {
        const TITLE: &str = "Firewall";
        let list = |openings: &[&Opening]| {
            openings
                .iter()
                .map(|o| format!("{}/{} ({})", o.ports(), o.proto.name(), o.what))
                .collect::<Vec<_>>()
                .join(", ")
        };
        if !self.settings.setup.firewall {
            return Step::new(
                TITLE,
                State::Skipped("[setup] firewall = false: hd2sm makes no firewall rules".into()),
            );
        }
        match self.os {
            ServiceOs::Linux => match crate::unix_firewall::ufw() {
                Some(Err(check)) => Step::new(TITLE, State::Unknown(check.detail)),
                Some(Ok((true, allowed))) => {
                    let missing: Vec<&Opening> = self
                        .openings
                        .iter()
                        .filter(|o| !covered(o, &allowed))
                        .collect();
                    if missing.is_empty() {
                        Step::new(TITLE, State::Done("ufw lets in what is needed".into()))
                    } else {
                        Step::needed(
                            TITLE,
                            format!("let in {} with ufw", list(&missing)),
                            Change::Ufw(missing.into_iter().cloned().collect()),
                        )
                    }
                }
                Some(Ok((false, _))) | None => Step::new(
                    TITLE,
                    State::Skipped(
                        "ufw is not on; with another firewall, let in what hd2sm doctor lists"
                            .into(),
                    ),
                ),
            },
            ServiceOs::FreeBsd => {
                let check = crate::unix_firewall::check(&self.openings);
                let state = match check.status {
                    hd2sm_core::doctor::Status::Ok => State::Done(check.detail),
                    hd2sm_core::doctor::Status::Unknown => State::Unknown(check.detail),
                    _ => State::Skipped(format!(
                        "{}; hd2sm leaves /etc/pf.conf to you: add {}, then pfctl -f /etc/pf.conf",
                        check.detail,
                        self.openings
                            .iter()
                            .map(pf_rule)
                            .collect::<Vec<_>>()
                            .join("; ")
                    )),
                };
                Step::new(TITLE, state)
            }
        }
    }

    fn folders_step(&self, account: Option<&Account>) -> Step {
        const TITLE: &str = "Folders";
        let list = folder_list(self.service);
        let Some(account) = account else {
            return Step::needed(
                TITLE,
                format!("make {list}, for {} alone", self.service.account),
                Change::OwnFolders,
            );
        };
        let mut foreign = 0;
        let mut open = Vec::new();
        for folder in &self.service.folders {
            match std::fs::metadata(folder) {
                Ok(metadata) => {
                    if metadata.mode() & 0o077 != 0 {
                        open.push(folder.display().to_string());
                    }
                    foreign += count_foreign(folder, account.uid);
                }
                Err(_) => foreign += 1,
            }
        }
        if foreign == 0 && open.is_empty() {
            return Step::new(
                TITLE,
                State::Done(format!("{list}: {}'s alone", account.name)),
            );
        }
        let mut what = Vec::new();
        if foreign > 0 {
            what.push(format!(
                "give {foreign} files and folders to {}",
                account.name
            ));
        }
        if !open.is_empty() {
            what.push(format!("close {} to other accounts", open.join(", ")));
        }
        Step::needed(TITLE, what.join("; "), Change::OwnFolders)
    }

    fn service_step(&self) -> Step {
        const TITLE: &str = "Service";
        let text = match self.service.file(self.os) {
            Ok(text) => text,
            Err(why) => return Step::new(TITLE, State::Unknown(why)),
        };
        let path = self.os.installed_path();
        let installed = std::fs::read_to_string(path).ok();
        let changed = installed.as_deref() != Some(text.as_str());
        let enabled = service_enabled(self.os);
        let running = service_running(self.os);
        if !changed && enabled && running {
            return Step::new(TITLE, State::Done(format!("{path}, enabled and running")));
        }
        let mut what = Vec::new();
        match &installed {
            None => what.push(format!("install {path}")),
            Some(_) if changed => what.push(format!("replace {path} with this installation's")),
            Some(_) => {}
        }
        if !enabled {
            what.push("enable it".into());
        }
        what.push(if running {
            "restart it (the game servers keep running)".into()
        } else {
            "start it".into()
        });
        Step::needed(
            TITLE,
            what.join(", "),
            Change::InstallService { text, changed },
        )
    }

    fn make(&self, change: &Change) -> Result<String, String> {
        let account = &self.service.account;
        match change {
            Change::MakeAccount => {
                let home = self.service.data.display().to_string();
                match self.os {
                    ServiceOs::Linux => run(
                        "useradd",
                        &[
                            "--system",
                            "--user-group",
                            "--home-dir",
                            &home,
                            "--no-create-home",
                            "--shell",
                            "/usr/sbin/nologin",
                            account,
                        ],
                    ),
                    ServiceOs::FreeBsd => run(
                        "pw",
                        &[
                            "useradd",
                            account,
                            "-d",
                            &home,
                            "-s",
                            "/usr/sbin/nologin",
                            "-c",
                            "hd2sm",
                        ],
                    ),
                }?;
                Ok(format!("made {account}"))
            }
            Change::WriteHosts(bytes) => {
                let setup = self.service.data.join("setup");
                std::fs::create_dir_all(&setup).map_err(|e| e.to_string())?;
                let stamp = jiff::Timestamp::now().strftime("%Y%m%d-%H%M%S");
                let kept = setup.join(format!("hosts-{stamp}Z.txt"));
                std::fs::copy(HOSTS, &kept).map_err(|e| format!("keeping {HOSTS}: {e}"))?;
                write_in_place(Path::new(HOSTS), bytes)?;
                Ok(format!("written; the old file is {}", kept.display()))
            }
            Change::Ufw(openings) => {
                for opening in openings {
                    let args = ufw_command(opening);
                    let args: Vec<&str> = args.iter().skip(1).map(String::as_str).collect();
                    run("ufw", &args)?;
                }
                Ok(format!("{} rules added", openings.len()))
            }
            Change::OwnFolders => {
                let account = Account::lookup(account)
                    .map_err(|e| e.to_string())?
                    .ok_or_else(|| format!("there is no account {account}"))?;
                let gid = account.gids.first().copied().unwrap_or(account.uid);
                let mut given = 0;
                for folder in &self.service.folders {
                    std::fs::create_dir_all(folder)
                        .map_err(|e| format!("making {}: {e}", folder.display()))?;
                    std::fs::set_permissions(folder, std::fs::Permissions::from_mode(0o700))
                        .map_err(|e| format!("closing {}: {e}", folder.display()))?;
                    given += give(folder, account.uid, gid)
                        .map_err(|e| format!("giving {} away: {e}", folder.display()))?;
                }
                Ok(format!(
                    "{given} files and folders given to {}",
                    account.name
                ))
            }
            Change::InstallService { text, changed } => {
                let path = Path::new(self.os.installed_path());
                if *changed {
                    write_in_place(path, text.as_bytes())?;
                    let mode = match self.os {
                        ServiceOs::Linux => 0o644,
                        ServiceOs::FreeBsd => 0o555,
                    };
                    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
                        .map_err(|e| e.to_string())?;
                }
                let running = service_running(self.os);
                match self.os {
                    ServiceOs::Linux => {
                        run("systemctl", &["daemon-reload"])?;
                        run("systemctl", &["enable", crate::unix_service::SERVICE])?;
                        let verb = if running && *changed {
                            "restart"
                        } else {
                            "start"
                        };
                        run("systemctl", &[verb, crate::unix_service::SERVICE])?;
                    }
                    ServiceOs::FreeBsd => {
                        run("sysrc", &["hd2sm_enable=YES"])?;
                        if !running {
                            run("service", &[crate::unix_service::SERVICE, "start"])?;
                        } else if *changed {
                            run("service", &[crate::unix_service::SERVICE, "restart"])?;
                        }
                    }
                }
                Ok("installed, enabled and running".into())
            }
        }
    }
}

const HOSTS: &str = "/etc/hosts";

fn folder_list(service: &Service) -> String {
    service
        .folders
        .iter()
        .map(|f| f.display().to_string())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Replaces a file's contents in place, keeping its owner and mode.
fn write_in_place(path: &Path, bytes: &[u8]) -> Result<(), String> {
    std::fs::write(path, bytes).map_err(|e| format!("writing {}: {e}", path.display()))
}

/// Files and folders under `folder` (itself included) that `uid` does not own. Links are not followed,
/// and files with more than one link are not counted (see [`give`]).
fn count_foreign(folder: &Path, uid: u32) -> usize {
    let mut count = 0;
    walk(folder, &mut |_, metadata| {
        if metadata.uid() != uid {
            count += 1;
        }
    });
    count
}

/// Gives `folder` and everything under it to `uid`:`gid`: not links, and not files with more than one
/// link (base install and mod library files linked into instances, which stay their owner's and
/// read-only). How many changed.
fn give(folder: &Path, uid: u32, gid: u32) -> std::io::Result<usize> {
    let mut given = 0;
    let mut failed = None;
    walk(folder, &mut |path, metadata| {
        if metadata.uid() != uid || metadata.gid() != gid {
            match std::os::unix::fs::chown(path, Some(uid), Some(gid)) {
                Ok(()) => given += 1,
                Err(error) => failed = Some(error),
            }
        }
    });
    match failed {
        Some(error) => Err(error),
        None => Ok(given),
    }
}

fn walk(path: &Path, visit: &mut dyn FnMut(&Path, &std::fs::Metadata)) {
    let Ok(metadata) = std::fs::symlink_metadata(path) else {
        return;
    };
    if metadata.file_type().is_symlink() {
        return;
    }
    if metadata.is_dir() {
        visit(path, &metadata);
        if let Ok(entries) = std::fs::read_dir(path) {
            for entry in entries.flatten() {
                walk(&entry.path(), visit);
            }
        }
    } else if metadata.nlink() == 1 {
        visit(path, &metadata);
    }
}

fn run(program: &str, args: &[&str]) -> Result<(), String> {
    let output = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run {program}: {e}"))?;
    if output.status.success() {
        Ok(())
    } else {
        let said = String::from_utf8_lossy(&output.stderr);
        Err(format!(
            "{program} {} failed: {}",
            args.join(" "),
            said.trim()
        ))
    }
}

fn quiet(program: &str, args: &[&str]) -> bool {
    Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

fn service_enabled(os: ServiceOs) -> bool {
    match os {
        ServiceOs::Linux => quiet(
            "systemctl",
            &["is-enabled", "--quiet", crate::unix_service::SERVICE],
        ),
        ServiceOs::FreeBsd => Command::new("sysrc")
            .args(["-n", "hd2sm_enable"])
            .output()
            .is_ok_and(|out| {
                out.status.success()
                    && ["yes", "true", "on", "1"].contains(
                        &String::from_utf8_lossy(&out.stdout)
                            .trim()
                            .to_ascii_lowercase()
                            .as_str(),
                    )
            }),
    }
}

fn service_running(os: ServiceOs) -> bool {
    match os {
        ServiceOs::Linux => quiet(
            "systemctl",
            &["is-active", "--quiet", crate::unix_service::SERVICE],
        ),
        ServiceOs::FreeBsd => quiet("service", &[crate::unix_service::SERVICE, "status"]),
    }
}

fn line(state: &State, title: &str) {
    println!("{:<8} {title}: {}", state.label(), state.detail());
}

/// Prints the plan; with `apply`, makes each needed change (as root), then prints where each step
/// stands afterwards. Fails if a change failed.
pub fn run_steps(setup: &Setup<'_>, apply: bool) -> anyhow::Result<()> {
    let steps = setup.plan();
    println!();
    for step in &steps {
        line(&step.state, step.title);
    }
    let needed = steps.iter().filter(|s| s.change.is_some()).count();
    if needed == 0 {
        println!("\nNothing to change.");
        return Ok(());
    }
    if !apply {
        println!(
            "\n{needed} change(s). Run hd2sm setup --apply as root to make them; each is looked at again \
             afterwards."
        );
        return Ok(());
    }
    if effective_uid() != 0 {
        bail!("hd2sm setup --apply changes the system: run it as root");
    }
    println!();
    let mut failed = 0;
    for step in &steps {
        let Some(change) = &step.change else {
            continue;
        };
        match setup.make(change) {
            Ok(done) => println!("{:<8} {}: {done}", "done", step.title),
            Err(error) => {
                failed += 1;
                println!("{:<8} {}: {error}", "failed", step.title);
            }
        }
    }
    println!();
    for step in setup.plan() {
        line(&step.state, step.title);
    }
    if failed > 0 {
        bail!("{failed} change(s) failed");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linked_files_are_left_to_their_owner() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let instance = data.join("instances").join("alpha");
        std::fs::create_dir_all(&instance).unwrap();
        let base = dir.path().join("base.dta");
        std::fs::write(&base, b"game").unwrap();
        std::fs::hard_link(&base, instance.join("base.dta")).unwrap();
        std::fs::write(instance.join("hd2sm_start.txt"), b"x").unwrap();
        std::os::unix::fs::symlink(&base, instance.join("link")).unwrap();

        let mut seen = Vec::new();
        walk(&data, &mut |path, _| {
            seen.push(path.strip_prefix(&data).unwrap().to_path_buf())
        });
        seen.sort();
        assert_eq!(
            seen,
            [
                PathBuf::new(),
                PathBuf::from("instances"),
                PathBuf::from("instances/alpha"),
                PathBuf::from("instances/alpha/hd2sm_start.txt"),
            ],
            "no linked file, no symbolic link"
        );

        let me = std::fs::metadata(&data).unwrap();
        assert_eq!(count_foreign(&data, me.uid()), 0);
        assert_eq!(count_foreign(&data, me.uid() + 1), 4);
        // Giving to oneself changes nothing that needs root.
        assert_eq!(give(&data, me.uid(), me.gid()).unwrap(), 0);
    }

    #[test]
    fn states_print_as_setup_prints_them() {
        assert_eq!(State::Needed("x".into()).label(), "change");
        assert_eq!(State::Skipped("why".into()).detail(), "why");
    }
}
