use std::process::Command;

#[cfg(target_os = "linux")]
fn assert_no_network_calls(args: &[&str]) {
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
    assert!(output.status.success());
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
    assert_no_network_calls(&["--help"]);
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
fn unconfigured_launch_exits_without_a_provider() {
    let output = Command::new(env!("CARGO_BIN_EXE_turbo-rig"))
        .env_clear()
        .output()
        .expect("run binary without configuration");
    assert!(output.status.success());
    #[cfg(target_os = "linux")]
    assert_no_network_calls(&[]);
}

#[test]
fn unsupported_config_check_fails_instead_of_claiming_success() {
    let output = Command::new(env!("CARGO_BIN_EXE_turbo-rig"))
        .env_clear()
        .arg("--check-config")
        .output()
        .expect("run unimplemented config check");
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("not implemented"));
}
