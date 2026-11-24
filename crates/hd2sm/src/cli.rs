//! Command line definition.

use std::path::{Path, PathBuf};

use hd2sm_win::probes::host_path;

use clap::{Parser, Subcommand, ValueEnum};

#[derive(Debug, Parser)]
#[command(
    name = "hd2sm",
    version,
    about = "Hidden & Dangerous 2 dedicated server manager"
)]
pub struct Cli {
    /// Bootstrap config file (data folder, listeners, log level) [default: hd2sm.toml in the current
    /// folder if there is one, else next to hd2sm.exe].
    #[arg(long, global = true, value_parser = host_path)]
    pub config: Option<PathBuf>,

    #[command(subcommand)]
    pub command: Command,
}

impl Cli {
    /// The config file: `--config`, else `hd2sm.toml` in the current folder if there is one, else next
    /// to `hd2sm.exe` (so commands run from anywhere use the installation's own data folder).
    pub fn config_file(&self) -> PathBuf {
        match &self.config {
            Some(file) => file.clone(),
            None => default_config(
                Path::new(CONFIG_FILE).is_file(),
                std::env::current_exe().ok().as_deref(),
            ),
        }
    }
}

const CONFIG_FILE: &str = "hd2sm.toml";

fn default_config(in_current_folder: bool, exe: Option<&Path>) -> PathBuf {
    match exe.and_then(Path::parent) {
        Some(dir) if !in_current_folder => dir.join(CONFIG_FILE),
        _ => PathBuf::from(CONFIG_FILE),
    }
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Supervise the servers in the foreground, with the loopback control API.
    Run,
    /// Register, list, start, stop and remove servers.
    #[command(subcommand)]
    Server(ServerCommand),
    /// Manage a server's profiles (game settings).
    #[command(subcommand)]
    Profile(ProfileCommand),
    /// Manage the ban list.
    #[command(subcommand)]
    Ban(BanCommand),
    /// Show the latest events of the event log, oldest first (the newest is printed last).
    Events {
        /// Only this server (its URL name).
        server: Option<String>,
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
    /// Back up the database and config (a zip in the data folder's `backups`) while hd2sm runs, or
    /// list the backups.
    #[command(args_conflicts_with_subcommands = true)]
    Backup {
        #[command(subcommand)]
        command: Option<BackupCommand>,
        /// File to write (default: `backups\manual-<date>-<time>.zip` in the data folder).
        #[arg(long, value_parser = host_path)]
        out: Option<PathBuf>,
    },
    /// Put a backup's database back (with `hd2sm run` stopped); what it replaces is backed up first.
    Restore {
        /// The backup (`.zip`).
        #[arg(value_parser = host_path)]
        file: PathBuf,
        /// Also restore `hd2sm.toml` and the exe profiles file from the backup.
        #[arg(long)]
        with_config: bool,
    },
    /// Ask a running `hd2sm run` to stop; the game servers keep running and are taken over at the
    /// next start.
    Stop,
    /// Check host prerequisites, ports, firewall rules and exe profiles (read-only).
    Doctor,
    /// What this computer needs for the game servers: DirectPlay, its IPv4 setting, the GameSpy hosts
    /// entries (setup.gamespy_host in hd2sm.toml), firewall rules, folder permissions. Shows the changes.
    Setup {
        /// Make the changes and check each again. Needs an elevated prompt (Run as administrator).
        #[arg(long)]
        apply: bool,
    },
    /// Start hd2sm when Windows starts: a Scheduled Task that runs `hd2sm run` when an account logs on.
    #[command(subcommand)]
    Autostart(AutostartCommand),
    /// Manage user accounts from the host.
    #[command(subcommand)]
    User(UserCommand),
    /// Import configuration from ServerManager or spectre.
    #[command(subcommand)]
    Import(ImportCommand),
    /// Register and check base installs: pristine game folders that instances are built from.
    #[command(subcommand)]
    Base(BaseCommand),
    /// Build and check servers' own game folders (instances) from base installs.
    #[command(subcommand)]
    Instance(InstanceCommand),
    /// Manage the mod library: mods and their versions.
    #[command(subcommand)]
    Mod(ModCommand),
}

#[derive(Debug, Subcommand)]
pub enum ModCommand {
    /// Add a version of a mod from a folder or a zip of its server files (paths as in the game folder).
    /// Unlike uploads through the admin site, programs and libraries are accepted here, and listed.
    Add {
        /// The mod's URL name: lower-case letters, digits and dashes.
        slug: String,
        version: String,
        /// A folder or a .zip.
        #[arg(value_parser = host_path)]
        source: PathBuf,
        /// What players need: `none`, `server` (the same files), a .zip of their own, or an https:// link.
        #[arg(long)]
        client: String,
        /// Needed for a new mod; for an existing one, changes its name.
        #[arg(long)]
        name: Option<String>,
        #[arg(long)]
        description: Option<String>,
        #[arg(long)]
        author: Option<String>,
        #[arg(long)]
        homepage: Option<String>,
        /// Notes on this version.
        #[arg(long, default_value = "")]
        notes: String,
    },
    List,
    /// A mod's details and versions.
    Show {
        slug: String,
    },
    /// Delete a version (or, without one, the whole mod) with its files.
    Remove {
        slug: String,
        version: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum InstanceCommand {
    /// Build (or rebuild) a stopped server's instance from its plan: hard links to the base install's
    /// files, then its mods in order; the server then runs from it.
    Build {
        /// The server's URL name.
        server: String,
        /// Choose (or change) the base install to build from.
        #[arg(long)]
        base: Option<String>,
        /// Copy every file instead of linking (uses the size again on disk).
        #[arg(long)]
        copy: bool,
    },
    /// Set the mods a server's instance is built with, in order (later ones replace earlier files):
    /// MOD@VERSION …, or `none`. Takes effect at the next build.
    Mods {
        server: String,
        #[arg(required = true)]
        mods: Vec<String>,
        /// Also choose (or change) the base install.
        #[arg(long)]
        base: Option<String>,
    },
    /// A server's plan, what was built, and the files more than one mod provides.
    Show { server: String },
    /// Re-read every file of a server's instance and compare it with its manifest (changes nothing).
    Verify { server: String },
    /// The servers' instances.
    List,
}

#[derive(Debug, Subcommand)]
pub enum BaseCommand {
    /// Register a game folder: every file is listed and hashed, and set read-only.
    Add {
        name: String,
        #[arg(value_parser = host_path)]
        folder: PathBuf,
        /// Leave the files' read-only attribute as it is.
        #[arg(long)]
        no_protect: bool,
    },
    List,
    /// Compare the folder with its manifest (changes nothing).
    Verify {
        name: String,
    },
    /// Record the folder as it is now.
    Rescan {
        name: String,
    },
    /// Forget a base install (its folder is left on disk).
    Remove {
        name: String,
        /// Clear the read-only attribute hd2sm set on its files.
        #[arg(long)]
        unprotect: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ExeArg {
    /// HD2DS_SabreSquadron.exe
    Sabre,
    /// HD2DS.exe
    Hd2,
}

#[derive(Debug, Subcommand)]
pub enum ServerCommand {
    /// Register a server, stopped: built from a base install (`--base`: its own instance and a first
    /// profile, as on the admin site), or run from a game folder (`--game-dir`: give it a profile).
    Add {
        /// URL name: lower-case letters, digits and dashes.
        slug: String,
        #[arg(long)]
        name: String,
        /// Game port; the server also uses port + 3 for status queries.
        #[arg(long)]
        port: u16,
        /// The base install to build its instance from.
        #[arg(
            long,
            conflicts_with = "game_dir",
            required_unless_present = "game_dir"
        )]
        base: Option<String>,
        /// The game folder holding the server exe.
        #[arg(long, value_parser = host_path)]
        game_dir: Option<PathBuf>,
        #[arg(long, value_enum, default_value = "sabre")]
        exe: ExeArg,
    },
    List,
    /// Set the server to run (the running hd2sm starts it within seconds).
    Start {
        slug: String,
    },
    /// Set the server to stop (gracefully).
    Stop {
        slug: String,
    },
    /// Delete a stopped server with its profiles, events, server bans and instance folder.
    Remove {
        slug: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum ProfileCommand {
    /// Print a profile file to start from.
    Template,
    /// Create or update a server's profile from a TOML file (matched by its `name`).
    Set {
        slug: String,
        #[arg(value_parser = host_path)]
        file: PathBuf,
        /// Also make it the profile the server runs (always for a server's first profile).
        #[arg(long)]
        activate: bool,
    },
    List {
        slug: String,
    },
    /// Make a profile the one the server runs.
    Activate {
        slug: String,
        name: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum BanCommand {
    /// Ban by IP, by name, or both.
    Add {
        /// Address, CIDR range or trailing wildcard (198.51.100.*).
        #[arg(long)]
        ip: Option<String>,
        #[arg(long)]
        name: Option<String>,
        /// Match names containing NAME (a clan tag, say) instead of the whole name.
        #[arg(long)]
        contains: bool,
        /// With both a name and an IP, require both.
        #[arg(long)]
        match_all: bool,
        #[arg(long)]
        reason: String,
        /// Ban on this server only (its URL name); global without.
        #[arg(long)]
        server: Option<String>,
        #[arg(long, conflicts_with_all = ["hours", "days", "until"])]
        minutes: Option<i64>,
        #[arg(long, conflicts_with_all = ["days", "until"])]
        hours: Option<i64>,
        #[arg(long, conflicts_with = "until")]
        days: Option<i64>,
        /// When the ban ends: RFC 3339 (2026-11-13T18:00:00Z) or local time (2026-11-13T18:00).
        #[arg(long)]
        until: Option<String>,
    },
    /// Make a timed ban end later (from now if it has already expired).
    Extend {
        id: i64,
        #[arg(long, conflicts_with_all = ["hours", "days"], required_unless_present_any = ["hours", "days"])]
        minutes: Option<i64>,
        #[arg(long, conflicts_with = "days")]
        hours: Option<i64>,
        #[arg(long)]
        days: Option<i64>,
    },
    /// Make a timed ban permanent.
    Permanent { id: i64 },
    List {
        /// active, expiring (ending within a day), expired, revoked or all.
        #[arg(long, default_value = "active")]
        status: String,
        #[arg(long)]
        search: Option<String>,
    },
    Revoke {
        id: i64,
        #[arg(long, default_value = "")]
        reason: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum BackupCommand {
    /// The backups in the data folder, oldest first.
    List,
}

#[derive(Debug, Subcommand)]
pub enum AutostartCommand {
    /// The task, and whether hd2sm answers.
    Status,
    /// Make (or replace) the task: `hd2sm run` with this config file, without a console window, when
    /// the account logs on, started again after an error.
    Install {
        /// The Windows account (default: the one running this). The task runs in its desktop session;
        /// no password is stored. Another account than your own needs an elevated prompt.
        #[arg(long)]
        user: Option<String>,
        /// Only show the task definition and whether Task Scheduler accepts it (under WINE: the systemd
        /// units and the commands to run).
        #[arg(long)]
        dry_run: bool,
        /// Under WINE on a Linux machine without a desktop: a headless screen (Xvfb) for the servers, in a
        /// unit of its own, started with the machine.
        #[arg(long)]
        xvfb: bool,
    },
    /// Remove the task (a running hd2sm keeps running: `hd2sm stop` stops it).
    Remove,
    /// Run the task now, without waiting for a logon.
    Start,
}

#[derive(Debug, Subcommand)]
pub enum UserCommand {
    /// Create an account and print a one-time link to set its password (valid 24 hours).
    Create {
        username: String,
        /// Make the account an installation admin (same as --role installation_admin).
        #[arg(long)]
        admin: bool,
        /// A role, as ROLE or ROLE@SERVER (repeatable). Roles: installation_admin, server_admin,
        /// server_operator, moderator, viewer. Without @SERVER a server role covers all servers.
        #[arg(long = "role", value_name = "ROLE[@SERVER]")]
        roles: Vec<String>,
    },
    /// List accounts with their roles.
    List,
    /// Replace an account's roles.
    Roles {
        username: String,
        #[arg(long = "role", value_name = "ROLE[@SERVER]")]
        roles: Vec<String>,
    },
    /// Print a new one-time link to set the account's password (earlier links stop working).
    Link {
        username: String,
    },
    /// Stop an account from signing in and end its sessions.
    Disable {
        username: String,
    },
    Enable {
        username: String,
    },
    Delete {
        username: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum ImportCommand {
    /// Import a ServerManager `config.txt` (Windows-1252).
    #[command(name = "servermanager")]
    ServerManager {
        #[arg(value_parser = host_path)]
        path: PathBuf,
        /// Show what would be created without writing anything.
        #[arg(long)]
        dry_run: bool,
    },
    /// Import a spectre `hd2_server_config.json`.
    Spectre {
        #[arg(value_parser = host_path)]
        path: PathBuf,
        /// Show what would be created without writing anything.
        #[arg(long)]
        dry_run: bool,
    },
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn cli_definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn parses_server_add() {
        let cli = Cli::try_parse_from([
            "hd2sm",
            "server",
            "add",
            "coop",
            "--name",
            "Coop #1",
            "--port",
            "11001",
            "--game-dir",
            "D:/hd2/coop",
        ])
        .expect("valid command line");
        assert!(matches!(
            cli.command,
            Command::Server(ServerCommand::Add {
                port: 11001,
                exe: ExeArg::Sabre,
                ..
            })
        ));
        assert_eq!(cli.config, None);
        let built = Cli::try_parse_from([
            "hd2sm", "server", "add", "coop", "--name", "Coop", "--port", "11001", "--base",
            "Vanilla",
        ])
        .expect("from a base install");
        assert!(matches!(
            built.command,
            Command::Server(ServerCommand::Add {
                base: Some(_),
                game_dir: None,
                ..
            })
        ));
        for args in [vec!["--base", "Vanilla", "--game-dir", "D:/x"], vec![]] {
            let mut line = vec![
                "hd2sm", "server", "add", "coop", "--name", "Coop", "--port", "11001",
            ];
            line.extend(args.iter());
            assert!(Cli::try_parse_from(line).is_err(), "{args:?}");
        }
    }

    #[test]
    fn ban_lengths_are_exclusive() {
        let ok = Cli::try_parse_from([
            "hd2sm",
            "ban",
            "add",
            "--ip",
            "198.51.100.7",
            "--reason",
            "x",
            "--hours",
            "2",
        ]);
        assert!(ok.is_ok());
        assert!(
            Cli::try_parse_from(["hd2sm", "ban", "extend", "3", "--days", "7"]).is_ok(),
            "extend by days"
        );
        assert!(
            Cli::try_parse_from(["hd2sm", "ban", "extend", "3"]).is_err(),
            "extend needs a length"
        );
        assert!(
            Cli::try_parse_from([
                "hd2sm",
                "ban",
                "add",
                "--ip",
                "198.51.100.7",
                "--reason",
                "x",
                "--days",
                "1",
                "--until",
                "2030-01-01T00:00",
            ])
            .is_err(),
            "a length or an end, not both"
        );
        let both = Cli::try_parse_from([
            "hd2sm",
            "ban",
            "add",
            "--ip",
            "198.51.100.7",
            "--reason",
            "x",
            "--hours",
            "2",
            "--days",
            "1",
        ]);
        assert!(both.is_err());
    }

    #[test]
    fn autostart_commands() {
        let cli = Cli::try_parse_from([
            "hd2sm",
            "autostart",
            "install",
            "--user",
            "hd2sm",
            "--dry-run",
        ])
        .unwrap();
        assert!(matches!(
            cli.command,
            Command::Autostart(AutostartCommand::Install { user: Some(ref u), dry_run: true, xvfb: false }) if u == "hd2sm"
        ));
        for sub in ["status", "remove", "start"] {
            assert!(
                Cli::try_parse_from(["hd2sm", "autostart", sub]).is_ok(),
                "{sub}"
            );
        }
        assert!(Cli::try_parse_from(["hd2sm", "service", "install"]).is_err());
    }

    #[test]
    fn the_config_file_by_default() {
        let exe = Path::new(r"C:\hd2sm\hd2sm.exe");
        assert_eq!(default_config(true, Some(exe)), PathBuf::from("hd2sm.toml"));
        assert_eq!(
            default_config(false, Some(exe)),
            PathBuf::from(r"C:\hd2sm\hd2sm.toml")
        );
        assert_eq!(default_config(false, None), PathBuf::from("hd2sm.toml"));
        let given = Cli::try_parse_from(["hd2sm", "--config", "x.toml", "doctor"]).unwrap();
        assert_eq!(given.config_file(), PathBuf::from("x.toml"));
    }
}
