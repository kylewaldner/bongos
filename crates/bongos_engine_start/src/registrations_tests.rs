//! The workflow points the checks, project profile and unattended crates fill: after their inits
//! in a test app, with their settings on, each point they register into is non-empty. A crate
//! that stops registering, or a point that loses what it registered, fails here. The checks
//! crate's registrations are made without the parts it keeps for the whole process (its landing
//! kind's job channel and settings copy), so this test changes nothing another test reads.

use bongos_workflow::EngineExtensions;
use gpui::{App, BorrowAppContext as _, TestAppContext};
use settings::SettingsStore;

/// How many entries the workflow point `name` holds.
fn len_of(name: &str, cx: &App) -> usize {
    EngineExtensions::read(cx)
        .points()
        .into_iter()
        .find(|(point, _)| *point == name)
        .map(|(_, len)| len)
        .unwrap_or_else(|| panic!("the workflow engine has no point {name}"))
}

fn assert_filled(points: &[&str], by: &str, cx: &App) {
    for point in points {
        assert!(len_of(point, cx) > 0, "{by} registers into {point}");
    }
}

fn turn_on(cx: &mut App, change: impl FnOnce(&mut settings::SettingsContent)) {
    cx.update_global::<SettingsStore, _>(|store, cx| {
        store.update_user_settings(cx, change);
    });
}

#[gpui::test]
fn the_checks_profile_and_unattended_inits_fill_their_workflow_points(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        bongos_project_repo::init(cx);
        bongos_workflow::init(cx);
        bongos_checks::init_for_test_app(cx);
        bongos_project_profile::init(cx);
        bongos_unattended::init(cx);
    });
    cx.update(|cx| {
        assert_filled(
            &["completion_hooks", "run_sections", "node_status_sources"],
            "bongos_checks",
            cx,
        );
        turn_on(cx, |content| {
            content.project_profile.get_or_insert_default().enabled = Some(true);
        });
    });
    cx.update(|cx| {
        assert_filled(&["start_preflights"], "bongos_project_profile", cx);
        turn_on(cx, |content| {
            content.unattended_runs.get_or_insert_default().enabled = Some(true);
        });
    });
    cx.update(|cx| {
        assert_filled(
            &["run_end_checks", "run_judge", "run_end_observers"],
            "bongos_unattended",
            cx,
        );
    });
}
