use std::{
    collections::HashSet,
    hash::Hash,
    sync::{Arc, Mutex},
};

/// A set of keys with work in flight. Clones share the set.
pub struct BusyGuards<K: Eq + Hash + Clone> {
    busy: Arc<Mutex<HashSet<K>>>,
}

impl<K: Eq + Hash + Clone> Clone for BusyGuards<K> {
    fn clone(&self) -> Self {
        Self {
            busy: self.busy.clone(),
        }
    }
}

impl<K: Eq + Hash + Clone> Default for BusyGuards<K> {
    fn default() -> Self {
        Self {
            busy: Arc::default(),
        }
    }
}

impl<K: Eq + Hash + Clone> BusyGuards<K> {
    pub fn new() -> Self {
        Self::default()
    }

    /// Marks `key` busy until the guard drops; a busy key is handed back as the error.
    pub fn try_acquire(&self, key: K) -> Result<BusyGuard<K>, K> {
        let mut busy = self.busy.lock().unwrap_or_else(|e| e.into_inner());
        if busy.insert(key.clone()) {
            Ok(BusyGuard {
                busy: self.busy.clone(),
                key,
            })
        } else {
            Err(key)
        }
    }

    /// Whether `key` is held right now.
    pub fn is_busy(&self, key: &K) -> bool {
        self.busy
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains(key)
    }
}

/// Frees its key when dropped.
pub struct BusyGuard<K: Eq + Hash> {
    busy: Arc<Mutex<HashSet<K>>>,
    key: K,
}

impl<K: Eq + Hash> Drop for BusyGuard<K> {
    fn drop(&mut self) {
        self.busy
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.key);
    }
}
