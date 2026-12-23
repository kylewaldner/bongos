//! Tests of the buffer switcher while a session keeps the buffers: one row per session buffer in
//! the session's recency, the same in every window.

use std::{cell::RefCell, path::PathBuf, rc::Rc};

use editor::Editor;
use gpui::{
    App, AppContext as _, BorrowAppContext as _, Entity, Focusable as _, TestAppContext,
    VisualTestContext,
};
use language::Buffer;
use serde_json::json;
use settings::SettingsStore;
use workspace::{
    AppState, OpenMode, Pane, SessionBuffers, Workspace, WorkspaceHandle as _,
    item::test::TestItem, set_session_buffers,
};
use zed_actions::minibuffer;

use crate::switcher::{HOST, candidates, start};

/// A session that holds the buffers the test hands it, most recently shown first.
#[derive(Clone, Default)]
struct FakeSession(Rc<RefCell<Vec<Entity<Buffer>>>>);

impl SessionBuffers for FakeSession {
    fn buffers_by_recency(&self, _: &App) -> Vec<Entity<Buffer>> {
        self.0.borrow().clone()
    }

    fn discard(&self, buffers: &[Entity<Buffer>], _: &mut App) {
        self.0.borrow_mut().retain(|held| !buffers.contains(held));
    }

    fn forget_killed(&self, buffer: &Entity<Buffer>, _: &mut App) {
        self.0.borrow_mut().retain(|held| held != buffer);
    }
}

struct Windows {
    one: Entity<Workspace>,
    one_cx: VisualTestContext,
    two: Entity<Workspace>,
    two_cx: VisualTestContext,
}

async fn setup(cx: &mut TestAppContext) -> Windows {
    let params = cx.update(|cx| {
        cx.set_global(db::AppDatabase::test_new());
        let params = AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        command_palette_hooks::init(cx);
        editor::init(cx);
        bongos_minibuffer::init(cx);
        crate::init(cx);
        params
    });
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                let minibuffer = content.minibuffer.get_or_insert_default();
                minibuffer.enabled_for = Some(vec![HOST.to_string()]);
                minibuffer.style = Some(settings::MinibufferStyleContent::Minibuffer);
            });
        });
    });
    params
        .fs
        .as_fake()
        .insert_tree(
            "/root",
            json!({ "a.txt": "a\n", "b.txt": "b\n", "c.txt": "c\n" }),
        )
        .await;
    cx.update(|cx| workspace::SessionProjects::set_enabled(true, cx).expect("sharing turns on"));
    let mut windows = Vec::new();
    for _ in 0..2 {
        let opened = cx
            .update(|cx| {
                Workspace::new_local(
                    vec![PathBuf::from("/root")],
                    params.clone(),
                    None,
                    None,
                    None,
                    OpenMode::NewWindow,
                    cx,
                )
            })
            .await
            .expect("the window opens");
        let mut window_cx = VisualTestContext::from_window(opened.window.into(), cx);
        opened
            .workspace
            .update_in(&mut window_cx, |workspace, window, cx| {
                window.focus(&workspace.focus_handle(cx), cx);
            });
        window_cx.run_until_parked();
        windows.push((opened.workspace, window_cx));
    }
    let (two, two_cx) = windows.pop().expect("two windows");
    let (one, one_cx) = windows.pop().expect("two windows");
    Windows {
        one,
        one_cx,
        two,
        two_cx,
    }
}

fn install(session: &FakeSession, cx: &mut VisualTestContext) {
    let provider = Rc::new(session.clone()) as Rc<dyn SessionBuffers>;
    cx.update(|_, cx| set_session_buffers(Some(provider), cx));
}

/// Opens `rel` in the active pane of `workspace`, and returns its buffer.
async fn open(
    workspace: &Entity<Workspace>,
    rel: &str,
    cx: &mut VisualTestContext,
) -> Entity<Buffer> {
    let path = cx
        .read(|cx| workspace.file_project_paths(cx))
        .into_iter()
        .find(|path| path.path.as_unix_str() == rel)
        .unwrap_or_else(|| panic!("{rel} is in the worktree"));
    let task = workspace.update_in(cx, |workspace, window, cx| {
        workspace.open_path(path, None, true, window, cx)
    });
    let item = task.await.expect("the file opens");
    cx.run_until_parked();
    cx.read(|cx| {
        item.act_as::<Editor>(cx)
            .expect("a file opens as an editor")
            .read(cx)
            .buffer()
            .read(cx)
            .as_singleton()
            .expect("one buffer")
    })
}

fn titles(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Vec<String> {
    cx.read(|cx| candidates(workspace.read(cx), cx))
        .iter()
        .map(|row| row.primary.to_string())
        .collect()
}

fn active_pane(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Entity<Pane> {
    cx.read(|cx| workspace.read(cx).active_pane().clone())
}

fn pane_buffers(pane: &Entity<Pane>, cx: &mut VisualTestContext) -> Vec<Entity<Buffer>> {
    cx.read(|cx| {
        pane.read(cx)
            .items()
            .filter_map(|item| {
                item.act_as::<Editor>(cx)?
                    .read(cx)
                    .buffer()
                    .read(cx)
                    .as_singleton()
            })
            .collect()
    })
}

/// Picks the row named `name` in the switcher of `workspace`.
fn pick(workspace: &Entity<Workspace>, name: &str, cx: &mut VisualTestContext) {
    let handle = cx
        .update(|window, cx| start(workspace, window, cx))
        .expect("the switcher opens");
    cx.run_until_parked();
    cx.update(|window, cx| handle.set_input(name, window, cx));
    cx.run_until_parked();
    cx.dispatch_action(minibuffer::Confirm);
    cx.run_until_parked();
}

#[gpui::test]
async fn a_buffer_opened_in_window_one_is_a_row_in_window_two(cx: &mut TestAppContext) {
    let mut windows = setup(cx).await;
    let session = FakeSession::default();
    install(&session, &mut windows.one_cx);
    let buffer = open(&windows.one, "a.txt", &mut windows.one_cx).await;
    session.0.borrow_mut().push(buffer);

    assert_eq!(titles(&windows.two, &mut windows.two_cx), ["a.txt"]);
    assert_eq!(titles(&windows.one, &mut windows.one_cx), ["a.txt"]);
}

#[gpui::test]
async fn rows_follow_the_shared_recency(cx: &mut TestAppContext) {
    let mut windows = setup(cx).await;
    let session = FakeSession::default();
    install(&session, &mut windows.one_cx);
    let a = open(&windows.one, "a.txt", &mut windows.one_cx).await;
    let b = open(&windows.two, "b.txt", &mut windows.two_cx).await;
    let c = open(&windows.one, "c.txt", &mut windows.one_cx).await;

    *session.0.borrow_mut() = vec![b.clone(), c.clone(), a.clone()];
    let expected = ["b.txt", "c.txt", "a.txt"];
    assert_eq!(titles(&windows.one, &mut windows.one_cx), expected);
    assert_eq!(titles(&windows.two, &mut windows.two_cx), expected);

    *session.0.borrow_mut() = vec![a, b, c];
    let expected = ["a.txt", "b.txt", "c.txt"];
    assert_eq!(titles(&windows.one, &mut windows.one_cx), expected);
    assert_eq!(titles(&windows.two, &mut windows.two_cx), expected);
}

#[gpui::test]
async fn picking_a_buffer_the_window_shows_activates_it(cx: &mut TestAppContext) {
    let mut windows = setup(cx).await;
    let session = FakeSession::default();
    install(&session, &mut windows.one_cx);
    let a = open(&windows.one, "a.txt", &mut windows.one_cx).await;
    let b = open(&windows.one, "b.txt", &mut windows.one_cx).await;
    *session.0.borrow_mut() = vec![b, a.clone()];
    let pane = active_pane(&windows.one, &mut windows.one_cx);
    let count = pane_buffers(&pane, &mut windows.one_cx).len();

    pick(&windows.one, "a.txt", &mut windows.one_cx);

    let active = windows.one_cx.read(|cx| {
        pane.read(cx)
            .active_item()
            .and_then(|item| item.act_as::<Editor>(cx))
            .and_then(|editor| editor.read(cx).buffer().read(cx).as_singleton())
    });
    assert_eq!(active, Some(a));
    assert_eq!(pane_buffers(&pane, &mut windows.one_cx).len(), count);
}

#[gpui::test]
async fn picking_a_buffer_the_window_does_not_show_opens_it_in_the_active_pane(
    cx: &mut TestAppContext,
) {
    let mut windows = setup(cx).await;
    let session = FakeSession::default();
    install(&session, &mut windows.one_cx);
    let a = open(&windows.one, "a.txt", &mut windows.one_cx).await;
    session.0.borrow_mut().push(a.clone());
    let pane = active_pane(&windows.two, &mut windows.two_cx);
    assert!(pane_buffers(&pane, &mut windows.two_cx).is_empty());

    pick(&windows.two, "a.txt", &mut windows.two_cx);

    assert_eq!(pane_buffers(&pane, &mut windows.two_cx), [a]);
}

#[gpui::test]
async fn with_the_session_off_the_rows_are_as_today(cx: &mut TestAppContext) {
    let mut windows = setup(cx).await;
    let a = open(&windows.one, "a.txt", &mut windows.one_cx).await;
    let item = windows.one_cx.update(|_, cx| cx.new(TestItem::new));
    windows
        .one
        .update_in(&mut windows.one_cx, |workspace, window, cx| {
            workspace.add_item_to_active_pane(Box::new(item), None, true, window, cx);
        });
    windows.one_cx.run_until_parked();
    // A provider that holds a buffer neither window shows has no effect once it is removed.
    let session = FakeSession::default();
    session.0.borrow_mut().push(a);
    install(&session, &mut windows.one_cx);
    windows.one_cx.update(|_, cx| set_session_buffers(None, cx));

    assert_eq!(
        titles(&windows.two, &mut windows.two_cx),
        Vec::<String>::new()
    );
    let rows = titles(&windows.one, &mut windows.one_cx);
    assert_eq!(rows.len(), 2);
    assert!(rows.contains(&"a.txt".to_string()));
}
