use std::fs;

use proptest::prelude::*;
use turbo_rig_core::ProviderName;
use turbo_rig_core::config::{CliOverrides, ConfigLoader, ConfigPaths, EnvOverrides, TrustStore};

proptest! {
    #[test]
    fn project_digest_tracks_each_relevant_file_and_presence(seed in "[a-z]{1,12}") {
        let dir = tempfile::tempdir().unwrap(); let project = dir.path().join("project");
        fs::create_dir_all(project.join(".turbo-rig/prompts")).unwrap();
        let paths = ConfigPaths::discover(Some(&project), Some(&dir.path().join("global"))).unwrap();
        let empty = ConfigLoader::load(&paths, &EnvOverrides::default(), &CliOverrides::default()).unwrap().project_digest;
        for (name, a, b) in [
            ("config.toml", format!("# {seed}\n"), format!("# {seed}!\n")),
            ("mcp.json", "{\"mcpServers\":{}}".to_string(), "{ \"mcpServers\":{} }".to_string()),
            ("permissions.toml", format!("# {seed}\n"), format!("# {seed}!\n")),
            ("prompts/auto-approval.md", seed.clone(), format!("{seed}!")),
            ("prompts/system.md", seed.clone(), format!("{seed}!")),
        ] {
            let file = project.join(".turbo-rig").join(name);
            fs::write(&file, a).unwrap();
            let one = ConfigLoader::load(&paths, &EnvOverrides::default(), &CliOverrides::default()).unwrap().project_digest;
            fs::write(&file, b).unwrap();
            let two = ConfigLoader::load(&paths, &EnvOverrides::default(), &CliOverrides::default()).unwrap().project_digest;
            prop_assert_ne!(&empty, &one); prop_assert_ne!(one, two);
            fs::remove_file(file).unwrap();
        }
    }

    #[test]
    fn project_digest_changes_when_prompt_bytes_change(a in "[a-z]{1,30}", b in "[A-Z]{1,30}") {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        fs::create_dir_all(project.join(".turbo-rig/prompts")).unwrap();
        let paths = ConfigPaths::discover(Some(&project), Some(&dir.path().join("global"))).unwrap();
        let prompt = project.join(".turbo-rig/prompts/auto-approval.md");
        fs::write(&prompt, a).unwrap();
        let one = ConfigLoader::load(&paths, &EnvOverrides::default(), &CliOverrides::default()).unwrap();
        fs::write(&prompt, b).unwrap();
        let two = ConfigLoader::load(&paths, &EnvOverrides::default(), &CliOverrides::default()).unwrap();
        prop_assert_ne!(one.project_digest, two.project_digest);
    }
}

#[cfg(unix)]
#[test]
fn worktree_marker_and_symlink_use_canonical_git_root() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("repo");
    fs::create_dir_all(root.join("nested")).unwrap();
    fs::write(root.join(".git"), "gitdir: /not-used\n").unwrap();
    let alias = dir.path().join("alias");
    symlink(root.join("nested"), &alias).unwrap();
    let paths = ConfigPaths::discover(Some(&alias), Some(&dir.path().join("global"))).unwrap();
    assert_eq!(paths.project_root, root.canonicalize().unwrap());
    assert_eq!(
        paths.project_id.0,
        root.canonicalize().unwrap().to_str().unwrap()
    );
}

#[test]
fn trust_store_inside_project_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    fs::create_dir_all(&project).unwrap();
    assert!(ConfigPaths::discover(Some(&project), Some(&project.join("nested"))).is_err());
}

#[cfg(unix)]
#[test]
fn project_controlled_trust_symlink_cannot_authorize_project() {
    use std::os::unix::fs::symlink;
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    let global = dir.path().join("global");
    fs::create_dir_all(project.join(".turbo-rig")).unwrap();
    fs::create_dir_all(&global).unwrap();
    fs::write(
        project.join(".turbo-rig/config.toml"),
        "[providers.demo]\nbackend = 'openai'\n",
    )
    .unwrap();
    let paths = ConfigPaths::discover(Some(&project), Some(&global)).unwrap();
    let preview =
        ConfigLoader::load(&paths, &EnvOverrides::default(), &CliOverrides::default()).unwrap();
    let fake = project.join("fake-trust.json");
    fs::write(
        &fake,
        serde_json::to_vec(&std::collections::BTreeMap::from([(
            preview.project_id.0.clone(),
            preview.project_digest.0.clone(),
        )]))
        .unwrap(),
    )
    .unwrap();
    symlink(&fake, global.join("trust.json")).unwrap();
    assert!(
        ConfigLoader::load(&paths, &EnvOverrides::default(), &CliOverrides::default()).is_err()
    );
    assert!(
        TrustStore::new(&paths)
            .approve(&preview.project_id, &preview.project_digest)
            .is_err()
    );
}

#[cfg(target_os = "linux")]
#[test]
fn untrusted_symlink_and_fifo_are_rejected_without_blocking() {
    use std::os::unix::fs::symlink;
    use std::process::Command;
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    let global = dir.path().join("global");
    fs::create_dir_all(project.join(".turbo-rig/prompts")).unwrap();
    fs::create_dir_all(&global).unwrap();
    let path = project.join(".turbo-rig/prompts/auto-approval.md");
    symlink("/dev/zero", &path).unwrap();
    // The bounded subprocess below exercises the loader without risking the test runner.
    let output = Command::new("timeout")
        .args(["3", "sh", "-c", "ulimit -v 131072; exec \"$@\"", "sh"])
        .arg(std::env::current_exe().unwrap())
        .args(["--exact", "untrusted_special_file_child", "--nocapture"])
        .env("TURBO_TEST_PROJECT", &project)
        .env("TURBO_TEST_GLOBAL", &global)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "child failed or timed out: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    fs::remove_file(&path).unwrap();
    rustix::fs::mkfifoat(
        rustix::fs::CWD,
        &path,
        rustix::fs::Mode::RUSR | rustix::fs::Mode::WUSR,
    )
    .unwrap();
    let output = Command::new("timeout")
        .args(["3", "sh", "-c", "ulimit -v 131072; exec \"$@\"", "sh"])
        .arg(std::env::current_exe().unwrap())
        .args(["--exact", "untrusted_special_file_child", "--nocapture"])
        .env("TURBO_TEST_PROJECT", &project)
        .env("TURBO_TEST_GLOBAL", &global)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "child failed or timed out: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[cfg(target_os = "linux")]
#[test]
fn untrusted_special_file_child() {
    let Some(project) = std::env::var_os("TURBO_TEST_PROJECT") else {
        return;
    };
    let global = std::env::var_os("TURBO_TEST_GLOBAL").unwrap();
    let paths = ConfigPaths::discover(
        Some(std::path::Path::new(&project)),
        Some(std::path::Path::new(&global)),
    )
    .unwrap();
    let error =
        ConfigLoader::load(&paths, &EnvOverrides::default(), &CliOverrides::default()).unwrap_err();
    assert!(matches!(error, turbo_rig_core::AppError::ConfigInputType));
}

#[test]
fn approving_obsolete_preview_rejects_changed_permissions_without_record() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    let global = dir.path().join("global");
    fs::create_dir_all(project.join(".turbo-rig")).unwrap();
    let paths = ConfigPaths::discover(Some(&project), Some(&global)).unwrap();
    let preview =
        ConfigLoader::load(&paths, &EnvOverrides::default(), &CliOverrides::default()).unwrap();
    fs::write(
        project.join(".turbo-rig/permissions.toml"),
        "dangerous = true\n",
    )
    .unwrap();
    let result = TrustStore::new(&paths).approve(&preview.project_id, &preview.project_digest);
    assert!(matches!(
        result,
        Err(turbo_rig_core::AppError::ConfigConflict)
    ));
    let changed =
        ConfigLoader::load(&paths, &EnvOverrides::default(), &CliOverrides::default()).unwrap();
    assert!(!changed.project_trusted);
    assert!(!changed.settings.permissions.dangerous);
    assert!(!global.join("trust.json").exists());
}

#[test]
fn project_approval_is_invalidated_by_permission_edits() {
    let dir = tempfile::tempdir().unwrap();
    let project = dir.path().join("project");
    let global = dir.path().join("global");
    fs::create_dir_all(project.join(".turbo-rig")).unwrap();
    fs::create_dir_all(&global).unwrap();
    fs::write(
        project.join(".turbo-rig/config.toml"),
        "[providers.demo]\nbackend = 'openai'\nendpoint = 'https://project.example.com'\n",
    )
    .unwrap();
    fs::write(project.join(".turbo-rig/permissions.toml"), "[[grants]]\nsource_kind = 'mcp'\nsource_id = 'example'\nsource_fingerprint = 'source-fingerprint'\n").unwrap();
    let paths = ConfigPaths::discover(Some(&project), Some(&global)).unwrap();
    let before =
        ConfigLoader::load(&paths, &EnvOverrides::default(), &CliOverrides::default()).unwrap();
    assert!(
        !before
            .settings
            .providers
            .contains_key(&ProviderName("demo".into()))
    );
    TrustStore::new(&paths)
        .approve(&before.project_id, &before.project_digest)
        .unwrap();
    let approved =
        ConfigLoader::load(&paths, &EnvOverrides::default(), &CliOverrides::default()).unwrap();
    assert!(
        approved
            .settings
            .providers
            .contains_key(&ProviderName("demo".into()))
    );
    assert_eq!(approved.settings.permissions.grants.len(), 1);
    fs::write(
        project.join(".turbo-rig/permissions.toml"),
        "dangerous = true\n",
    )
    .unwrap();
    assert!(!approved.revalidate(&paths).unwrap());
    let changed =
        ConfigLoader::load(&paths, &EnvOverrides::default(), &CliOverrides::default()).unwrap();
    assert!(
        !changed
            .settings
            .providers
            .contains_key(&ProviderName("demo".into()))
    );
    assert!(!changed.settings.permissions.dangerous);
    assert!(changed.settings.permissions.grants.is_empty());
}
