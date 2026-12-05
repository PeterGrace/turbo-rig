use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::MetadataExt;

use rustix::fs::{CWD, Mode, OFlags, openat};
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
    replace(file, path)?;
    std::fs::File::open(parent)
        .and_then(|dir| dir.sync_all())
        .map_err(|_| AppError::ConfigSaveUncertain)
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
    let fd = openat(
        CWD,
        root.join(".settings.lock"),
        OFlags::RDWR | OFlags::CREATE | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::RUSR | Mode::WUSR,
    )
    .map_err(|_| AppError::ConfigIo("open settings lock"))?;
    let file: std::fs::File = fd.into();
    let metadata = file
        .metadata()
        .map_err(|_| AppError::ConfigIo("stat settings lock"))?;
    if !metadata.is_file()
        || metadata.uid() != rustix::process::geteuid().as_raw()
        || metadata.mode() & 0o077 != 0
        || metadata.nlink() != 1
    {
        return Err(AppError::ConfigIo("settings lock must be owner-private"));
    }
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
        super::paths::validate_external(&self.paths)?;
        let directory = match openat(
            CWD,
            &self.paths.global,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(fd) => fd,
            Err(rustix::io::Errno::NOENT) => return Ok(BTreeMap::new()),
            Err(_) => return Err(AppError::ConfigIo("open external trust directory")),
        };
        let dir: std::fs::File = directory.into();
        let resolved = fs::read_link(format!(
            "/proc/self/fd/{}",
            std::os::fd::AsRawFd::as_raw_fd(&dir)
        ))
        .map_err(|_| AppError::ConfigIo("validate trust directory"))?;
        if resolved.starts_with(&self.paths.project_root) {
            return Err(AppError::ConfigIo("trust directory inside project"));
        }
        let metadata = dir
            .metadata()
            .map_err(|_| AppError::ConfigIo("stat trust directory"))?;
        if metadata.uid() != rustix::process::geteuid().as_raw() || metadata.mode() & 0o022 != 0 {
            return Err(AppError::ConfigIo(
                "trust directory must be owned and not writable by others",
            ));
        }
        let fd = match openat(
            &dir,
            "trust.json",
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        ) {
            Ok(fd) => fd,
            Err(rustix::io::Errno::NOENT) => return Ok(BTreeMap::new()),
            Err(_) => return Err(AppError::ConfigIo("open trust records without symlinks")),
        };
        let mut file: std::fs::File = fd.into();
        let metadata = file
            .metadata()
            .map_err(|_| AppError::ConfigIo("stat trust records"))?;
        if !metadata.is_file()
            || metadata.uid() != rustix::process::geteuid().as_raw()
            || metadata.mode() & 0o077 != 0
            || metadata.nlink() != 1
        {
            return Err(AppError::ConfigIo(
                "trust records must be owner-private regular files",
            ));
        }
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)
            .map_err(|_| AppError::ConfigIo("read trust records"))?;
        serde_json::from_slice(&bytes).map_err(|_| AppError::InvalidConfig("trust.json"))
    }

    pub(crate) fn suspend(&self, project: &ProjectId) -> Result<(), AppError> {
        let mut records = self.records()?;
        if records.remove(&project.0).is_some() {
            let bytes = serde_json::to_vec_pretty(&records)
                .map_err(|_| AppError::InvalidConfig("trust record"))?;
            atomic_write(&self.paths.global.join("trust.json"), &bytes)?;
        }
        Ok(())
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
