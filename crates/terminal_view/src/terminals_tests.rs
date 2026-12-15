//! Tests of task spawning through `terminals`: into terminal buffers while buffers are enabled,
//! into the terminal panel while they are off. Tasks run in display-only terminals that simulate
//! their process.

use std::process::ExitStatus;

use anyhow::Result;
use bongos_buffers_core::live;
use gpui::{BorrowAppContext as _, Entity, Task, TestAppContext, VisualTestContext};
use settings::SettingsStore;
use task::{RevealStrategy, RevealTarget, SpawnInTerminal, TaskId};
use terminal::Terminal;
use workspace::{AppState, MultiWorkspace, Workspace};

use crate::{TerminalView, terminals};

struct World {
    workspace: Entity<Workspace>,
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
        terminals::use_display_only_terminals(cx);
        params
    });
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.buffers.get_or_insert_default().enabled = Some(enabled);
            });
        });
    });
    let project = project::Project::test(params.fs.clone(), [], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .expect("the window holds a workspace");
    let cx = VisualTestContext::from_window(window.into(), cx);
    World { workspace, cx }
}

fn build_task() -> SpawnInTerminal {
    SpawnInTerminal {
        id: TaskId("build".to_string()),
        full_label: "build".to_string(),
        label: "build".to_string(),
        command: Some("make".to_string()),
        reveal: RevealStrategy::Always,
        reveal_target: RevealTarget::Dock,
        ..Default::default()
    }
}

impl World {
    /// Spawns `task` the way a scheduled task does: through the workspace's task spawner.
    fn spawn(&mut self, task: SpawnInTerminal) -> Task<Option<Result<ExitStatus>>> {
        let workspace = self.workspace.clone();
        let spawned = self.cx.update(|window, cx| {
            workspace.update(cx, |workspace, cx| {
                workspace.spawn_in_terminal(task, window, cx)
            })
        });
        self.cx.run_until_parked();
        spawned
    }

    fn active_terminal_view(&mut self) -> Option<Entity<TerminalView>> {
        self.workspace.read_with(&self.cx, |workspace, cx| {
            workspace
                .active_item(cx)
                .and_then(|item| item.downcast::<TerminalView>())
        })
    }

    fn task_label(&mut self, terminal: &Entity<Terminal>) -> Option<String> {
        terminal.read_with(&self.cx, |terminal, _| {
            terminal
                .task()
                .map(|task| task.spawned_task.full_label.clone())
        })
    }

    fn set_buffers_enabled(&mut self, enabled: bool) {
        self.cx.update(|_, cx| {
            cx.update_global::<SettingsStore, _>(|store, cx| {
                store.update_user_settings(cx, |content| {
                    content.buffers.get_or_insert_default().enabled = Some(enabled);
                });
            });
        });
        self.cx.run_until_parked();
    }

    fn has_panel(&mut self) -> bool {
        self.workspace.read_with(&self.cx, |workspace, cx| {
            terminals::panel(workspace, cx).is_some()
        })
    }

    fn exit(&mut self, terminal: &Entity<Terminal>) {
        self.cx.update(|_, cx| {
            terminal.update(cx, |terminal, cx| {
                terminal.simulate_child_exit(ExitStatus::default(), cx)
            })
        });
        self.cx.run_until_parked();
    }
}

#[gpui::test]
async fn a_task_spawns_as_a_terminal_buffer_in_the_active_window(cx: &mut TestAppContext) {
    let mut world = setup(true, cx).await;

    let run = world.spawn(build_task());

    let rows = world.cx.update(|_, cx| live::list(cx));
    assert_eq!(rows.len(), 1, "the task got one buffer");
    assert_eq!(rows[0].kind, "terminal");
    assert!(rows[0].live, "the task's process runs");
    let window = world.cx.update(|window, _| window.window_handle());
    assert_eq!(rows[0].shown_in, vec![window], "shown in the active window");
    let view = world
        .active_terminal_view()
        .expect("the active pane shows the task's terminal");
    let terminal = view.read_with(&world.cx, |view, _| view.terminal().clone());
    assert_eq!(world.task_label(&terminal).as_deref(), Some("build"));
    assert_eq!(
        world
            .cx
            .update(|_, cx| terminals::buffer_for_terminal(&terminal, cx)),
        Some(rows[0].id)
    );
    let has_panel = world.workspace.read_with(&world.cx, |workspace, cx| {
        terminals::panel(workspace, cx).is_some()
    });
    assert!(!has_panel, "the task needed no terminal panel");

    world.exit(&terminal);
    let status = run.await.expect("the spawn was not cancelled");
    assert!(status.expect("the task ran").success());
}

#[gpui::test]
async fn rerunning_a_task_reuses_its_terminal_buffer(cx: &mut TestAppContext) {
    let mut world = setup(true, cx).await;
    let first_run = world.spawn(build_task());
    let view = world
        .active_terminal_view()
        .expect("the first run is shown");
    let first = view.read_with(&world.cx, |view, _| view.terminal().clone());
    let id = world
        .cx
        .update(|_, cx| terminals::buffer_for_terminal(&first, cx))
        .expect("the first run is a buffer");
    world.exit(&first);
    first_run
        .await
        .expect("the first run was not cancelled")
        .ok();

    let second_run = world.spawn(build_task());

    let rows = world.cx.update(|_, cx| live::list(cx));
    assert_eq!(rows.len(), 1, "the rerun made no second buffer");
    assert_eq!(rows[0].id, id, "the rerun runs in the same buffer");
    assert!(rows[0].live, "the rerun's process runs");
    let shown = world.active_terminal_view().expect("the rerun is shown");
    assert_eq!(
        shown.entity_id(),
        view.entity_id(),
        "the buffer kept its view"
    );
    let second = shown.read_with(&world.cx, |view, _| view.terminal().clone());
    assert_ne!(second, first, "the view shows the rerun's terminal");
    assert_eq!(world.task_label(&second).as_deref(), Some("build"));
    assert_eq!(
        world
            .cx
            .update(|_, cx| terminals::buffer_for_terminal(&second, cx)),
        Some(id)
    );

    world.exit(&second);
    let status = second_run.await.expect("the rerun was not cancelled");
    assert!(status.expect("the rerun ran").success());
}

#[gpui::test]
async fn tasks_go_to_the_terminal_panel_while_buffers_are_off(cx: &mut TestAppContext) {
    let mut world = setup(false, cx).await;
    let workspace = world.workspace.downgrade();
    let load = world.cx.update(|window, cx| {
        window.spawn(cx, async move |cx| {
            terminals::load_panel(workspace, cx.clone()).await
        })
    });
    load.await.expect("the panel loads");

    let run = world.spawn(build_task());

    let views = world.workspace.read_with(&world.cx, |workspace, cx| {
        assert!(
            terminals::panel(workspace, cx).is_some(),
            "the panel is loaded"
        );
        terminals::terminal_views(workspace, cx)
    });
    assert_eq!(views.len(), 1, "the task runs in the panel");
    let terminal = views[0].read_with(&world.cx, |view, _| view.terminal().clone());
    assert_eq!(world.task_label(&terminal).as_deref(), Some("build"));
    assert!(
        world.active_terminal_view().is_none(),
        "no center pane shows the task"
    );
    assert!(
        world.cx.update(|_, cx| live::list(cx)).is_empty(),
        "no buffer is registered while buffers are off"
    );

    world.exit(&terminal);
    let status = run.await.expect("the spawn was not cancelled");
    assert!(status.expect("the task ran").success());
}

#[gpui::test]
async fn turning_buffers_off_sends_tasks_to_a_terminal_panel(cx: &mut TestAppContext) {
    let mut world = setup(true, cx).await;
    assert!(!world.has_panel(), "no panel while buffers are on");

    world.set_buffers_enabled(false);
    let run = world.spawn(build_task());

    assert!(world.has_panel(), "the task loaded the terminal panel");
    let views = world.workspace.read_with(&world.cx, |workspace, cx| {
        terminals::terminal_views(workspace, cx)
    });
    assert_eq!(views.len(), 1, "the task runs in the panel");
    let terminal = views[0].read_with(&world.cx, |view, _| view.terminal().clone());
    assert_eq!(world.task_label(&terminal).as_deref(), Some("build"));
    assert!(
        world.cx.update(|_, cx| live::list(cx)).is_empty(),
        "no buffer is registered while buffers are off"
    );

    world.exit(&terminal);
    let status = run.await.expect("the spawn was not cancelled");
    assert!(status.expect("the task ran").success());
}

#[gpui::test]
async fn turning_buffers_on_makes_tasks_terminal_buffers(cx: &mut TestAppContext) {
    let mut world = setup(false, cx).await;
    let workspace = world.workspace.downgrade();
    let load = world.cx.update(|window, cx| {
        window.spawn(cx, async move |cx| {
            terminals::load_panel(workspace, cx.clone()).await
        })
    });
    load.await.expect("the panel loads");

    world.set_buffers_enabled(true);
    let run = world.spawn(build_task());

    let rows = world.cx.update(|_, cx| live::list(cx));
    assert_eq!(rows.len(), 1, "the task got a buffer");
    assert_eq!(rows[0].kind, "terminal");
    let view = world
        .active_terminal_view()
        .expect("the active pane shows the task's terminal");
    let terminal = view.read_with(&world.cx, |view, _| view.terminal().clone());
    assert_eq!(world.task_label(&terminal).as_deref(), Some("build"));
    assert_eq!(
        world
            .cx
            .update(|_, cx| terminals::buffer_for_terminal(&terminal, cx)),
        Some(rows[0].id)
    );

    world.exit(&terminal);
    let status = run.await.expect("the spawn was not cancelled");
    assert!(status.expect("the task ran").success());
}

#[gpui::test]
async fn a_rerun_waiting_on_a_killed_buffer_gets_a_new_buffer(cx: &mut TestAppContext) {
    let mut world = setup(true, cx).await;
    let first_run = world.spawn(build_task());
    let view = world
        .active_terminal_view()
        .expect("the first run is shown");
    let first = view.read_with(&world.cx, |view, _| view.terminal().clone());
    let killed = world
        .cx
        .update(|_, cx| terminals::buffer_for_terminal(&first, cx))
        .expect("the first run is a buffer");

    let second_run = world.spawn(build_task());
    assert_eq!(
        world.cx.update(|_, cx| terminals::deferred_spawn_count(cx)),
        1,
        "the rerun waits for the first run"
    );
    world.cx.update(|_, cx| live::remove(killed, cx));
    world.exit(&first);
    first_run
        .await
        .expect("the first run was not cancelled")
        .ok();

    let rows = world.cx.update(|_, cx| live::list(cx));
    assert_eq!(rows.len(), 1, "the rerun got one buffer");
    assert_ne!(rows[0].id, killed, "the rerun is not in the killed buffer");
    let second = world
        .cx
        .update(|_, cx| {
            live::views_of(rows[0].id, cx)
                .into_iter()
                .find_map(|(_, _, item)| item.downcast::<TerminalView>())
        })
        .expect("the rerun's buffer is shown")
        .read_with(&world.cx, |view, _| view.terminal().clone());
    assert_ne!(second, first);
    assert_eq!(
        world.cx.update(|_, cx| terminals::deferred_spawn_count(cx)),
        0,
        "the finished spawn left no entry"
    );

    world.exit(&second);
    let status = second_run.await.expect("the rerun was not cancelled");
    assert!(status.expect("the rerun ran").success());
}
