//! Opening what every command needs: the database (with its sealer), the exe profiles, logging.

use std::io::IsTerminal;
use std::sync::Arc;

use anyhow::Context;
use hd2sm_core::secrets::Sealer;
use hd2sm_store::Store;
use hd2sm_win::ExeProfiles;
use tracing_appender::non_blocking::WorkerGuard;
use tracing_appender::rolling::{RollingFileAppender, Rotation};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, fmt};

use crate::config::Settings;

/// Days of daily log files kept.
const LOG_FILES_KEPT: usize = 30;

/// What seals stored passwords and TOTP secrets: DPAPI on Windows; elsewhere a key in the data folder's
/// `hd2sm.key`, made at first use (`hd2sm_unix::KeyFileSealer`).
pub fn sealer(settings: &Settings) -> anyhow::Result<Arc<dyn Sealer>> {
    #[cfg(windows)]
    {
        let _ = settings;
        Ok(Arc::new(hd2sm_win::DpapiSealer))
    }
    #[cfg(not(windows))]
    {
        std::fs::create_dir_all(&settings.data_dir)
            .with_context(|| format!("cannot create {}", settings.data_dir.display()))?;
        let key = settings.data_dir.join(hd2sm_unix::KEY_FILE);
        Ok(Arc::new(hd2sm_unix::KeyFileSealer::open_or_create(&key)?))
    }
}

/// The database as it is, to read only (`hd2sm doctor` off Windows, often run as root): never made,
/// migrated or written, and no key made for it; `None` if there is none yet.
pub async fn open_store_to_read(settings: &Settings) -> anyhow::Result<Option<Store>> {
    let path = settings.database();
    if !path.is_file() {
        return Ok(None);
    }
    let key = settings.data_dir.join(hd2sm_unix::KEY_FILE);
    // The key when it is there and sound (doctor says what is wrong with it otherwise); the checks
    // read nothing sealed.
    let sealer: Arc<dyn Sealer> = match key
        .is_file()
        .then(|| hd2sm_unix::KeyFileSealer::open_or_create(&key))
    {
        Some(Ok(sealer)) if !cfg!(windows) => Arc::new(sealer),
        _ => Arc::new(hd2sm_core::secrets::PlainSealer),
    };
    let store = Store::open_to_read(&path, sealer)
        .await
        .with_context(|| format!("cannot read {}", path.display()))?;
    Ok(Some(store))
}

pub async fn open_store(settings: &Settings) -> anyhow::Result<Store> {
    open_store_with(settings, sealer(settings)?).await
}

/// Opens the database; when its schema is about to be updated, backs it up as it is first
/// (`pre-schema-<n>-….zip`).
pub async fn open_store_with(
    settings: &Settings,
    sealer: Arc<dyn Sealer>,
) -> anyhow::Result<Store> {
    std::fs::create_dir_all(&settings.data_dir)
        .with_context(|| format!("cannot create {}", settings.data_dir.display()))?;
    let path = settings.database();
    let found = hd2sm_store::schema_version_of(&path)
        .await
        .with_context(|| format!("cannot read {}", path.display()))?;
    if let Some(found) = found
        && found > 0
        && found < hd2sm_store::SCHEMA_VERSION
    {
        let file = crate::backups::write(
            settings,
            crate::backups::Source::File(&path),
            crate::backups::Kind::PreMigration,
            None,
        )
        .await
        .context(
            "backing up the database before updating its schema failed; it was left as it was",
        )?;
        notice(&format!(
            "the database's schema is updated from {found} to {}; a copy as it was is in {}",
            hd2sm_store::SCHEMA_VERSION,
            file.display()
        ));
    }
    Store::open(&path, sealer)
        .await
        .with_context(|| format!("cannot open {}", path.display()))
}

/// To the log when there is one (`hd2sm run`), else to the terminal.
fn notice(text: &str) {
    if tracing::dispatcher::has_been_set() {
        tracing::info!("{text}");
    } else {
        eprintln!("{text}");
    }
}

/// `hd2sm run`'s hold on its data folder, released when dropped.
pub struct RunLock {
    _file: std::fs::File,
}

impl RunLock {
    /// Takes the lock; an error when another `run` holds it.
    pub fn acquire(settings: &Settings) -> anyhow::Result<Self> {
        let path = settings.run_lock_file();
        match open_exclusive(&path) {
            Ok(file) => Ok(Self { _file: file }),
            Err(Locked::ByAnother) => anyhow::bail!(
                "another hd2sm run uses {} (stop it with `hd2sm stop`)",
                settings.data_dir.display()
            ),
            Err(Locked::Failed(error)) => {
                Err(error).with_context(|| format!("cannot open {}", path.display()))
            }
        }
    }

    /// Whether a `run` holds the lock now.
    pub fn held(settings: &Settings) -> bool {
        matches!(
            open_exclusive(&settings.run_lock_file()),
            Err(Locked::ByAnother)
        )
    }
}

enum Locked {
    ByAnother,
    Failed(std::io::Error),
}

/// The lock file, held: on Windows opened with no sharing; elsewhere with an exclusive advisory lock
/// (`flock`), which ends with the process however it ends.
fn open_exclusive(path: &std::path::Path) -> Result<std::fs::File, Locked> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(0);
    }
    let file = options.open(path).map_err(|error| {
        // ERROR_SHARING_VIOLATION
        if cfg!(windows) && error.raw_os_error() == Some(32) {
            Locked::ByAnother
        } else {
            Locked::Failed(error)
        }
    })?;
    #[cfg(not(windows))]
    match file.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) => return Err(Locked::ByAnother),
        Err(std::fs::TryLockError::Error(error)) => return Err(Locked::Failed(error)),
    }
    Ok(file)
}

/// The built-in profiles plus the host's file, if configured.
pub fn exe_profiles(settings: &Settings) -> anyhow::Result<ExeProfiles> {
    let builtin = ExeProfiles::builtin();
    match &settings.exe_profiles {
        Some(path) => Ok(builtin.merged(ExeProfiles::load(path)?)),
        None => Ok(builtin),
    }
}

/// Logs to the terminal and to daily files in the data folder. Keep the guard alive until exit.
pub fn init_logging(settings: &Settings) -> anyhow::Result<WorkerGuard> {
    let dir = settings.logs_dir();
    std::fs::create_dir_all(&dir).with_context(|| format!("cannot create {}", dir.display()))?;
    let appender = RollingFileAppender::builder()
        .rotation(Rotation::DAILY)
        .filename_prefix("hd2sm")
        .filename_suffix("log")
        .max_log_files(LOG_FILES_KEPT)
        .build(&dir)
        .context("cannot open the log file")?;
    let (file, guard) = tracing_appender::non_blocking(appender);
    let filter =
        EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(&settings.log_level));
    tracing_subscriber::registry()
        .with(filter)
        .with(
            fmt::layer()
                .with_ansi(std::io::stderr().is_terminal())
                .with_writer(std::io::stderr),
        )
        .with(fmt::layer().with_ansi(false).with_writer(file))
        .try_init()
        .context("logging is already set up")?;
    Ok(guard)
}
