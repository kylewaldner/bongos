//! The scratch buffer keys of the Emacs base keymap: `C-x k` is `buffer::KillBuffer` in a scratch
//! editor too, no keymap binds a `KillScratch` action, the binding page is current, and scratch
//! buffers are on by default.

use bongos_buffers::{ScratchBuffers, ScratchBuffersSettings};
use command_palette_hooks::CommandPaletteFilter;
use editor::Editor;
use gpui::{Entity, Focusable as _, TestAppContext, VisualTestContext, WindowHandle};
use project::Project;
use settings::{BaseKeymap, Settings as _};
use workspace::{MultiWorkspace, Workspace};

use super::keybinding_profile_tests::{keys_of, load_profile, resolve};
use super::tests::{init_keymap_test, init_test};

const KILL_BUFFER: &str = "buffer::KillBuffer";
const KILL_KEY: &str = "ctrl-x k";
const SCRATCH_EDITOR: [&str; 3] = ["Workspace", "Pane", "Editor mode=full scratch_buffer"];

/// The four scratch commands.
const SCRATCH_COMMANDS: [&str; 4] = [
    "buffer::Scratch",
    "buffer::NewScratch",
    "buffer::FundamentalMode",
    "buffer::ToggleReadOnly",
];

#[gpui::test]
async fn ctrl_x_k_in_a_scratch_editor_is_the_kill_buffer_action(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for macos in [false, true] {
        let keymap = gpui::Keymap::new(load_profile(BaseKeymap::Emacs, false, macos, cx));
        let (names, pending) = resolve(&keymap, KILL_KEY, &SCRATCH_EDITOR);
        assert_eq!(names.first(), Some(&KILL_BUFFER), "macos={macos}");
        assert!(!pending, "macos={macos}");
        // The key context the scratch editor adds is still there for other bindings.
        assert_eq!(bongos_buffers::registry::KEY_CONTEXT, "scratch_buffer");
    }
}

#[gpui::test]
async fn no_keymap_binds_kill_scratch(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for macos in [false, true] {
        for (base, vim_enabled) in [
            (BaseKeymap::Emacs, false),
            (BaseKeymap::VSCode, false),
            (BaseKeymap::Vim, false),
            (BaseKeymap::Vim, true),
        ] {
            let rows = load_profile(base, vim_enabled, macos, cx);
            assert!(
                rows.iter()
                    .all(|binding| binding.action().name() != "buffer::KillScratch"),
                "{base:?} vim={vim_enabled} macos={macos}"
            );
        }
    }
}

#[gpui::test]
async fn the_binding_page_is_current_with_the_scratch_row(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    let (rendered, checked_in) = super::keybinding_page_tests::rendered_and_checked_in(cx);
    assert!(
        rendered == checked_in,
        "docs/keybindings.md is out of date with the keymaps: rerun the keybindings page test \
         with BONGOS_UPDATE_KEYBINDINGS_PAGE=1 to rewrite it, then commit the file"
    );
}

#[gpui::test]
async fn emacs_has_no_ctrl_c_s_buffer_row(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for macos in [false, true] {
        let rows = load_profile(BaseKeymap::Emacs, false, macos, cx);
        assert!(
            rows.iter().all(|binding| {
                let keys = keys_of(binding);
                !(binding.action().name().starts_with("buffer::")
                    && keys.len() >= 2
                    && keys[0] == "ctrl-c"
                    && keys[1] == "s")
            }),
            "macos={macos}: a buffer action is bound under ctrl-c s"
        );
    }
}

/// A window on an empty project with its pane focused.
async fn open_window(
    app_state: &std::sync::Arc<workspace::AppState>,
    cx: &mut TestAppContext,
) -> (Entity<Workspace>, VisualTestContext) {
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window: WindowHandle<MultiWorkspace> =
        cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .expect("the window holds a workspace");
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    workspace.update_in(&mut cx, |workspace, window, cx| {
        window.focus(&workspace.active_pane().read(cx).focus_handle(cx), cx);
    });
    cx.run_until_parked();
    (workspace, cx)
}

#[gpui::test]
async fn scratch_buffers_are_on_by_default_with_their_commands_shown_and_the_hook_installed(
    cx: &mut TestAppContext,
) {
    let app_state = init_test(cx);
    cx.update(bongos_buffers::init);
    cx.update(|cx| {
        let settings = ScratchBuffersSettings::get_global(cx);
        assert!(settings.enabled);
        assert_eq!(settings.append_limit_mb, 64);
        assert_eq!(settings.quit_notice_chars, 200);
        let filter = CommandPaletteFilter::try_global(cx).expect("the filter is installed");
        for name in SCRATCH_COMMANDS {
            let action = cx.build_action(name, None).expect("the action exists");
            assert!(!filter.is_hidden(action.as_ref()), "{name} is hidden");
        }
    });
    // The untitled hook is installed: a new file is a scratch buffer.
    let (workspace, mut cx) = open_window(&app_state, cx).await;
    cx.dispatch_action(workspace::NewFile);
    cx.run_until_parked();
    let names: Vec<String> = cx.update(|_, cx| {
        ScratchBuffers::global(cx)
            .expect("the registry is installed")
            .read(cx)
            .names()
            .map(str::to_string)
            .collect()
    });
    assert_eq!(names.len(), 1, "{names:?}");
    let editor = workspace.read_with(&cx, |workspace, cx| {
        workspace
            .active_item(cx)
            .and_then(|item| item.downcast::<Editor>())
            .expect("an editor is active")
    });
    assert_eq!(editor.read_with(&cx, |editor, cx| editor.text(cx)), "");
}
