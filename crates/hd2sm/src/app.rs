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
    std::fs::create_dir_all(&settings.data_dir)
        .with_context(|| format!("cannot create {}", settings.data_dir.display()))?;
    let path = settings.database();
    Store::open(&path, sealer()?)
        .await
        .with_context(|| format!("cannot open {}", path.display()))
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
