//! The scrub of a queue item's text: what a hosted job removes from an item before it is written,
//! so a secret never reaches the queue store. [`ItemScrub`] is the seam (the lanes crate sets it
//! from the job's secrets; the pools crate carries it to whatever builds a store), and
//! [`scrub_item_parts`] applies it to every text of an item: each field value, each area, each
//! path and the scope note.
//!
//! A scrub is never a process global: it travels with what builds a store. With none set (the
//! desktop) nothing changes.

use std::collections::BTreeMap;

use crate::scope::ScopeSource;

/// Scrubs the text of a queue item. Idempotent: the text a scrub gives back scrubs to itself
/// (`<secret>` stays `<secret>`).
pub trait ItemScrub: Send + Sync {
    fn text(&self, s: &str) -> String;
}

impl ItemScrub for bongos_redact::Redactor {
    fn text(&self, s: &str) -> String {
        self.redact_str(s).into_owned()
    }
}

/// The texts of an item a push gives it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ItemParts {
    pub fields: BTreeMap<String, String>,
    pub areas: Vec<String>,
    pub paths: Vec<String>,
    pub scope: Option<ScopeSource>,
}

/// `parts` with every field value, area, path and the text of the scope note scrubbed. Field
/// names stay (they are the queue's declaration). Two areas or paths that scrub alike keep one
/// entry, in the order of the first.
pub fn scrub_item_parts(scrub: &dyn ItemScrub, parts: ItemParts) -> ItemParts {
    let ItemParts {
        fields,
        areas,
        paths,
        scope,
    } = parts;
    ItemParts {
        fields: fields
            .into_iter()
            .map(|(name, value)| (name, scrub.text(&value)))
            .collect(),
        areas: scrub_list(scrub, areas),
        paths: scrub_list(scrub, paths),
        scope: scope.map(|scope| scrub_scope(scrub, scope)),
    }
}

fn scrub_list(scrub: &dyn ItemScrub, list: Vec<String>) -> Vec<String> {
    let mut scrubbed: Vec<String> = Vec::with_capacity(list.len());
    for entry in list {
        let entry = scrub.text(&entry);
        if !scrubbed.contains(&entry) {
            scrubbed.push(entry);
        }
    }
    scrubbed
}

fn scrub_scope(scrub: &dyn ItemScrub, scope: ScopeSource) -> ScopeSource {
    match scope {
        ScopeSource::Given => ScopeSource::Given,
        ScopeSource::Derived {
            task,
            areas_from,
            paths_from,
        } => ScopeSource::Derived {
            task: task.map(|text| scrub.text(&text)),
            areas_from: areas_from.map(|text| scrub.text(&text)),
            paths_from: paths_from.map(|text| scrub.text(&text)),
        },
        ScopeSource::Unknown { why } => ScopeSource::Unknown {
            why: scrub.text(&why),
        },
    }
}
