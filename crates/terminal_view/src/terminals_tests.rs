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

    fn shown_terminal(&mut self) -> Entity<Terminal> {
        self.active_terminal_view()
            .expect("the active pane shows a terminal")
            .read_with(&self.cx, |view, _| view.terminal().clone())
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
    // Two concurrent runs of the task, each in its own buffer. They spawn through
    // `terminals::spawn_task` so nothing else waits on their completion.
    let concurrent = SpawnInTerminal {
        allow_concurrent_runs: true,
        use_new_terminal: true,
        ..build_task()
    };
    let workspace = world.workspace.clone();
    let mut runs = Vec::new();
    for _ in 0..2 {
        let spawn = world
            .cx
            .update(|window, cx| terminals::spawn_task(&workspace, &concurrent, window, cx));
        world.cx.run_until_parked();
        let terminal = spawn.await.expect("the concurrent run spawns");
        runs.push(terminal.upgrade().expect("the run's terminal lives"));
    }
    let rows = world.cx.update(|_, cx| live::list(cx));
    assert_eq!(rows.len(), 2, "each concurrent run got a buffer");
    let killed_terminal = runs.pop().expect("two runs");
    let older_terminal = runs.pop().expect("two runs");
    assert_ne!(older_terminal, killed_terminal);
    let older = world
        .cx
        .update(|_, cx| terminals::buffer_for_terminal(&older_terminal, cx))
        .expect("the older run is a buffer");
    let killed = world
        .cx
        .update(|_, cx| terminals::buffer_for_terminal(&killed_terminal, cx))
        .expect("the newer run is a buffer");

    // A rerun that reuses the newest buffer waits for the older run to end.
    let rerun = world.spawn(build_task());
    assert_eq!(
        world.cx.update(|_, cx| terminals::deferred_spawn_count(cx)),
        1,
        "the rerun waits for the older run"
    );
    // The user kills the buffer the rerun would reuse, then the older run ends.
    world.cx.update(|_, cx| live::remove(killed, cx));
    world.exit(&older_terminal);

    let rows = world.cx.update(|_, cx| live::list(cx));
    assert!(
        rows.iter().all(|row| row.id != killed),
        "the killed buffer stays gone"
    );
    let new_rows: Vec<_> = rows.iter().filter(|row| row.id != older).collect();
    assert_eq!(new_rows.len(), 1, "the rerun got a new buffer");
    let rerun_terminal = world.shown_terminal();
    assert_ne!(rerun_terminal, older_terminal);
    assert_ne!(rerun_terminal, killed_terminal);
    assert_eq!(
        world
            .cx
            .update(|_, cx| terminals::buffer_for_terminal(&rerun_terminal, cx)),
        Some(new_rows[0].id),
        "the shown rerun is the new buffer"
    );
    assert_eq!(world.task_label(&rerun_terminal).as_deref(), Some("build"));
    assert_eq!(
        world.cx.update(|_, cx| terminals::deferred_spawn_count(cx)),
        0,
        "the finished spawn left no entry"
    );

    world.exit(&killed_terminal);
    world.exit(&rerun_terminal);
    let status = rerun.await.expect("the rerun was not cancelled");
    assert!(status.expect("the rerun ran").success());
}

#[gpui::test]
async fn every_waiter_hears_a_task_end(cx: &mut TestAppContext) {
    let mut world = setup(true, cx).await;
    let run = world.spawn(build_task());
    let terminal = world.shown_terminal();
    let (first, second) = world.cx.update(|_, cx| {
        let terminal = terminal.read(cx);
        (
            terminal.wait_for_completed_task(cx),
            terminal.wait_for_completed_task(cx),
        )
    });

    world.exit(&terminal);

    assert!(
        first
            .await
            .expect("the first waiter hears the end")
            .success()
    );
    assert!(
        second
            .await
            .expect("the second waiter hears the end")
            .success()
    );
    let status = run.await.expect("the spawn was not cancelled");
    assert!(status.expect("the task ran").success());
}

#[gpui::test]
async fn a_rerun_waiting_in_a_closed_window_leaves_no_entry(cx: &mut TestAppContext) {
    let world = setup(true, cx).await;
    let World {
        workspace,
        cx: mut window_cx,
    } = world;
    let concurrent = SpawnInTerminal {
        allow_concurrent_runs: true,
        use_new_terminal: true,
        ..build_task()
    };
    let mut runs = Vec::new();
    for _ in 0..2 {
        let spawn = window_cx
            .update(|window, cx| terminals::spawn_task(&workspace, &concurrent, window, cx));
        window_cx.run_until_parked();
        let terminal = spawn.await.expect("the concurrent run spawns");
        runs.push(terminal.upgrade().expect("the run's terminal lives"));
    }
    let rerun =
        window_cx.update(|window, cx| terminals::spawn_task(&workspace, &build_task(), window, cx));
    window_cx.run_until_parked();
    assert_eq!(
        window_cx.update(|_, cx| terminals::deferred_spawn_count(cx)),
        1,
        "the rerun waits for the older runs"
    );

    window_cx.update(|window, _| window.remove_window());
    window_cx.run_until_parked();
    let app: &mut TestAppContext = &mut window_cx;
    for terminal in &runs {
        app.update(|cx| {
            terminal.update(cx, |terminal, cx| {
                terminal.simulate_child_exit(ExitStatus::default(), cx)
            })
        });
    }
    app.run_until_parked();

    assert_eq!(
        app.update(|cx| terminals::deferred_spawn_count(cx)),
        0,
        "the rerun of the closed window left no entry"
    );
    assert!(rerun.await.is_err(), "the closed window got no rerun");
}

#[gpui::test]
async fn loads_asked_for_together_share_one_panel_load(cx: &mut TestAppContext) {
    let World {
        workspace,
        cx: mut window_cx,
    } = setup(false, cx).await;
    let async_cx = window_cx.update(|window, cx| window.to_async(cx));
    let mut first = Box::pin(terminals::load_panel(
        workspace.downgrade(),
        async_cx.clone(),
    ));
    let mut second = Box::pin(terminals::load_panel(workspace.downgrade(), async_cx));
    assert!(futures::poll!(first.as_mut()).is_pending());
    assert!(futures::poll!(second.as_mut()).is_pending());
    assert_eq!(
        window_cx.update(|_, cx| terminals::panel_loads(cx)),
        (1, 1),
        "the second caller waits for the first load"
    );

    first.await.expect("the first caller's load");
    second.await.expect("the second caller's load");
    window_cx.run_until_parked();

    assert_eq!(
        window_cx.update(|_, cx| terminals::panel_loads(cx)),
        (0, 1),
        "the finished load leaves no entry"
    );
    let panels = workspace.read_with(&window_cx, |workspace, cx| {
        workspace
            .all_docks()
            .iter()
            .filter(|dock| dock.read(cx).panel::<crate::TerminalPanel>().is_some())
            .count()
    });
    assert_eq!(panels, 1);
}

#[gpui::test]
async fn a_released_workspace_drops_its_waiting_reruns(cx: &mut TestAppContext) {
    let World {
        workspace,
        cx: mut window_cx,
    } = setup(true, cx).await;
    let concurrent = SpawnInTerminal {
        allow_concurrent_runs: true,
        use_new_terminal: true,
        ..build_task()
    };
    let mut runs = Vec::new();
    for _ in 0..2 {
        let spawn = window_cx
            .update(|window, cx| terminals::spawn_task(&workspace, &concurrent, window, cx));
        window_cx.run_until_parked();
        let terminal = spawn.await.expect("the concurrent run spawns");
        runs.push(terminal.upgrade().expect("the run's terminal lives"));
    }
    let rerun =
        window_cx.update(|window, cx| terminals::spawn_task(&workspace, &build_task(), window, cx));
    window_cx.run_until_parked();
    assert_eq!(
        window_cx.update(|_, cx| terminals::deferred_spawn_count(cx)),
        1
    );
    assert_eq!(
        window_cx.update(|_, cx| terminals::deferred_watched_count(cx)),
        1
    );

    drop(workspace);
    window_cx.update(|window, _| window.remove_window());
    window_cx.run_until_parked();

    // The older runs never ended, so only the workspace's release can drop the rerun.
    let app: &mut TestAppContext = &mut window_cx;
    assert_eq!(
        app.update(|cx| terminals::deferred_spawn_count(cx)),
        0,
        "the release dropped the waiting rerun"
    );
    assert_eq!(app.update(|cx| terminals::deferred_watched_count(cx)), 0);
    assert!(rerun.await.is_err(), "the dropped rerun reports no run");
    drop(runs);
}
