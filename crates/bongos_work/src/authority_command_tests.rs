//! The authority actions are hidden and refuse while `project_authority.enabled` is off.

use bongos_project_repo::AuthoritySettings;
use command_palette_hooks::CommandPaletteFilter;
use gpui::{TestAppContext, UpdateGlobal as _, VisualTestContext};
use settings::{Settings as _, SettingsStore};

use crate::authority_commands::action_types;
use crate::command_tests::{dispatch, harness};

const NAMES: [&str; 4] = [
    "project::ShowAuthority",
    "project::HandOverAuthority",
    "project::RefreshFromRemote",
    "project::BreakLock",
];

fn hidden(cx: &mut VisualTestContext) -> Vec<bool> {
    cx.update(|_, cx| {
        let filter = CommandPaletteFilter::try_global(cx).unwrap();
        NAMES
            .iter()
            .map(|name| filter.is_hidden(&*cx.build_action(name, None).unwrap()))
            .collect()
    })
}

#[gpui::test]
async fn the_four_actions_are_hidden_and_refuse_while_authority_is_off(cx: &mut TestAppContext) {
    let (harness, cx) = harness(cx, true, true).await;
    cx.update(|_, cx| AuthoritySettings::register(cx));
    set_authority_in(cx, false);
    assert_eq!(action_types().len(), NAMES.len());
    assert!(hidden(cx).iter().all(|hidden| *hidden), "hidden while off");
    for name in NAMES {
        harness.clear_toasts(cx);
        dispatch(cx, name);
        assert!(harness.has_toast(cx), "{name} showed no toast");
        assert!(harness.picker(cx).is_none(), "{name} opened a picker");
    }
}

#[gpui::test]
async fn the_four_actions_show_once_authority_is_on(cx: &mut TestAppContext) {
    let (_harness, cx) = harness(cx, true, true).await;
    cx.update(|_, cx| AuthoritySettings::register(cx));
    set_authority_in(cx, true);
    assert!(hidden(cx).iter().all(|hidden| !*hidden), "shown while on");
    set_authority_in(cx, false);
    assert!(hidden(cx).iter().all(|hidden| *hidden), "hidden again");
}

fn set_authority_in(cx: &mut VisualTestContext, enabled: bool) {
    cx.update(|_, cx| {
        SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |content| {
                content.project_authority.get_or_insert_default().enabled = Some(enabled);
                // The actions also need project repositories on.
                content.project_repository.get_or_insert_default().enabled = Some(true);
            });
        });
    });
    cx.run_until_parked();
}
