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
