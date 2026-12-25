use std::collections::BTreeMap;

use bongos_project_repo_model::documents::{DocumentFolder, DocumentPath, TaskFolder};
use bongos_workflow_model::NodeKey;
use gpui::TestAppContext;

use crate::project_writes::*;

#[gpui::test]
async fn with_no_sink_set_writes_say_project_writes_are_off(cx: &mut TestAppContext) {
    let folder = TaskFolder::new("tasks/one").expect("a task folder");
    let path = DocumentPath::parse(&folder, "notes.md").expect("a document path");
    let node = NodeKey::new("build", 1);
    let write = DocumentWrite {
        run: "run-1".into(),
        node,
        attempt: 1,
        path,
        folder: DocumentFolder::Task,
        task_folder: folder,
        content: "text".into(),
        base_commit: None,
    };
    let refusal = cx
        .update(|cx| write_document(write, cx))
        .await
        .expect_err("refused");
    assert_eq!(refusal, DocumentRefusal::Off);
    assert_eq!(refusal.to_string(), "project writes are off");

    let push = StepPush {
        queue: "fixes".into(),
        fields: BTreeMap::new(),
        before: Vec::new(),
        after: Vec::new(),
        areas: Vec::new(),
        paths: Vec::new(),
        unattended: true,
        by: "run-1".into(),
    };
    let refusal = cx
        .update(|cx| push_queue_item(push, cx))
        .await
        .expect_err("refused");
    assert_eq!(refusal, StepPushRefusal::Off);
    assert_eq!(refusal.to_string(), "project writes are off");
}

#[test]
fn record_contracts_round_trip_through_json() {
    let append = RecordAppend {
        log: "deploys".into(),
        fields: serde_json::json!({"ok": true, "n": 3}),
        id: "req-1".into(),
    };
    let json = serde_json::to_string(&append).unwrap();
    assert_eq!(serde_json::from_str::<RecordAppend>(&json).unwrap(), append);

    let receipt = RecordReceipt {
        seq: 7,
        at: "2026-01-02T03:04:05Z".parse().unwrap(),
    };
    let json = serde_json::to_string(&receipt).unwrap();
    assert_eq!(
        serde_json::from_str::<RecordReceipt>(&json).unwrap(),
        receipt
    );

    for refusal in [
        RecordRefusal::Off,
        RecordRefusal::Name("a log name starts with a letter".into()),
        RecordRefusal::TooLarge("5000 bytes, limit 4096".into()),
        RecordRefusal::NotObject,
        RecordRefusal::TooManyLogs,
        RecordRefusal::Contended,
        RecordRefusal::Unreachable("no route".into()),
        RecordRefusal::Other("odd".into()),
    ] {
        let json = serde_json::to_string(&refusal).unwrap();
        assert_eq!(
            serde_json::from_str::<RecordRefusal>(&json).unwrap(),
            refusal
        );
    }
}

#[gpui::test]
async fn with_no_record_sink_set_an_append_says_records_are_off(cx: &mut TestAppContext) {
    let append = RecordAppend {
        log: "deploys".into(),
        fields: serde_json::json!({}),
        id: "req-1".into(),
    };
    let refusal = cx
        .update(|cx| append_record(append, cx))
        .await
        .expect_err("refused");
    assert_eq!(refusal, RecordRefusal::Off);
    assert_eq!(refusal.to_string(), "records are off (workflows.records)");
}

#[test]
fn record_fields_scrubs_nested_keys_and_values() {
    struct Mask;
    impl HostedWriteFilter for Mask {
        fn document_content(&self, content: String) -> String {
            content
        }
        fn text(&self, text: &str) -> String {
            text.replace("secret", "***")
        }
    }
    let scrubbed = Mask.record_fields(serde_json::json!({
        "secret-key": "a secret value",
        "n": 1,
        "nested": {"inner": ["secret", {"secret": "x", "keep": null}], "flag": true},
    }));
    assert_eq!(
        scrubbed,
        serde_json::json!({
            "***-key": "a *** value",
            "n": 1,
            "nested": {"inner": ["***", {"***": "x", "keep": null}], "flag": true},
        })
    );
}
