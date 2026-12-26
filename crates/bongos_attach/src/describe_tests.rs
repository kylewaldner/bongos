//! The window and description tools against test workspaces: two panes, a focused editor, a
//! prompt in the minibuffer, a status bar item and a native dialog.

use std::sync::Arc;

use bongos_attach_model::{AttachDescribeOutput, AttachWindowsOutput};
use bongos_mcp_ui::status::{McpSlotCompanion, McpStatus};
use bongos_minibuffer::{Candidate, Session, Source, open};
use editor::{Editor, actions::SelectAll};
use gpui::{
    BorrowAppContext as _, Entity, Focusable as _, PathPromptOptions, TestAppContext,
    VisualTestContext, WindowHandle,
};
use project::Project;
use serde_json::{Value, json};
use settings::SettingsStore;
use workspace::{AppState, MultiWorkspace, SplitDirection, StatusSlot, Workspace};

use super::*;

fn init(cx: &mut TestAppContext) -> Arc<AppState> {
    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        command_palette_hooks::init(cx);
        editor::init(cx);
        bongos_minibuffer::init(cx);
        app_state
    });
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                let minibuffer = content.minibuffer.get_or_insert_default();
                minibuffer.enabled_for = Some(vec!["attach_test".to_string()]);
                minibuffer.style = Some(settings::MinibufferStyleContent::Minibuffer);
            });
        });
    });
    app_state
}

async fn window(cx: &mut TestAppContext) -> (Entity<Workspace>, VisualTestContext) {
    let app_state = init(cx);
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window: WindowHandle<MultiWorkspace> =
        cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    workspace.update_in(&mut cx, |workspace, window, cx| {
        window.focus(&workspace.focus_handle(cx), cx);
    });
    cx.run_until_parked();
    (workspace, cx)
}

fn add_editor(
    workspace: &Entity<Workspace>,
    text: &str,
    cx: &mut VisualTestContext,
) -> Entity<Editor> {
    let editor = workspace.update_in(cx, |workspace, window, cx| {
        let editor = cx.new(|cx| {
            let mut editor = Editor::multi_line(window, cx);
            editor.set_text(text, window, cx);
            editor
        });
        let pane = workspace.active_pane().clone();
        pane.update(cx, |pane, cx| {
            pane.add_item(Box::new(editor.clone()), true, true, None, window, cx)
        });
        window.focus(&editor.focus_handle(cx), cx);
        editor
    });
    cx.run_until_parked();
    editor
}

fn answer(outcome: ToolOutcome) -> Value {
    let content = outcome.expect("the tool answers");
    serde_json::from_str(content[0]["text"].as_str().unwrap()).unwrap()
}

/// Calls the tool from the app, outside any window update, as the server does.
async fn describe_now(cx: &mut TestAppContext) -> AttachDescribeOutput {
    let task = cx.update(|cx| describe(json!({}), cx));
    serde_json::from_value(answer(task.await)).unwrap()
}

#[gpui::test]
async fn windows_lists_every_open_window(cx: &mut TestAppContext) {
    let (_workspace, _vcx) = window(cx).await;
    let task = cx.update(|cx| windows(json!({}), cx));
    let output: AttachWindowsOutput = serde_json::from_value(answer(task.await)).unwrap();
    assert_eq!(output.windows.len(), 1);
    let entry = &output.windows[0];
    assert_eq!(entry.id, cx.windows()[0].window_id().as_u64());
    assert!(entry.width > 0.0 && entry.height > 0.0 && entry.visible);
    assert!(entry.scale >= 1.0);
}

#[gpui::test]
async fn describe_lists_panes_in_workspace_order(cx: &mut TestAppContext) {
    let (workspace, mut vcx) = window(cx).await;
    add_editor(&workspace, "left", &mut vcx);
    workspace.update_in(&mut vcx, |workspace, window, cx| {
        let pane = workspace.active_pane().clone();
        let right = workspace.split_pane(pane, SplitDirection::Right, window, cx);
        let editor = cx.new(|cx| {
            let mut editor = Editor::multi_line(window, cx);
            editor.set_text("right", window, cx);
            editor
        });
        right.update(cx, |pane, cx| {
            pane.add_item(Box::new(editor), true, true, None, window, cx)
        });
        window.focus(&right.focus_handle(cx), cx);
    });
    vcx.run_until_parked();

    let output = describe_now(cx).await;
    assert_eq!(output.panes.len(), 2);
    assert!(output.panes.iter().all(|pane| pane.items.len() == 1));
    assert_eq!(
        output.panes.iter().filter(|pane| pane.active).count(),
        1,
        "{output:?}"
    );
    let active = output.panes.iter().position(|pane| pane.active).unwrap();
    assert_eq!(active, 1);
    assert!(output.panes[1].focused && !output.panes[0].focused);
    let item = &output.panes[0].items[0];
    assert_eq!(item.kind, "buffer");
    assert!(item.major_mode.is_some());
    assert_eq!(
        output.editor.unwrap().visible_lines,
        vec!["1: right".to_string()]
    );
}

#[gpui::test]
async fn describe_reads_the_focused_editor(cx: &mut TestAppContext) {
    let (workspace, mut vcx) = window(cx).await;
    let editor = add_editor(&workspace, "alpha\nbeta\ngamma", &mut vcx);

    let output = describe_now(cx).await;
    let described = output.editor.unwrap();
    assert_eq!(
        described.visible_lines,
        ["1: alpha", "2: beta", "3: gamma"].map(String::from)
    );
    assert_eq!(described.cursors.len(), 1);
    // `set_text` leaves the cursor at the end.
    assert_eq!(
        (described.cursors[0].row, described.cursors[0].column),
        (3, 6)
    );
    assert_eq!(described.selection, None);

    editor.update_in(&mut vcx, |editor, window, cx| {
        editor.select_all(&SelectAll, window, cx)
    });
    let described = describe_now(cx).await.editor.unwrap();
    assert_eq!(
        (described.cursors[0].row, described.cursors[0].column),
        (3, 6)
    );
    assert_eq!(described.selection.as_deref(), Some("alpha\nbeta\ngamma"));
}

#[gpui::test]
async fn describe_reads_the_minibuffer_prompt(cx: &mut TestAppContext) {
    let (workspace, mut vcx) = window(cx).await;
    let session = Session::completing_read("attach_test", "Pick: ")
        .source(Source::Fixed(vec![Candidate::text("one")]))
        .no_history();
    let handle = workspace.update_in(&mut vcx, |workspace, window, cx| {
        open(workspace, session, window, cx)
    });
    vcx.run_until_parked();
    vcx.update(|window, cx| handle.set_input("on", window, cx));
    vcx.run_until_parked();

    let output = describe_now(cx).await;
    assert_eq!(output.minibuffer.prompt.as_deref(), Some("Pick: "));
    assert_eq!(output.minibuffer.input.as_deref(), Some("on"));

    vcx.update(|window, cx| handle.close(window, cx));
    vcx.run_until_parked();
    let output = describe_now(cx).await;
    assert_eq!(output.minibuffer.prompt, None);
    assert_eq!(output.minibuffer.input, None);
}

#[gpui::test]
async fn describe_reads_the_status_bar_slots(cx: &mut TestAppContext) {
    let (workspace, mut vcx) = window(cx).await;
    cx.update(|cx| McpSlotCompanion::set(Some("MCP 2".into()), cx));
    workspace.update_in(&mut vcx, |workspace, window, cx| {
        let status = cx.new(|cx| McpStatus::for_service(None, cx));
        workspace.status_bar().update(cx, |bar, cx| {
            bar.add_item(StatusSlot::Mcp, status, window, cx)
        });
    });
    vcx.run_until_parked();

    let output = describe_now(cx).await;
    let slot = output
        .status_bar
        .iter()
        .find(|slot| slot.slot == "Mcp")
        .expect("the MCP slot is listed");
    assert_eq!(slot.text.as_deref(), Some("MCP 2"));
}

#[gpui::test]
async fn describe_says_only_that_a_native_dialog_is_open(cx: &mut TestAppContext) {
    let (workspace, mut vcx) = window(cx).await;
    add_editor(&workspace, "text", &mut vcx);
    let _receiver = cx.update(|cx| {
        cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: None,
        })
    });

    let output = describe_now(cx).await;
    assert!(output.native_dialog_open);
    assert!(output.panes.is_empty() && output.editor.is_none());

    cx.simulate_path_prompt_response(|_| None);
    vcx.run_until_parked();
    let output = describe_now(cx).await;
    assert!(!output.native_dialog_open && output.editor.is_some());
}

#[gpui::test]
async fn a_closed_window_is_not_found(cx: &mut TestAppContext) {
    let task = cx.update(|cx| describe(json!({ "window": 987654321 }), cx));
    assert_eq!(task.await.unwrap_err(), WINDOW_NOT_FOUND);
}
