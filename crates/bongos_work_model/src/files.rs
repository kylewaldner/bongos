use std::hash::{DefaultHasher, Hasher};

pub use bongos_core::fs::{write_atomic, write_atomic_checked};

/// A hash of a file's bytes, to tell whether a file changed since it was read. Stable within one
/// process, which is all the store needs; never written to disk.
pub fn content_hash(bytes: &[u8]) -> u64 {
    let mut hasher = DefaultHasher::new();
    hasher.write(bytes);
    hasher.finish()
}
