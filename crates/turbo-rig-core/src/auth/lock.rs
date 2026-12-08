//! A bounded, advisory, cross-process lock for one credential identity.
//!
//! The lock file holds no data; it lives in a private directory and is named by a hash. The
//! kernel drops the lock when its holder exits, so a crashed process cannot wedge a refresh.

use std::{
    fs::{DirBuilder, File, OpenOptions},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::Duration,
};

use rustix::fs::{FlockOperation, OFlags, flock};
use sha2::{Digest, Sha256};

use super::error::{OAuthError, OAuthErrorKind};

const POLL: Duration = Duration::from_millis(20);

/// Holds the lock until dropped.
#[derive(Debug)]
pub(crate) struct RefreshLock {
    _file: File,
}

fn lock_path(dir: &Path, key: &str) -> PathBuf {
    dir.join(format!("{:x}.lock", Sha256::digest(key.as_bytes())))
}

fn unavailable(message: &'static str) -> OAuthError {
    OAuthError::new(OAuthErrorKind::Store, message)
}

/// Take the exclusive lock for `key`, waiting at most `bound`.
pub(crate) async fn acquire(
    dir: &Path,
    key: &str,
    bound: Duration,
) -> Result<RefreshLock, OAuthError> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .map_err(|_| unavailable("credential lock directory is unavailable"))?;
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .mode(0o600)
        // A planted symlink must not redirect the lock somewhere else.
        .custom_flags(i32::try_from(OFlags::NOFOLLOW.bits()).unwrap_or(0))
        .open(lock_path(dir, key))
        .map_err(|_| unavailable("credential lock file is unavailable"))?;
    let deadline = tokio::time::Instant::now() + bound;
    loop {
        match flock(&file, FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => return Ok(RefreshLock { _file: file }),
            Err(rustix::io::Errno::WOULDBLOCK) => {}
            Err(_) => return Err(unavailable("credential lock could not be taken")),
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(OAuthError::new(
                OAuthErrorKind::Timeout,
                "another process held the credential lock too long",
            ));
        }
        tokio::time::sleep(POLL).await;
    }
}
