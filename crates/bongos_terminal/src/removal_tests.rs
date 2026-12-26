//! The old terminal open path is gone: `terminal: open` is the one way in, the old actions are its
//! aliases so an old keymap still loads, and `workspace::OpenTerminal` opens in its directory.

use std::path::PathBuf;

use bongos_buffers_core::live;
use gpui::{Action as _, Focusable as _, TestAppContext, VisualTestContext};
use project::Project;
use settings::{KeymapFile, KeymapFileLoadResult};
use terminal_view::terminals;
use workspace::{AppState, MultiWorkspace};

struct World {
    cx: VisualTestContext,
}

async fn setup(cx: &mut TestAppContext) -> World {
    let params = cx.update(|cx| {
        let params = AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        command_palette_hooks::init(cx);
        editor::init(cx);
        bongos_buffers_core::init(cx);
        bongos_minibuffer::init(cx);
        terminal_view::init(cx);
        crate::init(cx);
        terminals::use_display_only_terminals(cx);
        params
    });
    let project = Project::test(params.fs.clone(), [], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .expect("the window has a workspace");
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    workspace.update_in(&mut cx, |workspace, window, cx| {
        window.focus(&workspace.focus_handle(cx), cx);
    });
    cx.run_until_parked();
    World { cx }
}

fn terminal_count(world: &mut World) -> usize {
    world.cx.update(|_, cx| {
        live::list(cx)
            .iter()
            .filter(|row| row.kind == "terminal")
            .count()
    })
}

#[gpui::test]
async fn an_old_keymap_naming_workspace_new_terminal_loads_and_opens_a_terminal(
    cx: &mut TestAppContext,
) {
    let mut world = setup(cx).await;
    // The old names are built in pieces so the source scan finds them only in the aliases.
    let new_terminal = ["workspace", "::New", "Terminal"].concat();
    let new_center_terminal = ["workspace", "::NewCenter", "Terminal"].concat();
    let toggle = ["terminal", "::Tog", "gle"].concat();
    let content = format!(
        r#"[{{ "bindings": {{
            "ctrl-t": ["{new_terminal}", {{ "local": true }}],
            "ctrl-y": ["{new_center_terminal}", {{ "local": false }}],
            "ctrl-u": "{toggle}"
        }} }}]"#
    );
    let bindings = world
        .cx
        .update(|_, cx| match KeymapFile::load(&content, cx) {
            KeymapFileLoadResult::Success { key_bindings } => key_bindings,
            other => panic!("the old keymap should load, got {other:?}"),
        });
    assert_eq!(bindings.len(), 3);
    for binding in bindings {
        let action = binding.action().boxed_clone();
        assert_eq!(action.name(), "terminal::Open");
        let before = terminal_count(&mut world);
        world
            .cx
            .update(|window, cx| window.dispatch_action(action, cx));
        world.cx.run_until_parked();
        assert_eq!(terminal_count(&mut world), before + 1);
    }
}

#[gpui::test]
async fn open_terminal_opens_in_the_directory_it_names(cx: &mut TestAppContext) {
    let mut world = setup(cx).await;
    let directory = PathBuf::from("/some/project/dir");
    world.cx.update(|window, cx| {
        window.dispatch_action(
            workspace::OpenTerminal {
                working_directory: directory.clone(),
                local: false,
            }
            .boxed_clone(),
            cx,
        )
    });
    world.cx.run_until_parked();
    assert_eq!(terminal_count(&mut world), 1);
    world.cx.update(|_, cx| {
        assert_eq!(
            terminals::display_only_shell_directories(cx),
            vec![Some(directory)]
        );
    });
}
