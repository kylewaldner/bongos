//! The notes in the Work panel: a chip with the note count on a task's row (`3 notes`, and
//! `1 locked` when any is human-only), a summary line in its expanded row, and a `Notes` section
//! in its details, one row per note, opening the note on RET as the notes list does. Everything
//! comes from [`NoteCounts`], so nothing shows while `notes.enabled` is false.

use std::rc::Rc;

use bongos_notes_model::Entry;
use bongos_work::{
    RowChipsRegistry, RowChipsSource, SectionRow, SectionTone, TaskSection, TaskSectionSource,
    TaskSectionsRegistry,
};
use gpui::{App, SharedString, Window};

use crate::counts::{Count, NoteCounts, human_only};
use crate::list::open_entry;
use crate::scope::{Scope, scope_of};

/// The name both sources are registered under.
pub const SOURCE: &str = "notes";

/// The title of the section in the task details.
pub const SECTION_TITLE: &str = "Notes";

/// Where the section sits among the others: after those that report on the task's state.
const ORDER: i32 = 100;

fn plural(count: usize, one: &str, many: &str) -> String {
    if count == 1 {
        format!("1 {one}")
    } else {
        format!("{count} {many}")
    }
}

/// The chips of a count: none at zero.
pub fn chips(count: Count) -> Vec<SharedString> {
    if count.notes == 0 {
        return Vec::new();
    }
    let mut chips = vec![SharedString::from(plural(count.notes, "note", "notes"))];
    if count.human_only > 0 {
        chips.push(SharedString::from(format!("{} locked", count.human_only)));
    }
    chips
}

fn summary(count: Count) -> Option<String> {
    if count.notes == 0 {
        return None;
    }
    let mut line = format!("Notes: {}", plural(count.notes, "note", "notes"));
    if count.human_only > 0 {
        line.push_str(&format!(", {} locked", count.human_only));
    }
    Some(line)
}

fn count_of(task_id: &str, cx: &App) -> Option<Count> {
    NoteCounts::global(cx)?.read(cx).count(task_id)
}

/// The scope of `task_id` and its notes with their locked flags set.
fn notes_of(task_id: &str, cx: &App) -> Option<(Scope, Vec<Entry>)> {
    let counts = NoteCounts::global(cx)?.read(cx);
    let tree = counts.tree()?;
    let task = tree.task_by_id(task_id)?;
    let mut entries = counts.notes(&task.dir)?.entries.clone();
    let paths: Vec<String> = entries.iter().map(|entry| entry.path.clone()).collect();
    let locked = human_only(task, &paths);
    for entry in &mut entries {
        entry.locked = locked.contains(&entry.path);
    }
    Some((scope_of(task, tree), entries))
}

struct NotesChips;

impl RowChipsSource for NotesChips {
    fn chips(&self, task_id: &str, cx: &App) -> Vec<SharedString> {
        count_of(task_id, cx).map(chips).unwrap_or_default()
    }
}

struct NotesSection;

impl TaskSectionSource for NotesSection {
    fn section(&self, task_id: &str, _show_sources: bool, cx: &App) -> Option<TaskSection> {
        let (_, entries) = notes_of(task_id, cx)?;
        if entries.is_empty() {
            return None;
        }
        let locked = entries.iter().filter(|entry| entry.locked).count();
        let mut header = plural(entries.len(), "note", "notes");
        if locked > 0 {
            header.push_str(&format!(", {locked} locked"));
        }
        let rows = entries
            .iter()
            .map(|entry| {
                let mut text = format!("{}  {}", entry.kind.word(), entry.title);
                if entry.is_default {
                    text.push_str("  default");
                }
                if entry.locked {
                    text.push_str("  locked");
                }
                SectionRow {
                    id: entry.path.clone(),
                    text,
                    tone: SectionTone::Neutral,
                    detail: None,
                }
            })
            .collect();
        Some(TaskSection {
            title: SECTION_TITLE.to_string(),
            header,
            rows,
        })
    }

    fn summary(&self, task_id: &str, cx: &App) -> Option<String> {
        count_of(task_id, cx).and_then(summary)
    }

    fn activate(&self, task_id: &str, row_id: &str, window: &mut Window, cx: &mut App) {
        let Some((scope, entries)) = notes_of(task_id, cx) else {
            return;
        };
        if let Some(entry) = entries.iter().find(|entry| entry.path == row_id) {
            open_entry(&scope, entry, window, cx);
        }
    }
}

/// Registers the chips and the section. Both say nothing while notes are off.
pub fn init(cx: &mut App) {
    RowChipsRegistry::add_source(SOURCE, Rc::new(NotesChips), cx);
    TaskSectionsRegistry::add_source(SOURCE, ORDER, Rc::new(NotesSection), cx);
}
