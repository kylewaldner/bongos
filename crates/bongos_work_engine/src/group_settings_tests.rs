use bongos_work_model::LandingMode;
use bongos_work_model::groups::UserGroupDefaults;
use gpui::{BorrowAppContext as _, TestAppContext};
use settings::Settings as _;
use settings::SettingsStore;
use settings::settings_content::LandingSetting;

use crate::group_settings::TaskGroupsSettings;

#[gpui::test]
fn defaults_come_from_default_json(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        let settings = TaskGroupsSettings::get_global(cx).clone();
        assert!(!settings.branches);
        assert_eq!(settings.landing, LandingMode::Direct);
        assert_eq!(settings.landing_retries, 3);
        assert_eq!(settings.update_when_behind, 50);
        assert_eq!(settings.refresh_interval_seconds, 120);
    });
}

#[gpui::test]
fn user_overrides_convert_to_group_defaults(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                let groups = content.task_groups.get_or_insert_default();
                groups.landing = Some(LandingSetting::PullRequest);
                groups.landing_retries = Some(5);
            });
        });
        let defaults = UserGroupDefaults::from(TaskGroupsSettings::get_global(cx));
        assert_eq!(
            defaults,
            UserGroupDefaults {
                landing: LandingMode::PullRequest,
                retries: 5,
                behind: 50
            }
        );
    });
}
