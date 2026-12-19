//! `hd2sm setup` and `hd2sm doctor` on Linux and FreeBSD (`docs/07-operator-guide.md` §3): hd2sm as a
//! system service, a systemd unit or an rc.d script, with directions for its account, folders, firewall
//! and the GameSpy names. Setup writes the service file into hd2sm's own data folder and prints what to
//! run; it changes nothing on the system itself (there is no `--apply` here yet).
//!
//! On Windows the game servers need a desktop session, so hd2sm starts at logon (`crate::autostart`).
//! The port's server on these systems uses stdin and stdout for its console, so hd2sm can run from boot
//! as a service, as an account of its own.
//!
//! `hd2sm run` manages the port's server here (`hd2sm_unix::UnixHost`), over the management protocol,
//! and seals stored passwords with a key in the data folder (`hd2sm_unix::KeyFileSealer`), which doctor
//! checks is the account's alone.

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
pidfile=\"/var/run/${{name}}/daemon.pid\"
command=\"/usr/sbin/daemon\"
command_args=\"-f -r -R 10 -P ${{pidfile}} -t ${{name}} {exe} --config ${{hd2sm_config}} run\"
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

/// `hd2sm setup` on Linux and FreeBSD: the directions, and the service file written into the data
/// folder.
pub fn setup(settings: &Settings, make_changes: bool) -> anyhow::Result<()> {
    let Some(os) = ServiceOs::current() else {
        bail!(
            "hd2sm setup knows Windows, Linux and FreeBSD; on this system, see docs/07-operator-guide.md"
        );
    };
    let service = Service::new(settings);
    let written = match service.file(os) {
        Ok(text) => {
            let path = service.data.join("setup").join(os.file_name());
            let saved = std::fs::create_dir_all(service.data.join("setup"))
                .and_then(|()| std::fs::write(&path, &text));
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
    print!("{}", directions(os, settings, &service, &written));
    if make_changes {
        bail!(
            "hd2sm setup --apply makes no changes on {} yet: follow the steps above",
            os.name()
        );
    }
    Ok(())
}

/// The service file's place, or why there is none (and its text, if it could not be written).
type Written = Result<PathBuf, (String, Option<String>)>;

fn directions(os: ServiceOs, settings: &Settings, service: &Service, written: &Written) -> String {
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
        "hd2sm setup on {name}: nothing is changed here; run these steps as root."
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
                        "   Status: service hd2sm status. Log: the daily files in the data folder's logs."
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
    say("Then: hd2sm doctor".to_owned());
    out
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

/// `hd2sm doctor`'s checks on Linux and FreeBSD. They leave the database alone: doctor is often run as
/// root, and files SQLite or the sealer made for root would shut hd2sm's own account out.
pub async fn checks(settings: &Settings) -> Vec<Check> {
    let os = ServiceOs::current();
    let system = os.map_or("this system", ServiceOs::name);
    let mut checks = vec![key_check(&settings.data_dir.join(hd2sm_unix::KEY_FILE))];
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
    checks.push(Check::new(
        "network",
        "Firewall",
        Status::Unknown,
        format!("not checked on {system}: hd2sm setup lists the ports to let in"),
    ));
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
            "command_args=\"-f -r -R 10 -P ${pidfile} -t ${name} /usr/local/bin/hd2sm --config ${hd2sm_config} run\"\n"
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
        let text = directions(ServiceOs::FreeBsd, &settings, &s, &written);
        assert!(text.contains("pw useradd hd2sm -d /var/db/hd2sm"), "{text}");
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
        let text = directions(ServiceOs::Linux, &settings, &s, &failed);
        assert!(
            text.contains("Save this as /etc/systemd/system/hd2sm.service:"),
            "{text}"
        );
        assert!(text.contains("[Unit]"));
    }
}
