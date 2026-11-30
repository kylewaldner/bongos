//! The one-time notice that Command is Meta on macOS.

use db::kvp::KeyValueStore;
use gpui::{BorrowAppContext as _, TestAppContext};
use settings::{MacMetaKeyContent, SettingsStore};

use super::tests::init_keymap_test;
use super::{META_KEY_NOTICE_KEY, MetaKeyNoticeHandled, notify_command_is_meta};

fn choose(choice: Option<MacMetaKeyContent>, cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.emacs.get_or_insert_default().macos_meta_key = choice;
            });
        });
    });
}

/// Whether the notice was shown by a call; a fresh launch is a removed handled marker.
fn call(macos: bool, kvp: &KeyValueStore, cx: &mut TestAppContext) -> bool {
    let shown = cx.update(|cx| notify_command_is_meta(macos, kvp, cx));
    cx.run_until_parked();
    shown
}

fn new_launch(cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.remove_global::<MetaKeyNoticeHandled>();
    });
}

#[gpui::test]
async fn shows_once_under_command_on_macos(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    let kvp = KeyValueStore::open_test_db("meta_key_notice_shows_once").await;
    choose(Some(MacMetaKeyContent::Command), cx);

    assert!(call(true, &kvp, cx), "the first call shows the notice");
    assert!(
        kvp.read_kvp(META_KEY_NOTICE_KEY).unwrap().is_some(),
        "the store remembers it"
    );
    assert!(!call(true, &kvp, cx), "the same launch shows nothing more");

    new_launch(cx);
    assert!(!call(true, &kvp, cx), "a later launch shows nothing");
}

#[gpui::test]
async fn shows_on_a_fresh_install(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    let kvp = KeyValueStore::open_test_db("meta_key_notice_fresh").await;
    choose(None, cx);

    assert!(call(true, &kvp, cx), "no choice made shows the notice");
}

#[gpui::test]
async fn never_shows_under_option(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    let kvp = KeyValueStore::open_test_db("meta_key_notice_option").await;

    choose(Some(MacMetaKeyContent::Option), cx);
    assert!(!call(true, &kvp, cx));
    assert!(kvp.read_kvp(META_KEY_NOTICE_KEY).unwrap().is_none());
}

#[gpui::test]
async fn never_shows_off_macos(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    let kvp = KeyValueStore::open_test_db("meta_key_notice_off_macos").await;
    choose(Some(MacMetaKeyContent::Command), cx);

    assert!(!call(false, &kvp, cx));
    assert!(kvp.read_kvp(META_KEY_NOTICE_KEY).unwrap().is_none());
}
