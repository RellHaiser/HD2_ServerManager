//! `hd2sm doctor` and the admin site's Doctor page (`docs/02-plan.md` §14): read-only checks of what the
//! game servers need from this host. Nothing here changes the system; `hd2sm setup --apply` makes the
//! changes, and the firewall and folder checks are its own plan (`crate::setup`). Under `hd2sm run` the
//! checks know which servers are running; from the command line they go by the stored process records.

use std::net::UdpSocket;
use std::sync::Arc;

use hd2sm_core::doctor::{Check, Status, hosts_check};
use hd2sm_core::host::LAN_PORT;
use hd2sm_core::instance::{INSTANCE_GAME_DIR, MANIFEST_FILE};
use hd2sm_core::maplist::parse_mpmaplist;
use hd2sm_core::model::{ExeKind, ServerId};
use hd2sm_core::setup::{
    DIRECTPLAY_IPV4, DIRECTPLAY_KEY, DIRECTPLAY_KEY_SHOWN, State, Step, directplay_value,
};
use hd2sm_core::text::decode_cp1252;
use hd2sm_store::{ServerRecord, Store};
use hd2sm_web::tls;
use hd2sm_web::{Backend, BoxFuture, Doctor};
use hd2sm_win::exe_profile::sha256_file;
use hd2sm_win::{ExeProfiles, instances, probes};
use jiff::Timestamp;

use crate::config::{AdminTls, Settings};

/// The fix for whatever `hd2sm setup` takes care of.
const SETUP_FIX: &str = "hd2sm setup --apply (from an elevated prompt)";

/// [`SETUP_FIX`], or under WINE (no elevation there) just the command.
fn setup_fix() -> &'static str {
    if probes::platform().is_wine() {
        "hd2sm setup --apply"
    } else {
        SETUP_FIX
    }
}

/// `winetricks directplay`, for the prefix hd2sm runs in.
const WINETRICKS_FIX: &str = "install Microsoft's DirectPlay into this WINE prefix: `winetricks directplay` (as hd2sm's Linux user, \
     with WINEPREFIX set to the prefix)";

/// The game's key under `HKEY_LOCAL_MACHINE`, in the 32-bit registry view (`WOW6432Node` on 64-bit
/// Windows; a 32-bit WINE prefix has no such node).
const GAME_KEY: &str = r"SOFTWARE\Illusion Softworks\Hidden & Dangerous 2";

pub struct HostDoctor {
    settings: Settings,
    store: Store,
    profiles: ExeProfiles,
    /// The running supervisor, under `hd2sm run`.
    backend: Option<Arc<dyn Backend>>,
}

impl HostDoctor {
    pub fn new(
        settings: Settings,
        store: Store,
        profiles: ExeProfiles,
        backend: Option<Arc<dyn Backend>>,
    ) -> Self {
        Self {
            settings,
            store,
            profiles,
            backend,
        }
    }

    pub async fn checks(&self) -> Vec<Check> {
        let mut checks = Vec::new();
        checks.push(platform_check());
        if probes::platform().is_wine() {
            checks.push(display_check());
        } else {
            checks.push(session_check());
        }
        let wine = probes::platform().is_wine();
        checks.push(match probes::directplay_installed() {
            Some(true) if wine => Check::new(
                "host",
                "DirectPlay",
                Status::Ok,
                "Microsoft's DirectPlay is in the WINE prefix",
            ),
            Some(false) if wine => Check::new(
                "host",
                "DirectPlay",
                Status::Problem,
                "Microsoft's DirectPlay is not in the WINE prefix, and WINE's own cannot host the servers",
            )
            .fix(WINETRICKS_FIX),
            Some(true) => Check::new("host", "DirectPlay", Status::Ok, "installed"),
            Some(false) => Check::new(
                "host",
                "DirectPlay",
                Status::Problem,
                "not installed: the servers cannot host",
            )
            .fix(format!(
                "{SETUP_FIX}, or turn on DirectPlay in Windows features (Legacy Components)"
            )),
            None => Check::new(
                "host",
                "DirectPlay",
                Status::Unknown,
                "only checked on Windows",
            ),
        });
        let servers = self.store.servers().await.unwrap_or_default();
        let lan = self.store.lan_servers().await.unwrap_or_default();
        let mut exes: Vec<ExeKind> = servers.iter().map(|s| s.settings.exe).collect();
        if exes.is_empty() {
            exes.push(ExeKind::SabreSquadron);
        }
        exes.sort_by_key(|e| e.exe_file_name());
        exes.dedup();
        for exe in exes {
            checks.push(directplay_setting(exe));
        }
        checks.push(match probes::hklm_value_exists(GAME_KEY, "key") {
            Ok(true) => Check::new(
                "game",
                "CD key",
                Status::Ok,
                "present in the registry (not read)",
            ),
            Ok(false) => Check::new(
                "game",
                "CD key",
                Status::Problem,
                "missing: the server reads it at start (spike S2)",
            )
            .fix("install the game, or import its registry key"),
            Err(error) => Check::new("game", "CD key", Status::Unknown, error),
        });
        checks.push(match probes::hosts_file().map(std::fs::read) {
            Some(Ok(bytes)) => {
                let check = hosts_check(
                    &String::from_utf8_lossy(&bytes),
                    self.settings.setup.gamespy_host,
                );
                if wine && check.fix.is_some() {
                    wine_hosts_fix(check, self.settings.setup.gamespy_host)
                } else {
                    check
                }
            }
            Some(Err(error)) => Check::new(
                "network",
                "GameSpy names in the hosts file",
                Status::Unknown,
                error.to_string(),
            ),
            None => Check::new(
                "network",
                "GameSpy names in the hosts file",
                Status::Unknown,
                "no Windows folder",
            ),
        });
        checks.push(self.data_folder_check().await);
        checks.extend(self.instance_volume_checks().await);
        checks.extend(self.admin_checks());
        checks.extend(self.setup_checks(&servers).await);
        checks.push(crate::autostart::check(&self.settings).await);
        for server in &servers {
            checks.extend(self.server_checks(server, lan.contains(&server.id)).await);
        }
        checks
    }

    /// The firewall rules and folder permissions, from `hd2sm setup`'s plan.
    async fn setup_checks(&self, servers: &[ServerRecord]) -> Vec<Check> {
        let lan = self.store.lan_servers().await.unwrap_or_default();
        let wanted = crate::setup::wanted(&self.settings, servers, &lan, Timestamp::now());
        match crate::setup::steps(wanted).await {
            Ok(steps) => setup_checks(&steps),
            Err(error) => vec![Check::new(
                "network",
                "Firewall rules",
                Status::Unknown,
                error.to_string(),
            )],
        }
    }

    async fn data_folder_check(&self) -> Check {
        let dir = self.settings.data_dir.clone();
        let result = tokio::task::spawn_blocking(move || {
            let probe = dir.join("doctor-probe.tmp");
            std::fs::write(&probe, b"hd2sm")?;
            std::fs::remove_file(&probe)?;
            let free = hd2sm_win::host_metrics::HostSampler::new(&dir)
                .ok()
                .and_then(|mut s| s.sample().get("disk_free_gb").copied());
            Ok::<_, std::io::Error>(free)
        })
        .await;
        let shown = self.settings.data_dir.display().to_string();
        match result {
            Ok(Ok(Some(free))) if free < 1.0 => Check::new(
                "hd2sm",
                "Data folder",
                Status::Warning,
                format!("{shown}: only {free:.1} GiB free"),
            )
            .fix("free some disk space: the database, logs and backups grow"),
            Ok(Ok(free)) => Check::new(
                "hd2sm",
                "Data folder",
                Status::Ok,
                match free {
                    Some(free) => format!("{shown}: writable, {free:.0} GiB free"),
                    None => format!("{shown}: writable"),
                },
            ),
            Ok(Err(error)) => Check::new(
                "hd2sm",
                "Data folder",
                Status::Problem,
                format!("{shown}: {error}"),
            )
            .fix("let the account running hd2sm write to its data folder"),
            Err(error) => Check::new("hd2sm", "Data folder", Status::Unknown, error.to_string()),
        }
    }

    /// For each base install: whether instances built from it can be hard links (same volume as the
    /// instances folder, a file system that links) or must be full copies.
    async fn instance_volume_checks(&self) -> Vec<Check> {
        let bases = self.store.base_installs().await.unwrap_or_default();
        let mut checks = Vec::new();
        for base in bases {
            let name = format!("Instances from {}", base.name);
            let (from, to) = (base.path.clone(), self.settings.instances_dir.clone());
            let volumes = tokio::task::spawn_blocking(move || {
                Ok::<_, std::io::Error>((instances::volume(&from)?, instances::volume(&to)?))
            })
            .await;
            if base.protected && probes::platform().is_wine() {
                checks.push(Check::new(
                    "hd2sm",
                    &format!("{} protected", base.name),
                    Status::Ok,
                    "read-only: under WINE there is no permission entry to deny changes, so the read-only \
                     attribute (Linux's write bit, shared by every link) is the protection there is",
                ));
            } else if base.protected {
                let folder = base.path.clone();
                let denied =
                    tokio::task::spawn_blocking(move || hd2sm_win::files::changes_denied(&folder))
                        .await
                        .ok()
                        .flatten();
                let title = format!("{} protected", base.name);
                checks.push(match denied {
                    Some(true) => Check::new(
                        "hd2sm",
                        &title,
                        Status::Ok,
                        "read-only, and its folder denies everyone changes",
                    ),
                    Some(false) => Check::new(
                        "hd2sm",
                        &title,
                        Status::Warning,
                        "only read-only, which anyone may clear: a server could change it, and every \
                         instance, through its links",
                    )
                    .fix(format!(
                        "hd2sm base rescan {} (adds the entry denying changes)",
                        base.name
                    )),
                    None => Check::new(
                        "hd2sm",
                        &title,
                        Status::Unknown,
                        "its folder's permissions could not be read",
                    ),
                });
            }
            let root = self.settings.instances_dir.display();
            checks.push(match volumes {
                Ok(Ok((from, to))) if from.id != to.id => Check::new(
                    "hd2sm",
                    &name,
                    Status::Warning,
                    format!(
                        "{} and the instances folder {root} are on different volumes: each instance is a full copy ({:.1} GiB)",
                        base.path.display(),
                        base.bytes as f64 / 1024.0 / 1024.0 / 1024.0
                    ),
                )
                .fix("set paths.instances in hd2sm.toml to a folder on the base install's volume"),
                Ok(Ok((from, _))) if !from.hard_links => Check::new(
                    "hd2sm",
                    &name,
                    Status::Warning,
                    format!(
                        "the volume of {} ({}) cannot hard-link: each instance is a full copy",
                        base.path.display(),
                        from.file_system.as_deref().unwrap_or("unknown file system")
                    ),
                )
                .fix("keep base installs and instances on an NTFS volume"),
                Ok(Ok((from, _))) => Check::new(
                    "hd2sm",
                    &name,
                    Status::Ok,
                    format!(
                        "hard links: {root} is on the same {}volume",
                        from.file_system.map(|fs| format!("{fs} ")).unwrap_or_default()
                    ),
                ),
                Ok(Err(error)) => Check::new("hd2sm", &name, Status::Unknown, error.to_string()),
                Err(error) => Check::new("hd2sm", &name, Status::Unknown, error.to_string()),
            });
        }
        let mut versions = Vec::new();
        for record in self.store.mods().await.unwrap_or_default() {
            for version in self.store.mod_versions(record.id).await.unwrap_or_default() {
                versions.push(
                    self.settings
                        .mods_dir
                        .join(&record.slug)
                        .join(&version.version),
                );
            }
        }
        if !versions.is_empty() && probes::platform().is_wine() {
            checks.push(Check::new(
                "hd2sm",
                "Mod library protected",
                Status::Ok,
                format!(
                    "{} versions, read-only: under WINE the read-only attribute is the protection there is",
                    versions.len()
                ),
            ));
        } else if !versions.is_empty() {
            let total = versions.len();
            let open = tokio::task::spawn_blocking(move || {
                versions
                    .iter()
                    .filter(|dir| {
                        dir.is_dir() && hd2sm_win::files::changes_denied(dir) == Some(false)
                    })
                    .count()
            })
            .await
            .unwrap_or(0);
            let name = "Mod library protected";
            checks.push(if open == 0 {
                Check::new(
                    "hd2sm",
                    name,
                    Status::Ok,
                    format!("{total} versions: read-only, and their folders deny everyone changes"),
                )
            } else {
                Check::new(
                    "hd2sm",
                    name,
                    Status::Warning,
                    format!(
                        "{open} of {total} versions are only read-only, which anyone may clear: a \
                         server could change them through its links"
                    ),
                )
                .fix("restart hd2sm run: it adds the entry denying changes at start")
            });
        }
        if !self.store.mods().await.unwrap_or_default().is_empty() {
            let (mods, to) = (
                self.settings.mods_dir.clone(),
                self.settings.instances_dir.clone(),
            );
            let volumes = tokio::task::spawn_blocking(move || {
                Ok::<_, std::io::Error>((instances::volume(&mods)?, instances::volume(&to)?))
            })
            .await;
            let name = "Mod files in instances";
            checks.push(match volumes {
                Ok(Ok((mods, to))) if mods.id != to.id => Check::new(
                    "hd2sm",
                    name,
                    Status::Warning,
                    format!(
                        "the mod library {} is on another volume than the instances folder: mod files are copied into each instance",
                        self.settings.mods_dir.display()
                    ),
                )
                .fix("set paths.mods in hd2sm.toml to a folder on the instances' volume"),
                Ok(Ok(_)) => Check::new("hd2sm", name, Status::Ok, "hard links: the mod library is on the instances' volume"),
                Ok(Err(error)) => Check::new("hd2sm", name, Status::Unknown, error.to_string()),
                Err(error) => Check::new("hd2sm", name, Status::Unknown, error.to_string()),
            });
        }
        checks
    }

    fn admin_checks(&self) -> Vec<Check> {
        let admin = &self.settings.admin;
        let mut checks = Vec::new();
        let reach = if admin.bind.ip().is_loopback() {
            Check::new(
                "hd2sm",
                "Admin site address",
                Status::Ok,
                format!("{}: this computer only", admin.bind),
            )
        } else {
            Check::new(
                "hd2sm",
                "Admin site address",
                Status::Ok,
                format!(
                    "{}: other machines can reach it where the firewall allows",
                    admin.bind
                ),
            )
        };
        checks.push(reach);
        checks.push(match &admin.tls {
            AdminTls::SelfSigned { .. } => match tls::self_signed_info(&self.settings.tls_dir()) {
                Some((until, _)) => {
                    let days = until.duration_since(Timestamp::now()).as_hours() / 24;
                    let status = if days < 30 {
                        Status::Warning
                    } else {
                        Status::Ok
                    };
                    Check::new(
                        "hd2sm",
                        "Admin certificate",
                        status,
                        format!("self-signed, valid {days} more days (renewed 30 days before)"),
                    )
                }
                None => Check::new(
                    "hd2sm",
                    "Admin certificate",
                    Status::Ok,
                    "self-signed, made at the next start of hd2sm run",
                ),
            },
            AdminTls::Files { cert, key } => match tls::from_files(cert, key) {
                Ok(identity) => Check::new(
                    "hd2sm",
                    "Admin certificate",
                    Status::Ok,
                    format!("{} (SHA-256 {})", cert.display(), identity.fingerprint),
                ),
                Err(error) => Check::new(
                    "hd2sm",
                    "Admin certificate",
                    Status::Problem,
                    format!("{error:#}"),
                )
                .fix("check admin.cert and admin.key in hd2sm.toml"),
            },
            AdminTls::Off => Check::new(
                "hd2sm",
                "Admin certificate",
                Status::Warning,
                "none: plain HTTP",
            )
            .fix(if admin.trusted_proxies.is_empty() {
                "only use this behind a reverse proxy that does HTTPS, and list that proxy in admin.trusted_proxies: otherwise every visitor counts as the proxy for sign-in limits, admin.allow_ips and the audit log"
            } else {
                "only use this behind a reverse proxy that does HTTPS"
            }),
        });
        checks
    }

    /// Whether the server's process is up: from the supervisor under `hd2sm run`, else from the stored
    /// process record.
    async fn running(&self, id: ServerId) -> bool {
        match &self.backend {
            Some(backend) => backend.snapshot(id).await.is_some_and(|s| s.pid.is_some()),
            None => matches!(self.store.process(id).await, Ok(Some(_))),
        }
    }

    async fn server_checks(&self, server: &ServerRecord, lan: bool) -> Vec<Check> {
        let area = server.settings.slug.as_str();
        let mut checks = Vec::new();
        let dir = server.settings.game_dir.clone();
        if let Ok(Some(instance)) = self.store.instance(server.id).await {
            let game = instance.path.join(INSTANCE_GAME_DIR);
            checks.push(if !instance.path.join(MANIFEST_FILE).is_file() {
                Check::new(
                    area,
                    "Instance",
                    Status::Problem,
                    format!("{} has no {MANIFEST_FILE}", instance.path.display()),
                )
                .fix(format!(
                    "hd2sm instance build {area} (with the server stopped)"
                ))
            } else if dir != game {
                Check::new(
                    area,
                    "Instance",
                    Status::Warning,
                    format!(
                        "the server runs from {}, not from its instance {}",
                        dir.display(),
                        game.display()
                    ),
                )
                .fix(format!(
                    "hd2sm instance build {area} (with the server stopped)"
                ))
            } else {
                let mods: Vec<String> = instance
                    .mods
                    .iter()
                    .map(|m| format!(" + {} {}", m.slug, m.version))
                    .collect();
                let built = format!(
                    "built from {}{} on {}: {} files, {} hard links",
                    instance.base_name,
                    mods.concat(),
                    crate::commands::local(instance.built_at),
                    instance.files,
                    instance.linked
                );
                match self.store.instance_plan(server.id).await {
                    Ok(Some(plan)) if !instance.matches(&plan) => Check::new(
                        area,
                        "Instance",
                        Status::Warning,
                        format!("{built}; what it should be built from has changed since"),
                    )
                    .fix(format!(
                        "rebuild it: the Instance tab, or hd2sm instance build {area} with the server stopped"
                    )),
                    _ => Check::new(area, "Instance", Status::Ok, built),
                }
            });
        }
        if !dir.is_dir() {
            checks.push(
                Check::new(
                    area,
                    "Game folder",
                    Status::Problem,
                    format!("{} does not exist", dir.display()),
                )
                .fix(format!(
                    "hd2sm server remove {area}, then add it again with the right --game-dir"
                )),
            );
            return checks;
        }
        let exe = dir.join(server.settings.exe.exe_file_name());
        let identified = {
            let exe = exe.clone();
            tokio::task::spawn_blocking(move || sha256_file(&exe)).await
        };
        checks.push(match identified {
            Ok(Ok(hash)) => match self.profiles.identify(&hash) {
                Some(profile) if profile.players.is_some() => Check::new(
                    area,
                    "Server build",
                    Status::Ok,
                    format!("recognised: {}", profile.name),
                ),
                Some(profile) => Check::new(
                    area,
                    "Server build",
                    Status::Warning,
                    format!(
                        "{}: its player table is not known, so IPs are not read",
                        profile.name
                    ),
                ),
                None => Check::new(
                    area,
                    "Server build",
                    Status::Warning,
                    "not recognised: player IPs are not read and IP bans are not enforced",
                )
                .fix("add an exe profile for this build (paths.exe_profiles)"),
            },
            Ok(Err(error)) => Check::new(
                area,
                "Server build",
                Status::Problem,
                format!("{}: {error}", exe.display()),
            ),
            Err(error) => Check::new(area, "Server build", Status::Unknown, error.to_string()),
        });
        checks.push(match std::fs::read(dir.join("mpmaplist.txt")) {
            Ok(bytes) => {
                let maps = parse_mpmaplist(&decode_cp1252(&bytes)).total_maps();
                Check::new(
                    area,
                    "Map list",
                    Status::Ok,
                    format!("mpmaplist.txt lists {maps} maps"),
                )
            }
            Err(_) => Check::new(
                area,
                "Map list",
                Status::Warning,
                "no mpmaplist.txt: rotations cannot be checked",
            ),
        });
        if server.active_profile.is_none() {
            checks.push(
                Check::new(
                    area,
                    "Profile",
                    Status::Warning,
                    "no active profile: the server is not run",
                )
                .fix(format!(
                    "hd2sm profile set {area} <file.toml> --activate, or the Profiles tab"
                )),
            );
        }
        // A LAN server hosts on 31567–31568 whatever its port setting.
        let (port, last) = if lan {
            (LAN_PORT, LAN_PORT + 1)
        } else {
            (
                server.settings.port.get(),
                server.settings.port.query_port(),
            )
        };
        let ports = port..=last;
        let what = if lan { " (a LAN server)" } else { "" };
        if self.running(server.id).await {
            checks.push(Check::new(
                area,
                "Ports",
                Status::Ok,
                format!("UDP {port}–{last} in use by the server{what}"),
            ));
        } else {
            let taken: Vec<u16> = ports
                .filter(|p| UdpSocket::bind(("0.0.0.0", *p)).is_err())
                .collect();
            checks.push(if taken.is_empty() {
                Check::new(
                    area,
                    "Ports",
                    Status::Ok,
                    format!("UDP {port}–{last} free{what}"),
                )
            } else {
                let list: Vec<String> = taken.iter().map(u16::to_string).collect();
                Check::new(
                    area,
                    "Ports",
                    Status::Problem,
                    format!("UDP {} in use by another program", list.join(", ")),
                )
                .fix("stop that program, or move the server to free ports (hd2sm server)")
            });
        }
        checks
    }
}

impl Doctor for HostDoctor {
    fn run(&self) -> BoxFuture<'_, Vec<Check>> {
        Box::pin(self.checks())
    }
}

/// What hd2sm runs on, and as which kind of program. Under WINE the host checks are still Windows' (Phase 7
/// in `docs/02-plan.md` changes them), so it says so.
fn platform_check() -> Check {
    let bits = usize::BITS;
    match probes::platform() {
        probes::Platform::Windows => Check::new(
            "host",
            "Platform",
            Status::Ok,
            format!("Windows, as a {bits}-bit program"),
        ),
        platform @ probes::Platform::Wine { .. } => Check::new(
            "host",
            "Platform",
            Status::Warning,
            format!(
                "{}, as a {bits}-bit program: support for WINE is being built, and some checks below \
                 are Windows' and may not apply",
                platform.describe()
            ),
        ),
        probes::Platform::Other => Check::new(
            "host",
            "Platform",
            Status::Unknown,
            "not Windows: the game servers cannot run here",
        ),
    }
}

/// Under WINE: the servers need a screen for the windows hd2sm types into (an X display, Xvfb or a
/// Wayland session). Without one WINE falls back to its null driver, which is not tried yet (7b).
fn display_check() -> Check {
    let display = ["DISPLAY", "WAYLAND_DISPLAY"].into_iter().find_map(|name| {
        std::env::var(name)
            .ok()
            .filter(|v| !v.is_empty())
            .map(|v| (name, v))
    });
    match display {
        Some((name, value)) => Check::new(
            "host",
            "Display",
            Status::Ok,
            format!("{name}={value}: the servers' windows have a screen"),
        ),
        None => Check::new(
            "host",
            "Display",
            Status::Warning,
            "no DISPLAY: the servers' windows have no screen (WINE's null driver is not tried with hd2sm)",
        )
        .fix("run hd2sm in a desktop session, or under Xvfb (`xvfb-run -a wine hd2sm.exe run`)"),
    }
}

/// The hosts check's fix under WINE: Linux's `/etc/hosts`, which only root may change.
fn wine_hosts_fix(check: Check, wanted: Option<std::net::Ipv4Addr>) -> Check {
    let names = hd2sm_core::doctor::GAMESPY_NAMES.join(" ");
    let fix = match wanted {
        Some(address) => format!(
            "as root, add `{address} {names}` to Linux's /etc/hosts (WINE looks names up through Linux)"
        ),
        None => format!(
            "set [setup] gamespy_host in hd2sm.toml to the community master's address, then as root add \
             `<that address> {names}` to Linux's /etc/hosts"
        ),
    };
    check.fix(fix)
}

fn session_check() -> Check {
    match probes::session_id() {
        Some(0) => Check::new("host", "Windows session", Status::Problem, "hd2sm runs in session 0 (a service?): the game servers crash there (spike S1)")
            .fix("run hd2sm in a signed-in desktop session, such as an auto-logon user (docs/02-plan.md §14)"),
        Some(session) => Check::new("host", "Windows session", Status::Ok, format!("session {session}")),
        None => Check::new("host", "Windows session", Status::Unknown, "only checked on Windows"),
    }
}

fn directplay_setting(exe: ExeKind) -> Check {
    let file = exe.exe_file_name();
    let name = directplay_value(file);
    let (setup_fix, shown) = if probes::platform().is_wine() {
        (setup_fix(), DIRECTPLAY_KEY)
    } else {
        (SETUP_FIX, DIRECTPLAY_KEY_SHOWN)
    };
    let label = format!("DirectPlay IPv4 setting for {file}");
    match probes::hklm_dword(DIRECTPLAY_KEY, name) {
        Ok(Some(DIRECTPLAY_IPV4)) => Check::new("host", &label, Status::Ok, "set (2)"),
        Ok(Some(other)) => Check::new(
            "host",
            &label,
            Status::Warning,
            format!("set to {other}, not 2"),
        )
        .fix(format!(
            "{setup_fix}, or set HKLM\\{shown}\\{name} to the DWORD 2"
        )),
        Ok(None) => Check::new(
            "host",
            &label,
            Status::Problem,
            "missing: hosting may fail on machines with IPv6",
        )
        .fix(format!(
            "{setup_fix}, or add the DWORD {name} = 2 under HKLM\\{shown}"
        )),
        Err(error) => Check::new("host", &label, Status::Unknown, error),
    }
}

/// Doctor checks from setup's plan: one for the firewall rules, one per folder.
fn setup_checks(steps: &[Step]) -> Vec<Check> {
    let mut checks = Vec::new();
    let firewall: Vec<&Step> = steps
        .iter()
        .filter(|s| s.key == "firewall" || s.key.starts_with("firewall:"))
        .collect();
    let name = "Firewall rules";
    let needed: Vec<String> = firewall
        .iter()
        .filter(|s| matches!(s.state, State::Needed { .. }))
        .map(|s| format!("{}: {}", s.title, s.state.detail()))
        .collect();
    let unknown = firewall
        .iter()
        .find(|s| matches!(s.state, State::Unknown(_) | State::Outside(_)));
    checks.push(if let Some(step) = unknown {
        Check::new("network", name, Status::Unknown, step.state.detail())
    } else if !needed.is_empty() {
        Check::new("network", name, Status::Warning, needed.join("; ")).fix(setup_fix())
    } else if let Some(step) = firewall
        .iter()
        .find(|s| matches!(s.state, State::Skipped(_)))
    {
        Check::new("network", name, Status::Ok, step.state.detail())
    } else if firewall.is_empty() {
        Check::new(
            "network",
            name,
            Status::Ok,
            "none needed: no servers, and the sites only listen on this computer",
        )
    } else {
        Check::new(
            "network",
            name,
            Status::Ok,
            format!("{} in place (group hd2sm)", firewall.len()),
        )
    });
    for step in steps.iter().filter(|s| s.key.starts_with("folder:")) {
        checks.push(match &step.state {
            State::Done(detail) => Check::new("hd2sm", &step.title, Status::Ok, detail),
            State::Needed { what, .. } => Check::new(
                "hd2sm",
                &step.title,
                Status::Warning,
                format!(
                    "other accounts may read what hd2sm keeps there, and the join passwords the servers \
                     write; setup would {what}"
                ),
            )
            .fix(setup_fix()),
            State::Skipped(why) | State::ByHand(why) => {
                Check::new("hd2sm", &step.title, Status::Warning, why).fix(setup_fix())
            }
            State::Outside(what) => Check::new("hd2sm", &step.title, Status::Unknown, what),
            State::Unknown(why) => Check::new("hd2sm", &step.title, Status::Unknown, why),
        });
    }
    checks
}

/// `hd2sm doctor`: prints the checks; fails if any found a problem.
pub async fn print(settings: Settings) -> anyhow::Result<()> {
    let store = crate::app::open_store(&settings).await?;
    let profiles = crate::app::exe_profiles(&settings)?;
    let doctor = HostDoctor::new(settings, store, profiles, None);
    let checks = doctor.checks().await;
    for check in &checks {
        println!(
            "{:<12} {:<11} {:<36} {}",
            check.area,
            check.status.label(),
            check.name,
            check.detail
        );
        if let Some(fix) = &check.fix {
            println!("{:<12} {:<11} {:<36} fix: {fix}", "", "", "");
        }
    }
    let problems = checks
        .iter()
        .filter(|c| c.status == Status::Problem)
        .count();
    if problems > 0 {
        anyhow::bail!("{problems} problem(s) found");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use hd2sm_core::setup::{Change, FirewallRule, firewall_steps};

    use super::*;

    fn step(key: &str, state: State) -> Step {
        Step {
            key: key.to_owned(),
            title: key.to_owned(),
            state,
        }
    }

    #[test]
    fn setup_steps_become_checks_that_point_at_setup() {
        let rule = FirewallRule::server("alpha", 11001, PathBuf::from(r"C:\hd2\HD2DS.exe"));
        let missing = firewall_steps(std::slice::from_ref(&rule), &[]);
        let folder = step(
            "folder:data",
            State::Needed {
                what: "allow only SYSTEM, Administrators and PC\\runner".to_owned(),
                change: Change::RestrictFolder {
                    path: PathBuf::from("data"),
                    sid: "S-1-5-21-1".to_owned(),
                },
            },
        );
        let checks = setup_checks(&[missing[0].clone(), folder]);
        assert_eq!(checks.len(), 2);
        assert_eq!(checks[0].status, Status::Warning);
        assert_eq!(
            checks[0].detail,
            r"Firewall rule hd2sm-server-alpha: add it: inbound UDP 11001-11004 for C:\hd2\HD2DS.exe"
        );
        assert_eq!(checks[0].fix.as_deref(), Some(SETUP_FIX));
        assert_eq!(checks[1].status, Status::Warning);
        assert!(checks[1].detail.contains("join passwords"));
        assert_eq!(checks[1].fix.as_deref(), Some(SETUP_FIX));

        let done = setup_checks(&[
            step("firewall:a", State::Done("x".to_owned())),
            step("firewall:b", State::Done("y".to_owned())),
            step("folder:data", State::Done("only SYSTEM".to_owned())),
        ]);
        assert_eq!(done[0].detail, "2 in place (group hd2sm)");
        assert!(done.iter().all(|c| c.status == Status::Ok));
        let off = setup_checks(&[step(
            "firewall",
            State::Skipped("managed outside".to_owned()),
        )]);
        assert_eq!(
            (off[0].status, off[0].detail.as_str()),
            (Status::Ok, "managed outside")
        );
        let none = setup_checks(&[]);
        assert_eq!(none[0].status, Status::Ok);
        let outside = setup_checks(&[
            step(
                "firewall",
                State::Outside("let these in: UDP 11001-11004".to_owned()),
            ),
            step(
                "folder:data",
                State::Outside("chmod -R go-rwx '/srv/hd2sm/data'".to_owned()),
            ),
        ]);
        assert_eq!(
            (outside[0].status, outside[0].detail.as_str()),
            (Status::Unknown, "let these in: UDP 11001-11004")
        );
        assert_eq!(outside[1].status, Status::Unknown);
        assert!(outside[1].detail.contains("chmod"));
        let unknown = setup_checks(&[step("firewall", State::Unknown("no registry".to_owned()))]);
        assert_eq!(unknown[0].status, Status::Unknown);
    }
}
