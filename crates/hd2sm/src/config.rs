//! The bootstrap config file, `hd2sm.toml` (`docs/02-plan.md` §14). Everything else lives in the
//! database. A missing file means all defaults.
//!
//! ```toml
//! [paths]
//! data = "C:\\ProgramData\\hd2sm"   # database, logs, backups; default: "data" next to this file
//! exe_profiles = "exe_profiles.toml" # extra server builds; relative paths are relative to `data`
//! instances = "instances"            # servers' own game folders (default); keep it on the same NTFS
//!                                    # volume as the base installs so instances are hard links
//! mods = "mods"                      # the mod library (default); same volume as the instances too
//!
//! [api]
//! bind = "127.0.0.1:8730"            # the control API for scripts on this machine: loopback only
//!
//! [admin]
//! bind = "127.0.0.1:8443"            # the admin site; "0.0.0.0:8443" to reach it from other machines
//!                                    # (and open the port in the firewall)
//! tls = "self-signed"                # "self-signed" (made on first run), "files" (cert + key), or "off"
//!                                    # (loopback only, behind a reverse proxy that does HTTPS)
//! hostnames = ["hd2.example.org"]    # extra names for the self-signed certificate (localhost, the
//!                                    # loopback addresses and the computer name are always in)
//! cert = "tls/admin.crt"             # with tls = "files": PEM chain and key, relative to `data`;
//! key = "tls/admin.key"              # re-read when they change
//! hsts = true                        # default: on unless tls = "off"
//! allow_ips = []                     # if set, only these addresses or ranges may use the admin site
//! trusted_proxies = []               # reverse proxies whose X-Forwarded-For is believed
//! require_totp_for_admins = true     # installation admins must set up TOTP before anything else
//! min_password_length = 12           # shortest password accepted; never below 8, a lower value counts as 8
//! extra_origins = []                 # e.g. ["https://admin.example.org"] behind a proxy that changes Host
//!
//! [public]                         # the public site (servers, players, rotation); off without `bind`
//! bind = "0.0.0.0:8080"
//! address = "hd2.example.org"        # the host players connect to, shown with each server's port
//! title = "Our HD2 servers"
//! tls = "off"                        # "off" (plain HTTP, or HTTPS from a reverse proxy) or "files"
//! cert = "tls/public.crt"            # with tls = "files", relative to `data`
//! key = "tls/public.key"
//! trusted_proxies = []               # reverse proxies whose X-Forwarded-For is believed
//! requests_per_minute = 120          # per visitor address
//! downloads_per_hour = 30            # mod downloads per visitor address
//!
//! [mods]
//! max_upload_mb = 1024               # the largest mod upload through the admin site (1–16384); larger
//!                                    # mods can be added at the host with `hd2sm mod add`
//!
//! [backup]
//! daily_at = "04:30"                 # `hd2sm run` backs up every day at this local time; "off" for none
//! keep = 14                          # daily backups kept (1–365); others are never deleted by hd2sm
//!
//! [setup]                          # what `hd2sm setup --apply` sets up on this computer
//! gamespy_host = "198.51.100.7"      # the community master server's IPv4 address, for the GameSpy names
//!                                    # in the hosts file; without it the hosts file is left alone
//! account = "hd2sm"                  # the Windows account hd2sm runs as, given access to its folders;
//!                                    # default: the account running setup
//! firewall = true                    # false: hd2sm makes no firewall rules
//!
//! [log]
//! level = "info"                     # overridden by RUST_LOG
//! ```

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};

use anyhow::{Context, bail};
use ipnet::IpNet;
use serde::Deserialize;

/// The paths in `hd2sm.toml` as [`hd2sm_win::probes::host_path`] takes them: under WINE, Linux paths too.
fn host_paths(file: &mut File) -> anyhow::Result<()> {
    let paths = [
        ("paths.data", &mut file.paths.data),
        ("paths.exe_profiles", &mut file.paths.exe_profiles),
        ("paths.instances", &mut file.paths.instances),
        ("paths.mods", &mut file.paths.mods),
        ("admin.cert", &mut file.admin.cert),
        ("admin.key", &mut file.admin.key),
        ("public.cert", &mut file.public.cert),
        ("public.key", &mut file.public.key),
    ];
    for (name, path) in paths {
        if let Some(text) = path.as_deref().and_then(Path::to_str) {
            *path = Some(
                hd2sm_win::probes::host_path(text).map_err(|e| anyhow::anyhow!("{name}: {e}"))?,
            );
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct File {
    paths: PathsSection,
    api: ApiSection,
    admin: AdminSection,
    public: PublicSection,
    mods: ModsSection,
    backup: BackupSection,
    setup: SetupSection,
    log: LogSection,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct SetupSection {
    gamespy_host: Option<String>,
    account: Option<String>,
    firewall: bool,
}

impl Default for SetupSection {
    fn default() -> Self {
        Self {
            gamespy_host: None,
            account: None,
            firewall: true,
        }
    }
}

/// What `hd2sm setup` sets up (`[setup]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SetupSettings {
    /// The community master's address for the GameSpy names; never guessed.
    pub gamespy_host: Option<Ipv4Addr>,
    /// The Windows account hd2sm runs as; `None` for the one running setup.
    pub account: Option<String>,
    /// Whether setup makes firewall rules.
    pub firewall: bool,
}

impl SetupSettings {
    fn resolve(section: SetupSection) -> anyhow::Result<Self> {
        let gamespy_host = match section.gamespy_host.as_deref().map(str::trim) {
            None | Some("") => None,
            Some(text) => Some(text.parse::<Ipv4Addr>().ok().with_context(|| {
                format!(
                    "setup.gamespy_host must be the master server's IPv4 address, such as \"198.51.100.7\", not {text:?}"
                )
            })?),
        };
        let account = section
            .account
            .map(|a| a.trim().to_owned())
            .filter(|a| !a.is_empty());
        Ok(Self {
            gamespy_host,
            account,
            firewall: section.firewall,
        })
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct BackupSection {
    daily_at: String,
    keep: usize,
}

impl Default for BackupSection {
    fn default() -> Self {
        Self {
            daily_at: "04:30".into(),
            keep: 14,
        }
    }
}

/// Daily backups (`[backup]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupSettings {
    /// The local time of day; `None` when off.
    pub daily_at: Option<jiff::civil::Time>,
    /// Daily backups kept.
    pub keep: usize,
}

impl BackupSettings {
    fn resolve(section: BackupSection) -> anyhow::Result<Self> {
        let text = section.daily_at.trim();
        let daily_at = if text.eq_ignore_ascii_case("off") {
            None
        } else {
            let parsed = text.split_once(':').and_then(|(h, m)| {
                let (h, m) = (h.trim().parse::<i8>().ok()?, m.trim().parse::<i8>().ok()?);
                jiff::civil::Time::new(h, m, 0, 0).ok()
            });
            Some(parsed.with_context(|| {
                format!("backup.daily_at must be a time such as \"04:30\" or \"off\", not {text:?}")
            })?)
        };
        if !(1..=365).contains(&section.keep) {
            bail!("backup.keep must be 1–365");
        }
        Ok(Self {
            daily_at,
            keep: section.keep,
        })
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct PublicSection {
    bind: Option<SocketAddr>,
    address: Option<String>,
    title: String,
    tls: TlsMode,
    cert: Option<PathBuf>,
    key: Option<PathBuf>,
    trusted_proxies: Vec<String>,
    requests_per_minute: u32,
    downloads_per_hour: u32,
}

impl Default for PublicSection {
    fn default() -> Self {
        Self {
            bind: None,
            address: None,
            title: "Hidden & Dangerous 2 servers".into(),
            tls: TlsMode::Off,
            cert: None,
            key: None,
            trusted_proxies: Vec::new(),
            requests_per_minute: 120,
            downloads_per_hour: 30,
        }
    }
}

/// The public site, when `[public] bind` is set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicSiteSettings {
    pub bind: SocketAddr,
    pub address: Option<String>,
    pub title: String,
    /// Certificate and key files, or plain HTTP.
    pub tls: Option<(PathBuf, PathBuf)>,
    pub trusted_proxies: Vec<IpNet>,
    pub requests_per_minute: u32,
    pub downloads_per_hour: u32,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct ModsSection {
    max_upload_mb: u64,
}

impl Default for ModsSection {
    fn default() -> Self {
        Self {
            max_upload_mb: 1024,
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct PathsSection {
    data: Option<PathBuf>,
    exe_profiles: Option<PathBuf>,
    instances: Option<PathBuf>,
    mods: Option<PathBuf>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct ApiSection {
    bind: SocketAddr,
}

impl Default for ApiSection {
    fn default() -> Self {
        Self {
            bind: SocketAddr::from(([127, 0, 0, 1], 8730)),
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum TlsMode {
    #[default]
    SelfSigned,
    Files,
    Off,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct AdminSection {
    bind: SocketAddr,
    tls: TlsMode,
    hostnames: Vec<String>,
    cert: Option<PathBuf>,
    key: Option<PathBuf>,
    hsts: Option<bool>,
    allow_ips: Vec<String>,
    trusted_proxies: Vec<String>,
    require_totp_for_admins: bool,
    min_password_length: usize,
    extra_origins: Vec<String>,
}

impl Default for AdminSection {
    fn default() -> Self {
        Self {
            bind: SocketAddr::from(([127, 0, 0, 1], 8443)),
            tls: TlsMode::SelfSigned,
            hostnames: Vec::new(),
            cert: None,
            key: None,
            hsts: None,
            allow_ips: Vec::new(),
            trusted_proxies: Vec::new(),
            require_totp_for_admins: true,
            min_password_length: 12,
            extra_origins: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
struct LogSection {
    level: String,
}

impl Default for LogSection {
    fn default() -> Self {
        Self {
            level: "info".into(),
        }
    }
}

/// How the admin listener does TLS.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdminTls {
    /// Made on first run; covers these names besides the defaults.
    SelfSigned {
        hostnames: Vec<String>,
    },
    Files {
        cert: PathBuf,
        key: PathBuf,
    },
    /// Plain HTTP on loopback, behind a reverse proxy.
    Off,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdminSettings {
    pub bind: SocketAddr,
    pub tls: AdminTls,
    pub hsts: bool,
    pub allow_ips: Vec<IpNet>,
    pub trusted_proxies: Vec<IpNet>,
    pub require_totp: bool,
    /// As written in the file; the admin site never goes below 8 (`hd2sm run` warns when it says less).
    pub min_password_length: usize,
    pub extra_origins: Vec<String>,
}

/// The config with every path resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub data_dir: PathBuf,
    pub exe_profiles: Option<PathBuf>,
    /// Where servers' instance folders are built (`<instances>\<server>\game`).
    pub instances_dir: PathBuf,
    /// The mod library (`<mods>\<mod>\<version>\files`).
    pub mods_dir: PathBuf,
    /// The largest mod upload through the admin site.
    pub max_mod_upload_bytes: u64,
    pub api_bind: SocketAddr,
    pub admin: AdminSettings,
    pub public: Option<PublicSiteSettings>,
    pub backup: BackupSettings,
    pub setup: SetupSettings,
    pub log_level: String,
    /// The config file itself (backed up with the database; it need not exist).
    pub config_file: PathBuf,
}

/// Addresses (`192.0.2.7`) and ranges (`192.0.2.0/24`).
fn nets(field: &str, values: &[String]) -> anyhow::Result<Vec<IpNet>> {
    values
        .iter()
        .map(|value| {
            let value = value.trim();
            value
                .parse::<IpNet>()
                .or_else(|_| value.parse::<IpAddr>().map(IpNet::from))
                .with_context(|| format!("admin.{field}: {value:?} is not an address or range"))
        })
        .collect()
}

impl Settings {
    pub fn load(config: &Path) -> anyhow::Result<Self> {
        let file = if config.exists() {
            let text = std::fs::read_to_string(config)
                .with_context(|| format!("cannot read {}", config.display()))?;
            toml::from_str(&text).with_context(|| format!("invalid {}", config.display()))?
        } else {
            File::default()
        };
        Self::resolve(file, config)
    }

    #[cfg(test)]
    pub(crate) fn parse(text: &str, config: &Path) -> anyhow::Result<Self> {
        Self::resolve(toml::from_str(text)?, config)
    }

    fn resolve(mut file: File, config: &Path) -> anyhow::Result<Self> {
        host_paths(&mut file)?;
        if !file.api.bind.ip().is_loopback() {
            bail!(
                "api.bind must be a loopback address (127.0.0.1 or ::1): the control API has no accounts. \
                 Use the admin site from other machines. Got {}",
                file.api.bind
            );
        }
        let base = config.parent().unwrap_or(Path::new("."));
        let data_dir = match file.paths.data {
            Some(data) if data.is_absolute() => data,
            Some(data) => base.join(data),
            None => base.join("data"),
        };
        let in_data = |p: PathBuf| if p.is_absolute() { p } else { data_dir.join(p) };
        let exe_profiles = file.paths.exe_profiles.map(in_data);
        let instances_dir = in_data(file.paths.instances.unwrap_or_else(|| "instances".into()));
        let mods_dir = in_data(file.paths.mods.unwrap_or_else(|| "mods".into()));
        if !(1..=16384).contains(&file.mods.max_upload_mb) {
            bail!("mods.max_upload_mb must be 1–16384");
        }
        let admin = Self::admin(file.admin, file.api.bind, &in_data)?;
        let public = Self::public(file.public, file.api.bind, admin.bind, &in_data)?;
        let backup = BackupSettings::resolve(file.backup)?;
        let setup = SetupSettings::resolve(file.setup)?;
        Ok(Self {
            backup,
            setup,
            config_file: config.to_owned(),
            exe_profiles,
            instances_dir,
            mods_dir,
            max_mod_upload_bytes: file.mods.max_upload_mb * 1024 * 1024,
            api_bind: file.api.bind,
            admin,
            public,
            log_level: file.log.level,
            data_dir,
        })
    }

    fn public(
        section: PublicSection,
        api_bind: SocketAddr,
        admin_bind: SocketAddr,
        in_data: &dyn Fn(PathBuf) -> PathBuf,
    ) -> anyhow::Result<Option<PublicSiteSettings>> {
        let Some(bind) = section.bind else {
            return Ok(None);
        };
        if bind == api_bind || bind == admin_bind {
            bail!("public.bind must differ from api.bind and admin.bind ({bind})");
        }
        if !(10..=6000).contains(&section.requests_per_minute) {
            bail!("public.requests_per_minute must be 10–6000");
        }
        if !(1..=1000).contains(&section.downloads_per_hour) {
            bail!("public.downloads_per_hour must be 1–1000");
        }
        let address = section
            .address
            .map(|a| a.trim().to_owned())
            .filter(|a| !a.is_empty());
        if let Some(address) = &address
            && (address.contains(['/', ' ', '<', '>', '"', ':']) || address.len() > 253)
        {
            bail!("public.address is a host name or an IPv4 address, without a scheme or port");
        }
        let tls = match section.tls {
            TlsMode::Off => {
                if section.cert.is_some() || section.key.is_some() {
                    bail!("public.cert and public.key are only used with public.tls = \"files\"");
                }
                None
            }
            TlsMode::Files => match (section.cert, section.key) {
                (Some(cert), Some(key)) => Some((in_data(cert), in_data(key))),
                _ => bail!("public.tls = \"files\" needs public.cert and public.key"),
            },
            TlsMode::SelfSigned => bail!(
                "public.tls is \"off\" or \"files\": visitors' browsers would not trust a self-signed certificate"
            ),
        };
        Ok(Some(PublicSiteSettings {
            bind,
            address,
            title: section.title.trim().to_owned(),
            tls,
            trusted_proxies: nets("public.trusted_proxies", &section.trusted_proxies)?,
            requests_per_minute: section.requests_per_minute,
            downloads_per_hour: section.downloads_per_hour,
        }))
    }

    fn admin(
        section: AdminSection,
        api_bind: SocketAddr,
        in_data: &dyn Fn(PathBuf) -> PathBuf,
    ) -> anyhow::Result<AdminSettings> {
        if section.bind == api_bind {
            bail!("admin.bind and api.bind must differ ({})", section.bind);
        }
        let files_given = section.cert.is_some() || section.key.is_some();
        if section.tls != TlsMode::SelfSigned && !section.hostnames.is_empty() {
            bail!("admin.hostnames is only used with admin.tls = \"self-signed\"");
        }
        let tls = match section.tls {
            TlsMode::SelfSigned => {
                if files_given {
                    bail!("admin.cert and admin.key are only used with admin.tls = \"files\"");
                }
                AdminTls::SelfSigned {
                    hostnames: section.hostnames,
                }
            }
            TlsMode::Files => match (section.cert, section.key) {
                (Some(cert), Some(key)) => AdminTls::Files {
                    cert: in_data(cert),
                    key: in_data(key),
                },
                _ => bail!("admin.tls = \"files\" needs admin.cert and admin.key"),
            },
            TlsMode::Off => {
                if !section.bind.ip().is_loopback() {
                    bail!(
                        "admin.tls = \"off\" is only allowed on a loopback address, behind a reverse proxy \
                         that does HTTPS; got {}",
                        section.bind
                    );
                }
                if files_given {
                    bail!("admin.cert and admin.key are only used with admin.tls = \"files\"");
                }
                AdminTls::Off
            }
        };
        Ok(AdminSettings {
            bind: section.bind,
            hsts: section.hsts.unwrap_or(tls != AdminTls::Off),
            tls,
            allow_ips: nets("allow_ips", &section.allow_ips)?,
            trusted_proxies: nets("trusted_proxies", &section.trusted_proxies)?,
            require_totp: section.require_totp_for_admins,
            min_password_length: section.min_password_length,
            extra_origins: section.extra_origins,
        })
    }

    /// The public site's logos and banners (`data\branding`).
    pub fn branding_dir(&self) -> PathBuf {
        self.data_dir.join("branding")
    }

    pub fn database(&self) -> PathBuf {
        self.data_dir.join("hd2sm.sqlite")
    }

    pub fn logs_dir(&self) -> PathBuf {
        self.data_dir.join("logs")
    }

    pub fn backups_dir(&self) -> PathBuf {
        self.data_dir.join("backups")
    }

    /// Held by `hd2sm run` while it runs (one `run` per data folder; restore waits for none).
    pub fn run_lock_file(&self) -> PathBuf {
        self.data_dir.join("hd2sm.lock")
    }

    /// The self-signed certificate's folder.
    pub fn tls_dir(&self) -> PathBuf {
        self.data_dir.join("tls")
    }

    /// Where `hd2sm run` writes the first-run setup token while no account exists.
    pub fn setup_token_file(&self) -> PathBuf {
        self.data_dir.join("setup-token.txt")
    }

    /// The admin site's address as a browser on this machine would use it.
    pub fn admin_url(&self) -> String {
        let scheme = if self.admin.tls == AdminTls::Off {
            "http"
        } else {
            "https"
        };
        let bind = self.admin.bind;
        if bind.ip().is_unspecified() {
            format!("{scheme}://localhost:{}", bind.port())
        } else {
            format!("{scheme}://{bind}")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(text: &str) -> anyhow::Result<Settings> {
        Settings::parse(text, Path::new("conf/hd2sm.toml"))
    }

    #[test]
    fn defaults_sit_next_to_the_config() {
        let settings = parse("").unwrap();
        assert_eq!(settings.data_dir, Path::new("conf").join("data"));
        assert_eq!(
            settings.database(),
            Path::new("conf").join("data").join("hd2sm.sqlite")
        );
        assert_eq!(settings.api_bind.to_string(), "127.0.0.1:8730");
        assert_eq!(settings.exe_profiles, None);
        assert_eq!(
            settings.instances_dir,
            Path::new("conf").join("data").join("instances")
        );
        assert_eq!(
            settings.mods_dir,
            Path::new("conf").join("data").join("mods")
        );
        assert_eq!(settings.max_mod_upload_bytes, 1024 * 1024 * 1024);
        assert_eq!(settings.public, None, "no public site unless asked for");
        let public = parse("[public]\nbind = \"0.0.0.0:8080\"\naddress = \" hd2.example.org \"")
            .unwrap()
            .public
            .unwrap();
        assert_eq!(public.bind.to_string(), "0.0.0.0:8080");
        assert_eq!(public.address.as_deref(), Some("hd2.example.org"));
        assert_eq!((public.tls, public.requests_per_minute), (None, 120));
        for bad in [
            "[public]\nbind = \"127.0.0.1:8443\"",
            "[public]\nbind = \"0.0.0.0:8080\"\ntls = \"self-signed\"",
            "[public]\nbind = \"0.0.0.0:8080\"\ntls = \"files\"",
            "[public]\nbind = \"0.0.0.0:8080\"\naddress = \"https://x\"",
            "[public]\nbind = \"0.0.0.0:8080\"\nrequests_per_minute = 1",
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
        assert!(parse("[mods]\nmax_upload_mb = 0").is_err());
        assert_eq!(
            parse("[mods]\nmax_upload_mb = 50")
                .unwrap()
                .max_mod_upload_bytes,
            50 * 1024 * 1024
        );
        assert_eq!(settings.log_level, "info");
        let admin = &settings.admin;
        assert_eq!(admin.bind.to_string(), "127.0.0.1:8443");
        assert_eq!(admin.tls, AdminTls::SelfSigned { hostnames: vec![] });
        assert!(admin.hsts && admin.require_totp);
        assert!(admin.allow_ips.is_empty() && admin.trusted_proxies.is_empty());
        assert_eq!(settings.admin_url(), "https://127.0.0.1:8443");
    }

    #[test]
    fn paths_and_listeners() {
        let text = r#"
            [paths]
            data = "state"
            exe_profiles = "profiles.toml"
            instances = 'H:\hd2sm\instances'
            [api]
            bind = "[::1]:9000"
            [admin]
            bind = "0.0.0.0:9443"
            tls = "files"
            cert = "tls/admin.crt"
            key = 'C:\certs\admin.key'
            allow_ips = ["192.0.2.0/24", "198.51.100.7", "2001:db8::/32"]
            trusted_proxies = ["127.0.0.1"]
            require_totp_for_admins = false
            extra_origins = ["https://admin.example.org"]
            [log]
            level = "debug"
        "#;
        let settings = parse(text).unwrap();
        assert_eq!(settings.data_dir, Path::new("conf").join("state"));
        if cfg!(windows) {
            assert_eq!(settings.instances_dir, Path::new(r"H:\hd2sm\instances"));
        }
        assert_eq!(
            settings.exe_profiles,
            Some(Path::new("conf").join("state").join("profiles.toml"))
        );
        assert_eq!(settings.api_bind.port(), 9000);
        assert_eq!(settings.log_level, "debug");
        let admin = &settings.admin;
        assert_eq!(
            admin.tls,
            AdminTls::Files {
                cert: Path::new("conf").join("state").join("tls/admin.crt"),
                key: PathBuf::from(r"C:\certs\admin.key"),
            }
        );
        assert!(admin.hsts);
        assert_eq!(
            admin.allow_ips,
            ["192.0.2.0/24", "198.51.100.7/32", "2001:db8::/32"]
                .map(|n| n.parse::<IpNet>().unwrap())
        );
        assert_eq!(
            admin.trusted_proxies,
            ["127.0.0.1/32".parse::<IpNet>().unwrap()]
        );
        assert!(!admin.require_totp);
        assert_eq!(admin.min_password_length, 12, "the default");
        let short = parse("[admin]\nmin_password_length = 4").unwrap();
        assert_eq!(
            short.admin.min_password_length, 4,
            "kept as written; raised to 8 where used"
        );
        assert_eq!(admin.extra_origins, ["https://admin.example.org"]);
        assert_eq!(settings.admin_url(), "https://localhost:9443");

        let behind_proxy = parse("[admin]\ntls = \"off\"\nbind = \"127.0.0.1:8080\"").unwrap();
        assert_eq!(behind_proxy.admin.tls, AdminTls::Off);
        assert!(!behind_proxy.admin.hsts);
        assert_eq!(behind_proxy.admin_url(), "http://127.0.0.1:8080");
    }

    #[test]
    fn refuses_unsafe_or_inconsistent_settings() {
        for (text, expected) in [
            ("[api]\nbind = \"0.0.0.0:8730\"", "loopback"),
            (
                "[admin]\ntls = \"off\"\nbind = \"0.0.0.0:8443\"",
                "only allowed on a loopback",
            ),
            (
                "[admin]\ntls = \"files\"\ncert = \"a.crt\"",
                "needs admin.cert and admin.key",
            ),
            ("[admin]\ncert = \"a.crt\"", "only used with"),
            (
                "[admin]\ntls = \"off\"\nhostnames = [\"x\"]",
                "only used with",
            ),
            ("[admin]\nbind = \"127.0.0.1:8730\"", "must differ"),
            (
                "[admin]\nallow_ips = [\"192.0.2.0/33\"]",
                "not an address or range",
            ),
            (
                "[admin]\ntrusted_proxies = [\"proxy\"]",
                "not an address or range",
            ),
            ("[admin]\ntls = \"acme\"", "unknown variant"),
            ("[paths]\ndta = \"x\"", "unknown field"),
            (
                "[backup]\ndaily_at = \"25:00\"",
                "backup.daily_at must be a time",
            ),
            (
                "[backup]\ndaily_at = \"half four\"",
                "backup.daily_at must be a time",
            ),
            ("[backup]\nkeep = 0", "backup.keep must be 1–365"),
        ] {
            let error = format!("{:#}", parse(text).unwrap_err());
            assert!(error.contains(expected), "{text}: {error}");
        }
    }

    #[test]
    fn daily_backups() {
        let defaults = parse("").unwrap();
        assert_eq!(
            defaults.backup.daily_at,
            Some(jiff::civil::Time::constant(4, 30, 0, 0))
        );
        assert_eq!(defaults.backup.keep, 14);
        assert_eq!(defaults.config_file, Path::new("conf/hd2sm.toml"));
        let set = parse("[backup]\ndaily_at = \" 3:05 \"\nkeep = 30").unwrap();
        assert_eq!(
            set.backup.daily_at,
            Some(jiff::civil::Time::constant(3, 5, 0, 0))
        );
        assert_eq!(set.backup.keep, 30);
        assert_eq!(
            parse("[backup]\ndaily_at = \"OFF\"")
                .unwrap()
                .backup
                .daily_at,
            None
        );
    }

    #[test]
    fn setup_section() {
        let defaults = parse("").unwrap().setup;
        assert_eq!(
            defaults,
            SetupSettings {
                gamespy_host: None,
                account: None,
                firewall: true,
            }
        );
        let set = parse(
            "[setup]\ngamespy_host = \" 198.51.100.7 \"\naccount = \"hd2sm\"\nfirewall = false",
        )
        .unwrap()
        .setup;
        assert_eq!(set.gamespy_host, Some(Ipv4Addr::new(198, 51, 100, 7)));
        assert_eq!(set.account.as_deref(), Some("hd2sm"));
        assert!(!set.firewall);
        for bad in ["master.example.org", "2001:db8::1"] {
            let error = parse(&format!("[setup]\ngamespy_host = \"{bad}\""))
                .unwrap_err()
                .to_string();
            assert!(error.contains("IPv4 address"), "{error}");
        }
        assert!(parse("[setup]\nmaster = \"x\"").is_err(), "unknown key");
    }

    #[test]
    fn the_example_file_is_valid_and_matches_the_defaults() {
        let text = include_str!("../../../hd2sm.example.toml");
        let example = parse(text).expect("hd2sm.example.toml must load");
        let defaults = parse("").unwrap();
        assert_eq!(example.data_dir, defaults.data_dir);
        assert_eq!(example.api_bind, defaults.api_bind);
        assert_eq!(example.admin.bind, defaults.admin.bind);
        assert_eq!(example.backup, defaults.backup);
        assert_eq!(example.setup, defaults.setup);
        assert!(example.public.is_none());
    }

    #[test]
    fn missing_file_means_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let settings = Settings::load(&dir.path().join("hd2sm.toml")).unwrap();
        assert_eq!(settings.data_dir, dir.path().join("data"));
    }
}
