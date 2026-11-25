use std::collections::BTreeMap;
use std::hash::Hash;
use std::sync::{Arc, Mutex, PoisonError};

use tokio::sync::{
    Mutex as AsyncMutex, OwnedMutexGuard, OwnedRwLockReadGuard, OwnedRwLockWriteGuard, RwLock,
};

pub struct KeyedLocks<K> {
    locks: Mutex<BTreeMap<K, Arc<AsyncMutex<()>>>>,
}

impl<K: Ord + Clone> Default for KeyedLocks<K> {
    fn default() -> Self {
        Self { locks: Mutex::new(BTreeMap::new()) }
    }
}

impl<K: Ord + Clone> KeyedLocks<K> {
    pub async fn lock(&self, key: &K) -> OwnedMutexGuard<()> {
        let lock = {
            let mut locks = self.locks.lock().unwrap_or_else(PoisonError::into_inner);
            locks.retain(|_, lock| Arc::strong_count(lock) > 1);
            Arc::clone(locks.entry(key.clone()).or_default())
        };
        lock.lock_owned().await
    }
}

pub struct Gates<K> {
    gates: Mutex<BTreeMap<K, Arc<RwLock<()>>>>,
}

impl<K: Ord + Clone + Hash> Default for Gates<K> {
    fn default() -> Self {
        Self { gates: Mutex::new(BTreeMap::new()) }
    }
}

impl<K: Ord + Clone + Hash> Gates<K> {
    fn gate(&self, key: &K) -> Arc<RwLock<()>> {
        let mut gates = self.gates.lock().unwrap_or_else(PoisonError::into_inner);
        Arc::clone(gates.entry(key.clone()).or_default())
    }

    pub async fn pass(&self, key: &K) -> OwnedRwLockReadGuard<()> {
        self.gate(key).read_owned().await
    }

    pub async fn close(&self, key: &K) -> OwnedRwLockWriteGuard<()> {
        self.gate(key).write_owned().await
    }
}
