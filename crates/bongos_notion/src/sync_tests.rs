//! Tests of the sync state: the gate and the per-document claim.

use std::path::Path;
use std::sync::Arc;

use bongos_notion_model::fake::FakeNotion;
use gpui::TestAppContext;

use crate::actions_tests::{set_enabled, use_default_settings};
use crate::sync::{CommandKind, GateError, NotionSync};

fn install_sync(cx: &mut TestAppContext) {
    use_default_settings(cx);
    cx.update(|cx| NotionSync::init(cx, Arc::new(FakeNotion::new())));
}

#[gpui::test]
fn gate_refuses_while_off(cx: &mut TestAppContext) {
    install_sync(cx);
    set_enabled(cx, false);
    cx.update(|cx| {
        let sync = NotionSync::global(cx);
        sync.update(cx, |sync, _| sync.set_has_token(true));
        let sync = sync.read(cx);
        assert_eq!(sync.gate(cx), Err(GateError::Disabled));
        assert_eq!(
            sync.begin_command(cx, CommandKind::Pull).err(),
            Some(GateError::Disabled)
        );
    });
}

#[gpui::test]
fn gate_refuses_without_a_token(cx: &mut TestAppContext) {
    install_sync(cx);
    set_enabled(cx, true);
    cx.update(|cx| {
        let sync = NotionSync::global(cx).read(cx);
        assert_eq!(sync.gate(cx), Err(GateError::NoToken));
        assert_eq!(
            sync.begin_command(cx, CommandKind::Pull).err(),
            Some(GateError::NoToken)
        );
    });
}

#[gpui::test]
fn gate_is_open_only_inside_a_command(cx: &mut TestAppContext) {
    install_sync(cx);
    set_enabled(cx, true);
    cx.update(|cx| {
        let entity = NotionSync::global(cx);
        entity.update(cx, |sync, _| sync.set_has_token(true));
        let sync = entity.read(cx);
        assert_eq!(sync.gate(cx), Err(GateError::OutsideCommand));
        let guard = sync
            .begin_command(cx, CommandKind::Push)
            .expect("gate opens");
        assert_eq!(guard.kind(), CommandKind::Push);
        assert_eq!(sync.gate(cx), Ok(()));
        drop(guard);
        assert_eq!(sync.gate(cx), Err(GateError::OutsideCommand));
    });
}

#[gpui::test]
fn second_claim_on_a_busy_document_is_refused(cx: &mut TestAppContext) {
    install_sync(cx);
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join("notes.md");
    cx.update(|cx| {
        let sync = NotionSync::global(cx).read(cx);
        let guard = sync.claim_document(&path, "Notes").expect("first claim");
        assert!(sync.is_busy(&path));
        let busy = sync.claim_document(&path, "Notes").err().expect("refused");
        assert_eq!(busy.to_string(), "Notes is already being synced.");
        // Another document is not affected.
        let other = sync
            .claim_document(Path::new("other.md"), "Other")
            .expect("other document");
        drop(other);
        drop(guard);
        assert!(!sync.is_busy(&path));
        sync.claim_document(&path, "Notes").expect("free again");
    });
}

#[gpui::test]
fn status_publishes_no_token_then_ready_then_no_token(cx: &mut TestAppContext) {
    use bongos_integration_core::LinkState;
    use bongos_integration_gpui::IntegrationStatuses;
    use std::cell::Cell;
    use std::rc::Rc;

    install_sync(cx);
    let notified = Rc::new(Cell::new(0usize));
    cx.update(|cx| {
        let statuses = IntegrationStatuses::global(cx);
        assert_eq!(
            statuses.read(cx).get("notion").map(|s| s.state),
            Some(LinkState::NoToken)
        );
        let notified = notified.clone();
        cx.observe(&statuses, move |_, _| notified.set(notified.get() + 1))
            .detach();
    });
    cx.update(|cx| {
        let entity = NotionSync::global(cx);
        entity.update(cx, |sync, _| sync.set_has_token(true));
        let status = entity.read(cx).status();
        crate::sync::publish_status_value(status, cx);
    });
    cx.run_until_parked();
    assert!(notified.get() >= 1);
    cx.update(|cx| {
        let statuses = IntegrationStatuses::global(cx);
        assert_eq!(
            statuses.read(cx).get("notion").map(|s| s.state),
            Some(LinkState::Ready)
        );
        let entity = NotionSync::global(cx);
        entity.update(cx, |sync, _| sync.set_has_token(false));
        let status = entity.read(cx).status();
        crate::sync::publish_status_value(status, cx);
        assert_eq!(
            statuses.read(cx).get("notion").map(|s| s.state),
            Some(LinkState::NoToken)
        );
    });
}

#[gpui::test]
fn a_dropped_guard_frees_the_document_for_a_new_claim(cx: &mut TestAppContext) {
    install_sync(cx);
    cx.update(|cx| {
        let sync = NotionSync::global(cx).read(cx);
        let path = Path::new("held.md");
        let guard = sync.claim_document(path, "Held").expect("first claim");
        let busy = sync.claim_document(path, "Held").err().expect("refused");
        assert_eq!(busy.to_string(), "Held is already being synced.");
        drop(guard);
        assert!(!sync.is_busy(path));
        assert!(sync.claim_document(path, "Held").is_ok());
    });
}

#[gpui::test]
fn publishing_an_identical_status_notifies_once(cx: &mut TestAppContext) {
    use bongos_integration_gpui::IntegrationStatuses;
    use std::cell::Cell;
    use std::rc::Rc;

    install_sync(cx);
    let notified = Rc::new(Cell::new(0usize));
    cx.update(|cx| {
        let statuses = IntegrationStatuses::global(cx);
        let notified = notified.clone();
        cx.observe(&statuses, move |_, _| notified.set(notified.get() + 1))
            .detach();
        let status = NotionSync::global(cx).read(cx).status();
        crate::sync::publish_status_value(status.clone(), cx);
        crate::sync::publish_status_value(status, cx);
    });
    cx.run_until_parked();
    assert_eq!(notified.get(), 0, "init already published this status");
    cx.update(|cx| {
        let entity = NotionSync::global(cx);
        entity.update(cx, |sync, _| sync.set_has_token(true));
        let status = entity.read(cx).status();
        crate::sync::publish_status_value(status.clone(), cx);
        crate::sync::publish_status_value(status, cx);
    });
    cx.run_until_parked();
    assert_eq!(notified.get(), 1);
}
