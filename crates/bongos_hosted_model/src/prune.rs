//! Which saved versions of the keyed caches to delete, as a pure function of the provider's cache
//! list.
//!
//! [`plan`] only ever names entries whose key [`cache_key::parse`] reads back into a profile and
//! cache that the hosted plan declares as keyed (see [`KeyedCache`]). Every other entry is left
//! alone: plain caches, older `bongos-` keys, foreign keys and the repository's own caches.
//!
//! Within one keyed cache the entries are ordered newest first by `created_at` (the provider's
//! ISO-8601 UTC text, compared as text), and on equal `created_at` the larger id counts as newer.
//! The newest `keep` entries stay (3 when the cache does not say, 0 keeps none) and the rest are
//! deleted, except an entry whose key is one of the current keys (`protect`), which is never
//! deleted. A protected entry within the newest `keep` takes one of those slots; one beyond them
//! is simply spared.

use std::collections::BTreeSet;

use bongos_forge::CacheEntry;

use crate::cache_key;
use crate::plan::{KeyedCache, PlanCache};

/// The provider's id of a cache entry.
pub type CacheEntryId = u64;

/// How many saved versions a keyed cache keeps when it does not declare `keep`.
pub const DEFAULT_KEEP: u32 = 3;

/// The versions a keyed cache keeps: its `keep`, else [`DEFAULT_KEEP`].
pub fn keep(keyed: &KeyedCache) -> u32 {
    keyed.keep.unwrap_or(DEFAULT_KEEP)
}

/// Orders entries newest first: later `created_at` text first, then larger id first.
pub fn newest_first(entries: &mut [&CacheEntry]) {
    entries.sort_by(|a, b| {
        b.created_at
            .cmp(&a.created_at)
            .then_with(|| b.id.cmp(&a.id))
    });
}

/// The ids of the entries to delete, in ascending order. See the module docs for the rules.
pub fn plan(
    entries: &[CacheEntry],
    declared: &[PlanCache],
    protect: &[String],
) -> Vec<CacheEntryId> {
    let protect: BTreeSet<&str> = protect.iter().map(String::as_str).collect();
    let mut out = Vec::new();
    for cache in declared {
        let Some(keyed) = &cache.keyed else {
            continue;
        };
        let mut own: Vec<&CacheEntry> = entries
            .iter()
            .filter(|entry| {
                cache_key::parse(&entry.key).is_some_and(|(profile, name, _)| {
                    profile == cache.profile
                        && name == cache.name
                        && cache_key::namespace(profile, name) == keyed.namespace
                })
            })
            .collect();
        newest_first(&mut own);
        let kept = usize::try_from(keep(keyed)).unwrap_or(usize::MAX);
        out.extend(
            own.iter()
                .skip(kept)
                .filter(|entry| !protect.contains(entry.key.as_str()))
                .map(|entry| entry.id),
        );
    }
    out.sort_unstable();
    out.dedup();
    out
}
