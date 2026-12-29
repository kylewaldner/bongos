use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use crate::entries::{Entries, report_sealed};

struct Inner<T: ?Sized> {
    entries: Entries<Rc<T>>,
    snapshot: Rc<[Rc<T>]>,
}

impl<T: ?Sized> Inner<T> {
    /// Rebuilds the snapshot after a change and returns the old one, to be dropped after the
    /// borrow is released (so no entry's `Drop` runs under the borrow).
    fn rebuild(&mut self) -> Rc<[Rc<T>]> {
        let snapshot = self.entries.values().collect();
        std::mem::replace(&mut self.snapshot, snapshot)
    }
}

/// A single-threaded ordered registry of `Rc<T>` entries, each named or unnamed: the same API as
/// [`crate::Registry`] over `Rc` and `RefCell`.
///
/// Each change rebuilds the snapshot once, so [`LocalRegistry::snapshot`] is one `Rc` clone. No
/// entry is called while the `RefCell` is borrowed, so an entry that registers into the same
/// registry while a snapshot is iterated cannot hit a borrow error. `T` may be unsized, so
/// `LocalRegistry<dyn Trait>` works.
pub struct LocalRegistry<T: ?Sized> {
    inner: RefCell<Inner<T>>,
}

impl<T: ?Sized> Default for LocalRegistry<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: ?Sized> LocalRegistry<T> {
    /// Creates an empty, unsealed registry.
    pub fn new() -> Self {
        Self {
            inner: RefCell::new(Inner {
                entries: Entries::new(),
                snapshot: Rc::from(Vec::new()),
            }),
        }
    }

    /// Runs an insert unless the registry is sealed; when it is, reports the insert of `name`
    /// (a panic in debug builds, an error log in release builds) with no borrow held.
    fn insert_with<R>(
        &self,
        name: Option<&str>,
        change: impl FnOnce(&mut Entries<Rc<T>>) -> R,
    ) -> Option<R> {
        let message = {
            let mut inner = self.inner.borrow_mut();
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
    pub fn insert(&self, name: impl Into<Arc<str>>, entry: Rc<T>) -> Option<Rc<T>> {
        let name = name.into();
        self.insert_with(Some(&name.clone()), |entries| entries.insert(name, entry))
            .flatten()
    }

    /// Inserts `entry` under `name` right before the entry named `before`, or at the end when no
    /// entry is named `before`. An entry already registered under `name` is removed first. After a
    /// seal the insert panics in debug builds and is ignored in release builds.
    pub fn insert_before(&self, before: &str, name: impl Into<Arc<str>>, entry: Rc<T>) {
        let name = name.into();
        self.insert_with(Some(&name.clone()), |entries| {
            entries.insert_before(before, name, entry)
        });
    }

    /// Appends an unnamed entry. Unnamed entries are never replaced, so pushing the same entry
    /// twice keeps both. After a seal the push panics in debug builds and is ignored in release
    /// builds.
    pub fn push(&self, entry: Rc<T>) {
        self.insert_with(None, |entries| entries.push(entry));
    }

    /// Removes the entry named `name` and returns it. Removing is allowed after a seal.
    pub fn remove(&self, name: &str) -> Option<Rc<T>> {
        let mut inner = self.inner.borrow_mut();
        let removed = inner.entries.remove(name)?;
        let old_snapshot = inner.rebuild();
        drop(inner);
        drop(old_snapshot);
        Some(removed)
    }

    /// Returns the entry named `name`.
    pub fn get(&self, name: &str) -> Option<Rc<T>> {
        self.inner.borrow().entries.get(name)
    }

    /// Returns every entry, named and unnamed, in registration order. A snapshot never changes:
    /// later changes to the registry build a new one.
    pub fn snapshot(&self) -> Rc<[Rc<T>]> {
        self.inner.borrow().snapshot.clone()
    }

    /// Returns the names of the named entries in registration order. Unnamed entries (from
    /// [`LocalRegistry::push`]) are left out, so this can be shorter than [`LocalRegistry::len`].
    pub fn names(&self) -> Vec<Arc<str>> {
        self.inner.borrow().entries.names()
    }

    /// Returns the number of entries, named and unnamed.
    pub fn len(&self) -> usize {
        self.inner.borrow().entries.len()
    }

    /// Returns whether the registry holds no entry.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Seals the registry and returns its snapshot. `what` names the sealer and appears in the
    /// message of any later insert. Sealing again keeps the first `what`.
    pub fn seal(&self, what: &'static str) -> Rc<[Rc<T>]> {
        let mut inner = self.inner.borrow_mut();
        inner.entries.seal(what);
        inner.snapshot.clone()
    }
}
