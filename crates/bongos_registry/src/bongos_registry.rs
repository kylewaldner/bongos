//! Small generic registries, free of GPUI.
//!
//! A [`Registry`] holds entries in registration order, each optionally named, and hands out a
//! copy-on-write snapshot: every change rebuilds the snapshot once, so a read is one `Arc` clone
//! under a read lock, and no entry is ever called while the lock is held. A registry can be sealed
//! once start-up is over; a later insert then panics in debug builds and is logged and ignored in
//! release builds. [`LocalRegistry`] is the same over `Rc` and `RefCell` for one thread.
//!
//! A [`Slot`] (or a [`LocalSlot`] for one thread) holds at most one entry.

mod entries;
mod local;
mod registry;
mod slot;

pub use local::LocalRegistry;
pub use registry::Registry;
pub use slot::{LocalSlot, Slot};

#[cfg(test)]
mod registry_tests;
#[cfg(test)]
mod slot_tests;
