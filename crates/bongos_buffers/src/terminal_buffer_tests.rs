//! Tests of terminal buffers in windows and kills, over display-only terminals.

use bongos_buffers_core::live;
use bongos_buffers_model::BufferId;
use bongos_minibuffer::ReadKeyView;
use bongos_window::actions::SplitWindowRight;
use gpui::{
    AppContext as _, BorrowAppContext as _, Entity, Focusable as _, TestAppContext,
    VisualTestContext, WeakEntity,
};
use project::Project;
use settings::SettingsStore;
use terminal::{Terminal, TerminalBuilder, terminal_settings::AlternateScroll};
use terminal_view::{
    TerminalView,
    buffer::{RUNNING_PROCESS_REASON, register_terminal_buffer},
};
use util::paths::PathStyle;
use workspace::{AppState, MinibufferRouting, MultiWorkspace, Pane, Workspace, item::ItemHandle};

struct World {
    workspace: Entity<Workspace>,
    project: Entity<Project>,
    cx: VisualTestContext,
}

async fn setup(cx: &mut TestAppContext) -> World {
    let params = cx.update(|cx| {
        let params = AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        command_palette_hooks::init(cx);
        editor::init(cx);
        bongos_minibuffer::init(cx);
        bongos_emacs::init(cx);
        bongos_navigation::init(cx);
        bongos_buffers_core::init(cx);
        bongos_window::init(cx);
        terminal_view::init(cx);
        crate::init(cx);
        cx.default_global::<MinibufferRouting>();
        params
    });
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.buffers.get_or_insert_default().enabled = Some(true);
            });
        });
    });
    let project = Project::test(params.fs.clone(), [], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .expect("the window holds a workspace");
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    cx.run_until_parked();
    let pane = workspace.read_with(&cx, |workspace, _| workspace.active_pane().clone());
    cx.update(|window, cx| window.focus(&pane.focus_handle(cx), cx));
    cx.run_until_parked();
    World {
        workspace,
        project,
        cx,
    }
}

impl World {
    /// A new display-only terminal registered as a buffer, with no view.
    fn register(&mut self) -> (BufferId, Entity<Terminal>) {
        let project = self.project.downgrade();
        self.cx.update(|_, cx| {
            let terminal = cx.new(|cx| {
                TerminalBuilder::new_display_only(
                    Default::default(),
                    AlternateScroll::On,
                    None,
                    0,
                    cx.background_executor(),
                    PathStyle::local(),
                )
                .subscribe(cx)
            });
            let id = register_terminal_buffer(terminal.clone(), Some(project), cx)
                .expect("the registry is installed");
            (id, terminal)
        })
    }

    fn center_panes(&mut self) -> Vec<Entity<Pane>> {
        self.cx
            .update(|_, cx| self.workspace.read(cx).center_panes())
    }

    fn show(&mut self, id: BufferId, pane: &Entity<Pane>) {
        let workspace = self.workspace.clone();
        self.cx
            .update(|window, cx| live::show(id, &workspace, pane, window, cx));
        self.cx.run_until_parked();
    }

    fn write(&mut self, terminal: &Entity<Terminal>, bytes: &[u8]) {
        self.cx
            .update(|_, cx| terminal.update(cx, |terminal, cx| terminal.write_output(bytes, cx)));
        self.cx.run_until_parked();
    }

    /// The buffer the active tab of `pane` belongs to.
    fn shown(&mut self, pane: &Entity<Pane>) -> Option<BufferId> {
        self.cx.update(|_, cx| {
            let item = pane.read(cx).active_item()?;
            live::id_for_item(item.as_ref(), cx)
        })
    }

    fn views(&mut self, pane: &Entity<Pane>) -> Vec<Entity<TerminalView>> {
        self.cx.update(|_, cx| {
            pane.read(cx)
                .items()
                .filter_map(|item| item.downcast::<TerminalView>())
                .collect()
        })
    }

    fn content(&mut self, view: &Entity<TerminalView>) -> String {
        view.read_with(&self.cx, |view, cx| view.entity().read(cx).get_content())
    }

    fn prompt(&mut self) -> Option<String> {
        self.workspace.read_with(&self.cx, |workspace, cx| {
            workspace
                .active_modal::<ReadKeyView>(cx)
                .map(|view| view.read(cx).prompt_text().to_string())
        })
    }
}

#[gpui::test]
async fn split_right_moves_a_terminal_buffer_and_keeps_its_output(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    let pane = world.center_panes().remove(0);
    let (_older, _) = world.register();
    let (recent, _) = world.register();
    let (id, terminal) = world.register();
    world.show(id, &pane);
    world.write(&terminal, b"before the move\n");
    let view = world.views(&pane).remove(0);

    world.cx.dispatch_action(SplitWindowRight);
    world.cx.run_until_parked();
    world.write(&terminal, b"after the move\n");

    let panes = world.center_panes();
    assert_eq!(panes.len(), 2);
    assert_eq!(panes[0], pane);
    let moved = world.views(&panes[1]);
    assert_eq!(moved.len(), 1, "the one view moved to the new pane");
    assert_eq!(moved[0].entity_id(), view.entity_id());
    assert_eq!(world.shown(&panes[1]), Some(id));
    assert!(
        world
            .views(&pane)
            .iter()
            .all(|old| old.entity_id() != view.entity_id()),
        "the old pane no longer holds the view"
    );
    assert_eq!(
        world.shown(&pane),
        Some(recent),
        "the window it left shows the most recent other buffer"
    );
    let content = world.content(&moved[0]);
    assert!(content.contains("before the move"), "{content:?}");
    assert!(content.contains("after the move"), "{content:?}");
    let same_terminal = view.read_with(&world.cx, |view, _| view.entity() == &terminal);
    assert!(same_terminal, "the terminal entity is the same");
}

#[gpui::test]
async fn killing_a_live_terminal_asks_and_its_process_ends_with_the_last_handle(
    cx: &mut TestAppContext,
) {
    let mut world = setup(cx).await;
    let pane = world.center_panes().remove(0);
    let (id, terminal) = world.register();
    world.show(id, &pane);
    terminal.update(&mut world.cx, |terminal, _| {
        terminal.simulate_running_process()
    });
    let weak: WeakEntity<Terminal> = terminal.downgrade();
    let workspace = world.workspace.clone();

    let kill = world
        .cx
        .update(|window, cx| live::kill_many(vec![id], &workspace, window, cx));
    world.cx.run_until_parked();
    assert_eq!(
        world.prompt(),
        Some(format!("{RUNNING_PROCESS_REASON}; kill buffer anyway? "))
    );

    // No keeps it, and the process runs on.
    world.cx.simulate_keystrokes("n");
    world.cx.run_until_parked();
    kill.await.unwrap();
    assert_eq!(world.prompt(), None);
    assert_eq!(world.shown(&pane), Some(id));
    assert!(weak.upgrade().is_some());

    // Yes kills it; with the views closed nothing holds the terminal but the test.
    let kill = world
        .cx
        .update(|window, cx| live::kill_many(vec![id], &workspace, window, cx));
    world.cx.run_until_parked();
    world.cx.simulate_keystrokes("y");
    world.cx.run_until_parked();
    kill.await.unwrap();
    assert_ne!(
        world.shown(&pane),
        Some(id),
        "the killed buffer is no longer shown"
    );
    assert!(weak.upgrade().is_some(), "the test still holds a handle");
    drop(terminal);
    world.cx.run_until_parked();
    assert!(
        weak.upgrade().is_none(),
        "the process ends when the last handle drops"
    );
}
