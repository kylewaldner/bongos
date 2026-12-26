//! Tests of file buffers on the live buffer registry.

use std::{cell::RefCell, path::PathBuf, rc::Rc, sync::Arc};

use bongos_buffers_core::live::{self, BufferRow, LiveBuffersEvent};
use bongos_buffers_model::{KillCheck, Location, ModeName, RestoreRecord};
use bongos_window::actions::MoveBufferToPane;
use editor::{Editor, MultiBuffer, MultiBufferOffset, PathKey, SelectionEffects};
use gpui::{
    AppContext as _, BorrowAppContext as _, Entity, Subscription, TestAppContext,
    VisualContext as _, VisualTestContext,
};
use language::{Buffer, Capability, Language, LanguageConfig, LanguageMatcher, Point};
use project::Project;
use serde_json::json;
use settings::SettingsStore;
use workspace::{
    AppState, ItemHandle as _, MultiWorkspace, OpenOptions, Pane, SaveIntent, SplitDirection,
    Workspace,
};

struct World {
    workspace: Entity<Workspace>,
    project: Entity<Project>,
    cx: VisualTestContext,
}

/// A window on `/root` with `a.kt`, `b.kt` and `notes.dat`, where Kotlin is the only language.
async fn setup(cx: &mut TestAppContext) -> World {
    let params = cx.update(|cx| {
        let params = AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        command_palette_hooks::init(cx);
        editor::init(cx);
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
        .insert_tree(
            "/root",
            json!({
                "a.kt": "fun a() {}\n",
                "b.kt": "fun b() {}\n",
                "notes.dat": "notes\n",
                "sub": { "c.kt": "fun c() {}\n" },
            }),
        )
        .await;
    let project = Project::test(params.fs.clone(), ["/root".as_ref()], cx).await;
    project.read_with(cx, |project, _| {
        project.languages().add(Arc::new(Language::new(
            LanguageConfig {
                name: "Kotlin".into(),
                matcher: LanguageMatcher {
                    path_suffixes: vec!["kt".to_string()],
                    ..LanguageMatcher::default()
                },
                ..LanguageConfig::default()
            },
            None,
        )));
    });
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .expect("the window holds a workspace");
    let cx = VisualTestContext::from_window(window.into(), cx);
    World {
        workspace,
        project,
        cx,
    }
}

impl World {
    async fn open(&mut self, name: &str) -> Entity<Editor> {
        let path = PathBuf::from("/root").join(name);
        let task = self
            .workspace
            .update_in(&mut self.cx, |workspace, window, cx| {
                workspace.open_abs_path(path, OpenOptions::default(), window, cx)
            });
        let item = task.await.expect("the file opens");
        self.cx.run_until_parked();
        item.downcast::<Editor>()
            .expect("a file opens in an editor")
    }

    fn rows(&mut self) -> Vec<BufferRow> {
        self.cx.update(|_, cx| live::list(cx))
    }

    fn pane(&mut self) -> Entity<Pane> {
        self.workspace
            .read_with(&self.cx, |workspace, _| workspace.active_pane().clone())
    }

    fn buffer_of(&mut self, editor: &Entity<Editor>) -> Entity<Buffer> {
        editor.read_with(&self.cx, |editor, cx| {
            editor.buffer().read(cx).as_singleton().expect("singleton")
        })
    }

    fn record(&mut self, id: bongos_buffers_model::BufferId) -> Option<RestoreRecord> {
        self.cx.update(|_, cx| {
            let kind = live::LiveBuffers::global(cx)?.read(cx).kind(id)?;
            kind.restore_record(cx)
        })
    }
}

#[gpui::test]
async fn opening_a_file_registers_one_entry(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    world.open("a.kt").await;
    let rows = world.rows();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].name.as_ref(), "a.kt");
    assert_eq!(rows[0].kind, "file");
    assert!(!rows[0].dirty);
    assert_eq!(rows[0].shown_in.len(), 1);
}

#[gpui::test]
async fn a_second_pane_of_a_file_adds_no_entry(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    let editor = world.open("a.kt").await;
    let clone = world
        .cx
        .update(|window, cx| editor.clone_on_split(None, window, cx))
        .await
        .expect("the editor clones");
    world
        .workspace
        .update_in(&mut world.cx, |workspace, window, cx| {
            workspace.split_item(SplitDirection::Right, clone, window, cx)
        });
    world.cx.run_until_parked();
    assert_eq!(
        world.workspace.read_with(&world.cx, |w, _| w.panes().len()),
        2
    );
    assert_eq!(world.rows().len(), 1);
}

#[gpui::test]
async fn moving_a_file_to_a_window_that_shows_it_activates_that_tab(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    let editor = world.open("a.kt").await;
    let clone = world
        .cx
        .update(|window, cx| editor.clone_on_split(None, window, cx))
        .await
        .expect("the editor clones");
    world
        .workspace
        .update_in(&mut world.cx, |workspace, window, cx| {
            workspace.split_item(SplitDirection::Right, clone.clone(), window, cx)
        });
    world.cx.run_until_parked();
    // The second window shows b.kt over its tab of a.kt.
    world.open("b.kt").await;
    let panes = world
        .workspace
        .read_with(&world.cx, |w, _| w.panes().to_vec());
    assert_eq!(panes.len(), 2);
    let tabs = panes[1].read_with(&world.cx, |pane, _| pane.items_len());
    assert_eq!(tabs, 2);
    world.cx.update(|window, cx| {
        let handle = gpui::Focusable::focus_handle(editor.read(cx), cx);
        window.focus(&handle, cx);
    });

    world.cx.dispatch_action(MoveBufferToPane);
    world.cx.run_until_parked();

    let active = panes[1].read_with(&world.cx, |pane, _| pane.active_item().map(|i| i.item_id()));
    assert_eq!(
        active,
        Some(clone.item_id()),
        "the tab of the file is active"
    );
    let focused = world
        .workspace
        .read_with(&world.cx, |w, _| w.active_pane().clone());
    assert_eq!(focused, panes[1]);
}

#[gpui::test]
async fn closing_the_tab_hides_and_show_returns_the_point(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    let editor = world.open("a.kt").await;
    editor.update_in(&mut world.cx, |editor, window, cx| {
        editor.change_selections(SelectionEffects::no_scroll(), window, cx, |selections| {
            selections.select_ranges([MultiBufferOffset(4)..MultiBufferOffset(4)])
        });
    });
    let pane = world.pane();
    let close = pane.update_in(&mut world.cx, |pane, window, cx| {
        pane.close_item_by_id(editor.item_id(), SaveIntent::Close, window, cx)
    });
    close.await.expect("the tab closes");
    world.cx.run_until_parked();
    assert!(pane.read_with(&world.cx, |pane, _| pane.items_len() == 0));
    let rows = world.rows();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].shown_in.is_empty());

    let id = rows[0].id;
    let workspace = world.workspace.clone();
    world
        .cx
        .update(|window, cx| live::show(id, &workspace, &pane, window, cx));
    world.cx.run_until_parked();
    let shown = pane.read_with(&world.cx, |pane, _| pane.active_item().map(|i| i.item_id()));
    assert_eq!(shown, Some(editor.item_id()));
    assert_eq!(world.rows().len(), 1);
    match world.record(id) {
        Some(RestoreRecord::File { cursor_offset, .. }) => assert_eq!(cursor_offset, 4),
        other => panic!("expected a file record, got {other:?}"),
    }
}

#[gpui::test]
async fn a_kotlin_file_is_in_kotlin_mode(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    world.open("a.kt").await;
    assert_eq!(world.rows()[0].mode, ModeName::new("kotlin-mode"));
}

#[gpui::test]
async fn a_file_without_a_language_is_in_fundamental_mode(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    world.open("notes.dat").await;
    assert_eq!(world.rows()[0].mode, ModeName::new("fundamental-mode"));
}

#[gpui::test]
async fn a_multi_buffer_editor_is_not_a_file_buffer(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    let project = world.project.clone();
    let mut buffers = Vec::new();
    for name in ["a.kt", "b.kt"] {
        let path = project.read_with(&world.cx, |project, cx| {
            project
                .find_project_path(PathBuf::from("/root").join(name), cx)
                .expect("the file is in the project")
        });
        let buffer = project
            .update(&mut world.cx, |project, cx| project.open_buffer(path, cx))
            .await
            .expect("the buffer opens");
        buffers.push(buffer);
    }
    let multibuffer = world.cx.new(|cx| {
        let mut multibuffer = MultiBuffer::new(Capability::ReadWrite);
        for (index, buffer) in buffers.iter().enumerate() {
            multibuffer.set_excerpts_for_path(
                PathKey::sorted(index as u64),
                buffer.clone(),
                [Point::new(0, 0)..Point::new(0, 3)],
                0,
                cx,
            );
        }
        multibuffer
    });
    let editor = world.cx.new_window_entity(|window, cx| {
        Editor::for_multibuffer(multibuffer, Some(project.clone()), window, cx)
    });
    world
        .workspace
        .update_in(&mut world.cx, |workspace, window, cx| {
            workspace.add_item_to_active_pane(Box::new(editor), None, true, window, cx)
        });
    world.cx.run_until_parked();
    assert!(world.rows().is_empty());
}

#[gpui::test]
async fn the_restore_record_carries_the_unsaved_text(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    let editor = world.open("a.kt").await;
    let id = world.rows()[0].id;
    assert_eq!(
        world.record(id),
        Some(RestoreRecord::File {
            path: "/root/a.kt".into(),
            cursor_offset: 0,
            unsaved_text: None,
        })
    );
    let buffer = world.buffer_of(&editor);
    buffer.update(&mut world.cx, |buffer, cx| {
        buffer.edit([(0..0, "// x\n")], None, cx)
    });
    let rows = world.rows();
    assert!(rows[0].dirty);
    let kind = world.cx.update(|_, cx| {
        live::LiveBuffers::global(cx)
            .unwrap()
            .read(cx)
            .kind(id)
            .unwrap()
    });
    assert_eq!(
        world.cx.update(|_, cx| kind.kill_check(cx)),
        KillCheck::Modified
    );
    match world.record(id) {
        Some(RestoreRecord::File { unsaved_text, .. }) => {
            assert_eq!(unsaved_text.as_deref(), Some("// x\nfun a() {}\n"));
        }
        other => panic!("expected a file record, got {other:?}"),
    }
}

/// Collects the events of the registry until the returned subscription is dropped.
fn collect_events(
    world: &mut World,
) -> (Rc<RefCell<Vec<LiveBuffersEvent>>>, Option<Subscription>) {
    let events = Rc::new(RefCell::new(Vec::new()));
    let sink = events.clone();
    let subscription = world.cx.update(|_, cx| {
        live::subscribe(cx, move |event, _| sink.borrow_mut().push(*event))
    });
    (events, subscription)
}

#[gpui::test]
async fn dirtying_a_file_emits_exactly_one_updated_and_no_changed(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    let editor = world.open("a.kt").await;
    let id = world.rows()[0].id;
    let buffer = world.buffer_of(&editor);
    let (events, _subscription) = collect_events(&mut world);

    buffer.update(&mut world.cx, |buffer, cx| {
        buffer.edit([(0..0, "// x\n")], None, cx)
    });
    world.cx.run_until_parked();

    assert!(world.rows()[0].dirty);
    assert_eq!(*events.borrow(), [LiveBuffersEvent::Updated(id)]);

    // Another edit of a buffer that is modified already changes no fact of its row.
    events.borrow_mut().clear();
    buffer.update(&mut world.cx, |buffer, cx| {
        buffer.edit([(0..0, "// y\n")], None, cx)
    });
    world.cx.run_until_parked();
    assert!(events.borrow().is_empty(), "{:?}", events.borrow());
}

#[gpui::test]
async fn a_file_row_has_its_project_relative_and_absolute_location(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    world.open("a.kt").await;
    world.open("sub/c.kt").await;

    let locations: Vec<_> = world.rows().into_iter().map(|row| row.location).collect();

    assert!(locations.contains(&Location::File {
        relative: "a.kt".into(),
        absolute: Some(PathBuf::from("/root/a.kt")),
    }));
    assert!(locations.contains(&Location::File {
        relative: "sub/c.kt".into(),
        absolute: Some(PathBuf::from("/root/sub/c.kt")),
    }));
}
