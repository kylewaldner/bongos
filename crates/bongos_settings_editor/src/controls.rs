//! The value controls of a row, and the staging every change goes through. A change only edits
//! the draft of the shared [`EditorFile`]: nothing here writes the file or touches the settings
//! store.

use std::hash::{Hash, Hasher};
use std::rc::Rc;

use bongos_settings_model::{Choice, Control, Draft, SettingPath, Staged};
use editor::{Editor, EditorEvent};
use gpui::{AnyElement, App, ElementId, Entity, SharedString, Window};
use serde_json::{Number, Value};
use ui::{
    Button, Checkbox, Clickable as _, Color, ContextMenu, DropdownMenu, DropdownStyle,
    IconPosition, Label, LabelCommon as _, LabelSize, Switch, ToggleState, prelude::*,
};

use crate::editor_file::EditorFile;
use crate::view::RowDisplay;
use crate::{choices, pickers};

/// The text of the button that stages `Remove` for a row.
pub const RESET_TEXT: &str = "Reset to default";

/// The text of the button that stages `Remove` for an unknown key.
pub const REMOVE_TEXT: &str = "Remove";

/// The mark a row shows while an edit is staged for it.
pub const MODIFIED_TEXT: &str = "Modified";

/// Why typed text was refused. Nothing is staged for a refused input.
#[derive(Clone, Debug, PartialEq)]
pub enum InputError {
    NotANumber,
    NotAnInteger,
    BelowMin(f64),
    AboveMax(f64),
}

impl InputError {
    pub fn message(&self) -> String {
        match self {
            InputError::NotANumber => "Not a number".to_string(),
            InputError::NotAnInteger => "Not a whole number".to_string(),
            InputError::BelowMin(min) => format!("Below the minimum of {}", number_text(*min)),
            InputError::AboveMax(max) => format!("Above the maximum of {}", number_text(*max)),
        }
    }
}

fn number_text(number: f64) -> String {
    if number.fract() == 0.0 && number.abs() < 1e15 {
        format!("{}", number as i64)
    } else {
        format!("{number}")
    }
}

/// The range a number row accepts, as text, or none for an unbounded one.
pub fn range_text(min: Option<f64>, max: Option<f64>) -> Option<String> {
    match (min, max) {
        (Some(min), Some(max)) => Some(format!(
            "Range: {} to {}",
            number_text(min),
            number_text(max)
        )),
        (Some(min), None) => Some(format!("Minimum: {}", number_text(min))),
        (None, Some(max)) => Some(format!("Maximum: {}", number_text(max))),
        (None, None) => None,
    }
}

/// Parses typed text as a number within the range, or says why it is refused.
pub fn parse_number(
    text: &str,
    integer: bool,
    min: Option<f64>,
    max: Option<f64>,
) -> Result<Value, InputError> {
    let text = text.trim();
    let parsed: f64 = text.parse().map_err(|_| InputError::NotANumber)?;
    if !parsed.is_finite() {
        return Err(InputError::NotANumber);
    }
    if integer && parsed.fract() != 0.0 {
        return Err(InputError::NotAnInteger);
    }
    if let Some(min) = min
        && parsed < min
    {
        return Err(InputError::BelowMin(min));
    }
    if let Some(max) = max
        && parsed > max
    {
        return Err(InputError::AboveMax(max));
    }
    if integer {
        let value: i64 = text.parse().unwrap_or_else(|_| parsed as i64);
        Ok(Value::from(value))
    } else {
        Number::from_f64(parsed)
            .map(Value::Number)
            .ok_or(InputError::NotANumber)
    }
}

/// Stages `staged` for `path`. Staging the file's own value clears the staged entry.
pub fn stage(file: &Entity<EditorFile>, path: &SettingPath, staged: Staged, cx: &mut App) {
    file.update(cx, |file, cx| {
        crate::nested::stage(&mut file.draft, path.clone(), staged);
        cx.notify();
    });
}

/// Stages `value` for `path`.
pub fn set_value(file: &Entity<EditorFile>, path: &SettingPath, value: Value, cx: &mut App) {
    stage(file, path, Staged::Set(value), cx);
}

/// Stages the removal of `path`, so the row falls back to its default.
pub fn reset(file: &Entity<EditorFile>, path: &SettingPath, cx: &mut App) {
    stage(file, path, Staged::Remove, cx);
}

/// The Remove action of an unknown key. It stages only when called.
pub fn remove_unknown(file: &Entity<EditorFile>, path: &SettingPath, cx: &mut App) {
    stage(file, path, Staged::Remove, cx);
}

/// Takes back a staged edit.
pub fn undo(file: &Entity<EditorFile>, path: &SettingPath, cx: &mut App) {
    file.update(cx, |file, cx| {
        file.draft.unstage(path);
        cx.notify();
    });
}

/// Whether an edit is staged for `path`.
pub fn is_modified(draft: &Draft, path: &SettingPath) -> bool {
    draft.staged.contains_key(path)
}

/// Whether "Reset to default" is offered: while the file (or a staged value) holds a value.
pub fn can_reset(draft: &Draft, path: &SettingPath) -> bool {
    draft.effective(path, None).is_some()
}

/// Stages a dropdown choice.
pub fn select_choice(file: &Entity<EditorFile>, path: &SettingPath, choice: &Choice, cx: &mut App) {
    set_value(file, path, Value::String(choice.value.clone()), cx);
}

/// Stages the list with `choice` switched on or off.
pub fn toggle_choice(
    file: &Entity<EditorFile>,
    path: &SettingPath,
    choice: &Choice,
    on: bool,
    default: Option<&Value>,
    cx: &mut App,
) {
    let mut items = match file.read(cx).draft.effective(path, default) {
        Some(Value::Array(items)) => items,
        _ => Vec::new(),
    };
    let value = Value::String(choice.value.clone());
    items.retain(|item| item != &value);
    if on {
        items.push(value);
    }
    set_value(file, path, Value::Array(items), cx);
}

/// Stages the text typed in a number, text, path or run-time dropdown control. A number outside
/// its range is refused and nothing is staged.
pub fn apply_input(
    file: &Entity<EditorFile>,
    path: &SettingPath,
    control: &Control,
    text: &str,
    cx: &mut App,
) -> Result<(), InputError> {
    let value = match control {
        Control::Number { integer, min, max } => parse_number(text, *integer, *min, *max)?,
        _ => Value::String(text.to_string()),
    };
    set_value(file, path, value, cx);
    Ok(())
}

/// The value an alternative of a variant starts from when picked.
pub fn variant_start(control: &Control) -> Value {
    match control {
        Control::Switch => Value::Bool(false),
        Control::Number { min, .. } => Value::from(min.unwrap_or(0.0) as i64),
        Control::Dropdown(choices) => choices
            .first()
            .map(|choice| Value::String(choice.value.clone()))
            .unwrap_or(Value::Null),
        Control::MultiSelect(_) | Control::List { .. } => Value::Array(Vec::new()),
        Control::Keyed { .. } | Control::Group(_) => Value::Object(Default::default()),
        _ => Value::String(String::new()),
    }
}

/// Stages the start value of the picked alternative of a variant.
pub fn select_variant(
    file: &Entity<EditorFile>,
    path: &SettingPath,
    control: &Control,
    cx: &mut App,
) {
    set_value(file, path, variant_start(control), cx);
}

/// The alternative of a variant that `value` has the shape of.
pub fn variant_shape(variants: &[(Choice, Control)], value: Option<&Value>) -> Option<usize> {
    let value = value?;
    variants
        .iter()
        .position(|(_, control)| match (value, control) {
            (Value::Bool(_), Control::Switch) => true,
            (Value::Number(_), Control::Number { .. }) => true,
            (Value::String(text), Control::Dropdown(choices)) => {
                choices.iter().any(|c| &c.value == text)
            }
            (Value::String(_), Control::Text { .. } | Control::Path { .. }) => true,
            (Value::Array(_), Control::MultiSelect(_) | Control::List { .. }) => true,
            (Value::Object(_), Control::Keyed { .. } | Control::Group(_)) => true,
            _ => false,
        })
}

/// The text a typed control shows for `value`: a string as it is, anything else as JSON.
pub fn input_text(value: Option<&Value>) -> String {
    match value {
        None => String::new(),
        Some(Value::String(text)) => text.clone(),
        Some(other) => serde_json::to_string(other).unwrap_or_default(),
    }
}

/// The control of a row, drawn with the `ui` components.
pub fn render_control(
    row: &RowDisplay,
    file: &Entity<EditorFile>,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let id: SharedString = format!("row-{}", row.path).into();
    render_value(&row.control, row, file, id, window, cx)
}

fn render_value(
    control: &Control,
    row: &RowDisplay,
    file: &Entity<EditorFile>,
    id: SharedString,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let path = row.path.clone();
    match control {
        Control::Switch => {
            let state = if row.current == Some(Value::Bool(true)) {
                ToggleState::Selected
            } else {
                ToggleState::Unselected
            };
            let file = file.clone();
            Switch::new(id, state)
                .on_click(move |state, _, cx| {
                    set_value(
                        &file,
                        &path,
                        Value::Bool(*state == ToggleState::Selected),
                        cx,
                    );
                })
                .into_any_element()
        }
        Control::Dropdown(choices) => {
            dropdown(choices, row.current.as_ref(), file, &path, id, window, cx)
        }
        Control::MultiSelect(choices) => {
            let selected: Vec<&Value> = match &row.current {
                Some(Value::Array(items)) => items.iter().collect(),
                _ => Vec::new(),
            };
            let default = row.current.clone();
            let mut list = v_flex().gap_1();
            for (index, choice) in choices.iter().enumerate() {
                let on = selected.contains(&&Value::String(choice.value.clone()));
                let file = file.clone();
                let path = path.clone();
                let choice_for_click = choice.clone();
                let default = default.clone();
                list = list.child(
                    Checkbox::new(
                        SharedString::from(format!("{id}-{index}")),
                        if on {
                            ToggleState::Selected
                        } else {
                            ToggleState::Unselected
                        },
                    )
                    .label(choice.label.clone())
                    .on_click(move |state, _, cx| {
                        toggle_choice(
                            &file,
                            &path,
                            &choice_for_click,
                            *state == ToggleState::Selected,
                            default.as_ref(),
                            cx,
                        );
                    }),
                );
            }
            list.into_any_element()
        }
        Control::Number { integer, min, max } => {
            let editor = input_editor(control, row, file, &id, window, cx);
            let typed = editor.read(cx).text(cx);
            let mut block = v_flex().gap_0p5().child(editor);
            if let Some(range) = range_text(*min, *max) {
                block = block.child(Label::new(range).size(LabelSize::Small).color(Color::Muted));
            }
            if !typed.trim().is_empty()
                && let Err(error) = parse_number(&typed, *integer, *min, *max)
            {
                block = block.child(
                    Label::new(format!("{}, not staged", error.message()))
                        .size(LabelSize::Small)
                        .color(Color::Error),
                );
            }
            block.into_any_element()
        }
        Control::Text { .. } => {
            input_editor(control, row, file, &id, window, cx).into_any_element()
        }
        Control::Path { folder } => pickers::render_path(*folder, row, file, id, window, cx),
        Control::RuntimeDropdown(from) => {
            choices::render_runtime_dropdown(*from, row, file, id, window, cx)
        }
        Control::Variant(variants) => {
            let selected = variant_shape(variants, row.current.as_ref());
            let label = selected
                .map(|index| variants[index].0.label.clone())
                .unwrap_or_else(|| "Choose a shape".to_string());
            let menu = {
                let file = file.clone();
                let path = path.clone();
                let variants = variants.clone();
                let shape_id = SharedString::from(format!("{id}-shape"));
                let version = (
                    selected,
                    variants
                        .iter()
                        .map(|(choice, _)| choice.label.clone())
                        .collect::<Vec<_>>(),
                );
                cached_menu(&shape_id, version, window, cx, move |mut menu, _, _| {
                    for (index, (choice, sub)) in variants.iter().enumerate() {
                        let file = file.clone();
                        let path = path.clone();
                        let sub = sub.clone();
                        menu = menu.toggleable_entry(
                            choice.label.clone(),
                            selected == Some(index),
                            IconPosition::End,
                            None,
                            move |window, cx| {
                                select_variant(&file, &path, &sub, cx);
                                give_focus_back(window, cx);
                            },
                        );
                    }
                    menu
                })
            };
            let mut block = v_flex().gap_1().child(
                DropdownMenu::new(SharedString::from(format!("{id}-shape")), label, menu)
                    .style(DropdownStyle::Subtle),
            );
            if let Some(index) = selected {
                block = block.child(render_value(
                    &variants[index].1,
                    row,
                    file,
                    format!("{id}-sub").into(),
                    window,
                    cx,
                ));
            }
            block.into_any_element()
        }
        Control::List { item } => crate::list_editor::render_list(item, row, file, id, window, cx),
        Control::Keyed { keys, value } => {
            crate::keyed_editor::render_keyed(keys, value, row, file, id, window, cx)
        }
        Control::Group(_) => Label::new("Edit in settings.json")
            .size(LabelSize::Small)
            .color(Color::Muted)
            .into_any_element(),
        Control::Unsupported(reason) => Label::new(format!("Not editable here: {reason}"))
            .size(LabelSize::Small)
            .color(Color::Muted)
            .into_any_element(),
    }
}

/// The focus handle of the page the controls are on, set by the page.
pub(crate) struct PageFocus(pub gpui::FocusHandle);

impl gpui::Global for PageFocus {}

/// A menu is dropped when a choice is taken, and the focus it held goes with it, which leaves the
/// window with no focus path: no shortcut or command works until something is clicked. Hand the
/// focus back to the page once the menu is gone.
pub(crate) fn give_focus_back(window: &mut Window, cx: &mut App) {
    let Some(page) = cx.try_global::<PageFocus>().map(|page| page.0.clone()) else {
        return;
    };
    window.defer(cx, move |window, cx| window.focus(&page, cx));
}

/// The menu of a dropdown, built once for each `version` of what it shows. A [`ContextMenu`]
/// asks the window to redraw when it is made, so one made while drawing would keep the page
/// redrawing for ever, and with every setting on it a redraw is slow enough to starve the input.
pub(crate) fn cached_menu(
    id: &SharedString,
    version: impl Hash,
    window: &mut Window,
    cx: &mut App,
    build: impl FnOnce(ContextMenu, &mut Window, &mut Context<ContextMenu>) -> ContextMenu,
) -> Entity<ContextMenu> {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    version.hash(&mut hasher);
    let key = SharedString::from(format!("{id}-menu-{:x}", hasher.finish()));
    window.use_keyed_state((ElementId::from(key), "menu"), cx, move |window, cx| {
        ContextMenu::new(window, cx, build)
    })
}

pub(crate) fn dropdown(
    choices: &[Choice],
    current: Option<&Value>,
    file: &Entity<EditorFile>,
    path: &SettingPath,
    id: SharedString,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let selected = match current {
        Some(Value::String(text)) => choices.iter().position(|choice| &choice.value == text),
        _ => None,
    };
    let label = match selected {
        Some(index) => choices[index].label.clone(),
        None => match current {
            Some(raw) => input_text(Some(raw)),
            None => "Choose".to_string(),
        },
    };
    let menu = {
        let choices = choices.to_vec();
        let file = file.clone();
        let path = path.clone();
        let version = (
            selected,
            choices
                .iter()
                .map(|choice| (choice.value.clone(), choice.label.clone()))
                .collect::<Vec<_>>(),
        );
        cached_menu(&id, version, window, cx, move |mut menu, _, _| {
            for (index, choice) in choices.into_iter().enumerate() {
                let file = file.clone();
                let path = path.clone();
                menu = menu.toggleable_entry(
                    choice.label.clone(),
                    selected == Some(index),
                    IconPosition::End,
                    None,
                    move |window, cx| {
                        select_choice(&file, &path, &choice, cx);
                        give_focus_back(window, cx);
                    },
                );
            }
            menu
        })
    };
    DropdownMenu::new(id, label, menu)
        .style(DropdownStyle::Subtle)
        .into_any_element()
}

/// Whether an edit of an input editor to `text` is staged. Not when the text is what the draft
/// already holds, nor when the row is unset and the text is the default it shows.
pub(crate) fn should_stage_edit(
    text: &str,
    current: Option<&Value>,
    spec_default: Option<&Value>,
) -> bool {
    if text == input_text(current) {
        return false;
    }
    !(current.is_none() && spec_default.is_some() && text == input_text(spec_default))
}

/// A single-line editor that stages what is typed. It starts with the row's current value, which
/// for a row with a problem is the raw value of the file; nothing is staged until the user edits.
pub(crate) fn input_editor(
    control: &Control,
    row: &RowDisplay,
    file: &Entity<EditorFile>,
    id: &SharedString,
    window: &mut Window,
    cx: &mut App,
) -> Entity<Editor> {
    let shown = input_text(row.current.as_ref());
    let editor = window.use_keyed_state((ElementId::from(id.clone()), "editor"), cx, {
        let shown = shown.clone();
        let control = control.clone();
        let file = file.clone();
        let path = row.path.clone();
        // The default an unset row shows: putting it into the editor is not an edit. Taken from
        // the spec, not from the row at creation, since a reset or a reload can unset the row later.
        let spec_default: Option<Value> = row
            .default_value
            .as_deref()
            .and_then(|text| serde_json::from_str(text).ok());
        move |window, cx| {
            let mut editor = Editor::single_line(window, cx);
            editor.set_text(shown, window, cx);
            let control = Rc::new(control);
            cx.subscribe_self(move |editor: &mut Editor, event: &EditorEvent, cx| {
                if !matches!(event, EditorEvent::Edited { .. }) {
                    return;
                }
                let text = editor.text(cx);
                let current = crate::nested::current_value(&file.read(cx).draft, &path);
                if !should_stage_edit(&text, current.as_ref(), spec_default.as_ref()) {
                    return;
                }
                let _ = apply_input(&file, &path, &control, &text, cx);
            })
            .detach();
            editor
        }
    });
    // Follow a change made elsewhere (a reset, a reload) unless the user is typing. Only a change
    // of the shown text is followed: a text the editor cannot hold as given (one with a line
    // break, say) would otherwise be set again after every draw, and the draws would never stop.
    let last_shown = window.use_keyed_state((ElementId::from(id.clone()), "shown"), cx, {
        let shown = shown.clone();
        move |_, _| shown
    });
    let changed = *last_shown.read(cx) != shown;
    if changed {
        last_shown.update(cx, |last, _| *last = shown.clone());
    }
    let focused = editor.read(cx).is_focused(window);
    if changed && !focused && editor.read(cx).text(cx) != shown {
        let weak = editor.downgrade();
        window.defer(cx, move |window, cx| {
            weak.update(cx, |editor, cx| editor.set_text(shown, window, cx))
                .ok();
        });
    }
    editor
}

/// The "Reset to default" button of a row.
pub fn reset_button(row: &RowDisplay, file: &Entity<EditorFile>) -> Button {
    let file = file.clone();
    let path = row.path.clone();
    Button::new(format!("reset-{}", row.path), RESET_TEXT)
        .label_size(LabelSize::Small)
        .on_click(move |_, _, cx| reset(&file, &path, cx))
}
