//! Tests of [`FeatureGate`] and [`register_gated_action`]. The predicates are fn pointers, so
//! each test counts their calls in its own thread-local cells (a gpui test runs on one thread).

use std::any::TypeId;
use std::cell::Cell;

use gpui::{
    App, BorrowAppContext as _, Context, Focusable as _, TestAppContext, VisualTestContext,
};
use gpui::{WindowHandle, actions};
use project::Project;
use settings::SettingsStore;
use workspace::{AppState, MultiWorkspace, Workspace};

use crate::{CommandPaletteFilter, FeatureGate, init, installed_gates, register_gated_action};

actions!(gate_test, [Alpha, Beta, Gamma]);

fn bump(counter: &'static std::thread::LocalKey<Cell<usize>>) {
    counter.with(|count| count.set(count.get() + 1));
}

fn count(counter: &'static std::thread::LocalKey<Cell<usize>>) -> usize {
    counter.with(Cell::get)
}

fn set_settings_store(cx: &mut App) {
    let store = SettingsStore::test(cx);
    cx.set_global(store);
}

fn change_settings(cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.set_user_settings("{}", cx).result().unwrap();
        });
    });
}

fn hidden(action: &dyn gpui::Action, cx: &mut TestAppContext) -> bool {
    cx.update(|cx| {
        CommandPaletteFilter::try_global(cx)
            .expect("the palette filter exists")
            .is_hidden(action)
    })
}

#[gpui::test]
fn feature_gate_groups_apply_in_declared_order(cx: &mut TestAppContext) {
    cx.update(|cx| {
        init(cx);
        // A show, then a hide on the same type: the hide wins.
        FeatureGate::new("show-then-hide", vec![TypeId::of::<Alpha>()], |_| true)
            .hide_when(vec![TypeId::of::<Alpha>()], |_| true)
            .install_once(cx);
        // A hide, then a show on the same type: the show wins.
        FeatureGate::new("hide-then-show", Vec::new(), |_| true)
            .hide_when(vec![TypeId::of::<Beta>()], |_| true)
            .group(vec![TypeId::of::<Beta>()], |_| true)
            .install_once(cx);
        // A hide whose predicate is false leaves the earlier show alone.
        FeatureGate::new("show-then-no-hide", vec![TypeId::of::<Gamma>()], |_| true)
            .hide_when(vec![TypeId::of::<Gamma>()], |_| false)
            .install_once(cx);
    });
    assert!(hidden(&Alpha, cx), "the later hide wins");
    assert!(!hidden(&Beta, cx), "the later show wins");
    assert!(!hidden(&Gamma, cx), "a false hide does nothing");
    let gates = cx.update(|cx| installed_gates(cx));
    assert_eq!(
        gates,
        vec![
            (
                "show-then-hide",
                vec![TypeId::of::<Alpha>(), TypeId::of::<Alpha>()]
            ),
            (
                "hide-then-show",
                vec![TypeId::of::<Beta>(), TypeId::of::<Beta>()]
            ),
            (
                "show-then-no-hide",
                vec![TypeId::of::<Gamma>(), TypeId::of::<Gamma>()]
            ),
        ]
    );
}

#[gpui::test]
fn feature_gate_one_settings_change_applies_each_gate_once(cx: &mut TestAppContext) {
    thread_local! {
        static FIRST: Cell<usize> = const { Cell::new(0) };
        static SECOND: Cell<usize> = const { Cell::new(0) };
        static FILTER_UPDATES: Cell<usize> = const { Cell::new(0) };
    }
    fn first(_: &App) -> bool {
        bump(&FIRST);
        true
    }
    fn second(_: &App) -> bool {
        bump(&SECOND);
        false
    }
    FIRST.with(|c| c.set(0));
    SECOND.with(|c| c.set(0));
    FILTER_UPDATES.with(|c| c.set(0));

    cx.update(|cx| {
        set_settings_store(cx);
        init(cx);
        CommandPaletteFilter::observe(cx, |_| bump(&FILTER_UPDATES)).detach();
        FeatureGate::new("first", vec![TypeId::of::<Alpha>()], first).install(cx);
        FeatureGate::new("second", vec![TypeId::of::<Beta>()], second).install(cx);
    });
    assert_eq!(
        (count(&FIRST), count(&SECOND)),
        (1, 1),
        "applied at install"
    );
    assert!(!hidden(&Alpha, cx));
    assert!(hidden(&Beta, cx));

    for change in 1..=3 {
        let updates_before = count(&FILTER_UPDATES);
        change_settings(cx);
        assert_eq!(
            (count(&FIRST), count(&SECOND)),
            (1 + change, 1 + change),
            "one apply per gate for change {change}"
        );
        // gpui coalesces the two filter updates of one effect cycle into one notification.
        assert_eq!(count(&FILTER_UPDATES), updates_before + 1);
    }
}

#[gpui::test]
fn feature_gate_installed_twice_observes_once(cx: &mut TestAppContext) {
    thread_local! {
        static APPLIES: Cell<usize> = const { Cell::new(0) };
    }
    fn shown(_: &App) -> bool {
        bump(&APPLIES);
        true
    }
    APPLIES.with(|c| c.set(0));

    cx.update(|cx| {
        set_settings_store(cx);
        init(cx);
        FeatureGate::new("twice", vec![TypeId::of::<Alpha>()], shown).install(cx);
        FeatureGate::new("twice", vec![TypeId::of::<Alpha>()], shown).install(cx);
        FeatureGate::new("twice", vec![TypeId::of::<Beta>()], shown).install_once(cx);
    });
    assert_eq!(count(&APPLIES), 1, "only the first install applies");
    assert_eq!(
        cx.update(|cx| installed_gates(cx)),
        vec![("twice", vec![TypeId::of::<Alpha>()])]
    );

    change_settings(cx);
    assert_eq!(count(&APPLIES), 2, "one observer");
    change_settings(cx);
    assert_eq!(count(&APPLIES), 3, "still one observer");
}

#[gpui::test]
fn feature_gate_installed_before_init_applies_at_init(cx: &mut TestAppContext) {
    thread_local! {
        static OBSERVED: Cell<usize> = const { Cell::new(0) };
        static ONCE: Cell<usize> = const { Cell::new(0) };
        static FILTER_UPDATES: Cell<usize> = const { Cell::new(0) };
    }
    fn observed(_: &App) -> bool {
        bump(&OBSERVED);
        false
    }
    fn once(_: &App) -> bool {
        bump(&ONCE);
        false
    }
    OBSERVED.with(|c| c.set(0));
    ONCE.with(|c| c.set(0));
    FILTER_UPDATES.with(|c| c.set(0));

    cx.update(|cx| {
        set_settings_store(cx);
        FeatureGate::new("early", vec![TypeId::of::<Alpha>()], observed).install(cx);
        FeatureGate::new("early-once", vec![TypeId::of::<Beta>()], once).install_once(cx);
        assert!(CommandPaletteFilter::try_global(cx).is_none());
        assert_eq!(
            installed_gates(cx),
            vec![
                ("early", vec![TypeId::of::<Alpha>()]),
                ("early-once", vec![TypeId::of::<Beta>()]),
            ],
            "pending gates are listed"
        );
    });
    change_settings(cx);
    assert_eq!((count(&OBSERVED), count(&ONCE)), (0, 0), "waiting for init");

    cx.update(|cx| {
        init(cx);
        CommandPaletteFilter::observe(cx, |_| bump(&FILTER_UPDATES)).detach();
    });
    assert_eq!((count(&OBSERVED), count(&ONCE)), (1, 1), "applied at init");
    assert!(hidden(&Alpha, cx));
    assert!(hidden(&Beta, cx));

    change_settings(cx);
    assert_eq!(count(&OBSERVED), 2, "observes after init");
    assert_eq!(count(&ONCE), 1, "a once gate does not observe");
    assert_eq!(count(&FILTER_UPDATES), 1, "one filter update per change");
    change_settings(cx);
    assert_eq!(count(&OBSERVED), 3);
    assert_eq!(count(&FILTER_UPDATES), 2);
}

#[gpui::test]
async fn gated_action_echoes_while_disabled_and_runs_while_enabled(cx: &mut TestAppContext) {
    thread_local! {
        static ENABLED: Cell<bool> = const { Cell::new(false) };
        static OFF: Cell<usize> = const { Cell::new(0) };
        static RAN: Cell<usize> = const { Cell::new(0) };
    }
    fn enabled(_: &App) -> bool {
        ENABLED.with(Cell::get)
    }
    fn off(_: &mut Workspace, _: &mut gpui::Window, _: &mut Context<Workspace>) {
        bump(&OFF);
    }
    fn handler(_: &mut Workspace, _: &Alpha, _: &mut gpui::Window, _: &mut Context<Workspace>) {
        bump(&RAN);
    }
    ENABLED.with(|c| c.set(false));
    OFF.with(|c| c.set(0));
    RAN.with(|c| c.set(0));

    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        init(cx);
        app_state
    });
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window: WindowHandle<MultiWorkspace> =
        cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    workspace.update_in(&mut cx, |workspace, window, cx| {
        register_gated_action::<Alpha>(workspace, enabled, off, handler);
        window.focus(&workspace.focus_handle(cx), cx);
    });
    cx.run_until_parked();

    cx.dispatch_action(Alpha);
    cx.run_until_parked();
    assert_eq!((count(&OFF), count(&RAN)), (1, 0), "echoes while disabled");

    ENABLED.with(|c| c.set(true));
    cx.dispatch_action(Alpha);
    cx.run_until_parked();
    assert_eq!((count(&OFF), count(&RAN)), (1, 1), "runs while enabled");
}
