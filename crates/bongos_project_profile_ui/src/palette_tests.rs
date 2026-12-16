use bongos_project_profile::ProjectProfileSettings;
use gpui::{BorrowAppContext as _, TestAppContext};

use crate::actions::project_profile;

/// The actions are in the palette only while `project_profile.enabled` is true, which it is by
/// default.
#[gpui::test]
fn the_actions_are_hidden_from_the_palette_only_while_the_feature_is_off(cx: &mut TestAppContext) {
    use command_palette_hooks::CommandPaletteFilter;
    use settings::{Settings as _, SettingsStore};

    cx.update(|cx| {
        command_palette_hooks::init(cx);
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        ProjectProfileSettings::register(cx);
        crate::init_palette(cx);
    });
    let hidden = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            let filter = CommandPaletteFilter::try_global(cx).expect("the palette filter");
            [
                filter.is_hidden(&project_profile::Verify),
                filter.is_hidden(&project_profile::DeepVerify),
                filter.is_hidden(&project_profile::Dump),
            ]
        })
    };
    assert_eq!(hidden(cx), [false; 3], "on by default");
    let set_enabled = |enabled: bool, cx: &mut TestAppContext| {
        cx.update(|cx| {
            cx.update_global::<SettingsStore, _>(|store, cx| {
                store.update_user_settings(cx, |content| {
                    content.project_profile.get_or_insert_default().enabled = Some(enabled);
                });
            });
        });
    };
    set_enabled(false, cx);
    assert_eq!(hidden(cx), [true; 3]);
    set_enabled(true, cx);
    assert_eq!(hidden(cx), [false; 3]);
}
