use std::path::PathBuf;

use clap::Parser;

/// Startup options; configuration loading is implemented in a later task.
#[derive(Clone, Debug, Parser)]
#[command(version, about = "Native terminal coding harness")]
pub struct Cli {
    /// Project root to use.
    #[arg(long)]
    pub project: Option<PathBuf>,
    /// Global configuration directory.
    #[arg(long)]
    pub config_dir: Option<PathBuf>,
    /// Validate configuration (not yet implemented).
    #[arg(long)]
    pub check_config: bool,
}
