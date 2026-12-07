//! Tests of the `notion` actions: hidden and toasting while `notion.enabled` is false, shown and
//! reaching their handlers while it is true.

use command_palette_hooks::CommandPaletteFilter;
use gpui::{BorrowAppContext as _, TestAppContext, VisualTestContext};
use project::Project;
use settings::SettingsStore;
use workspace::{AppState, MultiWorkspace, Workspace};

use crate::actions::{LastHandled, LastToast, OFF_MESSAGE};
use crate::{NotionSettings, action_types, notion_enabled};

pub(crate) const NAMES: &[&str] = &[
    "notion::SetToken",
    "notion::ClearToken",
    "notion::Pull",
    "notion::Push",
    "notion::NewPage",
    "notion::DumpState",
    "project::SetDocsHome",
];

pub(crate) fn use_default_settings(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        release_channel::init(semver::Version::new(0, 0, 0), cx);
        crate::init(cx);
    });
}

pub(crate) fn set_enabled(cx: &mut TestAppContext, enabled: bool) {
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.notion.get_or_insert_default().enabled = Some(enabled);
            });
        });
    });
}

fn palette_hidden(name: &str, cx: &mut TestAppContext) -> bool {
    cx.update(|cx| {
        let action = cx
            .build_action(name, None)
            .unwrap_or_else(|_| panic!("{name} is registered"));
        CommandPaletteFilter::try_global(cx)
            .expect("the palette filter exists")
            .is_hidden(&*action)
    })
}

pub(crate) async fn workspace_with_actions(
    cx: &mut TestAppContext,
) -> (gpui::Entity<Workspace>, &mut VisualTestContext) {
    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        crate::init(cx);
        // No test may reach the application's credential store.
        crate::install_credentials_provider(
            std::sync::Arc::new(crate::token_tests::FakeCredentials::default()),
            cx,
        );
        app_state
    });
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi, _| multi.workspace().clone())
        .unwrap();
    let cx = VisualTestContext::from_window(window.into(), cx).into_mut();
    workspace.update_in(cx, |workspace, window, cx| {
        crate::register(workspace);
        window.focus(&gpui::Focusable::focus_handle(workspace, cx), cx)
    });
    cx.run_until_parked();
    (workspace, cx)
}

pub(crate) fn dispatch(name: &str, cx: &mut VisualTestContext) {
    let action = cx.update(|_, cx| cx.build_action(name, None).unwrap());
    cx.update(|window, cx| window.dispatch_action(action, cx));
    cx.run_until_parked();
}

#[gpui::test]
fn default_settings_are_on(cx: &mut TestAppContext) {
    use_default_settings(cx);
    cx.update(|cx| {
        assert!(notion_enabled(cx));
        assert!(<NotionSettings as settings::Settings>::get_global(cx).enabled);
    });
}

#[gpui::test]
async fn actions_are_shown_by_default_and_hidden_while_off(cx: &mut TestAppContext) {
    cx.update(|cx| command_palette_hooks::init(cx));
    use_default_settings(cx);
    cx.update(crate::init_palette);

    assert_eq!(NAMES.len(), action_types().len(), "every action is listed");
    for name in NAMES {
        assert!(!palette_hidden(name, cx), "{name} shows by default");
    }

    set_enabled(cx, false);
    for name in NAMES {
        assert!(palette_hidden(name, cx), "{name} is hidden while off");
    }

    set_enabled(cx, true);
    for name in NAMES {
        assert!(!palette_hidden(name, cx), "{name} shows again while on");
    }
}

#[gpui::test]
async fn actions_toast_while_off(cx: &mut TestAppContext) {
    let (_workspace, cx) = workspace_with_actions(cx).await;
    cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.notion.get_or_insert_default().enabled = Some(false);
            });
        });
    });
    for name in NAMES {
        dispatch(name, cx);
        cx.update(|_, cx| {
            assert_eq!(cx.global::<LastToast>().0, OFF_MESSAGE, "{name} toasts");
            assert!(
                cx.try_global::<LastHandled>().is_none(),
                "{name} stops at the gate"
            );
            cx.remove_global::<LastToast>();
        });
    }
}

#[gpui::test]
async fn each_action_reaches_its_handler_while_on(cx: &mut TestAppContext) {
    let (_workspace, cx) = workspace_with_actions(cx).await;
    cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.notion.get_or_insert_default().enabled = Some(true);
            });
        });
    });
    for name in NAMES {
        dispatch(name, cx);
        cx.update(|_, cx| {
            assert_eq!(
                cx.global::<LastHandled>().0,
                *name,
                "{name} reaches its handler"
            );
            // Clearing the token says that it did; no other handler toasts yet.
            let toast = cx.try_global::<LastToast>().map(|toast| toast.0.clone());
            if *name == "notion::ClearToken" {
                assert_eq!(toast.as_deref(), Some("Notion token removed"));
            } else if ["notion::Pull", "notion::Push", "notion::NewPage"].contains(name) {
                // No project is focused, which reads as a git home.
                assert_eq!(toast.as_deref(), Some(crate::GIT_HOME_MESSAGE));
            } else {
                assert!(toast.is_none(), "{name} does not toast");
            }
            cx.remove_global::<LastHandled>();
            if toast.is_some() {
                cx.remove_global::<LastToast>();
            }
        });
    }
}

fn keymap_files(dir: &std::path::Path, found: &mut Vec<std::path::PathBuf>) {
    for entry in std::fs::read_dir(dir).expect("the keymaps directory reads") {
        let path = entry.expect("a directory entry").path();
        if path.is_dir() {
            keymap_files(&path, found);
        } else if path
            .extension()
            .is_some_and(|extension| extension == "json")
        {
            found.push(path);
        }
    }
}

/// The sync's commands are palette-only: no shipped keymap binds one, and every one of them is a
/// registered action.
#[gpui::test]
fn no_shipped_keymap_binds_a_notion_command(cx: &mut TestAppContext) {
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/keymaps");
    let mut files = Vec::new();
    keymap_files(&dir, &mut files);
    assert!(files.len() >= 5, "the keymaps were found: {files:?}");
    for file in files {
        let text = std::fs::read_to_string(&file).expect("a keymap reads");
        for name in NAMES {
            assert!(!text.contains(name), "{} binds {name}", file.display());
        }
        assert!(
            !text.to_lowercase().contains("notion"),
            "{} mentions notion",
            file.display()
        );
    }
    use_default_settings(cx);
    cx.update(|cx| {
        for name in NAMES {
            assert!(cx.build_action(name, None).is_ok(), "{name} is an action");
        }
    });
}

/// The prompts of the sync open in the minibuffer strip by default, the merge question and the
/// human-only confirmation included.
#[gpui::test]
fn the_sync_prompts_are_in_the_minibuffer_by_default(cx: &mut TestAppContext) {
    use_default_settings(cx);
    let enabled_for = cx.update(|cx| {
        cx.global::<SettingsStore>()
            .raw_default_settings()
            .minibuffer
            .clone()
            .and_then(|minibuffer| minibuffer.enabled_for)
            .expect("default.json lists minibuffer.enabled_for")
    });
    for host in [
        crate::PULL_HOST,
        crate::PUSH_HOST,
        crate::CONFIRM_HOST,
        crate::NEW_PAGE_HOST,
    ] {
        assert!(enabled_for.iter().any(|name| name == host), "{host}");
    }
}
