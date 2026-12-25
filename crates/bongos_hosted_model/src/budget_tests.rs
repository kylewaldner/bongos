use bongos_forge::{CacheEntry, CacheUsage};
use bongos_project_profile_model::format::CacheBudget;

use crate::cache_budget::*;

const QUOTA: u64 = 1000;

/// The base day of every fake entry; tests only ever compare offsets from it.
const BASE_DAY: &str = "2026-01-01";

fn at(hour: u32) -> String {
    format!("{BASE_DAY}T{hour:02}:00:00Z")
}

fn used(bytes: u64) -> Option<CacheUsage> {
    Some(CacheUsage {
        active_caches_count: 1,
        active_caches_size_in_bytes: bytes,
    })
}

fn first() -> BudgetCache {
    BudgetCache {
        budget: CacheBudget::First,
        newest_size: Some(500),
    }
}

fn last(newest_size: Option<u64>) -> BudgetCache {
    BudgetCache {
        budget: CacheBudget::Last,
        newest_size,
    }
}

fn entry(id: u64, hour: u32, size_in_bytes: u64) -> CacheEntry {
    CacheEntry {
        id,
        key: format!("bongos.ci.cargo.{id:032x}"),
        git_ref: "refs/heads/main".to_string(),
        size_in_bytes,
        created_at: at(hour),
        last_accessed_at: at(hour),
    }
}

#[test]
fn budget_first_caches_always_save() {
    for usage in [used(0), used(950), used(5000), None] {
        assert_eq!(decide(usage, QUOTA, &[first(), first()]), vec![true, true]);
    }
}

#[test]
fn budget_a_last_cache_is_skipped_at_95_percent_and_saved_at_50() {
    let caches = [first(), last(Some(10))];
    assert_eq!(decide(used(950), QUOTA, &caches), vec![true, false]);
    assert_eq!(decide(used(500), QUOTA, &caches), vec![true, true]);
}

#[test]
fn budget_a_last_cache_with_no_entry_saves_at_40_percent_and_is_skipped_at_60() {
    let caches = [last(None)];
    assert_eq!(decide(used(400), QUOTA, &caches), vec![true]);
    assert_eq!(decide(used(600), QUOTA, &caches), vec![false]);
    // Exactly half is not under half.
    assert_eq!(decide(used(500), QUOTA, &caches), vec![false]);
}

#[test]
fn budget_unknown_usage_saves_first_caches_only() {
    let caches = [last(Some(1)), first(), last(None)];
    assert_eq!(decide(None, QUOTA, &caches), vec![false, true, false]);
}

#[test]
fn budget_the_90_percent_boundary_is_strict() {
    // 850 + 50 is exactly 90% of the quota: not under it.
    assert_eq!(decide(used(850), QUOTA, &[last(Some(50))]), vec![false]);
    assert_eq!(decide(used(850), QUOTA, &[last(Some(49))]), vec![true]);
}

#[test]
fn budget_huge_numbers_do_not_overflow() {
    assert_eq!(
        decide(used(u64::MAX), u64::MAX, &[last(Some(u64::MAX))]),
        vec![false]
    );
}

#[test]
fn budget_quota_counts_a_gb_as_a_gib() {
    assert_eq!(quota_bytes(10), 10 * 1024 * 1024 * 1024);
    assert_eq!(quota_bytes(0), 0);
}

#[test]
fn budget_newest_size_takes_the_newest_entry_ties_by_larger_id() {
    assert_eq!(newest_size(&[]), None);
    let entries = [entry(1, 3, 100), entry(2, 5, 200), entry(3, 4, 300)];
    assert_eq!(newest_size(&entries), Some(200));
    let tied = [entry(9, 5, 900), entry(4, 5, 400)];
    assert_eq!(newest_size(&tied), Some(900));
}

fn evictable(id: u64, key: &str, created_at: &str, bytes: u64) -> EvictEntry {
    EvictEntry {
        id,
        key: key.to_string(),
        created_at: created_at.to_string(),
        bytes,
        declared: true,
    }
}

#[test]
fn the_default_cap_is_half_the_quota_and_a_larger_max_is_clamped() {
    let half = quota_bytes(10) / 2;
    assert_eq!(cap_bytes(None, 10), half);
    assert_eq!(cap_bytes(Some(1000), 10), 1000);
    assert_eq!(cap_bytes(Some(half + 1), 10), half);
    assert_eq!(cap_bytes(Some(u64::MAX), 10), half);
}

#[test]
fn eviction_deletes_oldest_first_by_time_text_then_id_until_under_ninety_percent() {
    let entries = [
        evictable(5, "c", &at(3), 100),
        evictable(9, "b", &at(1), 100),
        evictable(2, "a", &at(1), 100),
        evictable(7, "d", &at(2), 100),
    ];
    // 1000 quota: 950 needs to drop below 900, so one entry; 950 + 200 needs three.
    assert_eq!(evict(&entries, 950, QUOTA, 0, &[]), vec![2]);
    assert_eq!(evict(&entries, 950, QUOTA, 200, &[]), vec![2, 9, 7]);
    // Exactly 90% is not under 90%.
    assert_eq!(evict(&entries, 900, QUOTA, 0, &[]), vec![2]);
    assert!(evict(&entries, 899, QUOTA, 0, &[]).is_empty());
}

#[test]
fn eviction_never_takes_a_protected_key() {
    let entries = [
        evictable(1, "keep", &at(1), 500),
        evictable(2, "other", &at(2), 500),
    ];
    let protect = ["keep".to_string()];
    assert_eq!(evict(&entries, 1000, QUOTA, 0, &protect), vec![2]);
    let both = ["keep".to_string(), "other".to_string()];
    assert!(evict(&entries, 1000, QUOTA, 0, &both).is_empty());
}

#[test]
fn eviction_never_takes_undeclared_caches_or_times_that_are_not_fixed_width_utc() {
    let mut undeclared = evictable(1, "x", &at(1), 500);
    undeclared.declared = false;
    let entries = [
        undeclared,
        evictable(2, "y", "2026-01-01T01:00:00+00:00", 500),
        evictable(3, "z", "2026-01-01T01:00:00", 500),
        evictable(4, "w", "2026-1-1T01:00:00Z", 500),
        evictable(5, "v", &at(5), 500),
    ];
    assert_eq!(evict(&entries, 1000, QUOTA, 0, &[]), vec![5]);
}

#[test]
fn no_entries_evicts_nothing() {
    assert!(evict(&[], 5000, QUOTA, 100, &[]).is_empty());
}
