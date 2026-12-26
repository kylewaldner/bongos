use bongos_forge::CacheEntry;
use bongos_project_profile_model::format::CacheBudget;

use crate::cache_key;
use crate::plan::{KeyedCache, PlanCache};
use crate::prune::*;

/// The base day of every fake entry; tests only ever compare offsets from it.
const BASE_DAY: &str = "2026-01-01";

/// `created_at` text `hour` hours after the base day's midnight.
fn at(hour: u32) -> String {
    format!("{BASE_DAY}T{hour:02}:00:00Z")
}

fn hash(n: u64) -> String {
    format!("{n:032x}")
}

fn entry(id: u64, key: &str, hour: u32) -> CacheEntry {
    CacheEntry {
        id,
        key: key.to_string(),
        git_ref: "refs/heads/main".to_string(),
        size_in_bytes: 1000,
        created_at: at(hour),
        last_accessed_at: at(hour),
    }
}

fn keyed_key(profile: &str, cache: &str, n: u64) -> String {
    format!("{}{}", cache_key::namespace(profile, cache), hash(n))
}

fn declared(profile: &str, name: &str, keyed: bool, keep: Option<u32>) -> PlanCache {
    PlanCache {
        profile: profile.to_string(),
        name: name.to_string(),
        paths: vec!["target".to_string()],
        key_files: Vec::new(),
        key_env: Vec::new(),
        kinds: Vec::new(),
        saved_by: Vec::new(),
        keyed: keyed.then(|| KeyedCache {
            namespace: cache_key::namespace(profile, name),
            key_files: vec!["Cargo.lock".to_string()],
            key_files_in: Vec::new(),
            restore: vec![cache_key::namespace(profile, name)],
            writer: None,
            keep,
            budget: CacheBudget::First,
            key_toolchain: Vec::new(),
            max_bytes: None,
        }),
    }
}

fn five(profile: &str, cache: &str) -> Vec<CacheEntry> {
    (1..=5)
        .map(|n| entry(n, &keyed_key(profile, cache, n), n as u32))
        .collect()
}

#[test]
fn prune_keep_three_deletes_the_two_oldest_of_five() {
    let entries = five("ci", "cargo");
    let plan = plan(&entries, &[declared("ci", "cargo", true, Some(3))], &[]);
    assert_eq!(plan, vec![1, 2]);
}

#[test]
fn prune_keep_defaults_to_three() {
    let entries = five("ci", "cargo");
    let plan = plan(&entries, &[declared("ci", "cargo", true, None)], &[]);
    assert_eq!(plan, vec![1, 2]);
}

#[test]
fn prune_keep_zero_deletes_every_unprotected_entry() {
    let entries = five("ci", "cargo");
    let protect = vec![keyed_key("ci", "cargo", 4)];
    let plan = plan(
        &entries,
        &[declared("ci", "cargo", true, Some(0))],
        &protect,
    );
    assert_eq!(plan, vec![1, 2, 3, 5]);
}

#[test]
fn prune_never_plans_undeclared_unkeyed_or_foreign_entries() {
    let mut entries = Vec::new();
    // A keyed cache the plan does not declare.
    entries.extend((10..15).map(|n| entry(n, &keyed_key("ci", "npm", n), 1)));
    // A declared cache that is not keyed.
    entries.extend((20..25).map(|n| entry(n, &keyed_key("ci", "plain", n), 1)));
    // Older dash-joined keys, foreign keys and the repository's own caches.
    entries.extend((30..35).map(|n| entry(n, &format!("bongos-ci-cargo-{}", hash(n)), 1)));
    entries.extend((40..45).map(|n| entry(n, &format!("node-cache-{n}"), 1)));
    entries.extend((50..55).map(|n| entry(n, &format!("bongos.ci.cargo.{n}"), 1)));
    let declared = [
        declared("ci", "cargo", true, Some(1)),
        declared("ci", "plain", false, Some(1)),
    ];
    assert_eq!(plan(&entries, &declared, &[]), Vec::<CacheEntryId>::new());
}

#[test]
fn prune_keeps_the_current_key_even_when_old() {
    let entries = five("ci", "cargo");
    let protect = vec![keyed_key("ci", "cargo", 1)];
    let plan = plan(
        &entries,
        &[declared("ci", "cargo", true, Some(3))],
        &protect,
    );
    assert_eq!(plan, vec![2]);
}

#[test]
fn prune_ties_are_broken_by_the_larger_id_counting_as_newer() {
    let entries: Vec<CacheEntry> = [7, 3, 9, 5]
        .into_iter()
        .map(|id| entry(id, &keyed_key("ci", "cargo", id), 4))
        .collect();
    let plan = plan(&entries, &[declared("ci", "cargo", true, Some(2))], &[]);
    assert_eq!(plan, vec![3, 5]);
}

#[test]
fn prune_plans_each_declared_cache_on_its_own_sorted_by_id() {
    let mut entries = five("ci", "cargo");
    entries.extend((6..=8).map(|n| entry(n, &keyed_key("release", "cargo", n), 0)));
    let declared = [
        declared("release", "cargo", true, Some(1)),
        declared("ci", "cargo", true, Some(4)),
    ];
    assert_eq!(plan(&entries, &declared, &[]), vec![1, 6, 7]);
}

#[test]
fn prune_an_empty_list_plans_nothing() {
    let plan = plan(&[], &[declared("ci", "cargo", true, None)], &[]);
    assert!(plan.is_empty());
}
