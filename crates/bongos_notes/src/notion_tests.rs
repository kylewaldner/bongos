//! Tests of the Notion bridge seam.

use std::sync::Arc;

use gpui::TestAppContext;

use crate::notion::{FakeNotionBridge, notion_bridge, set_notion_bridge};

#[gpui::test]
fn no_bridge_is_set_by_default(cx: &mut TestAppContext) {
    cx.update(|cx| assert!(notion_bridge(cx).is_none()));
}

#[gpui::test]
fn the_installed_bridge_is_returned_and_reports_its_token(cx: &mut TestAppContext) {
    let fake = Arc::new(FakeNotionBridge::new());
    cx.update(|cx| set_notion_bridge(fake.clone(), cx));

    fake.set_has_token(true);
    cx.update(|cx| {
        let bridge = notion_bridge(cx).expect("a bridge was installed");
        assert!(bridge.has_token(cx));
    });

    fake.set_has_token(false);
    cx.update(|cx| {
        let bridge = notion_bridge(cx).expect("a bridge was installed");
        assert!(!bridge.has_token(cx));
    });
}
