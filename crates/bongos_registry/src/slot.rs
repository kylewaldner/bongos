use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use parking_lot::RwLock;

/// A thread-safe holder of at most one `Arc<T>` entry. Slots are never sealed.
pub struct Slot<T: ?Sized> {
    value: RwLock<Option<Arc<T>>>,
}

impl<T: ?Sized> Default for Slot<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: ?Sized> Slot<T> {
    /// Creates an empty slot.
    pub fn new() -> Self {
        Self {
            value: RwLock::new(None),
        }
    }

    /// Puts `entry` in the slot and returns the entry it replaces.
    pub fn set(&self, entry: Arc<T>) -> Option<Arc<T>> {
        self.value.write().replace(entry)
    }

    /// Empties the slot and returns the entry it held.
    pub fn take(&self) -> Option<Arc<T>> {
        self.value.write().take()
    }

    /// Returns the entry in the slot.
    pub fn get(&self) -> Option<Arc<T>> {
        self.value.read().clone()
    }
}

/// A single-threaded holder of at most one `Rc<T>` entry: [`Slot`] over `Rc` and `RefCell`.
pub struct LocalSlot<T: ?Sized> {
    value: RefCell<Option<Rc<T>>>,
}

impl<T: ?Sized> Default for LocalSlot<T> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T: ?Sized> LocalSlot<T> {
    /// Creates an empty slot.
    pub fn new() -> Self {
        Self {
            value: RefCell::new(None),
        }
    }

    /// Puts `entry` in the slot and returns the entry it replaces.
    pub fn set(&self, entry: Rc<T>) -> Option<Rc<T>> {
        self.value.borrow_mut().replace(entry)
    }

    /// Empties the slot and returns the entry it held.
    pub fn take(&self) -> Option<Rc<T>> {
        self.value.borrow_mut().take()
    }

    /// Returns the entry in the slot.
    pub fn get(&self) -> Option<Rc<T>> {
        self.value.borrow().clone()
    }
}
