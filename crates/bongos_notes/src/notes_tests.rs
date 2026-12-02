//! Tests of the `notes` settings and actions: off by default, the palette, the echoes and the
//! prefix argument meanings.

use bongos_emacs::prefix_arg::{self, Meaning};
use bongos_minibuffer::minibuffer_for_window;
use command_palette_hooks::CommandPaletteFilter;
use gpui::{
    Action as _, BorrowAppContext as _, Entity, Focusable as _, TestAppContext, VisualTestContext,
    WindowHandle,
};
use project::Project;
use settings::{Settings as _, SettingsStore};
use workspace::{AppState, MultiWorkspace, Workspace};

use crate::{NOT_AVAILABLE_MESSAGE, NotesSettings, OFF_MESSAGE, action_types, notes};

const NAMES: &[&str] = &[
    "notes::List",
    "notes::New",
    "notes::AddLink",
    "notes::OpenDefault",
    "notes::SetDefault",
    "notes::Rename",
    "notes::RenameFile",
    "notes::Delete",
    "notes::OpenInBrowser",
    "notes::OpenFolder",
    "notes::RevealInFileManager",
    "notes::MoveToProject",
    "notes::MoveToTask",
    "notes::InsertReference",
];

fn init(cx: &mut TestAppContext) -> std::sync::Arc<AppState> {
    cx.update(|cx| {
        let app_state = AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        command_palette_hooks::init(cx);
        bongos_emacs::init(cx);
        bongos_minibuffer::init(cx);
        crate::init(cx);
        crate::init_palette(cx);
        app_state
    })
}

fn set_user_settings(cx: &mut gpui::App, json: &str) {
    cx.update_global::<SettingsStore, _>(|store, cx| {
        store.set_user_settings(json, cx).result().unwrap();
    });
}

fn palette_hidden(name: &str, cx: &mut TestAppContext) -> bool {
    cx.update(|cx| {
        let action = cx
            .build_action(name, None)
            .unwrap_or_else(|_| panic!("{name} is declared"));
        CommandPaletteFilter::try_global(cx)
            .expect("the palette filter exists")
            .is_hidden(&*action)
    })
}

#[gpui::test]
fn notes_settings_are_off_by_default(cx: &mut TestAppContext) {
    init(cx);
    cx.update(|cx| {
        assert_eq!(
            *NotesSettings::get_global(cx),
            NotesSettings {
                enabled: false,
                open_default_with_chat: true,
            }
        );
    });
}

#[gpui::test]
fn notes_actions_are_hidden_while_off_and_shown_while_on(cx: &mut TestAppContext) {
    init(cx);
    assert_eq!(NAMES.len(), action_types().len(), "every action is listed");
    for name in NAMES {
        assert!(palette_hidden(name, cx), "{name} is hidden while off");
    }
    cx.update(|cx| set_user_settings(cx, r#"{ "notes": { "enabled": true } }"#));
    for name in NAMES {
        assert!(!palette_hidden(name, cx), "{name} shows while on");
    }
    cx.update(|cx| set_user_settings(cx, r#"{ "notes": { "enabled": false } }"#));
    for name in NAMES {
        assert!(palette_hidden(name, cx), "{name} is hidden again");
    }
}

#[gpui::test]
async fn a_command_echoes_that_notes_are_off_then_not_available(cx: &mut TestAppContext) {
    let app_state = init(cx);
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window: WindowHandle<MultiWorkspace> =
        cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace: Entity<Workspace> = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    workspace.update_in(&mut cx, |workspace, window, cx| {
        crate::register(workspace);
        window.focus(&workspace.focus_handle(cx), cx);
    });
    cx.update(|_, cx| set_user_settings(cx, r#"{ "notes": { "enabled": false } }"#));
    cx.run_until_parked();
    let echoed = |cx: &mut VisualTestContext| -> Option<String> {
        let strip = cx
            .update(|window, cx| minibuffer_for_window(window.window_handle(), cx))
            .expect("the window has a strip");
        strip.read_with(cx, |strip, _| {
            strip
                .messages()
                .into_iter()
                .next()
                .map(|line| line.text.to_string())
        })
    };
    cx.dispatch_action(notes::List);
    cx.run_until_parked();
    assert_eq!(echoed(&mut cx).as_deref(), Some(OFF_MESSAGE));
    assert_eq!(OFF_MESSAGE, "Notes are off (notes.enabled)");

    cx.update(|_, cx| set_user_settings(cx, r#"{ "notes": { "enabled": true } }"#));
    cx.dispatch_action(notes::MoveToProject);
    cx.run_until_parked();
    assert_eq!(echoed(&mut cx).as_deref(), Some(NOT_AVAILABLE_MESSAGE));
    assert_eq!(NOT_AVAILABLE_MESSAGE, "Not available yet.");
}

#[gpui::test]
fn every_notes_action_has_a_prefix_meaning(cx: &mut TestAppContext) {
    init(cx);
    cx.update(|cx| {
        for name in [
            notes::List::name_for_type(),
            notes::New::name_for_type(),
            notes::AddLink::name_for_type(),
            notes::OpenDefault::name_for_type(),
            notes::OpenFolder::name_for_type(),
            notes::RevealInFileManager::name_for_type(),
        ] {
            assert!(
                matches!(prefix_arg::meaning(cx, name), Some(Meaning::Reads)),
                "{name}"
            );
        }
        for name in [
            notes::SetDefault::name_for_type(),
            notes::Rename::name_for_type(),
            notes::RenameFile::name_for_type(),
            notes::Delete::name_for_type(),
            notes::OpenInBrowser::name_for_type(),
            notes::MoveToProject::name_for_type(),
            notes::MoveToTask::name_for_type(),
            notes::InsertReference::name_for_type(),
        ] {
            assert!(
                matches!(prefix_arg::meaning(cx, name), Some(Meaning::Ignored)),
                "{name}"
            );
        }
    });
}
