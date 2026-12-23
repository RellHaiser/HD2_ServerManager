//! `hd2sm doctor` and the admin site's Doctor page (`docs/02-plan.md` §14): read-only checks of what the
//! game servers need from this host. Nothing here changes the system; `hd2sm setup --apply` makes the
//! changes, and the firewall and folder checks are its own plan (`crate::setup`). Under `hd2sm run` the
//! checks know which servers are running; from the command line they go by the stored process records.
//!
//! On Linux and FreeBSD the host checks are [`crate::unix_service::checks`] (the account, the key, the
//! service, the firewall) and the base installs' and servers' checks are the same as on Windows; from
//! the command line the database is only read ([`crate::app::open_store_to_read`]), as doctor is often
//! run as root there.

use std::net::UdpSocket;
use std::sync::Arc;

use hd2sm_core::doctor::{Check, Status, hosts_check};
use hd2sm_core::host::LAN_PORT;
use hd2sm_core::instance::{INSTANCE_GAME_DIR, MANIFEST_FILE};
use hd2sm_core::maplist::parse_mpmaplist;
use hd2sm_core::model::{ExeKind, ServerId};
use hd2sm_core::setup::{
    DIRECTPLAY_IPV4, State, Step, directplay_keys, directplay_title, directplay_value,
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

const GAME_KEY: &str = r"SOFTWARE\WOW6432Node\Illusion Softworks\Hidden & Dangerous 2";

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
        if !cfg!(windows) {
            return self.unix_checks().await;
        }
        let mut checks = Vec::new();
        checks.push(session_check());
        checks.push(match probes::directplay_installed() {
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
            let file = exe.exe_file_name();
            for key in directplay_keys(file) {
                checks.push(directplay_setting(file, key));
            }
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
            Some(Ok(bytes)) => hosts_check(
                &String::from_utf8_lossy(&bytes),
                self.settings.setup.gamespy_host,
            ),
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
        checks.push(data_folder_check(&self.settings).await);
        checks.extend(self.instance_volume_checks().await);
        checks.extend(admin_checks(&self.settings));
        checks.extend(self.setup_checks(&servers).await);
        checks.push(crate::autostart::check(&self.settings).await);
        for server in &servers {
            checks.extend(self.server_checks(server, lan.contains(&server.id)).await);
        }
        checks
    }

    /// Linux and FreeBSD: the host's checks, then the base installs' (that hd2sm's account can read
    /// them, and whether instances can be links) and each server's.
    async fn unix_checks(&self) -> Vec<Check> {
        let servers = self.store.servers().await.unwrap_or_default();
        let lan = self.store.lan_servers().await.unwrap_or_default();
        let mut checks = crate::unix_service::checks(&self.settings, &servers, &lan).await;
        #[cfg(unix)]
        {
            let bases: Vec<(String, std::path::PathBuf)> = self
                .store
                .base_installs()
                .await
                .unwrap_or_default()
                .into_iter()
                .map(|base| (base.name, base.path))
                .collect();
            let settings = self.settings.clone();
            checks.extend(
                tokio::task::spawn_blocking(move || {
                    crate::unix_service::base_checks(&settings, &bases)
                })
                .await
                .unwrap_or_default(),
            );
        }
        checks.extend(self.instance_volume_checks().await);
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
            // Denying changes is a Windows permission; elsewhere protected is read-only alone.
            if base.protected && cfg!(windows) {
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
                // Off Windows, files that cannot be hard-linked get symbolic links.
                Ok(Ok((from, to))) if from.id != to.id && !cfg!(windows) => Check::new(
                    "hd2sm",
                    &name,
                    Status::Ok,
                    format!(
                        "symbolic links: {} and the instances folder {root} are on different volumes",
                        base.path.display()
                    ),
                ),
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
                .fix(if cfg!(windows) {
                    "keep base installs and instances on an NTFS volume"
                } else {
                    "keep base installs and instances on a file system with hard links (not FAT or exFAT)"
                }),
                Ok(Ok((from, _))) => Check::new(
                    "hd2sm",
                    &name,
                    Status::Ok,
                    format!(
                        "hard links possible: {root} is on the same {}volume",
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
        if !versions.is_empty() && cfg!(windows) {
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
                Ok(Ok((mods, to))) if mods.id != to.id && !cfg!(windows) => Check::new(
                    "hd2sm",
                    name,
                    Status::Ok,
                    "symbolic links: the mod library is on another volume than the instances folder",
                ),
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
                    "built from {}{} on {}: {} files, {}",
                    instance.base_name,
                    mods.concat(),
                    crate::commands::local(instance.built_at),
                    instance.files,
                    hd2sm_core::instance::placement_text(
                        instance.files,
                        instance.linked,
                        instance.symlinked
                    )
                );
                let base_gone = instance.symlinked > 0
                    && self
                        .store
                        .base_install(instance.base_name.clone())
                        .await
                        .is_ok_and(|base| !base.path.is_dir());
                match self.store.instance_plan(server.id).await {
                    // Its symbolic links lead into the base install's folder.
                    _ if base_gone => Check::new(
                        area,
                        "Instance",
                        Status::Problem,
                        format!(
                            "{built}; its symbolic links lead into the base install {}, whose folder is gone",
                            instance.base_name
                        ),
                    )
                    .fix(format!(
                        "put the base install's folder back where it was, or add it again where it is now and \
                         rebuild: hd2sm instance build {area} --base <name>"
                    )),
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
            _ if !server.settings.exe.runs_here() => Check::new(
                area,
                "Server build",
                Status::Problem,
                format!(
                    "it is set to run {}, which runs on Windows only",
                    server.settings.exe.exe_file_name()
                ),
            )
            .fix(format!(
                "hd2sm server remove {area}, then add it again (it then runs OpenHD2's {})",
                ExeKind::SabreSquadron.exe_file_name()
            )),
            // OpenHD2's server, the only one off Windows, is managed over its management protocol: no
            // build profile is needed for its players.
            Ok(Ok(_)) if server.settings.exe.is_openhd2() => Check::new(
                area,
                "Server build",
                Status::Ok,
                format!(
                    "{}: the OpenHD2 server, managed over its management protocol",
                    server.settings.exe.exe_file_name()
                ),
            ),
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
            Ok(Err(_)) if dir.join("HD2DS_Port").is_file() => Check::new(
                area,
                "Server build",
                Status::Problem,
                format!(
                    "{} is missing: it has HD2DS_Port, the old name of OpenHD2's server",
                    exe.display()
                ),
            )
            .fix(format!(
                "copy OpenHD2's server package into the base install, then hd2sm base rescan <name> and \
                 hd2sm instance build {area}"
            )),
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

/// Whether hd2sm can write its data folder, and the room left there.
pub async fn data_folder_check(settings: &Settings) -> Check {
    let dir = settings.data_dir.clone();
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
    let shown = settings.data_dir.display().to_string();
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

/// Who can reach the admin site, and its certificate.
pub fn admin_checks(settings: &Settings) -> Vec<Check> {
    let admin = &settings.admin;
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
        AdminTls::SelfSigned { .. } => match tls::self_signed_info(&settings.tls_dir()) {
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

impl Doctor for HostDoctor {
    fn run(&self) -> BoxFuture<'_, Vec<Check>> {
        Box::pin(self.checks())
    }
}

fn session_check() -> Check {
    match probes::session_id() {
        Some(0) => Check::new("host", "Windows session", Status::Problem, "hd2sm runs in session 0 (a service?): the game servers crash there (spike S1)")
            .fix("run hd2sm in a signed-in desktop session, such as an auto-logon user (docs/02-plan.md §14)"),
        Some(session) => Check::new("host", "Windows session", Status::Ok, format!("session {session}")),
        None => Check::new("host", "Windows session", Status::Unknown, "only checked on Windows"),
    }
}

fn directplay_setting(file: &str, key: &str) -> Check {
    let name = directplay_value(file);
    let label = directplay_title(file, key);
    match probes::hklm_dword(key, name) {
        Ok(Some(DIRECTPLAY_IPV4)) => Check::new("host", &label, Status::Ok, "set (2)"),
        Ok(Some(other)) => Check::new(
            "host",
            &label,
            Status::Warning,
            format!("set to {other}, not 2"),
        )
        .fix(format!(
            "{SETUP_FIX}, or set HKLM\\{key}\\{name} to the DWORD 2"
        )),
        Ok(None) => Check::new(
            "host",
            &label,
            Status::Problem,
            "missing: hosting may fail on machines with IPv6",
        )
        .fix(format!(
            "{SETUP_FIX}, or add the DWORD {name} = 2 under HKLM\\{key}"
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
        .find(|s| matches!(s.state, State::Unknown(_)));
    checks.push(if let Some(step) = unknown {
        Check::new("network", name, Status::Unknown, step.state.detail())
    } else if !needed.is_empty() {
        Check::new("network", name, Status::Warning, needed.join("; ")).fix(SETUP_FIX)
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
            .fix(SETUP_FIX),
            State::Skipped(why) => {
                Check::new("hd2sm", &step.title, Status::Warning, why).fix(SETUP_FIX)
            }
            State::Unknown(why) => Check::new("hd2sm", &step.title, Status::Unknown, why),
        });
    }
    checks
}

/// `hd2sm doctor`: prints the checks; fails if any found a problem. Off Windows the database is only
/// read, and without one (nothing set up yet) there are only the host's checks.
pub async fn print(settings: Settings) -> anyhow::Result<()> {
    let checks = if cfg!(windows) {
        let store = crate::app::open_store(&settings).await?;
        let profiles = crate::app::exe_profiles(&settings)?;
        HostDoctor::new(settings, store, profiles, None)
            .checks()
            .await
    } else {
        match crate::app::open_store_to_read(&settings).await? {
            Some(store) => {
                let profiles = crate::app::exe_profiles(&settings)?;
                HostDoctor::new(settings, store, profiles, None)
                    .checks()
                    .await
            }
            None => crate::unix_service::checks(&settings, &[], &[]).await,
        }
    };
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
        let unknown = setup_checks(&[step("firewall", State::Unknown("no registry".to_owned()))]);
        assert_eq!(unknown[0].status, Status::Unknown);
    }
}
