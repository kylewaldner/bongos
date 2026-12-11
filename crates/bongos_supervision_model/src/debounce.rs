//! Debounce: a condition must hold across two sightings at least `debounce` apart.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::snapshot::Timestamp;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Seen {
    pub first: Timestamp,
    /// When the condition last fired, if it has.
    pub fired_at: Option<Timestamp>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Observation {
    Fire,
    Hold,
}

pub type DebounceState = BTreeMap<String, Seen>;

/// Records a sighting of `key`. The first sighting holds; a later one at least `debounce_ms`
/// after the first fires; while the condition keeps holding it fires again each time
/// `repeat_ms` has passed since it last fired, and holds in between until cleared.
pub fn observe(
    state: &mut DebounceState,
    key: &str,
    now: Timestamp,
    debounce_ms: i64,
    repeat_ms: i64,
) -> Observation {
    match state.get_mut(key) {
        None => {
            state.insert(
                key.to_string(),
                Seen {
                    first: now,
                    fired_at: None,
                },
            );
            Observation::Hold
        }
        Some(seen) => {
            let due = match seen.fired_at {
                None => now - seen.first >= debounce_ms,
                Some(last) => now - last >= repeat_ms,
            };
            if due {
                seen.fired_at = Some(now);
                Observation::Fire
            } else {
                Observation::Hold
            }
        }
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
