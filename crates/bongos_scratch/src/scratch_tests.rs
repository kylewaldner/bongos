//! Tests of the `scratch` settings and actions: on by default, the delay clamp, the palette,
//! the echo while off and the prefix argument meanings.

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

use crate::{
    MAX_AUTOSAVE_DELAY, MIN_AUTOSAVE_DELAY, NOT_AVAILABLE_MESSAGE, OFF_MESSAGE, ScratchSettings,
    action_types, clamp_autosave_delay, scratch, scratch_list,
};

const NAMES: &[&str] = &[
    "scratch::New",
    "scratch::List",
    "scratch::Sort",
    "scratch::SortByCreated",
    "scratch::SortByModified",
    "scratch::SortByLastOpened",
    "scratch::Delete",
    "scratch_list::Open",
    "scratch_list::Refresh",
    "scratch_list::Close",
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
fn scratch_settings_are_on_by_default(cx: &mut TestAppContext) {
    init(cx);
    cx.update(|cx| {
        assert_eq!(
            *ScratchSettings::get_global(cx),
            ScratchSettings {
                enabled: true,
                autosave_delay: 1000,
            }
        );
    });
}

#[gpui::test]
fn the_autosave_delay_is_clamped_at_both_ends(cx: &mut TestAppContext) {
    assert_eq!(clamp_autosave_delay(50), MIN_AUTOSAVE_DELAY);
    assert_eq!(clamp_autosave_delay(99_999), MAX_AUTOSAVE_DELAY);
    assert_eq!(clamp_autosave_delay(1500), 1500);
    init(cx);
    cx.update(|cx| {
        set_user_settings(cx, r#"{ "scratch": { "autosave_delay": 50 } }"#);
        assert_eq!(ScratchSettings::get_global(cx).autosave_delay, 200);
        set_user_settings(cx, r#"{ "scratch": { "autosave_delay": 99999 } }"#);
        assert_eq!(ScratchSettings::get_global(cx).autosave_delay, 10_000);
    });
}

#[gpui::test]
fn scratch_actions_are_shown_while_on_and_hidden_while_off(cx: &mut TestAppContext) {
    init(cx);
    assert_eq!(
        NAMES.len(),
        action_types().len() + 3,
        "every action is listed"
    );
    for name in NAMES {
        assert!(!palette_hidden(name, cx), "{name} shows while on");
    }
    cx.update(|cx| set_user_settings(cx, r#"{ "scratch": { "enabled": false } }"#));
    for name in NAMES {
        assert!(palette_hidden(name, cx), "{name} is hidden while off");
    }
    cx.update(|cx| set_user_settings(cx, r#"{ "scratch": { "enabled": true } }"#));
    for name in NAMES {
        assert!(!palette_hidden(name, cx), "{name} shows again");
    }
}

#[gpui::test]
async fn a_command_while_off_echoes_that_notes_are_off(cx: &mut TestAppContext) {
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
    cx.update(|_, cx| set_user_settings(cx, r#"{ "scratch": { "enabled": false } }"#));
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
    cx.dispatch_action(scratch::List);
    cx.run_until_parked();
    assert_eq!(echoed(&mut cx).as_deref(), Some(OFF_MESSAGE));
    assert_eq!(OFF_MESSAGE, "Scratch notes are off (scratch.enabled)");

    cx.update(|_, cx| set_user_settings(cx, r#"{ "scratch": { "enabled": true } }"#));
    cx.dispatch_action(scratch::New);
    cx.run_until_parked();
    assert_eq!(echoed(&mut cx).as_deref(), Some(NOT_AVAILABLE_MESSAGE));
}

#[gpui::test]
fn every_scratch_action_has_a_prefix_meaning(cx: &mut TestAppContext) {
    init(cx);
    cx.update(|cx| {
        for name in [
            scratch::Sort::name_for_type(),
            scratch::SortByCreated::name_for_type(),
            scratch::SortByModified::name_for_type(),
            scratch::SortByLastOpened::name_for_type(),
        ] {
            assert!(
                matches!(prefix_arg::meaning(cx, name), Some(Meaning::Reads)),
                "{name}"
            );
        }
        for name in [
            scratch::New::name_for_type(),
            scratch::List::name_for_type(),
            scratch::Delete::name_for_type(),
            scratch_list::Open::name_for_type(),
            scratch_list::Refresh::name_for_type(),
            scratch_list::Close::name_for_type(),
        ] {
            assert!(
                matches!(prefix_arg::meaning(cx, name), Some(Meaning::Ignored)),
                "{name}"
            );
        }
    });
}
