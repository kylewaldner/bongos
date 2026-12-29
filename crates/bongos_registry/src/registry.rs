use std::sync::Arc;

use parking_lot::RwLock;

use crate::entries::{Entries, report_sealed};

struct Inner<T: ?Sized> {
    entries: Entries<Arc<T>>,
    snapshot: Arc<[Arc<T>]>,
}

impl<T: ?Sized> Inner<T> {
    /// Rebuilds the snapshot after a change and returns the old one, to be dropped after the lock
    /// is released (so no entry's `Drop` runs under the lock).
    fn rebuild(&mut self) -> Arc<[Arc<T>]> {
        let snapshot = self.entries.values().collect();
        std::mem::replace(&mut self.snapshot, snapshot)
    }
}

/// A thread-safe ordered registry of `Arc<T>` entries, each named or unnamed.
///
/// Writes copy on write: each change rebuilds the snapshot once, so [`Registry::snapshot`] is one
/// `Arc` clone under a read lock. No entry is called under the lock, so an entry that registers
/// into the same registry while a snapshot is iterated cannot deadlock. `T` may be unsized, so
/// `Registry<dyn Fn() + Send + Sync>` works. The registry is `Send` and `Sync` when `T` is.
pub struct Registry<T: ?Sized> {
    inner: RwLock<Inner<T>>,
}

impl<T: ?Sized> Default for Registry<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: ?Sized> Registry<T> {
    /// Creates an empty, unsealed registry.
    pub fn new() -> Self {
        Self {
            inner: RwLock::new(Inner {
                entries: Entries::new(),
                snapshot: Arc::from(Vec::new()),
            }),
        }
    }

    /// Runs an insert unless the registry is sealed; when it is, reports the insert of `name`
    /// (a panic in debug builds, an error log in release builds) with no lock held.
    fn insert_with<R>(
        &self,
        name: Option<&str>,
        change: impl FnOnce(&mut Entries<Arc<T>>) -> R,
    ) -> Option<R> {
        let message = {
            let mut inner = self.inner.write();
            match inner.entries.sealed_message(name) {
                Some(message) => message,
                None => {
                    let result = change(&mut inner.entries);
                    let old_snapshot = inner.rebuild();
                    drop(inner);
                    drop(old_snapshot);
                    return Some(result);
                }
            }
        };
        report_sealed(message);
        None
    }

    /// Inserts `entry` under `name`. An entry already registered under that name is replaced in
    /// its position and returned; otherwise the entry is appended at the end. After a seal the
    /// insert panics in debug builds and is ignored (returning `None`) in release builds.
    pub fn insert(&self, name: impl Into<Arc<str>>, entry: Arc<T>) -> Option<Arc<T>> {
        let name = name.into();
        self.insert_with(Some(&name.clone()), |entries| entries.insert(name, entry))
            .flatten()
    }

    /// Inserts `entry` under `name` right before the entry named `before`, or at the end when no
    /// entry is named `before`. An entry already registered under `name` is removed first. After a
    /// seal the insert panics in debug builds and is ignored in release builds.
    pub fn insert_before(&self, before: &str, name: impl Into<Arc<str>>, entry: Arc<T>) {
        let name = name.into();
        self.insert_with(Some(&name.clone()), |entries| {
            entries.insert_before(before, name, entry)
        });
    }

    /// Appends an unnamed entry. Unnamed entries are never replaced, so pushing the same entry
    /// twice keeps both. After a seal the push panics in debug builds and is ignored in release
    /// builds.
    pub fn push(&self, entry: Arc<T>) {
        self.insert_with(None, |entries| entries.push(entry));
    }

    /// Removes the entry named `name` and returns it. Removing is allowed after a seal.
    pub fn remove(&self, name: &str) -> Option<Arc<T>> {
        let mut inner = self.inner.write();
        let removed = inner.entries.remove(name)?;
        let old_snapshot = inner.rebuild();
        drop(inner);
        drop(old_snapshot);
        Some(removed)
    }

    /// Returns the entry named `name`.
    pub fn get(&self, name: &str) -> Option<Arc<T>> {
        self.inner.read().entries.get(name)
    }

    /// Returns every entry, named and unnamed, in registration order. A snapshot never changes:
    /// later changes to the registry build a new one.
    pub fn snapshot(&self) -> Arc<[Arc<T>]> {
        self.inner.read().snapshot.clone()
    }

    /// Returns the names of the named entries in registration order. Unnamed entries (from
    /// [`Registry::push`]) are left out, so this can be shorter than [`Registry::len`].
    pub fn names(&self) -> Vec<Arc<str>> {
        self.inner.read().entries.names()
    }

    /// Returns the number of entries, named and unnamed.
    pub fn len(&self) -> usize {
        self.inner.read().entries.len()
    }

    /// Returns whether the registry holds no entry.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Seals the registry and returns its snapshot. `what` names the sealer (for example the
    /// start-up step that finished registration) and appears in the message of any later insert.
    /// Sealing again keeps the first `what`.
    pub fn seal(&self, what: &'static str) -> Arc<[Arc<T>]> {
        let mut inner = self.inner.write();
        inner.entries.seal(what);
        inner.snapshot.clone()
    }
}
