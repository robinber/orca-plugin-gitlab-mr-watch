//! Durable scan state, one file per GitLab account, and the lock that keeps scans from overlapping.
//!
//! State tells what a user works on, so its folders and files are private to them.

use std::fs::{self, DirBuilder, File, OpenOptions, TryLockError};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use serde::de::{DeserializeOwned, IgnoredAny};
use serde::{Deserialize, Serialize};

use crate::domain::{Host, User};
use crate::watch::WatchState;

const FORMAT_VERSION: u32 = 4;

#[derive(Debug, thiserror::Error)]
pub(crate) enum StoreError {
    #[error("cannot {action} {}", .path.display())]
    Io {
        action: &'static str,
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error(
        "the scan state {} is damaged; move it away to start from a new baseline",
        .path.display()
    )]
    Damaged {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error(
        "the scan state {} uses format {found}, this version reads format {FORMAT_VERSION}; \
         move it away to start from a new baseline",
        .path.display()
    )]
    Format { path: PathBuf, found: u32 },
    #[error("cannot encode the scan state")]
    Encode(#[source] serde_json::Error),
}

/// Held for a whole live scan; released when dropped or when the process ends.
#[derive(Debug)]
pub(crate) struct ScanLock {
    file: File,
}

impl Drop for ScanLock {
    fn drop(&mut self) {
        // Closing the file is not enough while a child between fork and exec still shares it.
        // Should this fail, the lock still goes away with the last copy of the descriptor.
        drop(self.file.unlock());
    }
}

/// Takes the lock of `state_dir`, or `None` when another scan holds it.
pub(crate) fn lock(state_dir: &Path) -> Result<Option<ScanLock>, StoreError> {
    create_private_dir(state_dir)?;
    let path = state_dir.join("scan.lock");
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .open(&path)
        .map_err(io_error("open", &path))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(ScanLock { file })),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(source)) => Err(io_error("lock", &path)(source)),
    }
}

/// The state file of one GitLab account.
#[derive(Debug)]
pub(crate) struct Store {
    folder: PathBuf,
}

#[derive(Serialize, Deserialize)]
struct Envelope<T> {
    version: u32,
    state: T,
}

impl Store {
    pub(crate) fn new(state_dir: &Path, host: &Host, user: &User) -> Self {
        Self {
            folder: state_dir
                .join(host.directory_name())
                .join(user.id.to_string()),
        }
    }

    /// The saved state, or `None` before the first scan. A state of another format is refused
    /// and left as it is.
    pub(crate) fn load(&self) -> Result<Option<WatchState>, StoreError> {
        let path = self.path();
        let bytes = match fs::read(&path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(source) => return Err(io_error("read", &path)(source)),
        };
        // The version is read first, so another layout is not reported as damage.
        match self.parse::<IgnoredAny>(&bytes)?.version {
            FORMAT_VERSION => Ok(Some(self.parse::<WatchState>(&bytes)?.state)),
            found => Err(StoreError::Format { path, found }),
        }
    }

    fn parse<T: DeserializeOwned>(&self, bytes: &[u8]) -> Result<Envelope<T>, StoreError> {
        serde_json::from_slice(bytes).map_err(|source| StoreError::Damaged {
            path: self.path(),
            source,
        })
    }

    /// Replaces the saved state atomically. Only the holder of the [`ScanLock`] may call this.
    pub(crate) fn save(&self, _lock: &ScanLock, state: &WatchState) -> Result<(), StoreError> {
        let bytes = serde_json::to_vec(&Envelope {
            version: FORMAT_VERSION,
            state,
        })
        .map_err(StoreError::Encode)?;
        create_private_dir(&self.folder)?;
        let temporary = self.folder.join("state.json.tmp");
        let path = self.path();
        let result = write_synced(&temporary, &bytes)
            .and_then(|()| fs::rename(&temporary, &path).map_err(io_error("replace", &path)))
            .and_then(|()| sync_dir(&self.folder));
        if result.is_err() {
            // Best effort: the next save truncates a leftover, and the error below is what counts.
            drop(fs::remove_file(&temporary));
        }
        result
    }

    fn path(&self) -> PathBuf {
        self.folder.join("state.json")
    }
}

fn write_synced(path: &Path, bytes: &[u8]) -> Result<(), StoreError> {
    let mut file = OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .mode(0o600)
        .open(path)
        .map_err(io_error("create", path))?;
    file.write_all(bytes).map_err(io_error("write", path))?;
    file.sync_all().map_err(io_error("sync", path))
}

fn sync_dir(path: &Path) -> Result<(), StoreError> {
    File::open(path)
        .and_then(|dir| dir.sync_all())
        .map_err(io_error("sync", path))
}

fn create_private_dir(path: &Path) -> Result<(), StoreError> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)
        .map_err(io_error("create", path))
}

fn io_error(action: &'static str, path: &Path) -> impl FnOnce(io::Error) -> StoreError {
    let path = path.to_owned();
    move |source| StoreError::Io {
        action,
        path,
        source,
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::PermissionsExt;

    use crate::domain::UserId;

    use super::*;

    fn store(dir: &Path) -> Store {
        let user = User {
            id: UserId(7),
            username: "me".into(),
        };
        let host: Host = "gitlab.example:8443".parse().unwrap();
        Store::new(dir, &host, &user)
    }

    #[test]
    fn state_survives_a_save_and_is_private() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("state");
        let store = store(&root);
        assert_eq!(store.load().unwrap(), None);
        let lock = lock(&root).unwrap().unwrap();
        let mut state = WatchState::default();
        state.observe(
            crate::watch::Observation {
                authored: crate::watch::Known::Yes(Vec::new()),
                ..crate::watch::Observation::default()
            },
            &crate::scope::Coverage::default(),
            UserId(7),
            1,
        );
        store.save(&lock, &state).unwrap();
        assert_eq!(store.load().unwrap(), Some(state));
        let file = root.join("gitlab.example_8443/7/state.json");
        assert_eq!(
            fs::metadata(&file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(&root).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert!(!file.with_file_name("state.json.tmp").exists());
    }

    #[test]
    fn damaged_older_and_newer_states_are_refused_rather_than_restarted() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(dir.path());
        fs::create_dir_all(&store.folder).unwrap();
        fs::write(store.path(), "{\"version\":4,\"state\":{").unwrap();
        assert!(matches!(store.load(), Err(StoreError::Damaged { .. })));
        for version in [1, 2, 3, 5] {
            let text = format!("{{\"version\":{version},\"state\":{{\"other\":1}}}}");
            fs::write(store.path(), &text).unwrap();
            let error = store.load().unwrap_err();
            assert!(
                matches!(error, StoreError::Format { found, .. } if found == version),
                "{version}"
            );
            assert!(
                error
                    .to_string()
                    .ends_with("move it away to start from a new baseline"),
                "{error}"
            );
        }
    }

    #[test]
    fn only_one_scan_holds_the_lock() {
        let dir = tempfile::tempdir().unwrap();
        let held = lock(dir.path()).unwrap();
        assert!(held.is_some());
        assert!(lock(dir.path()).unwrap().is_none());
        drop(held);
        assert!(lock(dir.path()).unwrap().is_some());
    }
}
