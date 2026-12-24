use chrono::{DateTime, FixedOffset, TimeZone, Utc};

use crate::index::{SortChoice, SortKey};
use crate::list::{ColumnKey, rows, sort};
use crate::note::{NoteId, NoteMeta};

fn offset() -> FixedOffset {
    FixedOffset::east_opt(2 * 3600).unwrap()
}

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 11, 11, 13, 30, 0).unwrap()
}

fn ago(hours: i64) -> DateTime<Utc> {
    now() - chrono::Duration::hours(hours)
}

fn note(id: &str, created: i64, modified: i64, opened: Option<i64>) -> NoteMeta {
    NoteMeta {
        id: NoteId::parse(id).unwrap(),
        name: format!("name {id}"),
        title: Some(format!("title {id}")),
        created: ago(created),
        modified: ago(modified),
        opened: opened.map(ago),
    }
}

fn choice(by: SortKey, reversed: bool) -> SortChoice {
    SortChoice { by, reversed }
}

fn ids(notes: &[NoteMeta]) -> Vec<&str> {
    notes.iter().map(|note| note.id.as_str()).collect()
}

fn sample() -> Vec<NoteMeta> {
    vec![
        note("a", 10, 1, Some(5)),
        note("b", 30, 3, Some(2)),
        note("c", 20, 2, Some(9)),
    ]
}

#[test]
fn each_sort_order_and_its_reverse() {
    for (by, expected) in [
        (SortKey::Created, ["a", "c", "b"]),
        (SortKey::Modified, ["a", "c", "b"]),
        (SortKey::Opened, ["b", "a", "c"]),
    ] {
        let mut notes = sample();
        sort(&mut notes, choice(by, false));
        assert_eq!(ids(&notes), expected, "{by:?}");
        sort(&mut notes, choice(by, true));
        let mut reversed = expected;
        reversed.reverse();
        assert_eq!(ids(&notes), reversed, "{by:?} reversed");
    }
}

#[test]
fn ties_break_by_id() {
    let mut notes = vec![
        note("b", 5, 5, Some(5)),
        note("c", 1, 1, Some(5)),
        note("a", 5, 5, Some(5)),
    ];
    sort(&mut notes, choice(SortKey::Modified, false));
    assert_eq!(ids(&notes), ["c", "a", "b"]);
    sort(&mut notes, choice(SortKey::Modified, true));
    assert_eq!(ids(&notes), ["b", "a", "c"]);
    sort(&mut notes, choice(SortKey::Opened, false));
    assert_eq!(ids(&notes), ["a", "b", "c"]);
}

#[test]
fn never_opened_sorts_last_for_opened() {
    let mut notes = vec![
        note("a", 1, 1, None),
        note("b", 1, 1, Some(9)),
        note("c", 1, 1, None),
    ];
    sort(&mut notes, choice(SortKey::Opened, false));
    assert_eq!(ids(&notes), ["b", "a", "c"]);
    sort(&mut notes, choice(SortKey::Opened, true));
    assert_eq!(ids(&notes), ["c", "a", "b"]);
    let model = rows(&notes, choice(SortKey::Opened, false), now(), offset());
    assert_eq!(model.rows[2].opened.as_ref().unwrap().text, "Never");
}

#[test]
fn last_opened_column_only_for_opened_sort() {
    let labels = |by, reversed| {
        let model = rows(&sample(), choice(by, reversed), now(), offset());
        let has_cell = model.rows.iter().all(|row| row.opened.is_some());
        let none = model.rows.iter().all(|row| row.opened.is_none());
        assert!(has_cell != none);
        model
            .header
            .into_iter()
            .map(|column| column.label)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        labels(SortKey::Modified, false),
        ["Note", "Created", "Modified ▼"]
    );
    assert_eq!(
        labels(SortKey::Created, true),
        ["Note", "Created ▲", "Modified"]
    );
    assert_eq!(
        labels(SortKey::Opened, false),
        ["Note", "Created", "Modified", "Last opened ▼"]
    );
    let model = rows(&sample(), choice(SortKey::Opened, true), now(), offset());
    assert_eq!(model.header[3].key, ColumnKey::Opened);
    assert_eq!(model.header[3].label, "Last opened ▲");
}

#[test]
fn rows_carry_formatted_dates_and_tooltips() {
    let model = rows(&sample(), choice(SortKey::Modified, false), now(), offset());
    let first = &model.rows[0];
    assert_eq!(first.id.as_str(), "a");
    assert_eq!(first.modified.text, "Today 14:30");
    assert_eq!(first.modified.tooltip, "2026-11-11 14:30:00");
    assert_eq!(first.created.text, "Today 05:30");
    assert_eq!(model.empty, None);
}

#[test]
fn empty_list_and_untitled_preview() {
    let model = rows(&[], SortChoice::default(), now(), offset());
    assert!(model.rows.is_empty());
    assert_eq!(
        model.empty.as_deref(),
        Some("No scratch notes. C-c s n creates one.")
    );
    let mut untitled = note("a", 1, 1, None);
    assert_eq!(
        rows(&[untitled.clone()], SortChoice::default(), now(), offset()).rows[0].preview,
        "name a"
    );
    untitled.name = String::new();
    untitled.title = None;
    let model = rows(&[untitled], SortChoice::default(), now(), offset());
    assert_eq!(model.rows[0].preview, "Untitled note");
}
