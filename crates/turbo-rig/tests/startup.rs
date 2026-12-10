use std::process::Command;

#[cfg(target_os = "linux")]
fn assert_no_network_calls(args: &[&str], succeeds: bool) {
    let directory = tempfile::tempdir().expect("create trace directory");
    let trace = directory.path().join("network.trace");
    let output = Command::new("strace")
        .args(["-f", "-e", "trace=network", "-o"])
        .arg(&trace)
        .arg(env!("CARGO_BIN_EXE_turbo-rig"))
        .args(args)
        .env_clear()
        .output()
        .expect("strace is required for the offline startup contract");
    assert_eq!(output.status.success(), succeeds);
    let network_calls = std::fs::read_to_string(trace).expect("read network trace");
    assert!(
        !network_calls
            .lines()
            .any(|line| line.contains("socket(") || line.contains("connect(")),
        "startup attempted network syscalls: {network_calls}"
    );
}

#[test]
fn startup_help_is_offline() {
    let output = Command::new(env!("CARGO_BIN_EXE_turbo-rig"))
        .env_clear()
        .arg("--help")
        .output()
        .expect("run binary help");
    assert!(output.status.success());
    assert!(String::from_utf8_lossy(&output.stdout).contains("--project"));
    #[cfg(target_os = "linux")]
    assert_no_network_calls(&["--help"], true);
}

#[test]
fn version_exits_successfully() {
    let output = Command::new(env!("CARGO_BIN_EXE_turbo-rig"))
        .env_clear()
        .arg("--version")
        .output()
        .expect("run binary version");
    assert!(output.status.success());
}

#[test]
fn launch_without_a_terminal_fails_offline_with_a_clear_message() {
    // The interface needs a terminal; with none attached (and no configuration) it must say so
    // and exit nonzero without any network access.
    let output = Command::new(env!("CARGO_BIN_EXE_turbo-rig"))
        .env_clear()
        .output()
        .expect("run binary without a terminal");
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("interactive terminal is required"));
    #[cfg(target_os = "linux")]
    assert_no_network_calls(&[], false);
}

#[test]
fn config_check_reports_errors_without_exposing_values() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    let global = dir.path().join("global");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::create_dir_all(&global).unwrap();
    std::fs::write(
        global.join("config.toml"),
        "unknown = 'fixture-secret-value'\n",
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_turbo-rig"))
        .env_clear()
        .arg("--check-config")
        .arg("--project")
        .arg(&project)
        .arg("--config-dir")
        .arg(&global)
        .output()
        .expect("run config check");
    assert!(!output.status.success());
    let combined = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(combined.contains("config.toml"));
    assert!(!combined.contains("fixture-secret-value"));
}

#[test]
fn xdg_config_home_is_used_and_no_git_project_falls_back_to_launch_directory() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    let xdg = dir.path().join("xdg");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::create_dir_all(xdg.join("turbo-rig")).unwrap();
    std::fs::write(xdg.join("turbo-rig/config.toml"), "bogus = true\n").unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_turbo-rig"))
        .env_clear()
        .env("XDG_CONFIG_HOME", &xdg)
        .current_dir(&project)
        .arg("--check-config")
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("config.toml"));
}

#[cfg(target_os = "linux")]
#[test]
fn configured_check_config_uses_no_network_syscalls() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    let global = dir.path().join("global");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::create_dir_all(&global).unwrap();
    std::fs::write(
        global.join("config.toml"),
        "[providers.demo]\nbackend = 'openai'\nendpoint = 'https://example.com'\n",
    )
    .unwrap();
    let trace = dir.path().join("network.trace");
    let output = Command::new("strace")
        .args(["-f", "-e", "trace=network", "-o"])
        .arg(&trace)
        .arg(env!("CARGO_BIN_EXE_turbo-rig"))
        .env_clear()
        .arg("--check-config")
        .arg("--project")
        .arg(&project)
        .arg("--config-dir")
        .arg(&global)
        .output()
        .unwrap();
    assert!(output.status.success());
    let text = std::fs::read_to_string(trace).unwrap();
    assert!(
        !text
            .lines()
            .any(|line| line.contains("socket(") || line.contains("connect("))
    );
}

#[test]
fn config_check_succeeds_for_empty_configuration() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    std::fs::create_dir_all(&project).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_turbo-rig"))
        .env_clear()
        .arg("--check-config")
        .arg("--project")
        .arg(&project)
        .arg("--config-dir")
        .arg(dir.path().join("config"))
        .output()
        .unwrap();
    assert!(output.status.success());
}

#[test]
fn listing_sessions_prints_nothing_for_a_project_without_any_and_stays_offline() {
    let dir = tempfile::tempdir().expect("temp dir");
    let project = dir.path().join("project");
    let state = dir.path().join("state");
    std::fs::create_dir_all(&project).unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_turbo-rig"))
        .env_clear()
        .env("XDG_STATE_HOME", &state)
        .env("HOME", dir.path())
        .arg("--project")
        .arg(&project)
        .arg("--config-dir")
        .arg(dir.path().join("global"))
        .arg("--list-sessions")
        .output()
        .expect("run binary");
    assert!(output.status.success(), "{output:?}");
    assert!(output.stdout.is_empty());
}

/// A state directory that is a symlink into the project is inside it, however it is spelled.
#[test]
fn a_state_directory_linked_into_the_project_disables_persistence() {
    let dir = tempfile::tempdir().expect("temp dir");
    let project = dir.path().join("project");
    std::fs::create_dir_all(project.join("private-state")).unwrap();
    let alias = dir.path().join("state-alias");
    std::os::unix::fs::symlink(project.join("private-state"), &alias).unwrap();
    assert!(turbo_rig::sessions::store_outside(&alias, &project).is_none());
    assert!(turbo_rig::sessions::store_outside(&alias.join("new"), &project).is_none());
    assert!(turbo_rig::sessions::store_outside(&project.join("state"), &project).is_none());
    assert!(turbo_rig::sessions::store_outside(&dir.path().join("elsewhere"), &project).is_some());
}

/// Even a store handed out earlier refuses to write once its root resolves into the project,
/// and nothing is created there.
#[test]
fn a_link_made_after_startup_is_refused_by_the_store() {
    use turbo_rig_core::{
        ProjectId, SessionId,
        sessions::{SessionError, SessionSnapshot},
    };
    let dir = tempfile::tempdir().expect("temp dir");
    let project = dir.path().join("project");
    let target = project.join("private-state");
    std::fs::create_dir_all(&target).unwrap();
    // A private target, so only the location rule can stop the write.
    std::fs::set_permissions(&target, std::os::unix::fs::PermissionsExt::from_mode(0o700)).unwrap();
    let root = dir.path().join("state");
    let store = turbo_rig::sessions::store_outside(&root, &project).expect("outside at first");
    std::os::unix::fs::symlink(&target, &root).unwrap();
    let snapshot = SessionSnapshot {
        project: ProjectId("p1".into()),
        session: SessionId("s1".into()),
        sequence: 1,
        model: None,
        history: Vec::new(),
        events: Vec::new(),
        turns: Vec::new(),
    };
    let error = store.save(&snapshot).expect_err("refused");
    assert!(matches!(
        error,
        turbo_rig_core::AppError::Session(SessionError::Insecure)
    ));
    assert_eq!(std::fs::read_dir(&target).unwrap().count(), 0);
}

#[test]
fn config_check_validates_the_prompt_and_tools_flags() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    let global = dir.path().join("global");
    std::fs::create_dir_all(&project).unwrap();
    std::fs::create_dir_all(&global).unwrap();
    let prompt = dir.path().join("companion.md");
    std::fs::write(&prompt, "You are Pip.").unwrap();
    let check = |args: &[&std::ffi::OsStr]| {
        Command::new(env!("CARGO_BIN_EXE_turbo-rig"))
            .env_clear()
            .arg("--check-config")
            .arg("--project")
            .arg(&project)
            .arg("--config-dir")
            .arg(&global)
            .args(args)
            .output()
            .unwrap()
    };
    let ok = check(&[
        "--system-prompt-file".as_ref(),
        prompt.as_os_str(),
        "--tools".as_ref(),
        "none".as_ref(),
    ]);
    assert!(
        ok.status.success(),
        "{}",
        String::from_utf8_lossy(&ok.stderr)
    );
    let missing = dir.path().join("missing.md");
    let bad = check(&["--system-prompt-file".as_ref(), missing.as_os_str()]);
    assert!(!bad.status.success());
    assert!(!String::from_utf8_lossy(&bad.stderr).contains("You are Pip"));
    assert!(
        !check(&["--tools".as_ref(), "some".as_ref()])
            .status
            .success()
    );
}
