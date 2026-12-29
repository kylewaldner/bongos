use bongos_redact::cases::{CASES, Case, Kind};
use bongos_redact::{DEFAULT_MARKER, Redactor, SecretValue};

use crate::item_scrub::{ItemParts, scrub_item_parts};
use crate::scope::ScopeSource;

fn redactor(case: &Case) -> Redactor {
    Redactor::new(case.values.iter().map(|value| SecretValue::new(*value)))
}

fn values_cases() -> impl Iterator<Item = &'static Case> {
    CASES.iter().filter(|case| case.kind == Kind::Values)
}

/// The row's text in every place an item holds text.
fn parts_of(text: &str) -> ItemParts {
    let mut parts = ItemParts::default();
    parts.fields.insert("note".into(), text.into());
    parts.fields.insert("other".into(), format!("x {text}"));
    parts.areas = vec![text.into()];
    parts.paths = vec![format!("src/{text}")];
    parts.scope = Some(ScopeSource::Derived {
        task: Some(text.into()),
        areas_from: Some(text.into()),
        paths_from: Some(text.into()),
    });
    parts
}

fn unknown_scope(text: &str) -> ItemParts {
    ItemParts {
        scope: Some(ScopeSource::Unknown { why: text.into() }),
        ..ItemParts::default()
    }
}

fn texts(parts: &ItemParts) -> Vec<String> {
    let mut out: Vec<String> = parts.fields.values().cloned().collect();
    out.extend(parts.areas.iter().cloned());
    out.extend(parts.paths.iter().cloned());
    match &parts.scope {
        Some(ScopeSource::Derived {
            task,
            areas_from,
            paths_from,
        }) => out.extend(
            [task, areas_from, paths_from]
                .into_iter()
                .flatten()
                .cloned(),
        ),
        Some(ScopeSource::Unknown { why }) => out.push(why.clone()),
        _ => {}
    }
    out
}

#[test]
fn no_hidden_value_survives_in_any_text_of_an_item() {
    for case in values_cases() {
        let redactor = redactor(case);
        let given = parts_of(case.text);
        let names: Vec<String> = given.fields.keys().cloned().collect();
        for given in [given, unknown_scope(case.text)] {
            let scrubbed = scrub_item_parts(&redactor, given);
            for text in texts(&scrubbed) {
                for hidden in case.hidden {
                    assert!(
                        !text.contains(hidden),
                        "{}: {hidden:?} survived in {text:?}",
                        case.name
                    );
                }
            }
            if !scrubbed.fields.is_empty() {
                let kept: Vec<String> = scrubbed.fields.keys().cloned().collect();
                assert_eq!(kept, names, "{}: field names changed", case.name);
            }
        }
    }
}

#[test]
fn scrubbing_scrubbed_parts_changes_nothing() {
    let mut checked = 0;
    for case in values_cases() {
        let redactor = redactor(case);
        // A value inside the marker itself would be hidden again in the marker.
        if redactor.redact_str(DEFAULT_MARKER) != DEFAULT_MARKER {
            continue;
        }
        for given in [parts_of(case.text), unknown_scope(case.text)] {
            let once = scrub_item_parts(&redactor, given);
            let twice = scrub_item_parts(&redactor, once.clone());
            assert_eq!(once, twice, "{}", case.name);
            checked += 1;
        }
    }
    assert!(checked > 30, "only {checked} rows were checked");
}

#[test]
fn areas_that_redact_alike_keep_one_entry_in_first_order() {
    let redactor = Redactor::new([SecretValue::new("sk-a"), SecretValue::new("sk-b")]);
    let parts = ItemParts {
        areas: vec![
            "ui".into(),
            "key sk-a end".into(),
            "key sk-b end".into(),
            "core".into(),
            "key sk-a end".into(),
        ],
        ..ItemParts::default()
    };
    let scrubbed = scrub_item_parts(&redactor, parts);
    let alike = format!("key {DEFAULT_MARKER} end");
    assert_eq!(scrubbed.areas, vec!["ui".to_string(), alike, "core".into()]);
}
