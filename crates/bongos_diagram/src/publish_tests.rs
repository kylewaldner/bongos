//! The publish commands on a workspace driven by the test executor: hidden from the palette and only
//! saying that publishing is off while `diagram.publish` is false, routed to their handlers while it
//! is true.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use command_palette_hooks::CommandPaletteFilter;
use gpui::{Action, BorrowAppContext as _, TestAppContext, VisualTestContext, WindowHandle};
use project::Project;
use settings::{Settings as _, SettingsStore};
use workspace::{AppState, MinibufferRouting, MultiWorkspace};

use super::commands::NOT_AVAILABLE_MESSAGE;
use crate::DiagramSettings;
use crate::actions::publish::{OpenPublished, Publish, Unpublish};
use crate::actions::{NO_DIAGRAM_MESSAGE, OFF_MESSAGE, PUBLISH_OFF_MESSAGE};

fn init(cx: &mut TestAppContext) -> Arc<AppState> {
    cx.update(|cx| {
        let app_state = AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        command_palette_hooks::init(cx);
        DiagramSettings::register(cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.diagram.get_or_insert_default().enabled = Some(true);
            });
        });
        crate::actions::init_palette(cx);
        app_state
    })
}

fn set_publish(publish: bool, cx: &mut VisualTestContext) {
    cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.diagram.get_or_insert_default().publish = Some(publish);
            });
        });
    });
    cx.run_until_parked();
}

fn set_enabled(enabled: bool, cx: &mut VisualTestContext) {
    cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.diagram.get_or_insert_default().enabled = Some(enabled);
            });
        });
    });
    cx.run_until_parked();
}

fn actions() -> Vec<Box<dyn Action>> {
    vec![
        Box::new(Publish),
        Box::new(OpenPublished),
        Box::new(Unpublish),
    ]
}

fn hidden(action: &dyn Action, cx: &mut VisualTestContext) -> bool {
    cx.update(|_, cx| {
        CommandPaletteFilter::try_global(cx)
            .expect("the palette filter exists")
            .is_hidden(action)
    })
}

/// Dispatches `action` and returns the text of every toast it showed.
fn dispatch(
    action: Box<dyn Action>,
    seen: &Rc<RefCell<Vec<String>>>,
    cx: &mut VisualTestContext,
) -> Vec<String> {
    seen.borrow_mut().clear();
    cx.update(|window, cx| window.dispatch_action(action, cx));
    cx.run_until_parked();
    seen.borrow().clone()
}

#[gpui::test]
async fn publish_commands_are_hidden_and_toast_while_publishing_is_off(cx: &mut TestAppContext) {
    let app_state = init(cx);
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window: WindowHandle<MultiWorkspace> =
        cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    workspace.update(cx, |workspace, _| crate::actions::register(workspace));
    let mut owned = VisualTestContext::from_window(window.into(), cx);
    let cx = &mut owned;
    cx.run_until_parked();
    let seen = Rc::new(RefCell::new(Vec::<String>::new()));
    cx.update(|_, cx| {
        let seen = seen.clone();
        cx.default_global::<MinibufferRouting>()
            .set_toast_hook(Some(Rc::new(move |toast, _, _| {
                seen.borrow_mut().push(toast.message().to_string());
                false
            })));
    });

    // First use: no `publish` in the user's settings, so the default (off) applies.
    cx.update(|_, cx| {
        let settings = DiagramSettings::get_global(cx);
        assert!(settings.enabled);
        assert!(!settings.publish, "publishing starts off");
    });
    for action in actions() {
        assert!(hidden(action.as_ref(), cx), "{} is hidden", action.name());
        let name = action.name();
        assert_eq!(dispatch(action, &seen, cx), [PUBLISH_OFF_MESSAGE], "{name}");
    }

    set_publish(true, cx);
    for action in actions() {
        assert!(!hidden(action.as_ref(), cx), "{} shows", action.name());
        let name = action.name();
        // Publishing needs a diagram tab; the other two are not built yet.
        let expected = if name == Publish.name() {
            NO_DIAGRAM_MESSAGE
        } else {
            NOT_AVAILABLE_MESSAGE
        };
        assert_eq!(
            dispatch(action, &seen, cx),
            [expected],
            "{name} reaches its handler"
        );
    }

    // Diagrams off hides them again, whatever `diagram.publish` says.
    set_enabled(false, cx);
    for action in actions() {
        assert!(hidden(action.as_ref(), cx), "{} is hidden", action.name());
        let name = action.name();
        assert_eq!(dispatch(action, &seen, cx), [OFF_MESSAGE], "{name}");
    }
}
