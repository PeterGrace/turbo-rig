use std::fs;
use turbo_rig_core::{
    Scope,
    config::{
        CliOverrides, ConfigLoader, ConfigPaths, ConfigStore, EnvOverrides, LimitsPatch,
        SettingsPatch, UiSettings,
    },
};

#[test]
fn save_rejects_external_changes_and_preserves_them() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    let global = dir.path().join("global");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&global).unwrap();
    fs::write(global.join("config.toml"), "[ui]\ntheme = 'original'\n").unwrap();
    let paths = ConfigPaths::discover(Some(&project), Some(&global)).unwrap();
    let env = EnvOverrides::default();
    let cli = CliOverrides::default();
    let snapshot = ConfigLoader::load(&paths, &env, &cli).unwrap();
    let store = ConfigStore::new(paths, env, cli, snapshot);
    let external = "[ui]\ntheme = 'external'\n";
    fs::write(global.join("config.toml"), external).unwrap();
    let patch = SettingsPatch {
        ui: Some(UiSettings {
            theme: Some("ours".into()),
        }),
        ..Default::default()
    };
    assert!(store.save(Scope::Global, patch, 0).is_err());
    assert_eq!(
        fs::read_to_string(global.join("config.toml")).unwrap(),
        external
    );
}

#[test]
fn saving_one_limit_preserves_other_scoped_limits() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    let global = dir.path().join("global");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&global).unwrap();
    fs::write(
        global.join("config.toml"),
        "[limits]\nprovider_request_seconds = 40\nshell_seconds = 80\n",
    )
    .unwrap();
    let paths = ConfigPaths::discover(Some(&project), Some(&global)).unwrap();
    let env = EnvOverrides::default();
    let cli = CliOverrides::default();
    let snapshot = ConfigLoader::load(&paths, &env, &cli).unwrap();
    let store = ConfigStore::new(paths, env, cli, snapshot);
    let patch = SettingsPatch {
        limits: Some(LimitsPatch {
            shell_seconds: Some(90),
            ..Default::default()
        }),
        ..Default::default()
    };
    let saved = store.save(Scope::Global, patch, 0).unwrap();
    assert_eq!(saved.settings.limits.provider_request.as_secs(), 40);
    assert_eq!(saved.settings.limits.shell.as_secs(), 90);
}

#[test]
fn invalid_patch_preserves_existing_files() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    let global = dir.path().join("global");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&global).unwrap();
    fs::write(global.join("config.toml"), "[ui]\ntheme = 'original'\n").unwrap();
    fs::create_dir_all(global.join("prompts")).unwrap();
    fs::write(global.join("prompts/auto-approval.md"), "original prompt").unwrap();
    let paths = ConfigPaths::discover(Some(&project), Some(&global)).unwrap();
    let env = EnvOverrides::default();
    let cli = CliOverrides::default();
    let snapshot = ConfigLoader::load(&paths, &env, &cli).unwrap();
    let store = ConfigStore::new(paths, env, cli, snapshot);
    let patch = SettingsPatch {
        limits: Some(LimitsPatch {
            shell_seconds: Some(0),
            ..Default::default()
        }),
        ..Default::default()
    };
    assert!(store.save(Scope::Global, patch, 0).is_err());
    assert_eq!(
        fs::read_to_string(global.join("config.toml")).unwrap(),
        "[ui]\ntheme = 'original'\n"
    );
    assert_eq!(
        fs::read_to_string(global.join("prompts/auto-approval.md")).unwrap(),
        "original prompt"
    );
}

#[test]
fn successful_save_increments_generation_and_rejects_stale_generation() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    let global = dir.path().join("global");
    fs::create_dir_all(&project).unwrap();
    let paths = ConfigPaths::discover(Some(&project), Some(&global)).unwrap();
    let env = EnvOverrides::default();
    let cli = CliOverrides::default();
    let snapshot = ConfigLoader::load(&paths, &env, &cli).unwrap();
    let store = ConfigStore::new(paths, env, cli, snapshot);
    let patch = SettingsPatch {
        ui: Some(UiSettings {
            theme: Some("retro".into()),
        }),
        ..Default::default()
    };
    let saved = store.save(Scope::Global, patch.clone(), 0).unwrap();
    assert_eq!(saved.generation, 1);
    assert_eq!(saved.settings.ui.theme.as_deref(), Some("retro"));
    assert!(store.save(Scope::Global, patch, 0).is_err());
}
