use clap::Parser;
use std::path::PathBuf;
use turbo_rig::cli::Cli;

#[test]
fn parses_explicit_startup_paths_and_check_flag() {
    let cli = Cli::parse_from([
        "turbo-rig",
        "--project",
        "/project",
        "--config-dir",
        "/config",
        "--check-config",
    ]);
    assert_eq!(cli.project, Some(PathBuf::from("/project")));
    assert_eq!(cli.config_dir, Some(PathBuf::from("/config")));
    assert!(cli.check_config);
}
