use chrono::{DateTime, FixedOffset, Utc};

use crate::dates::{format_date, full_timestamp};
use crate::index::{SortChoice, SortKey};
use crate::note::{NoteId, NoteMeta};

const EMPTY_TEXT: &str = "No scratch notes. C-c s n creates one.";
const UNTITLED: &str = "Untitled note";
const NEVER: &str = "Never";

/// Orders notes newest first by the chosen key. Ties are broken by ascending id. For
/// `SortKey::Opened`, notes that were never opened come after every opened note. That is the
/// non-reversed order; `reversed` reverses the whole slice, ties and never-opened notes included.
pub fn sort(notes: &mut [NoteMeta], choice: SortChoice) {
    notes.sort_by(|a, b| {
        let by_key = match choice.by {
            SortKey::Created => b.created.cmp(&a.created),
            SortKey::Modified => b.modified.cmp(&a.modified),
            // `Some` compares greater than `None`, so descending puts `None` last.
            SortKey::Opened => b.opened.cmp(&a.opened),
        };
        by_key.then_with(|| a.id.cmp(&b.id))
    });
    if choice.reversed {
        notes.reverse();
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Column {
    pub key: ColumnKey,
    /// Header text; the active sort column ends with `▼`, or `▲` when reversed.
    pub label: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColumnKey {
    Preview,
    Created,
    Modified,
    Opened,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DateCell {
    pub text: String,
    /// Full timestamp for the tooltip; empty when the note was never opened.
    pub tooltip: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    pub id: NoteId,
    pub preview: String,
    pub created: DateCell,
    pub modified: DateCell,
    /// Present only when the list is sorted by last opened.
    pub opened: Option<DateCell>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListModel {
    pub header: Vec<Column>,
    pub rows: Vec<Row>,
    pub empty: Option<String>,
}

pub fn rows(
    notes: &[NoteMeta],
    choice: SortChoice,
    now: DateTime<Utc>,
    offset: FixedOffset,
) -> ListModel {
    let mut sorted = notes.to_vec();
    sort(&mut sorted, choice);

    let mark = if choice.reversed { " ▲" } else { " ▼" };
    let label = |key: ColumnKey, text: &str, active: bool| Column {
        key,
        label: if active {
            format!("{text}{mark}")
        } else {
            text.to_string()
        },
    };
    let show_opened = choice.by == SortKey::Opened;
    let mut header = vec![
        label(ColumnKey::Preview, "Note", false),
        label(ColumnKey::Created, "Created", choice.by == SortKey::Created),
        label(
            ColumnKey::Modified,
            "Modified",
            choice.by == SortKey::Modified,
        ),
    ];
    if show_opened {
        header.push(label(ColumnKey::Opened, "Last opened", true));
    }

    let cell = |then: DateTime<Utc>| DateCell {
        text: format_date(then, now, offset),
        tooltip: full_timestamp(then, offset),
    };
    let rows: Vec<Row> = sorted
        .into_iter()
        .map(|note| Row {
            // The name column; a note not named yet (written before the next reconcile) shows
            // its title.
            preview: if note.name.is_empty() {
                note.title.unwrap_or_else(|| UNTITLED.to_string())
            } else {
                note.name
            },
            created: cell(note.created),
            modified: cell(note.modified),
            opened: show_opened.then(|| match note.opened {
                Some(opened) => cell(opened),
                None => DateCell {
                    text: NEVER.to_string(),
                    tooltip: String::new(),
                },
            }),
            id: note.id,
        })
        .collect();
    let empty = rows.is_empty().then(|| EMPTY_TEXT.to_string());
    ListModel {
        header,
        rows,
        empty,
    }
}
