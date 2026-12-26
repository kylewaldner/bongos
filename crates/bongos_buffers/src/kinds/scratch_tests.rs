//! Tests of scratch buffers on the live buffer registry.

use std::{cell::RefCell, path::PathBuf, rc::Rc, sync::Arc};

use bongos_buffers_core::live::{self, BufferRow, LiveBuffersEvent};
use bongos_buffers_model::Location;
use gpui::{BorrowAppContext as _, Entity, Focusable as _, TestAppContext, VisualTestContext};
use language::{Language, LanguageConfig, LanguageMatcher};
use project::Project;
use serde_json::json;
use settings::SettingsStore;
use workspace::{AppState, MultiWorkspace, OpenOptions, Pane, Workspace};

use crate::actions::Scratch;
use crate::registry::ScratchBuffers;

struct World {
    workspace: Entity<Workspace>,
    cx: VisualTestContext,
}

/// A window on `/root` with `a.kt`, where scratch buffers are on.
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
                content.scratch_buffers.get_or_insert_default().enabled = Some(true);
            });
        });
    });
    params
        .fs
        .as_fake()
        .insert_tree("/root", json!({ "a.kt": "fun a() {}\n" }))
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
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    workspace.update_in(&mut cx, |workspace, window, cx| {
        window.focus(&workspace.active_pane().read(cx).focus_handle(cx), cx);
    });
    cx.run_until_parked();
    World { workspace, cx }
}

impl World {
    async fn open(&mut self, name: &str) -> Box<dyn workspace::ItemHandle> {
        let path = PathBuf::from("/root").join(name);
        let task = self
            .workspace
            .update_in(&mut self.cx, |workspace, window, cx| {
                workspace.open_abs_path(path, OpenOptions::default(), window, cx)
            });
        let item = task.await.expect("the file opens");
        self.cx.run_until_parked();
        item
    }

    fn scratch(&mut self) {
        self.cx.dispatch_action(Scratch);
        self.cx.run_until_parked();
    }

    fn rows(&mut self) -> Vec<BufferRow> {
        self.cx.update(|_, cx| live::list(cx))
    }

    fn scratch_rows(&mut self) -> Vec<BufferRow> {
        self.rows()
            .into_iter()
            .filter(|row| row.name.as_ref() == "*scratch*")
            .collect()
    }

    fn pane(&mut self) -> Entity<Pane> {
        self.workspace
            .read_with(&self.cx, |workspace, _| workspace.active_pane().clone())
    }

    fn scratch_names(&mut self) -> Vec<String> {
        self.cx.update(|_, cx| {
            ScratchBuffers::global(cx)
                .expect("the registry is installed")
                .read(cx)
                .names()
                .map(str::to_string)
                .collect()
        })
    }

    fn active_text(&mut self) -> Option<String> {
        let pane = self.pane();
        pane.read_with(&self.cx, |pane, cx| {
            let item = pane.active_item()?;
            let editor = item.downcast::<editor::Editor>()?;
            let buffer = editor.read(cx).buffer().read(cx).as_singleton()?;
            ScratchBuffers::global(cx)?
                .read(cx)
                .name_of(&buffer)
                .map(str::to_string)
        })
    }
}

#[gpui::test]
async fn the_scratch_command_registers_the_scratch_buffer(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    world.scratch();
    let rows = world.scratch_rows();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].kind, "scratch");
    assert_eq!(rows[0].mode.as_str(), "scratch-mode");
    assert!(!rows[0].dirty);
    assert_eq!(rows[0].shown_in.len(), 1);
    assert!(cx.update(|cx| {
        cx.global::<bongos_buffers_core::modes::ModeRegistry>()
            .contains(&bongos_buffers_model::ModeName::new("scratch-mode"))
    }));
}

#[gpui::test]
async fn closing_the_tab_hides_the_scratch_buffer(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    world.open("a.kt").await;
    world.scratch();
    let pane = world.pane();
    let item = pane
        .read_with(&world.cx, |pane, _| pane.active_item())
        .expect("the scratch buffer is shown");
    let close = pane.update_in(&mut world.cx, |pane, window, cx| {
        pane.close_item_by_id(item.item_id(), workspace::SaveIntent::Close, window, cx)
    });
    close.await.expect("the tab closes");
    world.cx.run_until_parked();
    let rows = world.scratch_rows();
    assert_eq!(rows.len(), 1);
    assert!(rows[0].shown_in.is_empty());
    assert_eq!(world.scratch_names(), vec!["*scratch*".to_string()]);
}

#[gpui::test]
async fn killing_the_scratch_buffer_frees_its_name(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    world.open("a.kt").await;
    world.scratch();
    let id = world.scratch_rows()[0].id;
    let workspace = world.workspace.clone();
    let kill = world
        .cx
        .update(|window, cx| live::kill(id, &workspace, window, cx));
    kill.await.expect("the kill ends");
    world.cx.run_until_parked();
    assert!(world.scratch_rows().is_empty());
    assert!(world.scratch_names().is_empty());
}

#[gpui::test]
async fn a_scratch_buffer_lists_once(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    world.open("a.kt").await;
    world.scratch();
    world.scratch();
    assert_eq!(world.scratch_rows().len(), 1);
    let id = world.scratch_rows()[0].id;
    // A second pane shows it too: still one entry.
    let workspace = world.workspace.clone();
    let split = workspace.update_in(&mut world.cx, |workspace, window, cx| {
        workspace.split_pane(
            workspace.active_pane().clone(),
            workspace::SplitDirection::Right,
            window,
            cx,
        )
    });
    world
        .cx
        .update(|window, cx| live::show(id, &workspace, &split, window, cx));
    world.cx.run_until_parked();
    assert_eq!(world.scratch_rows().len(), 1);
    assert_eq!(world.scratch_rows()[0].id, id);
}

#[gpui::test]
async fn an_emptied_window_shows_the_scratch_buffer(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    let item = world.open("a.kt").await;
    assert!(world.scratch_rows().is_empty());
    world
        .cx
        .update(|window, cx| live::hide(item.as_ref(), window, cx));
    world.cx.run_until_parked();
    assert_eq!(world.active_text().as_deref(), Some("*scratch*"));
    assert_eq!(world.scratch_rows().len(), 1);
}

#[gpui::test]
async fn a_scratch_buffer_whose_dirty_state_changes_emits_exactly_one_updated(
    cx: &mut TestAppContext,
) {
    let mut world = setup(cx).await;
    world.scratch();
    let id = world.scratch_rows()[0].id;
    let buffer = world.cx.update(|_, cx| {
        ScratchBuffers::global(cx)
            .expect("the registry is installed")
            .read(cx)
            .get("*scratch*")
            .expect("the scratch buffer exists")
            .buffer
            .clone()
    });
    let events = Rc::new(RefCell::new(Vec::new()));
    let sink = events.clone();
    let _subscription = world
        .cx
        .update(|_, cx| live::subscribe(cx, move |event, _| sink.borrow_mut().push(*event)));

    // A discardable buffer is never dirty, so edits change nothing in its row; losing the
    // discardable flag is what changes its dirty state.
    buffer.update(&mut world.cx, |buffer, cx| {
        buffer.edit([(0..0, "draft")], None, cx)
    });
    world.cx.run_until_parked();
    assert!(events.borrow().is_empty(), "{:?}", events.borrow());
    buffer.update(&mut world.cx, |buffer, cx| {
        buffer.set_discardable(false, cx)
    });
    world.cx.run_until_parked();

    assert_eq!(*events.borrow(), [LiveBuffersEvent::Updated(id)]);
    assert_eq!(world.scratch_rows()[0].location, Location::None);
}
