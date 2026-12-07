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
