//! The shared redaction cases and properties run against the hosted scrub, and against a queue
//! item's scrub as the lanes compose it (`Scrub::secrets` behind `scrub_item_parts`).

use std::collections::BTreeMap;

use bongos_pools_model::item_scrub::{ItemParts, ItemScrub, scrub_item_parts};
use bongos_pools_model::scope::ScopeSource;
use bongos_redact::SecretValue;
use bongos_redact::cases::{Case, Kind};
use bongos_redact::check::{check_values, run_table};

use crate::scrub::Scrub;

fn scrub_of<S: AsRef<str>>(values: &[S]) -> Scrub {
    Scrub::new(values.iter().map(AsRef::as_ref), Vec::<String>::new(), None)
}

fn exposed(values: &[SecretValue]) -> Vec<&str> {
    values.iter().map(SecretValue::expose).collect()
}

#[test]
fn the_hosted_scrub_passes_every_values_case() {
    run_table(Kind::Values, |case| scrub_of(case.values).text(case.text));
    run_table(Kind::Values, |case| {
        scrub_of(case.values).secrets(case.text)
    });
    check_values(|values, text| scrub_of(&exposed(values)).text(text));
    check_values(|values, text| scrub_of(&exposed(values)).secrets(text));
}

/// The lanes' scrub of a queue item: secrets only, repository names kept.
struct SecretsItemScrub(Scrub);

impl ItemScrub for SecretsItemScrub {
    fn text(&self, s: &str) -> String {
        self.0.secrets(s)
    }
}

/// Every text of an item holds `text`; its scrub with `values`, each text in turn.
fn item_texts(values: &[&str], text: &str) -> Vec<String> {
    let scrub = SecretsItemScrub(scrub_of(values));
    let parts = |scope| ItemParts {
        fields: BTreeMap::from([("field".to_string(), text.to_string())]),
        areas: vec![text.to_string()],
        paths: vec![text.to_string()],
        scope: Some(scope),
    };
    let unknown = scrub_item_parts(
        &scrub,
        parts(ScopeSource::Unknown {
            why: text.to_string(),
        }),
    );
    let derived = scrub_item_parts(
        &scrub,
        parts(ScopeSource::Derived {
            task: Some(text.to_string()),
            areas_from: Some(text.to_string()),
            paths_from: Some(text.to_string()),
        }),
    );
    let mut texts: Vec<String> = unknown.fields.into_values().collect();
    texts.extend(unknown.areas);
    texts.extend(unknown.paths);
    if let Some(ScopeSource::Unknown { why }) = unknown.scope {
        texts.push(why);
    }
    if let Some(ScopeSource::Derived {
        task,
        areas_from,
        paths_from,
    }) = derived.scope
    {
        texts.extend([task, areas_from, paths_from].into_iter().flatten());
    }
    assert_eq!(texts.len(), 7, "every text of the item comes back");
    texts
}

#[test]
fn a_queue_items_scrub_passes_every_values_case() {
    for at in 0..7 {
        run_table(Kind::Values, |case: &Case| {
            item_texts(case.values, case.text).swap_remove(at)
        });
    }
    check_values(|values, text| item_texts(&exposed(values), text).join("\n"));
}
