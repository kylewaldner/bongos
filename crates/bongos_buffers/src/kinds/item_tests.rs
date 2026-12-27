//! Tests of item buffers on the live buffer registry.

use std::{any::TypeId, cell::RefCell, rc::Rc};

use anyhow::Result;
use bongos_buffers_core::live::{self, BufferRow, LiveBuffers};
use bongos_buffers_model::{BufferId, RestoreRecord, ShowRule};
use editor::Editor;
use gpui::{
    AnyEntity, App, AppContext as _, BorrowAppContext as _, Context, Entity, EventEmitter,
    FocusHandle, Focusable, IntoElement, Render, SharedString, TestAppContext, VisualTestContext,
    Window,
};
use language::Buffer;
use project::{
    Project,
    search::{SearchQuery, SearchResult},
};
use search::{ProjectSearchView, project_search::HandedOver};
use serde_json::json;
use settings::SettingsStore;
use util::paths::PathMatcher;
use workspace::{
    AppState, MultiWorkspace, OpenOptions, Pane, SaveIntent, SessionBuffers, SplitDirection,
    Workspace,
    item::{Item, ItemHandle},
};

use super::{ItemRestorer, register_item_constructor, register_item_restorer, restore_item};

/// An item that cannot split, like most items no step names.
struct PlainItem {
    focus_handle: FocusHandle,
    label: String,
}

impl EventEmitter<()> for PlainItem {}

impl Focusable for PlainItem {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for PlainItem {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        gpui::Empty
    }
}

impl Item for PlainItem {
    type Event = ();

    fn tab_content_text(&self, _: usize, _: &App) -> SharedString {
        self.label.clone().into()
    }
}

struct World {
    workspace: Entity<Workspace>,
    cx: VisualTestContext,
}

/// A window on `/root` with `a.txt`.
async fn setup(cx: &mut TestAppContext) -> World {
    let params = cx.update(|cx| {
        let params = AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        command_palette_hooks::init(cx);
        editor::init(cx);
        search::init(cx);
        diagnostics::init(cx);
        bongos_emacs::init(cx);
        bongos_minibuffer::init(cx);
        bongos_window::init(cx);
        bongos_buffers_core::init(cx);
        crate::init(cx);
        params
    });
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                // An emptied window would show `*scratch*`, which these tests do not look at.
                content.scratch_buffers.get_or_insert_default().enabled = Some(false);
            });
        });
    });
    params
        .fs
        .as_fake()
        .insert_tree("/root", json!({ "a.txt": "needle in a haystack\n" }))
        .await;
    let project = Project::test(params.fs.clone(), ["/root".as_ref()], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .expect("the window holds a workspace");
    let cx = VisualTestContext::from_window(window.into(), cx);
    World { workspace, cx }
}

impl World {
    fn rows(&mut self) -> Vec<BufferRow> {
        self.cx.update(|_, cx| live::list(cx))
    }

    fn pane(&mut self) -> Entity<Pane> {
        self.workspace
            .read_with(&self.cx, |workspace, _| workspace.active_pane().clone())
    }

    fn split(&mut self) -> Entity<Pane> {
        let pane = self.pane();
        self.workspace
            .update_in(&mut self.cx, |workspace, window, cx| {
                workspace.split_pane(pane, SplitDirection::Right, window, cx)
            })
    }

    fn add_plain(&mut self, label: &str) -> Entity<PlainItem> {
        let label = label.to_string();
        let item = self.cx.update(|_, cx| {
            cx.new(|cx| PlainItem {
                focus_handle: cx.focus_handle(),
                label,
            })
        });
        self.workspace
            .update_in(&mut self.cx, |workspace, window, cx| {
                workspace.add_item_to_active_pane(Box::new(item.clone()), None, true, window, cx)
            });
        self.cx.run_until_parked();
        item
    }

    async fn open_search(&mut self) -> Entity<ProjectSearchView> {
        let query = SearchQuery::text(
            "needle",
            false,
            false,
            false,
            PathMatcher::default(),
            PathMatcher::default(),
            false,
            None,
        )
        .expect("a valid query");
        let project = self
            .workspace
            .read_with(&self.cx, |workspace, _| workspace.project().clone());
        let results = project.update(&mut self.cx, |project, cx| {
            project.search(query.clone(), cx)
        });
        let mut matches = Vec::new();
        while let Ok(result) = results.rx.recv().await {
            if let SearchResult::Buffer { buffer, ranges } = result {
                matches.push((buffer, ranges));
            }
        }
        let task = self
            .workspace
            .update_in(&mut self.cx, |workspace, window, cx| {
                let handed_over = HandedOver {
                    query,
                    matches,
                    rest: None,
                    limit_reached: false,
                };
                ProjectSearchView::adopt_results(workspace, handed_over, window, cx).1
            });
        task.await;
        self.cx.run_until_parked();
        self.workspace
            .read_with(&self.cx, |workspace, cx| {
                workspace.items_of_type::<ProjectSearchView>(cx).next()
            })
            .expect("the search is open")
    }

    fn show(&mut self, id: BufferId, pane: &Entity<Pane>) {
        let workspace = self.workspace.clone();
        let pane = pane.clone();
        self.cx
            .update(|window, cx| live::show(id, &workspace, &pane, window, cx));
        self.cx.run_until_parked();
    }

    fn rule(&mut self, id: BufferId) -> ShowRule {
        self.cx.update(|_, cx| {
            LiveBuffers::global(cx)
                .and_then(|registry| registry.read(cx).kind(id))
                .expect("the buffer is registered")
                .show_rule()
        })
    }
}

fn items_of(pane: &Entity<Pane>, world: &World) -> Vec<gpui::EntityId> {
    pane.read_with(&world.cx, |pane, _| {
        pane.items().map(|item| item.item_id()).collect()
    })
}

#[gpui::test]
async fn project_search_registers_and_shows_twice(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    let search = world.open_search().await;
    let rows = world.rows();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].kind, "item");
    assert_eq!(rows[0].mode.as_str(), "search-results-mode");
    let id = rows[0].id;
    assert_eq!(world.rule(id), ShowRule::Twice);

    let second = world.split();
    world.show(id, &second);

    let first = world.pane();
    let shown: Vec<_> = world.workspace.read_with(&world.cx, |workspace, cx| {
        workspace.items_of_type::<ProjectSearchView>(cx).collect()
    });
    assert_eq!(shown.len(), 2, "each window shows a view of the search");
    assert!(shown.contains(&search));
    assert_eq!(world.rows().len(), 1, "the second view adds no entry");
    assert_eq!(items_of(&second, &world).len(), 1);
    assert!(!items_of(&second, &world).contains(&search.item_id()));
    let _ = first;
}

#[gpui::test]
async fn diagnostics_is_listed_with_its_derived_mode(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    world.cx.dispatch_action(diagnostics::Deploy);
    world.cx.run_until_parked();
    let rows = world.rows();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].kind, "item");
    assert_eq!(rows[0].mode.as_str(), "project-diagnostics-editor-mode");
    assert!(rows[0].name.len() > 0);
}

#[gpui::test]
async fn an_item_without_can_split_moves(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    let item = world.add_plain("plain");
    let rows = world.rows();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].mode.as_str(), "plain-item-mode");
    assert_eq!(rows[0].name.as_ref(), "plain");
    let id = rows[0].id;
    assert_eq!(world.rule(id), ShowRule::Moves);

    let first = world.pane();
    let second = world.split();
    world.show(id, &second);

    assert_eq!(items_of(&second, &world), vec![item.item_id()]);
    assert!(items_of(&first, &world).is_empty(), "the one view moved");
    assert_eq!(world.rows().len(), 1);
}

#[gpui::test]
async fn a_closed_search_buffer_comes_back_with_its_results(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    let search = world.open_search().await;
    let matches = search.read_with(&world.cx, |view, cx| view.get_matches(cx).len());
    assert_eq!(matches, 1);
    let id = world.rows()[0].id;

    let pane = world.pane();
    let close = pane.update_in(&mut world.cx, |pane, window, cx| {
        pane.close_item_by_id(search.item_id(), SaveIntent::Close, window, cx)
    });
    close.await.expect("the tab closes");
    world.cx.run_until_parked();
    assert!(items_of(&pane, &world).is_empty());
    assert_eq!(world.rows().len(), 1, "closing the tab keeps the buffer");

    world.show(id, &pane);

    assert_eq!(items_of(&pane, &world), vec![search.item_id()]);
    let matches = search.read_with(&world.cx, |view, cx| view.get_matches(cx).len());
    assert_eq!(matches, 1, "the results are still there");
}

fn plain_constructor(
    _: &Entity<Workspace>,
    _: &mut Window,
    cx: &mut App,
) -> Option<Box<dyn ItemHandle>> {
    let item = cx.new(|cx| PlainItem {
        focus_handle: cx.focus_handle(),
        label: String::new(),
    });
    Some(Box::new(item))
}

fn other_record(_: &dyn ItemHandle, _: &App) -> Option<serde_json::Value> {
    Some(json!({ "note": 7 }))
}

fn other_restore(
    payload: &serde_json::Value,
    _: &Entity<Workspace>,
    _: &mut Window,
    cx: &mut App,
) -> gpui::Task<Result<Box<dyn ItemHandle>>> {
    let label = payload["note"].to_string();
    let item = cx.new(|cx| PlainItem {
        focus_handle: cx.focus_handle(),
        label,
    });
    gpui::Task::ready(Ok(Box::new(item)))
}

#[gpui::test]
async fn a_type_with_no_restorer_rebuilds_empty(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    let item = world.add_plain("typed text");
    let id = world.rows()[0].id;
    let record = world
        .cx
        .update(|_, cx| {
            LiveBuffers::global(cx)?
                .read(cx)
                .kind(id)?
                .restore_record(cx)
        })
        .expect("an item records");
    assert_eq!(
        record,
        RestoreRecord::Item {
            kind: "plain-item-mode".into(),
            payload: serde_json::Value::Null,
        }
    );

    world.cx.update(|_, cx| {
        register_item_constructor("plain-item-mode", plain_constructor, cx);
    });
    let workspace = world.workspace.clone();
    let rebuilt = world
        .cx
        .update(|window, cx| restore_item(&record, &workspace, window, cx))
        .await
        .expect("the type rebuilds");
    assert_ne!(rebuilt.item_id(), item.item_id());
    let text = world.cx.update(|_, cx| rebuilt.tab_content_text(0, cx));
    assert_eq!(text.as_ref(), "", "the item is empty");

    // A type with a restorer records its payload and comes back from it.
    world.cx.update(|_, cx| {
        register_item_restorer(
            "plain-item-mode",
            ItemRestorer {
                record: other_record,
                restore: other_restore,
            },
            cx,
        );
    });
    let record = world
        .cx
        .update(|_, cx| {
            LiveBuffers::global(cx)?
                .read(cx)
                .kind(id)?
                .restore_record(cx)
        })
        .expect("an item records");
    assert_eq!(
        record,
        RestoreRecord::Item {
            kind: "plain-item-mode".into(),
            payload: json!({ "note": 7 }),
        }
    );
    let rebuilt = world
        .cx
        .update(|window, cx| restore_item(&record, &workspace, window, cx))
        .await
        .expect("the restorer rebuilds");
    let text = world.cx.update(|_, cx| rebuilt.tab_content_text(0, cx));
    assert_eq!(text.as_ref(), "7");
}

/// An item that shows another buffer's editor, as a preview does.
struct PreviewItem {
    focus_handle: FocusHandle,
    source: Entity<Editor>,
}

impl EventEmitter<()> for PreviewItem {}

impl Focusable for PreviewItem {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for PreviewItem {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        gpui::Empty
    }
}

impl Item for PreviewItem {
    type Event = ();

    fn tab_content_text(&self, _: usize, _: &App) -> SharedString {
        "preview".into()
    }

    fn act_as_type<'a>(
        &'a self,
        type_id: TypeId,
        self_handle: &'a Entity<Self>,
        _: &'a App,
    ) -> Option<AnyEntity> {
        if TypeId::of::<Self>() == type_id {
            Some(self_handle.clone().into())
        } else if TypeId::of::<Editor>() == type_id {
            Some(self.source.clone().into())
        } else {
            None
        }
    }
}

/// A session that records the buffers it was told to forget.
struct Forgetting(Rc<RefCell<Vec<Entity<Buffer>>>>);

impl SessionBuffers for Forgetting {
    fn buffers_by_recency(&self, _: &App) -> Vec<Entity<Buffer>> {
        Vec::new()
    }

    fn discard(&self, _: &[Entity<Buffer>], _: &mut App) {}

    fn forget_killed(&self, buffer: &Entity<Buffer>, _: &mut App) {
        self.0.borrow_mut().push(buffer.clone());
    }
}

#[gpui::test]
async fn killing_an_item_keeps_the_buffer_of_the_editor_it_acts_as(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    let forgotten = Rc::new(RefCell::new(Vec::new()));
    world.cx.update(|_, cx| {
        workspace::set_session_buffers(Some(Rc::new(Forgetting(forgotten.clone()))), cx)
    });
    let opened = world
        .workspace
        .update_in(&mut world.cx, |workspace, window, cx| {
            workspace.open_abs_path("/root/a.txt".into(), OpenOptions::default(), window, cx)
        });
    let source = opened
        .await
        .expect("the file opens")
        .downcast::<Editor>()
        .expect("a file opens in an editor");
    source.update_in(&mut world.cx, |editor, window, cx| {
        editor.insert("unsaved ", window, cx)
    });
    let preview = world.cx.update(|_, cx| {
        cx.new(|cx| PreviewItem {
            focus_handle: cx.focus_handle(),
            source: source.clone(),
        })
    });
    world
        .workspace
        .update_in(&mut world.cx, |workspace, window, cx| {
            workspace.add_item_to_active_pane(Box::new(preview), None, true, window, cx)
        });
    world.cx.run_until_parked();
    let rows = world.rows();
    let item_row = rows
        .iter()
        .find(|row| row.kind == "item")
        .expect("the preview is an item buffer");
    let item_id = item_row.id;

    let kill = world.cx.update(|window, cx| {
        let kind = LiveBuffers::global(cx)
            .and_then(|registry| registry.read(cx).kind(item_id))
            .expect("the item is registered");
        kind.kill(window, cx)
    });
    kill.await.expect("the item is killed");
    world.cx.run_until_parked();

    assert!(
        forgotten.borrow().is_empty(),
        "the source buffer is still the session's"
    );
    let dirty = source.read_with(&world.cx, |editor, cx| {
        editor.buffer().read(cx).read(cx).is_dirty()
    });
    assert!(dirty, "the unsaved edit stays");
}

#[gpui::test]
async fn killing_an_item_forgets_a_buffer_no_entry_owns(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    let forgotten = Rc::new(RefCell::new(Vec::new()));
    world.cx.update(|_, cx| {
        workspace::set_session_buffers(Some(Rc::new(Forgetting(forgotten.clone()))), cx)
    });
    let buffer = world
        .cx
        .update(|_, cx| cx.new(|cx| Buffer::local("note", cx)));
    let editor = world
        .cx
        .update(|window, cx| cx.new(|cx| Editor::for_buffer(buffer.clone(), None, window, cx)));
    let note = world.cx.update(|_, cx| {
        cx.new(|cx| PreviewItem {
            focus_handle: cx.focus_handle(),
            source: editor.clone(),
        })
    });
    world
        .workspace
        .update_in(&mut world.cx, |workspace, window, cx| {
            workspace.add_item_to_active_pane(Box::new(note), None, true, window, cx)
        });
    world.cx.run_until_parked();
    let item_id = world
        .rows()
        .iter()
        .find(|row| row.kind == "item")
        .expect("the note is an item buffer")
        .id;

    let kill = world.cx.update(|window, cx| {
        let kind = LiveBuffers::global(cx)
            .and_then(|registry| registry.read(cx).kind(item_id))
            .expect("the item is registered");
        kind.kill(window, cx)
    });
    kill.await.expect("the item is killed");
    world.cx.run_until_parked();

    assert_eq!(
        forgotten.borrow().as_slice(),
        [buffer],
        "the note's own buffer leaves the session"
    );
}

#[gpui::test]
async fn killing_one_of_two_items_over_one_buffer_keeps_the_buffer(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    let forgotten = Rc::new(RefCell::new(Vec::new()));
    world.cx.update(|_, cx| {
        workspace::set_session_buffers(Some(Rc::new(Forgetting(forgotten.clone()))), cx)
    });
    let buffer = world
        .cx
        .update(|_, cx| cx.new(|cx| Buffer::local("note", cx)));
    let editor = world
        .cx
        .update(|window, cx| cx.new(|cx| Editor::for_buffer(buffer.clone(), None, window, cx)));
    for _ in 0..2 {
        let note = world.cx.update(|_, cx| {
            cx.new(|cx| PreviewItem {
                focus_handle: cx.focus_handle(),
                source: editor.clone(),
            })
        });
        world
            .workspace
            .update_in(&mut world.cx, |workspace, window, cx| {
                workspace.add_item_to_active_pane(Box::new(note), None, true, window, cx)
            });
    }
    world.cx.run_until_parked();
    let ids: Vec<_> = world
        .rows()
        .iter()
        .filter(|row| row.kind == "item")
        .map(|row| row.id)
        .collect();
    assert_eq!(ids.len(), 2, "each view is an entry");

    let kill = world.cx.update(|window, cx| {
        let kind = LiveBuffers::global(cx)
            .and_then(|registry| registry.read(cx).kind(ids[0]))
            .expect("the item is registered");
        kind.kill(window, cx)
    });
    kill.await.expect("the item is killed");
    // The kill handler removes the entry after the kind's kill.
    world
        .cx
        .update(|_, cx| assert!(live::remove(ids[0], cx), "the first entry is removed"));
    world.cx.run_until_parked();

    assert!(
        forgotten.borrow().is_empty(),
        "the other item still shows the buffer"
    );

    let kill = world.cx.update(|window, cx| {
        let kind = LiveBuffers::global(cx)
            .and_then(|registry| registry.read(cx).kind(ids[1]))
            .expect("the second item is registered");
        kind.kill(window, cx)
    });
    kill.await.expect("the second item is killed");
    world.cx.run_until_parked();

    assert_eq!(
        forgotten.borrow().len(),
        1,
        "killing the last item showing the buffer forgets it"
    );
}
