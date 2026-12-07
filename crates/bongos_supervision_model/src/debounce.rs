//! Debounce: a condition must hold across two sightings at least `debounce` apart.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::snapshot::Timestamp;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seen {
    pub first: Timestamp,
    pub fired: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Observation {
    Fire,
    Hold,
}

pub type DebounceState = BTreeMap<String, Seen>;

/// Records a sighting of `key`. The first sighting holds; a later one at least `debounce_ms`
/// after the first fires once; after that the key stays tracked and holds until cleared.
pub fn observe(
    state: &mut DebounceState,
    key: &str,
    now: Timestamp,
    debounce_ms: i64,
) -> Observation {
    match state.get_mut(key) {
        None => {
            state.insert(
                key.to_string(),
                Seen {
                    first: now,
                    fired: false,
                },
            );
            Observation::Hold
        }
        Some(seen) if !seen.fired && now - seen.first >= debounce_ms => {
            seen.fired = true;
            Observation::Fire
        }
        Some(_) => Observation::Hold,
    }
}

/// Forgets `key`, because its condition stopped holding.
pub fn clear(state: &mut DebounceState, key: &str) {
    state.remove(key);
}

/// Forgets every key starting with `prefix` that is not in `seen`.
pub fn sweep(state: &mut DebounceState, prefix: &str, seen: &[String]) {
    state.retain(|key, _| !key.starts_with(prefix) || seen.contains(key));
}
