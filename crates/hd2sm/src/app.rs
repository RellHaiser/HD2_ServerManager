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

pub fn sealer() -> anyhow::Result<Arc<dyn Sealer>> {
    #[cfg(windows)]
    {
        Ok(Arc::new(hd2sm_win::DpapiSealer))
    }
    #[cfg(not(windows))]
    {
        anyhow::bail!("hd2sm seals stored passwords with Windows DPAPI and needs Windows")
    }
}

pub async fn open_store(settings: &Settings) -> anyhow::Result<Store> {
    open_store_with(settings, sealer()?).await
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
            Err(error) if is_sharing_violation(&error) => anyhow::bail!(
                "another hd2sm run uses {} (stop it with `hd2sm stop`)",
                settings.data_dir.display()
            ),
            Err(error) => Err(error).with_context(|| format!("cannot open {}", path.display())),
        }
    }

    /// Whether a `run` holds the lock now.
    pub fn held(settings: &Settings) -> bool {
        open_exclusive(&settings.run_lock_file()).is_err_and(|e| is_sharing_violation(&e))
    }
}

fn open_exclusive(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(0);
    }
    options.open(path)
}

fn is_sharing_violation(error: &std::io::Error) -> bool {
    // ERROR_SHARING_VIOLATION
    cfg!(windows) && error.raw_os_error() == Some(32)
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
