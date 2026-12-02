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

#[test]
fn the_default_settings_define_every_unattended_key() {
    let content = settings::default_settings();
    let unattended = content.unattended_runs.clone().expect("block is defined");
    assert_eq!(unattended.enabled, Some(false));
    assert_eq!(unattended.routing.expect("routing").ceiling, None);
    assert_eq!(unattended.wait.expect("wait").max_resumes, Some(12));
}
