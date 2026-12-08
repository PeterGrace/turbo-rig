use std::fs;

use proptest::prelude::*;
use turbo_rig_core::config::{
    ApprovalMode, CliOverrides, ConfigLoader, ConfigPaths, EnvOverrides, Origin, Provider,
    SettingsPatch, TrustStore,
};
use turbo_rig_core::{ProviderName, ServerId};

fn fixture() -> (tempfile::TempDir, ConfigPaths) {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    let global = dir.path().join("global");
    fs::create_dir_all(project.join(".turbo-rig")).unwrap();
    fs::create_dir_all(&global).unwrap();
    let paths = ConfigPaths::discover(Some(&project), Some(&global)).unwrap();
    (dir, paths)
}

#[test]
fn approval_mode_process_environment() {
    use std::ffi::OsString;
    #[cfg(unix)]
    use std::os::unix::ffi::OsStringExt;
    use std::process::Command;

    let cases = [
        ("absent", None),
        ("ask", Some(OsString::from("ask"))),
        ("auto", Some(OsString::from("auto"))),
        ("dangerous", Some(OsString::from("dangerous"))),
        ("invalid", Some(OsString::from("invalid-private-value"))),
        #[cfg(unix)]
        (
            "non_utf8",
            Some(OsString::from_vec(b"private-value-\xff".to_vec())),
        ),
    ];
    for (case, value) in cases {
        let mut command = Command::new("timeout");
        command
            .args(["--kill-after=1s", "10s"])
            .arg(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "approval_mode_process_environment_child",
                "--nocapture",
            ])
            .env("TURBO_TEST_APPROVAL_CASE", case)
            .env_remove("TURBO_RIG_APPROVAL_MODE");
        if let Some(value) = value {
            command.env("TURBO_RIG_APPROVAL_MODE", value);
        }
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "{case}: child failed or timed out: {}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
    }
}

#[test]
fn approval_mode_process_environment_child() {
    let Ok(case) = std::env::var("TURBO_TEST_APPROVAL_CASE") else {
        return;
    };
    let expected = match case.as_str() {
        "absent" => None,
        "ask" => Some(ApprovalMode::Ask),
        "auto" => Some(ApprovalMode::Auto),
        "dangerous" => Some(ApprovalMode::Dangerous),
        "invalid" | "non_utf8" => {
            let error = EnvOverrides::from_process().unwrap_err();
            assert!(matches!(
                error,
                turbo_rig_core::AppError::InvalidConfig("TURBO_RIG_APPROVAL_MODE")
            ));
            assert_eq!(
                error.to_string(),
                "invalid configuration in TURBO_RIG_APPROVAL_MODE; check its syntax and supported keys"
            );
            assert_eq!(
                format!("{error:?}"),
                "InvalidConfig(\"TURBO_RIG_APPROVAL_MODE\")"
            );
            return;
        }
        _ => panic!("unknown approval test case"),
    };
    let env = EnvOverrides::from_process().unwrap();
    assert_eq!(env.patch.approval_mode, expected);
    let (_dir, paths) = fixture();
    let snapshot = ConfigLoader::load(&paths, &env, &CliOverrides::default()).unwrap();
    assert_eq!(
        snapshot.settings.approval_mode,
        expected.unwrap_or(ApprovalMode::Ask)
    );
    assert_eq!(
        snapshot.origins.approval_mode,
        if expected.is_some() {
            Origin::Environment
        } else {
            Origin::Default
        }
    );
}

#[test]
fn untrusted_project_entry_is_previewed_without_mixing_credentials() {
    let (_dir, paths) = fixture();
    fs::write(paths.global.join("config.toml"), "[providers.demo]\nbackend = 'openai'\nendpoint = 'https://global.example.com'\ncredential = 'GLOBAL_KEY'\n").unwrap();
    fs::write(paths.project.join("config.toml"), "[providers.demo]\nbackend = 'openai'\nendpoint = 'https://project.example.com'\ncredential = 'PROJECT_KEY'\n").unwrap();
    let snapshot =
        ConfigLoader::load(&paths, &EnvOverrides::default(), &CliOverrides::default()).unwrap();
    let entry = &snapshot.settings.providers[&ProviderName("demo".into())];
    assert_eq!(
        entry.endpoint.as_deref(),
        Some("https://global.example.com")
    );
    assert_eq!(entry.credential.as_deref(), Some("GLOBAL_KEY"));
    assert_eq!(
        snapshot.origins.providers[&ProviderName("demo".into())],
        Origin::Global
    );
    assert!(snapshot.unapplied_project.is_some());
}

#[test]
fn higher_priority_entries_replace_entire_entries_and_record_origins() {
    let (_dir, paths) = fixture();
    fs::write(paths.global.join("config.toml"), "approval_mode = 'auto'\n[providers.demo]\nbackend = 'openai'\nendpoint = 'https://global.example.com'\ncredential = 'GLOBAL_KEY'\n").unwrap();
    fs::write(paths.project.join("config.toml"), "approval_mode = 'dangerous'\n[providers.demo]\nbackend = 'openai'\nendpoint = 'https://project.example.com'\n").unwrap();
    let initial =
        ConfigLoader::load(&paths, &EnvOverrides::default(), &CliOverrides::default()).unwrap();
    TrustStore::new(&paths)
        .approve(&initial.project_id, &initial.project_digest)
        .unwrap();
    let trusted =
        ConfigLoader::load(&paths, &EnvOverrides::default(), &CliOverrides::default()).unwrap();
    let name = ProviderName("demo".into());
    assert_eq!(
        trusted.settings.providers[&name].endpoint.as_deref(),
        Some("https://project.example.com")
    );
    assert_eq!(trusted.settings.providers[&name].credential, None);
    assert_eq!(trusted.origins.providers[&name], Origin::Project);
    let mut env = EnvOverrides {
        patch: SettingsPatch {
            approval_mode: Some(ApprovalMode::Auto),
            ..Default::default()
        },
    };
    env.patch.providers.insert(
        name.clone(),
        Provider {
            backend: "custom".into(),
            endpoint: Some("https://env.example.com".into()),
            credential: Some("ENV_KEY".into()),
            models: vec![],
        },
    );
    let cli = CliOverrides {
        patch: SettingsPatch {
            approval_mode: Some(ApprovalMode::Ask),
            ..Default::default()
        },
    };
    let result = ConfigLoader::load(&paths, &env, &cli).unwrap();
    assert_eq!(result.settings.approval_mode, ApprovalMode::Ask);
    assert_eq!(result.origins.approval_mode, Origin::Cli);
    assert_eq!(
        result.settings.providers[&name].credential.as_deref(),
        Some("ENV_KEY")
    );
    assert_eq!(result.origins.providers[&name], Origin::Environment);
}

#[test]
fn project_server_replaces_global_server_without_credential_mixing() {
    let (_dir, paths) = fixture();
    fs::write(paths.global.join("mcp.json"), r#"{"mcpServers":{"demo":{"transport":"http","url":"https://global.example.com","credential":"GLOBAL_KEY"}}}"#).unwrap();
    fs::write(
        paths.project.join("mcp.json"),
        r#"{"mcpServers":{"demo":{"transport":"http","url":"https://project.example.com"}}}"#,
    )
    .unwrap();
    let first =
        ConfigLoader::load(&paths, &EnvOverrides::default(), &CliOverrides::default()).unwrap();
    TrustStore::new(&paths)
        .approve(&first.project_id, &first.project_digest)
        .unwrap();
    let result =
        ConfigLoader::load(&paths, &EnvOverrides::default(), &CliOverrides::default()).unwrap();
    match &result.settings.servers[&ServerId("demo".into())] {
        turbo_rig_core::config::McpServer::Http {
            url, credential, ..
        } => {
            assert_eq!(url, "https://project.example.com");
            assert_eq!(credential, &None);
        }
        _ => panic!("wrong transport"),
    }
}

#[test]
fn empty_project_ui_does_not_erase_global_theme() {
    let (_dir, paths) = fixture();
    fs::write(paths.global.join("config.toml"), "[ui]\ntheme = 'global'\n").unwrap();
    fs::write(paths.project.join("config.toml"), "[ui]\n").unwrap();
    let preview =
        ConfigLoader::load(&paths, &EnvOverrides::default(), &CliOverrides::default()).unwrap();
    TrustStore::new(&paths)
        .approve(&preview.project_id, &preview.project_digest)
        .unwrap();
    let result =
        ConfigLoader::load(&paths, &EnvOverrides::default(), &CliOverrides::default()).unwrap();
    assert_eq!(result.settings.ui.theme.as_deref(), Some("global"));
    assert_eq!(result.origins.ui, Origin::Global);
}

#[test]
fn unchanged_limits_keep_default_provenance() {
    let (_dir, paths) = fixture();
    fs::write(
        paths.global.join("config.toml"),
        "[limits]\nshell_seconds = 60\n",
    )
    .unwrap();
    let snapshot =
        ConfigLoader::load(&paths, &EnvOverrides::default(), &CliOverrides::default()).unwrap();
    assert_eq!(
        snapshot.origins.limits.get("shell_seconds"),
        Some(&Origin::Global)
    );
    assert_eq!(
        snapshot.origins.limits.get("provider_request_seconds"),
        Some(&Origin::Default)
    );
    assert_eq!(snapshot.origins.limits.len(), 12);
}

#[test]
fn invalid_types_are_rejected() {
    let (_dir, paths) = fixture();
    fs::write(
        paths.global.join("config.toml"),
        "[limits]\nshell_seconds = 'not a number'\n",
    )
    .unwrap();
    assert!(
        ConfigLoader::load(&paths, &EnvOverrides::default(), &CliOverrides::default()).is_err()
    );
}

#[test]
fn unknown_configuration_keys_are_rejected_without_echoing_values() {
    let (_dir, paths) = fixture();
    fs::write(
        paths.global.join("config.toml"),
        "unknown = 'secret-example'\n",
    )
    .unwrap();
    let err =
        ConfigLoader::load(&paths, &EnvOverrides::default(), &CliOverrides::default()).unwrap_err();
    assert!(!err.to_string().contains("secret-example"));
}

proptest! {
    #[test]
    fn repeated_layered_merges_are_deterministic(global in "[a-z]{1,12}", project in "[a-z]{1,12}", env in "[a-z]{1,12}") {
        let (_dir, paths) = fixture();
        fs::write(paths.global.join("config.toml"), format!("[ui]\ntheme = '{global}'\n")).unwrap();
        fs::write(paths.project.join("config.toml"), format!("[ui]\ntheme = '{project}'\n")).unwrap();
        let empty = ConfigLoader::load(&paths, &EnvOverrides::default(), &CliOverrides::default()).unwrap();
        TrustStore::new(&paths).approve(&empty.project_id, &empty.project_digest).unwrap();
        let overrides = EnvOverrides { patch: SettingsPatch { ui: Some(turbo_rig_core::config::UiSettings { theme: Some(env), ..Default::default() }), ..Default::default() } };
        let one = ConfigLoader::load(&paths, &overrides, &CliOverrides::default()).unwrap();
        let two = ConfigLoader::load(&paths, &overrides, &CliOverrides::default()).unwrap();
        prop_assert_eq!(one.settings, two.settings); prop_assert_eq!(one.origins, two.origins);
    }

    #[test]
    fn repeated_load_has_deterministic_digest(endpoint in "[a-z]{1,30}") {
        let (_dir, paths) = fixture();
        fs::write(paths.global.join("config.toml"), format!("[providers.demo]\nbackend = 'openai'\nendpoint = 'https://{endpoint}.example.com'\n")).unwrap();
        let first = ConfigLoader::load(&paths, &EnvOverrides::default(), &CliOverrides::default()).unwrap();
        let second = ConfigLoader::load(&paths, &EnvOverrides::default(), &CliOverrides::default()).unwrap();
        prop_assert_eq!(first.digest, second.digest);
    }
}
