//! Tests of the seam between the engine and the views.

use std::cell::Cell;
use std::rc::Rc;

use gpui::TestAppContext;

use crate::present::status_item;
use crate::view_hooks::ViewHooks;

#[gpui::test]
fn a_status_change_without_hooks_does_the_engine_work(cx: &mut TestAppContext) {
    cx.update(|cx| {
        assert!(!ViewHooks::is_installed(cx));
        let before = status_item::revision(cx);
        status_item::changed(cx);
        crate::present::run_view::refresh_views(cx);
        assert_eq!(status_item::revision(cx), before + 1);
        assert!(
            !ViewHooks::is_installed(cx),
            "nothing installs hooks on its own"
        );
    });
}

#[gpui::test]
fn installed_hooks_are_called(cx: &mut TestAppContext) {
    let changed = Rc::new(Cell::new(0));
    let refreshed = Rc::new(Cell::new(0));
    cx.update(|cx| {
        let (changed_count, refreshed_count) = (changed.clone(), refreshed.clone());
        ViewHooks::install(
            ViewHooks {
                changed: Some(Rc::new(move |_| changed_count.set(changed_count.get() + 1))),
                refresh_views: Some(Rc::new(move |_| {
                    refreshed_count.set(refreshed_count.get() + 1)
                })),
                observe_focus: None,
                on_event: None,
            },
            cx,
        );
        status_item::changed(cx);
        crate::present::run_view::refresh_views(cx);
        crate::present::run_view::refresh_views(cx);
        assert_eq!(status_item::revision(cx), 1);
    });
    assert_eq!(changed.get(), 1);
    assert_eq!(refreshed.get(), 2);
}
