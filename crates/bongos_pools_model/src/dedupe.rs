//! Dedupe: which live item a push folds into, and how the push's stop is added to that item.
//! Pure functions; the caller passes the stamp, so nothing here reads a clock.

use std::collections::BTreeMap;

use crate::decl::QueueDecl;
use crate::links::is_live;
use crate::queue::{Healing, Item, Link, StopEntry};

/// The stops a folded item keeps when the caller names no other bound: the newest this many.
/// The same as the default of the hosted setting `self_healing.stops_kept`.
pub const STOPS_KEPT: usize = 20;

/// The live item (open, claimed or exhausted) whose dedupe field holds the push's value, or `None`
/// when the queue declares no dedupe or the push lacks the field. The oldest such item wins.
pub fn target<'a>(
    items: &'a [Item],
    decl: &QueueDecl,
    fields: &BTreeMap<String, String>,
) -> Option<&'a Item> {
    let name = decl.dedupe.as_ref()?;
    let value = fields.get(name)?;
    items
        .iter()
        .filter(|item| item.queue == decl.name && is_live(item))
        .filter(|item| item.fields.get(name) == Some(value))
        .min_by_key(|item| item.seq)
}

/// Folds a push into `item`: adds a stop built from the push's `run`, `task` and `evidence`
/// fields at `stamp`, counts it, merges the push's links without duplicates and keeps only the
/// newest `kept` stops.
pub fn fold(
    item: &mut Item,
    fields: &BTreeMap<String, String>,
    links: (&[Link], &[Link]),
    stamp: &str,
    kept: usize,
) {
    let text = |key: &str| fields.get(key).cloned().unwrap_or_default();
    let healing = item.healing.get_or_insert_with(Healing::default);
    healing.stops.push(StopEntry {
        run: text("run"),
        task: text("task"),
        at: stamp.to_string(),
        evidence: fields.get("evidence").cloned(),
    });
    healing.count += 1;
    let extra = healing.stops.len().saturating_sub(kept);
    healing.stops.drain(..extra);
    merge(&mut item.before, links.0);
    merge(&mut item.after, links.1);
}

fn merge(have: &mut Vec<Link>, new: &[Link]) {
    for link in new {
        if !have
            .iter()
            .any(|known| known.kind == link.kind && known.id == link.id)
        {
            have.push(link.clone());
        }
    }
}
