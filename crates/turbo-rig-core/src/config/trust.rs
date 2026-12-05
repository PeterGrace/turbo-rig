use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::Path;

use sha2::{Digest, Sha256};

use super::ConfigPaths;
use crate::{AppError, Fingerprint, ProjectId};

pub(crate) const FILES: [&str; 4] = [
    "config.toml",
    "mcp.json",
    "permissions.toml",
    "prompts/auto-approval.md",
];

pub(crate) fn fingerprint(parts: &[(&str, Option<Vec<u8>>)]) -> Fingerprint {
    let mut hasher = Sha256::new();
    for (name, value) in parts {
        hasher.update((name.len() as u64).to_be_bytes());
        hasher.update(name.as_bytes());
        match value {
            Some(bytes) => {
                hasher.update([1]);
                hasher.update((bytes.len() as u64).to_be_bytes());
                hasher.update(bytes);
            }
            None => hasher.update([0]),
        }
    }
    Fingerprint(format!("{:x}", hasher.finalize()))
}

type SettingsFiles = Vec<(&'static str, Option<Vec<u8>>)>;

pub(crate) fn read_files(root: &Path) -> Result<SettingsFiles, AppError> {
    FILES
        .iter()
        .map(|name| match fs::read(root.join(name)) {
            Ok(bytes) => Ok((*name, Some(bytes))),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok((*name, None)),
            Err(_) => Err(AppError::ConfigIo("read settings file")),
        })
        .collect()
}

fn atomic_write_with(
    path: &Path,
    bytes: &[u8],
    replace: impl FnOnce(tempfile::NamedTempFile, &Path) -> Result<(), AppError>,
) -> Result<(), AppError> {
    let parent = path.parent().ok_or(AppError::ConfigIo("settings parent"))?;
    fs::create_dir_all(parent).map_err(|_| AppError::ConfigIo("create settings directory"))?;
    let mut file = tempfile::NamedTempFile::new_in(parent)
        .map_err(|_| AppError::ConfigIo("create temporary settings file"))?;
    file.write_all(bytes)
        .map_err(|_| AppError::ConfigIo("write settings file"))?;
    file.as_file()
        .sync_all()
        .map_err(|_| AppError::ConfigIo("sync settings file"))?;
    replace(file, path)
}

pub(crate) fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), AppError> {
    atomic_write_with(path, bytes, |file, path| {
        file.persist(path)
            .map_err(|_| AppError::ConfigIo("replace settings file"))?;
        Ok(())
    })
}

pub(crate) fn lock(root: &Path) -> Result<std::fs::File, AppError> {
    fs::create_dir_all(root).map_err(|_| AppError::ConfigIo("create global settings directory"))?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(root.join(".settings.lock"))
        .map_err(|_| AppError::ConfigIo("open settings lock"))?;
    file.try_lock().map_err(|_| AppError::ConfigConflict)?;
    Ok(file)
}

#[cfg(test)]
mod tests {
    #[test]
    fn failed_replace_preserves_original_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, b"original").unwrap();
        let result = super::atomic_write_with(&path, b"replacement", |_, _| {
            Err(crate::AppError::ConfigIo("injected replace failure"))
        });
        assert!(result.is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"original");
    }
}

/// Out-of-repository project trust records.
#[derive(Clone, Debug)]
pub struct TrustStore {
    paths: ConfigPaths,
}

impl TrustStore {
    /// Use the trust record under this global settings directory.
    #[must_use]
    pub fn new(paths: &ConfigPaths) -> Self {
        Self {
            paths: paths.clone(),
        }
    }

    pub(crate) fn trusted(
        &self,
        project: &ProjectId,
        digest: &Fingerprint,
    ) -> Result<bool, AppError> {
        let records = self.records()?;
        Ok(records.get(&project.0) == Some(&digest.0))
    }

    fn records(&self) -> Result<BTreeMap<String, String>, AppError> {
        match fs::read(self.paths.global.join("trust.json")) {
            Ok(bytes) => {
                serde_json::from_slice(&bytes).map_err(|_| AppError::InvalidConfig("trust.json"))
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(BTreeMap::new()),
            Err(_) => Err(AppError::ConfigIo("read trust records")),
        }
    }

    /// Approve the currently observed project content, never an obsolete preview.
    ///
    /// # Errors
    /// Returns a conflict when the identity or content changed and an I/O error on failure.
    pub fn approve(&self, project: &ProjectId, digest: &Fingerprint) -> Result<(), AppError> {
        if super::paths::validate_external(&self.paths).is_err() {
            return Err(AppError::ConfigIo(
                "trust store must be outside the project",
            ));
        }
        let _guard = lock(&self.paths.global)?;
        if project != &self.paths.project_id
            || &fingerprint(&read_files(&self.paths.project)?) != digest
        {
            return Err(AppError::ConfigConflict);
        }
        let mut records = self.records()?;
        records.insert(project.0.clone(), digest.0.clone());
        let bytes = serde_json::to_vec_pretty(&records)
            .map_err(|_| AppError::InvalidConfig("trust record"))?;
        atomic_write(&self.paths.global.join("trust.json"), &bytes)
    }
}
