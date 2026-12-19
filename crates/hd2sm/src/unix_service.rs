//! `hd2sm setup` and `hd2sm doctor` on Linux and FreeBSD (`docs/07-operator-guide.md` §3): hd2sm as a
//! system service, a systemd unit or an rc.d script, with directions for its account, folders, firewall
//! and the GameSpy names. Setup writes the service file into hd2sm's own data folder, prints what to
//! run and where each step stands; `--apply`, as root, makes the changes (`crate::unix_setup`).
//!
//! On Windows the game servers need a desktop session, so hd2sm starts at logon (`crate::autostart`).
//! The port's server on these systems uses stdin and stdout for its console, so hd2sm can run from boot
//! as a service, as an account of its own.
//!
//! `hd2sm run` manages the port's server here (`hd2sm_unix::UnixHost`), over the management protocol,
//! and seals stored passwords with a key in the data folder (`hd2sm_unix::KeyFileSealer`), which doctor
//! checks is the account's alone.
//!
//! The account must reach hd2sm, its config file and its folders: setup and doctor say what stops it
//! (`hd2sm_unix::access`), such as an install in `/root`. Commands run as root are refused once the data
//! folder is the account's ([`refuse_root`]): what they made there would shut the service out.

use std::path::{Path, PathBuf};

use anyhow::bail;
use hd2sm_core::doctor::{Check, GAMESPY_NAMES, Status, hosts_check};
use hd2sm_core::host::LAN_PORT;
use hd2sm_core::model::{ExeKind, GamePort};

use crate::base_commands::same_or_inside;
use crate::config::Settings;

/// The service's name, and the file names.
pub const SERVICE: &str = "hd2sm";
/// The account the service runs as without `[setup] account`.
const DEFAULT_ACCOUNT: &str = "hd2sm";
/// Where the GameSpy names go.
const HOSTS_FILE: &str = "/etc/hosts";
/// What to do about an install the account cannot reach.
const MOVE: &str = "move hd2sm, its config file and its folders to a folder every account may enter, such as \
                    /usr/local/hd2sm (not /root or a private home folder), and run hd2sm setup again from there";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceOs {
    Linux,
    FreeBsd,
}

impl ServiceOs {
    /// The system this hd2sm was built for, if it is one of these.
    pub fn current() -> Option<Self> {
        if cfg!(target_os = "linux") {
            Some(Self::Linux)
        } else if cfg!(target_os = "freebsd") {
            Some(Self::FreeBsd)
        } else {
            None
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Linux => "Linux",
            Self::FreeBsd => "FreeBSD",
        }
    }

    /// root and its group, as `chown` takes them.
    #[cfg_attr(not(unix), allow(dead_code))]
    pub fn root_group(self) -> &'static str {
        match self {
            Self::Linux => "root:root",
            Self::FreeBsd => "root:wheel",
        }
    }

    /// Where the service file is installed.
    pub fn installed_path(self) -> &'static str {
        match self {
            Self::Linux => "/etc/systemd/system/hd2sm.service",
            Self::FreeBsd => "/usr/local/etc/rc.d/hd2sm",
        }
    }

    fn file_name(self) -> &'static str {
        match self {
            Self::Linux => "hd2sm.service",
            Self::FreeBsd => "hd2sm",
        }
    }
}

/// What the service file names: this hd2sm, its config file, its folders and its account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Service {
    pub exe: PathBuf,
    pub config: PathBuf,
    pub data: PathBuf,
    /// The data folder, and the instances and mods folders where they are not inside it.
    pub folders: Vec<PathBuf>,
    pub account: String,
}

impl Service {
    pub fn new(settings: &Settings) -> Self {
        let exe = std::env::current_exe()
            .and_then(std::fs::canonicalize)
            .unwrap_or_else(|_| PathBuf::from("/usr/local/bin/hd2sm"));
        let absolute = |path: &Path| std::path::absolute(path).unwrap_or_else(|_| path.into());
        let data = absolute(&settings.data_dir);
        let mut folders = vec![data.clone()];
        for dir in [&settings.instances_dir, &settings.mods_dir] {
            let dir = absolute(dir);
            if !folders.iter().any(|folder| same_or_inside(&dir, folder)) {
                folders.push(dir);
            }
        }
        Self {
            exe,
            config: absolute(&settings.config_file),
            data,
            folders,
            account: settings
                .setup
                .account
                .clone()
                .unwrap_or_else(|| DEFAULT_ACCOUNT.to_owned()),
        }
    }

    /// The paths and the account as they go into a service file: refused if one would need quoting,
    /// which neither file type takes well (an rc script's arguments are split by the shell).
    fn plain(&self) -> Result<(), String> {
        let plain = |text: &str| {
            !text.is_empty()
                && !text.chars().any(|c| {
                    c.is_whitespace() || c.is_control() || "\"'`$\\;&|<>(){}*?[]#~%".contains(c)
                })
        };
        for (what, path) in [
            ("hd2sm itself", &self.exe),
            ("the config file", &self.config),
        ] {
            let text = path.to_string_lossy();
            if !plain(&text) {
                return Err(format!(
                    "the path of {what} ({text}) has spaces or other characters a service file would \
                     need quoted: move it to a plain path such as /usr/local/bin or /usr/local/etc/hd2sm"
                ));
            }
        }
        if !plain(&self.account) {
            return Err(format!(
                "the account name {:?} ([setup] account) is not a plain name",
                self.account
            ));
        }
        Ok(())
    }

    /// The service file for `os`.
    pub fn file(&self, os: ServiceOs) -> Result<String, String> {
        self.plain()?;
        Ok(match os {
            ServiceOs::Linux => self.systemd_unit(),
            ServiceOs::FreeBsd => self.rc_script(),
        })
    }

    fn systemd_unit(&self) -> String {
        let Self {
            exe,
            config,
            account,
            ..
        } = self;
        let (exe, config) = (exe.display(), config.display());
        format!(
            "\
# hd2sm as a systemd service, written by `hd2sm setup` for this installation.
# Install it as /etc/systemd/system/hd2sm.service, then: systemctl daemon-reload; systemctl enable --now hd2sm
[Unit]
Description=hd2sm, Hidden & Dangerous 2 server manager
Wants=network-online.target
After=network-online.target

[Service]
Type=simple
User={account}
Group={account}
ExecStart={exe} --config {config} run
# hd2sm run stops on SIGINT as on Ctrl+C: the sites close and the last metrics are stored.
KillSignal=SIGINT
TimeoutStopSec=90
# Only hd2sm itself is stopped: the game servers keep running, and the next start takes them over.
KillMode=process
Restart=on-failure
RestartSec=10
# What hd2sm and the servers write is theirs alone: the servers write their join passwords.
UMask=0077
NoNewPrivileges=yes

[Install]
WantedBy=multi-user.target
"
        )
    }

    fn rc_script(&self) -> String {
        let Self {
            exe,
            config,
            account,
            ..
        } = self;
        let (exe, config) = (exe.display(), config.display());
        format!(
            "\
#!/bin/sh
#
# hd2sm as an rc.d service, written by `hd2sm setup` for this installation.
# Install it as /usr/local/etc/rc.d/hd2sm (mode 555), then: sysrc hd2sm_enable=YES; service hd2sm start
#
# PROVIDE: hd2sm
# REQUIRE: LOGIN NETWORKING
# KEYWORD: shutdown
#
# hd2sm_enable (bool): YES to start hd2sm with the system. Default: NO.
# hd2sm_user (str):    the account hd2sm runs as. Default: {account}.
# hd2sm_config (str):  its config file. Default: {config}.

. /etc/rc.subr

name=hd2sm
rcvar=hd2sm_enable

load_rc_config $name

: ${{hd2sm_enable:=\"NO\"}}
: ${{hd2sm_user:=\"{account}\"}}
: ${{hd2sm_config:=\"{config}\"}}
# What hd2sm and the servers write is theirs alone: the servers write their join passwords.
: ${{hd2sm_umask:=\"077\"}}

# daemon(8) keeps hd2sm running: it starts it again 10 s after it ends, and passes the stop's SIGTERM on.
# Only hd2sm itself is stopped: the game servers keep running, and the next start takes them over.
# What hd2sm prints, such as why it could not start, goes to syslog (/var/log/messages), tagged hd2sm.
pidfile=\"/var/run/${{name}}/daemon.pid\"
command=\"/usr/sbin/daemon\"
command_args=\"-f -S -T ${{name}} -r -R 10 -P ${{pidfile}} -t ${{name}} {exe} --config ${{hd2sm_config}} run\"
start_precmd=\"hd2sm_prestart\"

hd2sm_prestart()
{{
\tinstall -d -o \"${{hd2sm_user}}\" -m 755 \"/var/run/${{name}}\"
}}

run_rc_command \"$1\"
"
        )
    }
}

/// `hd2sm setup` on Linux and FreeBSD: the directions, the service file written into the data folder,
/// and where each step stands (`crate::unix_setup`); with `make_changes`, the changes, as root. The
/// firewall must let in the stored `servers`' ports.
pub fn setup(
    settings: &Settings,
    make_changes: bool,
    servers: &[hd2sm_store::ServerRecord],
    lan: &[hd2sm_core::model::ServerId],
) -> anyhow::Result<()> {
    let Some(os) = ServiceOs::current() else {
        bail!(
            "hd2sm setup knows Windows, Linux and FreeBSD; on this system, see docs/07-operator-guide.md"
        );
    };
    let service = Service::new(settings);
    let blocked = setup_obstacles(&service);
    let written = match service.file(os) {
        Ok(text) => {
            let path = service.data.join("setup").join(os.file_name());
            let saved = std::fs::create_dir_all(service.data.join("setup"))
                .and_then(|()| std::fs::write(&path, &text))
                .and_then(|()| give_to_data_owner(&service.data, &path));
            match saved {
                Ok(()) => Ok(path),
                Err(error) => Err((
                    format!("could not write {}: {error}", path.display()),
                    Some(text),
                )),
            }
        }
        Err(why) => Err((why, None)),
    };
    print!("{}", directions(os, settings, &service, &written, &blocked));
    if make_changes && !blocked.is_empty() {
        bail!(
            "hd2sm setup --apply changes nothing while the account cannot reach this installation: \
             move it first (see \"First\" above)"
        );
    }
    #[cfg(unix)]
    {
        let setup = crate::unix_setup::Setup {
            os,
            settings,
            service: &service,
            openings: crate::unix_firewall::wanted(settings, servers, lan),
        };
        crate::unix_setup::run_steps(&setup, make_changes)
    }
    #[cfg(not(unix))]
    {
        let _ = (servers, lan);
        if make_changes {
            bail!("hd2sm setup --apply works on Windows, Linux and FreeBSD");
        }
        Ok(())
    }
}

/// Run as root, gives what setup wrote in the data folder (its `setup` folder and `file`) to the data
/// folder's owner, so files root made there do not shut hd2sm's account out.
fn give_to_data_owner(data: &Path, file: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    if hd2sm_unix::access::effective_uid() == 0 {
        use std::os::unix::fs::MetadataExt;
        let owner = std::fs::metadata(data)?;
        if owner.uid() != 0 {
            for path in [data.join("setup").as_path(), file] {
                std::os::unix::fs::chown(path, Some(owner.uid()), Some(owner.gid()))?;
            }
        }
    }
    let _ = (data, file);
    Ok(())
}

/// The service file's place, or why there is none (and its text, if it could not be written).
type Written = Result<PathBuf, (String, Option<String>)>;

/// What stops the account reaching this installation, for the directions: hd2sm, its config file and
/// the folders above its own folders (which the steps make and hand to it).
#[cfg(unix)]
fn setup_obstacles(service: &Service) -> Vec<String> {
    let account = hd2sm_unix::access::Account::lookup(&service.account)
        .ok()
        .flatten();
    obstacles(service, account.as_ref(), false)
        .into_iter()
        .map(|(what, blocked)| format!("{what}: {blocked}"))
        .collect()
}

#[cfg(not(unix))]
fn setup_obstacles(_: &Service) -> Vec<String> {
    Vec::new()
}

/// What stops `account` (`None`: not made yet) reaching hd2sm, its config file and its folders, with
/// what each is. A folder itself is left out unless `folders_themselves`: the steps make it its own.
#[cfg(unix)]
fn obstacles(
    service: &Service,
    account: Option<&hd2sm_unix::access::Account>,
    folders_themselves: bool,
) -> Vec<(String, hd2sm_unix::access::Blocked)> {
    use hd2sm_unix::access::{Need, blocked};
    let files = [
        ("hd2sm itself".to_owned(), &service.exe, Need::Run),
        ("its config file".to_owned(), &service.config, Need::Read),
    ];
    let folders = service.folders.iter().map(|folder| {
        (
            format!("the folder {}", folder.display()),
            folder,
            Need::Write,
        )
    });
    files
        .into_iter()
        .chain(folders)
        .filter_map(|(what, path, need)| {
            blocked(path, account, need)
                .filter(|found| folders_themselves || need != Need::Write || found.path != *path)
                .map(|found| (what, found))
        })
        .collect()
}

/// `command` run as `account`, for root to type.
fn run_as(os: Option<ServiceOs>, account: &str, command: &[String]) -> String {
    let command = command
        .iter()
        .map(|arg| shell_quote(arg))
        .collect::<Vec<_>>()
        .join(" ");
    match os {
        Some(ServiceOs::Linux) => format!("runuser -u {account} -- {command}"),
        Some(ServiceOs::FreeBsd) => format!("su -m {account} -c {}", shell_quote(&command)),
        None => format!("sudo -u {account} -- {command}"),
    }
}

/// `text` as one word for sh: as it is if it is plain, else in single quotes.
pub fn shell_quote(text: &str) -> String {
    if !text.is_empty()
        && text
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "/._-=:@,+".contains(c))
    {
        text.to_owned()
    } else {
        format!("'{}'", text.replace('\'', "'\\''"))
    }
}

fn directions(
    os: ServiceOs,
    settings: &Settings,
    service: &Service,
    written: &Written,
    blocked: &[String],
) -> String {
    let Service {
        account, folders, ..
    } = service;
    let mut out = String::new();
    let mut say = |text: String| {
        out.push_str(&text);
        out.push('\n');
    };
    let folder_list = folders
        .iter()
        .map(|f| f.display().to_string())
        .collect::<Vec<_>>()
        .join(" ");
    let name = os.name();
    say(format!(
        "hd2sm setup on {name}: run these steps as root, or hd2sm setup --apply as root to have them made."
    ));
    say(String::new());
    say(format!(
        "On {name} hd2sm runs the port's dedicated server ({}, in each server's game folder) and manages it \
         over its management protocol. Stored passwords are sealed with a key in the data folder ({}): \
         keep a copy of it with the backups.",
        ExeKind::SabreSquadron.exe_file_name(),
        hd2sm_unix::KEY_FILE
    ));
    say(String::new());

    if !blocked.is_empty() {
        say(format!(
            "First: the account {account} cannot reach this installation, so the service could not start:"
        ));
        for line in blocked {
            say(format!("   - {line}"));
        }
        say(format!("   To fix: {MOVE}."));
        say(String::new());
    }

    say(format!("1. An account for hd2sm (not root): {account}"));
    say(match os {
        ServiceOs::Linux => format!(
            "   useradd --system --user-group --home-dir {} --shell /usr/sbin/nologin {account}",
            service.data.display()
        ),
        ServiceOs::FreeBsd => format!(
            "   pw useradd {account} -d {} -s /usr/sbin/nologin -c \"hd2sm\"",
            service.data.display()
        ),
    });
    say(
        "   Set [setup] account in hd2sm.toml to use another name, then run hd2sm setup again."
            .to_owned(),
    );
    say(String::new());

    say("2. Its folders, for it alone (the servers write their join passwords there):".to_owned());
    say(format!(
        "   install -d -m 700 -o {account} -g {account} {folder_list}"
    ));
    say(format!("   chown -R {account}:{account} {folder_list}"));
    say(format!(
        "   It reads its config file too: {}",
        service.config.display()
    ));
    say(String::new());

    let file = os.installed_path();
    match (os, written) {
        (_, Ok(path)) => {
            say(format!(
                "3. Start with the system: the {} is written to {}",
                match os {
                    ServiceOs::Linux => "systemd unit",
                    ServiceOs::FreeBsd => "rc.d script",
                },
                path.display()
            ));
            match os {
                ServiceOs::Linux => {
                    say(format!("   install -m 644 {} {file}", path.display()));
                    say("   systemctl daemon-reload".to_owned());
                    say("   systemctl enable --now hd2sm".to_owned());
                    say(
                        "   Status: systemctl status hd2sm. Log: journalctl -u hd2sm, and the daily files in \
                         the data folder's logs."
                            .to_owned(),
                    );
                }
                ServiceOs::FreeBsd => {
                    say(format!("   install -m 555 {} {file}", path.display()));
                    say("   sysrc hd2sm_enable=YES".to_owned());
                    say("   service hd2sm start".to_owned());
                    say(
                        "   Status: service hd2sm status. Log: /var/log/messages (why it could not start), and \
                         the daily files in the data folder's logs."
                            .to_owned(),
                    );
                }
            }
            say(
                "   Stopping hd2sm leaves the game servers running; the next start takes them over."
                    .to_owned(),
            );
        }
        (_, Err((why, text))) => {
            say(format!("3. Start with the system: no service file: {why}"));
            if let Some(text) = text {
                say(format!("   Save this as {file}:"));
                say(String::new());
                say(text.clone());
            }
        }
    }
    say(String::new());

    say("4. Firewall: let in".to_owned());
    say(format!(
        "   - each server's UDP ports, its game port to the game port + {} (UDP {}-{} for a LAN server);",
        GamePort::QUERY_OFFSET,
        LAN_PORT,
        LAN_PORT + 1
    ));
    let mut listeners = Vec::new();
    if !settings.admin.bind.ip().is_loopback() {
        listeners.push(("admin", settings.admin.bind.port()));
    }
    if let Some(public) = &settings.public
        && !public.bind.ip().is_loopback()
    {
        listeners.push(("public", public.bind.port()));
    }
    for (site, port) in &listeners {
        say(format!("   - TCP {port}, the {site} site;"));
    }
    say(
        "   - nothing for the management connections: hd2sm reaches each server on this computer."
            .to_owned(),
    );
    say(match os {
        ServiceOs::Linux => {
            "   With ufw, for a server on 11001: ufw allow 11001:11004/udp".to_owned()
        }
        ServiceOs::FreeBsd => {
            "   With pf, for a server on 11001: pass in proto udp to port 11001:11004".to_owned()
        }
    });
    say(String::new());

    say(format!("5. GameSpy names, in {HOSTS_FILE}:"));
    match settings.setup.gamespy_host {
        Some(address) => say(format!("   {address} {}", GAMESPY_NAMES.join(" "))),
        None => say(
            "   set [setup] gamespy_host in hd2sm.toml to the community master's address, and hd2sm setup \
             prints the line to add."
                .to_owned(),
        ),
    }
    say(String::new());

    say(format!(
        "6. hd2sm's other commands (server, user, base, backup and the rest) run as {account}, so what they \
         write stays its own; as root they are refused once the data folder is {account}'s. For example:"
    ));
    say(format!(
        "   {}",
        run_as(
            Some(os),
            account,
            &[
                service.exe.display().to_string(),
                "--config".to_owned(),
                service.config.display().to_string(),
                "user".to_owned(),
                "create".to_owned(),
                "alice".to_owned(),
                "--admin".to_owned(),
            ]
        )
    ));
    say(String::new());
    say("Then: hd2sm doctor".to_owned());
    out
}

/// Refuses a command run as root when the data folder belongs to another account (hd2sm's, set up as
/// the directions say): a database, log or backup root made there would shut the service out of it.
/// `setup`, `doctor` and `stop` are left to run: they make nothing there that the account needs.
#[cfg(unix)]
pub fn refuse_root(settings: &Settings, command: &crate::cli::Command) -> anyhow::Result<()> {
    use std::os::unix::fs::MetadataExt;

    use crate::cli::Command;

    if matches!(
        command,
        Command::Setup { .. } | Command::Doctor | Command::Stop
    ) || hd2sm_unix::access::effective_uid() != 0
    {
        return Ok(());
    }
    let Ok(metadata) = std::fs::metadata(&settings.data_dir) else {
        return Ok(());
    };
    if metadata.uid() == 0 {
        return Ok(());
    }
    let owner = hd2sm_unix::access::Account::lookup(&metadata.uid().to_string())
        .ok()
        .flatten()
        .map_or_else(|| metadata.uid().to_string(), |account| account.name);
    let exe = std::env::current_exe()
        .and_then(std::fs::canonicalize)
        .map_or_else(|_| "hd2sm".to_owned(), |exe| exe.display().to_string());
    let config =
        std::path::absolute(&settings.config_file).unwrap_or_else(|_| settings.config_file.clone());
    let mut line = vec![exe, "--config".to_owned(), config.display().to_string()];
    let mut args = std::env::args_os()
        .skip(1)
        .map(|arg| arg.to_string_lossy().into_owned());
    while let Some(arg) = args.next() {
        if arg == "--config" {
            args.next();
        } else if !arg.starts_with("--config=") {
            line.push(arg);
        }
    }
    bail!(
        "this is root, and hd2sm's data folder {} belongs to {owner}: what root made there would shut \
         hd2sm out of it. Run the command as {owner}:\n  {}",
        settings.data_dir.display(),
        run_as(ServiceOs::current(), &owner, &line)
    );
}

/// The account's checks: that it exists, reaches hd2sm, its config file and its folders, and can write
/// what is in them.
#[cfg(unix)]
fn account_checks(service: &Service, settings: &Settings) -> Vec<Check> {
    use hd2sm_unix::access::{Account, not_writable};

    const REACH: &str = "Account's access";
    const FILES: &str = "Files in its folders";
    let account = match Account::lookup(&service.account) {
        Ok(Some(account)) => account,
        Ok(None) => {
            return vec![
                Check::new(
                    "hd2sm",
                    REACH,
                    Status::Warning,
                    format!(
                        "there is no account named {}: the service runs hd2sm as it",
                        service.account
                    ),
                )
                .fix("hd2sm setup prints the steps to make it"),
            ];
        }
        Err(error) => {
            return vec![Check::new(
                "hd2sm",
                REACH,
                Status::Unknown,
                format!("cannot look up the account {}: {error}", service.account),
            )];
        }
    };
    let name = &account.name;
    let folder_list = service
        .folders
        .iter()
        .map(|folder| folder.display().to_string())
        .collect::<Vec<_>>()
        .join(" ");
    let give = format!("chown -R {name}:{name} {folder_list}");
    let more = |count: usize| match count {
        0 | 1 => String::new(),
        n => format!(" (and {} more)", n - 1),
    };

    let found = obstacles(service, Some(&account), true);
    let reach = match found.first() {
        None => Check::new(
            "hd2sm",
            REACH,
            Status::Ok,
            format!("{name} can run hd2sm, read its config file and write in its folders"),
        ),
        Some((what, blocked)) => Check::new(
            "hd2sm",
            REACH,
            Status::Problem,
            format!("{name} cannot reach {what}: {blocked}{}", more(found.len())),
        )
        .fix(if service.folders.contains(&blocked.path) {
            give.clone()
        } else {
            MOVE.to_owned()
        }),
    };

    const LIMIT: usize = 20;
    let absolute = |path: &Path| std::path::absolute(path).unwrap_or_else(|_| path.into());
    let (instances, mods) = (
        absolute(&settings.instances_dir),
        absolute(&settings.mods_dir),
    );
    // The data folder a few folders down; the instances' and mods' own folders only: they hold game
    // files, linked from base installs that may be another account's.
    let skip = [service.data.join("setup"), instances.clone(), mods.clone()];
    let mut files = not_writable(&service.data, &account, 3, &skip, LIMIT);
    for folder in [&instances, &mods] {
        files.extend(not_writable(folder, &account, 0, &[], LIMIT));
    }
    let files_check = match files.first() {
        None => Check::new(
            "hd2sm",
            FILES,
            Status::Ok,
            format!("{name} can write what is in them"),
        ),
        Some(first) => Check::new(
            "hd2sm",
            FILES,
            Status::Problem,
            format!(
                "{name} cannot write {}{}: made by another account, such as root running an hd2sm command",
                first.display(),
                more(files.len())
            ),
        )
        .fix(format!("{give}, and run hd2sm's commands as {name}")),
    };
    vec![reach, files_check]
}

/// The key stored passwords are sealed with: there or still to be made, and the account's alone.
fn key_check(path: &Path) -> Check {
    const NAME: &str = "Key for stored passwords";
    match std::fs::metadata(path) {
        Ok(metadata) => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = metadata.permissions().mode() & 0o777;
                if mode & 0o077 != 0 {
                    return Check::new(
                        "hd2sm",
                        NAME,
                        Status::Problem,
                        format!(
                            "{} can be read by other accounts (mode {mode:o}); hd2sm refuses it",
                            path.display()
                        ),
                    )
                    .fix(format!("chmod 600 {}", path.display()));
                }
            }
            let _ = metadata;
            Check::new(
                "hd2sm",
                NAME,
                Status::Ok,
                format!("{}: keep a copy with the backups", path.display()),
            )
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Check::new(
            "hd2sm",
            NAME,
            Status::Ok,
            format!("{}: made at the first start", path.display()),
        ),
        Err(error) => Check::new(
            "hd2sm",
            NAME,
            Status::Unknown,
            format!("{}: {error}", path.display()),
        ),
    }
}

/// `hd2sm doctor`'s host checks on Linux and FreeBSD, for the stored `servers` (the firewall must let
/// their ports in). The caller reads the servers: [`crate::doctor::HostDoctor`] from a database it
/// opens only to read, as doctor is often run as root.
pub async fn checks(
    settings: &Settings,
    servers: &[hd2sm_store::ServerRecord],
    lan: &[hd2sm_core::model::ServerId],
) -> Vec<Check> {
    let os = ServiceOs::current();
    let system = os.map_or("this system", ServiceOs::name);
    let mut checks = vec![key_check(&settings.data_dir.join(hd2sm_unix::KEY_FILE))];
    #[cfg(unix)]
    {
        let service = Service::new(settings);
        let settings = settings.clone();
        checks.extend(
            tokio::task::spawn_blocking(move || account_checks(&service, &settings))
                .await
                .unwrap_or_default(),
        );
    }
    checks.push(crate::doctor::data_folder_check(settings).await);
    checks.extend(crate::doctor::admin_checks(settings));
    checks.push(match std::fs::read(HOSTS_FILE) {
        Ok(bytes) => {
            let mut check = hosts_check(
                &String::from_utf8_lossy(&bytes),
                settings.setup.gamespy_host,
            );
            if check.fix.is_some() {
                check.fix = Some(match settings.setup.gamespy_host {
                    Some(address) => format!(
                        "give the names {address} in {HOSTS_FILE}: {address} {}",
                        GAMESPY_NAMES.join(" ")
                    ),
                    None => {
                        "set [setup] gamespy_host in hd2sm.toml to the community master's address; \
                             hd2sm setup then prints the line for /etc/hosts"
                            .to_owned()
                    }
                });
            }
            check
        }
        Err(error) => Check::new(
            "network",
            "GameSpy names in the hosts file",
            Status::Unknown,
            format!("{HOSTS_FILE}: {error}"),
        ),
    });
    let openings = crate::unix_firewall::wanted(settings, servers, lan);
    checks.push(
        tokio::task::spawn_blocking(move || crate::unix_firewall::check(&openings))
            .await
            .unwrap_or_else(|error| {
                Check::new("network", "Firewall", Status::Unknown, error.to_string())
            }),
    );
    checks.push(match os {
        Some(os) => {
            let service = Service::new(settings);
            let installed = std::fs::read_to_string(os.installed_path()).ok();
            let enabled = tokio::task::spawn_blocking(move || enabled(os))
                .await
                .unwrap_or_else(|error| Err(error.to_string()));
            service_check(os, &service, installed.as_deref(), enabled)
        }
        None => Check::new(
            "hd2sm",
            "Start with the system",
            Status::Unknown,
            format!("not checked on {system}"),
        ),
    });
    checks
}

/// Whether hd2sm's account can read each base install (`(name, folder)`): instances are built from its
/// files, as that account.
#[cfg(unix)]
pub fn base_checks(settings: &Settings, bases: &[(String, PathBuf)]) -> Vec<Check> {
    use hd2sm_unix::access::{Account, Need, blocked};

    let service = Service::new(settings);
    let Ok(Some(account)) = Account::lookup(&service.account) else {
        return Vec::new();
    };
    let protected_hardlinks = std::fs::read_to_string("/proc/sys/fs/protected_hardlinks")
        .is_ok_and(|value| value.trim() == "1");
    bases
        .iter()
        .flat_map(|(name, folder)| {
            let title = format!("{name} readable");
            match blocked(folder, Some(&account), Need::Run) {
                None => vec![
                    Check::new(
                        "hd2sm",
                        &title,
                        Status::Ok,
                        format!("{} can read {}", account.name, folder.display()),
                    ),
                    link_check(&LinkInputs {
                        name,
                        folder,
                        account: &account.name,
                        files: count_base_files(folder, account.uid),
                        protected_hardlinks,
                        root_group: ServiceOs::current().map_or("root", ServiceOs::root_group),
                    }),
                ],
                Some(found) => vec![Check::new(
                    "hd2sm",
                    &title,
                    Status::Problem,
                    format!(
                        "{} cannot read the base install {}: {found}; instances cannot be built from it",
                        account.name,
                        folder.display()
                    ),
                )
                .fix(format!(
                    "move it to a folder every account may enter (such as /usr/local/hd2sm/games), then \
                     as {0}: hd2sm base remove {name}; hd2sm base add {name} <new folder>",
                    account.name
                ))],
            }
        })
        .collect()
}

/// A base install's files, as hard links see them: instances link only read-only files (a link to a
/// writable one would let a server change the base, and every instance, through it), and Linux with
/// `fs.protected_hardlinks` lets an account link only files it owns.
#[cfg_attr(not(unix), allow(dead_code))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BaseFiles {
    pub total: usize,
    /// Files with any write bit.
    pub writable: usize,
    /// Read-only files that hd2sm's account owns (it could make them writable again).
    pub own: usize,
    /// Read-only files that another account owns.
    pub others: usize,
}

/// Counts the files under `folder` (links not followed) for [`link_check`].
#[cfg(unix)]
fn count_base_files(folder: &Path, uid: u32) -> BaseFiles {
    use std::os::unix::fs::MetadataExt;

    fn walk(path: &Path, uid: u32, files: &mut BaseFiles) {
        let Ok(metadata) = std::fs::symlink_metadata(path) else {
            return;
        };
        if metadata.is_dir() {
            for entry in std::fs::read_dir(path).into_iter().flatten().flatten() {
                walk(&entry.path(), uid, files);
            }
        } else if metadata.is_file() {
            files.total += 1;
            if metadata.mode() & 0o222 != 0 {
                files.writable += 1;
            } else if metadata.uid() == uid {
                files.own += 1;
            } else {
                files.others += 1;
            }
        }
    }
    let mut files = BaseFiles::default();
    walk(folder, uid, &mut files);
    files
}

#[cfg_attr(not(unix), allow(dead_code))]
pub struct LinkInputs<'a> {
    pub name: &'a str,
    pub folder: &'a Path,
    pub account: &'a str,
    pub files: BaseFiles,
    /// Linux's `fs.protected_hardlinks` is on.
    pub protected_hardlinks: bool,
    /// `root` and its group, for the `chown` in a fix.
    pub root_group: &'a str,
}

#[cfg_attr(not(unix), allow(dead_code))]
/// Whether instances built from a base install get hard links to its files or copies of them.
pub fn link_check(inputs: &LinkInputs<'_>) -> Check {
    let LinkInputs {
        name,
        folder,
        account,
        files,
        protected_hardlinks,
        root_group,
    } = *inputs;
    let title = format!("{name} links");
    let path = shell_quote(&folder.display().to_string());
    let read_only = format!("chmod -R a-w,a+rX {path}");
    let rebuild =
        "then rebuild its servers' instances (hd2sm instance build <server>, as hd2sm's account)";
    if files.writable > 0 {
        let check = Check::new(
            "hd2sm",
            &title,
            Status::Warning,
            format!(
                "{} of its {} files can be written, so instances get copies of them: hd2sm links only \
                 read-only files, so that a server cannot change the base install through a link",
                files.writable, files.total
            ),
        );
        return check.fix(if protected_hardlinks {
            format!(
                "as root: {read_only} && chown -R {account} {path} (Linux's fs.protected_hardlinks lets \
                 hd2sm link only its own files); {rebuild}. Or leave them copies"
            )
        } else {
            format!("as root: chown -R {root_group} {path} && {read_only}; {rebuild}")
        });
    }
    if protected_hardlinks && files.others > 0 {
        return Check::new(
            "hd2sm",
            &title,
            Status::Warning,
            format!(
                "{} of its {} files are not {account}'s, and Linux (fs.protected_hardlinks) lets an \
                 account link only its own files: instances get copies of them",
                files.others, files.total
            ),
        )
        .fix(format!(
            "leave them copies (safer: no server can change them), or as root: chown -R {account} \
             {path}; {rebuild}"
        ));
    }
    if files.own > 0 && !protected_hardlinks {
        return Check::new(
            "hd2sm",
            &title,
            Status::Warning,
            format!(
                "hard links, but {} of its files are {account}'s: a server, running as {account}, could \
                 make them writable again and change every instance through its links",
                files.own
            ),
        )
        .fix(format!("as root: chown -R {root_group} {path}"));
    }
    Check::new(
        "hd2sm",
        &title,
        Status::Ok,
        if files.own > 0 {
            format!(
                "hard links: its files are read-only and {account}'s (Linux links only an account's own \
                 files)"
            )
        } else {
            format!("hard links: its files are read-only and not {account}'s")
        },
    )
}

/// Whether the service starts with the system: `systemctl is-enabled`, or `sysrc` for `hd2sm_enable`.
fn enabled(os: ServiceOs) -> Result<bool, String> {
    let (program, args): (&str, &[&str]) = match os {
        ServiceOs::Linux => ("systemctl", &["is-enabled", SERVICE]),
        ServiceOs::FreeBsd => ("sysrc", &["-n", "hd2sm_enable"]),
    };
    let output = std::process::Command::new(program)
        .args(args)
        .output()
        .map_err(|error| format!("cannot run {program}: {error}"))?;
    let answer = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    Ok(match os {
        // `is-enabled` prints the state and fails for any other than enabled.
        ServiceOs::Linux => answer == "enabled",
        // `sysrc -n` fails for a variable that is not set: not enabled. rc.subr's checkyesno.
        ServiceOs::FreeBsd => {
            output.status.success()
                && ["yes", "true", "on", "1"].contains(&answer.to_ascii_lowercase().as_str())
        }
    })
}

/// The check, from the installed file's text (`None`: no file) and whether it is enabled.
fn service_check(
    os: ServiceOs,
    service: &Service,
    installed: Option<&str>,
    enabled: Result<bool, String>,
) -> Check {
    let name = "Start with the system";
    let path = os.installed_path();
    let Some(text) = installed else {
        return Check::new(
            "hd2sm",
            name,
            Status::Warning,
            format!("no {path}: hd2sm does not start again after the computer restarts"),
        )
        .fix("hd2sm setup writes the service file and says how to install it");
    };
    let exe = service.exe.to_string_lossy();
    if !text.contains(exe.as_ref()) {
        return Check::new(
            "hd2sm",
            name,
            Status::Warning,
            format!("{path} does not run this hd2sm ({exe})"),
        )
        .fix("hd2sm setup writes one for this installation; install it in place of the old one");
    }
    let enable = match os {
        ServiceOs::Linux => "systemctl enable hd2sm",
        ServiceOs::FreeBsd => "sysrc hd2sm_enable=YES",
    };
    match enabled {
        Ok(true) => Check::new("hd2sm", name, Status::Ok, format!("{path}, enabled")),
        Ok(false) => Check::new(
            "hd2sm",
            name,
            Status::Warning,
            format!("{path} is installed but not enabled"),
        )
        .fix(enable),
        Err(error) => Check::new(
            "hd2sm",
            name,
            Status::Unknown,
            format!("{path} is installed; {error}"),
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn instances_link_only_read_only_files_hd2sm_may_link() {
        let check = |files: BaseFiles, protected_hardlinks: bool| {
            link_check(&LinkInputs {
                name: "default",
                folder: Path::new("/usr/local/HD2"),
                account: "hd2sm",
                files,
                protected_hardlinks,
                root_group: "root:wheel",
            })
        };
        let files = |writable, own, others| BaseFiles {
            total: writable + own + others,
            writable,
            own,
            others,
        };

        let writable = check(files(589, 0, 0), false);
        assert_eq!(writable.status, Status::Warning);
        assert!(
            writable
                .detail
                .starts_with("589 of its 589 files can be written"),
            "{}",
            writable.detail
        );
        assert!(
            writable.fix.as_deref().unwrap().starts_with(
                "as root: chown -R root:wheel /usr/local/HD2 && chmod -R a-w,a+rX /usr/local/HD2;"
            ),
            "{:?}",
            writable.fix
        );
        let on_linux = check(files(1, 0, 588), true);
        assert!(
            on_linux
                .fix
                .unwrap()
                .contains("chown -R hd2sm /usr/local/HD2")
        );

        let theirs = check(files(0, 0, 589), true);
        assert_eq!(theirs.status, Status::Warning);
        assert!(theirs.detail.contains("fs.protected_hardlinks"));
        assert_eq!(check(files(0, 0, 589), false).status, Status::Ok);

        let own = check(files(0, 589, 0), false);
        assert_eq!(own.status, Status::Warning);
        assert!(own.detail.contains("could make them writable again"));
        assert_eq!(check(files(0, 589, 0), true).status, Status::Ok);
    }

    fn service() -> Service {
        Service {
            exe: PathBuf::from("/usr/local/bin/hd2sm"),
            config: PathBuf::from("/usr/local/etc/hd2sm/hd2sm.toml"),
            data: PathBuf::from("/var/db/hd2sm"),
            folders: vec![PathBuf::from("/var/db/hd2sm"), PathBuf::from("/srv/hd2")],
            account: "hd2sm".into(),
        }
    }

    #[test]
    fn the_systemd_unit_runs_this_hd2sm_and_leaves_the_servers_running() {
        let unit = service().file(ServiceOs::Linux).unwrap();
        assert!(unit.contains(
            "\nExecStart=/usr/local/bin/hd2sm --config /usr/local/etc/hd2sm/hd2sm.toml run\n"
        ));
        assert!(unit.contains("\nUser=hd2sm\n"));
        assert!(unit.contains("\nKillMode=process\n"));
        assert!(unit.contains("\nKillSignal=SIGINT\n"));
        assert!(unit.contains("\nWantedBy=multi-user.target\n"));
    }

    #[test]
    fn the_rc_script_runs_this_hd2sm_through_daemon() {
        let script = service().file(ServiceOs::FreeBsd).unwrap();
        assert!(script.starts_with("#!/bin/sh\n"));
        assert!(script.contains("\n# PROVIDE: hd2sm\n"));
        assert!(script.contains(": ${hd2sm_user:=\"hd2sm\"}\n"));
        assert!(script.contains(": ${hd2sm_config:=\"/usr/local/etc/hd2sm/hd2sm.toml\"}\n"));
        assert!(script.contains(
            "command_args=\"-f -S -T ${name} -r -R 10 -P ${pidfile} -t ${name} /usr/local/bin/hd2sm --config ${hd2sm_config} run\"\n"
        ));
        assert!(
            script.contains("\n\tinstall -d -o \"${hd2sm_user}\" -m 755 \"/var/run/${name}\"\n")
        );
        assert!(script.ends_with("run_rc_command \"$1\"\n"));
    }

    #[test]
    fn paths_that_need_quoting_are_refused() {
        let mut spaced = service();
        spaced.exe = PathBuf::from("/home/me/hd2 sm/hd2sm");
        let error = spaced.file(ServiceOs::FreeBsd).unwrap_err();
        assert!(error.contains("hd2sm itself"), "{error}");
        let mut odd = service();
        odd.account = "hd2sm; rm".into();
        assert!(odd.file(ServiceOs::Linux).is_err());
    }

    #[test]
    fn the_check_says_what_is_missing() {
        let s = service();
        let unit = s.file(ServiceOs::Linux).unwrap();
        let missing = service_check(ServiceOs::Linux, &s, None, Ok(false));
        assert_eq!(missing.status, Status::Warning);
        assert!(missing.fix.unwrap().contains("hd2sm setup"));
        let off = service_check(ServiceOs::Linux, &s, Some(&unit), Ok(false));
        assert_eq!(off.fix.as_deref(), Some("systemctl enable hd2sm"));
        let on = service_check(ServiceOs::Linux, &s, Some(&unit), Ok(true));
        assert_eq!(on.status, Status::Ok);
        let other = service_check(ServiceOs::FreeBsd, &s, Some("command_args=..."), Ok(true));
        assert_eq!(other.status, Status::Warning);
        assert!(other.detail.contains("does not run this hd2sm"));
        let unknown = service_check(ServiceOs::FreeBsd, &s, Some(&unit), Err("no sysrc".into()));
        assert_eq!(unknown.status, Status::Unknown);
    }

    #[test]
    fn the_directions_name_the_account_folders_and_file() {
        let s = service();
        let settings = Settings::parse("", Path::new("/usr/local/etc/hd2sm/hd2sm.toml")).unwrap();
        let written: Written = Ok(PathBuf::from("/var/db/hd2sm/setup/hd2sm"));
        let text = directions(ServiceOs::FreeBsd, &settings, &s, &written, &[]);
        assert!(text.contains("pw useradd hd2sm -d /var/db/hd2sm"), "{text}");
        assert!(!text.contains("First:"));
        assert!(text.contains(
            "   su -m hd2sm -c '/usr/local/bin/hd2sm --config /usr/local/etc/hd2sm/hd2sm.toml user create alice --admin'\n"
        ), "{text}");
        assert!(text.contains("install -d -m 700 -o hd2sm -g hd2sm /var/db/hd2sm /srv/hd2"));
        assert!(
            text.contains("install -m 555 /var/db/hd2sm/setup/hd2sm /usr/local/etc/rc.d/hd2sm")
        );
        assert!(text.contains(&format!(
            "hd2sm runs the port's dedicated server ({}",
            ExeKind::SabreSquadron.exe_file_name()
        )));
        assert!(text.contains("(hd2sm.key)"));
        let failed: Written = Err(("could not write it".into(), Some("[Unit]\n".into())));
        let text = directions(ServiceOs::Linux, &settings, &s, &failed, &[]);
        assert!(
            text.contains("Save this as /etc/systemd/system/hd2sm.service:"),
            "{text}"
        );
        assert!(text.contains("[Unit]"));
        assert!(text.contains(
            "   runuser -u hd2sm -- /usr/local/bin/hd2sm --config /usr/local/etc/hd2sm/hd2sm.toml user create alice --admin\n"
        ), "{text}");

        let blocked =
            ["hd2sm itself: it cannot enter /root (mode 750, owner 0, group 0)".to_owned()];
        let text = directions(ServiceOs::FreeBsd, &settings, &s, &written, &blocked);
        assert!(text.contains(
            "First: the account hd2sm cannot reach this installation, so the service could not start:\n   \
             - hd2sm itself: it cannot enter /root (mode 750, owner 0, group 0)\n   To fix: move hd2sm"
        ), "{text}");
    }

    #[test]
    fn commands_for_root_to_type_are_quoted_for_sh() {
        let line = ["/opt/hd2sm/hd2sm", "server", "add", "it's mine"].map(String::from);
        assert_eq!(
            run_as(Some(ServiceOs::Linux), "hd2sm", &line),
            "runuser -u hd2sm -- /opt/hd2sm/hd2sm server add 'it'\\''s mine'"
        );
        assert_eq!(
            run_as(Some(ServiceOs::FreeBsd), "hd2sm", &line[..3]),
            "su -m hd2sm -c '/opt/hd2sm/hd2sm server add'"
        );
        assert_eq!(shell_quote(""), "''");
        assert_eq!(
            shell_quote("--role=server_operator@alpha"),
            "--role=server_operator@alpha"
        );
    }

    #[cfg(unix)]
    #[test]
    fn an_install_the_account_cannot_enter_is_found() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};

        use hd2sm_unix::access::Account;

        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        let owner = std::fs::metadata(dir.path()).unwrap();
        let stranger = Account {
            name: "hd2sm".into(),
            uid: owner.uid().wrapping_add(4242),
            gids: vec![],
        };
        if hd2sm_unix::access::blocked(dir.path(), Some(&stranger), hd2sm_unix::access::Need::Read)
            .is_some()
        {
            eprintln!("skipped: the temporary folder is closed to others");
            return;
        }
        let root = dir.path().join("root");
        let install = root.join("hd2sm");
        let data = install.join("data");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(install.join("hd2sm"), b"").unwrap();
        std::fs::write(install.join("hd2sm.toml"), b"").unwrap();
        std::fs::set_permissions(
            install.join("hd2sm"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o750)).unwrap();
        let service = Service {
            exe: install.join("hd2sm"),
            config: install.join("hd2sm.toml"),
            data: data.clone(),
            folders: vec![data.clone()],
            account: "hd2sm".into(),
        };

        let found = obstacles(&service, Some(&stranger), false);
        let what: Vec<_> = found.iter().map(|(what, _)| what.as_str()).collect();
        assert_eq!(
            what,
            [
                "hd2sm itself",
                "its config file",
                &format!("the folder {}", data.display())
            ]
        );
        assert!(found.iter().all(|(_, blocked)| blocked.path == root));

        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(obstacles(&service, Some(&stranger), false).is_empty());
        // The data folder itself is not the stranger's: the steps hand it over, doctor says so.
        let found = obstacles(&service, Some(&stranger), true);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].1.path, data);
    }
}
