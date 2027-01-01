//! The reasons the queue view shows on an item's row: what it waits on, the tasks it holds back
//! and its last link note. The clock is the test's; nothing sleeps.

use std::collections::{BTreeMap, BTreeSet};

use bongos_pools::host_commands::ItemReasons;
use bongos_pools_model::ItemState;
use serde_json::json;

use crate::lanes_sections_tests::{item, now};
use crate::queue_view::{QueueData, QueueLine, queue_lines};

fn row(data: &QueueData, seq: u64) -> String {
    queue_lines(data, now(), &BTreeSet::new())
        .into_iter()
        .find_map(|line| match line {
            QueueLine::Item { seq: at, text, .. } if at == seq => Some(text),
            _ => None,
        })
        .unwrap()
}

fn data(reasons: BTreeMap<u64, ItemReasons>) -> QueueData {
    QueueData {
        queue: "fixes".to_string(),
        items: vec![
            item("fixes", 1, ItemState::Open, "2026-03-01T08:30:00Z"),
            item("fixes", 2, ItemState::Open, "2026-03-01T08:30:00Z"),
        ],
        max_attempts: 3,
        reasons,
    }
}

#[test]
fn a_row_shows_what_the_item_waits_on_and_what_it_holds_back() {
    let reasons = BTreeMap::from([(
        1,
        ItemReasons {
            waits: vec!["after Parser rework".to_string(), "after Build".to_string()],
            holds: vec!["Ship".to_string()],
            notes: vec!["old".to_string(), "linked after Build".to_string()],
        },
    )]);
    let text = row(&data(reasons), 1);
    assert!(
        text.ends_with(
            "  after Parser rework; after Build  before: Ship (held)  note: linked after Build"
        ),
        "{text}"
    );
}

#[test]
fn a_free_item_shows_no_reason() {
    let reasons = BTreeMap::from([(1, ItemReasons::default())]);
    let data = data(reasons);
    let with_empty = row(&data, 1);
    let without = row(
        &QueueData {
            reasons: BTreeMap::new(),
            ..data
        },
        2,
    );
    for text in [with_empty, without] {
        assert!(!text.contains("after "), "{text}");
        assert!(!text.contains("before:"), "{text}");
        assert!(!text.contains("note:"), "{text}");
    }
}

#[test]
fn the_reasons_are_read_from_the_listed_item() {
    let listed = json!({ "waits": ["after Build"], "holds": ["Ship"], "notes": ["n"] });
    let reasons = ItemReasons::from_json(&listed);
    assert_eq!(
        reasons.text().unwrap(),
        "after Build  before: Ship (held)  note: n"
    );
    assert_eq!(ItemReasons::from_json(&json!({})).text(), None);
}

#[test]
fn a_row_shows_the_healing_of_an_item() {
    use bongos_pools_model::{Healing, StopEntry};
    let stop = |run: &str| StopEntry {
        run: run.to_string(),
        task: "build".to_string(),
        at: "2026-03-01T08:30:00Z".to_string(),
        evidence: Some("tests red".to_string()),
    };
    let mut data = data(BTreeMap::new());
    data.items[0].healing = Some(Healing {
        stops: vec![stop("a"), stop("b")],
        count: 2,
        depth: 2,
        subject: Some("fixes#2".to_string()),
        person: None,
        heals: 1,
        ..Healing::default()
    });
    let plain = row(&data, 2);
    let folded = row(&data, 1);
    assert!(
        folded.ends_with("  run b, tests red, 2 stops; repair of fixes#2"),
        "{folded}"
    );
    assert!(!plain.contains("stop"), "{plain}");
    data.items[1].healing = Some(Healing {
        person: Some("the branch is protected".to_string()),
        ..Healing::default()
    });
    assert!(
        row(&data, 2).ends_with("  a person must act: the branch is protected"),
        "{}",
        row(&data, 2)
    );
}

#[test]
fn an_unplaced_item_and_a_placed_one_both_show_their_scope_note() {
    use bongos_pools_model::scope::ScopeSource;
    let mut data = data(BTreeMap::new());
    let why = ScopeSource::Unknown {
        why: "the check names no inputs".to_string(),
    };
    data.items[0].scope = Some(why.clone());
    data.items[1].scope = Some(why);
    data.items[1].areas = vec!["billing".to_string()];
    let unplaced = row(&data, 1);
    assert!(
        unplaced.ends_with("  scope: no areas: the check names no inputs"),
        "{unplaced}"
    );
    let placed = row(&data, 2);
    assert!(
        placed.ends_with("  scope: no areas: the check names no inputs"),
        "{placed}"
    );
}
