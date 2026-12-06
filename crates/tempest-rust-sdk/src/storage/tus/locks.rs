//! One async lock per upload, dropped when nobody holds or waits on it:
//! Python's `_KeyedLocks`.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use tokio::sync::OwnedMutexGuard;

type Table = Arc<Mutex<HashMap<String, (Arc<tokio::sync::Mutex<()>>, usize)>>>;

/// The per-upload lock table of a [`TusStore`](super::TusStore).
///
/// It lives on the store, so every router built over one store and its
/// [`purge_expired`](super::TusStore::purge_expired) share it. It covers one
/// process: two replicas can still race on one upload, so route an
/// upload's requests to one replica.
#[derive(Debug, Default)]
pub struct TusUploadLocks {
    table: Table,
}

/// Counts one holder or waiter of a key; the last one out drops the entry.
#[derive(Debug)]
struct Registration {
    table: Table,
    key: String,
}

impl Drop for Registration {
    fn drop(&mut self) {
        let mut table = self.table.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(entry) = table.get_mut(&self.key) {
            if entry.1 <= 1 {
                table.remove(&self.key);
            } else {
                entry.1 -= 1;
            }
        }
    }
}

/// The lock of one key, released on drop.
#[derive(Debug)]
pub struct TusUploadGuard {
    _lock: OwnedMutexGuard<()>,
    _registration: Registration,
}

impl TusUploadLocks {
    fn register(&self, key: &str) -> (Arc<tokio::sync::Mutex<()>>, Registration) {
        let mut table = self.table.lock().unwrap_or_else(PoisonError::into_inner);
        let entry = table
            .entry(key.to_owned())
            .or_insert_with(|| (Arc::new(tokio::sync::Mutex::new(())), 0));
        entry.1 += 1;
        (
            Arc::clone(&entry.0),
            Registration {
                table: Arc::clone(&self.table),
                key: key.to_owned(),
            },
        )
    }

    /// Hold the lock of `key`, waiting for it.
    pub async fn hold(&self, key: &str) -> TusUploadGuard {
        let (lock, registration): (Arc<tokio::sync::Mutex<()>>, Registration) = self.register(key);
        TusUploadGuard {
            _lock: lock.lock_owned().await,
            _registration: registration,
        }
    }

    /// Hold the lock of `key` only when nobody holds or waits on it; `None`,
    /// without waiting, when someone does.
    #[must_use]
    pub fn try_hold(&self, key: &str) -> Option<TusUploadGuard> {
        let mut table = self.table.lock().unwrap_or_else(PoisonError::into_inner);
        if table.contains_key(key) {
            return None;
        }
        let lock: Arc<tokio::sync::Mutex<()>> = Arc::new(tokio::sync::Mutex::new(()));
        let guard: OwnedMutexGuard<()> = Arc::clone(&lock).try_lock_owned().ok()?;
        table.insert(key.to_owned(), (lock, 1));
        Some(TusUploadGuard {
            _lock: guard,
            _registration: Registration {
                table: Arc::clone(&self.table),
                key: key.to_owned(),
            },
        })
    }
}
