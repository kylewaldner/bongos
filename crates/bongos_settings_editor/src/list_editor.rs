//! List rows: one card per entry with its item rows, and Add, Remove, Move up and Move down. Any
//! change stages the whole list as one `Set` at the list's path, so the file's other keys are
//! untouched.

use bongos_settings_model::{RowSpec, SettingPath};
use gpui::{AnyElement, App, Entity, SharedString, Window};
use serde_json::Value;
use ui::{
    Button, Clickable as _, Color, Disableable as _, Label, LabelCommon as _, LabelSize, prelude::*,
};

use crate::controls;
use crate::editor_file::EditorFile;
use crate::nested::{child_row, current_value, index_segment};
use crate::row_notes::RowNotes;
use crate::view::RowDisplay;

pub const ADD_TEXT: &str = "Add";
pub const REMOVE_ITEM_TEXT: &str = "Remove";
pub const MOVE_UP_TEXT: &str = "Move up";
pub const MOVE_DOWN_TEXT: &str = "Move down";

/// The entries of the list at `path`: staged, else the file's.
pub fn list_items(file: &Entity<EditorFile>, path: &SettingPath, cx: &App) -> Vec<Value> {
    match current_value(&file.read(cx).draft, path) {
        Some(Value::Array(items)) => items,
        _ => Vec::new(),
    }
}

fn stage_list(file: &Entity<EditorFile>, path: &SettingPath, items: Vec<Value>, cx: &mut App) {
    controls::set_value(file, path, Value::Array(items), cx);
}

/// The value of a new entry: the start value of a plain item, else an empty object.
pub fn new_item(item: &[RowSpec], list_path: &SettingPath) -> Value {
    match item {
        [only] if only.path.0.len() == list_path.0.len() + 1 => {
            controls::variant_start(&only.control)
        }
        _ => Value::Object(Default::default()),
    }
}

/// Adds an entry at the end.
pub fn add_item(file: &Entity<EditorFile>, path: &SettingPath, item: &[RowSpec], cx: &mut App) {
    let mut items = list_items(file, path, cx);
    items.push(new_item(item, path));
    stage_list(file, path, items, cx);
}

/// Removes the entry at `index`, when there is one.
pub fn remove_item(file: &Entity<EditorFile>, path: &SettingPath, index: usize, cx: &mut App) {
    let mut items = list_items(file, path, cx);
    if index < items.len() {
        items.remove(index);
        stage_list(file, path, items, cx);
    }
}

/// Moves the entry at `index` one place up or down, when it can move.
pub fn move_item(
    file: &Entity<EditorFile>,
    path: &SettingPath,
    index: usize,
    up: bool,
    cx: &mut App,
) {
    let mut items = list_items(file, path, cx);
    let other = if up {
        index.checked_sub(1)
    } else {
        Some(index + 1)
    };
    if let Some(other) = other
        && index < items.len()
        && other < items.len()
    {
        items.swap(index, other);
        stage_list(file, path, items, cx);
    }
}

/// A list row: a card for each entry, then Add.
pub fn render_list(
    item: &[RowSpec],
    row: &RowDisplay,
    file: &Entity<EditorFile>,
    id: SharedString,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let colors = cx.theme().colors().clone();
    let count = list_items(file, &row.path, cx).len();
    let mut block = v_flex().gap_2();
    if let Some(info) = RowNotes::info(&row.path.to_string(), cx) {
        block = block.child(Label::new(info).size(LabelSize::Small).color(Color::Muted));
    }
    for index in 0..count {
        let rows: Vec<RowDisplay> = {
            let draft = &file.read(cx).draft;
            item.iter()
                .map(|spec| child_row(spec, &row.path, index_segment(index), draft))
                .collect()
        };
        let mut card = v_flex()
            .gap_1()
            .p_2()
            .border_1()
            .border_color(colors.border)
            .rounded_md()
            .bg(colors.element_background);
        for child in rows {
            let control = controls::render_control(&child, file, window, cx);
            card = card.child(
                v_flex()
                    .gap_0p5()
                    .child(Label::new(child.label.clone()).size(LabelSize::Small))
                    .child(control),
            );
        }
        card = card.child(
            h_flex()
                .gap_2()
                .child(item_button(
                    &id,
                    index,
                    "remove",
                    REMOVE_ITEM_TEXT,
                    false,
                    {
                        let (file, path) = (file.clone(), row.path.clone());
                        move |cx| remove_item(&file, &path, index, cx)
                    },
                ))
                .child(item_button(&id, index, "up", MOVE_UP_TEXT, index == 0, {
                    let (file, path) = (file.clone(), row.path.clone());
                    move |cx| move_item(&file, &path, index, true, cx)
                }))
                .child(item_button(
                    &id,
                    index,
                    "down",
                    MOVE_DOWN_TEXT,
                    index + 1 >= count,
                    {
                        let (file, path) = (file.clone(), row.path.clone());
                        move |cx| move_item(&file, &path, index, false, cx)
                    },
                )),
        );
        if let Some(note) = RowNotes::get(&format!("{}.#{index}", row.path), cx) {
            card = card.child(Label::new(note).size(LabelSize::Small).color(Color::Error));
        }
        if let Some(info) = RowNotes::info(&format!("{}.#{index}", row.path), cx) {
            card = card.child(Label::new(info).size(LabelSize::Small).color(Color::Muted));
        }
        block = block.child(card);
    }
    let add = {
        let (file, path, item) = (file.clone(), row.path.clone(), item.to_vec());
        Button::new(SharedString::from(format!("{id}-add")), ADD_TEXT)
            .label_size(LabelSize::Small)
            .on_click(move |_, _, cx| add_item(&file, &path, &item, cx))
    };
    block.child(add).into_any_element()
}

fn item_button(
    id: &SharedString,
    index: usize,
    name: &str,
    text: &'static str,
    disabled: bool,
    on_click: impl Fn(&mut App) + 'static,
) -> Button {
    Button::new(SharedString::from(format!("{id}-{index}-{name}")), text)
        .label_size(LabelSize::Small)
        .disabled(disabled)
        .on_click(move |_, _, cx| on_click(cx))
}
