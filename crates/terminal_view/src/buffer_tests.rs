//! Tests of terminal buffers on the live buffer registry, over display-only terminals.

use std::{process::ExitStatus, rc::Rc};

use bongos_buffers_core::{
    live::{self, BufferKind as _, LiveBuffers},
    modes::{ModeKind, ModeRegistry},
};
use bongos_buffers_model::{BufferId, KillCheck, ModeName, ShowRule};
use gpui::{
    AppContext as _, BorrowAppContext as _, Entity, TestAppContext, VisualTestContext, WeakEntity,
};
use project::Project;
use settings::SettingsStore;
use terminal::{Terminal, TerminalBuilder, terminal_settings::AlternateScroll};
use util::paths::PathStyle;
use workspace::{
    AppState, CloseActiveItem, MultiWorkspace, Pane, SplitDirection, Workspace, item::ItemHandle,
};

use crate::{
    TerminalView,
    buffer::{TERMINAL_MODE, TerminalBuffer},
};

struct World {
    workspace: Entity<Workspace>,
    project: Entity<Project>,
    cx: VisualTestContext,
}

/// A window on an empty project with buffers on, or off when `enabled` is false.
async fn setup(enabled: bool, cx: &mut TestAppContext) -> World {
    let params = cx.update(|cx| {
        let params = AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        editor::init(cx);
        bongos_buffers_core::init(cx);
        crate::init(cx);
        params
    });
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.buffers.get_or_insert_default().enabled = Some(enabled);
            });
        });
    });
    let project = Project::test(params.fs.clone(), [], cx).await;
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
    fn display_only_terminal(&mut self) -> Entity<Terminal> {
        self.cx.update(|_, cx| {
            cx.new(|cx| {
                TerminalBuilder::new_display_only(
                    Default::default(),
                    AlternateScroll::On,
                    None,
                    0,
                    cx.background_executor(),
                    PathStyle::local(),
                )
                .subscribe(cx)
            })
        })
    }

    /// Registers a display-only terminal as a terminal buffer, with no view.
    fn register(&mut self) -> (BufferId, Rc<TerminalBuffer>, Entity<Terminal>) {
        let terminal = self.display_only_terminal();
        let kind = Rc::new(TerminalBuffer::new(
            terminal.clone(),
            Some(self.project.downgrade()),
        ));
        let project = Some(self.project.downgrade());
        let id = self
            .cx
            .update(|_, cx| live::register(kind.clone(), project, cx))
            .expect("the registry is installed");
        (id, kind, terminal)
    }

    fn active_pane(&mut self) -> Entity<Pane> {
        self.workspace
            .read_with(&self.cx, |workspace, _| workspace.active_pane().clone())
    }

    /// Shows the buffer in `pane` and returns the view the pane shows.
    fn show_in(&mut self, id: BufferId, pane: &Entity<Pane>) -> Entity<TerminalView> {
        let workspace = self.workspace.clone();
        self.cx
            .update(|window, cx| live::show(id, &workspace, pane, window, cx));
        self.cx.run_until_parked();
        pane.read_with(&self.cx, |pane, _| {
            pane.active_item()
                .and_then(|item| item.downcast::<TerminalView>())
                .expect("the pane shows a terminal view")
        })
    }

    fn show(&mut self, id: BufferId) -> Entity<TerminalView> {
        let pane = self.active_pane();
        self.show_in(id, &pane)
    }

    fn write(&mut self, terminal: &Entity<Terminal>, bytes: &[u8]) {
        self.cx
            .update(|_, cx| terminal.update(cx, |terminal, cx| terminal.write_output(bytes, cx)));
        self.cx.run_until_parked();
    }

    fn row_count(&mut self) -> usize {
        self.cx.update(|_, cx| live::list(cx).len())
    }
}

#[gpui::test]
async fn output_written_while_hidden_shows_in_a_new_view(cx: &mut TestAppContext) {
    let mut world = setup(true, cx).await;
    let (id, _kind, terminal) = world.register();

    world.write(&terminal, b"written while hidden\n");

    let view = world.show(id);
    let content = view.read_with(&world.cx, |view, cx| view.entity().read(cx).get_content());
    assert!(
        content.contains("written while hidden"),
        "the new view shows output written before it existed: {content:?}"
    );
    let same_terminal = view.read_with(&world.cx, |view, _| view.entity() == &terminal);
    assert!(same_terminal, "the view is made over the buffer's terminal");
}

#[gpui::test]
async fn bell_while_hidden_is_kept_on_the_model(cx: &mut TestAppContext) {
    let mut world = setup(true, cx).await;
    let (id, kind, terminal) = world.register();

    world.write(&terminal, b"ding\x07");

    assert!(terminal.read_with(&world.cx, |terminal, _| terminal.has_bell()));
    assert!(world.cx.update(|_, cx| kind.has_bell(cx)));
    let view = world.show(id);
    assert!(view.read_with(&world.cx, |view, cx| view.has_bell(cx)));
}

#[gpui::test]
async fn exit_while_hidden_shows_in_a_later_view(cx: &mut TestAppContext) {
    let mut world = setup(true, cx).await;
    let (id, kind, terminal) = world.register();
    assert!(!world.cx.update(|_, cx| kind.has_exited(cx)));

    world.cx.update(|_, cx| {
        terminal.update(cx, |terminal, cx| {
            terminal.simulate_child_exit(ExitStatus::default(), cx)
        })
    });
    world.cx.run_until_parked();

    assert!(world.cx.update(|_, cx| kind.has_exited(cx)));
    assert_eq!(world.row_count(), 1, "the exited terminal stays listed");
    let view = world.show(id);
    assert!(view.read_with(&world.cx, |view, cx| view.has_exited(cx)));
}

#[gpui::test]
async fn closing_the_window_of_a_terminal_keeps_it_alive(cx: &mut TestAppContext) {
    let mut world = setup(true, cx).await;
    let (id, _kind, terminal) = world.register();
    let weak: WeakEntity<Terminal> = terminal.downgrade();
    let first_pane = world.active_pane();
    let first_view = world.show(id);

    // The view moves to a second window; output written meanwhile is kept.
    let workspace = world.workspace.clone();
    let second_pane = world.cx.update(|window, cx| {
        workspace.update(cx, |workspace, cx| {
            workspace.split_pane(first_pane.clone(), SplitDirection::Right, window, cx)
        })
    });
    world.write(&terminal, b"before the move\n");
    let moved_view = world.show_in(id, &second_pane);
    world.write(&terminal, b"after the move\n");
    assert_eq!(moved_view.entity_id(), first_view.entity_id());
    let first_holds = first_pane.read_with(&world.cx, |pane, _| {
        pane.items()
            .any(|item| item.item_id() == first_view.entity_id())
    });
    assert!(!first_holds, "a terminal buffer is shown in one place");

    // `C-x 0`: the second window closes with its only tab.
    let close = world.cx.update(|window, cx| {
        second_pane.update(cx, |pane, cx| {
            pane.close_active_item(&CloseActiveItem::default(), window, cx)
        })
    });
    world.cx.run_until_parked();
    close.await.expect("the tab closes");
    world.cx.run_until_parked();
    let panes = world
        .workspace
        .read_with(&world.cx, |workspace, _| workspace.panes().len());
    assert_eq!(panes, 1, "the second window is gone");
    drop((terminal, first_view, moved_view));
    world.cx.run_until_parked();

    let terminal = weak
        .upgrade()
        .expect("the registry keeps the terminal alive");
    assert_eq!(world.row_count(), 1);
    let content = world.cx.update(|_, cx| terminal.read(cx).get_content());
    assert!(content.contains("before the move") && content.contains("after the move"));
}

#[gpui::test]
async fn key_context_carries_terminal_mode(cx: &mut TestAppContext) {
    let mut world = setup(true, cx).await;
    let (id, _kind, _terminal) = world.register();
    let view = world.show(id);

    let context = view.read_with(&world.cx, |view, cx| view.dispatch_context(cx));
    assert_eq!(context.get("major_mode"), Some(&TERMINAL_MODE.into()));
    assert!(context.contains("Terminal"));

    world.cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.buffers.get_or_insert_default().enabled = Some(false);
            });
        });
    });
    let context = view.read_with(&world.cx, |view, cx| view.dispatch_context(cx));
    assert_eq!(
        context.get("major_mode"),
        None,
        "no mode while buffers are off"
    );
}

#[gpui::test]
async fn terminal_kind_and_mode_are_registered(cx: &mut TestAppContext) {
    let mut world = setup(true, cx).await;
    assert_eq!(
        world.row_count(),
        0,
        "nothing is registered before a terminal"
    );
    let mode = world.cx.update(|_, cx| {
        cx.global::<ModeRegistry>()
            .get(&ModeName::new(TERMINAL_MODE))
            .cloned()
    });
    let mode = mode.expect("terminal-mode is registered");
    assert_eq!(mode.kind, ModeKind::Major);
    assert_eq!(mode.key_context.as_ref(), TERMINAL_MODE);

    let (id, kind, _terminal) = world.register();
    assert_eq!(kind.show_rule(), ShowRule::Moves);
    let rows = world.cx.update(|_, cx| live::list(cx));
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].id, id);
    assert_eq!(rows[0].kind, "terminal");
    assert_eq!(rows[0].mode.as_str(), TERMINAL_MODE);
    assert!(!rows[0].live, "a display-only terminal has no process");
    assert_eq!(
        world.cx.update(|_, cx| kind.kill_check(cx)),
        KillCheck::Clean
    );
    let view = world.show(id);
    let item_mode = world.cx.update(|_, cx| ItemHandle::major_mode(&view, cx));
    assert_eq!(item_mode.as_str(), TERMINAL_MODE);
}

#[gpui::test]
async fn killing_a_terminal_buffer_drops_the_terminal(cx: &mut TestAppContext) {
    let mut world = setup(true, cx).await;
    let (id, kind, terminal) = world.register();
    let weak = terminal.downgrade();
    drop(terminal);

    let kill = world.cx.update(|window, cx| kind.kill(window, cx));
    kill.await.expect("the kill succeeds");
    drop(kind);
    assert!(world.cx.update(|_, cx| live::remove(id, cx)));
    world.cx.run_until_parked();

    assert_eq!(world.row_count(), 0);
    assert!(
        world.cx.update(|_, cx| LiveBuffers::global(cx).is_some()),
        "the registry stays installed"
    );
    assert!(weak.upgrade().is_none(), "the terminal is dropped");
}

#[gpui::test]
async fn killing_a_terminal_buffer_ends_a_terminal_a_stray_view_holds(cx: &mut TestAppContext) {
    let mut world = setup(true, cx).await;
    let (id, kind, terminal) = world.register();
    terminal.update(&mut world.cx, |terminal, _| {
        terminal.simulate_running_process()
    });
    let weak = terminal.downgrade();
    drop(terminal);
    // A view the registry does not track, as one dragged into the terminal dock.
    let workspace = world.workspace.clone();
    let stray = world
        .cx
        .update(|window, cx| kind.new_view(&workspace, window, cx))
        .and_then(|item| item.downcast::<TerminalView>())
        .expect("the buffer makes a terminal view");
    assert_eq!(
        world.cx.update(|_, cx| kind.kill_check(cx)),
        KillCheck::Live(crate::buffer::RUNNING_PROCESS_REASON.to_string())
    );

    let kill = world.cx.update(|window, cx| kind.kill(window, cx));
    kill.await.expect("the kill succeeds");
    drop(kind);
    assert!(world.cx.update(|_, cx| live::remove(id, cx)));
    world.cx.run_until_parked();

    let terminal = weak.upgrade().expect("the stray view keeps the terminal");
    terminal.read_with(&world.cx, |terminal, _| {
        assert_eq!(terminal.shutdown_count(), 1, "the kill ends the terminal");
        assert!(!terminal.has_running_process());
    });
    assert!(stray.read_with(&world.cx, |view, cx| view.has_exited(cx)));
    assert_eq!(world.row_count(), 0);
}

/// A second OS window, on a project of its own, beside the world's.
struct SecondWindow {
    window: gpui::AnyWindowHandle,
    workspace: Entity<Workspace>,
    pane: Entity<Pane>,
}

async fn second_window(world: &World, cx: &mut TestAppContext) -> SecondWindow {
    let fs = world
        .project
        .read_with(cx, |project, _| project.fs().clone());
    let project = Project::test(fs, [], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .expect("the window holds a workspace");
    cx.run_until_parked();
    let pane = workspace.read_with(cx, |workspace, _| workspace.active_pane().clone());
    SecondWindow {
        window: window.into(),
        workspace,
        pane,
    }
}

impl SecondWindow {
    fn show(&self, id: BufferId, cx: &mut TestAppContext) {
        cx.update_window(self.window, |_, window, cx| {
            live::show(id, &self.workspace, &self.pane, window, cx)
        })
        .expect("the window is open");
        cx.run_until_parked();
    }

    fn terminal_views(&self, cx: &mut TestAppContext) -> Vec<Entity<TerminalView>> {
        self.pane.read_with(cx, |pane, _| {
            pane.items()
                .filter_map(|item| item.downcast::<TerminalView>())
                .collect()
        })
    }
}

fn held_windows(id: BufferId, cx: &mut TestAppContext) -> Vec<gpui::AnyWindowHandle> {
    cx.update(|cx| {
        LiveBuffers::global(cx)
            .expect("registry installed")
            .read(cx)
            .held_views(id)
            .iter()
            .map(|view| view.window)
            .collect()
    })
}

#[gpui::test]
async fn a_terminal_shown_in_one_os_window_requested_in_another_leaves_the_first(
    cx: &mut TestAppContext,
) {
    let mut world = setup(true, cx).await;
    let b = second_window(&world, cx).await;
    let pane_a = world.active_pane();
    let (id, _kind, terminal) = world.register();
    let view_a = world.show(id);

    b.show(id, cx);

    let in_b = b.terminal_views(cx);
    assert_eq!(in_b.len(), 1, "the second window shows the terminal");
    assert_ne!(in_b[0].entity_id(), view_a.entity_id(), "with a new view");
    assert!(in_b[0].read_with(cx, |view, _| view.entity() == &terminal));
    let left_a = pane_a.read_with(cx, |pane, _| {
        pane.items()
            .all(|item| item.item_id() != view_a.entity_id())
    });
    assert!(left_a, "the first window no longer shows it");
    assert_eq!(held_windows(id, cx), vec![b.window]);
    let rows = cx.update(|cx| live::list(cx));
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].shown_in, vec![b.window]);
}

#[gpui::test]
async fn closing_an_os_window_keeps_its_terminal_running(cx: &mut TestAppContext) {
    let mut world = setup(true, cx).await;
    let b = second_window(&world, cx).await;
    let (id, _kind, terminal) = world.register();
    terminal.update(&mut world.cx, |terminal, _| {
        terminal.simulate_running_process()
    });
    let weak = terminal.downgrade();
    drop(terminal);
    let view_a = world.show(id);
    drop(view_a);

    let window_a = world.cx.update(|window, _| window.window_handle());
    cx.update_window(window_a, |_, window, _| window.remove_window())
        .expect("the window is open");
    cx.run_until_parked();

    let terminal = weak.upgrade().expect("the registry keeps the terminal");
    assert!(
        terminal.read_with(cx, |terminal, _| terminal.has_running_process()),
        "its process still runs"
    );
    assert_eq!(
        terminal.read_with(cx, |terminal, _| terminal.shutdown_count()),
        0
    );
    let rows = cx.update(|cx| live::list(cx));
    assert_eq!(rows.len(), 1);
    assert!(rows[0].live);
    assert!(rows[0].shown_in.is_empty());

    b.show(id, cx);
    let in_b = b.terminal_views(cx);
    assert_eq!(in_b.len(), 1);
    assert!(in_b[0].read_with(cx, |view, _| view.entity() == &terminal));
}

#[gpui::test]
async fn output_arriving_during_a_move_between_os_windows_is_kept(cx: &mut TestAppContext) {
    let mut world = setup(true, cx).await;
    let b = second_window(&world, cx).await;
    let (id, _kind, terminal) = world.register();
    world.show(id);
    world.write(&terminal, b"before the move\n");

    // The move and output in one turn: output written as the old view goes and the new one comes.
    cx.update_window(b.window, |_, window, cx| {
        terminal.update(cx, |terminal, cx| {
            terminal.write_output(b"as it leaves\n", cx)
        });
        live::show(id, &b.workspace, &b.pane, window, cx);
        terminal.update(cx, |terminal, cx| {
            terminal.write_output(b"as it arrives\n", cx)
        });
    })
    .expect("the window is open");
    cx.run_until_parked();
    world.write(&terminal, b"after the move\n");

    let in_b = b.terminal_views(cx);
    assert_eq!(in_b.len(), 1);
    let content = in_b[0].read_with(cx, |view, cx| view.entity().read(cx).get_content());
    for line in [
        "before the move",
        "as it leaves",
        "as it arrives",
        "after the move",
    ] {
        assert!(content.contains(line), "{line:?} is kept: {content:?}");
    }
}
