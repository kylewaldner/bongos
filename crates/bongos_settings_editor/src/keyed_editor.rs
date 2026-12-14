//! Map rows (`languages`, `lsp`, `profiles`, free-key maps): a key picker, then the rows of the
//! selected key's value. Each row stages at its own path (`languages.Kotlin.tab_size`), never
//! the whole map.

use bongos_settings_model::{Choice, Draft, KeySource, PathSegment, RowSpec, SettingPath};
use editor::Editor;
use gpui::{AnyElement, App, ElementId, Entity, SharedString, Window};
use serde_json::Value;
use ui::{
    Button, Clickable as _, Color, DropdownMenu, DropdownStyle, IconPosition, Label,
    LabelCommon as _, LabelSize, prelude::*,
};

use crate::choices::{ChoiceProvider, RuntimeChoices};
use crate::controls;
use crate::editor_file::EditorFile;
use crate::nested::{child_row, current_value, is_valid_key};
use crate::view::RowDisplay;

pub const USE_KEY_TEXT: &str = "Use key";
pub const NO_KEY_TEXT: &str = "Choose a key";

/// The keys the file (or a staged edit) holds in the map at `path`.
pub fn existing_keys(draft: &Draft, path: &SettingPath) -> Vec<String> {
    match current_value(draft, path) {
        Some(Value::Object(map)) => map.keys().cloned().collect(),
        _ => Vec::new(),
    }
}

/// The keys the picker offers: the names of the source, then the keys of the file the source
/// does not name. A map with no source offers only the keys of the file.
pub fn key_choices(
    keys: &KeySource,
    provider: &dyn ChoiceProvider,
    existing: &[String],
) -> Vec<Choice> {
    let mut choices: Vec<Choice> = match keys {
        KeySource::Free => Vec::new(),
        KeySource::Fixed(choices) => choices.clone(),
        KeySource::Runtime(from) => provider
            .names(*from)
            .into_iter()
            .map(|name| Choice {
                value: name.clone(),
                label: name,
            })
            .collect(),
    };
    for key in existing {
        if !choices.iter().any(|choice| &choice.value == key) {
            choices.push(Choice {
                value: key.clone(),
                label: key.clone(),
            });
        }
    }
    choices
}

/// The rows of the value at `key`, each with its own path in the map.
pub fn value_rows(
    value: &[RowSpec],
    map_path: &SettingPath,
    key: &str,
    draft: &Draft,
) -> Vec<RowDisplay> {
    value
        .iter()
        .map(|spec| child_row(spec, map_path, PathSegment::Key(key.to_string()), draft))
        .collect()
}

/// A map row: the key picker, a key input where the source has no list, and the selected value's
/// rows.
pub fn render_keyed(
    keys: &KeySource,
    value: &[RowSpec],
    row: &RowDisplay,
    file: &Entity<EditorFile>,
    id: SharedString,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let existing = existing_keys(&file.read(cx).draft, &row.path);
    let choices = key_choices(keys, &RuntimeChoices::read(cx), &existing);
    let selected_state =
        window.use_keyed_state((ElementId::from(id.clone()), "selected-key"), cx, |_, _| {
            None::<String>
        });
    let selected = selected_state
        .read(cx)
        .clone()
        .or_else(|| existing.first().cloned());

    let label = selected.clone().unwrap_or_else(|| NO_KEY_TEXT.to_string());
    let menu = {
        let selected_state = selected_state.clone();
        let selected = selected.clone();
        let key_id = SharedString::from(format!("{id}-key"));
        let version = (
            selected.clone(),
            choices
                .iter()
                .map(|choice| choice.value.clone())
                .collect::<Vec<_>>(),
        );
        controls::cached_menu(&key_id, version, window, cx, move |mut menu, _, _| {
            for choice in choices {
                let selected_state = selected_state.clone();
                let key = choice.value.clone();
                menu = menu.toggleable_entry(
                    choice.label.clone(),
                    selected.as_deref() == Some(choice.value.as_str()),
                    IconPosition::End,
                    None,
                    move |window, cx| {
                        controls::give_focus_back(window, cx);
                        let key = key.clone();
                        selected_state.update(cx, |state, cx| {
                            *state = Some(key);
                            cx.notify();
                        });
                    },
                );
            }
            menu
        })
    };
    let mut picker = h_flex().gap_2().child(
        DropdownMenu::new(SharedString::from(format!("{id}-key")), label, menu)
            .style(DropdownStyle::Subtle),
    );
    if matches!(keys, KeySource::Free) {
        let input = window.use_keyed_state(
            (ElementId::from(id.clone()), "key-input"),
            cx,
            |window, cx| Editor::single_line(window, cx),
        );
        let typed = input.read(cx).text(cx);
        picker = picker.child(input).child(
            Button::new(SharedString::from(format!("{id}-use-key")), USE_KEY_TEXT)
                .label_size(LabelSize::Small)
                .on_click(move |_, _, cx| {
                    let key = typed.trim().to_string();
                    if is_valid_key(&key) {
                        selected_state.update(cx, |state, cx| {
                            *state = Some(key);
                            cx.notify();
                        });
                    }
                }),
        );
    }
    let mut block = v_flex().gap_1().child(picker);
    if let Some(key) = selected {
        let rows = value_rows(value, &row.path, &key, &file.read(cx).draft);
        let mut values = v_flex().gap_1().pl_4();
        for child in rows {
            let control = controls::render_control(&child, file, window, cx);
            let mut line = h_flex().gap_2().child(control);
            if child.can_reset {
                line = line.child(controls::reset_button(&child, file));
            }
            values = values.child(
                v_flex()
                    .gap_0p5()
                    .child(Label::new(child.label.clone()).size(LabelSize::Small))
                    .child(line),
            );
        }
        block = block.child(values);
    } else {
        block = block.child(
            Label::new("No key chosen yet")
                .size(LabelSize::Small)
                .color(Color::Muted),
        );
    }
    block.into_any_element()
}
