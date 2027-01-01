//! The prompts mode attaches to a prompts file in a workspace with default settings.

use editor::Editor;
use gpui::{TestAppContext, VisualContext as _, VisualTestContext};
use project::Project;
use workspace::MultiWorkspace;

use super::tests::init_test;

/// A prompts file opened in a workspace with default settings (nothing sets `prompts.enabled`)
/// gets the mode, and its editor carries the `prompts` key context its keys match.
#[gpui::test]
async fn the_mode_attaches_in_a_default_workspace(cx: &mut TestAppContext) {
    let app_state = init_test(cx);
    cx.update(bongos_prompts::init);
    app_state
        .fs
        .as_fake()
        .insert_tree(
            "/dir",
            serde_json::json!({
                "prompts.txt": "=== prompt\nfirst\n===\n",
                "notes.txt": "=== prompt\nfirst\n===\n",
            }),
        )
        .await;
    let project = Project::test(app_state.fs.clone(), ["/dir".as_ref()], cx).await;
    // The language that `main` registers, in the registry of this project.
    bongos_prompts::register_language(
        &project.read_with(cx, |project, _| project.languages().clone()),
    );
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let cx = &mut VisualTestContext::from_window(window.into(), cx);
    let open = |name: &str, cx: &mut VisualTestContext| {
        let buffer = project.update(cx, |project, cx| {
            project.open_local_buffer(format!("/dir/{name}"), cx)
        });
        cx.run_until_parked();
        buffer
    };
    let prompts = open("prompts.txt", cx).await.unwrap();
    let notes = open("notes.txt", cx).await.unwrap();
    let editors: Vec<_> = [prompts, notes]
        .into_iter()
        .map(|buffer| {
            cx.new_window_entity(|window, cx| {
                Editor::for_buffer(buffer, Some(project.clone()), window, cx)
            })
        })
        .collect();
    cx.run_until_parked();
    assert!(
        editors[0].read_with(cx, |editor, _| bongos_prompts::is_attached(editor)),
        "prompts.txt has the mode"
    );
    assert!(
        !editors[1].read_with(cx, |editor, _| bongos_prompts::is_attached(editor)),
        "notes.txt does not"
    );
    assert_eq!(bongos_prompts::KEY_CONTEXT, "prompts");
}
