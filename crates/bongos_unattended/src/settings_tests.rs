use gpui::TestAppContext;
use settings::{Settings as _, SettingsStore};

use crate::UnattendedRunsSettings;

#[gpui::test]
fn the_default_settings_leave_unattended_runs_off(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        crate::init(cx);
        assert!(!UnattendedRunsSettings::get_global(cx).enabled);
    });
}
