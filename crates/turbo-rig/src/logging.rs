//! Private diagnostics. While the alternate screen is active nothing may be written to the
//! terminal, so tracing goes to an owner-only log file under the global settings directory.

use std::{
    fs::{self, OpenOptions},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::Mutex,
};

use tracing::level_filters::LevelFilter;
use turbo_rig_core::AppError;

/// Where the interactive log is written.
#[must_use]
pub fn log_path(global: &Path) -> PathBuf {
    global.join("logs").join("turbo-rig.log")
}

/// Send tracing output to a private (0600) log file. Never writes to the terminal.
///
/// # Errors
/// Returns an error if the log directory or file cannot be created privately.
pub fn init_private_log(global: &Path) -> Result<PathBuf, AppError> {
    let path = log_path(global);
    let dir = path.parent().unwrap_or(global);
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(|_| AppError::ConfigIo("log directory"))?;
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(&path)
        .map_err(|_| AppError::ConfigIo("log file"))?;
    // `mode` applies only at creation; tighten a pre-existing file too.
    fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o600))
        .map_err(|_| AppError::ConfigIo("log file"))?;
    // A subscriber may already be installed (tests); keeping the first one is fine.
    let _ = tracing_subscriber::fmt()
        .with_writer(Mutex::new(file))
        .with_ansi(false)
        .with_max_level(LevelFilter::INFO)
        .try_init();
    Ok(path)
}
