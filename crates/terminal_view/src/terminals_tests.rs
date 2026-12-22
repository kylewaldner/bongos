//! Tests of task spawning through `terminals`, into terminal buffers. Tasks run in display-only
//! terminals that simulate their process.

use std::process::ExitStatus;

use anyhow::Result;
use collections::HashMap;
use bongos_buffers_core::live;
use gpui::{BorrowAppContext as _, Entity, Task, TestAppContext, VisualTestContext};
use settings::SettingsStore;
use task::{RevealStrategy, RevealTarget, Shell, SpawnInTerminal, TaskId};
use terminal::Terminal;
use workspace::{AppState, MultiWorkspace, Workspace};

use crate::{TerminalView, terminals, terminals::prepare_task_for_spawn};

struct World {
    workspace: Entity<Workspace>,
    cx: VisualTestContext,
}

/// A window on an empty project with buffers on and no panel in any dock.
async fn setup(cx: &mut TestAppContext) -> World {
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
                content.buffers.get_or_insert_default().enabled = Some(true);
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

    /// How many panels the docks of the workspace hold.
    fn panel_count(&mut self) -> usize {
        self.workspace.read_with(&self.cx, |workspace, cx| {
            workspace
                .all_docks()
                .iter()
                .map(|dock| dock.read(cx).panels_len())
                .sum()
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
    let mut world = setup(cx).await;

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
    assert_eq!(world.panel_count(), 0, "the task needed no panel");

    world.exit(&terminal);
    let status = run.await.expect("the spawn was not cancelled");
    assert!(status.expect("the task ran").success());
}

#[gpui::test]
async fn rerunning_a_task_reuses_its_terminal_buffer(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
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
async fn a_rerun_waiting_on_a_killed_buffer_gets_a_new_buffer(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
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
    let mut world = setup(cx).await;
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
    let world = setup(cx).await;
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
async fn a_released_workspace_drops_its_waiting_reruns(cx: &mut TestAppContext) {
    let World {
        workspace,
        cx: mut window_cx,
    } = setup(cx).await;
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

/// A fresh profile has no terminal until one is opened; a task then makes a terminal buffer shown
/// in the center, and the workspace never gets a panel for it.
#[gpui::test]
async fn a_task_makes_a_terminal_buffer_in_a_workspace_with_no_terminal_panel(
    cx: &mut TestAppContext,
) {
    let mut world = setup(cx).await;
    assert_eq!(world.panel_count(), 0, "no panel is registered");
    assert!(
        world.cx.update(|_, cx| live::list(cx)).is_empty(),
        "a new workspace has no terminal buffer"
    );
    let views = world.workspace.read_with(&world.cx, |workspace, cx| {
        terminals::terminal_views(workspace, cx)
    });
    assert!(views.is_empty(), "a new workspace has no terminal view");
    assert!(
        world.active_terminal_view().is_none(),
        "a new workspace shows no terminal"
    );

    let run = world.spawn(build_task());

    assert_eq!(world.panel_count(), 0, "the task added no panel");
    let rows = world.cx.update(|_, cx| live::list(cx));
    assert_eq!(rows.len(), 1, "the task got one terminal buffer");
    assert_eq!(rows[0].kind, "terminal");
    let views = world.workspace.read_with(&world.cx, |workspace, cx| {
        terminals::terminal_views(workspace, cx)
    });
    assert_eq!(views.len(), 1, "the buffer has one view in this workspace");
    let terminal = world.shown_terminal();
    assert_eq!(world.task_label(&terminal).as_deref(), Some("build"));

    world.exit(&terminal);
    let status = run.await.expect("the spawn was not cancelled");
    assert!(status.expect("the task ran").success());
}

#[test]
fn test_prepare_empty_task() {
    let input = SpawnInTerminal::default();
    let shell = Shell::System;

    let result = prepare_task_for_spawn(&input, &shell, false);

    let expected_shell = util::get_system_shell();
    assert_eq!(result.env, HashMap::default());
    assert_eq!(result.cwd, None);
    assert_eq!(result.shell, Shell::System);
    assert_eq!(
        result.command,
        Some(expected_shell.clone()),
        "Empty tasks should spawn a -i shell"
    );
    assert_eq!(result.args, Vec::<String>::new());
    assert_eq!(
        result.command_label, expected_shell,
        "We show the shell launch for empty commands"
    );
}

#[cfg(unix)]
#[test]
fn test_prepare_script_like_task() {
    let user_command = r#"REPO_URL=$(git remote get-url origin | sed -e \"s/^git@\\(.*\\):\\(.*\\)\\.git$/https:\\/\\/\\1\\/\\2/\"); COMMIT_SHA=$(git log -1 --format=\"%H\" -- \"${ZED_RELATIVE_FILE}\"); echo \"${REPO_URL}/blob/${COMMIT_SHA}/${ZED_RELATIVE_FILE}#L${ZED_ROW}-$(echo $(($(wc -l <<< \"$ZED_SELECTED_TEXT\") + $ZED_ROW - 1)))\" | xclip -selection clipboard"#.to_string();
    let expected_cwd = std::path::PathBuf::from("/some/work");

    let input = SpawnInTerminal {
        command: Some(user_command.clone()),
        cwd: Some(expected_cwd.clone()),
        ..SpawnInTerminal::default()
    };
    let shell = Shell::System;

    let result = prepare_task_for_spawn(&input, &shell, false);

    let system_shell = util::get_system_shell();
    assert_eq!(result.env, HashMap::default());
    assert_eq!(result.cwd, Some(expected_cwd));
    assert_eq!(result.shell, Shell::System);
    assert_eq!(result.command, Some(system_shell.clone()));
    assert_eq!(
        result.args,
        vec!["-i".to_string(), "-c".to_string(), user_command.clone()],
        "User command should have been moved into the arguments, as we're spawning a new -i shell",
    );
    assert_eq!(
        result.command_label,
        format!(
            "{system_shell} {interactive}-c '{user_command}'",
            interactive = if cfg!(windows) { "" } else { "-i " }
        ),
        "We want to show to the user the entire command spawned"
    );
}
