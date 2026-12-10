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

#[test]
fn parses_prompt_and_tools_overrides() {
    let cli = Cli::parse_from([
        "turbo-rig",
        "--system-prompt-file",
        "/bots/companion.md",
        "--tools",
        "none",
    ]);
    assert_eq!(
        cli.system_prompt_file,
        Some(PathBuf::from("/bots/companion.md"))
    );
    assert_eq!(cli.tools.as_deref(), Some("none"));
    assert!(Cli::try_parse_from(["turbo-rig", "--tools", "some"]).is_err());
}

#[test]
fn overrides_reject_an_unusable_prompt_file() {
    let cli = Cli::parse_from(["turbo-rig", "--system-prompt-file", "/nonexistent/x.md"]);
    assert!(cli.overrides().is_err());
    let cli = Cli::parse_from(["turbo-rig", "--tools", "none"]);
    assert!(cli.overrides().is_ok());
}
