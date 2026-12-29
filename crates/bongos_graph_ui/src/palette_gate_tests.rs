//! The palette gate of the graph actions refreshes the palette filter once per settings change.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use command_palette_hooks::CommandPaletteFilter;
use gpui::{BorrowAppContext as _, TestAppContext, VisualTestContext, WindowHandle};
use project::Project;
use settings::{Settings as _, SettingsStore};
use workspace::{AppState, MinibufferRouting, MultiWorkspace};

use bongos_graph::GraphEditsSettings;
use bongos_graph::rebalance_host::OFF_MESSAGE;

thread_local! {
    static FILTER_UPDATES: Cell<usize> = const { Cell::new(0) };
}

fn updates() -> usize {
    FILTER_UPDATES.with(Cell::get)
}

fn hidden(cx: &mut TestAppContext) -> bool {
    cx.update(|cx| {
        CommandPaletteFilter::try_global(cx)
            .expect("the palette filter exists")
            .is_hidden(&crate::Rebalance)
    })
}

#[gpui::test]
fn the_palette_gate_refreshes_once_per_settings_change(cx: &mut TestAppContext) {
    FILTER_UPDATES.with(|updates| updates.set(0));
    cx.update(|cx| {
        command_palette_hooks::init(cx);
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        GraphEditsSettings::register(cx);
        CommandPaletteFilter::observe(cx, |_| {
            FILTER_UPDATES.with(|updates| updates.set(updates.get() + 1))
        })
        .detach();
        crate::init_palette(cx);
        crate::init_palette(cx);
    });
    assert!(!hidden(cx), "shown by default");

    for enabled in [false, true, false] {
        let before = updates();
        cx.update(|cx| {
            cx.update_global::<SettingsStore, _>(|store, cx| {
                store.update_user_settings(cx, |content| {
                    content.graph_edits.get_or_insert_default().enabled = Some(enabled);
                });
            });
        });
        assert_eq!(hidden(cx), !enabled, "enabled = {enabled}");
        assert_eq!(
            updates(),
            before + 1,
            "one filter update, enabled = {enabled}"
        );
    }
}

#[gpui::test]
async fn the_rebalance_action_says_which_setting_is_off(cx: &mut TestAppContext) {
    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        command_palette_hooks::init(cx);
        GraphEditsSettings::register(cx);
        app_state
    });
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.graph_edits.get_or_insert_default().enabled = Some(false);
            });
        });
    });
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window: WindowHandle<MultiWorkspace> =
        cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    workspace.update(cx, |workspace, _| crate::register(workspace));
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

    cx.update(|window, cx| window.dispatch_action(Box::new(crate::Rebalance), cx));
    cx.run_until_parked();
    assert_eq!(*seen.borrow(), [OFF_MESSAGE], "graph edits are off");
}
