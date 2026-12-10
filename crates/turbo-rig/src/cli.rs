use std::path::PathBuf;

use clap::Parser;
use turbo_rig_core::config::{CliOverrides, ToolSet};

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
    /// Replace the built-in coding-agent system prompt with this file's contents.
    #[arg(long, value_name = "PATH")]
    pub system_prompt_file: Option<PathBuf>,
    /// Tools offered to the model: `all` (default) or `none` for a plain chat.
    #[arg(long, value_name = "all|none", value_parser = ["all", "none"])]
    pub tools: Option<String>,
    /// Resume a saved session of this project by its id (see `--list-sessions`).
    #[arg(long, value_name = "ID", conflicts_with = "list_sessions")]
    pub resume: Option<String>,
    /// List this project's saved sessions and exit.
    #[arg(long)]
    pub list_sessions: bool,
}

impl Cli {
    /// The settings overrides named on the command line.
    ///
    /// # Errors
    /// Returns an error when the system prompt file cannot be used.
    pub fn overrides(&self) -> Result<CliOverrides, turbo_rig_core::AppError> {
        let tools = self
            .tools
            .as_deref()
            .map(str::parse::<ToolSet>)
            .transpose()?;
        CliOverrides::from_args(self.system_prompt_file.as_deref(), tools)
    }
}
