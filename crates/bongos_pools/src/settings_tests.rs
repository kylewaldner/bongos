use gpui::{BorrowAppContext as _, TestAppContext};
use settings::{Settings as _, SettingsStore};

use crate::QueuesSettings;

fn use_default_settings(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
    });
}

#[gpui::test]
fn queue_links_are_off_by_default(cx: &mut TestAppContext) {
    use_default_settings(cx);
    cx.update(|cx| {
        assert!(!QueuesSettings::get_global(cx).links);
    });
}

#[gpui::test]
fn queue_links_follow_the_user_value(cx: &mut TestAppContext) {
    use_default_settings(cx);
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.queues.get_or_insert_default().links = Some(true);
            });
        });
        assert!(QueuesSettings::get_global(cx).links);
    });
}
