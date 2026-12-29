//! The palette gate of diagrams refreshes the palette filter once per settings change and keeps the
//! freeform and publish groups behind their own settings; a freeform command only says that
//! freeform diagrams are off while `diagram.freeform` is false.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use command_palette_hooks::CommandPaletteFilter;
use gpui::{Action, BorrowAppContext as _, TestAppContext, VisualTestContext, WindowHandle};
use project::Project;
use settings::{Settings as _, SettingsStore};
use workspace::{AppState, MinibufferRouting, MultiWorkspace};

use crate::DiagramSettings;
use crate::actions::publish::Publish;
use crate::actions::{FREEFORM_OFF_MESSAGE, NewFreeform, OFF_MESSAGE, Open};

thread_local! {
    static FILTER_UPDATES: Cell<usize> = const { Cell::new(0) };
}

fn updates() -> usize {
    FILTER_UPDATES.with(Cell::get)
}

fn hidden(action: &dyn Action, cx: &mut TestAppContext) -> bool {
    cx.update(|cx| {
        CommandPaletteFilter::try_global(cx)
            .expect("the palette filter exists")
            .is_hidden(action)
    })
}

/// Which of the plain, freeform and publish actions are hidden.
fn hidden_groups(cx: &mut TestAppContext) -> [bool; 3] {
    [
        hidden(&Open, cx),
        hidden(&NewFreeform, cx),
        hidden(&Publish, cx),
    ]
}

fn update_settings(
    cx: &mut TestAppContext,
    change: impl FnOnce(&mut settings::DiagramSettingsContent),
) {
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                change(content.diagram.get_or_insert_default())
            });
        });
    });
}

#[gpui::test]
fn the_palette_gate_refreshes_once_per_settings_change(cx: &mut TestAppContext) {
    FILTER_UPDATES.with(|updates| updates.set(0));
    cx.update(|cx| {
        command_palette_hooks::init(cx);
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        DiagramSettings::register(cx);
        CommandPaletteFilter::observe(cx, |_| {
            FILTER_UPDATES.with(|updates| updates.set(updates.get() + 1))
        })
        .detach();
        crate::actions::init_palette(cx);
        crate::actions::init_palette(cx);
    });
    update_settings(cx, |diagram| {
        diagram.enabled = Some(true);
        diagram.freeform = Some(true);
        diagram.publish = Some(true);
    });
    assert_eq!(hidden_groups(cx), [false, false, false], "all shown");

    type Change = fn(&mut settings::DiagramSettingsContent);
    let steps: [(Change, [bool; 3]); 6] = [
        (|diagram| diagram.enabled = Some(false), [true, true, true]),
        (
            |diagram| diagram.enabled = Some(true),
            [false, false, false],
        ),
        (
            |diagram| diagram.freeform = Some(false),
            [false, true, false],
        ),
        (|diagram| diagram.publish = Some(false), [false, true, true]),
        (
            |diagram| diagram.freeform = Some(true),
            [false, false, true],
        ),
        (
            |diagram| diagram.publish = Some(true),
            [false, false, false],
        ),
    ];
    for (index, (change, expected)) in steps.into_iter().enumerate() {
        let before = updates();
        update_settings(cx, change);
        assert_eq!(hidden_groups(cx), expected, "step {index}");
        assert_eq!(updates(), before + 1, "one filter update, step {index}");
    }
}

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
async fn a_freeform_command_says_which_setting_is_off(cx: &mut TestAppContext) {
    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        command_palette_hooks::init(cx);
        DiagramSettings::register(cx);
        crate::actions::init_palette(cx);
        app_state
    });
    update_settings(cx, |diagram| {
        diagram.enabled = Some(true);
        diagram.freeform = Some(false);
    });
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

    assert_eq!(
        dispatch(Box::new(NewFreeform), &seen, cx),
        [FREEFORM_OFF_MESSAGE],
        "freeform is off"
    );

    cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.diagram.get_or_insert_default().enabled = Some(false);
            });
        });
    });
    cx.run_until_parked();
    assert_eq!(
        dispatch(Box::new(NewFreeform), &seen, cx),
        [OFF_MESSAGE],
        "diagrams are off"
    );
}
