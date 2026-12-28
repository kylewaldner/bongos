//! The list `github: release task` picks from: every task kept halted, the ones a person may
//! release as rows to pick, the ones a fix item holds greyed with what to do instead. A prompt's
//! buttons cannot show a row that cannot be picked, so this is a picker.

use std::sync::Arc;

use bongos_hosted::alert_needs::{HeldTask, HeldView};
use bongos_hosted::finish::class_word;
use gpui::{App, Context, DismissEvent, Task, Window};
use picker::{Picker, PickerDelegate};
use ui::{Label, ListItem, ListItemSpacing, prelude::*};
use workspace::Workspace;

const RELEASE_PLACEHOLDER: &str = "Release which halted task?";

/// What the list asks when it is for reading evidence.
pub const EVIDENCE_PLACEHOLDER: &str = "Show the evidence of which halted task?";

/// One row of the list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeldRow {
    pub task: String,
    pub label: String,
    /// Whether a person may release the task; a greyed row cannot be picked.
    pub pickable: bool,
}

/// The rows of `view`: the given `first` task (when held) on top, then the others a person may
/// release, then the greyed ones a fix item holds, each group in task order.
pub fn rows(view: &HeldView, first: Option<&str>) -> Vec<HeldRow> {
    let mut rows: Vec<HeldRow> = view
        .held
        .tasks
        .iter()
        .map(|task| HeldRow {
            task: task.task.clone(),
            label: row_label(view, task),
            pickable: task.may_release(),
        })
        .collect();
    rows.sort_by_key(|row| (Some(row.task.as_str()) != first, !row.pickable));
    rows
}

fn row_label(view: &HeldView, task: &HeldTask) -> String {
    if let Some(item) = &task.held_by {
        return format!(
            "{}: held by fix {item}; close the fix item instead (`queue: close`)",
            task.task
        );
    }
    let (class, attempts) = task.note.as_ref().map_or_else(
        || ("class unknown".to_string(), "attempts unknown".to_string()),
        |note| {
            (
                format!("class {}", class_word(note.class)),
                format!("attempts {}", note.attempts),
            )
        },
    );
    let reason = task
        .reason
        .clone()
        .or_else(|| {
            view.evidence_of(&task.task)
                .iter()
                .find_map(|line| line.strip_prefix("reason: ").map(str::to_string))
        })
        .unwrap_or_else(|| "no reason recorded".to_string());
    let halted = task.halted_at.map_or_else(
        || "halted at an unknown time".to_string(),
        |at| format!("halted {}", bongos_hosted_model::alerts::format_utc(at)),
    );
    format!(
        "{}: {class}, {attempts}, reason: {reason}, {halted}",
        task.task
    )
}

/// The rows of `view` for reading evidence: every held task may be picked, the ones a fix item
/// holds too, since reading changes nothing. The given `first` task is on top.
pub fn evidence_rows(view: &HeldView, first: Option<&str>) -> Vec<HeldRow> {
    let mut rows: Vec<HeldRow> = rows(view, first)
        .into_iter()
        .map(|mut row| {
            if !row.pickable {
                if let Some(task) = view.held.tasks.iter().find(|task| task.task == row.task) {
                    if let Some(item) = &task.held_by {
                        row.label = format!("{}: held by fix {item}", task.task);
                    }
                }
                row.pickable = true;
            }
            row
        })
        .collect();
    rows.sort_by_key(|row| Some(row.task.as_str()) != first);
    rows
}

/// The picker's delegate. A pick sends the task on `picked` and closes the list; closing it
/// otherwise drops `picked`, which ends the command.
pub struct HeldPicker {
    rows: Vec<HeldRow>,
    /// Indexes into `rows` that match the query.
    matches: Vec<usize>,
    selected_index: usize,
    picked: Option<smol::channel::Sender<String>>,
    placeholder: &'static str,
}

impl HeldPicker {
    pub fn new(rows: Vec<HeldRow>, picked: smol::channel::Sender<String>) -> Self {
        Self {
            placeholder: RELEASE_PLACEHOLDER,
            matches: (0..rows.len()).collect(),
            rows,
            selected_index: 0,
            picked: Some(picked),
        }
    }
}

/// Opens the list of `rows` as the workspace's modal; the task picked is sent on `picked`.
pub fn open(
    rows: Vec<HeldRow>,
    picked: smol::channel::Sender<String>,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    open_asking(rows, RELEASE_PLACEHOLDER, picked, workspace, window, cx);
}

/// [`open`], the search field asking `placeholder`.
pub fn open_asking(
    rows: Vec<HeldRow>,
    placeholder: &'static str,
    picked: smol::channel::Sender<String>,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    workspace.hide_modal(window, cx);
    workspace.toggle_modal(window, cx, |window, cx| {
        let mut delegate = HeldPicker::new(rows, picked);
        delegate.placeholder = placeholder;
        Picker::uniform_list(delegate, window, cx).initial_width(rems(40.))
    });
}

/// The rows of the open list, if one is open.
#[cfg(test)]
pub(crate) fn open_rows(workspace: &Workspace, cx: &App) -> Option<Vec<HeldRow>> {
    let picker = workspace.active_modal::<Picker<HeldPicker>>(cx)?;
    Some(picker.read(cx).delegate.rows.clone())
}

/// Confirms the row at `index` of the open list, as the keyboard would. `false` when no list is
/// open.
#[cfg(test)]
pub(crate) fn confirm_row(
    workspace: &gpui::Entity<Workspace>,
    index: usize,
    window: &mut Window,
    cx: &mut App,
) -> bool {
    let Some(picker) = workspace.read(cx).active_modal::<Picker<HeldPicker>>(cx) else {
        return false;
    };
    picker.update(cx, |picker, cx| {
        picker.delegate.selected_index = index;
        picker.delegate.confirm(false, window, cx)
    });
    true
}

impl PickerDelegate for HeldPicker {
    type ListItem = ListItem;

    fn name() -> &'static str {
        "held task"
    }

    fn placeholder_text(&self, _: &mut Window, _: &mut App) -> Arc<str> {
        self.placeholder.into()
    }

    fn match_count(&self) -> usize {
        self.matches.len()
    }

    fn selected_index(&self) -> usize {
        self.selected_index
    }

    fn set_selected_index(&mut self, ix: usize, _: &mut Window, _: &mut Context<Picker<Self>>) {
        self.selected_index = ix;
    }

    fn update_matches(
        &mut self,
        query: String,
        _: &mut Window,
        _: &mut Context<Picker<Self>>,
    ) -> Task<()> {
        let query = query.to_lowercase();
        let words: Vec<&str> = query.split_whitespace().collect();
        let kept = self.matches.get(self.selected_index).copied();
        self.matches = self
            .rows
            .iter()
            .enumerate()
            .filter(|(_, row)| {
                let label = row.label.to_lowercase();
                words.iter().all(|word| label.contains(word))
            })
            .map(|(index, _)| index)
            .collect();
        self.selected_index = kept
            .and_then(|kept| self.matches.iter().position(|&index| index == kept))
            .unwrap_or(0);
        Task::ready(())
    }

    fn confirm(&mut self, _: bool, _: &mut Window, cx: &mut Context<Picker<Self>>) {
        let Some(row) = self
            .matches
            .get(self.selected_index)
            .and_then(|&index| self.rows.get(index))
        else {
            return;
        };
        // A greyed row picks nothing: the list stays open.
        if !row.pickable {
            return;
        }
        if let Some(picked) = self.picked.take() {
            picked.try_send(row.task.clone()).ok();
        }
        cx.emit(DismissEvent);
    }

    fn dismissed(&mut self, _: &mut Window, cx: &mut Context<Picker<Self>>) {
        self.picked = None;
        cx.emit(DismissEvent);
    }

    fn render_match(
        &self,
        ix: usize,
        selected: bool,
        _: &mut Window,
        _: &mut Context<Picker<Self>>,
    ) -> Option<Self::ListItem> {
        let row = self.rows.get(*self.matches.get(ix)?)?;
        let color = if row.pickable {
            Color::Default
        } else {
            Color::Disabled
        };
        Some(
            ListItem::new(ix)
                .inset(true)
                .spacing(ListItemSpacing::Sparse)
                .toggle_state(selected)
                .child(Label::new(row.label.clone()).color(color)),
        )
    }
}
