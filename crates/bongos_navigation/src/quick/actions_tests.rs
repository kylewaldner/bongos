//! Tests of the quick project search setting and actions: the style, the palette, the prefix
//! argument and the echo of an in-session action.

use std::{cell::RefCell, rc::Rc};

use bongos_emacs::prefix_arg::{Meaning, meaning};
use command_palette_hooks::CommandPaletteFilter;
use gpui::{
    BorrowAppContext as _, Focusable as _, TestAppContext, VisualTestContext, WindowHandle,
};
use project::Project;
use settings::{ParseStatus, Settings as _, SettingsStore};
use workspace::{AppState, MinibufferRouting, MinibufferStyle, MultiWorkspace};

use crate::ProjectSearchQuickSettings;
use crate::quick::actions::{IGNORED, IN_SESSION, READS};
use crate::registry::NO_PICKER;

fn init(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        command_palette_hooks::init(cx);
        cx.set_global(MinibufferRouting::default());
        bongos_emacs::init(cx);
        crate::init(cx);
    });
}

fn set_user_json(cx: &mut TestAppContext, json: &str) -> settings::SettingsParseResult {
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| store.set_user_settings(json, cx))
    })
}

fn quick_style(cx: &mut TestAppContext) -> MinibufferStyle {
    cx.update(|cx| ProjectSearchQuickSettings::get_global(cx).quick_style)
}

#[gpui::test]
async fn the_quick_style_defaults_to_modal(cx: &mut TestAppContext) {
    init(cx);
    assert_eq!(quick_style(cx), MinibufferStyle::Modal);
}

#[gpui::test]
async fn an_unknown_quick_style_falls_back_to_modal_with_one_error(cx: &mut TestAppContext) {
    init(cx);
    let result = set_user_json(cx, r#"{ "project_search": { "quick_style": "sideways" } }"#);
    let ParseStatus::Failed { error } = &result.parse_status else {
        panic!("expected a failed parse, got {:?}", result.parse_status);
    };
    assert_eq!(error.lines().count(), 1, "exactly one error: {error}");
    assert_eq!(quick_style(cx), MinibufferStyle::Modal);
}

#[gpui::test]
async fn the_quick_style_is_independent_of_the_minibuffer_style(cx: &mut TestAppContext) {
    init(cx);
    let result = set_user_json(cx, r#"{ "minibuffer": { "style": "minibuffer" } }"#);
    assert!(matches!(result.parse_status, ParseStatus::Success));
    assert_eq!(quick_style(cx), MinibufferStyle::Modal);
    let result = set_user_json(
        cx,
        r#"{ "minibuffer": { "style": "modal" }, "project_search": { "quick_style": "minibuffer" } }"#,
    );
    assert!(matches!(result.parse_status, ParseStatus::Success));
    assert_eq!(quick_style(cx), MinibufferStyle::Minibuffer);
}

#[gpui::test]
async fn the_quick_actions_are_hidden_from_the_command_palette(cx: &mut TestAppContext) {
    init(cx);
    cx.update(|cx| {
        let names: Vec<&str> = READS.iter().chain(IGNORED.iter()).copied().collect();
        assert_eq!(names.len(), 16);
        for name in names {
            let action = cx
                .build_action(name, None)
                .unwrap_or_else(|_| panic!("{name} is registered"));
            assert!(
                CommandPaletteFilter::try_global(cx)
                    .expect("the filter is installed")
                    .is_hidden(action.as_ref()),
                "{name}"
            );
        }
    });
}

#[gpui::test]
async fn quick_reads_the_prefix_argument_and_the_others_ignore_it(cx: &mut TestAppContext) {
    init(cx);
    cx.update(|cx| {
        assert_eq!(READS, ["project_search::Quick"]);
        for name in READS {
            assert!(matches!(meaning(cx, name), Some(Meaning::Reads)), "{name}");
        }
        for name in IGNORED {
            assert!(
                matches!(meaning(cx, name), Some(Meaning::Ignored)),
                "{name}"
            );
        }
    });
}

#[gpui::test]
async fn in_session_quick_actions_echo_no_navigation_picker_without_a_session(
    cx: &mut TestAppContext,
) {
    init(cx);
    let messages = Rc::new(RefCell::new(Vec::<String>::new()));
    cx.update(|cx| {
        let messages = messages.clone();
        cx.update_global::<MinibufferRouting, _>(|routing, _| {
            routing.set_message_hook(Some(Rc::new(move |_, _, text, _| {
                messages.borrow_mut().push(text.to_string());
                true
            })));
        });
    });
    let params = cx.update(AppState::test);
    let project = Project::test(params.fs.clone(), [], cx).await;
    let window: WindowHandle<MultiWorkspace> =
        cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let cx = &mut VisualTestContext::from_window(window.into(), cx);
    cx.run_until_parked();
    cx.update(|window, cx| {
        let pane = workspace.read(cx).active_pane().clone();
        pane.update(cx, |pane, cx| pane.focus_handle(cx).focus(window, cx));
    });
    cx.run_until_parked();
    macro_rules! echoes {
        ($($action:ident),*) => {$(
            messages.borrow_mut().clear();
            cx.dispatch_action(crate::quick::actions::$action);
            assert_eq!(*messages.borrow(), [NO_PICKER], stringify!($action));
        )*};
    }
    echoes!(
        QuickToBuffer,
        QuickToggleRegex,
        QuickToggleCaseSensitive,
        QuickToggleWholeWord,
        QuickSetInclude,
        QuickSetExclude,
        QuickScopeDirectory,
        QuickScopeOpenBuffers,
        QuickToggleReplace,
        QuickReplaceAll
    );
    assert_eq!(IN_SESSION.len(), 10);
    // `Quick` opens nothing yet and says nothing.
    messages.borrow_mut().clear();
    cx.dispatch_action(crate::quick::actions::Quick);
    assert!(messages.borrow().is_empty());
}
