use std::collections::BTreeMap;

use crate::item_scrub::{ItemParts, ItemScrub, scrub_item_parts};
use crate::scope::ScopeSource;

/// Replaces `sk-` followed by letters with `<secret>`; leaves everything else.
struct Fake;

impl ItemScrub for Fake {
    fn text(&self, s: &str) -> String {
        let mut out = String::new();
        let mut rest = s;
        while let Some(at) = rest.find("sk-") {
            out.push_str(&rest[..at]);
            out.push_str("<secret>");
            let tail = &rest[at + 3..];
            let end = tail
                .find(|c: char| !c.is_ascii_alphabetic())
                .unwrap_or(tail.len());
            rest = &tail[end..];
        }
        out.push_str(rest);
        out
    }
}

fn parts() -> ItemParts {
    ItemParts {
        fields: BTreeMap::from([
            ("sk-name".to_string(), "see sk-abc now".to_string()),
            ("plain".to_string(), "repo acme/widgets".to_string()),
        ]),
        areas: vec!["sk-area".to_string(), "ui".to_string()],
        paths: vec!["src/sk-file.rs".to_string()],
        scope: Some(ScopeSource::Unknown {
            why: "no sk-why".to_string(),
        }),
    }
}

#[test]
fn every_text_of_an_item_is_scrubbed_and_names_stay() {
    let scrubbed = scrub_item_parts(&Fake, parts());
    assert_eq!(scrubbed.fields["sk-name"], "see <secret> now");
    assert_eq!(scrubbed.fields["plain"], "repo acme/widgets");
    assert_eq!(scrubbed.areas, vec!["<secret>", "ui"]);
    assert_eq!(scrubbed.paths, vec!["src/<secret>.rs"]);
    assert_eq!(
        scrubbed.scope,
        Some(ScopeSource::Unknown {
            why: "no <secret>".to_string()
        })
    );
}

#[test]
fn the_derived_note_is_scrubbed() {
    let mut input = parts();
    input.scope = Some(ScopeSource::Derived {
        task: Some("sk-t".to_string()),
        areas_from: Some("a sk-b".to_string()),
        paths_from: None,
    });
    let scrubbed = scrub_item_parts(&Fake, input);
    assert_eq!(
        scrubbed.scope,
        Some(ScopeSource::Derived {
            task: Some("<secret>".to_string()),
            areas_from: Some("a <secret>".to_string()),
            paths_from: None,
        })
    );
    let mut given = parts();
    given.scope = Some(ScopeSource::Given);
    assert_eq!(
        scrub_item_parts(&Fake, given).scope,
        Some(ScopeSource::Given)
    );
}

#[test]
fn scrubbing_is_idempotent() {
    let once = scrub_item_parts(&Fake, parts());
    assert_eq!(scrub_item_parts(&Fake, once.clone()), once);
}

#[test]
fn entries_that_scrub_alike_keep_one() {
    let input = ItemParts {
        areas: vec!["sk-a".to_string(), "sk-b".to_string(), "ui".to_string()],
        paths: vec!["sk-x".to_string(), "sk-y".to_string()],
        ..ItemParts::default()
    };
    let scrubbed = scrub_item_parts(&Fake, input);
    assert_eq!(scrubbed.areas, vec!["<secret>", "ui"]);
    assert_eq!(scrubbed.paths, vec!["<secret>"]);
}

#[test]
fn nothing_to_scrub_is_unchanged() {
    let input = ItemParts {
        fields: BTreeMap::from([("a".to_string(), "b".to_string())]),
        areas: vec!["ui".to_string()],
        paths: vec!["src/x.rs".to_string()],
        scope: Some(ScopeSource::Given),
    };
    assert_eq!(scrub_item_parts(&Fake, input.clone()), input);
}
