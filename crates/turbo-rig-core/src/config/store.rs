use std::sync::Mutex;

use super::merge::parse;
use super::schema::McpFile;
use super::trust::{atomic_write, lock, read_files};
use super::{CliOverrides, ConfigLoader, ConfigPaths, ConfigSnapshot, EnvOverrides, SettingsPatch};
use crate::{AppError, Scope};

fn ensure_project_destination(paths: &ConfigPaths, name: &str) -> Result<std::fs::File, AppError> {
    use rustix::fs::{CWD, Mode, OFlags, openat};
    let root = openat(
        CWD,
        &paths.project_root,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|_| AppError::ConfigIo("open project root"))?;
    fn open_or_create(
        parent: impl std::os::fd::AsFd,
        name: &str,
    ) -> Result<std::os::fd::OwnedFd, AppError> {
        let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        match openat(&parent, name, flags, Mode::empty()) {
            Ok(fd) => Ok(fd),
            Err(rustix::io::Errno::NOENT) => {
                match rustix::fs::mkdirat(&parent, name, Mode::RUSR | Mode::WUSR | Mode::XUSR) {
                    Ok(()) | Err(rustix::io::Errno::EXIST) => (),
                    Err(_) => return Err(AppError::ConfigIo("create project settings directory")),
                }
                openat(&parent, name, flags, Mode::empty())
                    .map_err(|_| AppError::ConfigIo("open project settings without symlinks"))
            }
            Err(_) => Err(AppError::ConfigIo("open project settings without symlinks")),
        }
    }
    let config = open_or_create(&root, ".turbo-rig")?;
    let directory = if name.starts_with("prompts/") {
        open_or_create(&config, "prompts")?
    } else {
        config
    };
    Ok(directory.into())
}

fn check_directory_identity(
    directory: &std::fs::File,
    path: &std::path::Path,
) -> Result<(), AppError> {
    use std::os::unix::fs::MetadataExt;
    let pinned = directory
        .metadata()
        .map_err(|_| AppError::ConfigSaveUncertain)?;
    let named = std::fs::symlink_metadata(path).map_err(|_| AppError::ConfigSaveUncertain)?;
    if !named.is_dir() || pinned.dev() != named.dev() || pinned.ino() != named.ino() {
        return Err(AppError::ConfigSaveUncertain);
    }
    Ok(())
}

/// Serializes scoped saves against the loaded generation and on-disk fingerprints.
pub struct ConfigStore {
    paths: ConfigPaths,
    env: EnvOverrides,
    cli: CliOverrides,
    snapshot: Mutex<ConfigSnapshot>,
    #[cfg(test)]
    hook: Option<TestHook>,
}

#[cfg(test)]
type TestHook = Box<dyn Fn(TestStage) -> std::io::Result<()> + Send + Sync>;

#[cfg(test)]
#[derive(Clone, Copy, PartialEq, Eq)]
enum TestStage {
    Backup,
    Suspend,
    SuspendConfirm,
    Replace,
    Confirm,
}
impl ConfigStore {
    /// Create a store from an already inspected snapshot and its original overrides.
    #[must_use]
    pub fn new(
        paths: ConfigPaths,
        env: EnvOverrides,
        cli: CliOverrides,
        snapshot: ConfigSnapshot,
    ) -> Self {
        Self {
            paths,
            env,
            cli,
            snapshot: Mutex::new(snapshot),
            #[cfg(test)]
            hook: None,
        }
    }

    #[cfg(test)]
    fn test_stage(&self, stage: TestStage) -> std::io::Result<()> {
        if let Some(hook) = &self.hook {
            hook(stage)?;
        }
        Ok(())
    }

    #[cfg(test)]
    fn test_write(
        &self,
        path: &std::path::Path,
        bytes: &[u8],
        stage: TestStage,
    ) -> Result<(), AppError> {
        super::trust::atomic_write_with(
            path,
            bytes,
            |file, path| {
                self.test_stage(stage)?;
                file.persist(path).map(|_| ()).map_err(|err| err.error)
            },
            |parent| {
                if stage == TestStage::Replace {
                    self.test_stage(TestStage::Confirm)?;
                }
                if stage == TestStage::Suspend {
                    self.test_stage(TestStage::SuspendConfirm)?;
                }
                std::fs::File::open(parent)?.sync_all()
            },
        )
    }

    pub(crate) fn approval_snapshot(
        &self,
        paths: &ConfigPaths,
    ) -> Result<ConfigSnapshot, AppError> {
        if paths != &self.paths {
            return Err(AppError::ConfigConflict);
        }
        let current = self.snapshot.lock().map_err(|_| AppError::ConfigConflict)?;
        let mut loaded = ConfigLoader::load(&self.paths, &self.env, &self.cli)?;
        loaded.generation = current.generation;
        if loaded != *current {
            return Err(AppError::ConfigConflict);
        }
        Ok(loaded)
    }

    pub(crate) fn permissions(
        &self,
        scope: Scope,
        expected_generation: u64,
    ) -> Result<super::Permissions, AppError> {
        let current = self.snapshot.lock().map_err(|_| AppError::ConfigConflict)?;
        if current.generation != expected_generation || !current.revalidate(&self.paths)? {
            return Err(AppError::ConfigConflict);
        }
        if scope == Scope::Project && !current.project_trusted {
            return Err(AppError::ProjectUntrusted);
        }
        let root = match scope {
            Scope::Project => &self.paths.project,
            Scope::Global => &self.paths.global,
        };
        Ok(parse(&read_files(root)?)?.permissions.unwrap_or_default())
    }

    /// Save one settings file atomically after rejecting stale generation or disk changes.
    /// A project save does not itself approve new project contents.
    ///
    /// # Errors
    /// Returns a conflict for stale input, an error for invalid patches, or an I/O error.
    pub fn save(
        &self,
        scope: Scope,
        patch: SettingsPatch,
        expected_generation: u64,
    ) -> Result<ConfigSnapshot, AppError> {
        self.save_authorized(scope, patch, expected_generation, || Ok(()))
    }

    pub(crate) fn save_authorized(
        &self,
        scope: Scope,
        patch: SettingsPatch,
        expected_generation: u64,
        authorize: impl FnOnce() -> Result<(), AppError>,
    ) -> Result<ConfigSnapshot, AppError> {
        let mut current = self.snapshot.lock().map_err(|_| AppError::ConfigConflict)?;
        super::paths::validate_external(&self.paths)?;
        let _guard = lock(&self.paths.global)?;
        let disk = ConfigLoader::load(&self.paths, &self.env, &self.cli)?;
        if current.generation != expected_generation || disk.digest != current.digest {
            return Err(AppError::ConfigConflict);
        }
        if scope == Scope::Project && !current.project_trusted {
            return Err(AppError::ProjectUntrusted);
        }
        let next_generation = current
            .generation
            .checked_add(1)
            .ok_or(AppError::ConfigConflict)?;
        let root = match scope {
            Scope::Global => &self.paths.global,
            Scope::Project => &self.paths.project,
        };
        let mut existing = parse(&read_files(root)?)?;
        let changes_config = patch.ui.is_some()
            || !patch.providers.is_empty()
            || patch.selected_model.is_some()
            || patch.auto_model.is_some()
            || patch.approval_mode.is_some()
            || patch.agent.is_some()
            || patch.limits.is_some();
        let groups = usize::from(changes_config)
            + usize::from(!patch.servers.is_empty() || !patch.removed_servers.is_empty())
            + usize::from(patch.permissions.is_some())
            + usize::from(patch.auto_prompt.is_some());
        if groups != 1 {
            return Err(AppError::InvalidConfig("save patch must address one file"));
        }
        let (name, bytes) = if changes_config {
            if let Some(ui) = patch.ui {
                if ui.theme.is_some() {
                    existing.ui.get_or_insert_default().theme = ui.theme;
                }
                if ui.animation.is_some() {
                    existing.ui.get_or_insert_default().animation = ui.animation;
                }
            }
            existing.providers.extend(patch.providers);
            if patch.selected_model.is_some() {
                existing.selected_model = patch.selected_model;
            }
            if patch.auto_model.is_some() {
                existing.auto_model = patch.auto_model;
            }
            if patch.approval_mode.is_some() {
                existing.approval_mode = patch.approval_mode;
            }
            if let Some(tools) = patch.agent.and_then(|agent| agent.tools) {
                existing.agent.get_or_insert_default().tools = Some(tools);
            }
            if let Some(limits) = patch.limits {
                existing.limits.get_or_insert_default().merge(limits);
            }
            let bytes = toml::to_string_pretty(&existing)
                .map_err(|_| AppError::InvalidConfig("config.toml"))?
                .into_bytes();
            ("config.toml", bytes)
        } else if !patch.servers.is_empty() || !patch.removed_servers.is_empty() {
            existing.servers.extend(patch.servers);
            for removed in &patch.removed_servers {
                existing.servers.remove(removed);
            }
            let bytes = serde_json::to_vec_pretty(&McpFile {
                servers: existing.servers,
            })
            .map_err(|_| AppError::InvalidConfig("mcp.json"))?;
            ("mcp.json", bytes)
        } else if let Some(permissions) = patch.permissions {
            (
                "permissions.toml",
                toml::to_string_pretty(&permissions)
                    .map_err(|_| AppError::InvalidConfig("permissions.toml"))?
                    .into_bytes(),
            )
        } else {
            (
                "prompts/auto-approval.md",
                patch.auto_prompt.unwrap_or_default().into_bytes(),
            )
        };
        super::trust::validate_size(name, &bytes)?;
        let mut candidate = read_files(root)?;
        let previous = candidate
            .iter()
            .find(|(file, _)| *file == name)
            .and_then(|(_, bytes)| bytes.clone());
        if let Some((_, value)) = candidate.iter_mut().find(|(file, _)| *file == name) {
            *value = Some(bytes.clone());
        }
        parse(&candidate)?;
        let rechecked = ConfigLoader::load(&self.paths, &self.env, &self.cli)?;
        if rechecked.digest != current.digest {
            return Err(AppError::ConfigConflict);
        }
        // The save commits authorization here: no async wait follows before writes begin.
        authorize()?;
        if let Some(previous) = previous {
            let backup_root = match scope {
                Scope::Global => self.paths.global.join("backups").join("global"),
                Scope::Project => self.paths.global.join("backups").join("projects").join(
                    super::trust::fingerprint(&[(
                        "project",
                        Some(current.project_id.0.as_bytes().to_vec()),
                    )])
                    .0,
                ),
            };
            let backup_name = name.replace('/', "_") + ".bak";
            #[cfg(test)]
            self.test_write(
                &backup_root.join(&backup_name),
                &previous,
                TestStage::Backup,
            )?;
            #[cfg(not(test))]
            atomic_write(&backup_root.join(backup_name), &previous)?;
        }
        let mut project_directory = None;
        if scope == Scope::Project {
            use std::os::fd::AsRawFd;
            let directory = ensure_project_destination(&self.paths, name)?;
            #[cfg(test)]
            super::TrustStore::new(&self.paths)
                .suspend_with(&current.project_id, |path, bytes| {
                    self.test_write(path, bytes, TestStage::Suspend)
                })?;
            #[cfg(not(test))]
            super::TrustStore::new(&self.paths).suspend(&current.project_id)?;
            let basename = std::path::Path::new(name)
                .file_name()
                .ok_or(AppError::ConfigIo("settings filename"))?;
            let pinned =
                std::path::PathBuf::from(format!("/proc/self/fd/{}", directory.as_raw_fd()))
                    .join(basename);
            #[cfg(test)]
            self.test_write(&pinned, &bytes, TestStage::Replace)?;
            #[cfg(not(test))]
            atomic_write(&pinned, &bytes)?;
            check_directory_identity(
                &directory,
                root.join(name)
                    .parent()
                    .ok_or(AppError::ConfigSaveUncertain)?,
            )?;
            project_directory = Some(directory);
        } else {
            atomic_write(&root.join(name), &bytes)?;
        }
        let mut next = ConfigLoader::load(&self.paths, &self.env, &self.cli)
            .map_err(|_| AppError::ConfigSaveUncertain)?;
        if let Some(directory) = project_directory {
            check_directory_identity(
                &directory,
                root.join(name)
                    .parent()
                    .ok_or(AppError::ConfigSaveUncertain)?,
            )?;
        }
        next.generation = next_generation;
        *current = next.clone();
        Ok(next)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn public_save_failures_preserve_backup_and_suspend_trust_at_correct_boundary() {
        for stage in [
            TestStage::Backup,
            TestStage::Suspend,
            TestStage::SuspendConfirm,
            TestStage::Replace,
            TestStage::Confirm,
        ] {
            let dir = tempfile::tempdir().unwrap();
            let project = dir.path().join("project");
            let global = dir.path().join("global");
            std::fs::create_dir_all(project.join(".turbo-rig/prompts")).unwrap();
            let target = project.join(".turbo-rig/prompts/auto-approval.md");
            std::fs::write(&target, b"old prompt").unwrap();
            let paths = ConfigPaths::discover(Some(&project), Some(&global)).unwrap();
            let env = EnvOverrides::default();
            let cli = CliOverrides::default();
            let preview = ConfigLoader::load(&paths, &env, &cli).unwrap();
            super::super::TrustStore::new(&paths)
                .approve(&preview.project_id, &preview.project_digest)
                .unwrap();
            let snapshot = ConfigLoader::load(&paths, &env, &cli).unwrap();
            let backup = global
                .join("backups/projects")
                .join(
                    super::super::trust::fingerprint(&[(
                        "project",
                        Some(snapshot.project_id.0.as_bytes().to_vec()),
                    )])
                    .0,
                )
                .join("prompts_auto-approval.md.bak");
            let mut store = ConfigStore::new(paths.clone(), env.clone(), cli.clone(), snapshot);
            store.hook = Some(Box::new(move |s| {
                if s == stage {
                    Err(std::io::Error::other("injected operation failure"))
                } else {
                    Ok(())
                }
            }));
            let result = store.save(
                Scope::Project,
                SettingsPatch {
                    auto_prompt: Some("new prompt".into()),
                    ..Default::default()
                },
                0,
            );
            if stage == TestStage::Confirm || stage == TestStage::SuspendConfirm {
                assert!(matches!(result, Err(AppError::ConfigSaveUncertain)));
            } else {
                assert!(matches!(
                    result,
                    Err(AppError::ConfigIo("replace settings file"))
                ));
            }
            assert_eq!(
                std::fs::read(&target).unwrap(),
                if stage == TestStage::Confirm {
                    b"new prompt"
                } else {
                    b"old prompt"
                }
            );
            if stage == TestStage::Backup {
                assert!(!backup.exists());
            } else {
                assert_eq!(std::fs::read(&backup).unwrap(), b"old prompt");
                assert_eq!(
                    std::fs::metadata(&backup).unwrap().permissions().mode() & 0o077,
                    0
                );
            }
            let reloaded = ConfigLoader::load(&paths, &env, &cli).unwrap();
            assert_eq!(
                reloaded.project_trusted,
                stage == TestStage::Backup || stage == TestStage::Suspend
            );
        }
    }

    #[test]
    fn public_save_detects_replaced_directory_and_preserves_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let project = dir.path().join("project");
        let global = dir.path().join("global");
        let prompts = project.join(".turbo-rig/prompts");
        let detached = project.join(".turbo-rig/detached");
        std::fs::create_dir_all(&prompts).unwrap();
        std::fs::write(prompts.join("auto-approval.md"), b"old").unwrap();
        let paths = ConfigPaths::discover(Some(&project), Some(&global)).unwrap();
        let env = EnvOverrides::default();
        let cli = CliOverrides::default();
        let preview = ConfigLoader::load(&paths, &env, &cli).unwrap();
        super::super::TrustStore::new(&paths)
            .approve(&preview.project_id, &preview.project_digest)
            .unwrap();
        let snapshot = ConfigLoader::load(&paths, &env, &cli).unwrap();
        let backup = global
            .join("backups/projects")
            .join(
                super::super::trust::fingerprint(&[(
                    "project",
                    Some(snapshot.project_id.0.as_bytes().to_vec()),
                )])
                .0,
            )
            .join("prompts_auto-approval.md.bak");
        let mut store = ConfigStore::new(paths.clone(), env.clone(), cli.clone(), snapshot);
        let p = prompts.clone();
        let d = detached.clone();
        store.hook = Some(Box::new(move |stage| {
            if stage == TestStage::Replace {
                std::fs::rename(&p, &d).unwrap();
                std::fs::create_dir(&p).unwrap();
                std::fs::write(p.join("auto-approval.md"), b"other").unwrap();
            }
            Ok(())
        }));
        let result = store.save(
            Scope::Project,
            SettingsPatch {
                auto_prompt: Some("new".into()),
                ..Default::default()
            },
            0,
        );
        assert!(matches!(result, Err(AppError::ConfigSaveUncertain)));
        assert_eq!(
            std::fs::read(prompts.join("auto-approval.md")).unwrap(),
            b"other"
        );
        assert_eq!(
            std::fs::read(detached.join("auto-approval.md")).unwrap(),
            b"new"
        );
        assert_eq!(std::fs::read(&backup).unwrap(), b"old");
        assert_eq!(
            std::fs::metadata(backup).unwrap().permissions().mode() & 0o077,
            0
        );
        assert!(
            !ConfigLoader::load(&paths, &env, &cli)
                .unwrap()
                .project_trusted
        );
    }

    #[test]
    fn directory_replacement_is_reported_uncertain() {
        let tmp = tempfile::tempdir().unwrap();
        let named = tmp.path().join("prompts");
        std::fs::create_dir(&named).unwrap();
        let handle = std::fs::File::open(&named).unwrap();
        std::fs::rename(&named, tmp.path().join("detached")).unwrap();
        std::fs::create_dir(&named).unwrap();
        assert!(matches!(
            super::check_directory_identity(&handle, &named),
            Err(crate::AppError::ConfigSaveUncertain)
        ));
    }
}
