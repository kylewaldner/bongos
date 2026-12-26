//! Which keyed caches a run saves, as a pure function of the repository's cache usage (D9).
//!
//! Every cache takes one of two budgets ([`CacheBudget`]):
//!
//! - A `first` cache always saves, even when the usage is unknown.
//! - A `last` cache saves only while there is room for it: when the usage plus the size of its
//!   newest saved entry stays strictly under 90% of the quota. A `last` cache with no saved entry
//!   has no size to judge by, so it saves only when the usage is strictly under half the quota.
//! - When the usage is unknown (the provider did not answer), `last` caches do not save.
//!
//! Each `last` cache is judged against the measured usage alone; the saves of the same run are
//! not added to it. The arithmetic is in whole numbers, without floats. [`quota_bytes`] turns the
//! `[cache] quota_gb` setting into bytes.

use bongos_forge::{CacheEntry, CacheUsage};
use bongos_project_profile_model::format::CacheBudget;

use crate::prune::newest_first;

/// Bytes in one GB of `quota_gb`: a GiB, 1024^3.
pub const BYTES_PER_GB: u64 = 1024 * 1024 * 1024;

/// One cache a run may save.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BudgetCache {
    /// The budget the cache takes.
    pub budget: CacheBudget,
    /// The size in bytes of the cache's newest saved entry, if it has one.
    pub newest_size: Option<u64>,
}

/// The quota in bytes of `quota_gb`, counting a GB as [`BYTES_PER_GB`].
pub fn quota_bytes(quota_gb: u32) -> u64 {
    u64::from(quota_gb) * BYTES_PER_GB
}

/// The size of the newest of `entries` (later `created_at` first, then the larger id), or `None`
/// when there are none. The caller passes the entries of one cache.
pub fn newest_size(entries: &[CacheEntry]) -> Option<u64> {
    let mut entries: Vec<&CacheEntry> = entries.iter().collect();
    newest_first(&mut entries);
    entries.first().map(|entry| entry.size_in_bytes)
}

/// Whether each cache saves: index `i` is the answer for `caches[i]`. See the module docs.
pub fn decide(usage: Option<CacheUsage>, quota_bytes: u64, caches: &[BudgetCache]) -> Vec<bool> {
    let quota = u128::from(quota_bytes);
    caches
        .iter()
        .map(|cache| match cache.budget {
            CacheBudget::First => true,
            CacheBudget::Last => {
                let Some(usage) = usage else {
                    return false;
                };
                let used = u128::from(usage.active_caches_size_in_bytes);
                match cache.newest_size {
                    Some(size) => (used + u128::from(size)) * 10 < quota * 9,
                    None => used * 2 < quota,
                }
            }
        })
        .collect()
}

/// One saved cache entry the evictor may judge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvictEntry {
    pub id: u64,
    /// The entry's cache key.
    pub key: String,
    /// The provider's timestamp text, for example `2026-12-17T10:00:00Z`.
    pub created_at: String,
    pub bytes: u64,
    /// Whether the entry belongs to a cache the profile declares; only those may be evicted.
    pub declared: bool,
}

/// The most bytes one cache may take: `max_bytes` when set, held to half the quota; half the
/// quota when absent.
pub fn cap_bytes(max_bytes: Option<u64>, quota_gb: u32) -> u64 {
    let half = quota_bytes(quota_gb) / 2;
    max_bytes.map_or(half, |max| max.min(half))
}

/// Whether `text` is fixed-width UTC text such as `2026-12-17T10:00:00Z`, so that text order is
/// time order.
fn is_utc_text(text: &str) -> bool {
    text.len() == 20
        && text.bytes().enumerate().all(|(at, byte)| match at {
            4 | 7 => byte == b'-',
            10 => byte == b'T',
            13 | 16 => byte == b':',
            19 => byte == b'Z',
            _ => byte.is_ascii_digit(),
        })
}

/// The ids to delete so that `used + incoming` falls strictly under 90% of `quota` (all in
/// bytes): declared entries with fixed-width UTC times, oldest first (by `created_at` text, then
/// the smaller id), never one whose key is in `protect`. Deletes nothing when the usage already
/// fits; may free less than needed when too few entries qualify. Whole numbers only.
pub fn evict(
    entries: &[EvictEntry],
    used: u64,
    quota: u64,
    incoming: u64,
    protect: &[String],
) -> Vec<u64> {
    let limit = u128::from(quota) * 9;
    let mut total = u128::from(used) + u128::from(incoming);
    let mut candidates: Vec<&EvictEntry> = entries
        .iter()
        .filter(|entry| {
            entry.declared && is_utc_text(&entry.created_at) && !protect.contains(&entry.key)
        })
        .collect();
    candidates.sort_by(|a, b| (&a.created_at, a.id).cmp(&(&b.created_at, b.id)));
    let mut doomed = Vec::new();
    for entry in candidates {
        if total * 10 < limit {
            break;
        }
        total = total.saturating_sub(u128::from(entry.bytes));
        doomed.push(entry.id);
    }
    doomed
}
