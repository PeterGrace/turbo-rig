use std::fs;

use proptest::prelude::*;
use turbo_rig_core::ProviderName;
use turbo_rig_core::config::{CliOverrides, ConfigLoader, ConfigPaths, EnvOverrides, TrustStore};

proptest! {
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
}
