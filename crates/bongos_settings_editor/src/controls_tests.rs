use std::path::Path;
use std::sync::Arc;

use bongos_settings_model::{Choice, Control, Draft, SettingPath, Staged};
use fs::{FakeFs, Fs};
use gpui::{Entity, TestAppContext};
use serde_json::{Value, json};

use crate::controls::{self, InputError};
use crate::{EditorFile, view_model};

fn schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "wrap": { "type": "boolean", "x-label": "Wrap", "x-section": "Editor" },
            "ui_font_size": {
                "type": "integer", "minimum": 6, "maximum": 100,
                "x-label": "UI font size", "x-section": "Editor"
            },
            "theme_name": { "type": "string", "x-label": "Theme name", "x-section": "Editor" }
        }
    })
}

fn path(key: &str) -> SettingPath {
    SettingPath::keys(&[key])
}

fn choice(value: &str) -> Choice {
    Choice {
        value: value.to_string(),
        label: value.to_uppercase(),
    }
}

/// A staged copy of `text` under a path no other test uses.
fn file_with(name: &str, text: &str, cx: &mut TestAppContext) -> Entity<EditorFile> {
    let file = cx.update(|cx| EditorFile::shared(Path::new(name), cx));
    file.update(cx, |file, _| {
        file.draft = Draft::new(text.to_string());
        file.loaded = true;
    });
    file
}

fn staged(file: &Entity<EditorFile>, key: &str, cx: &mut TestAppContext) -> Option<Staged> {
    file.read_with(cx, |file, _| file.draft.staged.get(&path(key)).cloned())
}

fn row_of(file: &Entity<EditorFile>, label: &str, cx: &mut TestAppContext) -> crate::RowDisplay {
    let draft = file.read_with(cx, |file, _| file.draft.clone());
    view_model(&schema(), &json!({ "ui_font_size": 16 }), &draft)
        .row(label)
        .expect("the row exists")
        .clone()
}

#[gpui::test]
async fn each_control_kind_stages_the_right_value(cx: &mut TestAppContext) {
    let file = file_with("/controls-kinds/settings.json", "{}", cx);
    let model = row_of(&file, "Wrap", cx);
    assert_eq!(model.control, Control::Switch);
    assert!(matches!(
        row_of(&file, "UI font size", cx).control,
        Control::Number { .. }
    ));

    cx.update(|cx| {
        controls::set_value(&file, &path("wrap"), json!(true), cx);
        let number = Control::Number {
            integer: true,
            min: Some(6.0),
            max: Some(100.0),
        };
        controls::apply_input(&file, &path("ui_font_size"), &number, "20", cx).unwrap();
        controls::select_choice(&file, &path("dropdown"), &choice("dark"), cx);
        controls::toggle_choice(&file, &path("multi"), &choice("a"), true, None, cx);
        controls::toggle_choice(&file, &path("multi"), &choice("b"), true, None, cx);
        controls::toggle_choice(&file, &path("multi"), &choice("a"), false, None, cx);
        let text = Control::Text { kind: None };
        controls::apply_input(&file, &path("theme_name"), &text, "One Dark", cx).unwrap();
        controls::select_variant(&file, &path("variant"), &Control::Text { kind: None }, cx);
    });
    assert_eq!(staged(&file, "wrap", cx), Some(Staged::Set(json!(true))));
    assert_eq!(
        staged(&file, "ui_font_size", cx),
        Some(Staged::Set(json!(20)))
    );
    assert_eq!(
        staged(&file, "dropdown", cx),
        Some(Staged::Set(json!("dark")))
    );
    assert_eq!(staged(&file, "multi", cx), Some(Staged::Set(json!(["b"]))));
    assert_eq!(
        staged(&file, "theme_name", cx),
        Some(Staged::Set(json!("One Dark")))
    );
    assert_eq!(staged(&file, "variant", cx), Some(Staged::Set(json!(""))));
    let wrap = row_of(&file, "Wrap", cx);
    assert!(wrap.modified);
    assert_eq!(wrap.current, Some(json!(true)));
}

#[gpui::test]
async fn an_out_of_range_number_is_refused_and_not_staged(cx: &mut TestAppContext) {
    let file = file_with(
        "/controls-range/settings.json",
        r#"{ "ui_font_size": 12 }"#,
        cx,
    );
    let number = Control::Number {
        integer: true,
        min: Some(6.0),
        max: Some(100.0),
    };
    let key = path("ui_font_size");
    cx.update(|cx| {
        assert_eq!(
            controls::apply_input(&file, &key, &number, "5", cx),
            Err(InputError::BelowMin(6.0))
        );
        assert_eq!(
            controls::apply_input(&file, &key, &number, "101", cx),
            Err(InputError::AboveMax(100.0))
        );
        assert_eq!(
            controls::apply_input(&file, &key, &number, "abc", cx),
            Err(InputError::NotANumber)
        );
        assert_eq!(
            controls::apply_input(&file, &key, &number, "7.5", cx),
            Err(InputError::NotAnInteger)
        );
    });
    assert_eq!(staged(&file, "ui_font_size", cx), None);
    assert_eq!(
        controls::range_text(Some(6.0), Some(100.0)).as_deref(),
        Some("Range: 6 to 100")
    );
    assert!(!row_of(&file, "UI font size", cx).modified);
}

#[gpui::test]
async fn reset_stages_remove_while_the_file_holds_a_value(cx: &mut TestAppContext) {
    let file = file_with("/controls-reset/settings.json", r#"{ "wrap": true }"#, cx);
    assert!(row_of(&file, "Wrap", cx).can_reset);
    assert!(!row_of(&file, "UI font size", cx).can_reset);
    cx.update(|cx| controls::reset(&file, &path("wrap"), cx));
    assert_eq!(staged(&file, "wrap", cx), Some(Staged::Remove));
    let wrap = row_of(&file, "Wrap", cx);
    assert!(wrap.modified);
    assert!(!wrap.can_reset);
}

#[gpui::test]
async fn removing_an_unknown_key_stages_only_when_clicked(cx: &mut TestAppContext) {
    let file = file_with(
        "/controls-unknown/settings.json",
        r#"{ "mystery": [1] }"#,
        cx,
    );
    let model = |cx: &mut TestAppContext| {
        let draft = file.read_with(cx, |file, _| file.draft.clone());
        view_model(&schema(), &json!({}), &draft)
    };
    let before = model(cx);
    assert_eq!(before.unknown_keys, ["mystery: [1]"]);
    assert!(!before.unknown_entries[0].removed);
    assert_eq!(staged(&file, "mystery", cx), None);

    cx.update(|cx| controls::remove_unknown(&file, &path("mystery"), cx));
    assert_eq!(staged(&file, "mystery", cx), Some(Staged::Remove));
    assert!(model(cx).unknown_entries[0].removed);
}

#[gpui::test]
async fn a_problem_row_keeps_its_raw_value_until_changed(cx: &mut TestAppContext) {
    let file = file_with(
        "/controls-problem/settings.json",
        r#"{ "ui_font_size": "big" }"#,
        cx,
    );
    let row = row_of(&file, "UI font size", cx);
    assert_eq!(row.current, Some(json!("big")));
    assert_eq!(row.problem.as_deref(), Some("wrong type: \"big\""));
    assert_eq!(controls::input_text(row.current.as_ref()), "big");
    assert!(!row.modified);
    assert!(file.read_with(cx, |file, _| file.draft.staged.is_empty()));

    let number = Control::Number {
        integer: true,
        min: Some(6.0),
        max: Some(100.0),
    };
    cx.update(|cx| {
        controls::apply_input(&file, &path("ui_font_size"), &number, "4", cx).unwrap_err();
    });
    assert_eq!(
        row_of(&file, "UI font size", cx).current,
        Some(json!("big"))
    );
    cx.update(|cx| {
        controls::apply_input(&file, &path("ui_font_size"), &number, "14", cx).unwrap();
    });
    assert_eq!(row_of(&file, "UI font size", cx).current, Some(json!(14)));
}

#[gpui::test]
async fn changing_back_to_the_file_value_clears_the_mark(cx: &mut TestAppContext) {
    let file = file_with("/controls-back/settings.json", r#"{ "wrap": false }"#, cx);
    cx.update(|cx| controls::set_value(&file, &path("wrap"), json!(true), cx));
    assert!(row_of(&file, "Wrap", cx).modified);
    cx.update(|cx| controls::set_value(&file, &path("wrap"), json!(false), cx));
    assert_eq!(staged(&file, "wrap", cx), None);
    assert!(!row_of(&file, "Wrap", cx).modified);

    cx.update(|cx| controls::reset(&file, &path("wrap"), cx));
    assert!(row_of(&file, "Wrap", cx).modified);
    cx.update(|cx| controls::set_value(&file, &path("wrap"), json!(false), cx));
    assert!(!row_of(&file, "Wrap", cx).modified);
}

#[gpui::test]
async fn staging_writes_nothing_to_the_file(cx: &mut TestAppContext) {
    let original = r#"{ "wrap": false, "mystery": 1 }"#;
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree("/controls-write", json!({ "settings.json": original }))
        .await;
    let settings_path = Path::new("/controls-write/settings.json");
    let file = cx.update(|cx| EditorFile::shared(settings_path, cx));
    let dyn_fs: Arc<dyn Fs> = fs.clone();
    let reload = file.update(cx, |file, cx| file.reload(dyn_fs, cx));
    reload.await;

    cx.update(|cx| {
        controls::set_value(&file, &path("wrap"), json!(true), cx);
        controls::reset(&file, &path("wrap"), cx);
        controls::remove_unknown(&file, &path("mystery"), cx);
        controls::set_value(&file, &path("theme_name"), json!("x"), cx);
    });
    cx.run_until_parked();
    assert_eq!(file.read_with(cx, |file, _| file.draft.staged.len()), 3);
    assert_eq!(fs.load(settings_path).await.unwrap(), original);
    assert_eq!(
        file.read_with(cx, |file, _| file.draft.base.clone()),
        original
    );
}

fn defaults_schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "button": { "type": "boolean", "x-label": "Button", "x-section": "Debugger" },
            "mode": {
                "type": "string", "enum": ["dark", "light"],
                "x-label": "Mode", "x-section": "Debugger"
            },
            "size": {
                "type": "integer", "minimum": 6, "maximum": 100,
                "x-label": "Size", "x-section": "Debugger"
            },
            "name": { "type": "string", "x-label": "Name", "x-section": "Debugger" }
        }
    })
}

fn defaults_row(
    file: &Entity<EditorFile>,
    label: &str,
    cx: &mut TestAppContext,
) -> crate::RowDisplay {
    let draft = file.read_with(cx, |file, _| file.draft.clone());
    let defaults = json!({ "button": true, "mode": "light", "size": 16, "name": "zed" });
    view_model(&defaults_schema(), &defaults, &draft)
        .row(label)
        .expect("the row exists")
        .clone()
}

#[gpui::test]
async fn an_unset_default_on_switch_shows_on_and_one_click_stages_off(cx: &mut TestAppContext) {
    let file = file_with("/controls-default-switch/settings.json", "{}", cx);
    let row = defaults_row(&file, "Button", cx);
    assert_eq!(row.current, Some(json!(true)));
    assert_eq!(row.default_text.as_deref(), Some("default"));
    assert_eq!(row.default_value.as_deref(), Some("true"));
    assert!(!row.modified);
    assert!(!row.can_reset);
    assert_eq!(row.value, None);
    let on = row.current == Some(json!(true));
    cx.update(|cx| controls::set_value(&file, &path("button"), json!(!on), cx));
    assert_eq!(staged(&file, "button", cx), Some(Staged::Set(json!(false))));
}

#[gpui::test]
async fn unset_dropdown_number_and_text_rows_show_their_defaults(cx: &mut TestAppContext) {
    let file = file_with("/controls-default-inputs/settings.json", "{}", cx);
    assert_eq!(
        defaults_row(&file, "Mode", cx).current,
        Some(json!("light"))
    );
    assert_eq!(defaults_row(&file, "Size", cx).current, Some(json!(16)));
    assert_eq!(defaults_row(&file, "Name", cx).current, Some(json!("zed")));
    for label in ["Mode", "Size", "Name"] {
        let row = defaults_row(&file, label, cx);
        assert_eq!(row.value, None);
        assert!(!row.can_reset);
        assert!(!row.modified);
    }
}

#[gpui::test]
async fn a_set_row_shows_the_file_value_not_the_default(cx: &mut TestAppContext) {
    let file = file_with(
        "/controls-default-set/settings.json",
        r#"{ "button": false }"#,
        cx,
    );
    let row = defaults_row(&file, "Button", cx);
    assert_eq!(row.current, Some(json!(false)));
    assert_eq!(row.value.as_deref(), Some("false"));
    assert!(row.can_reset);
}

#[gpui::test]
async fn toggling_a_choice_in_an_unset_multi_select_starts_from_the_default(
    cx: &mut TestAppContext,
) {
    let file = file_with("/controls-default-multi/settings.json", "{}", cx);
    let default = json!(["a", "b"]);
    cx.update(|cx| {
        controls::toggle_choice(
            &file,
            &path("multi"),
            &choice("a"),
            false,
            Some(&default),
            cx,
        )
    });
    assert_eq!(staged(&file, "multi", cx), Some(Staged::Set(json!(["b"]))));
}

#[gpui::test]
async fn showing_defaults_writes_nothing_to_the_draft(cx: &mut TestAppContext) {
    let file = file_with("/controls-default-untouched/settings.json", "{}", cx);
    for label in ["Button", "Mode", "Size", "Name"] {
        defaults_row(&file, label, cx);
    }
    file.read_with(cx, |file, _| {
        assert!(file.draft.staged.is_empty());
        assert_eq!(file.draft.effective(&path("button"), None), None);
    });
}

#[test]
fn an_edit_to_the_shown_default_is_not_staged() {
    let default = json!(16);
    // A row the file set, then reset or reloaded without the key: the draft has no value and the
    // editor follows to the default text.
    assert!(!controls::should_stage_edit("16", None, Some(&default)));
    // A different typed value is staged.
    assert!(controls::should_stage_edit("20", None, Some(&default)));
    // Clearing an unset row's text is the draft's own empty text.
    assert!(!controls::should_stage_edit("", None, Some(&default)));
    // A set row's default text is a real edit.
    assert!(controls::should_stage_edit(
        "16",
        Some(&json!(20)),
        Some(&default)
    ));
    // No default: any text is staged.
    assert!(controls::should_stage_edit("16", None, None));
    // A text default.
    assert!(!controls::should_stage_edit(
        "dark",
        None,
        Some(&json!("dark"))
    ));
}
