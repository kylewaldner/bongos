//! The reasons the queue view shows on an item's row: what it waits on, the tasks it holds back
//! and its last link note. The clock is the test's; nothing sleeps.

use std::collections::{BTreeMap, BTreeSet};

use bongos_pools::host_commands::ItemReasons;
use bongos_pools_model::ItemState;
use serde_json::json;

use crate::lanes_sections_tests::{item, now};
use crate::queue_view::{QueueData, QueueLine, queue_lines, queue_lines_in};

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
        retry_rounds: None,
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

/// 2027-01-01 14:20:00 UTC.
const RETRY_NEXT_AT: u64 = 1_798_813_200;

fn retrying(retry_rounds: Option<u32>) -> QueueData {
    use bongos_pools_model::Healing;
    use bongos_pools_model::retry::{ExhaustReason, Retry, Under};
    let mut exhausted = item("fixes", 1, ItemState::Exhausted, "2026-03-01T08:30:00Z");
    exhausted.healing = Some(Healing {
        retry: Some(Retry {
            reason: ExhaustReason::Environment,
            under: Some(Under {
                release: Some("0.42.1".to_string()),
                commit: None,
                tree: None,
            }),
            rounds: 1,
            next_at: Some(RETRY_NEXT_AT),
            ..Retry::default()
        }),
        ..Healing::default()
    });
    let mut root = item("fixes", 2, ItemState::Open, "2026-03-01T08:30:00Z");
    root.healing = Some(Healing {
        retry: Some(Retry {
            round_release: Some("0.43.0".to_string()),
            ..Retry::default()
        }),
        ..Healing::default()
    });
    QueueData {
        queue: "fixes".to_string(),
        items: vec![
            exhausted,
            root,
            item("fixes", 3, ItemState::Open, "2026-03-01T08:30:00Z"),
        ],
        max_attempts: 3,
        reasons: BTreeMap::new(),
        retry_rounds,
    }
}

fn row_in(data: &QueueData, seq: u64) -> String {
    queue_lines_in(data, now(), &BTreeSet::new(), &chrono::Utc)
        .into_iter()
        .find_map(|line| match line {
            QueueLine::Item { seq: at, text, .. } if at == seq => Some(text),
            _ => None,
        })
        .unwrap()
}

#[test]
fn a_row_shows_the_wait_next_retry_and_exhausted_under_text() {
    let data = retrying(Some(4));
    let expected = data.items[0].retry_text(&chrono::Utc, 4).unwrap();
    assert!(
        expected.contains("exhausted under release 0.42.1"),
        "{expected}"
    );
    assert!(expected.contains("next retry at"), "{expected}");
    assert!(expected.contains("round 2 of 4"), "{expected}");
    assert!(
        row_in(&data, 1).ends_with(&format!("  {expected}")),
        "{}",
        row_in(&data, 1)
    );
    // The command line shows the very same text for the item.
    let doc = bongos_pools::host_commands::queue_items_doc_with(
        "p",
        &data.items,
        None,
        None,
        None,
        &chrono::Utc,
        data.retry_rounds,
    )
    .unwrap();
    assert_eq!(doc["items"][0]["text"], json!(expected));
}

#[test]
fn a_row_of_an_open_root_shows_the_release_it_runs_on() {
    let text = row_in(&retrying(Some(4)), 2);
    assert!(
        text.ends_with("  runs on release 0.43.0 or newer"),
        "{text}"
    );
}

#[test]
fn a_row_without_retry_state_or_rounds_is_as_before() {
    let on = retrying(Some(4));
    let off = retrying(None);
    // No record: the same row whether or not retries are on.
    assert_eq!(row_in(&on, 3), row_in(&off, 3));
    assert_eq!(row_in(&on, 3), "#3    attempts 0 of 3  age 1h 30m");
    // Retries off: no retry text.
    assert!(!row_in(&off, 2).contains("release 0.43.0"));
    assert!(!row_in(&off, 1).contains("next retry"));
}
