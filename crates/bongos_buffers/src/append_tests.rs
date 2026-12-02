//! Tests of appending to named scratch buffers: order, chunking, undo, cursors, read-only,
//! kill, trim and closed projects.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use editor::{Editor, MultiBufferOffset, actions::MoveToBeginning};
use gpui::{
    BorrowAppContext as _, Entity, Focusable as _, KeyBinding, Keystroke, TestAppContext,
    VisualTestContext, WindowHandle,
};
use language::Buffer;
use project::Project;
use settings::SettingsStore;
use workspace::{AppState, MultiWorkspace, Pane, SplitDirection, Workspace};

use super::{CHUNK_BYTES, TRIM_MARKER};
use crate::api::{self, AppendError, OpenOptions};
use crate::registry::{Origin, ScratchBuffers};

const MIB: usize = 1024 * 1024;

fn init(cx: &mut TestAppContext) -> Arc<AppState> {
    cx.update(|cx| {
        let app_state = AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        command_palette_hooks::init(cx);
        editor::init(cx);
        crate::init(cx);
        app_state
    })
}

fn set_limit_mb(cx: &mut VisualTestContext, limit: u64) {
    cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content
                    .scratch_buffers
                    .get_or_insert_default()
                    .append_limit_mb = Some(limit);
            });
        });
    });
}

/// Opens a window on a new project with no worktrees.
async fn open_window(
    app_state: &Arc<AppState>,
    cx: &mut TestAppContext,
) -> (
    Entity<Workspace>,
    WindowHandle<MultiWorkspace>,
    VisualTestContext,
) {
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window: WindowHandle<MultiWorkspace> =
        cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .expect("the window holds a workspace");
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    workspace.update_in(&mut cx, |workspace, window, cx| {
        window.focus(&workspace.active_pane().read(cx).focus_handle(cx), cx);
    });
    cx.run_until_parked();
    (workspace, window, cx)
}

fn append(
    workspace: &Entity<Workspace>,
    name: &str,
    text: impl Into<String>,
    cx: &mut VisualTestContext,
) -> gpui::Task<Result<(), AppendError>> {
    let text = text.into();
    cx.update(|_, cx| api::append(workspace, name, text, cx))
}

fn buffer(name: &str, cx: &mut VisualTestContext) -> Entity<Buffer> {
    cx.update(|_, cx| {
        ScratchBuffers::global(cx)
            .expect("the registry is installed")
            .read(cx)
            .get(name)
            .expect("the name is live")
            .buffer
            .clone()
    })
}

fn text(name: &str, cx: &mut VisualTestContext) -> String {
    let buffer = buffer(name, cx);
    buffer.read_with(cx, |buffer, _| buffer.text())
}

fn len(name: &str, cx: &mut VisualTestContext) -> usize {
    let buffer = buffer(name, cx);
    buffer.read_with(cx, |buffer, _| buffer.len())
}

fn origin(name: &str, cx: &mut VisualTestContext) -> Origin {
    cx.update(|_, cx| {
        ScratchBuffers::global(cx)
            .expect("the registry is installed")
            .read(cx)
            .get(name)
            .expect("the name is live")
            .origin
    })
}

fn reveal(workspace: &Entity<Workspace>, name: &str, cx: &mut VisualTestContext) -> Entity<Editor> {
    let editor = workspace.update_in(cx, |workspace, window, cx| {
        api::reveal(workspace, name, window, cx).expect("the name is live")
    });
    cx.run_until_parked();
    editor
}

fn open(
    workspace: &Entity<Workspace>,
    name: &str,
    read_only: bool,
    cx: &mut VisualTestContext,
) -> Entity<Buffer> {
    let buffer = workspace.update_in(cx, |workspace, window, cx| {
        api::open(workspace, name, OpenOptions { read_only }, window, cx)
            .expect("a local project opens")
    });
    cx.run_until_parked();
    buffer
}

fn cursor(editor: &Entity<Editor>, cx: &mut VisualTestContext) -> usize {
    editor.update(cx, |editor, cx| {
        let snapshot = editor.display_snapshot(cx);
        editor
            .selections
            .newest::<MultiBufferOffset>(&snapshot)
            .head()
            .0
    })
}

fn move_cursor(editor: &Entity<Editor>, offset: usize, cx: &mut VisualTestContext) {
    editor.update_in(cx, |editor, window, cx| {
        editor.change_selections(Default::default(), window, cx, |selections| {
            selections.select_ranges([MultiBufferOffset(offset)..MultiBufferOffset(offset)])
        })
    });
}

fn undo(editor: &Entity<Editor>, cx: &mut VisualTestContext) {
    editor.update_in(cx, |editor, window, cx| {
        editor.undo(&editor::actions::Undo, window, cx)
    });
    cx.run_until_parked();
}

fn buffer_of(editor: &Entity<Editor>, cx: &mut VisualTestContext) -> Entity<Buffer> {
    editor.read_with(cx, |editor, cx| {
        editor
            .buffer()
            .read(cx)
            .as_singleton()
            .expect("a singleton")
    })
}

#[gpui::test]
async fn concurrent_callers_land_in_call_order_each_contiguous(cx: &mut TestAppContext) {
    let app_state = init(cx);
    let (workspace, _window, mut cx) = open_window(&app_state, cx).await;
    let first = "a".repeat(2 * CHUNK_BYTES + 10);
    let second = "b".repeat(CHUNK_BYTES + 5);
    let third = "c".repeat(7);
    let first_task = append(&workspace, "*out*", first.clone(), &mut cx);
    let second_task = append(&workspace, "*out*", second.clone(), &mut cx);
    let third_task = append(&workspace, "*out*", third.clone(), &mut cx);
    cx.run_until_parked();

    assert_eq!(first_task.await, Ok(()));
    assert_eq!(second_task.await, Ok(()));
    assert_eq!(third_task.await, Ok(()));
    assert!(
        text("*out*", &mut cx) == format!("{first}{second}{third}"),
        "each call lands whole, in call order"
    );
    assert_eq!(origin("*out*", &mut cx), Origin::Interface);
}

#[gpui::test]
async fn a_large_call_goes_in_over_turns_and_undoes_in_one_step(cx: &mut TestAppContext) {
    let app_state = init(cx);
    let (workspace, _window, mut cx) = open_window(&app_state, cx).await;
    cx.update(|_, cx| cx.bind_keys([KeyBinding::new("ctrl-a", MoveToBeginning, Some("Editor"))]));
    open(&workspace, "*out*", false, &mut cx);
    let editor = reveal(&workspace, "*out*", &mut cx);
    let buffer = buffer("*out*", &mut cx);
    let edits = Rc::new(RefCell::new(Vec::new()));
    let _subscription = cx.update(|_, cx| {
        let edits = edits.clone();
        cx.subscribe(&buffer, move |buffer, event, cx| {
            if matches!(event, language::BufferEvent::Edited { .. }) {
                edits.borrow_mut().push(buffer.read(cx).len());
            }
        })
    });

    let task = append(&workspace, "*out*", "x".repeat(3 * CHUNK_BYTES), &mut cx);
    // A keystroke queued after the call starts runs between its chunks.
    let seen = Rc::new(RefCell::new(None));
    cx.update(|window, cx| {
        let handle = window.window_handle();
        let seen = seen.clone();
        let buffer = buffer.clone();
        cx.spawn(async move |cx| {
            handle
                .update(cx, |_, window, cx| {
                    *seen.borrow_mut() = Some(buffer.read(cx).len());
                    window.dispatch_keystroke(Keystroke::parse("ctrl-a").unwrap(), cx);
                })
                .ok();
        })
        .detach();
    });
    cx.run_until_parked();

    assert_eq!(task.await, Ok(()));
    assert_eq!(
        *edits.borrow(),
        [CHUNK_BYTES, 2 * CHUNK_BYTES, 3 * CHUNK_BYTES],
        "one mebibyte per turn"
    );
    assert_eq!(
        *seen.borrow(),
        Some(CHUNK_BYTES),
        "the keystroke ran after the first chunk"
    );
    assert_eq!(
        cursor(&editor, &mut cx),
        0,
        "the keystroke moved the cursor, which then stayed"
    );
    undo(&editor, &mut cx);
    assert_eq!(len("*out*", &mut cx), 0, "one undo removes the whole call");
}

#[gpui::test]
async fn typing_between_chunks_stays_its_own_undo_step(cx: &mut TestAppContext) {
    let app_state = init(cx);
    let (workspace, _window, mut cx) = open_window(&app_state, cx).await;
    open(&workspace, "*out*", false, &mut cx);
    let editor = reveal(&workspace, "*out*", &mut cx);

    let task = append(&workspace, "*out*", "x".repeat(3 * CHUNK_BYTES), &mut cx);
    // Typing queued after the call starts runs between its first and second chunks.
    cx.update(|window, cx| {
        let handle = window.window_handle();
        let editor = editor.clone();
        cx.spawn(async move |cx| {
            handle
                .update(cx, |_, window, cx| {
                    editor.update(cx, |editor, cx| editor.insert("U", window, cx))
                })
                .ok();
        })
        .detach();
    });
    cx.run_until_parked();
    assert_eq!(task.await, Ok(()));
    let one = "x".repeat(CHUNK_BYTES);
    assert!(
        text("*out*", &mut cx) == format!("{one}U{}", "x".repeat(2 * CHUNK_BYTES)),
        "the typing landed after the first chunk"
    );

    undo(&editor, &mut cx);
    assert!(
        text("*out*", &mut cx) == format!("{one}U"),
        "the first undo removes only the chunks after the typing"
    );
    undo(&editor, &mut cx);
    assert!(
        text("*out*", &mut cx) == one,
        "the typing is its own step"
    );
    undo(&editor, &mut cx);
    assert_eq!(len("*out*", &mut cx), 0, "the first chunk is the last step");
}

#[gpui::test]
async fn typing_after_an_append_is_its_own_undo_step(cx: &mut TestAppContext) {
    let app_state = init(cx);
    let (workspace, _window, mut cx) = open_window(&app_state, cx).await;
    open(&workspace, "*out*", false, &mut cx);
    let editor = reveal(&workspace, "*out*", &mut cx);
    editor.update_in(&mut cx, |editor, window, cx| {
        editor.insert("typed ", window, cx)
    });
    let task = append(&workspace, "*out*", "out\n", &mut cx);
    cx.run_until_parked();
    assert_eq!(task.await, Ok(()));
    editor.update_in(&mut cx, |editor, window, cx| {
        editor.insert("more", window, cx)
    });
    assert_eq!(text("*out*", &mut cx), "typed out\nmore");

    undo(&editor, &mut cx);
    assert_eq!(text("*out*", &mut cx), "typed out\n");
    undo(&editor, &mut cx);
    assert_eq!(text("*out*", &mut cx), "typed ");
    undo(&editor, &mut cx);
    assert_eq!(text("*out*", &mut cx), "");
}

#[gpui::test]
async fn a_cursor_at_the_end_follows_and_one_in_the_middle_stays(cx: &mut TestAppContext) {
    let app_state = init(cx);
    let (workspace, _window, mut cx) = open_window(&app_state, cx).await;
    let task = append(&workspace, "*out*", "hello\nworld\n", &mut cx);
    cx.run_until_parked();
    assert_eq!(task.await, Ok(()));
    let left_pane = workspace.read_with(&cx, |workspace, _| workspace.active_pane().clone());
    let left = reveal(&workspace, "*out*", &mut cx);
    workspace.update_in(&mut cx, |workspace, window, cx| {
        workspace.split_pane(left_pane.clone(), SplitDirection::Right, window, cx)
    });
    cx.run_until_parked();
    let right = reveal(&workspace, "*out*", &mut cx);
    assert_ne!(left, right);
    move_cursor(&left, 12, &mut cx);
    move_cursor(&right, 3, &mut cx);

    let task = append(&workspace, "*out*", "more\n", &mut cx);
    cx.run_until_parked();
    assert_eq!(task.await, Ok(()));
    assert_eq!(cursor(&left, &mut cx), 17, "the cursor at the end follows");
    assert_eq!(cursor(&right, &mut cx), 3, "the cursor in the middle stays");
}

#[gpui::test]
async fn read_only_blocks_typing_but_not_appends(cx: &mut TestAppContext) {
    let app_state = init(cx);
    let (workspace, _window, mut cx) = open_window(&app_state, cx).await;
    let buffer = open(&workspace, "*out*", true, &mut cx);
    assert!(buffer.read_with(&cx, |buffer, _| buffer.read_only()));
    let editor = reveal(&workspace, "*out*", &mut cx);
    editor.update_in(&mut cx, |editor, window, cx| {
        editor.insert("typed", window, cx)
    });
    assert_eq!(text("*out*", &mut cx), "", "typing is blocked");

    let task = append(&workspace, "*out*", "output\n", &mut cx);
    cx.run_until_parked();
    assert_eq!(task.await, Ok(()));
    assert_eq!(text("*out*", &mut cx), "output\n");
    assert!(buffer.read_with(&cx, |buffer, _| buffer.read_only()));
}

#[gpui::test]
async fn kill_fails_queued_calls_and_a_later_append_recreates(cx: &mut TestAppContext) {
    let app_state = init(cx);
    let (workspace, _window, mut cx) = open_window(&app_state, cx).await;
    let task = append(&workspace, "*out*", "old\n", &mut cx);
    cx.run_until_parked();
    assert_eq!(task.await, Ok(()));
    assert!(cx.update(|_, cx| api::exists("*out*", cx)));
    assert!(cx.update(|_, cx| ScratchBuffers::kill("*out*", cx)));
    cx.run_until_parked();
    assert!(!cx.update(|_, cx| api::exists("*out*", cx)));

    let task = append(&workspace, "*out*", "new\n", &mut cx);
    cx.run_until_parked();
    assert_eq!(task.await, Ok(()));
    assert_eq!(
        text("*out*", &mut cx),
        "new\n",
        "the killed name is made again"
    );
    assert_eq!(origin("*out*", &mut cx), Origin::Interface);

    // Kill while a large call is halfway in and another waits behind it.
    let large = append(&workspace, "*out*", "x".repeat(3 * CHUNK_BYTES), &mut cx);
    let queued = append(&workspace, "*out*", "after\n", &mut cx);
    while len("*out*", &mut cx) < CHUNK_BYTES {
        assert!(cx.executor().tick(), "the first chunk lands");
    }
    assert!(cx.update(|_, cx| ScratchBuffers::kill("*out*", cx)));
    cx.run_until_parked();
    assert_eq!(large.await, Err(AppendError::Killed));
    assert_eq!(queued.await, Err(AppendError::Killed));
    assert!(
        !cx.update(|_, cx| api::exists("*out*", cx)),
        "killed text is not inserted later"
    );
}

#[gpui::test]
async fn appending_past_the_default_limit_trims_into_a_new_buffer(cx: &mut TestAppContext) {
    let app_state = init(cx);
    let (workspace, _window, mut cx) = open_window(&app_state, cx).await;
    let limit = 64 * MIB;
    let call = |index: usize| {
        let line = format!("{index:04}:{}\n", "x".repeat(58));
        line.repeat(MIB / line.len())
    };
    let task = append(&workspace, "*out*", call(0), &mut cx);
    cx.run_until_parked();
    assert_eq!(task.await, Ok(()));
    let pane = workspace.read_with(&cx, |workspace, _| workspace.active_pane().clone());
    let editor = reveal(&workspace, "*out*", &mut cx);
    let index = pane_index(&pane, &editor, &mut cx);
    let old_buffer = buffer("*out*", &mut cx).downgrade();
    let old_editor = editor.downgrade();
    drop(editor);

    let mut tasks = Vec::new();
    for index in 1..100 {
        tasks.push(append(&workspace, "*out*", call(index), &mut cx));
    }
    cx.run_until_parked();
    for task in tasks {
        assert_eq!(task.await, Ok(()));
    }

    let text = text("*out*", &mut cx);
    assert!(
        text.len() <= limit,
        "{} bytes is past the limit",
        text.len()
    );
    assert!(text.starts_with(TRIM_MARKER));
    assert!(
        text[TRIM_MARKER.len()..].starts_with(|c: char| c.is_ascii_digit()),
        "the cut is at a line start"
    );
    assert!(text.ends_with(&call(99)), "the newest text is last");
    assert_ne!(
        buffer("*out*", &mut cx).entity_id(),
        old_buffer.entity_id(),
        "the trim made a new buffer"
    );
    assert_eq!(
        pane.read_with(&cx, |pane, _| pane.items_len()),
        1,
        "the old editor left the pane"
    );

    let new = pane.read_with(&cx, |pane, _| {
        pane.item_for_index(index)
            .and_then(|item| item.downcast::<Editor>())
            .expect("an editor at the same index")
    });
    assert_ne!(
        new.entity_id(),
        old_editor.entity_id(),
        "the editor was replaced"
    );
    assert_eq!(buffer_of(&new, &mut cx), buffer("*out*", &mut cx));
    assert_eq!(
        cx.update(|_, cx| ScratchBuffers::global(cx)
            .unwrap()
            .read(cx)
            .get("*out*")
            .unwrap()
            .editor
            .clone()),
        new,
        "the new editor is held"
    );
    assert_eq!(cursor(&new, &mut cx), text.len(), "the cursor followed");
    assert!(new.read_with(&cx, |editor, _| {
        editor.addon::<crate::ScratchAddon>().is_some()
    }));
}

#[gpui::test]
async fn a_user_buffer_is_never_trimmed(cx: &mut TestAppContext) {
    let app_state = init(cx);
    let (workspace, _window, mut cx) = open_window(&app_state, cx).await;
    set_limit_mb(&mut cx, 1);
    workspace.update_in(&mut cx, |workspace, window, cx| {
        ScratchBuffers::create(workspace, "*notes*", Origin::User, window, cx)
    });
    let task = append(&workspace, "*notes*", "y".repeat(3 * MIB), &mut cx);
    cx.run_until_parked();
    assert_eq!(task.await, Ok(()));
    assert_eq!(len("*notes*", &mut cx), 3 * MIB);
    assert!(!text("*notes*", &mut cx).starts_with(TRIM_MARKER));
    assert_eq!(origin("*notes*", &mut cx), Origin::User);
}

#[gpui::test]
async fn a_closed_project_fails_its_call_while_other_queues_go_on(cx: &mut TestAppContext) {
    let app_state = init(cx);
    let (first, first_window, first_cx) = open_window(&app_state, cx).await;
    let (second, _second_window, mut second_cx) = open_window(&app_state, cx).await;
    let lost = cx.update(|cx| api::append(&first, "*a*", "lost\n", cx));
    let kept = append(&second, "*b*", "kept\n", &mut second_cx);
    drop(first);
    first_window
        .update(cx, |_, window, _| window.remove_window())
        .expect("the window is open");
    drop(first_cx);
    cx.run_until_parked();

    assert_eq!(lost.await, Err(AppendError::NoProject));
    assert_eq!(kept.await, Ok(()));
    assert_eq!(text("*b*", &mut second_cx), "kept\n");
    assert!(!second_cx.update(|_, cx| api::exists("*a*", cx)));
}

fn pane_index(pane: &Entity<Pane>, editor: &Entity<Editor>, cx: &mut VisualTestContext) -> usize {
    pane.read_with(cx, |pane, _| {
        pane.items()
            .position(|item| item.item_id() == editor.entity_id())
            .expect("the pane holds the editor")
    })
}
