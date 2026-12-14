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
        controls::toggle_choice(&file, &path("multi"), &choice("a"), true, cx);
        controls::toggle_choice(&file, &path("multi"), &choice("b"), true, cx);
        controls::toggle_choice(&file, &path("multi"), &choice("a"), false, cx);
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
