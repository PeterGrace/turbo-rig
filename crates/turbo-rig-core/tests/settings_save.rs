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
            ..Default::default()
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
fn empty_ui_save_preserves_existing_scoped_theme() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    let global = dir.path().join("global");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&global).unwrap();
    fs::write(global.join("config.toml"), "[ui]\ntheme = 'existing'\n").unwrap();
    let paths = ConfigPaths::discover(Some(&project), Some(&global)).unwrap();
    let env = EnvOverrides::default();
    let cli = CliOverrides::default();
    let snapshot = ConfigLoader::load(&paths, &env, &cli).unwrap();
    let store = ConfigStore::new(paths, env, cli, snapshot);
    let saved = store
        .save(
            Scope::Global,
            SettingsPatch {
                ui: Some(UiSettings::default()),
                ..Default::default()
            },
            0,
        )
        .unwrap();
    assert_eq!(saved.settings.ui.theme.as_deref(), Some("existing"));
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
fn oversized_prompt_save_is_rejected_before_replacement() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    let global = dir.path().join("global");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(global.join("prompts")).unwrap();
    let target = global.join("prompts/auto-approval.md");
    fs::write(&target, "old").unwrap();
    let paths = ConfigPaths::discover(Some(&project), Some(&global)).unwrap();
    let env = EnvOverrides::default();
    let cli = CliOverrides::default();
    let snapshot = ConfigLoader::load(&paths, &env, &cli).unwrap();
    let store = ConfigStore::new(paths, env, cli, snapshot);
    let result = store.save(
        Scope::Global,
        SettingsPatch {
            auto_prompt: Some("x".repeat(256 * 1024 + 1)),
            ..Default::default()
        },
        0,
    );
    assert!(matches!(
        result,
        Err(turbo_rig_core::AppError::ConfigInputTooLarge)
    ));
    assert_eq!(fs::read_to_string(target).unwrap(), "old");
}

#[test]
fn project_prompt_save_accepts_limit_and_rejects_over_limit_before_trust_changes() {
    use turbo_rig_core::config::TrustStore;
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    let global = dir.path().join("global");
    fs::create_dir_all(project.join(".turbo-rig/prompts")).unwrap();
    let target = project.join(".turbo-rig/prompts/auto-approval.md");
    fs::write(&target, "old").unwrap();
    let paths = ConfigPaths::discover(Some(&project), Some(&global)).unwrap();
    let env = EnvOverrides::default();
    let cli = CliOverrides::default();
    let snapshot = ConfigLoader::load(&paths, &env, &cli).unwrap();
    TrustStore::new(&paths)
        .approve(&snapshot.project_id, &snapshot.project_digest)
        .unwrap();
    let snapshot = ConfigLoader::load(&paths, &env, &cli).unwrap();
    let store = ConfigStore::new(paths.clone(), env.clone(), cli.clone(), snapshot);
    let over = store.save(
        Scope::Project,
        SettingsPatch {
            auto_prompt: Some("x".repeat(256 * 1024 + 1)),
            ..Default::default()
        },
        0,
    );
    assert!(matches!(
        over,
        Err(turbo_rig_core::AppError::ConfigInputTooLarge)
    ));
    assert_eq!(fs::read_to_string(&target).unwrap(), "old");
    assert!(
        ConfigLoader::load(&paths, &env, &cli)
            .unwrap()
            .project_trusted
    );
    let at_limit = store
        .save(
            Scope::Project,
            SettingsPatch {
                auto_prompt: Some("x".repeat(256 * 1024)),
                ..Default::default()
            },
            0,
        )
        .unwrap();
    assert!(!at_limit.project_trusted);
    assert_eq!(fs::metadata(target).unwrap().len(), 256 * 1024);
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
fn save_keeps_a_private_recoverable_previous_version() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    let global = dir.path().join("global");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&global).unwrap();
    let original = "[ui]\ntheme = 'original'\n";
    fs::write(global.join("config.toml"), original).unwrap();
    let paths = ConfigPaths::discover(Some(&project), Some(&global)).unwrap();
    let env = EnvOverrides::default();
    let cli = CliOverrides::default();
    let snapshot = ConfigLoader::load(&paths, &env, &cli).unwrap();
    let store = ConfigStore::new(paths, env, cli, snapshot);
    let patch = SettingsPatch {
        ui: Some(UiSettings {
            theme: Some("replacement".into()),
            ..Default::default()
        }),
        ..Default::default()
    };
    store.save(Scope::Global, patch, 0).unwrap();
    let backup = global.join("backups/global/config.toml.bak");
    assert_eq!(fs::read_to_string(&backup).unwrap(), original);
    assert_eq!(
        fs::metadata(&backup).unwrap().permissions().mode() & 0o077,
        0
    );
    fs::copy(&backup, global.join("config.toml")).unwrap();
    let recovered = ConfigLoader::load(
        &ConfigPaths::discover(Some(&project), Some(&global)).unwrap(),
        &EnvOverrides::default(),
        &CliOverrides::default(),
    )
    .unwrap();
    assert_eq!(recovered.settings.ui.theme.as_deref(), Some("original"));
}

#[test]
fn trusted_project_save_requires_explicit_reapproval() {
    use turbo_rig_core::config::TrustStore;
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    let global = dir.path().join("global");
    fs::create_dir_all(project.join(".turbo-rig")).unwrap();
    fs::write(
        project.join(".turbo-rig/config.toml"),
        "[ui]\ntheme = 'old'\n",
    )
    .unwrap();
    let paths = ConfigPaths::discover(Some(&project), Some(&global)).unwrap();
    let env = EnvOverrides::default();
    let cli = CliOverrides::default();
    let preview = ConfigLoader::load(&paths, &env, &cli).unwrap();
    TrustStore::new(&paths)
        .approve(&preview.project_id, &preview.project_digest)
        .unwrap();
    let approved = ConfigLoader::load(&paths, &env, &cli).unwrap();
    let store = ConfigStore::new(paths.clone(), env.clone(), cli.clone(), approved);
    let saved = store
        .save(
            Scope::Project,
            SettingsPatch {
                ui: Some(UiSettings {
                    theme: Some("new".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            0,
        )
        .unwrap();
    assert!(!saved.project_trusted);
    assert!(saved.unapplied_project.is_some());
    assert!(
        fs::read_to_string(project.join(".turbo-rig/config.toml"))
            .unwrap()
            .contains("new")
    );
    TrustStore::new(&paths)
        .approve(&saved.project_id, &saved.project_digest)
        .unwrap();
    let reapproved = ConfigLoader::load(&paths, &env, &cli).unwrap();
    assert_eq!(reapproved.settings.ui.theme.as_deref(), Some("new"));
}

#[cfg(unix)]
#[test]
fn project_save_rejects_symlinked_prompt_directory() {
    use std::os::unix::fs::symlink;
    use turbo_rig_core::config::TrustStore;
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    let global = dir.path().join("global");
    let outside = dir.path().join("outside");
    fs::create_dir_all(project.join(".turbo-rig")).unwrap();
    fs::create_dir_all(&outside).unwrap();
    fs::write(outside.join("auto-approval.md"), "original").unwrap();
    fs::create_dir_all(project.join(".turbo-rig/prompts")).unwrap();
    fs::write(
        project.join(".turbo-rig/prompts/auto-approval.md"),
        "original",
    )
    .unwrap();
    let paths = ConfigPaths::discover(Some(&project), Some(&global)).unwrap();
    let env = EnvOverrides::default();
    let cli = CliOverrides::default();
    let preview = ConfigLoader::load(&paths, &env, &cli).unwrap();
    TrustStore::new(&paths)
        .approve(&preview.project_id, &preview.project_digest)
        .unwrap();
    let approved = ConfigLoader::load(&paths, &env, &cli).unwrap();
    let store = ConfigStore::new(paths, env, cli, approved);
    fs::rename(
        project.join(".turbo-rig/prompts"),
        project.join(".turbo-rig/original-prompts"),
    )
    .unwrap();
    symlink(&outside, project.join(".turbo-rig/prompts")).unwrap();
    assert!(
        store
            .save(
                Scope::Project,
                SettingsPatch {
                    auto_prompt: Some("changed".into()),
                    ..Default::default()
                },
                0
            )
            .is_err()
    );
    assert_eq!(
        fs::read_to_string(outside.join("auto-approval.md")).unwrap(),
        "original"
    );
}

#[test]
fn trusted_empty_project_can_create_first_settings_and_prompt() {
    use turbo_rig_core::config::TrustStore;
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    let global = dir.path().join("global");
    fs::create_dir_all(&project).unwrap();
    let paths = ConfigPaths::discover(Some(&project), Some(&global)).unwrap();
    let env = EnvOverrides::default();
    let cli = CliOverrides::default();
    let first = ConfigLoader::load(&paths, &env, &cli).unwrap();
    TrustStore::new(&paths)
        .approve(&first.project_id, &first.project_digest)
        .unwrap();
    let approved = ConfigLoader::load(&paths, &env, &cli).unwrap();
    let store = ConfigStore::new(paths.clone(), env.clone(), cli.clone(), approved);
    let saved = store
        .save(
            Scope::Project,
            SettingsPatch {
                ui: Some(UiSettings {
                    theme: Some("first".into()),
                    ..Default::default()
                }),
                ..Default::default()
            },
            0,
        )
        .unwrap();
    TrustStore::new(&paths)
        .approve(&saved.project_id, &saved.project_digest)
        .unwrap();
    let approved = ConfigLoader::load(&paths, &env, &cli).unwrap();
    let store = ConfigStore::new(paths, env, cli, approved);
    store
        .save(
            Scope::Project,
            SettingsPatch {
                auto_prompt: Some("first prompt".into()),
                ..Default::default()
            },
            0,
        )
        .unwrap();
    assert_eq!(
        fs::read_to_string(project.join(".turbo-rig/prompts/auto-approval.md")).unwrap(),
        "first prompt"
    );
}

#[test]
fn byte_identical_project_save_requires_reapproval() {
    use turbo_rig_core::config::TrustStore;
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    let global = dir.path().join("global");
    fs::create_dir_all(project.join(".turbo-rig/prompts")).unwrap();
    fs::write(project.join(".turbo-rig/prompts/auto-approval.md"), "").unwrap();
    let paths = ConfigPaths::discover(Some(&project), Some(&global)).unwrap();
    let env = EnvOverrides::default();
    let cli = CliOverrides::default();
    let preview = ConfigLoader::load(&paths, &env, &cli).unwrap();
    TrustStore::new(&paths)
        .approve(&preview.project_id, &preview.project_digest)
        .unwrap();
    let approved = ConfigLoader::load(&paths, &env, &cli).unwrap();
    let store = ConfigStore::new(paths, env, cli, approved);
    let saved = store
        .save(
            Scope::Project,
            SettingsPatch {
                auto_prompt: Some(String::new()),
                ..Default::default()
            },
            0,
        )
        .unwrap();
    assert!(!saved.project_trusted);
}

#[test]
fn two_cooperating_stores_cannot_silently_overwrite_one_another() {
    use std::sync::{Arc, Barrier};
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    let global = dir.path().join("global");
    fs::create_dir_all(&project).unwrap();
    let paths = ConfigPaths::discover(Some(&project), Some(&global)).unwrap();
    let env = EnvOverrides::default();
    let cli = CliOverrides::default();
    let snap = ConfigLoader::load(&paths, &env, &cli).unwrap();
    let first = ConfigStore::new(paths.clone(), env.clone(), cli.clone(), snap.clone());
    let second = ConfigStore::new(paths, env, cli, snap);
    let barrier = Arc::new(Barrier::new(3));
    let handles: Vec<_> = [first, second]
        .into_iter()
        .enumerate()
        .map(|(i, store)| {
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                barrier.wait();
                store.save(
                    Scope::Global,
                    SettingsPatch {
                        ui: Some(UiSettings {
                            theme: Some(format!("theme-{i}")),
                            ..Default::default()
                        }),
                        ..Default::default()
                    },
                    0,
                )
            })
        })
        .collect();
    barrier.wait();
    let results: Vec<_> = handles.into_iter().map(|h| h.join().unwrap()).collect();
    assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
    assert_eq!(results.iter().filter(|r| r.is_err()).count(), 1);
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
            ..Default::default()
        }),
        ..Default::default()
    };
    let saved = store.save(Scope::Global, patch.clone(), 0).unwrap();
    assert_eq!(saved.generation, 1);
    assert_eq!(saved.settings.ui.theme.as_deref(), Some("retro"));
    assert!(store.save(Scope::Global, patch, 0).is_err());
}

#[test]
fn saving_another_key_preserves_the_agent_tool_set() {
    use turbo_rig_core::config::{AgentSettings, ToolSet};
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    let global = dir.path().join("global");
    fs::create_dir_all(&project).unwrap();
    fs::create_dir_all(&global).unwrap();
    fs::write(global.join("config.toml"), "[agent]\ntools = 'none'\n").unwrap();
    let paths = ConfigPaths::discover(Some(&project), Some(&global)).unwrap();
    let env = EnvOverrides::default();
    let cli = CliOverrides::default();
    let snapshot = ConfigLoader::load(&paths, &env, &cli).unwrap();
    let store = ConfigStore::new(paths, env, cli, snapshot);
    let ui = SettingsPatch {
        ui: Some(UiSettings {
            theme: Some("t".into()),
            ..Default::default()
        }),
        ..Default::default()
    };
    let saved = store.save(Scope::Global, ui, 0).unwrap();
    assert_eq!(saved.settings.tools, ToolSet::None);
    let all = SettingsPatch {
        agent: Some(AgentSettings {
            tools: Some(ToolSet::All),
        }),
        ..Default::default()
    };
    let saved = store.save(Scope::Global, all, saved.generation).unwrap();
    assert_eq!(saved.settings.tools, ToolSet::All);
}
