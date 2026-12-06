//! The on-disk store: owner-private directories and files, atomic writes, bounded reads,
//! explicit single-writer locking.

use std::{
    fs::{DirBuilder, File, OpenOptions},
    io::{BufRead, BufReader, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use rustix::fs::{FlockOperation, OFlags, flock};
use sha2::{Digest, Sha256};

use super::{
    SessionError, SessionSnapshot, SessionSummary,
    schema::{self, HEADER_MAX, Header},
};
use crate::{AppError, ProjectId, SessionId};

/// Largest accepted file unless configured otherwise.
const DEFAULT_MAX_BYTES: u64 = 32 * 1024 * 1024;
const LOCK_WAIT: Duration = Duration::from_secs(2);
const LOCK_POLL: Duration = Duration::from_millis(10);
/// Listing looks at no more entries than this, and shows no more than `MAX_LISTED`.
const MAX_SCANNED: usize = 1000;
const MAX_LISTED: usize = 100;

/// A step of [`SessionStore::save`] where a test can inject a failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaveStage {
    /// Writing the temporary file (disk full).
    Write,
    /// Flushing the temporary file to disk.
    Sync,
    /// Replacing the saved copy.
    Rename,
    /// Flushing the directory entry after the replacement.
    SyncDir,
}

/// Test seam: returns an error to make the matching save step fail.
#[derive(Clone)]
pub struct FaultHook(pub Arc<dyn Fn(SaveStage) -> std::io::Result<()> + Send + Sync>);
impl std::fmt::Debug for FaultHook {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("FaultHook")
    }
}

/// Holds one session open for this process until dropped; the kernel releases it if the
/// process dies.
#[derive(Debug)]
pub struct SessionClaim {
    _file: File,
}

/// Saved sessions under one private root.
#[derive(Clone, Debug)]
pub struct SessionStore {
    root: PathBuf,
    max_bytes: u64,
    fault: Option<FaultHook>,
    forbidden: Option<PathBuf>,
}

fn euid() -> u32 {
    rustix::process::geteuid().as_raw()
}

fn io(what: &'static str) -> impl Fn(std::io::Error) -> SessionError {
    move |_| SessionError::Io(what)
}

fn check_private(metadata: &std::fs::Metadata, dir: bool) -> Result<(), SessionError> {
    let kind_ok = if dir {
        metadata.is_dir()
    } else {
        metadata.is_file() && metadata.nlink() == 1
    };
    if kind_ok && metadata.uid() == euid() && metadata.mode() & 0o077 == 0 {
        Ok(())
    } else {
        Err(SessionError::Insecure)
    }
}

/// Create a 0700 directory, or verify an existing one is private and ours. Only `follow`
/// (the configured root) may be a symlink.
fn private_dir(path: &Path, create: bool, follow: bool) -> Result<(), SessionError> {
    let stat = || {
        if follow {
            std::fs::metadata(path)
        } else {
            std::fs::symlink_metadata(path)
        }
    };
    match stat() {
        Ok(metadata) => check_private(&metadata, true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && create => {
            DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(path)
                .map_err(io("create session directory"))?;
            check_private(&stat().map_err(io("stat session directory"))?, true)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(SessionError::NotFound),
        Err(_) => Err(SessionError::Io("stat session directory")),
    }
}

/// A symlink (ELOOP) or a device or FIFO nobody is writing (ENXIO).
fn special(e: &std::io::Error) -> bool {
    [rustix::io::Errno::LOOP, rustix::io::Errno::NXIO]
        .iter()
        .any(|k| e.raw_os_error() == Some(k.raw_os_error()))
}

fn open_flags() -> i32 {
    i32::try_from((OFlags::NOFOLLOW | OFlags::NONBLOCK).bits()).unwrap_or(0)
}

/// Open an existing session file without following a symlink or blocking on a special file,
/// and check the opened descriptor.
fn open_private(path: &Path) -> Result<File, SessionError> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(open_flags())
        .open(path)
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => SessionError::NotFound,
            // ELOOP (a symlink), ENXIO (a FIFO with no writer) and the like.
            _ if special(&e) => SessionError::Insecure,
            _ => SessionError::Io("open session"),
        })?;
    check_private(&file.metadata().map_err(io("stat session"))?, false)?;
    Ok(file)
}

fn open_lock(path: &Path) -> Result<File, SessionError> {
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(open_flags())
        .open(path)
        .map_err(|e| {
            if special(&e) {
                SessionError::Insecure
            } else {
                SessionError::Io("open session lock")
            }
        })?;
    check_private(&file.metadata().map_err(io("stat session lock"))?, false)?;
    Ok(file)
}

fn try_lock(file: &File, wait: Duration) -> Result<(), SessionError> {
    let deadline = Instant::now() + wait;
    loop {
        match flock(file, FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => return Ok(()),
            Err(rustix::io::Errno::WOULDBLOCK) => {}
            Err(_) => return Err(SessionError::Io("lock session")),
        }
        if Instant::now() >= deadline {
            return Err(SessionError::Locked);
        }
        std::thread::sleep(LOCK_POLL);
    }
}

/// `path` with symlinks resolved through its longest existing ancestor and the missing suffix
/// appended; `None` when it cannot be resolved.
#[must_use]
pub fn resolve_path(path: &Path) -> Option<PathBuf> {
    let mut ancestor = path;
    let mut suffix = Vec::new();
    while std::fs::symlink_metadata(ancestor).is_err() {
        suffix.push(ancestor.file_name()?.to_owned());
        ancestor = ancestor.parent()?;
    }
    let mut real = ancestor.canonicalize().ok()?;
    real.extend(suffix.iter().rev());
    Some(real)
}

/// Read a header line, bounded.
fn read_header(reader: &mut impl BufRead) -> Result<Header, SessionError> {
    let mut line = Vec::new();
    let mut limited = reader.take(HEADER_MAX as u64 + 1);
    limited
        .read_until(b'\n', &mut line)
        .map_err(io("read session"))?;
    if line.last() != Some(&b'\n') {
        return Err(SessionError::Corrupt);
    }
    schema::parse_header(&line[..line.len() - 1])
}

impl SessionStore {
    /// A store under `root`, which is created private on first save.
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self {
            root: root.into(),
            max_bytes: DEFAULT_MAX_BYTES,
            fault: None,
            forbidden: None,
        }
    }

    /// Refuse to create or use a root that resolves (through symlinks) into `dir`, such as the
    /// project: saved conversations must not land in a repository.
    #[must_use]
    pub fn forbidding(mut self, dir: &Path) -> Self {
        self.forbidden = resolve_path(dir);
        self
    }

    /// Fail unless the root resolves outside the forbidden directory. Called before anything
    /// is created, and again by each operation, so a link made later is caught too.
    fn check_location(&self) -> Result<(), SessionError> {
        let Some(forbidden) = &self.forbidden else {
            return Ok(());
        };
        match resolve_path(&self.root) {
            Some(real) if !real.starts_with(forbidden) => Ok(()),
            _ => Err(SessionError::Insecure),
        }
    }

    /// The default root: `$XDG_STATE_HOME/turbo-rig`, else `~/.local/state/turbo-rig`.
    ///
    /// # Errors
    /// Returns an error when neither `XDG_STATE_HOME` (absolute) nor `HOME` is set.
    pub fn default_root() -> Result<PathBuf, AppError> {
        let base = match std::env::var_os("XDG_STATE_HOME").filter(|v| !v.is_empty()) {
            Some(path) if Path::new(&path).is_absolute() => PathBuf::from(path),
            _ => PathBuf::from(
                std::env::var_os("HOME")
                    .filter(|v| !v.is_empty())
                    .ok_or(AppError::Session(SessionError::Io("HOME is not set")))?,
            )
            .join(".local/state"),
        };
        Ok(base.join("turbo-rig"))
    }

    /// Where this store keeps its files.
    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Refuse to write or read a payload larger than `bytes`.
    #[must_use]
    pub fn with_max_bytes(mut self, bytes: u64) -> Self {
        self.max_bytes = bytes;
        self
    }

    /// Inject save failures (tests).
    #[must_use]
    pub fn with_fault_hook(mut self, hook: FaultHook) -> Self {
        self.fault = Some(hook);
        self
    }

    fn fault(&self, stage: SaveStage) -> std::io::Result<()> {
        self.fault.as_ref().map_or(Ok(()), |hook| (hook.0)(stage))
    }

    fn project_dir(&self, project: &ProjectId) -> PathBuf {
        let digest = Sha256::digest(project.0.as_bytes());
        let key: String = digest.iter().take(16).map(|b| format!("{b:02x}")).collect();
        self.root.join("projects").join(key)
    }

    fn check_ids(project: &ProjectId, session: &SessionId) -> Result<(), SessionError> {
        if schema::valid_project_id(&project.0) && schema::valid_session_id(&session.0) {
            Ok(())
        } else {
            Err(SessionError::InvalidId)
        }
    }

    /// Create the directories for `project` (private), or verify them.
    fn prepare(&self, project: &ProjectId) -> Result<PathBuf, SessionError> {
        self.check_location()?;
        private_dir(&self.root, true, true)?;
        private_dir(&self.root.join("projects"), true, false)?;
        let dir = self.project_dir(project);
        private_dir(&dir, true, false)?;
        Ok(dir)
    }

    /// Verify the directories for `project` exist and are private, creating nothing.
    fn existing(&self, project: &ProjectId) -> Result<PathBuf, SessionError> {
        self.check_location()?;
        private_dir(&self.root, false, true)?;
        private_dir(&self.root.join("projects"), false, false)?;
        let dir = self.project_dir(project);
        private_dir(&dir, false, false)?;
        Ok(dir)
    }

    /// Save a snapshot atomically: the previous copy stays intact unless the new one is
    /// complete. The sequence must exceed the stored one.
    ///
    /// # Errors
    /// Conflict when another writer saved first, `Locked` when a concurrent save holds the
    /// session, `SaveUncertain` when the copy replaced the old one but could not be flushed,
    /// and other session errors for storage failures. On any error other than
    /// `SaveUncertain` the previous copy is unchanged.
    pub fn save(&self, snapshot: &SessionSnapshot) -> Result<(), AppError> {
        self.save_inner(snapshot).map_err(AppError::Session)
    }

    fn save_inner(&self, snapshot: &SessionSnapshot) -> Result<(), SessionError> {
        Self::check_ids(&snapshot.project, &snapshot.session)?;
        if snapshot.sequence == 0 {
            return Err(SessionError::InvalidId);
        }
        let (header, body) = schema::encode(snapshot)?;
        if body.len() as u64 > self.max_bytes {
            return Err(SessionError::TooLarge);
        }
        let dir = self.prepare(&snapshot.project)?;
        let id = &snapshot.session.0;
        let guard = open_lock(&dir.join(format!(".{id}.save")))?;
        try_lock(&guard, LOCK_WAIT)?;
        let path = dir.join(format!("{id}.session"));
        match open_private(&path).and_then(|f| read_header(&mut BufReader::new(f))) {
            Ok(existing) => {
                if existing.project != snapshot.project {
                    return Err(SessionError::ProjectMismatch);
                }
                if existing.sequence >= snapshot.sequence {
                    return Err(SessionError::Conflict);
                }
            }
            Err(SessionError::NotFound | SessionError::Corrupt) => {}
            Err(e) => return Err(e),
        }
        // Holding the save lock, any temporary file of this session is a crashed save's.
        remove_temps(&dir, id);
        let mut temp = tempfile::Builder::new()
            .prefix(&format!(".{id}."))
            .suffix(".tmp")
            .tempfile_in(&dir)
            .map_err(io("create temporary session"))?;
        let mut write = || -> std::io::Result<()> {
            self.fault(SaveStage::Write)?;
            temp.write_all(&header)?;
            temp.write_all(&body)?;
            self.fault(SaveStage::Sync)?;
            temp.as_file().sync_all()
        };
        write().map_err(io("write session"))?;
        // A failed rename drops `temp`, which removes it; the old copy is untouched.
        self.fault(SaveStage::Rename)
            .and_then(|()| temp.persist(&path).map(|_| ()).map_err(|e| e.error))
            .map_err(io("replace session"))?;
        self.fault(SaveStage::SyncDir)
            .and_then(|()| File::open(&dir)?.sync_all())
            .map_err(|_| SessionError::SaveUncertain)
    }

    /// Load and verify a saved session. Nothing in the result has run or been granted.
    ///
    /// # Errors
    /// `NotFound`, `Corrupt` (damage, a digest mismatch, or invalid structure),
    /// `UnsupportedVersion`, `ProjectMismatch`, `Insecure` (storage is not private),
    /// `TooLarge`, or a storage error.
    pub fn load(
        &self,
        project: &ProjectId,
        session: &SessionId,
    ) -> Result<SessionSnapshot, AppError> {
        self.load_inner(project, session).map_err(AppError::Session)
    }

    fn load_inner(
        &self,
        project: &ProjectId,
        session: &SessionId,
    ) -> Result<SessionSnapshot, SessionError> {
        Self::check_ids(project, session)?;
        let dir = self.existing(project)?;
        let file = open_private(&dir.join(format!("{}.session", session.0)))?;
        let mut reader = BufReader::new(file);
        let header = read_header(&mut reader)?;
        if &header.project != project {
            return Err(SessionError::ProjectMismatch);
        }
        if &header.session != session {
            return Err(SessionError::Corrupt);
        }
        if header.payload_len > self.max_bytes {
            return Err(SessionError::TooLarge);
        }
        // One byte more than declared proves there is nothing trailing.
        let mut body = Vec::new();
        reader
            .take(header.payload_len + 1)
            .read_to_end(&mut body)
            .map_err(io("read session"))?;
        schema::decode(&header, &body)
    }

    /// Delete a saved session and any leftover temporary copy of it.
    ///
    /// # Errors
    /// `NotFound`, or `Locked` when another process has it open.
    pub fn delete(&self, project: &ProjectId, session: &SessionId) -> Result<(), AppError> {
        self.delete_inner(project, session)
            .map_err(AppError::Session)
    }

    fn delete_inner(&self, project: &ProjectId, session: &SessionId) -> Result<(), SessionError> {
        Self::check_ids(project, session)?;
        let dir = self.existing(project)?;
        let id = &session.0;
        let save = open_lock(&dir.join(format!(".{id}.save")))?;
        try_lock(&save, LOCK_WAIT)?;
        let open = open_lock(&dir.join(format!("{id}.lock")))?;
        try_lock(&open, Duration::ZERO)?;
        let path = dir.join(format!("{id}.session"));
        let removed = std::fs::remove_file(&path);
        remove_temps(&dir, id);
        // The lock files stay: a claimant that already opened one would otherwise lock an
        // unlinked inode while another locks a new file at the same path.
        match removed {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(SessionError::NotFound),
            Err(_) => Err(SessionError::Io("delete session")),
        }
    }

    /// Mark the session as open in this process. Another claim, or a delete, then fails with
    /// `Locked` until the claim is dropped or the process exits.
    ///
    /// # Errors
    /// `Locked` when another process holds it.
    pub fn claim(
        &self,
        project: &ProjectId,
        session: &SessionId,
    ) -> Result<SessionClaim, AppError> {
        self.claim_inner(project, session)
            .map_err(AppError::Session)
    }

    fn claim_inner(
        &self,
        project: &ProjectId,
        session: &SessionId,
    ) -> Result<SessionClaim, SessionError> {
        Self::check_ids(project, session)?;
        let dir = self.prepare(project)?;
        let file = open_lock(&dir.join(format!("{}.lock", session.0)))?;
        try_lock(&file, Duration::ZERO)?;
        Ok(SessionClaim { _file: file })
    }

    /// Saved sessions of `project`, newest first, read from their headers only (history is
    /// not loaded). Unreadable, foreign or unsupported files are left out.
    ///
    /// # Errors
    /// A storage error, or `Insecure` when the directories are not private. A project with
    /// no saved sessions yields an empty list.
    pub fn list(&self, project: &ProjectId) -> Result<Vec<SessionSummary>, AppError> {
        self.list_inner(project).map_err(AppError::Session)
    }

    fn list_inner(&self, project: &ProjectId) -> Result<Vec<SessionSummary>, SessionError> {
        if !schema::valid_project_id(&project.0) {
            return Err(SessionError::InvalidId);
        }
        let dir = match self.existing(project) {
            Ok(dir) => dir,
            Err(SessionError::NotFound) => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let mut found = Vec::new();
        for entry in std::fs::read_dir(&dir)
            .map_err(io("list sessions"))?
            .take(MAX_SCANNED)
            .flatten()
        {
            let name = entry.file_name();
            let Some(stem) = name.to_str().and_then(|n| n.strip_suffix(".session")) else {
                continue;
            };
            if !schema::valid_session_id(stem) {
                continue;
            }
            let Ok(file) = open_private(&entry.path()) else {
                continue;
            };
            let Ok(header) = read_header(&mut BufReader::new(file)) else {
                continue;
            };
            if &header.project == project && header.session.0 == stem {
                found.push(header.summary());
            }
        }
        found.sort_by(|a, b| b.updated.cmp(&a.updated).then(a.session.cmp(&b.session)));
        found.truncate(MAX_LISTED);
        Ok(found)
    }
}

fn remove_temps(dir: &Path, id: &str) {
    let prefix = format!(".{id}.");
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if let Some(name) = name.to_str()
            && name.starts_with(&prefix)
            && name.ends_with(".tmp")
        {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}
