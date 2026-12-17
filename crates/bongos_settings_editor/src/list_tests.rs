use std::path::{Path, PathBuf};

use bongos_settings_model::{Control, Draft, KeySource, RowSpec, SettingPath, Staged, rows};
use gpui::TestAppContext;
use serde_json::{Value, json};
use settings_content::ui_meta::ChoicesFrom;

use crate::choices::RuntimeChoices;
use crate::keyed_editor::{key_choices, value_rows};
use crate::nested::is_valid_key;
use crate::{EditorFile, controls, list_editor, pickers};

fn schema() -> Value {
    json!({
        "type": "object",
        "additionalProperties": false,
        "properties": {
            "work": {
                "type": "object",
                "properties": {
                    "repositories": {
                        "type": "array",
                        "items": {
                            "type": "object",
                            "properties": {
                                "name": { "type": "string" },
                                "folder": { "type": "string", "x-kind": "folder" }
                            }
                        }
                    },
                    "cross_task_edges": { "type": "boolean" }
                }
            },
            "languages": {
                "type": "object",
                "x-choices-from": "languages",
                "additionalProperties": {
                    "type": "object",
                    "properties": { "tab_size": { "type": "integer" } }
                }
            },
            "profiles": {
                "type": "object",
                "x-choices-from": "profiles",
                "additionalProperties": {
                    "type": "object",
                    "properties": { "theme": { "type": "string" } }
                }
            },
            "aliases": {
                "type": "object",
                "additionalProperties": { "type": "string" }
            }
        }
    })
}

fn spec(keys: &[&str]) -> RowSpec {
    let path = SettingPath::keys(keys);
    rows(&schema(), &json!({}))
        .into_iter()
        .find(|spec| spec.path == path)
        .expect("the row exists")
}

fn item_specs() -> Vec<RowSpec> {
    match spec(&["work", "repositories"]).control {
        Control::List { item } => item,
        other => panic!("not a list: {other:?}"),
    }
}

fn value_specs(key: &str) -> (KeySource, Vec<RowSpec>) {
    match spec(&[key]).control {
        Control::Keyed { keys, value } => (keys, value),
        other => panic!("not keyed: {other:?}"),
    }
}

fn file_with(name: &str, text: &str, cx: &mut TestAppContext) -> gpui::Entity<EditorFile> {
    let file = cx.update(|cx| EditorFile::shared(Path::new(name), cx));
    file.update(cx, |file, _| {
        file.draft = Draft::new(text.to_string());
        file.loaded = true;
    });
    file
}

fn staged_edits(file: &gpui::Entity<EditorFile>, cx: &mut TestAppContext) -> Vec<(String, Staged)> {
    file.read_with(cx, |file, _| {
        file.draft
            .staged
            .iter()
            .map(|(path, staged)| (path.to_string(), staged.clone()))
            .collect()
    })
}

fn rendered(file: &gpui::Entity<EditorFile>, cx: &mut TestAppContext) -> Value {
    let text = file.read_with(cx, |file, _| file.draft.render().expect("renders"));
    serde_json_lenient::from_str(&text).expect("parses")
}

const REPOSITORIES: &str = r#"{
  "work": {
    "repositories": [
      { "name": "a", "folder": "/a" },
      { "name": "b", "folder": "/b" }
    ],
    "cross_task_edges": true
  },
  "other": 1
}"#;

#[gpui::test]
async fn adding_removing_and_moving_entries_each_stage_one_list(cx: &mut TestAppContext) {
    let file = file_with("/list-tests-edit/settings.json", REPOSITORIES, cx);
    let path = SettingPath::keys(&["work", "repositories"]);
    let item = item_specs();
    let a = json!({ "name": "a", "folder": "/a" });
    let b = json!({ "name": "b", "folder": "/b" });
    let repositories = |file: &gpui::Entity<EditorFile>, cx: &mut TestAppContext| {
        let edits = staged_edits(file, cx);
        assert_eq!(edits.len(), 1, "one staged edit: {edits:?}");
        assert_eq!(edits[0].0, "work.repositories");
        match &edits[0].1 {
            Staged::Set(Value::Array(items)) => items.clone(),
            other => panic!("not a staged list: {other:?}"),
        }
    };

    cx.update(|cx| list_editor::add_item(&file, &path, &item, cx));
    assert_eq!(repositories(&file, cx), [a, b.clone(), json!({})]);

    cx.update(|cx| list_editor::remove_item(&file, &path, 0, cx));
    assert_eq!(repositories(&file, cx), [b.clone(), json!({})]);

    cx.update(|cx| list_editor::move_item(&file, &path, 1, true, cx));
    assert_eq!(repositories(&file, cx), [json!({}), b.clone()]);

    cx.update(|cx| list_editor::move_item(&file, &path, 1, false, cx));
    assert_eq!(repositories(&file, cx), [json!({}), b.clone()]);

    let saved = rendered(&file, cx);
    assert_eq!(saved["work"]["repositories"], json!([{}, b]));
    assert_eq!(saved["work"]["cross_task_edges"], json!(true));
    assert_eq!(saved["other"], json!(1));
}

#[gpui::test]
async fn a_language_change_stages_only_that_languages_key(cx: &mut TestAppContext) {
    let file = file_with(
        "/list-tests-language/settings.json",
        r#"{ "languages": { "Kotlin": { "tab_size": 2 }, "Rust": { "tab_size": 4 } } }"#,
        cx,
    );
    let (_, value) = value_specs("languages");
    let map = SettingPath::keys(&["languages"]);
    let draft = file.read_with(cx, |file, _| file.draft.clone());
    let shown = value_rows(&value, &map, "Kotlin", &draft);
    assert_eq!(shown.len(), 1);
    assert_eq!(
        shown[0].path,
        SettingPath::keys(&["languages", "Kotlin", "tab_size"])
    );
    assert_eq!(shown[0].current, Some(json!(2)));

    cx.update(|cx| {
        controls::apply_input(&file, &shown[0].path, &shown[0].control, "8", cx).unwrap();
    });
    assert_eq!(
        staged_edits(&file, cx),
        [(
            "languages.Kotlin.tab_size".to_string(),
            Staged::Set(json!(8))
        )]
    );
    let saved = rendered(&file, cx);
    assert_eq!(saved["languages"]["Kotlin"]["tab_size"], json!(8));
    assert_eq!(saved["languages"]["Rust"]["tab_size"], json!(4));
}

#[gpui::test]
async fn the_profile_picker_lists_the_configured_profiles(cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.set_global(RuntimeChoices {
            profiles: vec!["Work".to_string(), "Focus".to_string()],
            ..Default::default()
        });
    });
    let (keys, _) = value_specs("profiles");
    assert_eq!(keys, KeySource::Runtime(ChoicesFrom::Profiles));
    let choices =
        cx.update(|cx| key_choices(&keys, &RuntimeChoices::read(cx), &["Old".to_string()]));
    let values: Vec<&str> = choices.iter().map(|choice| choice.value.as_str()).collect();
    assert_eq!(values, ["Work", "Focus", "Old"]);
}

#[gpui::test]
async fn a_free_text_key_works_for_a_map_with_no_source(cx: &mut TestAppContext) {
    let file = file_with("/list-tests-free/settings.json", "{}", cx);
    let (keys, value) = value_specs("aliases");
    assert_eq!(keys, KeySource::Free);
    assert!(is_valid_key("my.alias"));
    assert!(!is_valid_key("  "));
    assert!(!is_valid_key("#3"));
    assert!(key_choices(&keys, &RuntimeChoices::default(), &[]).is_empty());

    let map = SettingPath::keys(&["aliases"]);
    let draft = file.read_with(cx, |file, _| file.draft.clone());
    let shown = value_rows(&value, &map, "my.alias", &draft);
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].current, None);
    cx.update(|cx| {
        controls::apply_input(&file, &shown[0].path, &shown[0].control, "ls -la", cx).unwrap();
    });
    assert_eq!(
        rendered(&file, cx),
        json!({ "aliases": { "my.alias": "ls -la" } })
    );
    assert_eq!(staged_edits(&file, cx).len(), 1);
}

#[gpui::test]
async fn hidden_platform_overrides_survive_a_save_byte_for_byte(cx: &mut TestAppContext) {
    let macos = "\"macos\": { \"languages\": { \"Rust\": { \"tab_size\": 8 } }, \"wrap\": true }";
    let nightly = "\"nightly\": { // a comment\n    \"work\": { \"cross_task_edges\": false } }";
    let base = format!(
        "{{\n  // my settings\n  {macos},\n  {nightly},\n  \"languages\": {{ \"Kotlin\": {{ \"tab_size\": 2 }} }},\n}}"
    );
    let file = file_with("/list-tests-overrides/settings.json", &base, cx);
    let (_, value) = value_specs("languages");
    let map = SettingPath::keys(&["languages"]);
    let draft = file.read_with(cx, |file, _| file.draft.clone());
    let shown = value_rows(&value, &map, "Kotlin", &draft);
    cx.update(|cx| {
        controls::apply_input(&file, &shown[0].path, &shown[0].control, "4", cx).unwrap();
        list_editor::add_item(
            &file,
            &SettingPath::keys(&["work", "repositories"]),
            &item_specs(),
            cx,
        );
    });
    let text = file.read_with(cx, |file, _| file.draft.render().expect("renders"));
    assert_ne!(text, base);
    assert!(text.contains("// my settings"));
    assert!(text.contains(macos), "{text}");
    assert!(text.contains(nightly), "{text}");
}

#[gpui::test]
async fn a_list_items_folder_field_uses_the_path_control(cx: &mut TestAppContext) {
    let item = item_specs();
    let folder = item
        .iter()
        .find(|spec| spec.label == "Folder")
        .expect("a folder field");
    assert_eq!(folder.control, Control::Path { folder: true });

    let file = file_with("/list-tests-folder/settings.json", REPOSITORIES, cx);
    let list = SettingPath::keys(&["work", "repositories"]);
    let draft = file.read_with(cx, |file, _| file.draft.clone());
    let row = crate::nested::child_row(folder, &list, crate::nested::index_segment(1), &draft);
    assert_eq!(row.current, Some(json!("/b")));

    // The Browse of the path control stages through the list: one `Set` of the whole list.
    cx.update(|cx| pickers::browse(&file, &row.path, true, pickers::PortalState::new(), cx));
    cx.simulate_path_prompt_response(|options| {
        assert!(options.directories && !options.files);
        Some(vec![PathBuf::from("/picked")])
    });
    cx.run_until_parked();
    assert_eq!(
        staged_edits(&file, cx),
        [(
            "work.repositories".to_string(),
            Staged::Set(json!([
                { "name": "a", "folder": "/a" },
                { "name": "b", "folder": "/picked" }
            ]))
        )]
    );
}

#[gpui::test]
async fn a_folder_string_list_stages_the_whole_list_for_add_remove_and_move(
    cx: &mut TestAppContext,
) {
    let root = json!({
        "type": "object",
        "properties": {
            "folders": {
                "type": "array",
                "items": { "type": "string", "x-kind": "folder" }
            }
        }
    });
    let list = SettingPath::keys(&["folders"]);
    let item = match rows(&root, &json!({}))
        .into_iter()
        .find(|spec| spec.path == list)
        .expect("the row exists")
        .control
    {
        Control::List { item } => item,
        other => panic!("not a list: {other:?}"),
    };
    assert_eq!(item.len(), 1);
    assert_eq!(item[0].control, Control::Path { folder: true });

    let file = file_with(
        "/list-tests-folder-strings/settings.json",
        r#"{ "folders": ["/a", "/b"] }"#,
        cx,
    );
    let folders = |file: &gpui::Entity<EditorFile>, cx: &mut TestAppContext| {
        let edits = staged_edits(file, cx);
        assert_eq!(edits.len(), 1, "one staged edit: {edits:?}");
        assert_eq!(edits[0].0, "folders");
        match &edits[0].1 {
            Staged::Set(Value::Array(items)) => items.clone(),
            other => panic!("not a staged list: {other:?}"),
        }
    };

    cx.update(|cx| list_editor::add_item(&file, &list, &item, cx));
    let added = folders(&file, cx);
    assert_eq!(added.len(), 3);
    assert_eq!(&added[..2], [json!("/a"), json!("/b")]);

    cx.update(|cx| list_editor::remove_item(&file, &list, 0, cx));
    assert_eq!(folders(&file, cx)[0], json!("/b"));
    assert_eq!(folders(&file, cx).len(), 2);

    cx.update(|cx| list_editor::move_item(&file, &list, 1, true, cx));
    let moved = folders(&file, cx);
    assert_eq!(moved[1], json!("/b"));
    assert_eq!(rendered(&file, cx)["folders"][1], json!("/b"));
}
