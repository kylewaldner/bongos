//! The failing tests of a run, read from the outputs of its checks nodes.

use std::collections::BTreeMap;

use crate::record::{NodeKey, RunState};

/// The failing tests a run's checks nodes reported: the `failing_tests` lines of every key whose
/// last try gave the verdict `fail`, in log order and without duplicates, then one line `and N
/// more` when those tries left tests out (`failing_tests_more`, summed). Only the last try of a
/// key counts (the highest try number, the later in the log on a tie), so a failed try that a
/// retry passed shows nothing.
pub fn of(state: &RunState) -> Vec<String> {
    let mut last: BTreeMap<&NodeKey, usize> = BTreeMap::new();
    for (at, finished) in state.finished.iter().enumerate() {
        match last.get(&finished.key) {
            Some(&kept) if state.finished[kept].try_number > finished.try_number => {}
            _ => {
                last.insert(&finished.key, at);
            }
        }
    }
    let mut order: Vec<usize> = last.into_values().collect();
    order.sort_unstable();
    let mut lines: Vec<String> = Vec::new();
    let mut more: u64 = 0;
    for at in order {
        let Some(result) = state.finished[at].result.as_ref() else {
            continue;
        };
        if result.get("verdict").and_then(|verdict| verdict.as_str()) != Some("fail") {
            continue;
        }
        if let Some(tests) = result
            .get("failing_tests")
            .and_then(|tests| tests.as_array())
        {
            for line in tests.iter().filter_map(|line| line.as_str()) {
                if !lines.iter().any(|known| known == line) {
                    lines.push(line.to_string());
                }
            }
        }
        more += result
            .get("failing_tests_more")
            .and_then(|more| more.as_u64())
            .unwrap_or(0);
    }
    if more > 0 {
        lines.push(format!("and {more} more"));
    }
    lines
}
