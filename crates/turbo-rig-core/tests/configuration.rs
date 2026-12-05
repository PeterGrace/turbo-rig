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
        let overrides = EnvOverrides { patch: SettingsPatch { ui: Some(turbo_rig_core::config::UiSettings { theme: Some(env) }), ..Default::default() } };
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
