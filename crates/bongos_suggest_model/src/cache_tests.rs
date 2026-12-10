use super::*;
use crate::types::{Proposal, SuggestOp};

fn key(hash: u64, selection: Option<&str>) -> CacheKey {
    CacheKey {
        outline_hash: hash,
        selection: selection.map(str::to_string),
    }
}

fn reply(title: &str) -> SuggestReply {
    SuggestReply {
        proposals: vec![Proposal {
            op: SuggestOp::AddBox {
                anchor: "a".into(),
                title: title.into(),
                kind: None,
                edge_label: None,
                binding: None,
            },
            why: None,
        }],
    }
}

#[test]
fn hash_is_stable_and_distinguishes_text() {
    assert_eq!(hash_outline("a -> b"), hash_outline("a -> b"));
    assert_ne!(hash_outline("a -> b"), hash_outline("a -> c"));
    assert_eq!(hash_outline(""), 0xcbf2_9ce4_8422_2325);
}

#[test]
fn same_key_hits_and_changed_key_misses() {
    let mut cache = SuggestCache::new();
    cache.insert(key(1, Some("a")), reply("x"));
    assert_eq!(cache.get(&key(1, Some("a"))), Some(&reply("x")));
    assert!(cache.get(&key(2, Some("a"))).is_none());
    assert!(cache.get(&key(1, Some("b"))).is_none());
    assert!(cache.get(&key(1, None)).is_none());
}

#[test]
fn insert_over_capacity_evicts_oldest() {
    let mut cache = SuggestCache::new();
    for i in 0..70u64 {
        cache.insert(key(i, None), reply("x"));
    }
    assert_eq!(cache.len(), CACHE_CAPACITY);
    for i in 0..6u64 {
        assert!(cache.get(&key(i, None)).is_none());
    }
    for i in 6..70u64 {
        assert!(cache.get(&key(i, None)).is_some());
    }
}

#[test]
fn get_refreshes_recency() {
    let mut cache = SuggestCache::new();
    for i in 0..64u64 {
        cache.insert(key(i, None), reply("x"));
    }
    assert!(cache.get(&key(0, None)).is_some());
    cache.insert(key(100, None), reply("y"));
    assert!(cache.get(&key(0, None)).is_some());
    assert!(cache.get(&key(1, None)).is_none());
    assert_eq!(cache.len(), CACHE_CAPACITY);
}

#[test]
fn reinsert_replaces_without_growing_and_clear_empties() {
    let mut cache = SuggestCache::new();
    cache.insert(key(1, None), reply("x"));
    cache.insert(key(1, None), reply("y"));
    assert_eq!(cache.len(), 1);
    assert_eq!(cache.get(&key(1, None)), Some(&reply("y")));
    cache.clear();
    assert!(cache.is_empty());
}
