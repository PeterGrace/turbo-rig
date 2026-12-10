use std::collections::BTreeMap;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::MetadataExt;

use rustix::fs::{CWD, Mode, OFlags, openat};
use std::path::Path;

use sha2::{Digest, Sha256};

use super::ConfigPaths;
use crate::{AppError, Fingerprint, ProjectId};

pub(crate) const FILES: [&str; 5] = [
    "config.toml",
    "mcp.json",
    "permissions.toml",
    "prompts/auto-approval.md",
    "prompts/system.md",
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
const CONFIG_MAX_BYTES: u64 = 1024 * 1024;
const PROMPT_MAX_BYTES: u64 = 256 * 1024;

/// Prompt files live under `prompts/` and share the prompt size limit.
fn prompt_file(name: &str) -> Option<&str> {
    name.strip_prefix("prompts/")
}

/// Read a prompt file named by `--system-prompt-file`, with the same checks as a settings
/// file: regular file, no symlink, at most 256 KiB, UTF-8.
///
/// # Errors
/// Returns an error for a missing, special, oversized or non-UTF-8 file.
pub(crate) fn read_prompt_file(path: &Path) -> Result<String, AppError> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or(AppError::InvalidConfig("system prompt file"))?;
    let parent = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    let directory = openat(
        CWD,
        parent,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(|_| AppError::ConfigIo("open system prompt directory"))?;
    let bytes = open_regular_at(&directory, name)?
        .map(|file| bounded_read(file, PROMPT_MAX_BYTES))
        .transpose()?
        .ok_or(AppError::ConfigIo("system prompt file not found"))?;
    String::from_utf8(bytes).map_err(|_| AppError::InvalidConfig("system prompt file"))
}

pub(crate) fn validate_size(name: &str, bytes: &[u8]) -> Result<(), AppError> {
    let limit = if prompt_file(name).is_some() {
        PROMPT_MAX_BYTES
    } else {
        CONFIG_MAX_BYTES
    };
    if bytes.len() as u64 > limit {
        Err(AppError::ConfigInputTooLarge)
    } else {
        Ok(())
    }
}

fn bounded_read(mut reader: impl Read, limit: u64) -> Result<Vec<u8>, AppError> {
    let mut bytes = Vec::new();
    reader
        .by_ref()
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| AppError::ConfigIo("read configuration input"))?;
    if bytes.len() as u64 > limit {
        return Err(AppError::ConfigInputTooLarge);
    }
    Ok(bytes)
}

fn open_regular_at(
    parent: impl std::os::fd::AsFd,
    name: &str,
) -> Result<Option<std::fs::File>, AppError> {
    let fd = match openat(
        parent,
        name,
        OFlags::RDONLY | OFlags::NONBLOCK | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => fd,
        Err(rustix::io::Errno::NOENT) => return Ok(None),
        Err(rustix::io::Errno::LOOP) => return Err(AppError::ConfigInputType),
        Err(_) => return Err(AppError::ConfigIo("open configuration input")),
    };
    let file: std::fs::File = fd.into();
    let metadata = file
        .metadata()
        .map_err(|_| AppError::ConfigIo("stat configuration input"))?;
    if !metadata.is_file() {
        return Err(AppError::ConfigInputType);
    }
    Ok(Some(file))
}

fn read_regular_at(
    parent: impl std::os::fd::AsFd,
    name: &str,
    limit: u64,
) -> Result<Option<Vec<u8>>, AppError> {
    open_regular_at(parent, name)?
        .map(|file| bounded_read(file, limit))
        .transpose()
}

pub(crate) fn read_files(root: &Path) -> Result<SettingsFiles, AppError> {
    let directory = match openat(
        CWD,
        root,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => fd,
        Err(rustix::io::Errno::NOENT) => {
            return Ok(FILES.iter().map(|name| (*name, None)).collect());
        }
        Err(rustix::io::Errno::LOOP | rustix::io::Errno::NOTDIR) => {
            return Err(AppError::ConfigInputType);
        }
        Err(_) => return Err(AppError::ConfigIo("open settings directory")),
    };
    let prompts = match openat(
        &directory,
        "prompts",
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    ) {
        Ok(fd) => Some(fd),
        Err(rustix::io::Errno::NOENT) => None,
        Err(rustix::io::Errno::LOOP | rustix::io::Errno::NOTDIR) => {
            return Err(AppError::ConfigInputType);
        }
        Err(_) => return Err(AppError::ConfigIo("open prompts directory")),
    };
    FILES
        .iter()
        .map(|name| {
            let bytes = if let Some(file) = prompt_file(name) {
                match &prompts {
                    Some(dir) => read_regular_at(dir, file, PROMPT_MAX_BYTES)?,
                    None => None,
                }
            } else {
                read_regular_at(&directory, name, CONFIG_MAX_BYTES)?
            };
            Ok((*name, bytes))
        })
        .collect()
}

pub(crate) fn atomic_write_with(
    path: &Path,
    bytes: &[u8],
    replace: impl FnOnce(tempfile::NamedTempFile, &Path) -> std::io::Result<()>,
    confirm: impl FnOnce(&Path) -> std::io::Result<()>,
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
    replace(file, path).map_err(|_| AppError::ConfigIo("replace settings file"))?;
    confirm(parent).map_err(|_| AppError::ConfigSaveUncertain)
}

pub(crate) fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), AppError> {
    atomic_write_with(
        path,
        bytes,
        |file, path| file.persist(path).map(|_| ()).map_err(|err| err.error),
        |parent| std::fs::File::open(parent)?.sync_all(),
    )
}

pub(crate) struct SettingsLock(std::fs::File);

impl Drop for SettingsLock {
    fn drop(&mut self) {
        // Closing alone leaves the lock held by copies inherited across fork.
        let _ = self.0.unlock();
    }
}

pub(crate) fn lock(root: &Path) -> Result<SettingsLock, AppError> {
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
    Ok(SettingsLock(file))
}

#[cfg(test)]
mod tests {
    #[test]
    fn dropping_lock_releases_it_while_an_inherited_descriptor_remains_open() {
        let dir = tempfile::tempdir().unwrap();
        let guard = super::lock(dir.path()).unwrap();
        let inherited = guard.0.try_clone().unwrap();
        assert!(matches!(
            super::lock(dir.path()),
            Err(crate::AppError::ConfigConflict)
        ));
        drop(guard);
        let next = super::lock(dir.path()).expect("a retained duplicate must not retain authority");
        drop(inherited);
        assert!(matches!(
            super::lock(dir.path()),
            Err(crate::AppError::ConfigConflict)
        ));
        drop(next);
        assert!(super::lock(dir.path()).is_ok());
    }

    #[test]
    fn actual_bytes_are_limited_even_when_initial_file_size_is_smaller() {
        use std::io::Write;
        let mut file = tempfile::tempfile().unwrap();
        file.write_all(b"a").unwrap();
        let initial = file.metadata().unwrap().len();
        let mut writer = file.try_clone().unwrap();
        writer.write_all(b"bcdef").unwrap();
        use std::io::Seek;
        file.rewind().unwrap();
        assert_eq!(initial, 1);
        assert!(matches!(
            super::bounded_read(file, 3),
            Err(crate::AppError::ConfigInputTooLarge)
        ));
    }

    #[test]
    fn failed_replace_preserves_original_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, b"original").unwrap();
        let result = super::atomic_write_with(
            &path,
            b"replacement",
            |_, _| Err(std::io::Error::other("injected replace failure")),
            |_| Ok(()),
        );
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
        let Some(file) = open_regular_at(&dir, "trust.json")? else {
            return Ok(BTreeMap::new());
        };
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
        let bytes = bounded_read(file, CONFIG_MAX_BYTES)?;
        serde_json::from_slice(&bytes).map_err(|_| AppError::InvalidConfig("trust.json"))
    }

    pub(crate) fn suspend_with(
        &self,
        project: &ProjectId,
        write: impl FnOnce(&Path, &[u8]) -> Result<(), AppError>,
    ) -> Result<(), AppError> {
        let mut records = self.records()?;
        if records.remove(&project.0).is_some() {
            let bytes = serde_json::to_vec_pretty(&records)
                .map_err(|_| AppError::InvalidConfig("trust record"))?;
            validate_size("trust.json", &bytes)?;
            write(&self.paths.global.join("trust.json"), &bytes)?;
        }
        Ok(())
    }

    #[cfg(not(test))]
    pub(crate) fn suspend(&self, project: &ProjectId) -> Result<(), AppError> {
        self.suspend_with(project, atomic_write)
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
        validate_size("trust.json", &bytes)?;
        atomic_write(&self.paths.global.join("trust.json"), &bytes)
    }
}
