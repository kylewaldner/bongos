//! `wait: explain`: the text and the JSON that say why one item waits. Pure: `now` is an
//! argument.
//!
//! An item is named by its [`ItemRef::key`] (`task:<id>`, `run:<id>`, `lane:<name>`, ...), by its
//! label (what the chain lines call it), or by its bare id when only one waiting item has it.

use bongos_wait_graph_model::{ChainEnd, GraphSnapshot, ItemRef};
use serde_json::{Value, json};

use crate::arrival_line;
use crate::writer::age;

/// What is said while the wait graph is off or has no sources.
pub const OFF_TEXT: &str = "The wait graph is off (wait_graph.enabled)";

/// The answer: the buffer's text and the structured form `bongos wait explain --json` prints.
#[derive(Clone, Debug, PartialEq)]
pub struct Explanation {
    pub text: String,
    pub json: Value,
}

/// The label of `item` in `snapshot`: its first chain link's, else its key.
fn label_of(snapshot: &GraphSnapshot, item: &ItemRef) -> String {
    snapshot
        .get(item)
        .and_then(|classified| classified.chain.links.first())
        .filter(|link| &link.item == item && !link.label.is_empty())
        .map_or_else(|| item.key(), |link| link.label.clone())
}

/// Every waiting item of `snapshot` as `(key, label)`, in snapshot order.
pub fn waiting_items(snapshot: &GraphSnapshot) -> Vec<(String, String)> {
    snapshot
        .items
        .iter()
        .map(|(item, _)| (item.key(), label_of(snapshot, item)))
        .collect()
}

/// The item of `snapshot` that `text` names: by key, by label, or by id after the key's prefix.
pub fn find_item(snapshot: &GraphSnapshot, text: &str) -> Option<ItemRef> {
    let text = text.trim();
    let by = |matches: &dyn Fn(&ItemRef) -> bool| {
        let mut found = snapshot
            .items
            .iter()
            .map(|(item, _)| item)
            .filter(|item| matches(item));
        match (found.next(), found.next()) {
            (Some(only), None) => Some(only.clone()),
            _ => None,
        }
    };
    by(&|item| item.key() == text)
        .or_else(|| by(&|item| label_of(snapshot, item) == text))
        .or_else(|| by(&|item| item.key().split_once(':').is_some_and(|(_, id)| id == text)))
}

/// Why `item` waits, from `snapshot` (`None` when the wait graph is off), as of `now`.
pub fn explain(snapshot: Option<&GraphSnapshot>, item: &str, now: i64) -> Explanation {
    let Some(snapshot) = snapshot else {
        return Explanation {
            text: OFF_TEXT.to_string(),
            json: json!({ "item": item, "waiting": false, "off": true }),
        };
    };
    let age_ms = (now - snapshot.at).max(0);
    let found = find_item(snapshot, item)
        .and_then(|found| snapshot.get(&found).map(|classified| (found, classified)));
    let Some((found, classified)) = found else {
        return Explanation {
            text: format!("{item} is not waiting"),
            json: json!({ "item": item, "waiting": false, "off": false, "age_ms": age_ms }),
        };
    };
    let label = label_of(snapshot, &found);
    let chain = &classified.chain;
    let mut text = format!(
        "{label}\n\nArrival: {}\nSnapshot: as of {} ago\n\nChain:\n",
        arrival_line(&classified.arrival, snapshot, now),
        age(age_ms),
    );
    for (at, line) in chain.lines().iter().enumerate() {
        text.push_str(&format!("  {}. {line}\n", at + 1));
    }
    text.push_str(&format!("Ends at: {}\n", end_text(&chain.end)));
    let cycle = snapshot.cycles.iter().find(|cycle| {
        cycle
            .key
            .split('>')
            .any(|member| member == found.key().as_str())
    });
    let breakers: Vec<&String> = cycle
        .map(|cycle| cycle.breakers.iter().collect())
        .unwrap_or_default();
    if cycle.is_some() {
        text.push_str("\nWays to break the cycle:\n");
        if breakers.is_empty() {
            text.push_str("  none offered\n");
        }
        for breaker in &breakers {
            text.push_str(&format!("  - {breaker}\n"));
        }
    }
    let links: Vec<Value> = chain
        .links
        .iter()
        .map(|link| {
            json!({
                "item": link.item.key(),
                "label": link.label,
                "kind": link.kind,
                "why": link.why,
            })
        })
        .collect();
    let json = json!({
        "item": found.key(),
        "label": label,
        "waiting": true,
        "off": false,
        "arrival": classified.arrival,
        "since": classified.since,
        "chain": links,
        "more": chain.more,
        "end": chain.end,
        "end_text": end_text(&chain.end),
        "cycle_breakers": breakers,
        "age_ms": age_ms,
        "partial": !snapshot.partial.is_empty(),
    });
    Explanation { text, json }
}

fn end_text(end: &ChainEnd) -> String {
    match end {
        ChainEnd::Running => "running work".to_string(),
        ChainEnd::Timer => "a timer".to_string(),
        ChainEnd::Person => "a person".to_string(),
        ChainEnd::Cycle { back_to } => format!("a cycle back to {}", back_to.key()),
        ChainEnd::Never => "something that cannot arrive".to_string(),
        ChainEnd::OtherProject => "another project".to_string(),
        ChainEnd::Nothing => "nothing recorded".to_string(),
    }
}

#[cfg(test)]
#[path = "explain_tests.rs"]
mod tests;
