//! A small least-recently-used cache of suggestion replies.

use crate::types::SuggestReply;

/// The most replies the cache keeps.
pub const CACHE_CAPACITY: usize = 64;

/// What a cached reply was computed for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CacheKey {
    /// Hash of the diagram outline text, from [`hash_outline`].
    pub outline_hash: u64,
    /// Id of the selected box, if any.
    pub selection: Option<String>,
}

/// Hashes outline text with FNV-1a, so the same text always gives the same hash.
pub fn hash_outline(outline: &str) -> u64 {
    const OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const PRIME: u64 = 0x0000_0100_0000_01b3;
    outline.bytes().fold(OFFSET, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(PRIME)
    })
}

/// A least-recently-used cache holding at most [`CACHE_CAPACITY`] replies.
#[derive(Debug, Default)]
pub struct SuggestCache {
    /// Entries from least to most recently used.
    entries: Vec<(CacheKey, SuggestReply)>,
}

impl SuggestCache {
    /// Creates an empty cache.
    pub fn new() -> Self {
        Self::default()
    }

    /// Looks up a reply and marks it as the most recently used.
    pub fn get(&mut self, key: &CacheKey) -> Option<&SuggestReply> {
        let index = self.entries.iter().position(|(k, _)| k == key)?;
        let entry = self.entries.remove(index);
        self.entries.push(entry);
        self.entries.last().map(|(_, reply)| reply)
    }

    /// Stores a reply as the most recently used, replacing an entry with the same key and
    /// dropping the least recently used entries beyond [`CACHE_CAPACITY`].
    pub fn insert(&mut self, key: CacheKey, reply: SuggestReply) {
        self.entries.retain(|(k, _)| k != &key);
        self.entries.push((key, reply));
        if self.entries.len() > CACHE_CAPACITY {
            let excess = self.entries.len() - CACHE_CAPACITY;
            self.entries.drain(..excess);
        }
    }

    /// The number of cached replies.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the cache holds no replies.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Drops every cached reply.
    pub fn clear(&mut self) {
        self.entries.clear();
    }
}

#[cfg(test)]
#[path = "cache_tests.rs"]
mod tests;
