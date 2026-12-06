use std::path::PathBuf;

use clap::Parser;

/// Startup options.
#[derive(Clone, Debug, Parser)]
#[command(version, about = "Native terminal coding harness")]
pub struct Cli {
    /// Project root to use.
    #[arg(long)]
    pub project: Option<PathBuf>,
    /// Global configuration directory.
    #[arg(long)]
    pub config_dir: Option<PathBuf>,
    /// Validate configuration without network access.
    #[arg(long)]
    pub check_config: bool,
    /// Resume a saved session of this project by its id (see `--list-sessions`).
    #[arg(long, value_name = "ID", conflicts_with = "list_sessions")]
    pub resume: Option<String>,
    /// List this project's saved sessions and exit.
    #[arg(long)]
    pub list_sessions: bool,
}
