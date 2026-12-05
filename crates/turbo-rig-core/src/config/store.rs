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
        }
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
            || patch.limits.is_some();
        let groups = usize::from(changes_config)
            + usize::from(!patch.servers.is_empty())
            + usize::from(patch.permissions.is_some())
            + usize::from(patch.auto_prompt.is_some());
        if groups != 1 {
            return Err(AppError::InvalidConfig("save patch must address one file"));
        }
        let (name, bytes) = if changes_config {
            if let Some(ui) = patch.ui
                && ui.theme.is_some()
            {
                existing.ui.get_or_insert_default().theme = ui.theme;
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
            if let Some(limits) = patch.limits {
                existing.limits.get_or_insert_default().merge(limits);
            }
            let bytes = toml::to_string_pretty(&existing)
                .map_err(|_| AppError::InvalidConfig("config.toml"))?
                .into_bytes();
            ("config.toml", bytes)
        } else if !patch.servers.is_empty() {
            existing.servers.extend(patch.servers);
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
            atomic_write(&backup_root.join(backup_name), &previous)?;
        }
        let mut project_directory = None;
        if scope == Scope::Project {
            use std::os::fd::AsRawFd;
            let directory = ensure_project_destination(&self.paths, name)?;
            super::TrustStore::new(&self.paths).suspend(&current.project_id)?;
            let basename = std::path::Path::new(name)
                .file_name()
                .ok_or(AppError::ConfigIo("settings filename"))?;
            let pinned =
                std::path::PathBuf::from(format!("/proc/self/fd/{}", directory.as_raw_fd()))
                    .join(basename);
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
