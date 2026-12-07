//! The key context of an editor whose buffer is in fundamental mode.

use crate::{Editor, editor_tests::init_test};
use gpui::{KeyContext, TestAppContext, VisualTestContext};
use language::{Language, LanguageConfig, LanguageMatcher};
use project::{FakeFs, Project};
use serde_json::json;
use std::sync::Arc;
use util::path;

#[gpui::test]
async fn test_key_context_of_fundamental_buffer(cx: &mut TestAppContext) {
    init_test(cx, |_| {});
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(path!("/dir"), json!({ "main.kt": "fun main() {}\n" }))
        .await;
    let project = Project::test(fs, [path!("/dir").as_ref()], cx).await;
    project.read_with(cx, |project, _| {
        project.languages().add(Arc::new(Language::new(
            LanguageConfig {
                name: "Kotlin".into(),
                matcher: LanguageMatcher {
                    path_suffixes: vec!["kt".to_string()],
                    ..Default::default()
                },
                ..Default::default()
            },
            None,
        )))
    });
    let buffer = project
        .update(cx, |project, cx| {
            project.open_local_buffer(path!("/dir/main.kt"), cx)
        })
        .await
        .unwrap();
    let (editor, cx) = cx.add_window_view(|window, cx| {
        Editor::for_buffer(buffer.clone(), Some(project.clone()), window, cx)
    });
    let key_context = |cx: &mut VisualTestContext| -> KeyContext {
        editor.update_in(cx, |editor, window, cx| editor.key_context(window, cx))
    };

    let before = key_context(cx);
    assert_eq!(
        before.get("extension").map(|value| value.as_ref()),
        Some("kt")
    );
    assert!(!before.contains("fundamental"));

    project.update(cx, |project, cx| project.set_fundamental(&buffer, true, cx));
    cx.run_until_parked();
    let after = key_context(cx);
    assert!(after.contains("fundamental"));
    assert_eq!(after.get("extension"), None);

    project.update(cx, |project, cx| {
        project.set_fundamental(&buffer, false, cx)
    });
    cx.run_until_parked();
    let off = key_context(cx);
    assert!(!off.contains("fundamental"));
    assert_eq!(off.get("extension").map(|value| value.as_ref()), Some("kt"));
}
