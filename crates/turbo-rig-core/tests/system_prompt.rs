#[path = "support/runtime.rs"]
mod support;

use std::fs;

use support::{FakeService, Harness, Setup, Step};
use turbo_rig_core::{
    AppError, TurnOutcome,
    config::{
        CliOverrides, ConfigLoader, ConfigPaths, EnvOverrides, Origin, SettingsPatch, ToolSet,
        TrustStore,
    },
};

fn fixture() -> (tempfile::TempDir, ConfigPaths) {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    let global = dir.path().join("global");
    fs::create_dir_all(project.join(".turbo-rig/prompts")).unwrap();
    fs::create_dir_all(global.join("prompts")).unwrap();
    let paths = ConfigPaths::discover(Some(&project), Some(&global)).unwrap();
    (dir, paths)
}

fn load(paths: &ConfigPaths) -> Result<turbo_rig_core::config::ConfigSnapshot, AppError> {
    ConfigLoader::load(paths, &EnvOverrides::default(), &CliOverrides::default())
}

fn trust(paths: &ConfigPaths) {
    let snapshot = load(paths).unwrap();
    TrustStore::new(paths)
        .approve(&snapshot.project_id, &snapshot.project_digest)
        .unwrap();
}

#[test]
fn defaults_leave_the_prompt_and_tools_alone() {
    let (_dir, paths) = fixture();
    let snapshot = load(&paths).unwrap();
    assert_eq!(snapshot.settings.system_prompt, None);
    assert_eq!(snapshot.settings.tools, ToolSet::All);
    assert_eq!(snapshot.origins.system_prompt, Origin::Default);
    assert_eq!(snapshot.origins.tools, Origin::Default);
}

#[test]
fn global_files_apply_and_are_recorded() {
    let (_dir, paths) = fixture();
    fs::write(paths.global.join("prompts/system.md"), "You are Pip.\n").unwrap();
    fs::write(
        paths.global.join("config.toml"),
        "[agent]\ntools = 'none'\n",
    )
    .unwrap();
    let snapshot = load(&paths).unwrap();
    assert_eq!(
        snapshot.settings.system_prompt.as_deref(),
        Some("You are Pip.\n")
    );
    assert_eq!(snapshot.settings.tools, ToolSet::None);
    assert_eq!(snapshot.origins.system_prompt, Origin::Global);
    assert_eq!(snapshot.origins.tools, Origin::Global);
}

#[test]
fn project_prompt_waits_for_trust_and_then_wins() {
    let (_dir, paths) = fixture();
    fs::write(paths.global.join("prompts/system.md"), "global").unwrap();
    fs::write(paths.project.join("prompts/system.md"), "project").unwrap();
    let before = load(&paths).unwrap();
    assert!(!before.project_trusted);
    assert!(before.unapplied_project.is_some());
    assert_eq!(before.settings.system_prompt.as_deref(), Some("global"));
    trust(&paths);
    let after = load(&paths).unwrap();
    assert_eq!(after.settings.system_prompt.as_deref(), Some("project"));
    assert_eq!(after.origins.system_prompt, Origin::Project);
}

#[test]
fn adding_or_changing_a_project_prompt_invalidates_trust() {
    let (_dir, paths) = fixture();
    fs::write(paths.project.join("config.toml"), "approval_mode = 'ask'\n").unwrap();
    trust(&paths);
    assert!(load(&paths).unwrap().project_trusted);
    let file = paths.project.join("prompts/system.md");
    fs::write(&file, "one").unwrap();
    assert!(!load(&paths).unwrap().project_trusted);
    trust(&paths);
    fs::write(&file, "two").unwrap();
    assert!(!load(&paths).unwrap().project_trusted);
}

#[test]
fn oversized_and_symlinked_prompts_are_rejected() {
    let (dir, paths) = fixture();
    let file = paths.global.join("prompts/system.md");
    fs::write(&file, vec![b'a'; 256 * 1024]).unwrap();
    assert!(load(&paths).is_ok());
    fs::write(&file, vec![b'a'; 256 * 1024 + 1]).unwrap();
    assert!(matches!(load(&paths), Err(AppError::ConfigInputTooLarge)));
    fs::remove_file(&file).unwrap();
    let target = dir.path().join("target.md");
    fs::write(&target, "x").unwrap();
    std::os::unix::fs::symlink(&target, &file).unwrap();
    assert!(matches!(load(&paths), Err(AppError::ConfigInputType)));
}

#[test]
fn non_utf8_prompt_and_invalid_tools_are_rejected() {
    let (_dir, paths) = fixture();
    let file = paths.global.join("prompts/system.md");
    fs::write(&file, [0xff, 0xfe]).unwrap();
    assert!(load(&paths).is_err());
    fs::remove_file(&file).unwrap();
    for bad in [
        "tools = 'some'",
        "tools = ['read']",
        "tools = 1",
        "other = 1",
    ] {
        fs::write(
            paths.global.join("config.toml"),
            format!("[agent]\n{bad}\n"),
        )
        .unwrap();
        assert!(load(&paths).is_err(), "{bad}");
    }
}

#[test]
fn cli_overrides_win_and_are_recorded() {
    let (dir, paths) = fixture();
    fs::write(paths.global.join("prompts/system.md"), "global").unwrap();
    fs::write(paths.global.join("config.toml"), "[agent]\ntools = 'all'\n").unwrap();
    let file = dir.path().join("bot.md");
    fs::write(&file, "You are Pip.").unwrap();
    let cli = CliOverrides::from_args(Some(&file), Some(ToolSet::None)).unwrap();
    let snapshot = ConfigLoader::load(&paths, &EnvOverrides::default(), &cli).unwrap();
    assert_eq!(
        snapshot.settings.system_prompt.as_deref(),
        Some("You are Pip.")
    );
    assert_eq!(snapshot.settings.tools, ToolSet::None);
    assert_eq!(snapshot.origins.system_prompt, Origin::Cli);
    assert_eq!(snapshot.origins.tools, Origin::Cli);
    // Neither flag leaves the patch empty.
    assert_eq!(
        CliOverrides::from_args(None, None).unwrap().patch,
        SettingsPatch::default()
    );
}

#[test]
fn cli_prompt_file_gets_the_same_checks() {
    let dir = tempfile::tempdir().unwrap();
    let from = |path: &std::path::Path| CliOverrides::from_args(Some(path), None);
    assert!(from(&dir.path().join("missing.md")).is_err());
    let big = dir.path().join("big.md");
    fs::write(&big, vec![b'a'; 256 * 1024 + 1]).unwrap();
    assert!(matches!(from(&big), Err(AppError::ConfigInputTooLarge)));
    let bad = dir.path().join("bad.md");
    fs::write(&bad, [0xff]).unwrap();
    assert!(from(&bad).is_err());
    assert!(
        from(dir.path()).is_err(),
        "a directory is not a regular file"
    );
    let link = dir.path().join("link.md");
    fs::write(dir.path().join("real.md"), "x").unwrap();
    std::os::unix::fs::symlink(dir.path().join("real.md"), &link).unwrap();
    assert!(matches!(from(&link), Err(AppError::ConfigInputType)));
}

async fn request_for(cli: CliOverrides, global: &[(&str, &str)]) -> serde_json::Value {
    let service = FakeService::scripted([Step::text("hi")]);
    let mut setup = Setup::new(&service);
    setup.cli = cli;
    let dir = tempfile::tempdir().unwrap();
    let (project, config) = (dir.path().join("project"), dir.path().join("global"));
    fs::create_dir_all(config.join("prompts")).unwrap();
    for (name, text) in global {
        fs::write(config.join(name), text).unwrap();
    }
    setup.reuse = Some((project, config));
    let mut h = Harness::start(setup);
    h.submit("hello").await;
    assert_eq!(
        h.auto_approve_until_finished().await,
        TurnOutcome::Completed
    );
    let requests = service.requests();
    assert_eq!(requests.len(), 1);
    serde_json::to_value(&requests[0]).unwrap()
}

fn system_text(request: &serde_json::Value) -> String {
    request["chat_history"][0].to_string()
}

#[tokio::test]
async fn default_request_keeps_the_coding_prompt_and_every_tool() {
    let request = request_for(CliOverrides::default(), &[]).await;
    let text = system_text(&request);
    assert!(text.contains("You are a coding agent working in the user's project."));
    assert!(text.contains("never repeat it blindly"));
    assert_eq!(request["tools"].as_array().unwrap().len(), 7);
}

#[tokio::test]
async fn custom_prompt_with_tools_keeps_the_tool_guidance() {
    let request = request_for(
        CliOverrides::default(),
        &[("prompts/system.md", "You are Pip, a friendly companion.")],
    )
    .await;
    let text = system_text(&request);
    assert!(text.contains("You are Pip, a friendly companion."));
    assert!(!text.contains("coding agent"));
    assert!(text.contains("never repeat it blindly"));
    assert_eq!(request["tools"].as_array().unwrap().len(), 7);
}

#[tokio::test]
async fn companion_run_sends_the_prompt_alone_and_no_tool_definitions() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("companion.md");
    fs::write(&file, "You are Pip, a friendly companion.").unwrap();
    let cli = CliOverrides::from_args(Some(&file), Some(ToolSet::None)).unwrap();
    let request = request_for(cli, &[]).await;
    let text = system_text(&request);
    assert!(text.contains("You are Pip, a friendly companion."));
    assert!(!text.contains("coding agent"));
    assert!(!text.contains("approval"));
    assert!(request["tools"].as_array().unwrap().is_empty());
    assert!(request["tool_choice"].is_null());
}

#[tokio::test]
async fn tools_none_from_config_drops_tools_and_keeps_the_default_intro() {
    let request = request_for(
        CliOverrides::default(),
        &[("config.toml", "[agent]\ntools = 'none'\n")],
    )
    .await;
    assert!(request["tools"].as_array().unwrap().is_empty());
    assert!(system_text(&request).contains("coding agent"));
}
