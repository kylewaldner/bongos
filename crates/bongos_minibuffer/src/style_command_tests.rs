//! Tests of `minibuffer: set style` (the `set_style` session), of `minibuffer::Open` while a
//! dialog is open, and of the page keys of the dialog.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use command_palette::CommandPalette;
use gpui::{
    BorrowAppContext as _, Entity, KeyBinding, TestAppContext, VisualTestContext, WindowHandle,
};
use project::Project;
use settings::{MinibufferStyleContent, SettingsStore};
use workspace::{AppState, MinibufferHost, MultiWorkspace, Workspace};
use zed_actions::minibuffer;

use crate::{Candidate, Session, SessionView, Source, open};

const HOST: &str = "test_host";

/// A window whose settings are the defaults, with `test_host` routed too.
async fn window(cx: &mut TestAppContext) -> (Entity<Workspace>, Arc<AppState>, VisualTestContext) {
    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        command_palette::init(cx);
        editor::init(cx);
        crate::init(cx);
        app_state
    });
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                let minibuffer = content.minibuffer.get_or_insert_default();
                let mut routed = vec![HOST.to_string(), "command_palette".to_string()];
                routed.push(super::style_command::HOST.to_string());
                minibuffer.enabled_for = Some(routed);
                minibuffer.max_rows = Some(5);
            });
        });
        let picker = Some("Modal > Minibuffer > Picker > Editor");
        cx.bind_keys([
            KeyBinding::new("pageup", minibuffer::PageUp, picker),
            KeyBinding::new("pagedown", minibuffer::PageDown, picker),
            KeyBinding::new("enter", minibuffer::Confirm, Some("Minibuffer > Editor")),
            KeyBinding::new("up", minibuffer::SelectPrev, Some("Minibuffer > Editor")),
        ]);
    });
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window: WindowHandle<MultiWorkspace> =
        cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    workspace.update_in(&mut cx, |workspace, window, cx| {
        window.focus(&workspace.focus_handle(cx), cx);
    });
    cx.run_until_parked();
    (workspace, app_state, cx)
}

fn session(items: usize) -> Session {
    Session::completing_read(HOST, "Pick: ").source(Source::Fixed(
        (0..items)
            .map(|ix| Candidate::text(format!("item {ix:03}")))
            .collect(),
    ))
}

fn open_session(workspace: &Entity<Workspace>, cx: &mut VisualTestContext, session: Session) {
    workspace.update_in(cx, |workspace, window, cx| {
        open(workspace, session, window, cx);
    });
    cx.run_until_parked();
}

fn view(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Entity<SessionView> {
    workspace
        .read_with(cx, |workspace, cx| {
            workspace.active_modal::<SessionView>(cx)
        })
        .expect("a session is open")
}

fn hosted(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Option<MinibufferHost> {
    workspace.read_with(cx, |workspace, cx| {
        workspace.modal_layer().read(cx).minibuffer_modal()
    })
}

fn selected_row(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> usize {
    view(workspace, cx).read_with(cx, |view, cx| view.picker.read(cx).delegate.selected_row())
}

/// What the user settings file holds, from the fake file system.
fn settings_file_text(app_state: &AppState) -> String {
    let fake = app_state.fs.as_fake();
    let path = fake
        .files()
        .into_iter()
        .find(|path| path.file_name().is_some_and(|name| name == "settings.json"))
        .expect("the settings file was written");
    String::from_utf8(
        fake.read_file_sync(&path)
            .expect("the settings file is readable"),
    )
    .expect("the settings file is text")
}

fn open_set_style(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) {
    cx.dispatch_action(minibuffer::SetStyle);
    cx.run_until_parked();
    assert_eq!(
        view(workspace, cx).read_with(cx, |view, _| view.prompt_text()),
        "Minibuffer style: "
    );
}

#[gpui::test]
async fn set_style_lists_both_styles_marks_the_current_and_writes_the_pick(
    cx: &mut TestAppContext,
) {
    let (workspace, app_state, mut cx) = window(cx).await;
    let cx = &mut cx;
    open_set_style(&workspace, cx);
    // The default style is `minibuffer`, so the picker opens in the strip.
    assert_eq!(hosted(&workspace, cx), Some(MinibufferHost::Strip));
    let view = view(&workspace, cx);
    view.read_with(cx, |view, cx| {
        let delegate = &view.picker.read(cx).delegate;
        assert_eq!(delegate.shown_texts(), ["modal", "minibuffer"]);
        assert_eq!(
            delegate.shown_kinds(),
            [None, Some("current".to_string())]
        );
        assert_eq!(delegate.selected_row(), 1, "the current style is selected");
    });

    cx.dispatch_action(minibuffer::SelectPrev);
    cx.dispatch_action(minibuffer::Confirm);
    cx.run_until_parked();
    let text = settings_file_text(&app_state);
    assert!(
        text.contains("\"style\": \"modal\""),
        "the user file got the pick: {text}"
    );
}

#[gpui::test]
async fn the_next_prompt_uses_the_new_style_and_the_open_one_stays(cx: &mut TestAppContext) {
    let (workspace, app_state, mut cx) = window(cx).await;
    let cx = &mut cx;
    open_session(&workspace, cx, session(3));
    assert_eq!(hosted(&workspace, cx), Some(MinibufferHost::Strip));

    cx.update(|_, cx| {
        super::style_command::write_style(app_state.fs.clone(), MinibufferStyleContent::Modal, cx)
    });
    cx.run_until_parked();
    assert!(settings_file_text(&app_state).contains("\"style\": \"modal\""));
    assert_eq!(
        hosted(&workspace, cx),
        Some(MinibufferHost::Strip),
        "the prompt that was open does not move"
    );

    open_session(&workspace, cx, session(3));
    assert_eq!(
        hosted(&workspace, cx),
        Some(MinibufferHost::Dialog),
        "the next prompt opens in the new style"
    );
}

#[gpui::test]
async fn a_project_value_still_wins_after_the_write(cx: &mut TestAppContext) {
    let (workspace, app_state, mut cx) = window(cx).await;
    let cx = &mut cx;
    cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store
                .set_server_settings(r#"{"minibuffer": {"style": "minibuffer"}}"#, cx)
                .unwrap();
        });
    });
    cx.update(|_, cx| {
        super::style_command::write_style(app_state.fs.clone(), MinibufferStyleContent::Modal, cx)
    });
    cx.run_until_parked();
    assert!(
        settings_file_text(&app_state).contains("\"style\": \"modal\""),
        "the user file is still written"
    );
    open_session(&workspace, cx, session(3));
    assert_eq!(
        hosted(&workspace, cx),
        Some(MinibufferHost::Strip),
        "the project value wins over the user file"
    );
}

#[gpui::test]
async fn page_keys_page_inside_a_dialog(cx: &mut TestAppContext) {
    let (workspace, _, mut cx) = window(cx).await;
    let cx = &mut cx;
    cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.minibuffer.get_or_insert_default().style =
                    Some(MinibufferStyleContent::Modal);
            });
        });
    });
    open_session(&workspace, cx, session(40));
    assert_eq!(hosted(&workspace, cx), Some(MinibufferHost::Dialog));
    assert_eq!(selected_row(&workspace, cx), 0);

    cx.simulate_keystrokes("pagedown");
    cx.run_until_parked();
    assert_eq!(selected_row(&workspace, cx), 5);
    cx.simulate_keystrokes("pagedown");
    cx.run_until_parked();
    assert_eq!(selected_row(&workspace, cx), 10);
    cx.simulate_keystrokes("pageup");
    cx.run_until_parked();
    assert_eq!(selected_row(&workspace, cx), 5);
}

#[gpui::test]
async fn open_with_a_dialog_open_replaces_it_with_the_palette(cx: &mut TestAppContext) {
    let (workspace, _, mut cx) = window(cx).await;
    let cx = &mut cx;
    cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.minibuffer.get_or_insert_default().style =
                    Some(MinibufferStyleContent::Modal);
            });
        });
    });
    let cancelled = Rc::new(RefCell::new(0));
    let counted = cancelled.clone();
    open_session(
        &workspace,
        cx,
        session(3).on_cancel(move |_, _| *counted.borrow_mut() += 1),
    );
    assert_eq!(hosted(&workspace, cx), Some(MinibufferHost::Dialog));

    cx.dispatch_action(minibuffer::Open);
    cx.run_until_parked();
    let palette_open = workspace.read_with(cx, |workspace, cx| {
        workspace.active_modal::<CommandPalette>(cx).is_some()
    });
    assert!(palette_open, "the palette replaced the dialog");
    assert_eq!(*cancelled.borrow(), 1, "the dialog's prompt ended as cancelled");
    assert!(
        workspace.read_with(cx, |workspace, cx| workspace
            .active_modal::<SessionView>(cx)
            .is_none()),
        "no session is left open"
    );
}
